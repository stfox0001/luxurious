use pumpkin_macros::{Event, cancellable};
use std::sync::Arc;

use crate::world::World;

/// Fired when an entity was in a nether portal for long enough.
#[cancellable]
#[derive(Event, Clone)]
pub struct EntityPortalReadyEvent {
    pub entity_id: i32,
    pub target: Arc<World>,
    /// Always `NETHER`.
    pub portal_type: &'static str,
}
