use super::{Entity, EntityBase, living::LivingEntity, projectile::owner::EntityReference};
use crate::plugin::api::events::entity::explosion_prime::ExplosionPrimeEvent;
use crate::server::Server;
use crate::world::{Explosion, ExplosionDamageCalculator, ExplosionInteraction, World};
use core::f32;
use crossbeam::atomic::AtomicCell;
use pumpkin_data::entity::EntityType;
use pumpkin_data::{Block, BlockStateId};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_protocol::codec::var_int::VarInt;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::block::BlockStateCodec;
use std::{
    f64::consts::TAU,
    sync::{
        Arc,
        atomic::{
            AtomicBool, AtomicU32,
            Ordering::{self, Relaxed},
        },
    },
};

/// Vanilla `Entity.getAirDrag`, applied every tick.
const AIR_DRAG: f32 = 0.98;

/// Vanilla `PrimedTnt.USED_PORTAL_DAMAGE_CALCULATOR`.
///
/// TNT that teleported spares nether portal
/// blocks (they neither explode nor slow the rays). Otherwise the plain calculator; vanilla
/// does not use the entity-based one here.
pub struct UsedPortalDamageCalculator;

impl ExplosionDamageCalculator for UsedPortalDamageCalculator {
    fn get_block_explosion_resistance(
        &self,
        _explosion: &Explosion,
        _world: &World,
        _pos: &BlockPos,
        block: &Block,
        fluid: &pumpkin_data::fluid::FluidState,
    ) -> Option<f32> {
        if block.id == Block::NETHER_PORTAL.id || (block.default_state.is_air() && fluid.is_empty) {
            None
        } else {
            Some(fluid.blast_resistance.max(block.blast_resistance))
        }
    }

    fn should_block_explode(
        &self,
        _explosion: &Explosion,
        _world: &World,
        _pos: &BlockPos,
        block: &Block,
        _power: f32,
    ) -> bool {
        block.id != Block::NETHER_PORTAL.id
    }
}

// TODO: `owner` (igniter, projectile owner or explosion source): NBT, kill credit, damage source.
pub struct TNTEntity {
    entity: Entity,
    power: AtomicCell<f32>,
    fuse: AtomicU32,
    block_state: AtomicCell<BlockStateId>,
    /// Vanilla `PrimedTnt.usedPortal`: set by every teleport, not saved.
    used_portal: AtomicBool,
    /// Whoever lit it, credited for the explosion.
    pub owner: EntityReference,
}

impl TNTEntity {
    /// Vanilla `PrimedTnt.DEFAULT_FUSE_TIME`.
    pub const DEFAULT_FUSE: u32 = 80;
    /// Vanilla `PrimedTnt.DEFAULT_EXPLOSION_POWER`.
    pub const DEFAULT_POWER: f32 = 4.0;

    pub const fn new(mut entity: Entity, power: f32, fuse: u32) -> Self {
        entity.blocks_building = true;
        Self {
            entity,
            power: AtomicCell::new(power),
            fuse: AtomicU32::new(fuse),
            block_state: AtomicCell::new(Block::TNT.default_state.id),
            used_portal: AtomicBool::new(false),
            owner: EntityReference::none(),
        }
    }

    /// Vanilla `PrimedTnt.usedPortal`.
    pub fn used_portal(&self) -> bool {
        self.used_portal.load(Relaxed)
    }

    /// Vanilla `PrimedTnt.explode` (the caller removes the entity afterwards).
    fn explode(&self, caller: &dyn EntityBase) {
        let entity = &self.entity;
        let world = entity.world.load_full();
        // Plugins look the entity up, so it stays in the world until after the explosion,
        // which ignores its source.
        if world.level_info.load().game_rules.tnt_explodes
            && let Some((power, fire)) =
                ExplosionPrimeEvent::ask(&world, entity, self.power.load(), false)
        {
            // Vanilla `PrimedTnt.explode`: `getY(0.0625)`.
            let pos = entity.pos.load();
            let y = f64::from(entity.entity_type.dimension[1]).mul_add(0.0625, pos.y);
            let mut explosion = Explosion::new(
                power,
                Vector3::new(pos.x, y, pos.z),
                world.get_block_interaction(ExplosionInteraction::Tnt),
            )
            .with_source(caller)
            .with_fire(fire);
            if self.used_portal() {
                explosion = explosion.with_damage_calculator(Arc::new(UsedPortalDamageCalculator));
            }
            world.run_explosion(&explosion);
        }
    }

    pub(crate) fn is_about_to_explode(&self) -> bool {
        self.fuse.load(Relaxed) <= 1
    }

