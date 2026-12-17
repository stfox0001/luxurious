use pumpkin_data::BlockDirection;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

use crate::world::World;

/// Fired when a projectile hit a target block, before that gives a signal.
#[cancellable]
#[derive(Event, Clone)]
pub struct TargetHitEvent {
    pub block_pos: BlockPos,
    pub world: Arc<World>,
    pub projectile_id: i32,
    pub face: BlockDirection,
    pub signal_strength: i32,
}
