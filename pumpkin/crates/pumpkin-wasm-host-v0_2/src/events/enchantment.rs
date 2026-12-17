use super::{CleanupEvent, entity::add_item_stack, to_wasm_block_position};
use pumpkin_data::Enchantment;
use pumpkin_data::item_stack::ItemStack;
use std::sync::Arc;
use tokio::sync::Mutex;
use wasmtime::component::Resource;

use crate::{
    events::ToFromWasmEvent,
    pumpkin::plugin::event::{
        EnchantItemEvent as EnchantItemEventData,
        PrepareItemEnchantEvent as PrepareItemEnchantEventData,
    },
};
use pumpkin_core::plugin::enchantment::{
    enchant_item::EnchantItemEvent, prepare_item_enchant::PrepareItemEnchantEvent,
};
use pumpkin_wasm_host_common::state::PluginHostState;

pub(super) fn consume_item_stack(
    state: &mut PluginHostState,
    item: &Resource<crate::pumpkin::plugin::item_stack::ItemStack>,
) -> ItemStack {
    let mutex = state
        .resource_table
        .delete::<Arc<Mutex<ItemStack>>>(Resource::new_own(item.rep()))
        .expect("invalid item stack resource handle");
    mutex.try_lock().expect("lock item stack").clone()
}

impl ToFromWasmEvent for PrepareItemEnchantEvent {
    type Wit = PrepareItemEnchantEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let item = add_item_stack(state, &self.item);
        Self::Wit {
            player,
            block_pos: to_wasm_block_position(self.block_pos),
            item,
            costs: self.costs.clone(),
            enchantments: self.enchantments.clone(),
            levels: self.levels.clone(),
            bookshelf_count: self.bookshelf_count,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.costs.clone_from(&data.costs);
        self.enchantments.clone_from(&data.enchantments);
        self.levels.clone_from(&data.levels);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PrepareItemEnchantEvent from WASM")
    }
}

impl ToFromWasmEvent for EnchantItemEvent {
    type Wit = EnchantItemEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let item = add_item_stack(state, &self.item);
        Self::Wit {
            player,
            block_pos: to_wasm_block_position(self.block_pos),
            item,
            exp_level_cost: self.exp_level_cost,
            enchantments_to_add: self
                .enchantments_to_add
                .iter()
                .map(|(enchantment, level)| (enchantment.name.to_string(), *level))
                .collect(),
            hint: self.hint.to_string(),
            hint_level: self.hint_level,
            option: self.option,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        self.item = consume_item_stack(state, &data.item);
        data.cleanup_event(state);
        self.exp_level_cost = data.exp_level_cost;
        self.enchantments_to_add = data
            .enchantments_to_add
            .iter()
            .filter_map(|(name, level)| Some((Enchantment::from_name(name)?, *level)))
            .collect();
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct EnchantItemEvent from WASM")
    }
}
