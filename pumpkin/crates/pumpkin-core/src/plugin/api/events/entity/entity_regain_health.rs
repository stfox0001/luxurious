use pumpkin_macros::{Event, cancellable};

/// Fired when a living entity is about to regain health.
#[cancellable]
#[derive(Event, Clone)]
pub struct EntityRegainHealthEvent {
    pub entity_id: i32,
    pub amount: f32,
    /// A Bukkit `RegainReason`.
    pub reason: &'static str,
    /// Whether the saturation of a player with a full food bar heals it.
    pub is_fast_regen: bool,
}