    /// Vanilla primed-TNT constructor: block centre plus the random launch impulse.
    pub fn primed(
        world: &Arc<World>,
        position: &BlockPos,
        fuse: u32,
        owner: Option<&Entity>,
    ) -> Arc<Self> {
        let pos = Vector3::new(
            f64::from(position.0.x) + 0.5,
            f64::from(position.0.y),
            f64::from(position.0.z) + 0.5,
        );
        let entity = Entity::new(world.clone(), pos, &EntityType::TNT);
        // TODO: vanilla rolls from `level.random`; same odds, not seed-reproducible.
        let rot = rand::random::<f64>() * TAU;
        entity
            .velocity
            .store(Vector3::new(-rot.sin() * 0.02, 0.2, -rot.cos() * 0.02));
        let tnt = Self::new(entity, Self::DEFAULT_POWER, fuse);
        tnt.owner.set_uuid(owner.map(|owner| owner.entity_uuid));
        Arc::new(tnt)
    }

    /// Vanilla `PrimedTnt.getRandomShortFuse`.
    #[must_use]
    pub fn random_short_fuse(fuse: u32) -> u32 {
        rand::random_range(0..(fuse / 4).max(1)) + fuse / 8
    }
}

impl EntityBase for TNTEntity {
    fn can_hit(&self) -> bool {
        !self.get_entity().is_removed()
    }

    /// Vanilla `PrimedTnt.addAdditionalSaveData`. Without it a chunk reload resets a
    /// nearly-detonated fuse and the TNT explodes late.
    fn write_custom_nbt(&self, nbt: &mut NbtCompound) {
        nbt.put_short("fuse", self.fuse.load(Relaxed) as i16);
        nbt.put(
            "block_state",
            BlockStateCodec::state_to_nbt(self.block_state.load()),
        );
        let power = self.power.load();
        if (power - Self::DEFAULT_POWER).abs() > f32::EPSILON {
            nbt.put_float("explosion_power", power);
        }
        self.owner.write_nbt(nbt, "owner");
    }

    /// Vanilla `PrimedTnt.readAdditionalSaveData`.
    fn read_custom_nbt(&self, nbt: &NbtCompound) {
        let fuse = nbt
            .get_numeric_short("fuse")
            .map_or(Self::DEFAULT_FUSE, |fuse| fuse.max(0) as u32);
        self.fuse.store(fuse, Relaxed);
        let block_state = nbt
            .get("block_state")
            .and_then(BlockStateCodec::state_from_nbt)
            .unwrap_or(Block::TNT.default_state.id);
        self.block_state.store(block_state);
        self.entity.set_synced_data(
            pumpkin_data::tracked_data::tnt::BLOCK_STATE_ID,
            VarInt(i32::from(block_state.as_u16())),
        );
        self.power.store(
            nbt.get_numeric_float("explosion_power")
                .unwrap_or(Self::DEFAULT_POWER)
                .clamp(0.0, 128.0),
        );
        self.owner.read_nbt(nbt, "owner");
    }

    fn tick(&self, caller: &dyn EntityBase, _server: &Server) {
        let entity = &self.entity;
        // Vanilla `PrimedTnt.tick` starts with `handlePortal`.
        entity.tick_portal(caller);

        let mut velo = entity.velocity.load();
        velo.y -= self.get_gravity();
        entity.velocity.store(velo);

        entity.move_entity(caller, velo);
        entity.tick_block_collisions(caller);

        // Read back what actually happened instead of reusing the pre-move value:
        // `move_entity` clamps on collision, and an explosion may have pushed us while we
        // were moving above. Air drag applies every tick, the ground factors on top of it.
        let drag = f64::from(AIR_DRAG);
        let velo = entity.velocity.load().multiply(drag, drag, drag);
        let velo = if entity.on_ground.load(Ordering::Relaxed) {
            velo.multiply(0.7, -0.5, 0.7)
        } else {
            velo
        };
        entity.velocity.store(velo);

        // Vanilla `setFuse` every tick; the tracker picks it up through `is_dirty`.
        let fuse = self.fuse.load(Relaxed).saturating_sub(1);
        self.fuse.store(fuse, Relaxed);
        entity.set_synced_data(
            pumpkin_data::tracked_data::tnt::FUSE_ID,
            VarInt(fuse as i32),
        );

        if fuse == 0 {
            self.explode(caller);
            entity.remove_with_cause(crate::entity::EntityRemoveCause::Explode);
        } else {
            entity.update_fluid_state(caller);
        }
    }

