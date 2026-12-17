//! Vanilla `EnderDragon` and `EnderDragonPart`.
//!
//! The logic lives in [`ai::DragonCore`]; this file connects it to the world in vanilla's order:
//! `LivingEntity.baseTick` (with the dragon's `tickDeath`), the ambient sound roll of
//! `Mob.baseTick`, then `aiStep` in two steps with the wing and head hits between them.

use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use pumpkin_data::damage::DamageType;
use pumpkin_data::entity::EntityType;
use pumpkin_data::fluid::Fluid;
use pumpkin_data::game_event::GameEvent;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::tag::{self, Taggable};
use pumpkin_data::world::WorldEvent;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_protocol::codec::var_int::VarInt;
use pumpkin_util::math::boundingbox::{BoundingBox, EntityDimensions};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::random::RandomImpl;
use pumpkin_world::chunk::ChunkHeightmapType;
use pumpkin_world::world::BlockFlags;

use crate::entity::ai::target_predicate::TargetPredicate;
use crate::entity::area_effect_cloud::{AreaEffectCloudEntity, Cloud};
use crate::entity::experience_orb::ExperienceOrbEntity;
use crate::entity::player::Player;
use crate::entity::projectile::dragon_fireball::DragonFireballEntity;
use crate::entity::{
    Entity, EntityBase,
    living::LivingEntity,
    mob::{Mob, MobEntity},
};
use crate::world::World;

pub mod ai;
pub mod flight_history;
pub mod path;
pub mod phase;

use ai::{
    Aabb, DragonCore, DragonEffect, DragonWorld, PART_BODY, PART_HEAD, PART_NECK, PART_SIZES,
    PlayerQuery, WallBlock,
};
use phase::{PhaseId, TargetInfo};

/// Vanilla `EnderDragonPart`: a hit box of the dragon with its own entity id.
pub struct EnderDragonPart {
    pub entity: Entity,
    pub dragon_uuid: uuid::Uuid,
    pub dragon_id: i32,
    /// The index in vanilla's `subEntities`.
    pub index: usize,
}

impl EnderDragonPart {
    #[must_use]
    pub fn new(entity: Entity, dragon_uuid: uuid::Uuid, dragon_id: i32, index: usize) -> Self {
        let (width, height) = PART_SIZES[index];
        entity.set_default_dimensions(EntityDimensions::new(width, height, height * 0.85));
        Self {
            entity,
            dragon_uuid,
            dragon_id,
            index,
        }
    }

    fn dragon(&self) -> Option<Arc<dyn EntityBase>> {
        self.entity
            .world
            .load()
            .get_entity_by_id(self.dragon_id)
            .filter(|dragon| dragon.get_entity().entity_uuid == self.dragon_uuid)
    }
}

impl EntityBase for EnderDragonPart {
    fn get_entity(&self) -> &Entity {
        &self.entity
    }

    /// Vanilla `EnderDragonPart.hurtServer`: the dragon takes the hit for this part.
    fn damage_with_context(
        &self,
        _caller: &dyn EntityBase,
        amount: f32,
        damage_type: DamageType,
        position: Option<Vector3<f64>>,
        source: Option<&dyn EntityBase>,
        cause: Option<&dyn EntityBase>,
    ) -> bool {
        let Some(dragon) = self.dragon() else {
            return false;
        };
        let Some(dragon_entity) = dragon.cast_any().downcast_ref::<EnderDragonEntity>() else {
            return false;
        };
        dragon_entity.hurt_part(self.index, amount, damage_type, position, source, cause)
    }

    fn cast_any(&self) -> &dyn std::any::Any {
        self
    }

    fn get_living_entity(&self) -> Option<&LivingEntity> {
        None
    }

    /// Vanilla `isPickable`.
    fn can_hit(&self) -> bool {
        true
    }
}

pub struct EnderDragonEntity {
    pub mob_entity: MobEntity,
    pub parts: Vec<Arc<EnderDragonPart>>,
    core: Mutex<DragonCore>,
    /// The sitting phase's flame cloud.
    flame: Mutex<Option<Weak<dyn EntityBase>>>,
}

/// The fight as the dragon sees it at the start of a step.
#[derive(Clone, Copy)]
struct FightInfo {
    alive_crystals: i32,
    previously_killed: bool,
}

