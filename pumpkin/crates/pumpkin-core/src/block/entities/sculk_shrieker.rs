use super::BlockEntity;
use crate::block::blocks::sculk::sculk_shrieker::SculkShriekerBlock;
use crate::entity::EntityBase;
use crate::world::{
    World,
    game_event::{GameEventContext, GameEventListener},
    vibration::{self, VibrationData, VibrationDestination, VibrationUser},
};
use pumpkin_data::{BlockId, block_properties::SculkShriekerLikeProperties, game_event::GameEvent};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::{position::BlockPos, vector3::Vector3};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

pub struct SculkShriekerBlockEntity {
    pub position: BlockPos,
    pub warning_level: Mutex<i32>,
    pub shrieking_can_summon: AtomicBool,
    vibration: Mutex<VibrationData>,
}

impl BlockEntity for SculkShriekerBlockEntity {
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

    fn from_nbt(nbt: &pumpkin_nbt::compound::NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        let warning_level = nbt.get_int("warning_level").unwrap_or(0);
        Self {
            position,
            warning_level: Mutex::new(warning_level),
            shrieking_can_summon: AtomicBool::new(false),
            vibration: Mutex::new(
                nbt.get_compound("listener")
                    .map(VibrationData::read_nbt)
                    .unwrap_or_default(),
            ),
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        if let Ok(warning_level) = self.warning_level.lock() {
            nbt.put_int("warning_level", *warning_level);
        }
        nbt.put_compound(
            "listener",
            self.vibration
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .write_nbt(),
        );
    }

    fn tick(&self, world: &Arc<World>) {
        vibration::tick(self, world);
    }

    fn game_event_listener(&self) -> Option<&dyn GameEventListener> {
        Some(self)
    }

    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, position: &BlockPos) {
        if self.shrieking_can_summon.swap(false, Ordering::Relaxed) {
            let warning_level = *self
                .warning_level
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            SculkShriekerBlock::respond(world, position, warning_level);
        }
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl GameEventListener for SculkShriekerBlockEntity {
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

impl VibrationUser for SculkShriekerBlockEntity {
    fn vibration_data(&self) -> &Mutex<VibrationData> {
        &self.vibration
    }

    fn vibration_radius(&self) -> i32 {
        8
    }

    fn vibration_position(&self) -> Vector3<f64> {
        self.position.to_centered_f64()
    }

    fn vibration_destination(&self) -> VibrationDestination {
        VibrationDestination::Block(self.position)
    }

    fn listenable_events(&self) -> &'static pumpkin_data::tag::Tag {
        &pumpkin_data::tag::GameEvent::MINECRAFT_SHRIEKER_CAN_LISTEN
    }

    fn requires_adjacent_chunks_to_be_ticking(&self) -> bool {
        true
    }

    fn can_receive_vibration(
        &self,
        world: &World,
        _pos: BlockPos,
        _event: GameEvent,
        source: Option<&dyn EntityBase>,
    ) -> bool {
        let state_id = world.get_block_state_id(&self.position);
        state_id.to_block_id() == BlockId::SCULK_SHRIEKER
            && !SculkShriekerLikeProperties::from_state_id(state_id).shrieking
            && source
                .is_some_and(|source| SculkShriekerBlock::try_get_player(world, source).is_some())
    }

    fn on_receive_vibration(
        &self,
        world: &Arc<World>,
        _event: GameEvent,
        _pos: BlockPos,
        source: Option<&Arc<dyn EntityBase>>,
        projectile_owner: Option<&Arc<dyn EntityBase>>,
        _distance: f32,
    ) {
        if let Some(player) = projectile_owner
            .or(source)
            .and_then(|source| SculkShriekerBlock::try_get_player(world, source.as_ref()))
        {
            SculkShriekerBlock::try_shriek(world, &self.position, &player);
        }
    }
}

impl SculkShriekerBlockEntity {
    pub const ID: &'static str = "minecraft:sculk_shrieker";
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            warning_level: Mutex::new(0),
            shrieking_can_summon: AtomicBool::new(false),
            vibration: Mutex::default(),
        }
    }
}
