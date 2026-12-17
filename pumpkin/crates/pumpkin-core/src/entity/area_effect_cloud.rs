use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::{
    entity::{
        Entity, EntityBase, EntityRemoveCause,
        living::{EffectSource, INFINITE_DURATION},
        projectile::owner::EntityReference,
    },
    item::potion::PotionContents,
    plugin::api::events::entity::area_effect_cloud_apply::AreaEffectCloudApplyEvent,
    server::Server,
    world::World,
};
use pumpkin_data::data_component_impl::{
    DataComponentImpl, PotionContentsImpl, StatusEffectInstance,
};
use pumpkin_data::entity::EntityType;
use pumpkin_data::particle::Particle;
use pumpkin_data::potion::Effect;
use pumpkin_data::tracked_data::area_effect_cloud::{PARTICLE, RADIUS, WAITING};
use pumpkin_nbt::{compound::NbtCompound, tag::NbtTag};
use pumpkin_protocol::codec::var_int::VarInt;
use pumpkin_util::math::boundingbox::{BoundingBox, EntityDimensions};

const MAX_RADIUS: f32 = 32.0;
const MINIMAL_RADIUS: f32 = 0.5;
const HEIGHT: f32 = 0.5;
const TICKS_BETWEEN_APPLICATIONS: i32 = 5;

#[derive(Clone)]
struct ParticleMeta {
    particle_id: VarInt,
    data: Box<[u8]>,
}

impl pumpkin_protocol::java::client::play::MetadataSerializer for ParticleMeta {
    fn write_metadata(
        &self,
        writer: &mut impl std::io::Write,
        _version: &pumpkin_util::version::JavaMinecraftVersion,
    ) -> Result<(), pumpkin_protocol::ser::WritingError> {
        use pumpkin_protocol::ser::NetworkWriteExt;
        writer.write_var_int(&self.particle_id)?;
        writer.write_slice(&self.data)
    }
}

impl ParticleMeta {
    fn new(particle: Particle, data: Vec<u8>) -> Self {
        Self {
            particle_id: VarInt(particle as i32),
            data: data.into(),
        }
    }

    /// Reads vanilla's saved form. Particles that show blocks, items or ways are not supported.
    fn from_nbt(nbt: &NbtCompound) -> Option<Self> {
        let color = |key: &str| match nbt.get(key)? {
            NbtTag::List(channels) => channels.iter().try_fold(0, |color, channel| {
                Some((color << 8) | (channel.extract_float()? * 255.0) as i32)
            }),
            color => color.extract_int(),
        };
        let float = |key: &str| nbt.get_float(key).unwrap_or(1.0).to_be_bytes();
        let name = nbt.get_string("type")?;
        let particle = Particle::from_name(name.strip_prefix("minecraft:").unwrap_or(name))?;
        let data = match particle {
            Particle::DragonBreath => float("power").to_vec(),
            Particle::EntityEffect | Particle::TintedLeaves | Particle::Flash => {
                color("color")?.to_be_bytes().to_vec()
            }
            Particle::Effect | Particle::InstantEffect => {
                let color = color("color").unwrap_or(-1).to_be_bytes();
                [color, float("power")].concat()
            }
            Particle::Dust => [color("color")?.to_be_bytes(), float("scale")].concat(),
            Particle::DustColorTransition => [
                color("from_color")?.to_be_bytes(),
                color("to_color")?.to_be_bytes(),
                float("scale"),
            ]
            .concat(),
            Particle::Block
            | Particle::BlockMarker
            | Particle::BlockCrumble
            | Particle::FallingDust
            | Particle::DustPillar
            | Particle::Item
            | Particle::Vibration
            | Particle::Trail
            | Particle::SculkCharge
            | Particle::Shriek
            | Particle::Geyser
            | Particle::GeyserBase
            | Particle::GeyserPoof
            | Particle::GeyserPlume => return None,
            _ => Vec::new(),
        };
        Some(Self::new(particle, data))
    }
}