impl EnderDragonEntity {
    pub fn new(entity: Entity) -> Arc<Self> {
        entity.no_physics.store(true, Relaxed);
        let base_id = entity.entity_id;
        let dragon_uuid = entity.entity_uuid;
        let world = entity.world.load_full();
        let pos = entity.pos.load();

        // The ids `base_id + 1 ..= base_id + 8` were reserved with the dragon's own id
        // (`Entity::from_uuid`, like vanilla's `ENTITY_COUNTER.getAndAdd(9)`).
        let mut parts = Vec::new();
        for index in 0..8 {
            let part_entity = Entity::from_uuid_with_id(
                base_id + 1 + index as i32,
                uuid::Uuid::new_v4(),
                world.clone(),
                pos,
                &EntityType::ENDER_DRAGON,
            );
            parts.push(Arc::new(EnderDragonPart::new(
                part_entity,
                dragon_uuid,
                base_id,
                index,
            )));
        }
        // They enter `dragonParts` with the dragon (`World::on_tracking_start`), not here.

        let mob_entity = MobEntity::new(entity);
        let max_health = mob_entity.living_entity.get_max_health();
        let dragon = Self {
            mob_entity,
            parts,
            core: Mutex::new(DragonCore::new(rand::random(), pos, max_health)),
            flame: Mutex::new(None),
        };
        // The constructor's phase.
        dragon.flush();
        Arc::new(dragon)
    }

