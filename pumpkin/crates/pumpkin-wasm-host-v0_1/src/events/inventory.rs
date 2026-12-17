use crate::{
    events::{
        ToFromWasmEvent, cleanup_event, consume_player, from_wasm_block_position,
        to_wasm_block_position,
    },
    pumpkin::plugin::event::{
        BrewEventData, BrewingStandFuelEventData, CraftItemEventData, Event, FurnaceBurnEventData,
        FurnaceExtractEventData, FurnaceSmeltEventData, FurnaceStartSmeltEventData,
        HopperInventorySearchEventData, InventoryCreativeEventData, InventoryDragEventData,
        InventoryInteractEventData, InventoryMoveItemEventData, InventoryOpenEventData,
        InventoryPickupItemEventData, PrepareAnvilEventData, PrepareGrindstoneEventData,
        PrepareInventoryResultEventData, PrepareItemCraftEventData, PrepareSmithingEventData,
        SmithItemEventData, TradeSelectEventData,
    },
};
use pumpkin_core::plugin::inventory::{
    brew::BrewEvent, brewing_stand_fuel::BrewingStandFuelEvent, craft_item::CraftItemEvent,
    furnace_burn::FurnaceBurnEvent, furnace_extract::FurnaceExtractEvent,
    furnace_smelt::FurnaceSmeltEvent, furnace_start_smelt::FurnaceStartSmeltEvent,
    hopper_inventory_search::HopperInventorySearchEvent,
    inventory_creative::InventoryCreativeEvent, inventory_drag::InventoryDragEvent,
    inventory_interact::InventoryInteractEvent, inventory_move_item::InventoryMoveItemEvent,
    inventory_open::InventoryOpenEvent, inventory_pickup_item::InventoryPickupItemEvent,
    prepare_anvil::PrepareAnvilEvent, prepare_grindstone::PrepareGrindstoneEvent,
    prepare_inventory_result::PrepareInventoryResultEvent,
    prepare_item_craft::PrepareItemCraftEvent, prepare_smithing::PrepareSmithingEvent,
    smith_item::SmithItemEvent, trade_select::TradeSelectEvent,
};
use pumpkin_wasm_host_common::state::PluginHostState;