    /// Vanilla `PrimedTnt.teleport`: any teleport (portal or command) marks the TNT, in another
    /// level the copy that arrives.
    fn teleport(
        &self,
        position: Vector3<f64>,
        yaw: Option<f32>,
        pitch: Option<f32>,
        world: Arc<World>,
    ) {
        let entity = &self.entity;
        if Arc::ptr_eq(&entity.world.load(), &world) {
            entity.teleport(position, yaw, pitch, &world);
            self.used_portal.store(true, Relaxed);
        } else {
            entity.change_world(position, yaw, pitch, &world);
            if let Some(copy) = world.get_entity_by_uuid(entity.entity_uuid)
                && let Some(tnt) = copy.cast_any().downcast_ref::<Self>()
            {
                tnt.used_portal.store(true, Relaxed);
            }
        }
    }

    fn init_data_tracker(&self) {
        self.entity.set_synced_data(
            pumpkin_data::tracked_data::tnt::FUSE_ID,
            VarInt(self.fuse.load(Relaxed) as i32),
        );
        self.entity.set_synced_data(
            pumpkin_data::tracked_data::tnt::BLOCK_STATE_ID,
            VarInt(i32::from(self.block_state.load().as_u16())),
        );
    }

    fn get_entity(&self) -> &Entity {
        &self.entity
    }

    fn get_living_entity(&self) -> Option<&LivingEntity> {
        None
    }

    fn get_gravity(&self) -> f64 {
        0.04
    }

    fn entity_bedrock_spawn_metadata(
        &self,
    ) -> Option<pumpkin_protocol::bedrock::client::set_actor_data::SyncedActorDataList> {
        let mut meta =
            pumpkin_protocol::bedrock::client::set_actor_data::SyncedActorDataList::new();
        let fuse = self.fuse.load(Ordering::Relaxed) as i32;
        meta.set(
            pumpkin_protocol::bedrock::client::set_actor_data::entity_data_key::FUSE_TIME,
            pumpkin_protocol::bedrock::client::set_actor_data::MetadataValue::Int(fuse),
        );
        Some(meta)
    }

    fn bedrock_y_offset(&self) -> f64 {
        0.49
    }

    fn cast_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[cfg(test)]
mod portal_tests {
    use std::sync::Arc;
    use std::sync::atomic::Ordering::Relaxed;

    use pumpkin_data::Block;
    use pumpkin_data::dimension::Dimension;
    use pumpkin_data::entity::EntityType;
    use pumpkin_util::math::position::BlockPos;
    use pumpkin_util::math::vector2::Vector2;
    use pumpkin_util::math::vector3::Vector3;

    use super::{TNTEntity, UsedPortalDamageCalculator};
    use crate::entity::ai::test_support;
    use crate::entity::{Entity, EntityBase};
    use crate::world::portal::{PortalProcessor, PortalType};
    use crate::world::{BlockFlags, Explosion, ExplosionDamageCalculator, World};

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn load_empty_chunks(world: &World) {
        for cx in -2..=1 {
            for cz in -2..=1 {
                world.level.loaded_chunks.insert(
                    Vector2::new(cx, cz),
                    pumpkin_world::chunk::ChunkData::empty_sync(cx, cz),
                );
            }
        }
    }

    fn tnt_at(world: &Arc<World>, pos: Vector3<f64>, fuse: u32) -> Arc<TNTEntity> {
        let entity = Entity::new(world.clone(), pos, &EntityType::TNT);
        Arc::new(TNTEntity::new(entity, TNTEntity::DEFAULT_POWER, fuse))
    }

    /// VC-7: vanilla `PrimedTnt.tick` calls `handlePortal`, so TNT inside a nether portal
    /// starts travelling (non-players wait 0 ticks) and takes the 300 tick cooldown.
    #[tokio::test]
    async fn primed_tnt_tick_handles_portals() -> TestResult {
        let server_folder = tempfile::tempdir()?;
        let server = test_support::server(&server_folder).await?;
        let folder = tempfile::tempdir()?;
        let world = test_support::world(&folder);
        load_empty_chunks(&world);
        let tnt = tnt_at(&world, Vector3::new(0.5, 64.0, 0.5), 80);

        // Cooldown counts down every tick.
        tnt.entity.portal_cooldown.store(5, Relaxed);
        tnt.tick(tnt.as_ref(), &server);
        assert_eq!(tnt.entity.portal_cooldown.load(Relaxed), 4);

        tnt.entity.portal_cooldown.store(0, Relaxed);
        *tnt.entity.portal_manager.lock().unwrap() = Some(PortalProcessor::new(
            PortalType::Nether,
            BlockPos::new(0, 64, 0),
            world.clone(),
        ));
        tnt.tick(tnt.as_ref(), &server);
        assert_eq!(tnt.entity.portal_cooldown.load(Relaxed), 300);
        world.level.shutdown().await;
        Ok(())
    }

