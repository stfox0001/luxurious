use pumpkin_macros::{Event, cancellable};

/// Fired when a creeper is about to be charged.
#[cancellable]
#[derive(Event, Clone)]
pub struct CreeperPowerEvent {
    pub entity_id: i32,
    pub lightning_id: Option<i32>,
    /// A name of Bukkit's `PowerCause`.
    pub cause: &'static str,
}
