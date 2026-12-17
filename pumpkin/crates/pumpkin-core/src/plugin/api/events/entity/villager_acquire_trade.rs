use std::borrow::Cow;

use pumpkin_data::item_stack::ItemStack;
use pumpkin_macros::{Event, cancellable};
use pumpkin_protocol::codec::item_stack_seralizer::ItemStackSerializer;
use pumpkin_protocol::java::client::play::MerchantOffer;

/// Paper's `MerchantRecipe` of a villager offer (`CraftMerchantRecipe` over a `MerchantOffer`).
///
/// Paper's `ignoreDiscounts` is not here: Pumpkin's offers have no such flag (it is always
/// false, as for every vanilla offer).
#[derive(Clone)]
pub struct MerchantRecipe {
    pub result: ItemStack,
    /// The first cost and, if the offer has one, the second. Paper uses only the first two.
    pub ingredients: Vec<ItemStack>,
    pub uses: i32,
    pub max_uses: i32,
    pub experience_reward: bool,
    pub villager_experience: i32,
    pub price_multiplier: f32,
    pub demand: i32,
    pub special_price: i32,
}

impl MerchantRecipe {
    /// A recipe of nothing, for an event that a plugin made without one.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            result: ItemStack::EMPTY.clone(),
            ingredients: Vec::new(),
            uses: 0,
            max_uses: 0,
            experience_reward: false,
            villager_experience: 0,
            price_multiplier: 0.0,
            demand: 0,
            special_price: 0,
        }
    }

    /// Paper `MerchantOffer.asBukkit()`: the result, the base cost A and the cost B if present.
    #[must_use]
    pub fn from_offer(offer: &MerchantOffer) -> Self {
        let mut ingredients = vec![offer.base_cost_a.0.as_ref().clone()];
        if let Some(cost_b) = &offer.cost_b {
            ingredients.push(cost_b.0.as_ref().clone());
        }
        Self {
            result: offer.output.0.as_ref().clone(),
            ingredients,
            uses: offer.uses,
            max_uses: offer.max_uses,
            experience_reward: offer.reward_exp,
            villager_experience: offer.xp,
            price_multiplier: offer.price_multiplier,
            demand: offer.demand,
            special_price: offer.special_price,
        }
    }

    /// Paper `CraftMerchantRecipe.fromBukkit(recipe).toMinecraft()`, or `None` for a recipe
    /// without ingredients, which `AbstractVillager.tryAcquireTrade` does not add.
    #[must_use]
    pub fn to_offer(&self) -> Option<MerchantOffer> {
        let base_cost_a = self.ingredients.first()?.clone();
        Some(MerchantOffer {
            base_cost_a: ItemStackSerializer(Cow::Owned(base_cost_a)),
            output: ItemStackSerializer(Cow::Owned(self.result.clone())),
            cost_b: self
                .ingredients
                .get(1)
                .map(|stack| ItemStackSerializer(Cow::Owned(stack.clone()))),
            reward_exp: self.experience_reward,
            uses: self.uses,
            max_uses: self.max_uses,
            xp: self.villager_experience,
            special_price: self.special_price,
            price_multiplier: self.price_multiplier,
            demand: self.demand,
        })
    }

    /// What Paper's live `CraftMerchantRecipe` setters change in the offer itself: everything
    /// but the items, which only `toMinecraft` copies.
    pub const fn apply_values_to(&self, offer: &mut MerchantOffer) {
        offer.uses = self.uses;
        offer.max_uses = self.max_uses;
        offer.reward_exp = self.experience_reward;
        offer.xp = self.villager_experience;
        offer.price_multiplier = self.price_multiplier;
        offer.demand = self.demand;
        offer.special_price = self.special_price;
    }

    /// [`Self::apply_values_to`] for the values that differ from `before` only, so a change
    /// made to the live offer while the event ran (a trade on another thread) is kept where
    /// no listener set that value. In Paper the recipe is the live offer, so both are seen.
    pub const fn apply_changed_values_to(&self, before: &Self, offer: &mut MerchantOffer) {
        if self.uses != before.uses {
            offer.uses = self.uses;
        }
        if self.max_uses != before.max_uses {
            offer.max_uses = self.max_uses;
        }
        if self.experience_reward != before.experience_reward {
            offer.reward_exp = self.experience_reward;
        }
        if self.villager_experience != before.villager_experience {
            offer.xp = self.villager_experience;
        }
        if self.price_multiplier.to_bits() != before.price_multiplier.to_bits() {
            offer.price_multiplier = self.price_multiplier;
        }
        if self.demand != before.demand {
            offer.demand = self.demand;
        }
        if self.special_price != before.special_price {
            offer.special_price = self.special_price;
        }
    }
}

/// An event that occurs when a villager acquires a new trade.
///
/// Paper `AbstractVillager.tryAcquireTrade`: cancelled, the offer is not added; otherwise the
/// recipe the listeners left is added, unless it has no ingredients.
#[cancellable]
#[derive(Event, Clone)]
pub struct VillagerAcquireTradeEvent {
    /// The ID of the villager entity.
    pub entity_id: i32,

    /// The index the offer gets in the villager's offers if it is added.
    pub recipe_index: i32,

    /// The offer that is added.
    pub recipe: MerchantRecipe,
}

impl VillagerAcquireTradeEvent {
    #[must_use]
    pub const fn new(entity_id: i32, recipe_index: i32, recipe: MerchantRecipe) -> Self {
        Self {
            entity_id,
            recipe_index,
            recipe,
            cancelled: false,
        }
    }
}
