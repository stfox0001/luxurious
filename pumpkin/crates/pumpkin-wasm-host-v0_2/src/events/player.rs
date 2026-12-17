use super::entity::{add_item_stack, add_item_stacks, consume_item_stacks};
use crate::pumpkin::plugin::event::AsyncTabCompleteEvent as AsyncTabCompleteEventData;
use crate::pumpkin::plugin::event::PlayerAdvancementCriterionGrantEvent as PlayerAdvancementCriterionGrantEventData;
use crate::pumpkin::plugin::event::PlayerArmorChangeEvent as PlayerArmorChangeEventData;
use crate::pumpkin::plugin::event::PlayerBedFailEnterEvent as PlayerBedFailEnterEventData;
use crate::pumpkin::plugin::event::PlayerClientLoadedWorldEvent as PlayerClientLoadedWorldEventData;
use crate::pumpkin::plugin::event::PlayerFlowerPotManipulateEvent as PlayerFlowerPotManipulateEventData;
use crate::pumpkin::plugin::event::PlayerInventorySlotChangeEvent as PlayerInventorySlotChangeEventData;
use crate::pumpkin::plugin::event::PlayerPickItemEvent as PlayerPickItemEventData;
use crate::pumpkin::plugin::event::PlayerPickupExperienceEvent as PlayerPickupExperienceEventData;
use crate::pumpkin::plugin::event::PlayerSpectateEvent as PlayerSpectateEventData;
use crate::pumpkin::plugin::event::PlayerStopUsingItemEvent as PlayerStopUsingItemEventData;
use crate::pumpkin::plugin::event::PrePlayerAttackEntityEvent as PrePlayerAttackEntityEventData;
use crate::pumpkin::plugin::event::UnknownCommandEvent as UnknownCommandEventData;
use pumpkin_core::plugin::player::AsyncTabCompleteEvent;
use pumpkin_core::plugin::player::PlayerAdvancementCriterionGrantEvent;
use pumpkin_core::plugin::player::PlayerArmorChangeEvent;
use pumpkin_core::plugin::player::PlayerBedEnterEvent;
use pumpkin_core::plugin::player::PlayerBedFailEnterEvent;
use pumpkin_core::plugin::player::PlayerBedLeaveEvent;
use pumpkin_core::plugin::player::PlayerClientLoadedWorldEvent;
use pumpkin_core::plugin::player::PlayerFlowerPotManipulateEvent;
use pumpkin_core::plugin::player::PlayerInventorySlotChangeEvent;
use pumpkin_core::plugin::player::PlayerPickItemEvent;
use pumpkin_core::plugin::player::PlayerPickupExperienceEvent;
use pumpkin_core::plugin::player::PlayerSpectateEvent;
use pumpkin_core::plugin::player::PlayerStopUsingItemEvent;
use pumpkin_core::plugin::player::PrePlayerAttackEntityEvent;
use pumpkin_core::plugin::player::UnknownCommandEvent;
use std::sync::Arc;
use tokio::sync::Mutex;