    fn core(&self) -> MutexGuard<'_, DragonCore> {
        self.core.lock().unwrap_or_else(PoisonError::into_inner)
    }

    const fn entity(&self) -> &Entity {
        &self.mob_entity.living_entity.entity
    }

    /// The current phase (vanilla `getPhaseManager().getCurrentPhase().getPhase()`).
    pub fn phase(&self) -> PhaseId {
        self.core().phase()
    }

    /// Vanilla `getPhaseManager().setPhase`.
    pub fn set_phase(&self, phase: PhaseId) {
        self.core().set_phase(phase);
        self.flush();
    }

    /// Vanilla `setFightOrigin`.
    pub fn set_fight_origin(&self, origin: BlockPos) {
        self.core().fight_origin = origin;
    }

    /// Vanilla `getPhaseManager().getPhase(CHARGING_PLAYER).setTarget`.
    pub fn set_charge_target(&self, target: Vector3<f64>) {
        self.core().phases.charge.target_location = Some(target);
    }

    /// Seeds the dragon's own random (vanilla `getRandom().setSeed`), for tests.
    pub fn set_random_seed(&self, seed: u64) {
        self.core().random = pumpkin_util::random::legacy_rand::LegacyRand::from_seed(seed);
    }

    fn fight_info(&self, world: &World) -> Option<FightInfo> {
        let fight = world.dragon_fight.as_ref()?;
        let fight = fight.lock().ok()?;
        (fight.dragon_uuid == Some(self.entity().entity_uuid)).then(|| FightInfo {
            alive_crystals: fight.alive_crystals,
            previously_killed: fight.previously_killed,
        })
    }

    /// Copies what the logic reads from the entity.
    fn load(&self, core: &mut DragonCore, fight: Option<FightInfo>) {
        let entity = self.entity();
        let living = &self.mob_entity.living_entity;
        core.pos = entity.pos.load();
        core.delta = entity.velocity.load();
        core.y_rot = entity.yaw.load();
        core.x_rot = entity.pitch.load();
        core.tick_count = entity.tick_count.load(Relaxed);
        core.health = living.health.load();
        core.max_health = living.get_max_health();
        core.no_ai = self.mob_entity.is_no_ai();
        core.hurt_recently = living.was_hurt_recently();
        core.has_fight = fight.is_some();
        core.first_kill = fight.is_some_and(|fight| !fight.previously_killed);
        core.mob_drops = entity.world.load().level_info.load().game_rules.mob_drops;
    }

    /// Copies the logic's movement back to the entity.
    fn store(&self, core: &DragonCore) {
        let entity = self.entity();
        entity.velocity.store(core.delta);
        entity.set_pos(core.pos);
        entity.yaw.store(core.y_rot);
        entity.body_yaw.store(core.y_rot);
        entity.head_yaw.store(core.y_rot);
    }

    /// Applies the queued effects with the logic unlocked.
    fn flush(&self) {
        loop {
            let effects = std::mem::take(&mut self.core().effects);
            if effects.is_empty() {
                return;
            }
            for effect in effects {
                self.apply(effect);
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    fn apply(&self, effect: DragonEffect) {
        let entity = self.entity();
        let world = entity.world.load_full();
        let living = &self.mob_entity.living_entity;
        match effect {
            DragonEffect::Flap => entity.emit_own_game_event(self, GameEvent::Flap),
            DragonEffect::AmbientSound { pitch } => {
                living.make_sound(
                    Sound::EntityEnderDragonAmbient,
                    SoundCategory::Hostile,
                    5.0,
                    pitch,
                );
            }
            DragonEffect::Heal(amount) => living.heal_for(amount, "ENDER_CRYSTAL", false),
            DragonEffect::SetHealth(health) => living.set_health(health),
            DragonEffect::PhaseChanged { from, to } => {
                entity.set_synced_data(
                    pumpkin_data::tracked_data::ender_dragon::DATA_PHASE,
                    VarInt(to.id()),
                );
                if let Some(from) = from {
                    self.fire_change_phase_event(&world, from, to);
                }
            }
            DragonEffect::KnockBack {
                area,
                body,
                sitting,
            } => {
                let xm = f64::midpoint(body.min.x, body.max.x);
                let zm = f64::midpoint(body.min.z, body.max.z);
                for target in self.entities_in(&world, &area) {
                    let Some(target_living) = target.get_living_entity() else {
                        continue;
                    };
                    let target_entity = target.get_entity();
                    let pos = target_entity.pos.load();
                    let xd = pos.x - xm;
                    let zd = pos.z - zm;
                    let dd = (xd * xd + zd * zd).max(0.1);
                    target_entity.add_velocity(Vector3::new(
                        xd / dd * 4.0,
                        f64::from(0.2f32),
                        zd / dd * 4.0,
                    ));
                    if !sitting
                        && target_living.get_last_hurt_by_mob_timestamp()
                            < target_entity.tick_count.load(Relaxed) - 2
                    {
                        self.mob_attack(target.as_ref(), 5.0);
                    }
                }
            }
            DragonEffect::HurtIn { area } => {
                for target in self.entities_in(&world, &area) {
                    if target.get_living_entity().is_some() {
                        self.mob_attack(target.as_ref(), 10.0);
                    }
                }
            }
            DragonEffect::LevelEvent { pos, data, .. } => {
                world.sync_world_event(WorldEvent::ParticlesDragonBlockBreak, pos, data);
            }
            DragonEffect::Fireball { start, direction } => {
                let fireball_entity =
                    Entity::new(world.clone(), start, &EntityType::DRAGON_FIREBALL);
                let fireball = DragonFireballEntity::new_shot(fireball_entity, entity, direction);
                if !entity.is_silent() {
                    world.sync_world_event(
                        WorldEvent::SoundDragonFireball,
                        entity.block_pos.load(),
                        0,
                    );
                }
                world.spawn_entity(Arc::new(fireball));
            }
            DragonEffect::SpawnFlame { pos } => {
                let cloud_entity = Entity::new(world.clone(), pos, &EntityType::AREA_EFFECT_CLOUD);
                let cloud = AreaEffectCloudEntity::create(
                    cloud_entity,
                    Some(entity),
                    Cloud::dragon_breath(5.0, 200, 0),
                );
                *self.flame.lock().unwrap_or_else(PoisonError::into_inner) =
                    Some(Arc::downgrade(&cloud));
                world.spawn_entity(cloud);
            }
            DragonEffect::DiscardFlame => {
                let flame = self
                    .flame
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .take();
                if let Some(flame) = flame.and_then(|flame| flame.upgrade()) {
                    flame.get_entity().remove();
                }
            }
            DragonEffect::UpdateFight => {
                if let Some(fight) = &world.dragon_fight
                    && let Ok(mut fight) = fight.lock()
                {
                    let custom_name = entity.custom_name.load();
                    fight.update_dragon(
                        &world,
                        entity.entity_uuid,
                        living.health.load(),
                        living.get_max_health(),
                        custom_name.as_ref().as_ref(),
                    );
                }
            }
            DragonEffect::Parts(positions) => {
                for (part, pos) in self.parts.iter().zip(positions) {
                    part.entity.set_pos(pos);
                }
            }
            DragonEffect::Experience(amount) => {
                if amount > 0 {
                    ExperienceOrbEntity::spawn_with_direction(
                        &world,
                        entity.pos.load(),
                        Vector3::new(0.0, 0.0, 0.0),
                        amount as u32,
                    );
                }
            }
            DragonEffect::DeathSound => {
                if !entity.is_silent() {
                    world.sync_global_world_event(
                        WorldEvent::SoundDragonDeath,
                        entity.block_pos.load(),
                        0,
                    );
                }
            }
            DragonEffect::Died => {
                if let Some(fight) = &world.dragon_fight
                    && self.fight_info(&world).is_some()
                {
                    crate::world::dragon_fight::DragonFight::set_dragon_killed(
                        fight,
                        &world,
                        entity.entity_uuid,
                    );
                }
                // Paper `EnderDragon.tickDeath`: remove(KILLED, DEATH).
                entity.remove_with_cause(crate::entity::EntityRemoveCause::Death);
                entity.emit_own_game_event(self, GameEvent::EntityDie);
            }
        }
    }

    /// Paper's `EnderDragonChangePhaseEvent` of `EnderDragonPhaseManager.setPhase`, fired when
    /// the change is applied (the logic is unlocked here, so a listener may read or set the
    /// phase). Without a listener nothing changes. A cancel puts the old phase back and a
    /// listener's new phase replaces the new one, each by one more `setPhase` that fires no
    /// event. Deviation from Paper: the logic already ran the new phase's `begin` (and the rest
    /// of the tick) before the listener answered, and a cancel begins the old phase again
    /// instead of keeping it ended.
    fn fire_change_phase_event(&self, world: &Arc<World>, from: PhaseId, to: PhaseId) {
        use crate::plugin::api::events::entity::ender_dragon_change_phase::EnderDragonChangePhaseEvent;
        let entity_id = self.entity().entity_id;
        let Some(event) = world.plugin_event(|| {
            EnderDragonChangePhaseEvent::new(
                entity_id,
                from.bukkit_name().to_string(),
                to.bukkit_name().to_string(),
            )
        }) else {
            return;
        };
        let target = if event.cancelled {
            from
        } else {
            PhaseId::from_bukkit_name(&event.new_phase).unwrap_or(to)
        };
        if target == to {
            return;
        }
        let mut core = self.core();
        if core.phase() != to {
            // A later change of this tick already moved on; leave it.
            return;
        }
        let queued = core.effects.len();
        core.set_phase(target);
        for effect in &mut core.effects[queued..] {
            if let DragonEffect::PhaseChanged { from, .. } = effect {
                *from = None;
            }
        }
    }

    /// `level.getEntities(this, area, NO_CREATIVE_OR_SPECTATOR)`: the section walk, then the parts
    /// of other dragons.
    fn entities_in(&self, world: &Arc<World>, area: &Aabb) -> Vec<Arc<dyn EntityBase>> {
        let bb = BoundingBox::new(area.min, area.max);
        world.get_entities_and_parts(Some(self), &bb, |target| {
            target
                .get_player()
                .is_none_or(|player| !player.is_spectator() && !player.is_creative())
        })
    }

    /// A `mobAttack` hit with the post-attack enchantment effects.
    fn mob_attack(&self, target: &dyn EntityBase, damage: f32) {
        target.damage_with_context(
            target,
            damage,
            DamageType::MOB_ATTACK,
            None,
            Some(self),
            Some(self),
        );
        crate::enchantment::EnchantmentHelper::on_post_attack(
            self,
            target,
            ItemStack::EMPTY,
            DamageType::MOB_ATTACK,
        );
    }

    /// Vanilla `hurt(level, part, source, damage)`.
    pub fn hurt_part(
        &self,
        part: usize,
        amount: f32,
        damage_type: DamageType,
        position: Option<Vector3<f64>>,
        source: Option<&dyn EntityBase>,
        cause: Option<&dyn EntityBase>,
    ) -> bool {
        // The sitting phases' `onHurt`: arrows and wind charges only set themselves on fire.
        let ignites = self.core().is_sitting()
            && source.is_some_and(|direct| {
                let kind = direct.get_entity().entity_type;
                [
                    &EntityType::ARROW,
                    &EntityType::SPECTRAL_ARROW,
                    &EntityType::TRIDENT,
                    &EntityType::WIND_CHARGE,
                    &EntityType::BREEZE_WIND_CHARGE,
                ]
                .contains(&kind)
            });
        if ignites && let Some(direct) = source {
            direct.set_on_fire_for(1.0);
        }
        let Some(damage) = self.core().damage_for_part(part, amount, ignites) else {
            return false;
        };
        let by_player = cause.or(source).is_some_and(|e| e.get_player().is_some());
        if by_player || damage_type.has_tag(&tag::DamageType::MINECRAFT_ALWAYS_HURTS_ENDER_DRAGONS)
        {
            let living = &self.mob_entity.living_entity;
            let before = living.health.load();
            living.damage_with_context(self, damage, damage_type, position, source, cause);
            let after = living.health.load();
            let mut core = self.core();
            core.max_health = living.get_max_health();
            core.health = after;
            core.after_really_hurt(before, after);
            drop(core);
            self.flush();
        }
        true
    }

    /// Vanilla `onCrystalDestroyed` (of the dragon), called by the fight.
    pub fn on_crystal_destroyed(
        &self,
        world: &Arc<World>,
        crystal_id: i32,
        crystal_pos: BlockPos,
        cause: Option<&dyn EntityBase>,
    ) {
        let player = cause.and_then(EntityBase::get_player).map_or_else(
            || {
                let center = Vector3::new(
                    f64::from(crystal_pos.0.x),
                    f64::from(crystal_pos.0.y),
                    f64::from(crystal_pos.0.z),
                );
                let predicate = TargetPredicate::create_attackable()
                    .set_base_max_distance(64.0)
                    .ignore_visibility();
                nearest_matching(world, None, &predicate, center)
            },
            |player| world.get_player_by_id(player.entity_id()),
        );
        let nearest = self.core().nearest_crystal == Some(crystal_id);
        if nearest {
            let crystal = world.get_entity_by_id(crystal_id);
            self.hurt_part(
                PART_HEAD,
                10.0,
                DamageType::EXPLOSION,
                None,
                crystal.as_deref(),
                player.as_deref().map(|p| p as &dyn EntityBase),
            );
        }
        let attackable = player
            .as_ref()
            .is_some_and(|player| Mob::can_attack(self, player.as_ref()));
        let target = player.as_ref().map(|player| target_info(player.as_ref()));
        let fight = self.fight_info(world);
        let env = LiveWorld {
            world,
            dragon: self,
            fight,
        };
        let mut core = self.core();
        self.load(&mut core, fight);
        core.phase_on_crystal_destroyed(&env, target, attackable);
        drop(core);
        self.flush();
    }

    /// The dragon's whole tick after `Entity.baseTick`: `tickDeath`, the ambient sound roll
    /// and `aiStep`.
    fn dragon_step(&self) {
        let world = self.entity().world.load_full();
        let fight = self.fight_info(&world);
        let env = LiveWorld {
            world: &world,
            dragon: self,
            fight,
        };

        // `LivingEntity.baseTick`: the dragon's own `tickDeath`.
        if self.mob_entity.living_entity.health.load() <= 0.0 {
            let mut core = self.core();
            self.load(&mut core, fight);
            core.tick_death();
            self.store(&core);
            drop(core);
            self.flush();
            if self.entity().removed.load(Relaxed) {
                return;
            }
        }

        // `Mob.baseTick`: the ambient sound.
        let mob = &self.mob_entity;
        if mob.living_entity.health.load() > 0.0 && !mob.living_entity.dead.load(Relaxed) {
            let time = mob.ambient_sound_time.fetch_add(1, Relaxed);
            let mut core = self.core();
            if core.random.next_bounded_i32(1000) < time {
                Mob::reset_ambient_sound_time(self);
                let pitch = core.voice_pitch();
                core.effects.push(DragonEffect::AmbientSound { pitch });
            }
        }
        self.flush();

        // `aiStep` up to the wing knockback and the head hits.
        let go_on = {
            let mut core = self.core();
            self.load(&mut core, fight);
            let go_on = core.ai_step_start(&env);
            self.store(&core);
            go_on
        };
        self.flush();
        if !go_on || self.entity().removed.load(Relaxed) {
            return;
        }

        // The rest: head, neck, tail and the walls.
        let mut core = self.core();
        self.load(&mut core, fight);
        core.ai_step_parts();
        let mut remove = |pos: BlockPos| remove_block(&world, pos);
        let head = core.check_walls(&env, PART_HEAD, &mut remove);
        let neck = core.check_walls(&env, PART_NECK, &mut remove);
        let body = core.check_walls(&env, PART_BODY, &mut remove);
        core.in_wall = head | neck | body;
        core.ai_step_end();
        drop(core);
        self.flush();
    }
}

/// Vanilla `level.removeBlock(pos, false)`: the block's fluid stays.
fn remove_block(world: &Arc<World>, pos: BlockPos) -> bool {
    let replacement = Fluid::fluid_state_of(world.get_block_state_id(&pos))
        .1
        .block_state_id;
    world.set_block_state(&pos, replacement, BlockFlags::NOTIFY_ALL) != replacement
}

fn target_info(target: &dyn EntityBase) -> TargetInfo {
    let entity = target.get_entity();
    TargetInfo {
        id: entity.entity_id,
        pos: entity.pos.load(),
        height: entity.entity_dimension.load().height,
    }
}

/// Vanilla `level.getNearestPlayer(conditions, source, x, y, z)`: the first nearest in the
/// level's player order.
fn nearest_matching(
    world: &World,
    source: Option<&dyn EntityBase>,
    conditions: &TargetPredicate,
    center: Vector3<f64>,
) -> Option<Arc<Player>> {
    let mut best: Option<(f64, Arc<Player>)> = None;
    for player in world.players.load().iter() {
        if !conditions.test(world, source, player.as_ref()) {
            continue;
        }
        let dist = player
            .get_entity()
            .pos
            .load()
            .squared_distance_to_vec(&center);
        if best.as_ref().is_none_or(|(best, _)| dist < *best) {
            best = Some((dist, Arc::clone(player)));
        }
    }
    best.map(|(_, player)| player)
}

/// The live world as the dragon's logic reads it.
struct LiveWorld<'a> {
    world: &'a Arc<World>,
    dragon: &'a EnderDragonEntity,
    fight: Option<FightInfo>,
}

impl DragonWorld for LiveWorld<'_> {
    fn height_no_leaves(&self, x: i32, z: i32) -> i32 {
        self.world
            .get_heightmap_height(ChunkHeightmapType::MotionBlockingNoLeaves, x, z)
            + 1
    }

    fn height_motion_blocking(&self, x: i32, z: i32) -> i32 {
        self.world
            .get_heightmap_height(ChunkHeightmapType::MotionBlocking, x, z)
            + 1
    }

    fn alive_crystals(&self) -> Option<i32> {
        self.fight.map(|fight| fight.alive_crystals)
    }

    fn nearest_player(&self, query: PlayerQuery, x: f64, y: f64, z: f64) -> Option<TargetInfo> {
        let mut conditions = TargetPredicate::create_attackable();
        match query {
            PlayerQuery::NearEgg => conditions = conditions.ignore_visibility(),
            PlayerQuery::SittingScan => {
                conditions = conditions.set_base_max_distance(20.0);
                let dragon_y = self.dragon.entity().pos.load().y;
                conditions.set_predicate(move |target, _| {
                    (target.entity.pos.load().y - dragon_y).abs() <= 10.0
                });
            }
            PlayerQuery::SittingCharge => conditions = conditions.set_base_max_distance(150.0),
        }
        nearest_matching(
            self.world,
            Some(self.dragon),
            &conditions,
            Vector3::new(x, y, z),
        )
        .map(|player| target_info(player.as_ref()))
    }

    fn target(&self, id: i32) -> Option<TargetInfo> {
        self.world
            .get_entity_by_id(id)
            .map(|target| target_info(target.as_ref()))
    }

    fn has_line_of_sight(&self, target: &TargetInfo) -> bool {
        self.world
            .get_entity_by_id(target.id)
            .is_some_and(|target| Mob::has_line_of_sight(self.dragon, target.get_entity()))
    }

    fn crystal_removed(&self, id: i32) -> bool {
        self.world
            .get_entity_by_id(id)
            .is_none_or(|crystal| crystal.get_entity().removed.load(Relaxed))
    }

    fn crystals_in(&self, area: &Aabb) -> Vec<(i32, Vector3<f64>)> {
        let bb = BoundingBox::new(area.min, area.max);
        self.world
            .get_entities_of_type_at_box(&bb, |kind| kind == &EntityType::END_CRYSTAL)
            .into_iter()
            .map(|crystal| {
                let entity = crystal.get_entity();
                (entity.entity_id, entity.pos.load())
            })
            .collect()
    }

    fn wall_block(&self, pos: BlockPos) -> WallBlock {
        let (block, state) = self.world.get_block_and_state(&pos);
        if state.is_air() || block.has_tag(&tag::Block::MINECRAFT_DRAGON_TRANSPARENT) {
            WallBlock::Passable
        } else if block.has_tag(&tag::Block::MINECRAFT_DRAGON_IMMUNE) {
            WallBlock::Immune
        } else {
            WallBlock::Breakable
        }
    }

    fn mob_griefing(&self) -> bool {
        self.world.level_info.load().game_rules.mob_griefing
    }

    fn is_empty_block(&self, pos: BlockPos) -> bool {
        self.world.get_block_state(&pos).is_air()
    }
}

