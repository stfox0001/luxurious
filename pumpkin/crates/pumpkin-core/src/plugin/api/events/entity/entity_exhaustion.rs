use pumpkin_macros::{Event, cancellable};

/// Fired when a player is about to get more exhausted.
#[cancellable]
#[derive(Event, Clone)]
pub struct EntityExhaustionEvent {
    pub entity_id: i32,
    /// A name of Bukkit's `ExhaustionReason`.
    pub reason: &'static str,
    pub exhaustion: f32,
}
