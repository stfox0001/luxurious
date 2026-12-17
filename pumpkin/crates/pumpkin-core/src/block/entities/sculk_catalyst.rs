use super::BlockEntity;
use crate::block::blocks::sculk::sculk_catalyst::SculkCatalystBlock;
use crate::entity::player::advancement::trigger::AdvancementTrigger;
use crate::plugin::api::events::block::sculk_bloom::SculkBloomEvent;
use crate::world::{
    World,
    game_event::{GameEventContext, GameEventListener},
};
use pumpkin_data::game_event::GameEvent;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::world::WorldEvent;
use pumpkin_data::{BlockDirection, BlockState, BlockStateId};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::math::{position::BlockPos, vector3::Vector3};
use pumpkin_util::random::{RandomGenerator, get_seed, legacy_rand::LegacyRand};
use pumpkin_world::generation::feature::features::sculk::{
    SculkLevel,
    spreader::{ChargeCursor, MAX_CHARGE, MAX_CURSORS, SculkSpreader},
};
use pumpkin_world::world::BlockFlags;
use std::sync::{Arc, Mutex, PoisonError};

const LISTENER_RADIUS: i32 = 8;

pub struct SculkCatalystBlockEntity {
    pub position: BlockPos,
    cursors: Mutex<Vec<ChargeCursor>>,
}