use crate::{
    events::{
        CleanupEvent, ToFromWasmEvent, consume_player, consume_text_component, consume_world,
        enchantment::consume_item_stack, from_wasm_block_name, from_wasm_block_position,
        from_wasm_click_type, from_wasm_entity_interaction_action, from_wasm_entity_type,
        from_wasm_game_mode, from_wasm_hand, from_wasm_position, to_wasm_block_position,
        to_wasm_click_type, to_wasm_entity_interaction_action, to_wasm_entity_type,
        to_wasm_game_mode, to_wasm_hand, to_wasm_position,
    },
    gui::{from_wit_screen, to_wit_screen},
    pumpkin::plugin::{
        event::{
            AsyncPlayerChatEvent as AsyncPlayerChatEventData,
            AsyncPlayerPreLoginEvent as AsyncPlayerPreLoginEventData,
            BedrockFormResponseEvent as BedrockFormResponseEventData,
            InteractAction as WasmInteractAction, InventoryClickEvent as InventoryClickEventData,
            InventoryCloseEvent as InventoryCloseEventData,
            PlayerAdvancementDoneEvent as PlayerAdvancementDoneEventData,
            PlayerAnimationEvent as PlayerAnimationEventData,
            PlayerArmorStandManipulateEvent as PlayerArmorStandManipulateEventData,
            PlayerBedEnterEvent as PlayerBedEnterEventData,
            PlayerBedLeaveEvent as PlayerBedLeaveEventData,
            PlayerBucketEmptyEvent as PlayerBucketEmptyEventData,
            PlayerBucketEntityEvent as PlayerBucketEntityEventData,
            PlayerBucketFillEvent as PlayerBucketFillEventData,
            PlayerChangeWorldEvent as PlayerChangeWorldEventData,
            PlayerChangedMainHandEvent as PlayerChangedMainHandEventData,
            PlayerChangedWorldEvent as PlayerChangedWorldEventData,
            PlayerChannelEvent as PlayerChannelEventData, PlayerChatEvent as PlayerChatEventData,
            PlayerCommandPreprocessEvent as PlayerCommandPreprocessEventData,
            PlayerCommandSendEvent as PlayerCommandSendEventData,
            PlayerCustomPayloadEvent as PlayerCustomPayloadEventData,
            PlayerDropItemEvent as PlayerDropItemEventData,
            PlayerEditBookEvent as PlayerEditBookEventData,
            PlayerEggThrowEvent as PlayerEggThrowEventData,
            PlayerElytraBoostEvent as PlayerElytraBoostEventData,
            PlayerExpChangeEvent as PlayerExpChangeEventData,
            PlayerExpCooldownChangeEvent as PlayerExpCooldownChangeEventData,
            PlayerFishEvent as PlayerFishEventData, PlayerFishState as WasmPlayerFishState,
            PlayerGamemodeChangeEvent as PlayerGamemodeChangeEventData,
            PlayerHarvestBlockEvent as PlayerHarvestBlockEventData,
            PlayerHideEntityEvent as PlayerHideEntityEventData,
            PlayerInputEvent as PlayerInputEventData,
            PlayerInteractAtEntityEvent as PlayerInteractAtEntityEventData,
            PlayerInteractEntityEvent as PlayerInteractEntityEventData,
            PlayerInteractEvent as PlayerInteractEventData,
            PlayerInteractUnknownEntityEvent as PlayerInteractUnknownEntityEventData,
            PlayerItemBreakEvent as PlayerItemBreakEventData,
            PlayerItemConsumeEvent as PlayerItemConsumeEventData,
            PlayerItemDamageEvent as PlayerItemDamageEventData,
            PlayerItemHeldEvent as PlayerItemHeldEventData,
            PlayerItemMendEvent as PlayerItemMendEventData, PlayerJoinEvent as PlayerJoinEventData,
            PlayerJumpEvent as PlayerJumpEventData, PlayerKickEvent as PlayerKickEventData,
            PlayerLeashEntityEvent as PlayerLeashEntityEventData,
            PlayerLeaveEvent as PlayerLeaveEventData,
            PlayerLecternPageChangeEvent as PlayerLecternPageChangeEventData,
            PlayerLevelChangeEvent as PlayerLevelChangeEventData,
            PlayerLinksSendEvent as PlayerLinksSendEventData,
            PlayerLocaleChangeEvent as PlayerLocaleChangeEventData,
            PlayerLoginEvent as PlayerLoginEventData, PlayerMoveEvent as PlayerMoveEventData,
            PlayerNameEntityEvent as PlayerNameEntityEventData,
            PlayerOpenSignEvent as PlayerOpenSignEventData,
            PlayerPermissionCheckEvent as PlayerPermissionCheckEventData,
            PlayerPickupArrowEvent as PlayerPickupArrowEventData,
            PlayerPortalEvent as PlayerPortalEventData,
            PlayerPreLoginEvent as PlayerPreLoginEventData,
            PlayerRecipeBookClickEvent as PlayerRecipeBookClickEventData,
            PlayerRecipeBookSettingsChangeEvent as PlayerRecipeBookSettingsChangeEventData,
            PlayerRecipeDiscoverEvent as PlayerRecipeDiscoverEventData,
            PlayerRegisterChannelEvent as PlayerRegisterChannelEventData,
            PlayerResourcePackStatusEvent as PlayerResourcePackStatusEventData,
            PlayerRespawnEvent as PlayerRespawnEventData,
            PlayerRiptideEvent as PlayerRiptideEventData,
            PlayerShearEntityEvent as PlayerShearEntityEventData,
            PlayerShowEntityEvent as PlayerShowEntityEventData,
            PlayerSpawnChangeEvent as PlayerSpawnChangeEventData,
            PlayerSpawnLocationEvent as PlayerSpawnLocationEventData,
            PlayerStatisticIncrementEvent as PlayerStatisticIncrementEventData,
            PlayerSwapHandsEvent as PlayerSwapHandsEventData,
            PlayerTakeLecternBookEvent as PlayerTakeLecternBookEventData,
            PlayerTeleportEvent as PlayerTeleportEventData,
            PlayerToggleFlightEvent as PlayerToggleFlightEventData,
            PlayerToggleSneakEvent as PlayerToggleSneakEventData,
            PlayerToggleSprintEvent as PlayerToggleSprintEventData,
            PlayerTransferEvent as PlayerTransferEventData,
            PlayerUnleashEntityEvent as PlayerUnleashEntityEventData,
            PlayerUnregisterChannelEvent as PlayerUnregisterChannelEventData,
            PlayerVelocityEvent as PlayerVelocityEventData, TeleportCause as WitTeleportCause,
        },
        player::InventoryCloseReason as WitInventoryCloseReason,
        uuid::Uuid as WitUuid,
    },
    uuid::UuidExt,
    world::{from_wasm_block_direction, to_wasm_block_direction},
};
use bytes::Bytes;
use pumpkin_core::plugin::player::{
    async_player_chat::AsyncPlayerChatEvent,
    async_player_pre_login::AsyncPlayerPreLoginEvent,
    bedrock_form_response::BedrockFormResponseEvent,
    changed_main_hand::PlayerChangedMainHandEvent,
    egg_throw::PlayerEggThrowEvent,
    exp_change::PlayerExpChangeEvent,
    fish::{PlayerFishEvent, PlayerFishState},
    inventory_close::{InventoryCloseEvent, InventoryCloseReason},
    inventory_interact::InventoryClickEvent,
    item_held::PlayerItemHeldEvent,
    player_advancement_done::PlayerAdvancementDoneEvent,
    player_animation::{PlayerAnimationEvent, PlayerAnimationType},
    player_armor_stand_manipulate::PlayerArmorStandManipulateEvent,
    player_bucket_entity::PlayerBucketEntityEvent,
    player_change_world::PlayerChangeWorldEvent,
    player_changed_world::PlayerChangedWorldEvent,
    player_channel::PlayerChannelEvent,
    player_chat::PlayerChatEvent,
    player_command_preprocess::PlayerCommandPreprocessEvent,
    player_command_send::PlayerCommandSendEvent,
    player_custom_payload::PlayerCustomPayloadEvent,
    player_edit_book::PlayerEditBookEvent,
    player_elytra_boost::PlayerElytraBoostEvent,
    player_exp_cooldown_change::PlayerExpCooldownChangeEvent,
    player_gamemode_change::PlayerGamemodeChangeEvent,
    player_harvest_block::PlayerHarvestBlockEvent,
    player_hide_entity::PlayerHideEntityEvent,
    player_input::PlayerInputEvent,
    player_interact_at_entity::PlayerInteractAtEntityEvent,
    player_interact_entity_event::PlayerInteractEntityEvent,
    player_interact_event::{InteractAction, PlayerInteractEvent},
    player_interact_unknown_entity_event::PlayerInteractUnknownEntityEvent,
    player_item_break::PlayerItemBreakEvent,
    player_item_mend::PlayerItemMendEvent,
    player_join::PlayerJoinEvent,
    player_jump::PlayerJumpEvent,
    player_kick::PlayerKickEvent,
    player_leash_entity::PlayerLeashEntityEvent,
    player_leave::PlayerLeaveEvent,
    player_lectern_page_change::PlayerLecternPageChangeEvent,
    player_level_change::PlayerLevelChangeEvent,
    player_links_send::PlayerLinksSendEvent,
    player_locale_change::PlayerLocaleChangeEvent,
    player_login::PlayerLoginEvent,
    player_move::PlayerMoveEvent,
    player_name_entity::PlayerNameEntityEvent,
    player_open_sign::PlayerOpenSignEvent,
    player_permission_check::PlayerPermissionCheckEvent,
    player_pickup_arrow::PlayerPickupArrowEvent,
    player_portal::PlayerPortalEvent,
    player_pre_login::PlayerPreLoginEvent,
    player_recipe_book_click::PlayerRecipeBookClickEvent,
    player_recipe_book_settings_change::PlayerRecipeBookSettingsChangeEvent,
    player_recipe_discover::PlayerRecipeDiscoverEvent,
    player_register_channel::PlayerRegisterChannelEvent,
    player_resource_pack_status::PlayerResourcePackStatusEvent,
    player_respawn::PlayerRespawnEvent,
    player_riptide::PlayerRiptideEvent,
    player_shear_entity::PlayerShearEntityEvent,
    player_show_entity::PlayerShowEntityEvent,
    player_spawn_change::PlayerSpawnChangeEvent,
    player_spawn_location::PlayerSpawnLocationEvent,
    player_statistic_increment::PlayerStatisticIncrementEvent,
    player_swap_hands::PlayerSwapHandItemsEvent,
    player_take_lectern_book::PlayerTakeLecternBookEvent,
    player_teleport::{PlayerTeleportEvent, TeleportCause},
    player_toggle_flight_event::PlayerToggleFlightEvent,
    player_toggle_sneak_event::PlayerToggleSneakEvent,
    player_toggle_sprint_event::PlayerToggleSprintEvent,
    player_transfer::PlayerTransferEvent,
    player_unleash_entity::PlayerUnleashEntityEvent,
    player_unregister_channel::PlayerUnregisterChannelEvent,
    player_velocity::PlayerVelocityEvent,
};
use pumpkin_data::item_stack::ItemStack;
use pumpkin_wasm_host_common::state::PluginHostState;

const fn to_wasm_fish_state(state: PlayerFishState) -> WasmPlayerFishState {
    match state {
        PlayerFishState::Fishing => WasmPlayerFishState::Fishing,
        PlayerFishState::CaughtFish => WasmPlayerFishState::CaughtFish,
        PlayerFishState::CaughtEntity => WasmPlayerFishState::CaughtEntity,
        PlayerFishState::InGround => WasmPlayerFishState::InGround,
        PlayerFishState::FailedAttempt => WasmPlayerFishState::FailedAttempt,
        PlayerFishState::ReelIn => WasmPlayerFishState::ReelIn,
        PlayerFishState::Bite => WasmPlayerFishState::Bite,
        PlayerFishState::Lured => WasmPlayerFishState::Lured,
    }
}

