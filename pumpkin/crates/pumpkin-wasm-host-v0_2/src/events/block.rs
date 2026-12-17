use crate::pumpkin::plugin::event::TargetHitEvent as TargetHitEventData;
use crate::pumpkin::plugin::event::VaultChangeStateEvent as VaultChangeStateEventData;
use pumpkin_core::plugin::block::TargetHitEvent;
use pumpkin_core::plugin::block::VaultChangeStateEvent;
use pumpkin_data::BlockStateId;
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;
use tokio::sync::Mutex;

use crate::{
    events::{
        CleanupEvent, ToFromWasmEvent, consume_player, consume_world,
        enchantment::consume_item_stack,
        entity::{add_item_stack, add_item_stacks, consume_item_stacks},
        from_wasm_block_name, from_wasm_block_position, from_wasm_hand, from_wasm_position,
        to_wasm_block_name, to_wasm_block_position, to_wasm_hand, to_wasm_position,
    },
    pumpkin::plugin::common::BlockPos as WitBlockPos,
    pumpkin::plugin::event::{
        BellResonateEvent as BellResonateEventData, BellRingEvent as BellRingEventData,
        BlockBreakEvent as BlockBreakEventData, BlockBrushEvent as BlockBrushEventData,
        BlockBurnEvent as BlockBurnEventData, BlockCanBuildEvent as BlockCanBuildEventData,
        BlockCookEvent as BlockCookEventData, BlockDamageAbortEvent as BlockDamageAbortEventData,
        BlockDamageEvent as BlockDamageEventData,
        BlockDispenseArmorEvent as BlockDispenseArmorEventData,
        BlockDispenseEvent as BlockDispenseEventData,
        BlockDispenseLootEvent as BlockDispenseLootEventData,
        BlockDropItemEvent as BlockDropItemEventData, BlockExpEvent as BlockExpEventData,
        BlockExplodeEvent as BlockExplodeEventData, BlockFadeEvent as BlockFadeEventData,
        BlockFertilizeEvent as BlockFertilizeEventData, BlockFormEvent as BlockFormEventData,
        BlockFromToEvent as BlockFromToEventData, BlockGrowEvent as BlockGrowEventData,
        BlockIgniteEvent as BlockIgniteEventData, BlockMultiPlaceEvent as BlockMultiPlaceEventData,
        BlockPhysicsEvent as BlockPhysicsEventData,
        BlockPistonExtendEvent as BlockPistonExtendEventData,
        BlockPistonRetractEvent as BlockPistonRetractEventData,
        BlockPlaceEvent as BlockPlaceEventData, BlockReceiveGameEvent as BlockReceiveGameEventData,
        BlockRedstoneEvent as BlockRedstoneEventData,
        BlockShearEntityEvent as BlockShearEntityEventData,
        BlockSpreadEvent as BlockSpreadEventData, BrewingStartEvent as BrewingStartEventData,
        CampfireStartEvent as CampfireStartEventData,
        CauldronLevelChangeEvent as CauldronLevelChangeEventData,
        CrafterCraftEvent as CrafterCraftEventData,
        EntityBlockFormEvent as EntityBlockFormEventData,
        FluidLevelChangeEvent as FluidLevelChangeEventData,
        InventoryBlockStartEvent as InventoryBlockStartEventData,
        LeavesDecayEvent as LeavesDecayEventData, MoistureChangeEvent as MoistureChangeEventData,
        NotePlayEvent as NotePlayEventData, SculkBloomEvent as SculkBloomEventData,
        SignChangeEvent as SignChangeEventData, SpongeAbsorbEvent as SpongeAbsorbEventData,
        TntPrimeEvent as TntPrimeEventData, VaultDisplayItemEvent as VaultDisplayItemEventData,
    },
};
use pumpkin_core::plugin::block::{
    bell_resonate::BellResonateEvent,
    bell_ring::BellRingEvent,
    block_break::BlockBreakEvent,
    block_brush::BlockBrushEvent,
    block_burn::BlockBurnEvent,
    block_can_build::BlockCanBuildEvent,
    block_cook::BlockCookEvent,
    block_damage::BlockDamageEvent,
    block_damage_abort::BlockDamageAbortEvent,
    block_dispense::BlockDispenseEvent,
    block_dispense_armor::BlockDispenseArmorEvent,
    block_dispense_loot::BlockDispenseLootEvent,
    block_drop_item::BlockDropItemEvent,
    block_exp::BlockExpEvent,
    block_explode::BlockExplodeEvent,
    block_fade::BlockFadeEvent,
    block_fertilize::BlockFertilizeEvent,
    block_form::BlockFormEvent,
    block_from_to::BlockFromToEvent,
    block_grow::BlockGrowEvent,
    block_ignite::BlockIgniteEvent,
    block_multi_place::BlockMultiPlaceEvent,
    block_physics::BlockPhysicsEvent,
    block_piston::{BlockPistonExtendEvent, BlockPistonRetractEvent},
    block_place::BlockPlaceEvent,
    block_receive_game::BlockReceiveGameEvent,
    block_redstone::BlockRedstoneEvent,
    block_shear_entity::BlockShearEntityEvent,
    block_spread::BlockSpreadEvent,
    brewing_start::BrewingStartEvent,
    campfire_start::CampfireStartEvent,
    cauldron_level_change::CauldronLevelChangeEvent,
    crafter_craft::CrafterCraftEvent,
    entity_block_form::EntityBlockFormEvent,
    fluid_level_change::FluidLevelChangeEvent,
    inventory_block_start::InventoryBlockStartEvent,
    leaves_decay::LeavesDecayEvent,
    moisture_change::MoistureChangeEvent,
    note_play::NotePlayEvent,
    sculk_bloom::SculkBloomEvent,
    sign_change::SignChangeEvent,
    sponge_absorb::SpongeAbsorbEvent,
    tnt_prime::TNTPrimeEvent,
    vault_display_item::VaultDisplayItemEvent,
};
use pumpkin_wasm_host_common::state::PluginHostState;

