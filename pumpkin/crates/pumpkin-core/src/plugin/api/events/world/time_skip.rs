use crate::world::World;
use pumpkin_macros::{Event, cancellable};
use std::sync::Arc;

/// An event that occurs when world time is skipped.
#[cancellable]
#[derive(Event, Clone)]
pub struct TimeSkipEvent {
    /// Ticks skipped.
    pub skip_amount: i64,
    /// The world of whoever skipped the time (Paper: the level of the command source).
    pub world: Option<Arc<World>>,
}

impl TimeSkipEvent {
    #[must_use]
    pub const fn new(skip_amount: i64) -> Self {
        Self {
            skip_amount,
            world: None,
            cancelled: false,
        }
    }

    /// Sets the world the time is skipped from.
    #[must_use]
    pub fn in_world(mut self, world: Arc<World>) -> Self {
        self.world = Some(world);
        self
    }
}
