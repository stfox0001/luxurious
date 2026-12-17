use pumpkin_macros::{Event, cancellable};

/// Bukkit's `EntityRemoveEvent.Cause`, for the removal sites Pumpkin reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntityRemoveCause {
    Death,
    Despawn,
    Drop,
    EnterBlock,
    Explode,
    Hit,
    Merge,
    OutOfWorld,
    Pickup,
    Plugin,
    Transformation,
    Unload,
    Discard,
}

impl EntityRemoveCause {
    /// The name of the Bukkit enum constant.
    #[must_use]
    pub const fn bukkit_name(self) -> &'static str {
        match self {
            Self::Death => "DEATH",
            Self::Despawn => "DESPAWN",
            Self::Drop => "DROP",
            Self::EnterBlock => "ENTER_BLOCK",
            Self::Explode => "EXPLODE",
            Self::Hit => "HIT",
            Self::Merge => "MERGE",
            Self::OutOfWorld => "OUT_OF_WORLD",
            Self::Pickup => "PICKUP",
            Self::Plugin => "PLUGIN",
            Self::Transformation => "TRANSFORMATION",
            Self::Unload => "UNLOAD",
            Self::Discard => "DISCARD",
        }
    }
}

/// An event that occurs when an entity is removed from the world.
///
/// Paper `CraftEventFactory.callEntityRemoveEvent`: fired by `Entity.setRemoved` before the
/// removal (the entity can still be looked up), never for players, and not cancellable: the
/// `cancelled` flag only exists for the interface and is ignored.
#[cancellable]
#[derive(Event, Clone)]
pub struct EntityRemoveEvent {
    /// Entity ID.
    pub entity_id: i32,
    /// Removal cause, a name of Bukkit's `EntityRemoveEvent.Cause`.
    pub cause: String,
}

impl EntityRemoveEvent {
    #[must_use]
    pub const fn new(entity_id: i32, cause: String) -> Self {
        Self {
            entity_id,
            cause,
            cancelled: false,
        }
    }

    #[must_use]
    pub fn with_cause(entity_id: i32, cause: EntityRemoveCause) -> Self {
        Self::new(entity_id, cause.bukkit_name().to_string())
    }
}
