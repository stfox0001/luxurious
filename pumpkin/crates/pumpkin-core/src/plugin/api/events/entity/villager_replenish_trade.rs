use pumpkin_macros::{Event, cancellable};

use super::villager_acquire_trade::MerchantRecipe;

/// An event that occurs when a villager replenishes one of its trades.
///
/// Paper `Villager.restock` / `catchUpDemand`: one event per offer; the values of the recipe
/// (uses, max uses, demand, ...) the listeners left are the offer's own, and if the event is
/// not cancelled the uses are reset. Changed items or a replaced recipe change nothing.
#[cancellable]
#[derive(Event, Clone)]
pub struct VillagerReplenishTradeEvent {
    /// The ID of the villager entity.
    pub entity_id: i32,

    /// The uses of the offer that a restock resets.
    pub restock_quantity: i32,

    /// The offer that is restocked.
    pub recipe: MerchantRecipe,
}

impl VillagerReplenishTradeEvent {
    #[must_use]
    pub const fn new(entity_id: i32, recipe: MerchantRecipe) -> Self {
        Self {
            entity_id,
            restock_quantity: recipe.uses,
            recipe,
            cancelled: false,
        }
    }
}
