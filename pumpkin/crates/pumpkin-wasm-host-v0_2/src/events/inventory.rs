use crate::{
    events::{
        CleanupEvent, ToFromWasmEvent, consume_player, enchantment::consume_item_stack,
        entity::add_item_stack, to_wasm_block_position,
    },
    pumpkin::plugin::event::{
        BrewEvent as BrewEventData, BrewingStandFuelEvent as BrewingStandFuelEventData,
        CraftItemEvent as CraftItemEventData, FurnaceBurnEvent as FurnaceBurnEventData,
        FurnaceExtractEvent as FurnaceExtractEventData, FurnaceSmeltEvent as FurnaceSmeltEventData,
        FurnaceStartSmeltEvent as FurnaceStartSmeltEventData,
        HopperInventorySearchEvent as HopperInventorySearchEventData,
        InventoryCreativeEvent as InventoryCreativeEventData,
        InventoryDragEvent as InventoryDragEventData,
        InventoryInteractEvent as InventoryInteractEventData,
        InventoryMoveItemEvent as InventoryMoveItemEventData,
        InventoryOpenEvent as InventoryOpenEventData,
        InventoryPickupItemEvent as InventoryPickupItemEventData,
        PrepareAnvilEvent as PrepareAnvilEventData,
        PrepareGrindstoneEvent as PrepareGrindstoneEventData,
        PrepareInventoryResultEvent as PrepareInventoryResultEventData,
        PrepareItemCraftEvent as PrepareItemCraftEventData,
        PrepareSmithingEvent as PrepareSmithingEventData, SmithItemEvent as SmithItemEventData,
        TradeSelectEvent as TradeSelectEventData,
    },
};
use pumpkin_core::plugin::inventory::{
    brew::BrewEvent,
    brewing_stand_fuel::BrewingStandFuelEvent,
    craft_item::CraftItemEvent,
    furnace_burn::FurnaceBurnEvent,
    furnace_extract::FurnaceExtractEvent,
    furnace_smelt::FurnaceSmeltEvent,
    furnace_start_smelt::FurnaceStartSmeltEvent,
    hopper_inventory_search::{HopperContainerType, HopperInventorySearchEvent},
    inventory_creative::InventoryCreativeEvent,
    inventory_drag::InventoryDragEvent,
    inventory_interact::InventoryInteractEvent,
    inventory_move_item::InventoryMoveItemEvent,
    inventory_open::InventoryOpenEvent,
    inventory_pickup_item::InventoryPickupItemEvent,
    prepare_anvil::PrepareAnvilEvent,
    prepare_grindstone::PrepareGrindstoneEvent,
    prepare_inventory_result::PrepareInventoryResultEvent,
    prepare_item_craft::PrepareItemCraftEvent,
    prepare_smithing::PrepareSmithingEvent,
    smith_item::SmithItemEvent,
    trade_select::TradeSelectEvent,
};
use pumpkin_wasm_host_common::state::PluginHostState;

