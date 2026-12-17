use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::block::entities::calibrated_sculk_sensor::CalibratedSculkSensorBlockEntity;
use crate::block::entities::sculk_sensor::SculkSensorBlockEntity;
use crate::block::{
    BlockBehaviour, BlockMetadata, EmitsRedstonePowerArgs, GetComparatorOutputArgs,
    GetRedstonePowerArgs, GetStateForNeighborUpdateArgs, OnEntityStepArgs, OnPlaceArgs,
    OnScheduledTickArgs, OnStateReplacedArgs, PathComputationType, PlacedArgs,
};
use crate::entity::EntityBase;
use crate::plugin::api::events::entity::entity_interact::touch_cancelled;
use crate::world::{
    World,
    game_event::GameEventContext,
    vibration::{self, VibrationUser},
};
use pumpkin_data::block_properties::{
    CalibratedSculkSensorLikeProperties, HorizontalFacing, SculkSensorLikeProperties,
    SculkSensorPhase,
};
use pumpkin_data::entity::EntityType;
use pumpkin_data::fluid::Fluid;
use pumpkin_data::game_event::GameEvent;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::tag::{self, Taggable};
use pumpkin_data::{Block, BlockDirection, BlockId, BlockState, BlockStateId};
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::tick::TickPriority;
use pumpkin_world::world::BlockFlags;

use super::redstone_change;

const ACTIVE_TICKS: u8 = 30;
const CALIBRATED_ACTIVE_TICKS: u8 = 10;
const COOLDOWN_TICKS: u8 = 10;
/// The notes of `SculkSensorBlock.RESONANCE_PITCH_BEND` for each frequency.
const RESONANCE_NOTES: [i32; 16] = [0, 0, 2, 4, 6, 7, 9, 10, 12, 14, 15, 18, 19, 21, 22, 24];

pub struct SculkSensorBlock;

impl BlockMetadata for SculkSensorBlock {
    fn ids() -> Box<[BlockId]> {
        [BlockId::SCULK_SENSOR, BlockId::CALIBRATED_SCULK_SENSOR].into()
    }
}

const fn horizontal_facing_to_dir(facing: HorizontalFacing) -> BlockDirection {
    match facing {
        HorizontalFacing::North => BlockDirection::North,
        HorizontalFacing::South => BlockDirection::South,
        HorizontalFacing::West => BlockDirection::West,
        HorizontalFacing::East => BlockDirection::East,
    }
}

/// Vanilla `SculkSensorBlock.updateNeighbours`: notifies both the sensor's own cell
/// and the cell below it, which receives strong direct power downwards.
fn update_neighbors(world: &Arc<World>, pos: &BlockPos, block: &Block) {
    world.update_neighbors_at(pos, block, None);
    world.update_neighbors_at(&pos.down(), block, None);
}

/// The properties both sensor variants carry under different types.
#[derive(Clone, Copy)]
struct SensorState {
    phase: SculkSensorPhase,
    power: u8,
    waterlogged: bool,
}

impl SensorState {
    fn read(state_id: BlockStateId) -> Self {
        if state_id.to_block_id() == BlockId::CALIBRATED_SCULK_SENSOR {
            let props = CalibratedSculkSensorLikeProperties::from_state_id(state_id);
            Self {
                phase: props.sculk_sensor_phase,
                power: props.power,
                waterlogged: props.waterlogged,
            }
        } else {
            let props = SculkSensorLikeProperties::from_state_id(state_id);
            Self {
                phase: props.sculk_sensor_phase,
                power: props.power,
                waterlogged: props.waterlogged,
            }
        }
    }

    fn with(state_id: BlockStateId, phase: SculkSensorPhase, power: u8) -> BlockStateId {
        let block = state_id.to_block();
        if block.id == BlockId::CALIBRATED_SCULK_SENSOR {
            let mut props = CalibratedSculkSensorLikeProperties::from_state_id(state_id);
            props.sculk_sensor_phase = phase;
            props.power = power;
            props.to_state_id(block)
        } else {
            let mut props = SculkSensorLikeProperties::from_state_id(state_id);
            props.sculk_sensor_phase = phase;
            props.power = power;
            props.to_state_id(block)
        }
    }
}