impl Mob for EnderDragonEntity {
    fn is_monster_class(&self) -> bool {
        false
    }

    fn get_mob_entity(&self) -> &MobEntity {
        &self.mob_entity
    }

    /// The dragon's ambient sound uses its own random, in [`Self::dragon_step`].
    fn tick_ambient_sound(&self) {}

    fn custom_living_step(&self, _caller: &dyn EntityBase) -> bool {
        self.dragon_step();
        true
    }

    fn has_own_tick_death(&self) -> bool {
        true
    }

    /// Vanilla `EnderDragon.isPickable`: false, projectiles and the crosshair hit its parts.
    fn mob_can_hit(&self) -> bool {
        false
    }

    /// Vanilla `handleKillingBlow`: a flying dragon goes into its dying phase with 1 health.
    fn on_die(&self, _source: Option<&dyn EntityBase>) {
        let dying = self.core().handle_killing_blow();
        if dying {
            let living = &self.mob_entity.living_entity;
            living.set_health(1.0);
            living.dead.store(false, Relaxed);
            self.flush();
        }
    }

    fn mob_hurt_server(
        &self,
        amount: f32,
        damage_type: DamageType,
        position: Option<Vector3<f64>>,
        source: Option<&dyn EntityBase>,
        cause: Option<&dyn EntityBase>,
    ) -> Option<bool> {
        Some(self.hurt_part(PART_BODY, amount, damage_type, position, source, cause))
    }