impl BlockEntity for SculkCatalystBlockEntity {
    fn resource_location(&self) -> &'static str {
        Self::ID
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn from_nbt(nbt: &NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        let cursors = nbt
            .get_list("cursors")
            .filter(|cursors| cursors.len() <= MAX_CURSORS)
            .map(|cursors| {
                cursors
                    .iter()
                    .filter_map(|cursor| read_cursor(cursor.extract_compound()?))
                    .collect()
            })
            .unwrap_or_default();
        Self {
            position,
            cursors: Mutex::new(cursors),
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let cursors = self.lock().iter().map(write_cursor).collect();
        nbt.put_list("cursors", cursors);
    }

    fn tick(&self, world: &Arc<World>) {
        let cursors = std::mem::take(&mut *self.lock());
        if cursors.is_empty() {
            return;
        }
        let mut random = RandomGenerator::Legacy(LegacyRand::from_seed(get_seed()));
        let mut spreader = SculkSpreader::new_level_spreader();
        spreader.set_cursors(cursors);
        spreader.update_cursors(
            &mut WorldSculkLevel { world },
            self.position,
            &mut random,
            true,
        );
        // A mob that died while plugins were asked has added its own cursors.
        let mut current = self.lock();
        let added = std::mem::take(&mut *current);
        *current = spreader.into_cursors();
        current.extend(added);
        current.truncate(MAX_CURSORS);
    }

    fn game_event_listener(&self) -> Option<&dyn GameEventListener> {
        Some(self)
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl GameEventListener for SculkCatalystBlockEntity {
    fn listener_position(&self) -> Vector3<f64> {
        self.position.to_centered_f64()
    }

    fn listener_radius(&self) -> i32 {
        LISTENER_RADIUS
    }

    fn delivered_by_distance(&self) -> bool {
        true
    }

    fn handle_game_event(
        &self,
        world: &World,
        event: GameEvent,
        context: &GameEventContext<'_>,
        source_position: Vector3<f64>,
    ) -> bool {
        if event != GameEvent::EntityDie {
            return false;
        }
        let Some(mob) = context.source_entity else {
            return false;
        };
        let Some(living) = mob.get_living_entity() else {
            return false;
        };
        let Some(world) = world.weak_self().and_then(|world| world.upgrade()) else {
            return false;
        };
        if !living.experience_consumed() {
            let killer = living
                .get_last_damage_source()
                .and_then(|(_, attacker)| world.get_entity_by_id(attacker));
            let experience = mob.get_experience_reward(killer.as_deref()) as i32;
            if mob.should_drop_experience() && experience > 0 {
                self.add_cursors(
                    &world,
                    BlockPos::floored_v(source_position.add_raw(0.0, 0.5, 0.0)),
                    experience,
                );
                if let Some(player) = living
                    .get_last_hurt_by_mob_id()
                    .and_then(|attacker| world.get_player_by_id(attacker))
                {
                    player.trigger_advancement(AdvancementTrigger::KillMobNearSculkCatalyst);
                }
            }
            living.skip_drop_experience();
            SculkCatalystBlock::bloom(&world, &self.position);
        }
        true
    }
}

impl SculkCatalystBlockEntity {
    pub const ID: &'static str = "minecraft:sculk_catalyst";
    #[must_use]
    pub const fn new(position: BlockPos) -> Self {
        Self {
            position,
            cursors: Mutex::new(Vec::new()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<ChargeCursor>> {
        self.cursors.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Vanilla `SculkSpreader.addCursors`.
    fn add_cursors(&self, world: &Arc<World>, pos: BlockPos, mut charge: i32) {
        while charge > 0 {
            let mut current = charge.min(i32::from(MAX_CHARGE));
            charge -= current;
            if self.lock().len() >= MAX_CURSORS {
                return;
            }
            if let Some(event) =
                world.plugin_event(|| SculkBloomEvent::new(pos, world.clone(), current))
            {
                if event.cancelled {
                    continue;
                }
                current = event.charge.clamp(0, i32::from(MAX_CHARGE));
            }
            self.lock().push(ChargeCursor::new(pos, current as u16));
        }
    }
}

fn read_cursor(nbt: &NbtCompound) -> Option<ChargeCursor> {
    let pos = nbt.get_int_array("pos")?;
    let [x, y, z] = pos[..] else {
        return None;
    };
    let charge = u16::try_from(nbt.get_int("charge").unwrap_or(0)).ok()?;
    let mut cursor = ChargeCursor::new(BlockPos::new(x, y, z), charge.min(MAX_CHARGE));
    cursor.decay_delay = nbt.get_int("decay_delay").unwrap_or(1).clamp(0, 1) as u8;
    cursor.update_delay = nbt.get_int("update_delay").unwrap_or(0).clamp(0, 255) as u8;
    cursor.faces = nbt.get_list("facings").map(|facings| {
        facings
            .iter()
            .filter_map(|facing| facing.extract_string())
            .filter_map(|name| {
                BlockDirection::all()
                    .into_iter()
                    .find(|direction| direction_name(*direction) == name)
            })
            .fold(0, |faces, direction| faces | 1 << direction.to_index())
    });
    Some(cursor)
}

fn write_cursor(cursor: &ChargeCursor) -> NbtTag {
    let mut nbt = NbtCompound::new();
    nbt.put(
        "pos",
        NbtTag::IntArray(vec![cursor.pos.0.x, cursor.pos.0.y, cursor.pos.0.z]),
    );
    nbt.put_int("charge", i32::from(cursor.charge));
    nbt.put_int("decay_delay", i32::from(cursor.decay_delay));
    nbt.put_int("update_delay", i32::from(cursor.update_delay));
    if cursor.faces.is_some() {
        nbt.put_list(
            "facings",
            cursor
                .facing_directions()
                .map(|direction| NbtTag::String(direction_name(direction).into()))
                .collect(),
        );
    }
    NbtTag::Compound(nbt)
}

const fn direction_name(direction: BlockDirection) -> &'static str {
    match direction {
        BlockDirection::Down => "down",
        BlockDirection::Up => "up",
        BlockDirection::North => "north",
        BlockDirection::South => "south",
        BlockDirection::West => "west",
        BlockDirection::East => "east",
    }
}

struct WorldSculkLevel<'a> {
    world: &'a Arc<World>,
}

impl SculkLevel for WorldSculkLevel<'_> {
    fn sculk_get(&self, pos: BlockPos) -> Option<BlockStateId> {
        Some(self.world.get_block_state_id(&pos))
    }

    fn sculk_set(&mut self, pos: BlockPos, state: &'static BlockState) {
        self.world
            .set_block_state(&pos, state.id, BlockFlags::NOTIFY_ALL);
    }

    fn sculk_spread(
        &mut self,
        source: BlockPos,
        pos: BlockPos,
        state: &'static BlockState,
        update_neighbors: bool,
    ) -> bool {
        let flags = if update_neighbors {
            BlockFlags::NOTIFY_ALL
        } else {
            BlockFlags::NOTIFY_LISTENERS
        };
        self.world.spread_block(&source, &pos, state.id, flags)
    }

    fn sculk_placed(&mut self, pos: BlockPos, old_state: BlockStateId) {
        let new_state = self.world.get_block_state_id(&pos);
        crate::block::push_entities_up(self.world, old_state, new_state, &pos);
    }

    fn sculk_sound(&mut self, pos: BlockPos) {
        self.world
            .play_block_sound(Sound::BlockSculkSpread, SoundCategory::Blocks, pos);
    }

    fn sculk_growth_placed(&mut self, pos: BlockPos, growth: &'static BlockState) {
        self.world.play_block_sound(
            growth.get_sound_type().place_sound,
            SoundCategory::Blocks,
            pos,
        );
    }

    fn sculk_charge_event(&mut self, pos: BlockPos, data: i32) {
        self.world
            .sync_world_event(WorldEvent::ParticlesSculkCharge, pos, data);
    }

    fn sculk_is_air(&self, pos: BlockPos) -> bool {
        self.world.get_block_state(&pos).is_air()
    }

    fn sculk_is_water_source(&self, pos: BlockPos) -> bool {
        let (fluid, state) = self.world.get_fluid_and_fluid_state(&pos);
        *fluid == pumpkin_data::fluid::Fluid::WATER && state.is_source
    }

    fn sculk_is_water(&self, pos: BlockPos) -> bool {
        *self.world.get_fluid_and_fluid_state(&pos).0 == pumpkin_data::fluid::Fluid::WATER
    }

    fn sculk_is_face_sturdy(&self, pos: BlockPos, face: BlockDirection) -> bool {
        self.world.get_block_state(&pos).is_side_solid(face)
    }

    fn sculk_is_full_cube(&self, pos: BlockPos) -> bool {
        self.world.get_block_state(&pos).is_full_cube()
    }
}
