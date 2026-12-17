use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;

/// Fired each tick that an entity is in a portal block.
#[cancellable]
#[derive(Event, Clone)]
pub struct EntityPortalEnterEvent {
    pub entity_id: i32,
    pub location: BlockPos,
    /// `NETHER`, `ENDER` or `END_GATEWAY`.
    pub portal_type: &'static str,
}