impl ToFromWasmEvent for InventoryOpenEvent {
    type Wit = InventoryOpenEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Self::Wit {
            player,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for InventoryDragEvent {
    type Wit = InventoryDragEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Self::Wit {
            player,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for CraftItemEvent {
    type Wit = CraftItemEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Self::Wit {
            player,
            recipe_id: self.recipe_id.clone(),
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            recipe_id: data.recipe_id,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for FurnaceSmeltEvent {
    type Wit = FurnaceSmeltEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        let source = add_item_stack(state, &self.source);
        let result = add_item_stack(state, &self.result);
        Self::Wit {
            target_world,
            block_pos: to_wasm_block_position(self.block_pos),
            source_item: super::to_wasm_key(self.source.item.registry_key),
            result_item: format!("minecraft:{}", self.result.item.registry_key),
            source,
            result,
            recipe_id: self.recipe_id.clone(),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        self.result = consume_item_stack(state, &data.result);
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct FurnaceSmeltEvent from WASM");
    }
}

impl ToFromWasmEvent for BrewEvent {
    type Wit = BrewEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        let results = self
            .results
            .iter()
            .map(|result| add_item_stack(state, result))
            .collect();
        Self::Wit {
            target_world,
            block_pos: to_wasm_block_position(self.block_pos),
            fuel_level: self.fuel_level,
            results,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        self.results = data
            .results
            .iter()
            .map(|result| consume_item_stack(state, result))
            .collect();
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct BrewEvent from WASM");
    }
}

impl ToFromWasmEvent for BrewingStandFuelEvent {
    type Wit = BrewingStandFuelEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        let fuel = add_item_stack(state, &self.fuel);
        Self::Wit {
            target_world,
            block_pos: to_wasm_block_position(self.block_pos),
            fuel_power: self.fuel_power,
            fuel,
            consuming: self.consuming,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        self.fuel_power = data.fuel_power;
        self.consuming = data.consuming;
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct BrewingStandFuelEvent from WASM");
    }
}

impl ToFromWasmEvent for FurnaceBurnEvent {
    type Wit = FurnaceBurnEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        let fuel = add_item_stack(state, &self.fuel);
        Self::Wit {
            target_world,
            block_pos: to_wasm_block_position(self.block_pos),
            fuel_item: super::to_wasm_key(self.fuel.item.registry_key),
            burn_time: self.burn_time,
            fuel,
            burning: self.burning,
            consume_fuel: self.consume_fuel,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        self.burn_time = data.burn_time;
        self.burning = data.burning;
        self.consume_fuel = data.consume_fuel;
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct FurnaceBurnEvent from WASM");
    }
}

impl ToFromWasmEvent for FurnaceExtractEvent {
    type Wit = FurnaceExtractEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let item = add_item_stack(state, &self.item);

        Self::Wit {
            player,
            block_pos: to_wasm_block_position(self.block_pos),
            item_id: super::to_wasm_key(self.item.item.registry_key),
            item_amount: self.item_amount,
            exp_gained: self.exp_gained,
            item,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.exp_gained = data.exp_gained;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct FurnaceExtractEvent from WASM");
    }
}

impl ToFromWasmEvent for FurnaceStartSmeltEvent {
    type Wit = FurnaceStartSmeltEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        let source = add_item_stack(state, &self.source);
        Self::Wit {
            target_world,
            block_pos: to_wasm_block_position(self.block_pos),
            source_item: super::to_wasm_key(self.source.item.registry_key),
            cooking_time: self.cooking_time,
            source,
            recipe_id: self.recipe_id.clone(),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        self.cooking_time = data.cooking_time;
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct FurnaceStartSmeltEvent from WASM");
    }
}

impl ToFromWasmEvent for HopperInventorySearchEvent {
    type Wit = HopperInventorySearchEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            target_world,
            block_pos: to_wasm_block_position(self.block_pos),
            search_pos: to_wasm_block_position(self.search_pos),
            source: self.container_type == HopperContainerType::Source,
            has_container: self.has_container,
            container_entity_id: self.container_entity_id,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct HopperInventorySearchEvent from WASM");
    }
}

impl ToFromWasmEvent for InventoryCreativeEvent {
    type Wit = InventoryCreativeEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Self::Wit {
            player,
            slot: self.slot,
            item_id: super::to_wasm_key(&self.item_id),
            item_count: self.item_count,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            slot: data.slot,
            item_id: super::from_wasm_key(data.item_id),
            item_count: data.item_count,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for InventoryInteractEvent {
    type Wit = InventoryInteractEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Self::Wit {
            player,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for InventoryMoveItemEvent {
    type Wit = InventoryMoveItemEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        let item = add_item_stack(state, &self.item);
        Self::Wit {
            target_world,
            source_pos: to_wasm_block_position(self.source_pos),
            target_pos: to_wasm_block_position(self.target_pos),
            item_id: super::to_wasm_key(self.item.item.registry_key),
            item_amount: u32::from(self.item.item_count),
            source_entity_id: self.source_entity_id,
            target_entity_id: self.target_entity_id,
            source_initiated: self.source_initiated,
            item,
            item_used: self.item_used,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        self.item = consume_item_stack(state, &data.item);
        self.item_used = data.item_used;
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct InventoryMoveItemEvent from WASM");
    }
}

impl ToFromWasmEvent for InventoryPickupItemEvent {
    type Wit = InventoryPickupItemEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        let item = add_item_stack(state, &self.item);
        Self::Wit {
            target_world,
            block_pos: to_wasm_block_position(self.block_pos),
            item_entity_id: self.item_entity_id,
            item_id: super::to_wasm_key(self.item.item.registry_key),
            item,
            container_entity_id: self.container_entity_id,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct InventoryPickupItemEvent from WASM");
    }
}

impl ToFromWasmEvent for PrepareAnvilEvent {
    type Wit = PrepareAnvilEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Self::Wit {
            player,
            rename_text: self.rename_text.clone(),
            repair_cost: self.repair_cost,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            rename_text: data.rename_text,
            repair_cost: data.repair_cost,
        }
    }
}

impl ToFromWasmEvent for PrepareGrindstoneEvent {
    type Wit = PrepareGrindstoneEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Self::Wit {
            player,
            result_item: self.result_item.as_deref().map(super::to_wasm_key),
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            result_item: data.result_item.map(super::from_wasm_key),
        }
    }
}

impl ToFromWasmEvent for PrepareInventoryResultEvent {
    type Wit = PrepareInventoryResultEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Self::Wit {
            player,
            result_item: self.result_item.as_deref().map(super::to_wasm_key),
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            result_item: data.result_item.map(super::from_wasm_key),
        }
    }
}

impl ToFromWasmEvent for PrepareItemCraftEvent {
    type Wit = PrepareItemCraftEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Self::Wit {
            player,
            recipe_id: self.recipe_id.clone(),
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            recipe_id: data.recipe_id,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PrepareSmithingEvent {
    type Wit = PrepareSmithingEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Self::Wit {
            player,
            result_item: self.result_item.as_deref().map(super::to_wasm_key),
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            result_item: data.result_item.map(super::from_wasm_key),
        }
    }
}

impl ToFromWasmEvent for SmithItemEvent {
    type Wit = SmithItemEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Self::Wit {
            player,
            recipe_id: self.recipe_id.clone(),
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            recipe_id: data.recipe_id,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for TradeSelectEvent {
    type Wit = TradeSelectEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Self::Wit {
            player,
            slot_index: self.slot_index,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            slot_index: data.slot_index,
            cancelled: data.cancelled,
        }
    }
}
