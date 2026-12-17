use crate::world::World;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

/// An event that occurs when a wave of a raid spawns.
#[cancellable]
#[derive(Event, Clone)]
pub struct RaidSpawnWaveEvent {
    /// The world the event happens in.
    pub world: Arc<World>,

    /// Wave number.
    pub wave: u32,
    /// Spawn position.
    pub pos: BlockPos,
}

impl RaidSpawnWaveEvent {
    #[must_use]
    pub const fn new(world: Arc<World>, wave: u32, pos: BlockPos) -> Self {
        Self {
            world,
            wave,
            pos,
            cancelled: false,
        }
    }
}