    fn get_mob_gravity(&self) -> f64 {
        0.0
    }

    /// Vanilla `EnderDragon.checkDespawn` does nothing.
    fn remove_when_far_away(&self, _distance_sq: f64) -> bool {
        false
    }

    fn mob_write_nbt(&self, nbt: &mut NbtCompound) {
        let core = self.core();
        nbt.put_int("DragonPhase", core.phase().id());
        nbt.put_int("DragonDeathTime", core.dragon_death_time);
        nbt.put_float("sitting_damage_received", core.sitting_damage_received);
    }

    fn mob_read_nbt(&self, nbt: &NbtCompound) {
        let mut core = self.core();
        if let Some(phase) = nbt.get_numeric_int("DragonPhase") {
            core.set_phase(PhaseId::from_id(phase));
        }
        core.dragon_death_time = nbt.get_numeric_int("DragonDeathTime").unwrap_or(0);
        core.sitting_damage_received = nbt
            .get_numeric_float("sitting_damage_received")
            .unwrap_or(0.0);
        drop(core);
        self.flush();
    }
}

#[cfg(test)]
mod change_phase_event_tests {
    use std::sync::{Arc, Mutex, PoisonError};

    use pumpkin_data::dimension::Dimension;
    use pumpkin_data::entity::EntityType;
    use pumpkin_util::math::vector3::Vector3;