/// The only frequency a calibrated sensor reacts to, zero for all: the signal at its back.
pub fn calibration_frequency(world: &World, pos: &BlockPos) -> u8 {
    let (block, state_id) = world.get_block_and_state_id(pos);
    if block.id != BlockId::CALIBRATED_SCULK_SENSOR {
        return 0;
    }
    let facing = CalibratedSculkSensorLikeProperties::from_state_id(state_id).facing;
    let input_dir = horizontal_facing_to_dir(facing).opposite();
    let neighbor_pos = pos.offset(input_dir.to_offset());
    let (neighbor_block, neighbor_state) = world.get_block_and_state(&neighbor_pos);
    super::get_redstone_power(
        neighbor_block,
        neighbor_state,
        world,
        &neighbor_pos,
        input_dir,
    )
}

impl SculkSensorBlock {
    #[must_use]
    pub fn can_activate(state_id: BlockStateId) -> bool {
        matches!(
            state_id.to_block_id(),
            BlockId::SCULK_SENSOR | BlockId::CALIBRATED_SCULK_SENSOR
        ) && SensorState::read(state_id).phase == SculkSensorPhase::Inactive
    }

    /// Vanilla `SculkSensorBlock.activate`.
    pub fn activate(
        source: Option<&dyn EntityBase>,
        world: &Arc<World>,
        pos: &BlockPos,
        power: u8,
        frequency: u8,
    ) {
        let (block, state_id) = world.get_block_and_state_id(pos);
        let state = SensorState::read(state_id);
        let power = redstone_change(world, pos, state.power, power);
        if power == 0 {
            return;
        }
        world.set_block_state(
            pos,
            SensorState::with(state_id, SculkSensorPhase::Active, power),
            BlockFlags::NOTIFY_ALL,
        );
        let active_ticks = if block.id == BlockId::CALIBRATED_SCULK_SENSOR {
            CALIBRATED_ACTIVE_TICKS
        } else {
            ACTIVE_TICKS
        };
        world.schedule_block_tick(block, *pos, active_ticks, TickPriority::Normal);
        update_neighbors(world, pos, block);
        Self::try_resonate_vibration(source, world, pos, frequency);
        world.emit_game_event_with_context(
            GameEvent::SculkSensorTendrilsClicking.name(),
            pos.to_centered_f64(),
            &GameEventContext {
                source_entity: source,
            },
        );
        if !state.waterlogged {
            Self::play_click(world, pos, Sound::BlockSculkSensorClicking);
        }
    }

    fn play_click(world: &World, pos: &BlockPos, sound: Sound) {
        world.play_sound_fine(
            sound,
            SoundCategory::Blocks,
            &pos.to_centered_f64(),
            1.0,
            rand::random::<f32>().mul_add(0.2, 0.8),
        );
    }

    /// Vanilla `SculkSensorBlock.tryResonateVibration`, also used by the warden.
    pub fn try_resonate_vibration(
        source: Option<&dyn EntityBase>,
        world: &World,
        pos: &BlockPos,
        frequency: u8,
    ) {
        let Some(event) = vibration::resonance_event(frequency) else {
            return;
        };
        for direction in BlockDirection::all() {
            let neighbor = pos.offset(direction.to_offset());
            if !world
                .get_block(&neighbor)
                .has_tag(&tag::Block::MINECRAFT_VIBRATION_RESONATORS)
            {
                continue;
            }
            world.emit_game_event_with_context(
                event.name(),
                neighbor.to_centered_f64(),
                &GameEventContext {
                    source_entity: source,
                },
            );
            let note = RESONANCE_NOTES[usize::from(frequency)];
            world.play_sound_fine(
                Sound::BlockAmethystBlockResonate,
                SoundCategory::Blocks,
                &neighbor.to_centered_f64(),
                1.0,
                2.0f32.powf((note - 12) as f32 / 12.0),
            );
        }
    }

