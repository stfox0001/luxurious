use pumpkin_macros::{Event, cancellable};

/// Fired when an entity is about to die. It starts cancelled without a totem in a hand.
/// An entity whose event is not cancelled lives on.
#[cancellable]
#[derive(Event, Clone)]
pub struct EntityResurrectEvent {
    pub entity_id: i32,
    /// A Bukkit `EquipmentSlot`, empty without a totem.
    pub hand: &'static str,
}