impl ToFromWasmEvent for InventoryOpenEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::InventoryOpenEvent(InventoryOpenEventData {
            player,
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::InventoryOpenEvent(data) => Self {
                player: consume_player(state, &data.player),
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for InventoryDragEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::InventoryDragEvent(InventoryDragEventData {
            player,
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::InventoryDragEvent(data) => Self {
                player: consume_player(state, &data.player),
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for CraftItemEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::CraftItemEvent(CraftItemEventData {
            player,
            recipe_id: self.recipe_id.clone(),
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::CraftItemEvent(data) => Self {
                player: consume_player(state, &data.player),
                recipe_id: data.recipe_id,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for FurnaceSmeltEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::FurnaceSmeltEvent(FurnaceSmeltEventData {
            block_pos: to_wasm_block_position(self.block_pos),
            source_item: self.source.item.registry_key.to_string(),
            result_item: format!("minecraft:{}", self.result.item.registry_key),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::FurnaceSmeltEvent(data) = event {
            self.block_pos = from_wasm_block_position(data.block_pos);
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::FurnaceSmeltEvent(_) => panic!("Cannot construct FurnaceSmeltEvent from WASM"),
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for BrewEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::BrewEvent(BrewEventData {
            block_pos: to_wasm_block_position(self.block_pos),
            fuel_level: self.fuel_level,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::BrewEvent(data) = event {
            self.block_pos = from_wasm_block_position(data.block_pos);
            self.fuel_level = data.fuel_level;
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::BrewEvent(_) => panic!("Cannot construct BrewEvent from WASM"),
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for BrewingStandFuelEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::BrewingStandFuelEvent(BrewingStandFuelEventData {
            block_pos: to_wasm_block_position(self.block_pos),
            fuel_power: self.fuel_power,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::BrewingStandFuelEvent(data) = event {
            self.block_pos = from_wasm_block_position(data.block_pos);
            self.fuel_power = data.fuel_power;
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::BrewingStandFuelEvent(_) => {
                panic!("Cannot construct BrewingStandFuelEvent from WASM")
            }
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for FurnaceBurnEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::FurnaceBurnEvent(FurnaceBurnEventData {
            block_pos: to_wasm_block_position(self.block_pos),
            fuel_item: self.fuel.item.registry_key.to_string(),
            burn_time: self.burn_time,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::FurnaceBurnEvent(data) = event {
            self.block_pos = from_wasm_block_position(data.block_pos);
            self.burn_time = data.burn_time;
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::FurnaceBurnEvent(_) => panic!("Cannot construct FurnaceBurnEvent from WASM"),
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for FurnaceExtractEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::FurnaceExtractEvent(FurnaceExtractEventData {
            player,
            block_pos: to_wasm_block_position(self.block_pos),
            item_id: self.item.item.registry_key.to_string(),
            item_amount: self.item_amount,
            exp_gained: self.exp_gained,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        if let Event::FurnaceExtractEvent(data) = event {
            consume_player(state, &data.player);
            self.exp_gained = data.exp_gained;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::FurnaceExtractEvent(_) => {
                panic!("Cannot construct FurnaceExtractEvent from WASM")
            }
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for FurnaceStartSmeltEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::FurnaceStartSmeltEvent(FurnaceStartSmeltEventData {
            block_pos: to_wasm_block_position(self.block_pos),
            source_item: self.source.item.registry_key.to_string(),
            cooking_time: self.cooking_time,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::FurnaceStartSmeltEvent(data) = event {
            self.block_pos = from_wasm_block_position(data.block_pos);
            self.cooking_time = data.cooking_time;
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::FurnaceStartSmeltEvent(_) => {
                panic!("Cannot construct FurnaceStartSmeltEvent from WASM")
            }
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for HopperInventorySearchEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::HopperInventorySearchEvent(HopperInventorySearchEventData {
            block_pos: to_wasm_block_position(self.block_pos),
            search_pos: to_wasm_block_position(self.search_pos),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::HopperInventorySearchEvent(data) = event {
            self.block_pos = from_wasm_block_position(data.block_pos);
            self.search_pos = from_wasm_block_position(data.search_pos);
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::HopperInventorySearchEvent(_) => {
                panic!("Cannot construct HopperInventorySearchEvent from WASM")
            }
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for InventoryCreativeEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::InventoryCreativeEvent(InventoryCreativeEventData {
            player,
            slot: self.slot,
            item_id: self.item_id.clone(),
            item_count: self.item_count,
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::InventoryCreativeEvent(data) => Self {
                player: consume_player(state, &data.player),
                slot: data.slot,
                item_id: data.item_id,
                item_count: data.item_count,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for InventoryInteractEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::InventoryInteractEvent(InventoryInteractEventData {
            player,
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::InventoryInteractEvent(data) => Self {
                player: consume_player(state, &data.player),
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for InventoryMoveItemEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::InventoryMoveItemEvent(InventoryMoveItemEventData {
            source_pos: to_wasm_block_position(self.source_pos),
            target_pos: to_wasm_block_position(self.target_pos),
            item_id: self.item.item.registry_key.to_string(),
            item_amount: u32::from(self.item.item_count),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::InventoryMoveItemEvent(data) = event {
            self.source_pos = from_wasm_block_position(data.source_pos);
            self.target_pos = from_wasm_block_position(data.target_pos);
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::InventoryMoveItemEvent(_) => {
                panic!("Cannot construct InventoryMoveItemEvent from WASM")
            }
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for InventoryPickupItemEvent {
    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        Event::InventoryPickupItemEvent(InventoryPickupItemEventData {
            block_pos: to_wasm_block_position(self.block_pos),
            item_entity_id: self.item_entity_id,
            item_id: self.item.item.registry_key.to_string(),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::InventoryPickupItemEvent(data) = event {
            self.block_pos = from_wasm_block_position(data.block_pos);
            self.item_entity_id = data.item_entity_id;
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::InventoryPickupItemEvent(_) => {
                panic!("Cannot construct InventoryPickupItemEvent from WASM")
            }
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PrepareAnvilEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::PrepareAnvilEvent(PrepareAnvilEventData {
            player,
            rename_text: self.rename_text.clone(),
            repair_cost: self.repair_cost,
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PrepareAnvilEvent(data) => Self {
                player: consume_player(state, &data.player),
                rename_text: data.rename_text,
                repair_cost: data.repair_cost,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PrepareGrindstoneEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::PrepareGrindstoneEvent(PrepareGrindstoneEventData {
            player,
            result_item: self.result_item.clone(),
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PrepareGrindstoneEvent(data) => Self {
                player: consume_player(state, &data.player),
                result_item: data.result_item,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PrepareInventoryResultEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::PrepareInventoryResultEvent(PrepareInventoryResultEventData {
            player,
            result_item: self.result_item.clone(),
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PrepareInventoryResultEvent(data) => Self {
                player: consume_player(state, &data.player),
                result_item: data.result_item,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PrepareItemCraftEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::PrepareItemCraftEvent(PrepareItemCraftEventData {
            player,
            recipe_id: self.recipe_id.clone(),
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PrepareItemCraftEvent(data) => Self {
                player: consume_player(state, &data.player),
                recipe_id: data.recipe_id,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PrepareSmithingEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::PrepareSmithingEvent(PrepareSmithingEventData {
            player,
            result_item: self.result_item.clone(),
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PrepareSmithingEvent(data) => Self {
                player: consume_player(state, &data.player),
                result_item: data.result_item,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for SmithItemEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::SmithItemEvent(SmithItemEventData {
            player,
            recipe_id: self.recipe_id.clone(),
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::SmithItemEvent(data) => Self {
                player: consume_player(state, &data.player),
                recipe_id: data.recipe_id,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for TradeSelectEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::TradeSelectEvent(TradeSelectEventData {
            player,
            slot_index: self.slot_index,
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::TradeSelectEvent(data) => Self {
                player: consume_player(state, &data.player),
                slot_index: data.slot_index,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}
