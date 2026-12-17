use super::BlockEntity;
use crate::block::blocks::redstone::sculk_sensor::{SculkSensorBlock, calibration_frequency};
use crate::entity::EntityBase;
use crate::world::{
    World,
    game_event::{GameEventContext, GameEventListener},
    vibration::{self, VibrationData, VibrationDestination, VibrationUser},
};
use pumpkin_data::game_event::GameEvent;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::{position::BlockPos, vector3::Vector3};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

const PAPER_LISTENER_RANGE: &str = "Paper.ListenerRange";

/// The sculk sensor and the calibrated one.
pub struct SculkSensorLikeBlockEntity<const CALIBRATED: bool> {
    pub position: BlockPos,
    pub last_vibration_frequency: AtomicI32,
    vibration: Mutex<VibrationData>,
    range_override: Option<i32>,
}

pub type SculkSensorBlockEntity = SculkSensorLikeBlockEntity<false>;

impl<const CALIBRATED: bool> BlockEntity for SculkSensorLikeBlockEntity<CALIBRATED> {
    fn shift_stamps(&self, delta: i64) {
        self.vibration
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .rebase(delta);
    }

    fn stamps_to_world(&self, nbt: &mut NbtCompound, lag: i64) {
        crate::server::regions::clock::shift_saved_long(
            nbt,
            &["listener", "selector"],
            "tick",
            lag,
            |t| t >= 0,
        );
    }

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
        Self {
            position,
            last_vibration_frequency: AtomicI32::new(
                nbt.get_int("last_vibration_frequency").unwrap_or(0),
            ),
            vibration: Mutex::new(
                nbt.get_compound("listener")
                    .map(VibrationData::read_nbt)
                    .unwrap_or_default(),
            ),
            range_override: nbt.get_int(PAPER_LISTENER_RANGE),
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        nbt.put_int(
            "last_vibration_frequency",
            self.last_vibration_frequency.load(Ordering::Relaxed),
        );
        nbt.put_compound(
            "listener",
            self.vibration
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .write_nbt(),
        );
        if let Some(range) = self.range_override.filter(|range| *range != Self::RANGE) {
            nbt.put_int(PAPER_LISTENER_RANGE, range);
        }
    }

    fn tick(&self, world: &Arc<World>) {
        vibration::tick(self, world);
    }

    fn game_event_listener(&self) -> Option<&dyn GameEventListener> {
        Some(self)
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl<const CALIBRATED: bool> GameEventListener for SculkSensorLikeBlockEntity<CALIBRATED> {
    fn listener_position(&self) -> Vector3<f64> {
        self.position.to_centered_f64()
    }

    fn listener_radius(&self) -> i32 {
        self.vibration_radius()
    }

    fn handle_game_event(
        &self,
        world: &World,
        event: GameEvent,
        context: &GameEventContext<'_>,
        source_position: Vector3<f64>,
    ) -> bool {
        vibration::handle_game_event(self, world, event, context, source_position)
    }
}

impl<const CALIBRATED: bool> VibrationUser for SculkSensorLikeBlockEntity<CALIBRATED> {
    fn vibration_data(&self) -> &Mutex<VibrationData> {
        &self.vibration
    }

    fn vibration_radius(&self) -> i32 {
        self.range_override.unwrap_or(Self::RANGE)
    }

    fn vibration_position(&self) -> Vector3<f64> {
        self.position.to_centered_f64()
    }

    fn vibration_destination(&self) -> VibrationDestination {
        VibrationDestination::Block(self.position)
    }

    fn can_trigger_avoid_vibration(&self) -> bool {
        true
    }

    fn requires_adjacent_chunks_to_be_ticking(&self) -> bool {
        true
    }

    fn can_receive_vibration(
        &self,
        world: &World,
        pos: BlockPos,
        event: GameEvent,
        _source: Option<&dyn EntityBase>,
    ) -> bool {
        let frequency = vibration::frequency(event);
        if CALIBRATED {
            let calibration = calibration_frequency(world, &self.position);
            if calibration != 0 && calibration != frequency {
                return false;
            }
        }
        (pos != self.position || !matches!(event, GameEvent::BlockDestroy | GameEvent::BlockPlace))
            && frequency != 0
            && SculkSensorBlock::can_activate(world.get_block_state_id(&self.position))
    }

    fn on_receive_vibration(
        &self,
        world: &Arc<World>,
        event: GameEvent,
        _pos: BlockPos,
        source: Option<&Arc<dyn EntityBase>>,
        _projectile_owner: Option<&Arc<dyn EntityBase>>,
        distance: f32,
    ) {
        if SculkSensorBlock::can_activate(world.get_block_state_id(&self.position)) {
            let frequency = vibration::frequency(event);
            self.last_vibration_frequency
                .store(i32::from(frequency), Ordering::Relaxed);
            SculkSensorBlock::activate(
                source.map(AsRef::as_ref),
                world,
                &self.position,
                vibration::redstone_strength(distance, self.vibration_radius()),
                frequency,
            );
        }
    }
}

impl<const CALIBRATED: bool> SculkSensorLikeBlockEntity<CALIBRATED> {
    pub const ID: &'static str = if CALIBRATED {
        "minecraft:calibrated_sculk_sensor"
    } else {
        "minecraft:sculk_sensor"
    };
    const RANGE: i32 = if CALIBRATED { 16 } else { 8 };

    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            last_vibration_frequency: AtomicI32::new(0),
            vibration: Mutex::default(),
            range_override: None,
        }
    }
}
