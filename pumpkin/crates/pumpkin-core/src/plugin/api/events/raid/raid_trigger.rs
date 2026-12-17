use super::RaidSnapshot;
use crate::entity::player::Player;
use crate::world::World;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

/// An event that occurs when a raid is triggered (Paper `RaidTriggerEvent`).
#[cancellable]
#[derive(Event, Clone)]
pub struct RaidTriggerEvent {
    /// The world the event happens in.
    pub world: Arc<World>,

    /// Raid center block position.
    pub pos: BlockPos,

    /// The player whose Raid Omen triggers the raid.
    pub player: Arc<Player>,

    /// The raid being started or extended, as it is before the omen is absorbed.
    pub raid: RaidSnapshot,
}

impl RaidTriggerEvent {
    #[must_use]
    pub const fn new(world: Arc<World>, player: Arc<Player>, raid: RaidSnapshot) -> Self {
        Self {
            world,
            pos: raid.center,
            player,
            raid,
            cancelled: false,
        }
    }
}
