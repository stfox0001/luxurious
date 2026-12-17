use pumpkin_data::potion::Effect;
use pumpkin_macros::{Event, cancellable};

/// Fired when an effect is about to be added to, changed on or removed from an entity.
#[cancellable]
#[derive(Event, Clone)]
pub struct EntityPotionEffectEvent {
    pub entity_id: i32,
    pub old_effect: Option<Effect>,
    pub new_effect: Option<Effect>,
    /// The entity the effect comes from.
    pub source_id: Option<i32>,
    /// A name of Bukkit's `EntityPotionEffectEvent.Cause`.
    pub cause: &'static str,
    /// `ADDED`, `CHANGED`, `CLEARED` or `REMOVED`.
    pub action: &'static str,
    /// Whether the new effect replaces the old one.
    pub overrides: bool,
}