    /// Vanilla `PrimedTnt.teleport`: the TNT that arrives in the other level is marked, with
    /// its fuse kept.
    #[tokio::test]
    async fn teleport_to_another_level_marks_used_portal_and_keeps_fuse() -> TestResult {
        let folder = tempfile::tempdir()?;
        let nether_folder = tempfile::tempdir()?;
        let overworld = test_support::world(&folder);
        let nether = test_support::world_in_dimension(&nether_folder, Dimension::THE_NETHER);
        load_empty_chunks(&overworld);
        load_empty_chunks(&nether);
        let tnt = tnt_at(&overworld, Vector3::new(0.5, 64.0, 0.5), 37);
        let uuid = tnt.entity.entity_uuid;
        assert!(overworld.add_entity_silent(tnt.clone()));
        assert!(!tnt.used_portal());

        tnt.teleport(Vector3::new(1.5, 70.0, 1.5), None, None, nether.clone());
        let arrived = nether.get_entity_by_uuid(uuid).expect("TNT arrived");
        let arrived = arrived
            .cast_any()
            .downcast_ref::<TNTEntity>()
            .expect("still primed TNT");
        assert!(arrived.used_portal());
        assert_eq!(arrived.fuse.load(Relaxed), 37);

        // Same-level teleports mark it too (vanilla `teleport` override covers both).
        let local = tnt_at(&nether, Vector3::new(0.5, 64.0, 0.5), 80);
        local.teleport(Vector3::new(3.5, 64.0, 3.5), None, None, nether.clone());
        assert!(local.used_portal());

        overworld.level.shutdown().await;
        nether.level.shutdown().await;
        Ok(())
    }

    /// VC-7: TNT that went through a portal does not break the portal it explodes in.
    #[tokio::test]
    async fn portal_tnt_explosion_spares_nether_portal_blocks() -> TestResult {
        for used_portal in [false, true] {
            let folder = tempfile::tempdir()?;
            let world = test_support::world(&folder);
            load_empty_chunks(&world);
            let portal = BlockPos::new(1, 64, 0);
            let stone = BlockPos::new(-1, 64, 0);
            world.set_block_state(
                &portal,
                Block::NETHER_PORTAL.default_state.id,
                BlockFlags::FORCE_STATE,
            );
            world.set_block_state(
                &stone,
                Block::DIRT.default_state.id,
                BlockFlags::FORCE_STATE,
            );
            let tnt = tnt_at(&world, Vector3::new(0.5, 64.0, 0.5), 1);
            tnt.used_portal.store(used_portal, Relaxed);
            tnt.explode(tnt.as_ref());
            assert_eq!(
                world.get_block(&portal) == &Block::NETHER_PORTAL,
                used_portal,
                "used_portal {used_portal}"
            );
            // Other blocks still break.
            assert_ne!(world.get_block(&stone), &Block::DIRT);
            world.level.shutdown().await;
        }
        Ok(())
    }

    #[tokio::test]
    async fn used_portal_calculator_matches_vanilla() -> TestResult {
        let folder = tempfile::tempdir()?;
        let world = test_support::world(&folder);
        let explosion = Explosion::new(
            4.0,
            Vector3::new(0.0, 64.0, 0.0),
            crate::world::BlockInteraction::Destroy,
        );
        let calc = UsedPortalDamageCalculator;
        let pos = BlockPos::new(0, 64, 0);
        let fluid_of =
            |block: &Block| pumpkin_data::fluid::Fluid::fluid_state_of(block.default_state.id).1;
        let portal = &Block::NETHER_PORTAL;
        assert_eq!(
            calc.get_block_explosion_resistance(
                &explosion,
                &world,
                &pos,
                portal,
                &fluid_of(portal)
            ),
            None
        );
        assert!(!calc.should_block_explode(&explosion, &world, &pos, portal, 1.0));
        let obsidian = &Block::OBSIDIAN;
        assert_eq!(
            calc.get_block_explosion_resistance(
                &explosion,
                &world,
                &pos,
                obsidian,
                &fluid_of(obsidian)
            ),
            Some(obsidian.blast_resistance)
        );
        assert!(calc.should_block_explode(&explosion, &world, &pos, obsidian, 1.0));
        world.level.shutdown().await;
        Ok(())
    }
}