/// What vanilla's `AreaEffectCloud` saves, with its defaults.
pub struct Cloud {
    pub custom_particle: Option<NbtCompound>,
    pub potion_contents: PotionContentsImpl,
    pub potion_duration_scale: f32,
    pub radius: f32,
    pub radius_on_use: f32,
    pub radius_per_tick: f32,
    pub duration: i32,
    pub duration_on_use: i32,
    pub wait_time: i32,
    pub reapplication_delay: i32,
    pub(crate) age: i32,
    pub(crate) waiting: bool,
    /// The age at which an entity can be affected again.
    pub(crate) victims: HashMap<i32, i32>,
}

impl Default for Cloud {
    fn default() -> Self {
        Self {
            custom_particle: None,
            potion_contents: PotionContentsImpl {
                potion_id: None,
                custom_color: None,
                custom_effects: Vec::new(),
                custom_name: None,
            },
            potion_duration_scale: 1.0,
            radius: 3.0,
            radius_on_use: 0.0,
            radius_per_tick: 0.0,
            duration: INFINITE_DURATION,
            duration_on_use: 0,
            wait_time: 20,
            reapplication_delay: 20,
            age: 0,
            waiting: false,
            victims: HashMap::new(),
        }
    }
}

impl Cloud {
    /// The breath of the ender dragon.
    #[must_use]
    pub fn dragon_breath(radius: f32, duration: i32, amplifier: i32) -> Self {
        let mut particle = NbtCompound::new();
        particle.put_string("type", "minecraft:dragon_breath".to_string());
        particle.put_float("power", 1.0);
        let mut cloud = Self {
            custom_particle: Some(particle),
            potion_duration_scale: 0.25,
            radius,
            duration,
            ..Self::default()
        };
        cloud
            .potion_contents
            .custom_effects
            .push(StatusEffectInstance {
                effect_id: "minecraft:instant_damage".into(),
                amplifier,
                duration: 1,
                ambient: false,
                show_particles: true,
                show_icon: true,
            });
        cloud
    }

    fn effects(&self) -> Vec<Effect> {
        let mut effects = PotionContents::effects(&self.potion_contents);
        for effect in &mut effects {
            if effect.duration != INFINITE_DURATION {
                let duration = (effect.duration as f32 * self.potion_duration_scale).floor();
                effect.duration = (duration as i32).max(1);
            }
        }
        effects
    }

    fn particle(&self) -> ParticleMeta {
        self.custom_particle
            .as_ref()
            .and_then(ParticleMeta::from_nbt)
            .unwrap_or_else(|| {
                let color = PotionContents::color(&self.potion_contents) | (0xFF << 24);
                ParticleMeta::new(Particle::EntityEffect, color.to_be_bytes().to_vec())
            })
    }
}

pub struct AreaEffectCloudEntity {
    pub entity: Entity,
    pub owner: EntityReference,
    cloud: Mutex<Cloud>,
}

impl AreaEffectCloudEntity {
    #[must_use]
    pub fn create(entity: Entity, owner: Option<&Entity>, cloud: Cloud) -> Arc<dyn EntityBase> {
        entity.no_physics.store(true, Ordering::Relaxed);
        let cloud = Self {
            entity,
            owner: EntityReference::new(owner),
            cloud: Mutex::new(cloud),
        };
        cloud.refresh_dimensions(cloud.radius());
        Arc::new(cloud)
    }

    fn cloud(&self) -> MutexGuard<'_, Cloud> {
        self.cloud.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn radius(&self) -> f32 {
        self.cloud().radius
    }

    pub fn set_radius(&self, radius: f32) {
        let radius = radius.clamp(0.0, MAX_RADIUS);
        self.cloud().radius = radius;
        self.entity.set_synced_data(RADIUS, radius);
        self.refresh_dimensions(radius);
    }

    fn refresh_dimensions(&self, radius: f32) {
        self.entity.set_default_dimensions(EntityDimensions::new(
            radius * 2.0,
            HEIGHT,
            HEIGHT * 0.85,
        ));
    }

