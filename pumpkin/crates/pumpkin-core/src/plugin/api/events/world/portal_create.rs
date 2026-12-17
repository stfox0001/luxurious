use crate::entity::EntityBase;
use crate::world::World;
use pumpkin_data::BlockStateId;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

/// The type of portal created.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortalType {
    Nether,
    End,
    Custom,
}

/// Why a portal is created.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortalCreateReason {
    /// A fire lit an obsidian frame.
    Fire,
    /// An entity went through a nether portal that had no exit yet.
    NetherPair,
    /// An entity arrived in the End.
    EndPlatform,
}

/// An event that occurs when a nether or end portal frame/block is created.
#[cancellable]
#[derive(Event, Clone)]
pub struct PortalCreateEvent {
    /// The world the event happens in.
    pub world: Arc<World>,

    /// The block position of the portal creation.
    pub block_pos: BlockPos,

    /// The type of portal created.
    pub portal_type: PortalType,

    pub reason: PortalCreateReason,

    /// The entity that causes the portal, if any.
    pub entity: Option<Arc<dyn EntityBase>>,

    /// The blocks of the portal, including the frame, with their new states.
    pub blocks: Vec<(BlockPos, BlockStateId)>,
}

impl PortalCreateEvent {
    #[must_use]
    pub const fn new(
        world: Arc<World>,
        block_pos: BlockPos,
        portal_type: PortalType,
        reason: PortalCreateReason,
        entity: Option<Arc<dyn EntityBase>>,
        blocks: Vec<(BlockPos, BlockStateId)>,
    ) -> Self {
        Self {
            world,
            block_pos,
            portal_type,
            reason,
            entity,
            blocks,
            cancelled: false,
        }
    }
}
