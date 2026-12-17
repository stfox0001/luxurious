use pumpkin_macros::{Event, cancellable};
use std::sync::Arc;

use crate::entity::EntityBase;

/// Why a hanging entity comes off its wall.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HangingBreakCause {
    Entity,
    Explosion,
    /// A block is in the way.
    Obstruction,
    /// The wall is gone.
    Physics,
    Default,
}

impl HangingBreakCause {
    /// The name plugins know the cause by.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Entity => "ENTITY",
            Self::Explosion => "EXPLOSION",
            Self::Obstruction => "OBSTRUCTION",
            Self::Physics => "PHYSICS",
            Self::Default => "DEFAULT",
        }
    }
}

/// An event that occurs when a hanging entity (e.g. painting, item frame) is broken.
#[cancellable]
#[derive(Event, Clone)]
pub struct HangingBreakEvent {
    /// The hanging entity that was broken.
    pub entity: Arc<dyn EntityBase>,
    /// The entity that caused the break, if any.
    pub remover: Option<Arc<dyn EntityBase>>,
    /// Why it breaks.
    pub cause: HangingBreakCause,
}

impl HangingBreakEvent {
    #[must_use]
    pub const fn new(
        entity: Arc<dyn EntityBase>,
        remover: Option<Arc<dyn EntityBase>>,
        cause: HangingBreakCause,
    ) -> Self {
        Self {
            entity,
            remover,
            cause,
            cancelled: false,
        }
    }
}