    /// Changes the radius, and removes a cloud that gets too small. Returns whether it is left.
    fn grow(&self, by: f32) -> bool {
        if by != 0.0 {
            let radius = self.radius() + by;
            if radius < MINIMAL_RADIUS {
                self.entity.remove_with_cause(EntityRemoveCause::Despawn);
                return false;
            }
            self.set_radius(radius);
        }
        true
    }

    /// Vanilla `isAffectedByPotions` and the range, for an entity that can have one of the effects.
    fn can_affect(&self, target: &dyn EntityBase, effects: &[Effect], radius: f32) -> bool {
        let entity = target.get_entity();
        let Some(living) = target.get_living_entity() else {
            return false;
        };
        let (pos, center) = (entity.pos.load(), self.entity.pos.load());
        let (dx, dz) = (pos.x - center.x, pos.z - center.z);
        entity.is_alive()
            && living.health.load() > 0.0
            && !target.is_spectator()
            && entity.entity_type != &EntityType::ARMOR_STAND
            && entity.entity_type != &EntityType::ENDER_DRAGON
            && effects.iter().any(|effect| living.can_be_affected(effect))
            && dx * dx + dz * dz <= f64::from(radius * radius)
    }
}

impl EntityBase for AreaEffectCloudEntity {
    fn write_custom_nbt(&self, nbt: &mut NbtCompound) {
        let cloud = self.cloud();
        nbt.put_int("Age", cloud.age);
        nbt.put_int("Duration", cloud.duration);
        nbt.put_int("WaitTime", cloud.wait_time);
        nbt.put_int("ReapplicationDelay", cloud.reapplication_delay);
        nbt.put_int("DurationOnUse", cloud.duration_on_use);
        nbt.put_float("RadiusOnUse", cloud.radius_on_use);
        nbt.put_float("RadiusPerTick", cloud.radius_per_tick);
        nbt.put_float("Radius", cloud.radius);
        if let Some(particle) = &cloud.custom_particle {
            nbt.put_compound("custom_particle", particle.clone());
        }
        self.owner.write_nbt(nbt, "Owner");
        if let NbtTag::Compound(contents) = cloud.potion_contents.write_data()
            && !contents.is_empty()
        {
            nbt.put_compound("potion_contents", contents);
        }
        if cloud.potion_duration_scale != 1.0 {
            nbt.put_float("potion_duration_scale", cloud.potion_duration_scale);
        }
    }

    fn read_custom_nbt(&self, nbt: &NbtCompound) {
        let default = Cloud::default();
        let int = |key: &str, default| nbt.get_int(key).unwrap_or(default);
        let float = |key: &str, default| nbt.get_float(key).unwrap_or(default);
        let mut cloud = self.cloud();
        cloud.age = int("Age", 0);
        cloud.duration = int("Duration", default.duration);
        cloud.wait_time = int("WaitTime", default.wait_time);
        cloud.reapplication_delay = int("ReapplicationDelay", default.reapplication_delay);
        cloud.duration_on_use = int("DurationOnUse", default.duration_on_use);
        cloud.radius_on_use = float("RadiusOnUse", default.radius_on_use);
        cloud.radius_per_tick = float("RadiusPerTick", default.radius_per_tick);
        cloud.potion_duration_scale = float("potion_duration_scale", default.potion_duration_scale);
        cloud.custom_particle = nbt.get_compound("custom_particle").cloned();
        cloud.potion_contents = nbt
            .get("potion_contents")
            .and_then(PotionContentsImpl::read_data)
            .unwrap_or(default.potion_contents);
        drop(cloud);
        self.owner.set_uuid(nbt.get_uuid("Owner"));
        self.set_radius(float("Radius", default.radius));
    }

    fn init_data_tracker(&self) {
        let cloud = self.cloud();
        self.entity.set_synced_data(PARTICLE, cloud.particle());
        self.entity.set_synced_data(RADIUS, cloud.radius);
        self.entity.set_synced_data(WAITING, cloud.waiting);
    }