    /// Vanilla `SculkSensorBlock.deactivate`.
    fn deactivate(world: &Arc<World>, pos: &BlockPos, block: &Block, state_id: BlockStateId) {
        let state = SensorState::read(state_id);
        let power = redstone_change(world, pos, state.power, 0);
        if power > 0 {
            world.set_block_state(
                pos,
                SensorState::with(state_id, state.phase, power),
                BlockFlags::NOTIFY_ALL,
            );
            return;
        }
        world.set_block_state(
            pos,
            SensorState::with(state_id, SculkSensorPhase::Cooldown, 0),
            BlockFlags::NOTIFY_ALL,
        );
        world.schedule_block_tick(block, *pos, COOLDOWN_TICKS, TickPriority::Normal);
        update_neighbors(world, pos, block);
    }
}

impl BlockBehaviour for SculkSensorBlock {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        if args.block.id == BlockId::CALIBRATED_SCULK_SENSOR {
            let mut props = CalibratedSculkSensorLikeProperties::default(args.block);
            props.facing = args.player.living_entity.entity.get_horizontal_facing();
            props.waterlogged = args.replacing.water_source();
            props.to_state_id(args.block)
        } else {
            let mut props = SculkSensorLikeProperties::default(args.block);
            props.waterlogged = args.replacing.water_source();
            props.to_state_id(args.block)
        }
    }

    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        if SensorState::read(args.state_id).waterlogged {
            args.world.schedule_fluid_tick(
                &Fluid::WATER,
                *args.position,
                pumpkin_data::fluid::Fluid::WATER.flow.tick_delay,
                TickPriority::Normal,
            );
        }
        args.state_id
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.world.get_block_entity(args.position).is_none() {
            if args.block.id == BlockId::CALIBRATED_SCULK_SENSOR {
                args.world
                    .add_block_entity(Arc::new(CalibratedSculkSensorBlockEntity::new(
                        *args.position,
                    )));
            } else {
                args.world
                    .add_block_entity(Arc::new(SculkSensorBlockEntity::new(*args.position)));
            }
        }
        let state = SensorState::read(args.state_id);
        if Block::from_state_id(args.old_state_id) != args.block
            && state.power > 0
            && !args
                .world
                .is_block_tick_scheduled(args.position, args.block)
        {
            args.world.set_block_state(
                args.position,
                SensorState::with(args.state_id, state.phase, 0),
                BlockFlags::NOTIFY_LISTENERS | BlockFlags::UPDATE_KNOWN_SHAPE,
            );
        }
    }

    fn on_entity_step(&self, args: OnEntityStepArgs<'_>) {
        let entity = args.entity.get_entity();
        if !Self::can_activate(args.world.get_block_state_id(args.position))
            || entity.entity_type == &EntityType::WARDEN
        {
            return;
        }
        let Some(sensor) = args.world.get_block_entity(args.position) else {
            return;
        };
        let sensor = sensor.as_any();
        let user: &dyn VibrationUser =
            if let Some(sensor) = sensor.downcast_ref::<SculkSensorBlockEntity>() {
                sensor
            } else if let Some(sensor) = sensor.downcast_ref::<CalibratedSculkSensorBlockEntity>() {
                sensor
            } else {
                return;
            };
        if user.can_receive_vibration(args.world, *args.position, GameEvent::Step, None)
            && !touch_cancelled(args.world, args.entity, args.position)
        {
            vibration::force_schedule(
                user,
                args.world,
                GameEvent::Step,
                Some(args.entity),
                entity.pos.load(),
            );
        }
    }

    fn emits_redstone_power(&self, _args: EmitsRedstonePowerArgs<'_>) -> bool {
        true
    }

    fn get_weak_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
        // Vanilla CalibratedSculkSensorBlock.getSignal: does not emit towards the calibration input face.
        if args.block.id == BlockId::CALIBRATED_SCULK_SENSOR
            && args.direction
                == horizontal_facing_to_dir(
                    CalibratedSculkSensorLikeProperties::from_state_id(args.state.id).facing,
                )
        {
            return 0;
        }
        SensorState::read(args.state.id).power
    }

    fn get_strong_redstone_power(&self, args: GetRedstonePowerArgs<'_>) -> u8 {
        // Vanilla SculkSensorBlock.getDirectSignal: Direction.UP ? getSignal(...) : 0
        if args.direction == BlockDirection::Up {
            self.get_weak_redstone_power(args)
        } else {
            0
        }
    }

    fn get_comparator_output(&self, args: GetComparatorOutputArgs<'_>) -> Option<u8> {
        // Vanilla reads the frequency only while the sensor is active.
        if SensorState::read(args.state.id).phase != SculkSensorPhase::Active {
            return Some(0);
        }

        let be = args.world.get_block_entity(args.position)?;
        let frequency = if let Some(sensor) = be.as_any().downcast_ref::<SculkSensorBlockEntity>() {
            &sensor.last_vibration_frequency
        } else {
            &be.as_any()
                .downcast_ref::<CalibratedSculkSensorBlockEntity>()?
                .last_vibration_frequency
        };
        Some(frequency.load(Ordering::Relaxed) as u8)
    }

    fn on_scheduled_tick(&self, args: OnScheduledTickArgs<'_>) {
        let state_id = args.world.get_block_state_id(args.position);
        let state = SensorState::read(state_id);
        match state.phase {
            SculkSensorPhase::Active => {
                Self::deactivate(args.world, args.position, args.block, state_id);
            }
            SculkSensorPhase::Cooldown => {
                args.world.set_block_state(
                    args.position,
                    SensorState::with(state_id, SculkSensorPhase::Inactive, state.power),
                    BlockFlags::NOTIFY_ALL,
                );
                if !state.waterlogged {
                    Self::play_click(
                        args.world,
                        args.position,
                        Sound::BlockSculkSensorClickingStop,
                    );
                }
            }
            SculkSensorPhase::Inactive => {}
        }
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        if SensorState::read(args.old_state_id).phase == SculkSensorPhase::Active {
            update_neighbors(args.world, args.position, args.block);
        }
    }

    fn is_pathfindable(&self, _state: &BlockState, _computation_type: PathComputationType) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sculk_sensor_strong_power_only_directed_downwards() {
        let block = &Block::SCULK_SENSOR;
        let mut props = SculkSensorLikeProperties::default(block);
        props.sculk_sensor_phase = SculkSensorPhase::Active;
        props.power = 12;
        let state = BlockState::from_id(props.to_state_id(block));
        let pos = BlockPos::new(0, 64, 0);

        // SAFETY: World is never dereferenced by get_strong_redstone_power or get_weak_redstone_power.
        let dummy_world: &World = unsafe { std::ptr::NonNull::dangling().as_ref() };

        let sensor = SculkSensorBlock;
        for dir in BlockDirection::all() {
            let strong = sensor.get_strong_redstone_power(GetRedstonePowerArgs {
                world: dummy_world,
                block,
                state,
                position: &pos,
                direction: dir,
            });
            if dir == BlockDirection::Up {
                assert_eq!(
                    strong, 12,
                    "Sculk sensor must emit strong power downwards (querying with Up)"
                );
            } else {
                assert_eq!(
                    strong, 0,
                    "Sculk sensor must not emit strong power in other directions"
                );
            }
        }
    }

    #[test]
    fn calibrated_sculk_sensor_directional_signal_excludes_input_face() {
        let block = &Block::CALIBRATED_SCULK_SENSOR;
        let mut props = CalibratedSculkSensorLikeProperties::default(block);
        props.sculk_sensor_phase = SculkSensorPhase::Active;
        props.power = 15;
        props.facing = HorizontalFacing::North;
        let state = BlockState::from_id(props.to_state_id(block));
        let pos = BlockPos::new(0, 64, 0);

        // SAFETY: World is never dereferenced by get_strong_redstone_power or get_weak_redstone_power.
        let dummy_world: &World = unsafe { std::ptr::NonNull::dangling().as_ref() };

        let sensor = SculkSensorBlock;
        // North is the calibration input face, so querying towards North must yield 0
        let north_power = sensor.get_weak_redstone_power(GetRedstonePowerArgs {
            world: dummy_world,
            block,
            state,
            position: &pos,
            direction: BlockDirection::North,
        });
        assert_eq!(
            north_power, 0,
            "Calibrated sculk sensor must not emit power back towards its input face"
        );

        // Other faces should receive the power
        let south_power = sensor.get_weak_redstone_power(GetRedstonePowerArgs {
            world: dummy_world,
            block,
            state,
            position: &pos,
            direction: BlockDirection::South,
        });
        assert_eq!(south_power, 15);
    }
}
