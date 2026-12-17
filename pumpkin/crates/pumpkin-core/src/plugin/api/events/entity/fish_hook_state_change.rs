use pumpkin_macros::Event;

/// Fired when a fishing hook starts to fly, to bob or to hold an entity.
#[derive(Event, Clone)]
pub struct FishHookStateChangeEvent {
    pub entity_id: i32,
    /// A name of Bukkit's `HookState`.
    pub new_state: &'static str,
}
