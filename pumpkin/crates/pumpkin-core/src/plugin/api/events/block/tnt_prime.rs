use crate::world::World;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

/// What primed a TNT block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TNTPrimeCause {
    Fire,
    Redstone,
    Player,
    Explosion,
    Projectile,
    BlockBreak,
    Dispenser,
}

impl TNTPrimeCause {
    /// The name plugins know the cause by.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Fire => "FIRE",
            Self::Redstone => "REDSTONE",
            Self::Player => "PLAYER",
            Self::Explosion => "EXPLOSION",
            Self::Projectile => "PROJECTILE",
            Self::BlockBreak => "BLOCK_BREAK",
            Self::Dispenser => "DISPENSER",
        }
    }
}

/// An event that occurs when TNT is primed, before the block is removed.
#[cancellable]
#[derive(Event, Clone)]
pub struct TNTPrimeEvent {
    /// The world the event happens in.
    pub world: Arc<World>,

    pub block_pos: BlockPos,
    pub prime_reason: String,

    /// The ID of the entity that primed the TNT, if any.
    pub priming_entity_id: Option<i32>,

    /// Paper `TNTPrimeEvent.getPrimingBlock`: the block that primed the TNT, if any (the fire
    /// of `FIRE`, the dispenser of `DISPENSER`, the explosion centre of a block `EXPLOSION`).
    pub priming_block_pos: Option<BlockPos>,

    /// Set for the second event of a burning TNT, which Paper fires as its deprecated
    /// `com.destroystokyo.paper.event.block.TNTPrimeEvent` (reason only, no priming block).
    pub legacy_paper_event: bool,
}

impl TNTPrimeEvent {
    #[must_use]
    pub const fn new(
        world: Arc<World>,
        block_pos: BlockPos,
        prime_reason: String,
        priming_entity_id: Option<i32>,
    ) -> Self {
        Self {
            world,
            block_pos,
            prime_reason,
            priming_entity_id,
            priming_block_pos: None,
            legacy_paper_event: false,
            cancelled: false,
        }
    }

    /// Sets the block that primed the TNT.
    #[must_use]
    pub const fn with_priming_block(mut self, priming_block_pos: Option<BlockPos>) -> Self {
        self.priming_block_pos = priming_block_pos;
        self
    }

    /// Marks the event as Paper's deprecated `com.destroystokyo` `TNTPrimeEvent`.
    #[must_use]
    pub const fn as_legacy_paper_event(mut self) -> Self {
        self.legacy_paper_event = true;
        self
    }
}