const fn from_wasm_fish_state(state: WasmPlayerFishState) -> PlayerFishState {
    match state {
        WasmPlayerFishState::Fishing => PlayerFishState::Fishing,
        WasmPlayerFishState::CaughtFish => PlayerFishState::CaughtFish,
        WasmPlayerFishState::CaughtEntity => PlayerFishState::CaughtEntity,
        WasmPlayerFishState::InGround => PlayerFishState::InGround,
        WasmPlayerFishState::FailedAttempt => PlayerFishState::FailedAttempt,
        WasmPlayerFishState::ReelIn => PlayerFishState::ReelIn,
        WasmPlayerFishState::Bite => PlayerFishState::Bite,
        WasmPlayerFishState::Lured => PlayerFishState::Lured,
    }
}

const fn to_wit_close_reason(reason: InventoryCloseReason) -> WitInventoryCloseReason {
    match reason {
        InventoryCloseReason::Unknown => WitInventoryCloseReason::Unknown,
        InventoryCloseReason::CantUse => WitInventoryCloseReason::CantUse,
        InventoryCloseReason::Unloaded => WitInventoryCloseReason::Unloaded,
        InventoryCloseReason::OpenNew => WitInventoryCloseReason::OpenNew,
        InventoryCloseReason::Player => WitInventoryCloseReason::Player,
        InventoryCloseReason::Disconnect => WitInventoryCloseReason::Disconnect,
        InventoryCloseReason::Death => WitInventoryCloseReason::Death,
        InventoryCloseReason::Plugin => WitInventoryCloseReason::Plugin,
        InventoryCloseReason::Teleport => WitInventoryCloseReason::Teleport,
    }
}

pub(crate) const fn from_wit_close_reason(reason: WitInventoryCloseReason) -> InventoryCloseReason {
    match reason {
        WitInventoryCloseReason::Unknown => InventoryCloseReason::Unknown,
        WitInventoryCloseReason::CantUse => InventoryCloseReason::CantUse,
        WitInventoryCloseReason::Unloaded => InventoryCloseReason::Unloaded,
        WitInventoryCloseReason::OpenNew => InventoryCloseReason::OpenNew,
        WitInventoryCloseReason::Player => InventoryCloseReason::Player,
        WitInventoryCloseReason::Disconnect => InventoryCloseReason::Disconnect,
        WitInventoryCloseReason::Death => InventoryCloseReason::Death,
        WitInventoryCloseReason::Plugin => InventoryCloseReason::Plugin,
        WitInventoryCloseReason::Teleport => InventoryCloseReason::Teleport,
    }
}

impl ToFromWasmEvent for InventoryCloseEvent {
    type Wit = InventoryCloseEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Self::Wit {
            player,
            window_type: self.window_type.map(to_wit_screen),
            reason: to_wit_close_reason(self.reason),
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            window_type: data.window_type.map(from_wit_screen),
            reason: from_wit_close_reason(data.reason),
        }
    }
}

