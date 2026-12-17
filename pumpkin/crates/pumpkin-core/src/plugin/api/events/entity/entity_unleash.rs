use pumpkin_macros::{Event, cancellable};

/// Fired when a leash comes off without a player taking it off.
#[cancellable]
#[derive(Event, Clone)]
pub struct EntityUnleashEvent {
    pub entity_id: i32,
    /// A name of Bukkit's `UnleashReason`.
    pub reason: &'static str,
    /// Whether the lead drops.
    pub drop_leash: bool,
}
