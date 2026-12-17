use super::cleanup_event;
use pumpkin_data::Enchantment;
use std::sync::Arc;
use tokio::sync::Mutex;

use crate::{
    events::ToFromWasmEvent,
    item_stack::{from_wit_enchantment, to_wit_enchantment},
    pumpkin::plugin::event::{
        EnchantItemEventData, EnchantmentOffer, EnchantmentValue as WitEnchantmentValue, Event,
        PrepareItemEnchantEventData,
    },
};
use pumpkin_core::plugin::enchantment::{
    enchant_item::EnchantItemEvent, prepare_item_enchant::PrepareItemEnchantEvent,
};
use pumpkin_wasm_host_common::state::PluginHostState;

impl ToFromWasmEvent for PrepareItemEnchantEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let item = state
            .add(Arc::new(Mutex::new(self.item.clone())))
            .expect("failed to add item stack resource");

        let offers = (0..3)
            .map(|i| EnchantmentOffer {
                cost: self.costs[i],
                enchantment_id: Enchantment::from_name(&self.enchantments[i])
                    .map_or(-1, |it| i32::from(it.id)),
                enchantment_level: self.levels[i],
            })
            .collect();

        Event::PrepareItemEnchantEvent(PrepareItemEnchantEventData {
            player,
            item,
            offers,
            bookshelf_count: self.bookshelf_count,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PrepareItemEnchantEvent(data) = event {
            for (i, offer) in data.offers.iter().enumerate().take(3) {
                self.costs[i] = offer.cost;
                self.enchantments[i] = u8::try_from(offer.enchantment_id)
                    .ok()
                    .and_then(Enchantment::from_id)
                    .map_or_else(String::new, |it| it.name.to_string());
                self.levels[i] = offer.enchantment_level;
            }
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PrepareItemEnchantEvent from WASM")
    }
}

impl ToFromWasmEvent for EnchantItemEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let item = state
            .add(Arc::new(Mutex::new(self.item.clone())))
            .expect("failed to add item stack resource");

        let enchantments_to_add = self
            .enchantments_to_add
            .iter()
            .map(|(enc, level)| WitEnchantmentValue {
                enchantment: to_wit_enchantment(enc),
                level: *level as u32,
            })
            .collect();

        Event::EnchantItemEvent(EnchantItemEventData {
            player,
            item,
            option: self.option,
            cost: self.exp_level_cost,
            enchantments_to_add,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::EnchantItemEvent(data) = event {
            self.exp_level_cost = data.cost;
            self.enchantments_to_add = data
                .enchantments_to_add
                .into_iter()
                .map(|value| (from_wit_enchantment(value.enchantment), value.level as i32))
                .collect();
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct EnchantItemEvent from WASM")
    }
}