    #[expect(clippy::too_many_lines)]
    fn tick(&self, _caller: &dyn EntityBase, _server: &Server) {
        let mut cloud = self.cloud();
        cloud.age += 1;
        let age = cloud.age;
        if cloud.duration != INFINITE_DURATION && age - cloud.wait_time >= cloud.duration {
            drop(cloud);
            self.entity.remove_with_cause(EntityRemoveCause::Despawn);
            return;
        }
        let waiting = age < cloud.wait_time;
        if waiting != cloud.waiting {
            cloud.waiting = waiting;
            self.entity.set_synced_data(WAITING, waiting);
        }
        let radius_per_tick = cloud.radius_per_tick;
        drop(cloud);
        if waiting || !self.grow(radius_per_tick) || age % TICKS_BETWEEN_APPLICATIONS != 0 {
            return;
        }

        let mut cloud = self.cloud();
        cloud.victims.retain(|_, until| age < *until);
        let effects = cloud.effects();
        if effects.is_empty() {
            cloud.victims.clear();
            return;
        }
        let radius = cloud.radius;
        let (radius_on_use, duration_on_use) = (cloud.radius_on_use, cloud.duration_on_use);
        drop(cloud);

        let world = self.entity.world.load();
        let area = self.entity.bounding_box.load();
        let mut affected = living_in_cloud(&world, &area);
        if affected.is_empty() {
            return;
        }
        // As in vanilla, plugins hear of the cloud also when none of the entities in it qualify.
        // The event lists the entities the starting radius reaches; vanilla itself checks each
        // entity when its turn comes, against the radius `radiusOnUse` changed after the earlier
        // ones (below).
        let listed = world.plugin_event(|| {
            AreaEffectCloudApplyEvent::new(
                self.entity.entity_id,
                affected
                    .iter()
                    .filter(|target| {
                        !self
                            .cloud()
                            .victims
                            .contains_key(&target.get_entity().entity_id)
                            && self.can_affect(target.as_ref(), &effects, radius)
                    })
                    .map(|target| target.get_entity().entity_id)
                    .collect(),
            )
        });
        if let Some(event) = listed {
            if event.cancelled {
                return;
            }
            affected.retain(|target| {
                event
                    .affected_entities
                    .contains(&target.get_entity().entity_id)
            });
        }

        let owner = self.owner.get(&world);
        let source = EffectSource {
            direct: self,
            owner: owner.as_deref(),
        };
        for target in affected {
            // `!victims.containsKey && isAffectedByPotions && canBeAffected` and
            // `dist <= radius * radius` with the radius as it is now.
            if self
                .cloud()
                .victims
                .contains_key(&target.get_entity().entity_id)
                || !self.can_affect(target.as_ref(), &effects, self.radius())
            {
                continue;
            }
            let mut cloud = self.cloud();
            let until = age + cloud.reapplication_delay;
            cloud.victims.insert(target.get_entity().entity_id, until);
            drop(cloud);
            let Some(living) = target.get_living_entity() else {
                continue;
            };
            for effect in &effects {
                if !living.apply_instant_effect(
                    effect.effect_type,
                    effect.amplifier,
                    Some(0.5),
                    Some(source),
                ) {
                    living.add_effect_with_source(effect.clone(), Some(self));
                }
            }
            if !self.grow(radius_on_use) {
                return;
            }
            let mut cloud = self.cloud();
            if duration_on_use != 0 && cloud.duration != INFINITE_DURATION {
                cloud.duration += duration_on_use;
                if cloud.duration <= 0 {
                    drop(cloud);
                    self.entity.remove_with_cause(EntityRemoveCause::Despawn);
                    return;
                }
            }
        }
    }

    fn get_entity(&self) -> &Entity {
        &self.entity
    }

    fn get_living_entity(&self) -> Option<&crate::entity::living::LivingEntity> {
        None
    }

    fn cast_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// The living entities a cloud at `area` reaches, in the order it affects them: vanilla
/// `AreaEffectCloud.serverTick` walks one `getEntitiesOfClass(LivingEntity.class, box)` list,
/// players among the other entities in section order, so who comes first (and who is still
/// reached before the radius or duration runs out) does not depend on being a player.
pub(crate) fn living_in_cloud(world: &World, area: &BoundingBox) -> Vec<Arc<dyn EntityBase>> {
    let mut affected = world.get_all_at_box(area);
    affected.retain(|target| target.get_living_entity().is_some());
    affected
}

#[cfg(test)]
mod tests {
    use super::{Cloud, ParticleMeta};
    use pumpkin_data::particle::Particle;
    use pumpkin_nbt::{compound::NbtCompound, tag::NbtTag};

