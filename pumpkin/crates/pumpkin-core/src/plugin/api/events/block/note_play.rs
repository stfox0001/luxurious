use crate::world::World;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

/// An event that occurs when a note block plays.
#[cancellable]
#[derive(Event, Clone)]
pub struct NotePlayEvent {
    /// The world the event happens in.
    pub world: Arc<World>,

    pub block_pos: BlockPos,
    pub instrument: String,
    pub note: u8,
}

impl NotePlayEvent {
    #[must_use]
    pub const fn new(world: Arc<World>, block_pos: BlockPos, instrument: String, note: u8) -> Self {
        Self {
            world,
            block_pos,
            instrument,
            note,
            cancelled: false,
        }
    }
}