impl ToFromWasmEvent for BlockRedstoneEvent {
    type Wit = BlockRedstoneEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");

        Self::Wit {
            target_world,
            state_id: self.block_state_id.as_u16(),
            block_pos: to_wasm_block_position(self.block_pos),
            old_current: self.old_current,
            new_current: self.new_current,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            world: consume_world(state, &data.target_world),
            block_state_id: BlockStateId::new_or_air(data.state_id),
            block_pos: from_wasm_block_position(data.block_pos),
            old_current: data.old_current,
            new_current: data.new_current,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for BlockBreakEvent {
    type Wit = BlockBreakEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = self.player.as_ref().map(|player| {
            state
                .add(player.clone())
                .expect("failed to add player resource")
        });

        Self::Wit {
            player,
            block: to_wasm_block_name(self.block),
            block_pos: to_wasm_block_position(self.block_position),
            exp: self.exp,
            should_drop: self.drop,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: data.player.map(|player| consume_player(state, &player)),
            block: from_wasm_block_name(&data.block),
            block_position: from_wasm_block_position(data.block_pos),
            exp: data.exp,
            drop: data.should_drop,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for BlockBurnEvent {
    type Wit = BlockBurnEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            igniting_block: to_wasm_block_name(self.igniting_block),
            igniting_pos: to_wasm_block_position(self.igniting_pos),
            block: to_wasm_block_name(self.block),
            block_pos: to_wasm_block_position(self.block_pos),
            target_world,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            world: consume_world(state, &data.target_world),
            igniting_block: from_wasm_block_name(&data.igniting_block),
            igniting_pos: from_wasm_block_position(data.igniting_pos),
            block: from_wasm_block_name(&data.block),
            block_pos: from_wasm_block_position(data.block_pos),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for BlockCanBuildEvent {
    type Wit = BlockCanBuildEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Self::Wit {
            block_to_build: to_wasm_block_name(self.block_to_build),
            buildable: self.buildable,
            player,
            block: to_wasm_block_name(self.block),
            block_pos: to_wasm_block_position(self.block_position),
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            block_to_build: from_wasm_block_name(&data.block_to_build),
            buildable: data.buildable,
            player: consume_player(state, &data.player),
            block: from_wasm_block_name(&data.block),
            block_position: from_wasm_block_position(data.block_pos),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for BlockGrowEvent {
    type Wit = BlockGrowEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");

        Self::Wit {
            target_world,
            old_block: to_wasm_block_name(self.old_block),
            old_state_id: self.old_state_id.as_u16(),
            new_block: to_wasm_block_name(self.new_block),
            new_state_id: self.new_state_id.as_u16(),
            block_pos: to_wasm_block_position(self.block_pos),
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            world: consume_world(state, &data.target_world),
            old_block: from_wasm_block_name(&data.old_block),
            old_state_id: BlockStateId::new_or_air(data.old_state_id),
            new_block: from_wasm_block_name(&data.new_block),
            new_state_id: BlockStateId::new_or_air(data.new_state_id),
            block_pos: from_wasm_block_position(data.block_pos),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for BlockPlaceEvent {
    type Wit = BlockPlaceEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Self::Wit {
            player,
            block_placed: to_wasm_block_name(self.block_placed),
            block_placed_against: to_wasm_block_name(self.block_placed_against),
            placed_state_id: self.placed_state_id.as_u16(),
            against_pos: to_wasm_block_position(self.against_position),
            hand: to_wasm_hand(self.hand),
            block_pos: to_wasm_block_position(self.block_position),
            can_build: self.can_build,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            block_placed: from_wasm_block_name(&data.block_placed),
            block_placed_against: from_wasm_block_name(&data.block_placed_against),
            placed_state_id: BlockStateId::new_or_air(data.placed_state_id),
            against_position: from_wasm_block_position(data.against_pos),
            hand: from_wasm_hand(data.hand),
            block_position: from_wasm_block_position(data.block_pos),
            can_build: data.can_build,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for BlockDamageEvent {
    type Wit = BlockDamageEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let item = add_item_stack(state, &self.item);
        Self::Wit {
            player,
            block_pos: to_wasm_block_position(self.block_pos),
            face: crate::world::to_wasm_block_direction(self.face),
            item,
            insta_break: self.insta_break,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.insta_break = data.insta_break;
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct BlockDamageEvent from WASM")
    }
}

impl ToFromWasmEvent for BlockIgniteEvent {
    type Wit = BlockIgniteEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            target_world,
            igniting_block: to_wasm_block_name(self.igniting_block),
            igniting_block_pos: self.igniting_block_pos.map(to_wasm_block_position),
            cause: format!("{:?}", self.cause),
            entity_id: self.entity_id,
            block_pos: to_wasm_block_position(self.block_pos),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct BlockIgniteEvent from WASM")
    }
}

impl ToFromWasmEvent for BlockFromToEvent {
    type Wit = BlockFromToEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            target_world,
            block: to_wasm_block_name(self.block),
            from_pos: to_wasm_block_position(self.from_pos),
            to_pos: to_wasm_block_position(self.to_pos),
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            world: consume_world(state, &data.target_world),
            block: from_wasm_block_name(&data.block),
            from_pos: from_wasm_block_position(data.from_pos),
            to_pos: from_wasm_block_position(data.to_pos),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for BlockFormEvent {
    type Wit = BlockFormEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            target_world,
            block: to_wasm_block_name(self.block),
            new_state_id: self.new_state_id.as_u16(),
            block_pos: to_wasm_block_position(self.block_pos),
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            world: consume_world(state, &data.target_world),
            block: from_wasm_block_name(&data.block),
            new_state_id: BlockStateId::new_or_air(data.new_state_id),
            block_pos: from_wasm_block_position(data.block_pos),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for BlockFadeEvent {
    type Wit = BlockFadeEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            target_world,
            block: to_wasm_block_name(self.block),
            new_state_id: self.new_state_id.as_u16(),
            block_pos: to_wasm_block_position(self.block_pos),
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            world: consume_world(state, &data.target_world),
            block: from_wasm_block_name(&data.block),
            new_state_id: BlockStateId::new_or_air(data.new_state_id),
            block_pos: from_wasm_block_position(data.block_pos),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for BlockDispenseEvent {
    type Wit = BlockDispenseEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        let item = add_item_stack(state, &self.item);
        Self::Wit {
            target_world,
            block_pos: to_wasm_block_position(self.block_pos),
            item_name: super::to_wasm_key(self.item.item.registry_key),
            item,
            velocity: to_wasm_position(self.velocity),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        self.item = consume_item_stack(state, &data.item);
        self.velocity = from_wasm_position(data.velocity);
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct BlockDispenseEvent from WASM");
    }
}

impl ToFromWasmEvent for BlockExplodeEvent {
    type Wit = BlockExplodeEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            target_world,
            blocks: self
                .blocks
                .iter()
                .copied()
                .map(to_wasm_block_position)
                .collect(),
            block_pos: to_wasm_block_position(self.block_pos),
            yield_rate: self.yield_rate,
            triggers_blocks: self.triggers_blocks,
            drop_decay: self.drop_decay,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            world: consume_world(state, &data.target_world),
            blocks: data
                .blocks
                .into_iter()
                .map(from_wasm_block_position)
                .collect(),
            block_pos: from_wasm_block_position(data.block_pos),
            yield_rate: data.yield_rate,
            triggers_blocks: data.triggers_blocks,
            drop_decay: data.drop_decay,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for BlockPhysicsEvent {
    type Wit = BlockPhysicsEventData;

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Self::Wit {
        Self::Wit {
            world_id: <crate::pumpkin::plugin::uuid::Uuid as crate::uuid::UuidExt>::to_wit(
                &self.world.uuid,
            ),
            block_pos: to_wasm_block_position(self.block_pos),
            state: self.state.as_u16(),
            changed_pos: to_wasm_block_position(self.changed_pos),
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct BlockPhysicsEvent from WASM")
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, _state: &mut PluginHostState) {
        self.cancelled = data.cancelled;
    }
}

impl ToFromWasmEvent for BlockPistonExtendEvent {
    type Wit = BlockPistonExtendEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            target_world,
            blocks: self
                .blocks
                .iter()
                .copied()
                .map(to_wasm_block_position)
                .collect(),
            block_pos: to_wasm_block_position(self.block_pos),
            direction: self.direction.clone(),
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            world: consume_world(state, &data.target_world),
            blocks: data
                .blocks
                .into_iter()
                .map(from_wasm_block_position)
                .collect(),
            block_pos: from_wasm_block_position(data.block_pos),
            direction: data.direction,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for BlockPistonRetractEvent {
    type Wit = BlockPistonRetractEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            target_world,
            blocks: self
                .blocks
                .iter()
                .copied()
                .map(to_wasm_block_position)
                .collect(),
            block_pos: to_wasm_block_position(self.block_pos),
            direction: self.direction.clone(),
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            world: consume_world(state, &data.target_world),
            blocks: data
                .blocks
                .into_iter()
                .map(from_wasm_block_position)
                .collect(),
            block_pos: from_wasm_block_position(data.block_pos),
            direction: data.direction,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for NotePlayEvent {
    type Wit = NotePlayEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            target_world,
            block_pos: to_wasm_block_position(self.block_pos),
            instrument: self.instrument.clone(),
            note: self.note,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            world: consume_world(state, &data.target_world),
            block_pos: from_wasm_block_position(data.block_pos),
            instrument: data.instrument,
            note: data.note,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for SignChangeEvent {
    type Wit = SignChangeEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Self::Wit {
            player,
            block_pos: to_wasm_block_position(self.block_pos),
            lines: self.lines.clone(),
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            block_pos: from_wasm_block_position(data.block_pos),
            lines: data.lines,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for SpongeAbsorbEvent {
    type Wit = SpongeAbsorbEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            target_world,
            block_pos: to_wasm_block_position(self.block_pos),
            blocks: self
                .blocks
                .iter()
                .map(|pos| to_wasm_block_position(*pos))
                .collect(),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        self.blocks = data
            .blocks
            .iter()
            .map(|pos| from_wasm_block_position(*pos))
            .collect();
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct SpongeAbsorbEvent from WASM");
    }
}

impl ToFromWasmEvent for TNTPrimeEvent {
    type Wit = TntPrimeEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            target_world,
            block_pos: to_wasm_block_position(self.block_pos),
            prime_reason: self.prime_reason.clone(),
            priming_entity_id: self.priming_entity_id,
            cancelled: self.cancelled,
            priming_block_pos: self.priming_block_pos.map(to_wasm_block_position),
            legacy_paper_event: self.legacy_paper_event,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            world: consume_world(state, &data.target_world),
            block_pos: from_wasm_block_position(data.block_pos),
            prime_reason: data.prime_reason,
            priming_entity_id: data.priming_entity_id,
            priming_block_pos: data.priming_block_pos.map(from_wasm_block_position),
            legacy_paper_event: data.legacy_paper_event,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for BellResonateEvent {
    type Wit = BellResonateEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            block_pos: to_wasm_block_position(self.block_pos),
            target_world,
            entity_ids: self.entity_ids.clone(),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.entity_ids.clone_from(&data.entity_ids);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct BellResonateEvent from WASM")
    }
}

impl ToFromWasmEvent for BellRingEvent {
    type Wit = BellRingEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            block_pos: to_wasm_block_position(self.block_pos),
            target_world,
            direction: crate::world::to_wasm_block_direction(self.direction),
            entity_id: self.entity_id,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct BellRingEvent from WASM")
    }
}

impl ToFromWasmEvent for BlockBrushEvent {
    type Wit = BlockBrushEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let item = state
            .add(Arc::new(Mutex::new(self.item.clone())))
            .expect("failed to add item stack resource");
        Self::Wit {
            block_pos: to_wasm_block_position(self.block_pos),
            target_world,
            player,
            item,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct BlockBrushEvent from WASM");
    }
}

impl ToFromWasmEvent for BlockCookEvent {
    type Wit = BlockCookEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        let source = state
            .add(Arc::new(Mutex::new(self.source.clone())))
            .expect("failed to add item stack resource");
        let result = state
            .add(Arc::new(Mutex::new(self.result.clone())))
            .expect("failed to add item stack resource");
        Self::Wit {
            block_pos: to_wasm_block_position(self.block_pos),
            target_world,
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
        panic!("Cannot construct BlockCookEvent from WASM");
    }
}

impl ToFromWasmEvent for BlockDamageAbortEvent {
    type Wit = BlockDamageAbortEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        let item_in_hand = state
            .add(Arc::new(Mutex::new(self.item_in_hand.clone())))
            .expect("failed to add item stack resource");
        Self::Wit {
            player,
            block_pos: to_wasm_block_position(self.block_pos),
            target_world,
            item_in_hand,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct BlockDamageAbortEvent from WASM");
    }
}

impl ToFromWasmEvent for BlockDispenseArmorEvent {
    type Wit = BlockDispenseArmorEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        let item = state
            .add(Arc::new(Mutex::new(self.item.clone())))
            .expect("failed to add item stack resource");
        Self::Wit {
            block_pos: to_wasm_block_position(self.block_pos),
            target_world,
            target_entity_id: self.target.get_entity().entity_id,
            item,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        self.item = consume_item_stack(state, &data.item);
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct BlockDispenseArmorEvent from WASM");
    }
}

impl ToFromWasmEvent for BlockDispenseLootEvent {
    type Wit = BlockDispenseLootEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        let items = add_item_stacks(state, &self.items);
        let player = self.player.as_ref().map(|player| {
            state
                .add(player.clone())
                .expect("failed to add player resource")
        });
        Self::Wit {
            block_pos: to_wasm_block_position(self.block_pos),
            target_world,
            items,
            player,
            loot_table: self.loot_table.clone(),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        self.items = consume_item_stacks(state, &data.items);
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct BlockDispenseLootEvent from WASM")
    }
}

impl ToFromWasmEvent for BlockDropItemEvent {
    type Wit = BlockDropItemEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Self::Wit {
            target_world,
            block_pos: to_wasm_block_position(self.block_pos),
            player,
            old_state: self.old_state.as_u16(),
            block_entity: self
                .block_entity
                .clone()
                .map(|nbt| pumpkin_nbt::Nbt::from(nbt).write().to_vec()),
            items: self.items.clone(),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.items.clone_from(&data.items);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct BlockDropItemEvent from WASM")
    }
}

impl ToFromWasmEvent for BlockExpEvent {
    type Wit = BlockExpEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            block_pos: to_wasm_block_position(self.block_pos),
            target_world,
            exp: self.exp,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.exp = data.exp;
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            block_pos: from_wasm_block_position(data.block_pos),
            world: consume_world(state, &data.target_world),
            exp: data.exp,
        }
    }
}

pub(super) fn to_wasm_block_states(blocks: &[(BlockPos, BlockStateId)]) -> Vec<(WitBlockPos, u16)> {
    blocks
        .iter()
        .map(|(pos, id)| (to_wasm_block_position(*pos), id.as_u16()))
        .collect()
}

pub(super) fn from_wasm_block_states(
    blocks: &[(WitBlockPos, u16)],
) -> Vec<(BlockPos, BlockStateId)> {
    blocks
        .iter()
        .filter_map(|(pos, id)| Some((from_wasm_block_position(*pos), BlockStateId::new(*id)?)))
        .collect()
}

impl ToFromWasmEvent for BlockFertilizeEvent {
    type Wit = BlockFertilizeEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        let player = self
            .player
            .as_ref()
            .map(|p| state.add(p.clone()).expect("failed to add player resource"));
        let changed_blocks = to_wasm_block_states(&self.changed_blocks);
        Self::Wit {
            block_pos: to_wasm_block_position(self.block_pos),
            target_world,
            player,
            changed_blocks,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        self.changed_blocks = from_wasm_block_states(&data.changed_blocks);
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct BlockFertilizeEvent from WASM");
    }
}

impl ToFromWasmEvent for BlockMultiPlaceEvent {
    type Wit = BlockMultiPlaceEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        let placed_blocks = self
            .placed_blocks
            .iter()
            .map(|(pos, id)| (to_wasm_block_position(*pos), id.as_u16()))
            .collect();
        Self::Wit {
            player,
            target_world,
            placed_blocks,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct BlockMultiPlaceEvent from WASM");
    }
}
impl ToFromWasmEvent for BlockReceiveGameEvent {
    type Wit = BlockReceiveGameEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            block_pos: to_wasm_block_position(self.block_pos),
            target_world,
            game_event: self.game_event.clone(),
            source_entity_id: self
                .source_entity
                .as_ref()
                .map(|e| e.get_entity().entity_id),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct BlockReceiveGameEvent from WASM");
    }
}

impl ToFromWasmEvent for BlockShearEntityEvent {
    type Wit = BlockShearEntityEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        let item = add_item_stack(state, &self.item);
        let drops = add_item_stacks(state, &self.drops);
        Self::Wit {
            block_pos: to_wasm_block_position(self.block_pos),
            target_world,
            entity_id: self.entity_id,
            item,
            drops,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        self.drops = consume_item_stacks(state, &data.drops);
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct BlockShearEntityEvent from WASM")
    }
}

impl ToFromWasmEvent for BlockSpreadEvent {
    type Wit = BlockSpreadEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            source_pos: to_wasm_block_position(self.source_pos),
            target_pos: to_wasm_block_position(self.target_pos),
            target_world,
            new_state_id: self.new_state_id.as_u16(),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.new_state_id = BlockStateId::new_or_air(data.new_state_id);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            source_pos: from_wasm_block_position(data.source_pos),
            target_pos: from_wasm_block_position(data.target_pos),
            world: consume_world(state, &data.target_world),
            new_state_id: BlockStateId::new_or_air(data.new_state_id),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for BrewingStartEvent {
    type Wit = BrewingStartEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        let source = add_item_stack(state, &self.source);
        Self::Wit {
            block_pos: to_wasm_block_position(self.block_pos),
            target_world,
            brewing_time: self.brewing_time,
            source,
            recipe_brew_time: self.recipe_brew_time,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        self.brewing_time = data.brewing_time;
        self.recipe_brew_time = data.recipe_brew_time;
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct BrewingStartEvent from WASM");
    }
}

impl ToFromWasmEvent for CampfireStartEvent {
    type Wit = CampfireStartEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        let item = state
            .add(Arc::new(Mutex::new(self.item.clone())))
            .expect("failed to add item stack resource");
        Self::Wit {
            block_pos: to_wasm_block_position(self.block_pos),
            target_world,
            item,
            slot: self.slot,
            recipe_id: self.recipe_id.clone(),
            cooking_time: self.cooking_time,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        self.cooking_time = data.cooking_time;
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct CampfireStartEvent from WASM");
    }
}

impl ToFromWasmEvent for CauldronLevelChangeEvent {
    type Wit = CauldronLevelChangeEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            block_pos: to_wasm_block_position(self.block_pos),
            target_world,
            old_level: self.old_level,
            new_level: self.new_level,
            new_state_id: self.new_state_id.as_u16(),
            reason: format!("{:?}", self.reason),
            entity_id: self.entity.as_ref().map(|e| e.get_entity().entity_id),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        self.new_level = data.new_level;
        if let Some(state_id) = BlockStateId::new(data.new_state_id) {
            self.new_state_id = state_id;
        }
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct CauldronLevelChangeEvent from WASM");
    }
}

impl ToFromWasmEvent for CrafterCraftEvent {
    type Wit = CrafterCraftEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        let result = state
            .add(Arc::new(Mutex::new(self.result.clone())))
            .expect("failed to add item stack resource");
        Self::Wit {
            block_pos: to_wasm_block_position(self.block_pos),
            target_world,
            result,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        self.result = consume_item_stack(state, &data.result);
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct CrafterCraftEvent from WASM");
    }
}

impl ToFromWasmEvent for EntityBlockFormEvent {
    type Wit = EntityBlockFormEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            entity_id: self.entity.get_entity().entity_id,
            block_pos: to_wasm_block_position(self.block_pos),
            target_world,
            new_state_id: self.new_state_id.as_u16(),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.new_state_id = BlockStateId::new_or_air(data.new_state_id);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct EntityBlockFormEvent from WASM");
    }
}

impl ToFromWasmEvent for FluidLevelChangeEvent {
    type Wit = FluidLevelChangeEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            block_pos: to_wasm_block_position(self.block_pos),
            target_world,
            new_state_id: self.new_state_id.as_u16(),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.new_state_id = BlockStateId::new_or_air(data.new_state_id);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct FluidLevelChangeEvent from WASM")
    }
}

impl ToFromWasmEvent for InventoryBlockStartEvent {
    type Wit = InventoryBlockStartEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            block_pos: to_wasm_block_position(self.block_pos),
            target_world,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            block_pos: from_wasm_block_position(data.block_pos),
            world: consume_world(state, &data.target_world),
        }
    }
}

impl ToFromWasmEvent for LeavesDecayEvent {
    type Wit = LeavesDecayEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            block_pos: to_wasm_block_position(self.block_pos),
            target_world,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            block_pos: from_wasm_block_position(data.block_pos),
            world: consume_world(state, &data.target_world),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for MoistureChangeEvent {
    type Wit = MoistureChangeEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            block_pos: to_wasm_block_position(self.block_pos),
            target_world,
            new_moisture: self.new_moisture,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.new_moisture = data.new_moisture;
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            block_pos: from_wasm_block_position(data.block_pos),
            world: consume_world(state, &data.target_world),
            new_moisture: data.new_moisture,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for SculkBloomEvent {
    type Wit = SculkBloomEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            block_pos: to_wasm_block_position(self.block_pos),
            target_world,
            charge: self.charge,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.charge = data.charge;
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            block_pos: from_wasm_block_position(data.block_pos),
            world: consume_world(state, &data.target_world),
            charge: data.charge,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for VaultDisplayItemEvent {
    type Wit = VaultDisplayItemEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        let item = add_item_stack(state, &self.item);
        Self::Wit {
            block_pos: to_wasm_block_position(self.block_pos),
            target_world,
            item,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        self.item = consume_item_stack(state, &data.item);
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct VaultDisplayItemEvent from WASM")
    }
}

impl ToFromWasmEvent for VaultChangeStateEvent {
    type Wit = VaultChangeStateEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        let player = self.player.as_ref().map(|player| {
            state
                .add(player.clone())
                .expect("failed to add player resource")
        });
        Self::Wit {
            block_pos: to_wasm_block_position(self.block_pos),
            target_world,
            player,
            old_state: self.old_state.to_string(),
            new_state: self.new_state.to_string(),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct VaultChangeStateEvent from WASM")
    }
}

impl ToFromWasmEvent for TargetHitEvent {
    type Wit = TargetHitEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            block_pos: to_wasm_block_position(self.block_pos),
            target_world,
            projectile_id: self.projectile_id,
            face: crate::world::to_wasm_block_direction(self.face),
            signal_strength: self.signal_strength,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.signal_strength = data.signal_strength;
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct TargetHitEvent from WASM")
    }
}