    /// Vanilla applies the cloud again to an entity that still has the effect once its
    /// `reapplicationDelay` is over (Paper fires `AreaEffectCloudApplyEvent` each time); only the
    /// victims map holds an entity back until then.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn entities_with_the_effect_get_it_again_after_the_delay()
    -> Result<(), Box<dyn std::error::Error>> {
        use super::AreaEffectCloudEntity;
        use crate::entity::ai::test_support::server;
        use crate::entity::mob::Mob;
        use crate::entity::{Entity, passive::cow::CowEntity};
        use pumpkin_data::data_component_impl::StatusEffectInstance;
        use pumpkin_data::dimension::Dimension;
        use pumpkin_data::effect::StatusEffect;
        use pumpkin_data::entity::EntityType;
        use pumpkin_util::math::vector3::Vector3;

        let folder = tempfile::tempdir()?;
        let server = server(&folder).await?;
        let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
        let pos = Vector3::new(0.5, 64.0, 0.5);
        let cow = CowEntity::new(Entity::new(world.clone(), pos, &EntityType::COW));
        world.spawn_entity_non_save(cow.clone());
        let mut cloud = Cloud {
            radius: 3.0,
            wait_time: 0,
            reapplication_delay: 20,
            duration: 600,
            ..Cloud::default()
        };
        cloud
            .potion_contents
            .custom_effects
            .push(StatusEffectInstance {
                effect_id: "minecraft:speed".into(),
                amplifier: 0,
                duration: 400,
                ambient: false,
                show_particles: true,
                show_icon: true,
            });
        let cloud = AreaEffectCloudEntity::create(
            Entity::new(world.clone(), pos, &EntityType::AREA_EFFECT_CLOUD),
            None,
            cloud,
        );
        let living = &cow.get_mob_entity().living_entity;
        let speed = || living.get_effect(&StatusEffect::SPEED).map(|e| e.duration);
        let shorten = || {
            if let Some(effect) = living
                .active_effects
                .lock()
                .unwrap()
                .get_mut(&&StatusEffect::SPEED)
            {
                effect.duration = 1;
            }
        };
        for age in 1..=30 {
            cloud.tick(cloud.as_ref(), &server);
            match age {
                5 => {
                    assert_eq!(speed(), Some(400), "applied at the first application tick");
                    shorten();
                }
                10 | 15 | 20 => assert_eq!(speed(), Some(1), "held back until age 5 + 20"),
                25 => assert_eq!(
                    speed(),
                    Some(400),
                    "applied again although it has the effect"
                ),
                _ => {}
            }
        }
        server.shutdown().await;
        Ok(())
    }

    #[test]
    fn effects_are_scaled_but_last_at_least_a_tick() {
        let effects = Cloud::dragon_breath(5.0, 200, 1).effects();
        assert_eq!((effects[0].duration, effects[0].amplifier), (1, 1));
    }

    #[test]
    fn particles_have_the_data_of_the_protocol() {
        let mut nbt = NbtCompound::new();
        nbt.put_string("type", "minecraft:dust".to_string());
        nbt.put(
            "color",
            NbtTag::List(vec![
                NbtTag::Float(1.0),
                NbtTag::Float(0.0),
                NbtTag::Float(1.0),
            ]),
        );
        nbt.put_float("scale", 2.0);
        let particle = ParticleMeta::from_nbt(&nbt).unwrap();
        assert_eq!(particle.particle_id.0, Particle::Dust as i32);
        assert_eq!(*particle.data, [0, 0xFF, 0, 0xFF, 0x40, 0, 0, 0]);
        nbt.put_string("type", "minecraft:block".to_string());
        assert!(ParticleMeta::from_nbt(&nbt).is_none());
    }
}