impl ToFromWasmEvent for InventoryClickEvent {
    type Wit = InventoryClickEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Self::Wit {
            player,
            window_type: self.window_type.map(to_wit_screen),
            click_type: to_wasm_click_type(self.click_type),
            slot: self.slot,
            raw_slot: self.raw_slot,
            clicked_item: self.clicked_item.as_ref().map(|stack| {
                state
                    .add(Arc::new(Mutex::new(stack.clone())))
                    .expect("failed to add item stack resource")
            }),
            cursor: self.cursor.as_ref().map(|stack| {
                state
                    .add(Arc::new(Mutex::new(stack.clone())))
                    .expect("failed to add item stack resource")
            }),
            hotbar_button: self.hotbar_button,
            window_id: self.window_id,
            plugin_window: self.plugin_window,
            mode: self.mode,
            button: self.button,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            window_type: data.window_type.map(from_wit_screen),
            click_type: from_wasm_click_type(data.click_type),
            slot: data.slot,
            raw_slot: data.raw_slot,
            clicked_item: None, // We don't change clicked_item from WASM
            cursor: None,       // We don't change cursor from WASM
            hotbar_button: data.hotbar_button,
            window_id: data.window_id,
            plugin_window: data.plugin_window,
            mode: data.mode,
            button: data.button,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerJoinEvent {
    type Wit = PlayerJoinEventData;
    fn to_wasm_event(&self, state: &mut PluginHostState) -> PlayerJoinEventData {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let join_message = state
            .add(self.join_message.clone())
            .expect("failed to add text-component resource");

        PlayerJoinEventData {
            player,
            join_message,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(event: PlayerJoinEventData, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &event.player),
            join_message: consume_text_component(state, &event.join_message),
            cancelled: event.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerLeaveEvent {
    type Wit = PlayerLeaveEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let leave_message = state
            .add(self.leave_message.clone())
            .expect("failed to add text-component resource");

        Self::Wit {
            player,
            leave_message,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            leave_message: consume_text_component(state, &data.leave_message),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerTransferEvent {
    type Wit = PlayerTransferEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Self::Wit {
            player,
            host: self.host.clone(),
            port: self.port,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);

        self.host = data.host;
        self.port = data.port;
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            host: data.host,
            port: data.port,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerLoginEvent {
    type Wit = PlayerLoginEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let kick_message = state
            .add(self.kick_message.clone())
            .expect("failed to add text-component resource");

        Self::Wit {
            player,
            kick_message,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            kick_message: consume_text_component(state, &data.kick_message),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerChatEvent {
    type Wit = PlayerChatEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let recipients = self
            .recipients
            .iter()
            .cloned()
            .map(|recipient| state.add(recipient).expect("failed to add player resource"))
            .collect();

        Self::Wit {
            player,
            message: self.message.clone(),
            recipients,
            signature: self.signature.clone(),
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            message: data.message,
            recipients: data
                .recipients
                .into_iter()
                .map(|recipient| consume_player(state, &recipient))
                .collect(),
            signature: data.signature,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerCommandSendEvent {
    type Wit = PlayerCommandSendEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Self::Wit {
            player,
            commands: self.commands.clone(),
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);

        self.commands = data.commands;
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            commands: data.commands,
        }
    }
}

impl ToFromWasmEvent for PlayerPermissionCheckEvent {
    type Wit = PlayerPermissionCheckEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Self::Wit {
            player,
            permission: self.permission.clone(),
            permission_result: self.result,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            permission: data.permission,
            result: data.permission_result,
        }
    }
}

impl ToFromWasmEvent for PlayerMoveEvent {
    type Wit = PlayerMoveEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Self::Wit {
            player,
            from_position: to_wasm_position(self.from),
            to_position: to_wasm_position(self.to),
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            from: from_wasm_position(data.from_position),
            to: from_wasm_position(data.to_position),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerJumpEvent {
    type Wit = PlayerJumpEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Self::Wit {
            player,
            from_position: to_wasm_position(self.from),
            from_yaw: self.from_yaw,
            from_pitch: self.from_pitch,
            to_position: to_wasm_position(self.to),
            to_yaw: self.to_yaw,
            to_pitch: self.to_pitch,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            from: from_wasm_position(data.from_position),
            from_yaw: data.from_yaw,
            from_pitch: data.from_pitch,
            // Paper's `to` is final.
            to: from_wasm_position(data.to_position),
            to_yaw: data.to_yaw,
            to_pitch: data.to_pitch,
            cancelled: data.cancelled,
        }
    }
}

const fn to_wit_teleport_cause(cause: TeleportCause) -> WitTeleportCause {
    match cause {
        TeleportCause::EnderPearl => WitTeleportCause::EnderPearl,
        TeleportCause::Command => WitTeleportCause::Command,
        TeleportCause::Plugin => WitTeleportCause::Plugin,
        TeleportCause::NetherPortal => WitTeleportCause::NetherPortal,
        TeleportCause::EndPortal => WitTeleportCause::EndPortal,
        TeleportCause::Spectate => WitTeleportCause::Spectate,
        TeleportCause::EndGateway => WitTeleportCause::EndGateway,
        TeleportCause::ConsumableEffect => WitTeleportCause::ConsumableEffect,
        TeleportCause::Dismount => WitTeleportCause::Dismount,
        TeleportCause::Unknown => WitTeleportCause::Unknown,
    }
}

const fn from_wit_teleport_cause(cause: WitTeleportCause) -> TeleportCause {
    match cause {
        WitTeleportCause::EnderPearl => TeleportCause::EnderPearl,
        WitTeleportCause::Command => TeleportCause::Command,
        WitTeleportCause::Plugin => TeleportCause::Plugin,
        WitTeleportCause::NetherPortal => TeleportCause::NetherPortal,
        WitTeleportCause::EndPortal => TeleportCause::EndPortal,
        WitTeleportCause::Spectate => TeleportCause::Spectate,
        WitTeleportCause::EndGateway => TeleportCause::EndGateway,
        WitTeleportCause::ConsumableEffect => TeleportCause::ConsumableEffect,
        WitTeleportCause::Dismount => TeleportCause::Dismount,
        WitTeleportCause::Unknown => TeleportCause::Unknown,
    }
}

impl ToFromWasmEvent for PlayerTeleportEvent {
    type Wit = PlayerTeleportEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let to_world = state
            .add(self.to_world.clone())
            .expect("failed to add world resource");

        Self::Wit {
            player,
            from_position: to_wasm_position(self.from),
            to_position: to_wasm_position(self.to),
            to_world,
            yaw: self.yaw,
            pitch: self.pitch,
            cause: to_wit_teleport_cause(self.cause),
            end_gateway: self.end_gateway.map(to_wasm_block_position),
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            from: from_wasm_position(data.from_position),
            to: from_wasm_position(data.to_position),
            to_world: consume_world(state, &data.to_world),
            yaw: data.yaw,
            pitch: data.pitch,
            cause: from_wit_teleport_cause(data.cause),
            end_gateway: data.end_gateway.map(from_wasm_block_position),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerChangeWorldEvent {
    type Wit = PlayerChangeWorldEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let previous_world = state
            .add(self.previous_world.clone())
            .expect("failed to add world resource");
        let new_world = state
            .add(self.new_world.clone())
            .expect("failed to add world resource");

        Self::Wit {
            player,
            previous_world,
            new_world,
            position: to_wasm_position(self.position),
            yaw: self.yaw,
            pitch: self.pitch,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            previous_world: consume_world(state, &data.previous_world),
            new_world: consume_world(state, &data.new_world),
            position: from_wasm_position(data.position),
            yaw: data.yaw,
            pitch: data.pitch,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerRespawnEvent {
    type Wit = PlayerRespawnEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let previous_world = state
            .add(self.previous_world.clone())
            .expect("failed to add world resource");
        let respawned_world = state
            .add(self.respawned_world.clone())
            .expect("failed to add world resource");

        Self::Wit {
            player,
            previous_world,
            respawned_world,
            position: to_wasm_position(self.position),
            yaw: self.yaw,
            pitch: self.pitch,
            alive: self.alive,
            bed_spawn: self.bed_spawn,
            anchor_spawn: self.anchor_spawn,
            missing_respawn_block: self.missing_respawn_block,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            previous_world: consume_world(state, &data.previous_world),
            respawned_world: consume_world(state, &data.respawned_world),
            position: from_wasm_position(data.position),
            yaw: data.yaw,
            pitch: data.pitch,
            alive: data.alive,
            bed_spawn: data.bed_spawn,
            anchor_spawn: data.anchor_spawn,
            missing_respawn_block: data.missing_respawn_block,
        }
    }
}

impl ToFromWasmEvent for PlayerExpChangeEvent {
    type Wit = PlayerExpChangeEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Self::Wit {
            player,
            orb_id: self.orb_id,
            amount: self.amount,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.amount = data.amount;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerExpChangeEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerItemHeldEvent {
    type Wit = PlayerItemHeldEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Self::Wit {
            player,
            previous_slot: self.previous_slot,
            new_slot: self.new_slot,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            previous_slot: data.previous_slot,
            new_slot: data.new_slot,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerChangedMainHandEvent {
    type Wit = PlayerChangedMainHandEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Self::Wit {
            player,
            main_hand: to_wasm_hand(self.main_hand),
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            main_hand: from_wasm_hand(data.main_hand),
        }
    }
}

impl ToFromWasmEvent for PlayerGamemodeChangeEvent {
    type Wit = PlayerGamemodeChangeEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Self::Wit {
            player,
            previous_gamemode: to_wasm_game_mode(self.previous_gamemode),
            new_gamemode: to_wasm_game_mode(self.new_gamemode),
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            previous_gamemode: from_wasm_game_mode(data.previous_gamemode),
            new_gamemode: from_wasm_game_mode(data.new_gamemode),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerCustomPayloadEvent {
    type Wit = PlayerCustomPayloadEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Self::Wit {
            player,
            channel: self.channel.clone(),
            data: self.data.to_vec(),
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            channel: data.channel,
            data: Bytes::from(data.data),
        }
    }
}

impl ToFromWasmEvent for PlayerFishEvent {
    type Wit = PlayerFishEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Self::Wit {
            player,
            caught_uuid: self.caught_uuid.as_ref().map(WitUuid::to_wit),
            caught_type: self.caught_type.clone(),
            hook_uuid: WitUuid::to_wit(&self.hook_uuid),
            state: to_wasm_fish_state(self.state),
            hand: to_wasm_hand(self.hand),
            exp_to_drop: self.exp_to_drop,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            caught_uuid: data.caught_uuid.map(|id| WitUuid::from_wit(&id)),
            caught_type: data.caught_type,
            hook_uuid: WitUuid::from_wit(&data.hook_uuid),
            state: from_wasm_fish_state(data.state),
            hand: from_wasm_hand(data.hand),
            exp_to_drop: data.exp_to_drop,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerEggThrowEvent {
    type Wit = PlayerEggThrowEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Self::Wit {
            player,
            egg_uuid: WitUuid::to_wit(&self.egg_uuid),
            hatching: self.hatching,
            num_hatches: self.num_hatches,
            hatching_type: to_wasm_entity_type(self.hatching_type),
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            egg_uuid: WitUuid::from_wit(&data.egg_uuid),
            hatching: data.hatching,
            num_hatches: data.num_hatches,
            hatching_type: from_wasm_entity_type(&data.hatching_type),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerInteractUnknownEntityEvent {
    type Wit = PlayerInteractUnknownEntityEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Self::Wit {
            player,
            entity_id: self.entity_id,
            action: to_wasm_entity_interaction_action(self.action),
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            entity_id: data.entity_id,
            action: from_wasm_entity_interaction_action(data.action),
            cancelled: data.cancelled,
        }
    }
}

const fn to_wasm_interact_action(action: &InteractAction) -> WasmInteractAction {
    match action {
        InteractAction::LeftClickBlock => WasmInteractAction::LeftClickBlock,
        InteractAction::LeftClickAir => WasmInteractAction::LeftClickAir,
        InteractAction::RightClickAir => WasmInteractAction::RightClickAir,
        InteractAction::RightClickBlock => WasmInteractAction::RightClickBlock,
        InteractAction::Physical => WasmInteractAction::Physical,
    }
}

const fn from_wasm_interact_action(action: WasmInteractAction) -> InteractAction {
    match action {
        WasmInteractAction::LeftClickBlock => InteractAction::LeftClickBlock,
        WasmInteractAction::LeftClickAir => InteractAction::LeftClickAir,
        WasmInteractAction::RightClickAir => InteractAction::RightClickAir,
        WasmInteractAction::RightClickBlock => InteractAction::RightClickBlock,
        WasmInteractAction::Physical => InteractAction::Physical,
    }
}

impl ToFromWasmEvent for PlayerInteractEvent {
    type Wit = PlayerInteractEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Self::Wit {
            player,
            action: to_wasm_interact_action(&self.action),
            clicked_pos: self.clicked_pos.map(to_wasm_block_position),
            block: super::to_wasm_block_name(self.block),
            face: to_wasm_block_direction(self.face),
            hand: to_wasm_hand(self.hand),
            item_cancelled: self.item_cancelled,
            item_replaced: self.item_replaced,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            action: from_wasm_interact_action(data.action),
            clicked_pos: data.clicked_pos.map(from_wasm_block_position),
            block: from_wasm_block_name(&data.block),
            face: from_wasm_block_direction(data.face),
            hand: from_wasm_hand(data.hand),
            item_cancelled: data.item_cancelled,
            item_replaced: data.item_replaced,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerToggleSneakEvent {
    type Wit = PlayerToggleSneakEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Self::Wit {
            player,
            is_sneaking: self.is_sneaking,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            is_sneaking: data.is_sneaking,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerToggleFlightEvent {
    type Wit = PlayerToggleFlightEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Self::Wit {
            player,
            is_flying: self.is_flying,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            is_flying: data.is_flying,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerToggleSprintEvent {
    type Wit = PlayerToggleSprintEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Self::Wit {
            player,
            is_sprinting: self.is_sprinting,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            is_sprinting: data.is_sprinting,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for BedrockFormResponseEvent {
    type Wit = BedrockFormResponseEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Self::Wit {
            player,
            form_id: self.form_id,
            response_data: self.response_data.clone(),
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            form_id: data.form_id,
            response_data: data.response_data,
        }
    }
}

impl ToFromWasmEvent for PlayerInteractEntityEvent {
    type Wit = PlayerInteractEntityEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Self::Wit {
            player,
            entity_id: self.target.get_entity().entity_id,
            action: to_wasm_entity_interaction_action(self.action),
            sneaking: self.sneaking,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        let player = consume_player(state, &data.player);
        let target = player
            .world()
            .get_entity_by_id(data.entity_id)
            .expect("entity not found");
        Self {
            player,
            target,
            action: from_wasm_entity_interaction_action(data.action),
            target_position: None,
            sneaking: data.sneaking,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::player::player_item_consume::PlayerItemConsumeEvent
{
    type Wit = PlayerItemConsumeEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        let mut add_item = |item: &ItemStack| {
            state
                .add(Arc::new(Mutex::new(item.clone())))
                .expect("failed to add item stack resource")
        };
        let other_item = self.other_item.as_ref().map(&mut add_item);
        let replacement = self.replacement.as_ref().map(add_item);

        Self::Wit {
            player,
            item_name: super::to_wasm_key(&self.item_name),
            hand: to_wasm_hand(self.hand),
            other_item,
            replacement,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            item_name: super::from_wasm_key(data.item_name),
            hand: from_wasm_hand(data.hand),
            other_item: data.other_item.map(|item| consume_item_stack(state, &item)),
            replacement: data
                .replacement
                .map(|item| consume_item_stack(state, &item)),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::player::player_item_damage::PlayerItemDamageEvent
{
    type Wit = PlayerItemDamageEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Self::Wit {
            player,
            item_name: super::to_wasm_key(&self.item_name),
            damage: self.damage,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            item_name: super::from_wasm_key(data.item_name),
            damage: data.damage,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::player::player_drop_item::PlayerDropItemEvent
{
    type Wit = PlayerDropItemEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Self::Wit {
            player,
            item_name: super::to_wasm_key(&self.item_name),
            count: self.count,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            item_name: super::from_wasm_key(data.item_name),
            count: data.count,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerBedEnterEvent {
    type Wit = PlayerBedEnterEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let error_message = self.error_message.as_ref().map(|text| {
            state
                .add(text.clone())
                .expect("failed to add text component resource")
        });
        Self::Wit {
            player,
            bed_pos: to_wasm_block_position(self.bed_pos),
            result: self.result.to_string(),
            error_message,
            denied: self.denied,
            can_sleep: self.can_sleep.to_string(),
            can_set_spawn: self.can_set_spawn.to_string(),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.denied = data.denied;
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerBedEnterEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerBedLeaveEvent {
    type Wit = PlayerBedLeaveEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Self::Wit {
            player,
            bed_pos: to_wasm_block_position(self.bed_pos),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerBedLeaveEvent from WASM")
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::player::player_bucket::PlayerBucketEmptyEvent
{
    type Wit = PlayerBucketEmptyEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let item_stack = state
            .add(Arc::new(Mutex::new(self.item_stack.clone())))
            .expect("failed to add item stack resource");

        Self::Wit {
            player,
            block_pos: to_wasm_block_position(self.block_pos),
            clicked_pos: to_wasm_block_position(self.clicked_pos),
            face: to_wasm_block_direction(self.face),
            hand: to_wasm_hand(self.hand),
            bucket: super::to_wasm_key(&self.bucket),
            item_stack,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            block_pos: from_wasm_block_position(data.block_pos),
            clicked_pos: from_wasm_block_position(data.clicked_pos),
            face: from_wasm_block_direction(data.face),
            hand: from_wasm_hand(data.hand),
            bucket: super::from_wasm_key(data.bucket),
            item_stack: consume_item_stack(state, &data.item_stack),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::player::player_bucket::PlayerBucketFillEvent
{
    type Wit = PlayerBucketFillEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let item_stack = state
            .add(Arc::new(Mutex::new(self.item_stack.clone())))
            .expect("failed to add item stack resource");

        Self::Wit {
            player,
            block_pos: to_wasm_block_position(self.block_pos),
            face: to_wasm_block_direction(self.face),
            hand: to_wasm_hand(self.hand),
            bucket: super::to_wasm_key(&self.bucket),
            item_stack,
            cancelled: self.cancelled,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            block_pos: from_wasm_block_position(data.block_pos),
            face: from_wasm_block_direction(data.face),
            hand: from_wasm_hand(data.hand),
            bucket: super::from_wasm_key(data.bucket),
            item_stack: consume_item_stack(state, &data.item_stack),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for AsyncPlayerChatEvent {
    type Wit = AsyncPlayerChatEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let format = state
            .add(self.format.clone())
            .expect("failed to add text-component resource");
        Self::Wit {
            player,
            message: self.message.clone(),
            format,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        let returned = Self::from_wasm_event(data, state);
        self.cancelled = returned.cancelled;
        self.message = returned.message;
        self.format = returned.format;
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            message: data.message,
            format: consume_text_component(state, &data.format),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for AsyncPlayerPreLoginEvent {
    type Wit = AsyncPlayerPreLoginEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let kick_message = state
            .add(self.kick_message.clone())
            .expect("failed to add text-component resource");
        Self::Wit {
            player_name: self.player_name.clone(),
            player_uuid: self.player_uuid.to_string(),
            ip_address: self.ip_address.to_string(),
            kick_message,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        let returned = Self::from_wasm_event(data, state);
        self.cancelled = returned.cancelled;
        self.kick_message = returned.kick_message;
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player_name: data.player_name,
            player_uuid: data.player_uuid.parse().unwrap_or_default(),
            ip_address: data.ip_address.parse().unwrap_or_else(|_| {
                std::net::SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), 0)
            }),
            kick_message: consume_text_component(state, &data.kick_message),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerAdvancementDoneEvent {
    type Wit = PlayerAdvancementDoneEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Self::Wit {
            player,
            advancement_id: self.advancement_id.clone(),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            advancement_id: data.advancement_id,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerAnimationEvent {
    type Wit = PlayerAnimationEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let animation_type = match self.animation_type {
            PlayerAnimationType::ArmSwingOff => "ArmSwingOff".to_string(),
            PlayerAnimationType::LeaveBed => "LeaveBed".to_string(),
            PlayerAnimationType::ArmSwingMain => "ArmSwingMain".to_string(),
        };
        Self::Wit {
            player,
            animation_type,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            animation_type: match data.animation_type.as_str() {
                "ArmSwingOff" => PlayerAnimationType::ArmSwingOff,
                "LeaveBed" => PlayerAnimationType::LeaveBed,
                _ => PlayerAnimationType::ArmSwingMain,
            },
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerArmorStandManipulateEvent {
    type Wit = PlayerArmorStandManipulateEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Self::Wit {
            player,
            armor_stand_id: self.armor_stand_id,
            slot: self.slot,
            off_hand: self.hand == pumpkin_util::Hand::Left,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            armor_stand_id: data.armor_stand_id,
            slot: data.slot,
            hand: if data.off_hand {
                pumpkin_util::Hand::Left
            } else {
                pumpkin_util::Hand::Right
            },
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerBucketEntityEvent {
    type Wit = PlayerBucketEntityEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let original_bucket = add_item_stack(state, &self.original_bucket);
        let entity_bucket = add_item_stack(state, &self.entity_bucket);
        Self::Wit {
            player,
            entity_id: self.entity_id,
            original_bucket,
            entity_bucket,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerBucketEntityEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerChangedWorldEvent {
    type Wit = PlayerChangedWorldEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let from_world = state
            .add(self.from_world.clone())
            .expect("failed to add world resource");
        let to_world = state
            .add(self.to_world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            player,
            from_world,
            to_world,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            from_world: consume_world(state, &data.from_world),
            to_world: consume_world(state, &data.to_world),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerChannelEvent {
    type Wit = PlayerChannelEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Self::Wit {
            player,
            channel: self.channel.clone(),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            channel: data.channel,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerCommandPreprocessEvent {
    type Wit = PlayerCommandPreprocessEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Self::Wit {
            player,
            command: self.command.clone(),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
        self.command = data.command;
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            command: data.command,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerEditBookEvent {
    type Wit = PlayerEditBookEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Self::Wit {
            player,
            slot: self.slot,
            pages: self.pages.clone(),
            title: self.title.clone(),
            signing: self.signing,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.pages.clone_from(&data.pages);
        self.title.clone_from(&data.title);
        self.signing = data.signing;
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerEditBookEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerElytraBoostEvent {
    type Wit = PlayerElytraBoostEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let item = add_item_stack(state, &self.item);
        Self::Wit {
            player,
            firework_id: self.firework_id,
            item,
            hand: to_wasm_hand(self.hand),
            should_consume: self.should_consume,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.should_consume = data.should_consume;
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerElytraBoostEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerExpCooldownChangeEvent {
    type Wit = PlayerExpCooldownChangeEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Self::Wit {
            player,
            new_cooldown: self.new_cooldown,
            reason: self.reason.to_string(),
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.new_cooldown = data.new_cooldown;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerExpCooldownChangeEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerHarvestBlockEvent {
    type Wit = PlayerHarvestBlockEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let harvested_items = add_item_stacks(state, &self.harvested_items);
        Self::Wit {
            player,
            block_pos: to_wasm_block_position(self.block_pos),
            harvested_items,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        self.harvested_items = consume_item_stacks(state, &data.harvested_items);
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerHarvestBlockEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerHideEntityEvent {
    type Wit = PlayerHideEntityEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Self::Wit {
            player,
            entity_id: self.entity_id,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            entity_id: data.entity_id,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerItemBreakEvent {
    type Wit = PlayerItemBreakEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let item = add_item_stack(state, &self.item);
        Self::Wit { player, item }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerItemBreakEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerItemMendEvent {
    type Wit = PlayerItemMendEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Self::Wit {
            player,
            item_name: super::to_wasm_key(&self.item_name),
            repair_amount: self.repair_amount,
            exp_consumed: self.exp_consumed,
            orb_id: self.orb_id,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
        self.repair_amount = data.repair_amount;
        self.exp_consumed = data.exp_consumed;
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            item_name: super::from_wasm_key(data.item_name),
            repair_amount: data.repair_amount,
            exp_consumed: data.exp_consumed,
            orb_id: data.orb_id,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerKickEvent {
    type Wit = PlayerKickEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Self::Wit {
            player,
            reason: self.reason.clone(),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
        self.reason = data.reason;
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            reason: data.reason,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerLeashEntityEvent {
    type Wit = PlayerLeashEntityEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Self::Wit {
            player,
            entity_id: self.entity_id,
            holder_id: self.holder_id,
            hand: to_wasm_hand(self.hand),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerLeashEntityEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerLevelChangeEvent {
    type Wit = PlayerLevelChangeEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Self::Wit {
            player,
            old_level: self.old_level,
            new_level: self.new_level,
        }
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            old_level: data.old_level,
            new_level: data.new_level,
        }
    }
}

impl ToFromWasmEvent for PlayerLocaleChangeEvent {
    type Wit = PlayerLocaleChangeEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Self::Wit {
            player,
            new_locale: self.new_locale.clone(),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            new_locale: data.new_locale,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerNameEntityEvent {
    type Wit = PlayerNameEntityEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let name = self.name.clone().map(|name| {
            state
                .add(name)
                .expect("failed to add text-component resource")
        });
        Self::Wit {
            player,
            entity_id: self.entity_id,
            name,
            persistent: self.persistent,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        let returned = Self::from_wasm_event(data, state);
        self.cancelled = returned.cancelled;
        self.entity_id = returned.entity_id;
        self.name = returned.name;
        self.persistent = returned.persistent;
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            entity_id: data.entity_id,
            name: data
                .name
                .as_ref()
                .map(|name| consume_text_component(state, name)),
            persistent: data.persistent,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerOpenSignEvent {
    type Wit = PlayerOpenSignEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Self::Wit {
            player,
            block_pos: to_wasm_block_position(self.block_pos),
            is_front: self.is_front,
            cause: self.cause.to_string(),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerOpenSignEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerPortalEvent {
    type Wit = PlayerPortalEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let to_world = state
            .add(self.to_world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            player,
            from_pos: to_wasm_block_position(self.from_pos),
            cause: self.cause.to_string(),
            to_world,
            to_position: to_wasm_position(self.to_position),
            yaw: self.yaw,
            pitch: self.pitch,
            search_radius: self.search_radius,
            can_create_portal: self.can_create_portal,
            creation_radius: self.creation_radius,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        self.to_world = consume_world(state, &data.to_world);
        data.cleanup_event(state);
        self.to_position = from_wasm_position(data.to_position);
        self.yaw = data.yaw;
        self.pitch = data.pitch;
        self.search_radius = data.search_radius;
        self.can_create_portal = data.can_create_portal;
        self.creation_radius = data.creation_radius;
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerPortalEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerPreLoginEvent {
    type Wit = PlayerPreLoginEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let kick_message = state
            .add(self.kick_message.clone())
            .expect("failed to add text-component resource");
        Self::Wit {
            player_name: self.player_name.clone(),
            player_uuid: self.player_uuid.to_string(),
            ip_address: self.ip_address.to_string(),
            kick_message,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        let returned = Self::from_wasm_event(data, state);
        self.cancelled = returned.cancelled;
        self.kick_message = returned.kick_message;
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player_name: data.player_name,
            player_uuid: data.player_uuid.parse().unwrap_or_default(),
            ip_address: data.ip_address.parse().unwrap_or_else(|_| {
                std::net::SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), 0)
            }),
            kick_message: consume_text_component(state, &data.kick_message),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerRiptideEvent {
    type Wit = PlayerRiptideEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let item = add_item_stack(state, &self.item);
        Self::Wit {
            player,
            item,
            velocity: to_wasm_position(self.velocity),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerRiptideEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerShearEntityEvent {
    type Wit = PlayerShearEntityEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let item = add_item_stack(state, &self.item);
        let drops = add_item_stacks(state, &self.drops);
        Self::Wit {
            player,
            entity_id: self.entity_id,
            item,
            hand: to_wasm_hand(self.hand),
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
        panic!("Cannot construct PlayerShearEntityEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerShowEntityEvent {
    type Wit = PlayerShowEntityEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Self::Wit {
            player,
            entity_id: self.entity_id,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            entity_id: data.entity_id,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerSpawnChangeEvent {
    type Wit = PlayerSpawnChangeEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let spawn_world = state
            .add(self.spawn_world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            player,
            spawn_world,
            new_spawn: self.new_spawn.map(to_wasm_block_position),
            yaw: self.yaw,
            pitch: self.pitch,
            forced: self.forced,
            cause: self.cause.to_string(),
            notify: self.notify,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.new_spawn = data.new_spawn.map(from_wasm_block_position);
        self.yaw = data.yaw;
        self.pitch = data.pitch;
        self.forced = data.forced;
        self.notify = data.notify;
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerSpawnChangeEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerStatisticIncrementEvent {
    type Wit = PlayerStatisticIncrementEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Self::Wit {
            player,
            statistic_id: self.statistic_id.clone(),
            amount: self.amount,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
        self.amount = data.amount;
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            statistic_id: data.statistic_id,
            amount: data.amount,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerSwapHandItemsEvent {
    type Wit = PlayerSwapHandsEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let main_hand_item = add_item_stack(state, &self.main_hand_item);
        let off_hand_item = add_item_stack(state, &self.off_hand_item);
        Self::Wit {
            player,
            main_hand_item,
            off_hand_item,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        self.main_hand_item = consume_item_stack(state, &data.main_hand_item);
        self.off_hand_item = consume_item_stack(state, &data.off_hand_item);
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerSwapHandItemsEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerLecternPageChangeEvent {
    type Wit = PlayerLecternPageChangeEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let book = state
            .add(Arc::new(Mutex::new(self.book.clone())))
            .expect("failed to add item stack resource");
        Self::Wit {
            player,
            block_pos: to_wasm_block_position(self.block_pos),
            book,
            old_page: self.old_page,
            new_page: self.new_page,
            forward: self.forward,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.new_page = data.new_page;
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerLecternPageChangeEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerTakeLecternBookEvent {
    type Wit = PlayerTakeLecternBookEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let book = state
            .add(Arc::new(Mutex::new(self.book.clone())))
            .expect("failed to add item stack resource");
        Self::Wit {
            player,
            block_pos: to_wasm_block_position(self.block_pos),
            book,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerTakeLecternBookEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerUnleashEntityEvent {
    type Wit = PlayerUnleashEntityEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Self::Wit {
            player,
            entity_id: self.entity_id,
            hand: to_wasm_hand(self.hand),
            drop_leash: self.drop_leash,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.drop_leash = data.drop_leash;
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerUnleashEntityEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerVelocityEvent {
    type Wit = PlayerVelocityEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Self::Wit {
            player,
            velocity: to_wasm_position(self.velocity),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
        self.velocity = from_wasm_position(data.velocity);
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            velocity: from_wasm_position(data.velocity),
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerInputEvent {
    type Wit = PlayerInputEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Self::Wit {
            player,
            input: self.input,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerInputEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerInteractAtEntityEvent {
    type Wit = PlayerInteractAtEntityEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Self::Wit {
            player,
            entity_id: self.entity_id,
            clicked_x: self.clicked_x,
            clicked_y: self.clicked_y,
            clicked_z: self.clicked_z,
            hand: self.hand,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            entity_id: data.entity_id,
            clicked_x: data.clicked_x,
            clicked_y: data.clicked_y,
            clicked_z: data.clicked_z,
            hand: data.hand,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerLinksSendEvent {
    type Wit = PlayerLinksSendEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let links = self
            .links
            .iter()
            .map(|link| {
                crate::player::to_wit_server_link(state, &link.label, &link.url)
                    .expect("failed to add text-component resource")
            })
            .collect();
        Self::Wit {
            player_name: self.player_name.clone(),
            player_uuid: self.player_uuid.to_string(),
            ip_address: self.ip_address.to_string(),
            links,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        // Paper: the links the plugins left in `getLinks()` are sent.
        self.links = links_from_wasm(state, data.links);
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player_name: data.player_name,
            player_uuid: data.player_uuid.parse().unwrap_or_default(),
            ip_address: data.ip_address.parse().unwrap_or_else(|_| {
                std::net::SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), 0)
            }),
            links: links_from_wasm(state, data.links),
        }
    }
}

/// Takes the links (and their name resources) a plugin returned; a link with an invalid name
/// resource is dropped.
fn links_from_wasm(
    state: &mut PluginHostState,
    links: Vec<crate::pumpkin::plugin::player::ServerLink>,
) -> Vec<pumpkin_core::plugin::api::events::player::player_links_send::ServerLink> {
    links
        .into_iter()
        .filter_map(|link| crate::player::from_wit_server_link(state, link).ok())
        .map(|(label, url)| {
            pumpkin_core::plugin::api::events::player::player_links_send::ServerLink { label, url }
        })
        .collect()
}

impl ToFromWasmEvent for PlayerPickupArrowEvent {
    type Wit = PlayerPickupArrowEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Self::Wit {
            player,
            arrow_id: self.arrow_id,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            arrow_id: data.arrow_id,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerRecipeBookClickEvent {
    type Wit = PlayerRecipeBookClickEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Self::Wit {
            player,
            recipe_id: self.recipe_id.clone(),
            make_all: self.make_all,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
        self.recipe_id = data.recipe_id;
        self.make_all = data.make_all;
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            recipe_id: data.recipe_id,
            make_all: data.make_all,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerRecipeBookSettingsChangeEvent {
    type Wit = PlayerRecipeBookSettingsChangeEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Self::Wit {
            player,
            book_type: self.book_type.clone(),
            is_open: self.is_open,
            is_filtering: self.is_filtering,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
        self.book_type = data.book_type;
        self.is_open = data.is_open;
        self.is_filtering = data.is_filtering;
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            book_type: data.book_type,
            is_open: data.is_open,
            is_filtering: data.is_filtering,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerRecipeDiscoverEvent {
    type Wit = PlayerRecipeDiscoverEventData;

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

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
        self.recipe_id = data.recipe_id;
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            recipe_id: data.recipe_id,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerRegisterChannelEvent {
    type Wit = PlayerRegisterChannelEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Self::Wit {
            player,
            channel: self.channel.clone(),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
        self.channel = data.channel;
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            channel: data.channel,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerResourcePackStatusEvent {
    type Wit = PlayerResourcePackStatusEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Self::Wit {
            player,
            pack_id: self.pack_id.clone(),
            status: self.status.clone(),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
        self.status = data.status;
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            pack_id: data.pack_id,
            status: data.status,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerSpawnLocationEvent {
    type Wit = PlayerSpawnLocationEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let target_world = state
            .add(self.world.clone())
            .expect("failed to add world resource");
        Self::Wit {
            player,
            spawn_pos: to_wasm_position(self.spawn_pos),
            target_world,
            yaw: self.yaw,
            pitch: self.pitch,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        self.world = consume_world(state, &data.target_world);
        data.cleanup_event(state);
        self.spawn_pos = from_wasm_position(data.spawn_pos);
        self.yaw = data.yaw;
        self.pitch = data.pitch;
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerSpawnLocationEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerUnregisterChannelEvent {
    type Wit = PlayerUnregisterChannelEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Self::Wit {
            player,
            channel: self.channel.clone(),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
        self.channel = data.channel;
    }

    fn from_wasm_event(data: Self::Wit, state: &mut PluginHostState) -> Self {
        Self {
            player: consume_player(state, &data.player),
            channel: data.channel,
            cancelled: data.cancelled,
        }
    }
}

impl ToFromWasmEvent for PlayerPickupExperienceEvent {
    type Wit = PlayerPickupExperienceEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Self::Wit {
            player,
            orb_id: self.orb_id,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerPickupExperienceEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerBedFailEnterEvent {
    type Wit = PlayerBedFailEnterEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let message = self.message.as_ref().map(|text| {
            state
                .add(text.clone())
                .expect("failed to add text component resource")
        });
        Self::Wit {
            player,
            bed_pos: to_wasm_block_position(self.bed_pos),
            reason: self.reason.to_string(),
            will_explode: self.will_explode,
            message,
            can_sleep: self.can_sleep.to_string(),
            can_set_spawn: self.can_set_spawn.to_string(),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        self.message = data
            .message
            .as_ref()
            .map(|text| consume_text_component(state, text));
        data.cleanup_event(state);
        self.will_explode = data.will_explode;
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerBedFailEnterEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerAdvancementCriterionGrantEvent {
    type Wit = PlayerAdvancementCriterionGrantEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Self::Wit {
            player,
            advancement: self.advancement.clone(),
            criterion: self.criterion.clone(),
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerAdvancementCriterionGrantEvent from WASM")
    }
}

impl ToFromWasmEvent for PrePlayerAttackEntityEvent {
    type Wit = PrePlayerAttackEntityEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Self::Wit {
            player,
            target_id: self.target_id,
            will_attack: self.will_attack,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PrePlayerAttackEntityEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerPickItemEvent {
    type Wit = PlayerPickItemEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let item = add_item_stack(state, &self.item);
        Self::Wit {
            player,
            block_pos: self.block_pos.map(to_wasm_block_position),
            entity_id: self.entity_id,
            item,
            include_data: self.include_data,
            target_slot: self.target_slot,
            source_slot: self.source_slot,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.target_slot = data.target_slot;
        self.source_slot = data.source_slot;
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerPickItemEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerStopUsingItemEvent {
    type Wit = PlayerStopUsingItemEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let item = add_item_stack(state, &self.item);
        Self::Wit {
            player,
            item,
            ticks: self.ticks,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerStopUsingItemEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerFlowerPotManipulateEvent {
    type Wit = PlayerFlowerPotManipulateEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let item = add_item_stack(state, &self.item);
        Self::Wit {
            player,
            block_pos: to_wasm_block_position(self.block_pos),
            item,
            placing: self.placing,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerFlowerPotManipulateEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerClientLoadedWorldEvent {
    type Wit = PlayerClientLoadedWorldEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Self::Wit {
            player,
            timeout: self.timeout,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerClientLoadedWorldEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerSpectateEvent {
    type Wit = PlayerSpectateEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Self::Wit {
            player,
            old_id: self.old_id,
            new_id: self.new_id,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerSpectateEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerArmorChangeEvent {
    type Wit = PlayerArmorChangeEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let old_item = add_item_stack(state, &self.old_item);
        let new_item = add_item_stack(state, &self.new_item);
        Self::Wit {
            player,
            slot: self.slot.to_string(),
            old_item,
            new_item,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerArmorChangeEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerInventorySlotChangeEvent {
    type Wit = PlayerInventorySlotChangeEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let old_item = add_item_stack(state, &self.old_item);
        let new_item = add_item_stack(state, &self.new_item);
        Self::Wit {
            player,
            raw_slot: self.raw_slot,
            old_item,
            new_item,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerInventorySlotChangeEvent from WASM")
    }
}

impl ToFromWasmEvent for AsyncTabCompleteEvent {
    type Wit = AsyncTabCompleteEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Self::Wit {
            player,
            buffer: self.buffer.clone(),
            completions: self.completions.clone(),
            tooltips: self.tooltips.clone(),
            handled: self.handled,
            cancelled: self.cancelled,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        data.cleanup_event(state);
        self.completions.clone_from(&data.completions);
        self.tooltips.clone_from(&data.tooltips);
        self.handled = data.handled;
        self.cancelled = data.cancelled;
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct AsyncTabCompleteEvent from WASM")
    }
}

impl ToFromWasmEvent for UnknownCommandEvent {
    type Wit = UnknownCommandEventData;

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Self::Wit {
        let sender = self.sender.as_ref().map(|player| {
            state
                .add(player.clone())
                .expect("failed to add player resource")
        });
        let message = self.message.as_ref().map(|text| {
            state
                .add(text.clone())
                .expect("failed to add text component resource")
        });
        let command_block = self
            .command_block
            .as_ref()
            .map(|sender| super::server::to_wasm_command_block(sender, state));
        Self::Wit {
            sender,
            command: self.command.clone(),
            message,
            command_block,
        }
    }

    fn apply_wasm_event(&mut self, data: Self::Wit, state: &mut PluginHostState) {
        self.message = data
            .message
            .as_ref()
            .map(|text| consume_text_component(state, text));
        data.cleanup_event(state);
    }

    fn from_wasm_event(_data: Self::Wit, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct UnknownCommandEvent from WASM")
    }
}