    use super::EnderDragonEntity;
    use super::phase::PhaseId;
    use crate::entity::Entity;
    use crate::plugin::api::events::EventPriority;
    use crate::plugin::api::events::entity::ender_dragon_change_phase::EnderDragonChangePhaseEvent;
    use crate::plugin::{BoxFuture, EventRwHandler};
    use crate::server::Server;

    /// What a listener does with the event.
    #[derive(Clone, Copy)]
    enum Reply {
        Keep,
        Cancel,
        Set(&'static str),
    }

    struct Phases {
        seen: Mutex<Vec<(i32, String, String)>>,
        reply: Mutex<Reply>,
    }

    impl EventRwHandler<EnderDragonChangePhaseEvent> for Phases {
        fn handle<'a>(
            &'a self,
            _server: &'a Arc<Server>,
            event: &'a mut EnderDragonChangePhaseEvent,
        ) -> BoxFuture<'a, ()> {
            Box::pin(async move {
                self.seen
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push((
                        event.entity_id,
                        event.current_phase.clone(),
                        event.new_phase.clone(),
                    ));
                match *self.reply.lock().unwrap_or_else(PoisonError::into_inner) {
                    Reply::Keep => {}
                    Reply::Cancel => event.cancelled = true,
                    Reply::Set(phase) => event.new_phase = phase.into(),
                }
            })
        }
    }

    /// Paper `EnderDragonPhaseManager.setPhase`: current and new phase as Bukkit names, no event
    /// for the same phase, a cancel keeps the old phase, `setNewPhase` is the phase the dragon
    /// gets, and the listener's answer fires no second event.
    #[tokio::test(flavor = "multi_thread")]
    async fn phase_changes_fire_paper_events() {
        let folder = tempfile::tempdir().expect("temp dir");
        let server = crate::entity::ai::test_support::server(&folder)
            .await
            .expect("server");
        let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
        let phases = Arc::new(Phases {
            seen: Mutex::new(Vec::new()),
            reply: Mutex::new(Reply::Keep),
        });
        server
            .plugin_manager
            .register_blocking::<EnderDragonChangePhaseEvent, _>(
                phases.clone(),
                EventPriority::Normal,
                None,
            );
        let dragon = EnderDragonEntity::new(Entity::new(
            world.clone(),
            Vector3::new(0.5, 100.0, 0.5),
            &EntityType::ENDER_DRAGON,
        ));
        let id = dragon.mob_entity.living_entity.entity.entity_id;
        let take =
            || std::mem::take(&mut *phases.seen.lock().unwrap_or_else(PoisonError::into_inner));
        let reply = |r| *phases.reply.lock().unwrap_or_else(PoisonError::into_inner) = r;
        let ev = |from: &str, to: &str| vec![(id, from.to_string(), to.to_string())];
        // The constructor's phase (vanilla: HOVERING) fires nothing.
        assert!(take().is_empty());
        assert_eq!(dragon.phase(), PhaseId::Hover);

        dragon.set_phase(PhaseId::StrafePlayer);
        assert_eq!(take(), ev("HOVER", "STRAFING"));
        assert_eq!(dragon.phase(), PhaseId::StrafePlayer);

        dragon.set_phase(PhaseId::StrafePlayer);
        assert!(take().is_empty());

        reply(Reply::Cancel);
        dragon.set_phase(PhaseId::ChargingPlayer);
        assert_eq!(take(), ev("STRAFING", "CHARGE_PLAYER"));
        assert_eq!(dragon.phase(), PhaseId::StrafePlayer);

        reply(Reply::Set("HOVER"));
        dragon.set_phase(PhaseId::HoldingPattern);
        assert_eq!(take(), ev("STRAFING", "CIRCLING"));
        assert_eq!(dragon.phase(), PhaseId::Hover);

        reply(Reply::Keep);
        dragon.set_phase(PhaseId::LandingApproach);
        assert_eq!(take(), ev("HOVER", "FLY_TO_PORTAL"));
        assert_eq!(dragon.phase(), PhaseId::LandingApproach);
        server.shutdown().await;
    }
}

// At the end of the file: the stamp audit stops reading a file at its first test module.
#[cfg(test)]
mod replay_tests;
