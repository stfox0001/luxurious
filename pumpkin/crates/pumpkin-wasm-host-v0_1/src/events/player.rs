use std::sync::Arc;
use tokio::sync::Mutex;

use crate::{
    events::{
        BlockingEvent, NotifiedEvent, ToFromWasmEvent, WasmPluginEventHandler, cleanup_event,
        consume_player, consume_text_component, consume_world, from_wasm_block_name,
        from_wasm_block_position, from_wasm_click_type, from_wasm_entity_interaction_action,
        from_wasm_entity_type, from_wasm_game_mode, from_wasm_hand, from_wasm_position,
        to_wasm_block_position, to_wasm_click_type, to_wasm_entity_interaction_action,
        to_wasm_entity_type, to_wasm_game_mode, to_wasm_hand, to_wasm_position,
    },
    gui::{from_wit_screen, to_wit_screen},
    pumpkin::plugin::{
        event::{
            AsyncPlayerChatEventData, AsyncPlayerPreLoginEventData, BedrockFormResponseEventData,
            Event, InteractAction as WasmInteractAction, InventoryClickEventData,
            InventoryCloseEventData, PlayerAdvancementDoneEventData, PlayerAnimationEventData,
            PlayerArmorStandManipulateEventData, PlayerBedEnterEventData, PlayerBedLeaveEventData,
            PlayerBucketEmptyEventData, PlayerBucketEntityEventData, PlayerBucketFillEventData,
            PlayerChangeWorldEventData, PlayerChangedMainHandEventData,
            PlayerChangedWorldEventData, PlayerChannelEventData, PlayerChatEventData,
            PlayerCommandPreprocessEventData, PlayerCommandSendEventData,
            PlayerCustomPayloadEventData, PlayerDropItemEventData, PlayerEditBookEventData,
            PlayerEggThrowEventData, PlayerElytraBoostEventData, PlayerExpChangeEventData,
            PlayerExpCooldownChangeEventData, PlayerFishEventData,
            PlayerFishState as WasmPlayerFishState, PlayerGamemodeChangeEventData,
            PlayerHarvestBlockEventData, PlayerHideEntityEventData, PlayerInputEventData,
            PlayerInteractAtEntityEventData, PlayerInteractEntityEventData,
            PlayerInteractEventData, PlayerInteractUnknownEntityEventData,
            PlayerItemBreakEventData, PlayerItemConsumeEventData, PlayerItemDamageEventData,
            PlayerItemHeldEventData, PlayerItemMendEventData, PlayerJoinEventData,
            PlayerKickEventData, PlayerLeashEntityEventData, PlayerLeaveEventData,
            PlayerLevelChangeEventData, PlayerLocaleChangeEventData, PlayerLoginEventData,
            PlayerMoveEventData, PlayerNameEntityEventData, PlayerOpenSignEventData,
            PlayerPermissionCheckEventData, PlayerPickupArrowEventData, PlayerPortalEventData,
            PlayerPreLoginEventData, PlayerRecipeBookClickEventData,
            PlayerRecipeBookSettingsChangeEventData, PlayerRecipeDiscoverEventData,
            PlayerRegisterChannelEventData, PlayerResourcePackStatusEventData,
            PlayerRespawnEventData, PlayerRiptideEventData, PlayerShearEntityEventData,
            PlayerShowEntityEventData, PlayerSpawnChangeEventData, PlayerSpawnLocationEventData,
            PlayerStatisticIncrementEventData, PlayerSwapHandsEventData,
            PlayerTakeLecternBookEventData, PlayerTeleportEventData, PlayerToggleFlightEventData,
            PlayerToggleSneakEventData, PlayerToggleSprintEventData, PlayerUnleashEntityEventData,
            PlayerUnregisterChannelEventData, PlayerVelocityEventData,
        },
        uuid::Uuid as WitUuid,
    },
    uuid::UuidExt,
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
    player_kick::PlayerKickEvent,
    player_leash_entity::PlayerLeashEntityEvent,
    player_leave::PlayerLeaveEvent,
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
    player_teleport::PlayerTeleportEvent,
    player_toggle_flight_event::PlayerToggleFlightEvent,
    player_toggle_sneak_event::PlayerToggleSneakEvent,
    player_toggle_sprint_event::PlayerToggleSprintEvent,
    player_unleash_entity::PlayerUnleashEntityEvent,
    player_unregister_channel::PlayerUnregisterChannelEvent,
    player_velocity::PlayerVelocityEvent,
};
use pumpkin_wasm_host_common::state::PluginHostState;

const fn to_wasm_fish_state(state: PlayerFishState) -> WasmPlayerFishState {
    match state {
        // v0.1 has no state for a lured fish.
        PlayerFishState::Fishing | PlayerFishState::Lured => WasmPlayerFishState::Fishing,
        PlayerFishState::CaughtFish => WasmPlayerFishState::CaughtFish,
        PlayerFishState::CaughtEntity => WasmPlayerFishState::CaughtEntity,
        PlayerFishState::InGround => WasmPlayerFishState::InGround,
        PlayerFishState::FailedAttempt => WasmPlayerFishState::FailedAttempt,
        PlayerFishState::ReelIn => WasmPlayerFishState::ReelIn,
        PlayerFishState::Bite => WasmPlayerFishState::Bite,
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
    }
}

impl ToFromWasmEvent for InventoryCloseEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::InventoryCloseEvent(InventoryCloseEventData {
            player,
            window_type: self.window_type.map(to_wit_screen),
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        *self = Self {
            reason: self.reason,
            ..Self::from_wasm_event(event, state)
        };
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::InventoryCloseEvent(data) => Self {
                player: consume_player(state, &data.player),
                window_type: data.window_type.map(from_wit_screen),
                reason: InventoryCloseReason::Unknown,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for InventoryClickEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::InventoryClickEvent(InventoryClickEventData {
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
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        *self = Self {
            window_id: self.window_id,
            plugin_window: self.plugin_window,
            mode: self.mode,
            button: self.button,
            ..Self::from_wasm_event(event, state)
        };
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::InventoryClickEvent(data) => Self {
                player: consume_player(state, &data.player),
                window_type: data.window_type.map(from_wit_screen),
                click_type: from_wasm_click_type(data.click_type),
                slot: data.slot,
                raw_slot: data.raw_slot,
                clicked_item: None, // We don't change clicked_item from WASM
                cursor: None,       // We don't change cursor from WASM
                hotbar_button: data.hotbar_button,
                window_id: 0,
                plugin_window: false,
                mode: 0,
                button: 0,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerJoinEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let join_message = state
            .add(self.join_message.clone())
            .expect("failed to add text-component resource");

        Event::PlayerJoinEvent(PlayerJoinEventData {
            player,
            join_message,
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerJoinEvent(data) => Self {
                player: consume_player(state, &data.player),
                join_message: consume_text_component(state, &data.join_message),
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerLeaveEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let leave_message = state
            .add(self.leave_message.clone())
            .expect("failed to add text-component resource");

        Event::PlayerLeaveEvent(PlayerLeaveEventData {
            player,
            leave_message,
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerLeaveEvent(data) => Self {
                player: consume_player(state, &data.player),
                leave_message: consume_text_component(state, &data.leave_message),
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerLoginEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let kick_message = state
            .add(self.kick_message.clone())
            .expect("failed to add text-component resource");

        Event::PlayerLoginEvent(PlayerLoginEventData {
            player,
            kick_message,
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerLoginEvent(data) => Self {
                player: consume_player(state, &data.player),
                kick_message: consume_text_component(state, &data.kick_message),
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerChatEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let recipients = self
            .recipients
            .iter()
            .cloned()
            .map(|recipient| state.add(recipient).expect("failed to add player resource"))
            .collect();

        Event::PlayerChatEvent(PlayerChatEventData {
            player,
            message: self.message.clone(),
            recipients,
            signature: self.signature.clone(),
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerChatEvent(data) => Self {
                player: consume_player(state, &data.player),
                message: data.message,
                recipients: data
                    .recipients
                    .into_iter()
                    .map(|recipient| consume_player(state, &recipient))
                    .collect(),
                signature: data.signature,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

/// Bridges the frozen v0.1 `player-command-send-event` ABI, which carried `(player, command,
/// cancelled)` for command execution before v0.2 split command sending from command execution.
#[derive(Clone)]
pub(crate) struct LegacyCommandSendEvent(pub PlayerCommandPreprocessEvent);

impl ToFromWasmEvent for LegacyCommandSendEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.0.player.clone())
            .expect("failed to add player resource");

        Event::PlayerCommandSendEvent(PlayerCommandSendEventData {
            player,
            command: self.0.command.clone(),
            cancelled: self.0.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerCommandSendEvent(data) = event {
            self.0.command = data.command;
            self.0.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerCommandSendEvent(data) => Self(PlayerCommandPreprocessEvent {
                player: consume_player(state, &data.player),
                command: data.command,
                cancelled: data.cancelled,
            }),
            _ => panic!("unexpected event type"),
        }
    }
}

pub(crate) struct LegacyCommandSendHandler(pub Arc<WasmPluginEventHandler>);

impl pumpkin_core::plugin::EventRoHandler<PlayerCommandPreprocessEvent>
    for LegacyCommandSendHandler
{
    fn handle<'a>(
        &'a self,
        server: &'a Arc<pumpkin_core::server::Server>,
        event: &'a PlayerCommandPreprocessEvent,
    ) -> pumpkin_core::plugin::BoxFuture<'a, ()> {
        Box::pin(async {
            let pending = Box::new(NotifiedEvent(LegacyCommandSendEvent(event.clone())));
            if let Err(error) = self.0.dispatch(server.clone(), pending).await {
                pumpkin_wasm_host_common::concurrent_store::log_plugin_failure(
                    "Wasm event handler failed",
                    "",
                    self.0.handler_id,
                    &error,
                );
            }
        })
    }
}

impl pumpkin_core::plugin::EventRwHandler<PlayerCommandPreprocessEvent>
    for LegacyCommandSendHandler
{
    fn handle<'a>(
        &'a self,
        server: &'a Arc<pumpkin_core::server::Server>,
        event: &'a mut PlayerCommandPreprocessEvent,
    ) -> pumpkin_core::plugin::BoxFuture<'a, ()> {
        Box::pin(async {
            let pending = Box::new(BlockingEvent(LegacyCommandSendEvent(event.clone())));
            match self.0.dispatch(server.clone(), pending).await {
                Ok(updated_event) => {
                    if let Ok(updated_event) = updated_event.downcast::<LegacyCommandSendEvent>() {
                        *event = updated_event.0;
                    }
                }
                Err(error) => {
                    pumpkin_wasm_host_common::concurrent_store::log_plugin_failure(
                        "Blocking Wasm event handler failed",
                        "",
                        self.0.handler_id,
                        &error,
                    );
                }
            }
        })
    }
}

impl ToFromWasmEvent for PlayerPermissionCheckEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::PlayerPermissionCheckEvent(PlayerPermissionCheckEventData {
            player,
            permission: self.permission.clone(),
            permission_result: self.result,
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerPermissionCheckEvent(data) => Self {
                player: consume_player(state, &data.player),
                permission: data.permission,
                result: data.permission_result,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerMoveEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::PlayerMoveEvent(PlayerMoveEventData {
            player,
            from_position: to_wasm_position(self.from),
            to_position: to_wasm_position(self.to),
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerMoveEvent(data) => Self {
                player: consume_player(state, &data.player),
                from: from_wasm_position(data.from_position),
                to: from_wasm_position(data.to_position),
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerTeleportEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::PlayerTeleportEvent(PlayerTeleportEventData {
            player,
            from_position: to_wasm_position(self.from),
            to_position: to_wasm_position(self.to),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerTeleportEvent(data) = event {
            self.from = from_wasm_position(data.from_position);
            self.to = from_wasm_position(data.to_position);
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerTeleportEvent(_) => {
                panic!("Cannot construct PlayerTeleportEvent from WASM")
            }
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerChangeWorldEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let previous_world = state
            .add(self.previous_world.clone())
            .expect("failed to add world resource");
        let new_world = state
            .add(self.new_world.clone())
            .expect("failed to add world resource");

        Event::PlayerChangeWorldEvent(PlayerChangeWorldEventData {
            player,
            previous_world,
            new_world,
            position: to_wasm_position(self.position),
            yaw: self.yaw,
            pitch: self.pitch,
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerChangeWorldEvent(data) => Self {
                player: consume_player(state, &data.player),
                previous_world: consume_world(state, &data.previous_world),
                new_world: consume_world(state, &data.new_world),
                position: from_wasm_position(data.position),
                yaw: data.yaw,
                pitch: data.pitch,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerRespawnEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let previous_world = state
            .add(self.previous_world.clone())
            .expect("failed to add world resource");
        let respawned_world = state
            .add(self.respawned_world.clone())
            .expect("failed to add world resource");

        Event::PlayerRespawnEvent(PlayerRespawnEventData {
            player,
            previous_world,
            respawned_world,
            position: to_wasm_position(self.position),
            yaw: self.yaw,
            pitch: self.pitch,
            alive: self.alive,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        *self = Self {
            bed_spawn: self.bed_spawn,
            anchor_spawn: self.anchor_spawn,
            missing_respawn_block: self.missing_respawn_block,
            ..Self::from_wasm_event(event, state)
        };
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerRespawnEvent(data) => Self::new(
                consume_player(state, &data.player),
                consume_world(state, &data.previous_world),
                consume_world(state, &data.respawned_world),
                from_wasm_position(data.position),
                data.yaw,
                data.pitch,
                data.alive,
            ),
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerExpChangeEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::PlayerExpChangeEvent(PlayerExpChangeEventData {
            player,
            amount: self.amount,
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerExpChangeEvent(data) => Self {
                player: consume_player(state, &data.player),
                orb_id: None,
                amount: data.amount,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerItemHeldEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::PlayerItemHeldEvent(PlayerItemHeldEventData {
            player,
            previous_slot: self.previous_slot,
            new_slot: self.new_slot,
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerItemHeldEvent(data) => Self {
                player: consume_player(state, &data.player),
                previous_slot: data.previous_slot,
                new_slot: data.new_slot,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerChangedMainHandEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::PlayerChangedMainHandEvent(PlayerChangedMainHandEventData {
            player,
            main_hand: to_wasm_hand(self.main_hand),
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerChangedMainHandEvent(data) => Self {
                player: consume_player(state, &data.player),
                main_hand: from_wasm_hand(data.main_hand),
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerGamemodeChangeEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::PlayerGamemodeChangeEvent(PlayerGamemodeChangeEventData {
            player,
            previous_gamemode: to_wasm_game_mode(self.previous_gamemode),
            new_gamemode: to_wasm_game_mode(self.new_gamemode),
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerGamemodeChangeEvent(data) => Self {
                player: consume_player(state, &data.player),
                previous_gamemode: from_wasm_game_mode(data.previous_gamemode),
                new_gamemode: from_wasm_game_mode(data.new_gamemode),
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerCustomPayloadEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::PlayerCustomPayloadEvent(PlayerCustomPayloadEventData {
            player,
            channel: self.channel.clone(),
            data: self.data.to_vec(),
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerCustomPayloadEvent(data) => Self {
                player: consume_player(state, &data.player),
                channel: data.channel,
                data: Bytes::from(data.data),
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerFishEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::PlayerFishEvent(PlayerFishEventData {
            player,
            caught_uuid: self.caught_uuid.as_ref().map(WitUuid::to_wit),
            caught_type: self.caught_type.clone(),
            hook_uuid: WitUuid::to_wit(&self.hook_uuid),
            state: to_wasm_fish_state(self.state),
            hand: to_wasm_hand(self.hand),
            exp_to_drop: self.exp_to_drop,
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerFishEvent(data) => Self {
                player: consume_player(state, &data.player),
                caught_uuid: data.caught_uuid.map(|id| WitUuid::from_wit(&id)),
                caught_type: data.caught_type,
                hook_uuid: WitUuid::from_wit(&data.hook_uuid),
                state: from_wasm_fish_state(data.state),
                hand: from_wasm_hand(data.hand),
                exp_to_drop: data.exp_to_drop,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerEggThrowEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::PlayerEggThrowEvent(PlayerEggThrowEventData {
            player,
            egg_uuid: WitUuid::to_wit(&self.egg_uuid),
            hatching: self.hatching,
            num_hatches: self.num_hatches,
            hatching_type: to_wasm_entity_type(self.hatching_type),
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerEggThrowEvent(data) => Self {
                player: consume_player(state, &data.player),
                egg_uuid: WitUuid::from_wit(&data.egg_uuid),
                hatching: data.hatching,
                num_hatches: data.num_hatches,
                hatching_type: from_wasm_entity_type(&data.hatching_type),
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerInteractUnknownEntityEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::PlayerInteractUnknownEntityEvent(PlayerInteractUnknownEntityEventData {
            player,
            entity_id: self.entity_id,
            action: to_wasm_entity_interaction_action(self.action),
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerInteractUnknownEntityEvent(data) => Self {
                player: consume_player(state, &data.player),
                entity_id: data.entity_id,
                action: from_wasm_entity_interaction_action(data.action),
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

const fn to_wasm_interact_action(action: &InteractAction) -> WasmInteractAction {
    match action {
        InteractAction::LeftClickBlock => WasmInteractAction::LeftClickBlock,
        InteractAction::LeftClickAir => WasmInteractAction::LeftClickAir,
        InteractAction::RightClickAir => WasmInteractAction::RightClickAir,
        // `is_describable` keeps physical interactions away from v0.1 plugins.
        InteractAction::RightClickBlock | InteractAction::Physical => {
            WasmInteractAction::RightClickBlock
        }
    }
}

const fn from_wasm_interact_action(action: WasmInteractAction) -> InteractAction {
    match action {
        WasmInteractAction::LeftClickBlock => InteractAction::LeftClickBlock,
        WasmInteractAction::LeftClickAir => InteractAction::LeftClickAir,
        WasmInteractAction::RightClickAir => InteractAction::RightClickAir,
        WasmInteractAction::RightClickBlock => InteractAction::RightClickBlock,
    }
}

impl ToFromWasmEvent for PlayerInteractEvent {
    fn is_describable(&self) -> bool {
        self.action != InteractAction::Physical
    }

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::PlayerInteractEvent(PlayerInteractEventData {
            player,
            action: to_wasm_interact_action(&self.action),
            clicked_pos: self.clicked_pos.map(to_wasm_block_position),
            block: self.block.name.to_string(),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerInteractEvent(data) = event {
            self.action = from_wasm_interact_action(data.action);
            self.clicked_pos = data.clicked_pos.map(from_wasm_block_position);
            self.block = from_wasm_block_name(&data.block);
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerInteractEvent(_) => {
                panic!("Cannot construct PlayerInteractEvent from WASM")
            }
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerToggleSneakEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::PlayerToggleSneakEvent(PlayerToggleSneakEventData {
            player,
            is_sneaking: self.is_sneaking,
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerToggleSneakEvent(data) => Self {
                player: consume_player(state, &data.player),
                is_sneaking: data.is_sneaking,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerToggleFlightEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::PlayerToggleFlightEvent(PlayerToggleFlightEventData {
            player,
            is_flying: self.is_flying,
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerToggleFlightEvent(data) => Self {
                player: consume_player(state, &data.player),
                is_flying: data.is_flying,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerToggleSprintEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::PlayerToggleSprintEvent(PlayerToggleSprintEventData {
            player,
            is_sprinting: self.is_sprinting,
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerToggleSprintEvent(data) => Self {
                player: consume_player(state, &data.player),
                is_sprinting: data.is_sprinting,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for BedrockFormResponseEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::BedrockFormResponseEvent(BedrockFormResponseEventData {
            player,
            form_id: self.form_id,
            response_data: self.response_data.clone(),
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::BedrockFormResponseEvent(data) => Self {
                player: consume_player(state, &data.player),
                form_id: data.form_id,
                response_data: data.response_data,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerInteractEntityEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::PlayerInteractEntityEvent(PlayerInteractEntityEventData {
            player,
            entity_id: self.target.get_entity().entity_id,
            action: to_wasm_entity_interaction_action(self.action),
            sneaking: self.sneaking,
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerInteractEntityEvent(data) => {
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
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::player::player_item_consume::PlayerItemConsumeEvent
{
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::PlayerItemConsumeEvent(PlayerItemConsumeEventData {
            player,
            item_name: self.item_name.clone(),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerItemConsumeEvent(data) = event {
            self.item_name = data.item_name;
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerItemConsumeEvent(_) => {
                panic!("Cannot construct PlayerItemConsumeEvent from WASM")
            }
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::player::player_item_damage::PlayerItemDamageEvent
{
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::PlayerItemDamageEvent(PlayerItemDamageEventData {
            player,
            item_name: self.item_name.clone(),
            damage: self.damage,
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerItemDamageEvent(data) => Self {
                player: consume_player(state, &data.player),
                item_name: data.item_name,
                damage: data.damage,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::player::player_drop_item::PlayerDropItemEvent
{
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::PlayerDropItemEvent(PlayerDropItemEventData {
            player,
            item_name: self.item_name.clone(),
            count: self.count,
            cancelled: self.cancelled,
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerDropItemEvent(data) => Self {
                player: consume_player(state, &data.player),
                item_name: data.item_name,
                count: data.count,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::player::player_bed_enter::PlayerBedEnterEvent
{
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::PlayerBedEnterEvent(PlayerBedEnterEventData {
            player,
            bed_pos: to_wasm_block_position(self.bed_pos),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerBedEnterEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerBedEnterEvent from WASM")
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::player::player_bed_leave::PlayerBedLeaveEvent
{
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::PlayerBedLeaveEvent(PlayerBedLeaveEventData {
            player,
            bed_pos: to_wasm_block_position(self.bed_pos),
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerBedLeaveEvent from WASM")
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::player::player_bucket::PlayerBucketEmptyEvent
{
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::PlayerBucketEmptyEvent(PlayerBucketEmptyEventData {
            player,
            block_pos: to_wasm_block_position(self.block_pos),
            bucket: self.bucket.clone(),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerBucketEmptyEvent(data) = event {
            self.block_pos = from_wasm_block_position(data.block_pos);
            self.bucket = data.bucket;
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerBucketEmptyEvent(_) => {
                panic!("Cannot construct PlayerBucketEmptyEvent from WASM")
            }
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent
    for pumpkin_core::plugin::api::events::player::player_bucket::PlayerBucketFillEvent
{
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");

        Event::PlayerBucketFillEvent(PlayerBucketFillEventData {
            player,
            block_pos: to_wasm_block_position(self.block_pos),
            bucket: self.bucket.clone(),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerBucketFillEvent(data) = event {
            self.block_pos = from_wasm_block_position(data.block_pos);
            self.bucket = data.bucket;
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerBucketFillEvent(_) => {
                panic!("Cannot construct PlayerBucketFillEvent from WASM")
            }
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for AsyncPlayerChatEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let format = state
            .add(self.format.clone())
            .expect("failed to add text-component resource");
        Event::AsyncPlayerChatEvent(AsyncPlayerChatEventData {
            player,
            message: self.message.clone(),
            format,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        if !matches!(&event, Event::AsyncPlayerChatEvent(_)) {
            cleanup_event(&event, state);
            return;
        }

        let returned = Self::from_wasm_event(event, state);
        self.cancelled = returned.cancelled;
        self.message = returned.message;
        self.format = returned.format;
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::AsyncPlayerChatEvent(data) => Self {
                player: consume_player(state, &data.player),
                message: data.message,
                format: consume_text_component(state, &data.format),
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for AsyncPlayerPreLoginEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let kick_message = state
            .add(self.kick_message.clone())
            .expect("failed to add text-component resource");
        Event::AsyncPlayerPreLoginEvent(AsyncPlayerPreLoginEventData {
            player_name: self.player_name.clone(),
            player_uuid: self.player_uuid.to_string(),
            ip_address: self.ip_address.to_string(),
            kick_message,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        if !matches!(&event, Event::AsyncPlayerPreLoginEvent(_)) {
            cleanup_event(&event, state);
            return;
        }

        let returned = Self::from_wasm_event(event, state);
        self.cancelled = returned.cancelled;
        self.kick_message = returned.kick_message;
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::AsyncPlayerPreLoginEvent(data) => Self {
                player_name: data.player_name,
                player_uuid: data.player_uuid.parse().unwrap_or_default(),
                ip_address: data.ip_address.parse().unwrap_or_else(|_| {
                    std::net::SocketAddr::new(
                        std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                        0,
                    )
                }),
                kick_message: consume_text_component(state, &data.kick_message),
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerAdvancementDoneEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Event::PlayerAdvancementDoneEvent(PlayerAdvancementDoneEventData {
            player,
            advancement_id: self.advancement_id.clone(),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerAdvancementDoneEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerAdvancementDoneEvent(data) => Self {
                player: consume_player(state, &data.player),
                advancement_id: data.advancement_id,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerAnimationEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let animation_type = match self.animation_type {
            PlayerAnimationType::ArmSwingOff => "ArmSwingOff".to_string(),
            PlayerAnimationType::LeaveBed => "LeaveBed".to_string(),
            PlayerAnimationType::ArmSwingMain => "ArmSwingMain".to_string(),
        };
        Event::PlayerAnimationEvent(PlayerAnimationEventData {
            player,
            animation_type,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerAnimationEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerAnimationEvent(data) => Self {
                player: consume_player(state, &data.player),
                animation_type: match data.animation_type.as_str() {
                    "ArmSwingOff" => PlayerAnimationType::ArmSwingOff,
                    "LeaveBed" => PlayerAnimationType::LeaveBed,
                    _ => PlayerAnimationType::ArmSwingMain,
                },
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerArmorStandManipulateEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Event::PlayerArmorStandManipulateEvent(PlayerArmorStandManipulateEventData {
            player,
            armor_stand_id: self.armor_stand_id,
            slot: self.slot,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerArmorStandManipulateEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerArmorStandManipulateEvent(data) => Self {
                player: consume_player(state, &data.player),
                armor_stand_id: data.armor_stand_id,
                slot: data.slot,
                hand: pumpkin_util::Hand::Right,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerBucketEntityEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Event::PlayerBucketEntityEvent(PlayerBucketEntityEventData {
            player,
            entity_id: self.entity_id,
            bucket_item: self.entity_bucket.item.registry_key.to_string(),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerBucketEntityEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerBucketEntityEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerChangedWorldEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let from_world = state
            .add(self.from_world.clone())
            .expect("failed to add world resource");
        let to_world = state
            .add(self.to_world.clone())
            .expect("failed to add world resource");
        Event::PlayerChangedWorldEvent(PlayerChangedWorldEventData {
            player,
            from_world,
            to_world,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerChangedWorldEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerChangedWorldEvent(data) => Self {
                player: consume_player(state, &data.player),
                from_world: consume_world(state, &data.from_world),
                to_world: consume_world(state, &data.to_world),
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerChannelEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Event::PlayerChannelEvent(PlayerChannelEventData {
            player,
            channel: self.channel.clone(),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerChannelEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerChannelEvent(data) => Self {
                player: consume_player(state, &data.player),
                channel: data.channel,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerCommandPreprocessEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Event::PlayerCommandPreprocessEvent(PlayerCommandPreprocessEventData {
            player,
            command: self.command.clone(),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerCommandPreprocessEvent(data) = event {
            self.cancelled = data.cancelled;
            self.command = data.command;
        }
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerCommandPreprocessEvent(data) => Self {
                player: consume_player(state, &data.player),
                command: data.command,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerEditBookEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Event::PlayerEditBookEvent(PlayerEditBookEventData {
            player,
            slot: self.slot,
            pages: self.pages.clone(),
            title: self.title.clone(),
            signing: self.signing,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerEditBookEvent(data) = event {
            self.cancelled = data.cancelled;
            self.pages = data.pages;
            self.title = data.title;
        }
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerEditBookEvent(data) => Self {
                player: consume_player(state, &data.player),
                slot: data.slot,
                pages: data.pages,
                title: data.title,
                signing: data.signing,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerElytraBoostEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Event::PlayerElytraBoostEvent(PlayerElytraBoostEventData {
            player,
            firework_id: self.firework_id,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerElytraBoostEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerElytraBoostEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerExpCooldownChangeEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Event::PlayerExpCooldownChangeEvent(PlayerExpCooldownChangeEventData {
            player,
            new_cooldown: self.new_cooldown,
            cancelled: false,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerExpCooldownChangeEvent(data) = event {
            self.new_cooldown = data.new_cooldown;
        }
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerExpCooldownChangeEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerHarvestBlockEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let harvested_items = self
            .harvested_items
            .iter()
            .map(|i| {
                state
                    .add(Arc::new(Mutex::new(i.clone())))
                    .expect("failed to add item stack resource")
            })
            .collect();
        Event::PlayerHarvestBlockEvent(PlayerHarvestBlockEventData {
            player,
            block_pos: to_wasm_block_position(self.block_pos),
            harvested_items,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerHarvestBlockEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerHarvestBlockEvent(_) => {
                panic!("Cannot construct PlayerHarvestBlockEvent from WASM")
            }
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerHideEntityEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Event::PlayerHideEntityEvent(PlayerHideEntityEventData {
            player,
            entity_id: self.entity_id,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerHideEntityEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerHideEntityEvent(data) => Self {
                player: consume_player(state, &data.player),
                entity_id: data.entity_id,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerItemBreakEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Event::PlayerItemBreakEvent(PlayerItemBreakEventData {
            player,
            item_name: self.item.item.registry_key.to_string(),
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerItemBreakEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerItemMendEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Event::PlayerItemMendEvent(PlayerItemMendEventData {
            player,
            item_name: self.item_name.clone(),
            repair_amount: self.repair_amount,
            exp_consumed: self.exp_consumed,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerItemMendEvent(data) = event {
            self.cancelled = data.cancelled;
            self.repair_amount = data.repair_amount;
            self.exp_consumed = data.exp_consumed;
        }
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerItemMendEvent(data) => Self {
                player: consume_player(state, &data.player),
                item_name: data.item_name,
                repair_amount: data.repair_amount,
                exp_consumed: data.exp_consumed,
                orb_id: 0,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerKickEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Event::PlayerKickEvent(PlayerKickEventData {
            player,
            reason: self.reason.clone(),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerKickEvent(data) = event {
            self.cancelled = data.cancelled;
            self.reason = data.reason;
        }
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerKickEvent(data) => Self {
                player: consume_player(state, &data.player),
                reason: data.reason,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerLeashEntityEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Event::PlayerLeashEntityEvent(PlayerLeashEntityEventData {
            player,
            entity_id: self.entity_id,
            holder_id: self.holder_id,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerLeashEntityEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerLeashEntityEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerLevelChangeEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Event::PlayerLevelChangeEvent(PlayerLevelChangeEventData {
            player,
            old_level: self.old_level,
            new_level: self.new_level,
        })
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerLevelChangeEvent(data) => Self {
                player: consume_player(state, &data.player),
                old_level: data.old_level,
                new_level: data.new_level,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerLocaleChangeEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Event::PlayerLocaleChangeEvent(PlayerLocaleChangeEventData {
            player,
            new_locale: self.new_locale.clone(),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerLocaleChangeEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerLocaleChangeEvent(data) => Self {
                player: consume_player(state, &data.player),
                new_locale: data.new_locale,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

/// v0.1 has no persistent flag and no way to clear the name: plugins see the name and can change
/// it, the entity and cancel it.
impl ToFromWasmEvent for PlayerNameEntityEvent {
    fn is_describable(&self) -> bool {
        self.name.is_some()
    }

    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let name = state
            .add(
                self.name
                    .clone()
                    .unwrap_or_else(|| pumpkin_util::text::TextComponent::text("")),
            )
            .expect("failed to add text-component resource");
        Event::PlayerNameEntityEvent(PlayerNameEntityEventData {
            player,
            entity_id: self.entity_id,
            name,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        if !matches!(&event, Event::PlayerNameEntityEvent(_)) {
            cleanup_event(&event, state);
            return;
        }

        let returned = Self::from_wasm_event(event, state);
        self.cancelled = returned.cancelled;
        self.entity_id = returned.entity_id;
        self.name = returned.name;
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerNameEntityEvent(data) => Self {
                player: consume_player(state, &data.player),
                entity_id: data.entity_id,
                name: Some(consume_text_component(state, &data.name)),
                persistent: true,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerOpenSignEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Event::PlayerOpenSignEvent(PlayerOpenSignEventData {
            player,
            block_pos: to_wasm_block_position(self.block_pos),
            is_front: self.is_front,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerOpenSignEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerOpenSignEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerPortalEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Event::PlayerPortalEvent(PlayerPortalEventData {
            player,
            from_pos: to_wasm_block_position(self.from_pos),
            to_pos: Some(to_wasm_block_position(self.to_position.to_block_pos())),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerPortalEvent(data) = event {
            self.cancelled = data.cancelled;
            if let Some(to) = data.to_pos {
                let to = from_wasm_block_position(to);
                if to != self.to_position.to_block_pos() {
                    self.to_position = to.to_f64();
                }
            }
        }
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerPortalEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerPreLoginEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let kick_message = state
            .add(self.kick_message.clone())
            .expect("failed to add text-component resource");
        Event::PlayerPreLoginEvent(PlayerPreLoginEventData {
            player_name: self.player_name.clone(),
            player_uuid: self.player_uuid.to_string(),
            ip_address: self.ip_address.to_string(),
            kick_message,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        if !matches!(&event, Event::PlayerPreLoginEvent(_)) {
            cleanup_event(&event, state);
            return;
        }

        let returned = Self::from_wasm_event(event, state);
        self.cancelled = returned.cancelled;
        self.kick_message = returned.kick_message;
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerPreLoginEvent(data) => Self {
                player_name: data.player_name,
                player_uuid: data.player_uuid.parse().unwrap_or_default(),
                ip_address: data.ip_address.parse().unwrap_or_else(|_| {
                    std::net::SocketAddr::new(
                        std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                        0,
                    )
                }),
                kick_message: consume_text_component(state, &data.kick_message),
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerRiptideEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Event::PlayerRiptideEvent(PlayerRiptideEventData {
            player,
            item_name: self.item.item.registry_key.to_string(),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerRiptideEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerRiptideEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerShearEntityEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Event::PlayerShearEntityEvent(PlayerShearEntityEventData {
            player,
            entity_id: self.entity_id,
            hand: self.hand.packet_id(),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerShearEntityEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerShearEntityEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerShowEntityEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Event::PlayerShowEntityEvent(PlayerShowEntityEventData {
            player,
            entity_id: self.entity_id,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerShowEntityEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerShowEntityEvent(data) => Self {
                player: consume_player(state, &data.player),
                entity_id: data.entity_id,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerSpawnChangeEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Event::PlayerSpawnChangeEvent(PlayerSpawnChangeEventData {
            player,
            new_spawn: self.new_spawn.map(to_wasm_block_position),
            forced: self.forced,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerSpawnChangeEvent(data) = event {
            self.new_spawn = data.new_spawn.map(from_wasm_block_position);
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerSpawnChangeEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerStatisticIncrementEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Event::PlayerStatisticIncrementEvent(PlayerStatisticIncrementEventData {
            player,
            statistic_id: self.statistic_id.clone(),
            amount: self.amount,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerStatisticIncrementEvent(data) = event {
            self.cancelled = data.cancelled;
            self.amount = data.amount;
        }
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerStatisticIncrementEvent(data) => Self {
                player: consume_player(state, &data.player),
                statistic_id: data.statistic_id,
                amount: data.amount,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerSwapHandItemsEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Event::PlayerSwapHandsEvent(PlayerSwapHandsEventData {
            player,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerSwapHandsEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerSwapHandItemsEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerTakeLecternBookEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        let book = state
            .add(Arc::new(Mutex::new(self.book.clone())))
            .expect("failed to add item stack resource");
        Event::PlayerTakeLecternBookEvent(PlayerTakeLecternBookEventData {
            player,
            block_pos: to_wasm_block_position(self.block_pos),
            book,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerTakeLecternBookEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerTakeLecternBookEvent(_) => {
                panic!("Cannot construct PlayerTakeLecternBookEvent from WASM")
            }
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerUnleashEntityEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Event::PlayerUnleashEntityEvent(PlayerUnleashEntityEventData {
            player,
            entity_id: self.entity_id,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerUnleashEntityEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerUnleashEntityEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerVelocityEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Event::PlayerVelocityEvent(PlayerVelocityEventData {
            player,
            velocity: to_wasm_position(self.velocity),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerVelocityEvent(data) = event {
            self.cancelled = data.cancelled;
            self.velocity = from_wasm_position(data.velocity);
        }
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerVelocityEvent(data) => Self {
                player: consume_player(state, &data.player),
                velocity: from_wasm_position(data.velocity),
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerInputEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Event::PlayerInputEvent(PlayerInputEventData {
            player,
            input: format!("{:b}", self.input),
            cancelled: false,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerInputEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerInteractAtEntityEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Event::PlayerInteractAtEntityEvent(PlayerInteractAtEntityEventData {
            player,
            entity_id: self.entity_id,
            clicked_x: self.clicked_x,
            clicked_y: self.clicked_y,
            clicked_z: self.clicked_z,
            hand: self.hand,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerInteractAtEntityEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerInteractAtEntityEvent(data) => Self {
                player: consume_player(state, &data.player),
                entity_id: data.entity_id,
                clicked_x: data.clicked_x,
                clicked_y: data.clicked_y,
                clicked_z: data.clicked_z,
                hand: data.hand,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

/// Paper fires it while the player is configured, before there is a player: v0.1's record
/// needs a player resource, so v0.1 plugins do not get it.
impl ToFromWasmEvent for PlayerLinksSendEvent {
    fn is_describable(&self) -> bool {
        false
    }

    fn to_wasm_event(&self, _state: &mut PluginHostState) -> Event {
        panic!("PlayerLinksSendEvent is not sent to v0.1 plugins")
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
    }

    fn from_wasm_event(event: Event, _state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerLinksSendEvent(_) => {
                panic!("Cannot construct PlayerLinksSendEvent from WASM")
            }
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerPickupArrowEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Event::PlayerPickupArrowEvent(PlayerPickupArrowEventData {
            player,
            arrow_id: self.arrow_id,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerPickupArrowEvent(data) = event {
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerPickupArrowEvent(data) => Self {
                player: consume_player(state, &data.player),
                arrow_id: data.arrow_id,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerRecipeBookClickEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Event::PlayerRecipeBookClickEvent(PlayerRecipeBookClickEventData {
            player,
            recipe_id: self.recipe_id.clone(),
            make_all: self.make_all,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerRecipeBookClickEvent(data) = event {
            self.cancelled = data.cancelled;
            self.recipe_id = data.recipe_id;
            self.make_all = data.make_all;
        }
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerRecipeBookClickEvent(data) => Self {
                player: consume_player(state, &data.player),
                recipe_id: data.recipe_id,
                make_all: data.make_all,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerRecipeBookSettingsChangeEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Event::PlayerRecipeBookSettingsChangeEvent(PlayerRecipeBookSettingsChangeEventData {
            player,
            book_type: self.book_type.clone(),
            is_open: self.is_open,
            is_filtering: self.is_filtering,
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerRecipeBookSettingsChangeEvent(data) = event {
            self.cancelled = data.cancelled;
            self.book_type = data.book_type;
            self.is_open = data.is_open;
            self.is_filtering = data.is_filtering;
        }
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerRecipeBookSettingsChangeEvent(data) => Self {
                player: consume_player(state, &data.player),
                book_type: data.book_type,
                is_open: data.is_open,
                is_filtering: data.is_filtering,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerRecipeDiscoverEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Event::PlayerRecipeDiscoverEvent(PlayerRecipeDiscoverEventData {
            player,
            recipe_id: self.recipe_id.clone(),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerRecipeDiscoverEvent(data) = event {
            self.cancelled = data.cancelled;
            self.recipe_id = data.recipe_id;
        }
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerRecipeDiscoverEvent(data) => Self {
                player: consume_player(state, &data.player),
                recipe_id: data.recipe_id,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerRegisterChannelEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Event::PlayerRegisterChannelEvent(PlayerRegisterChannelEventData {
            player,
            channel: self.channel.clone(),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerRegisterChannelEvent(data) = event {
            self.cancelled = data.cancelled;
            self.channel = data.channel;
        }
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerRegisterChannelEvent(data) => Self {
                player: consume_player(state, &data.player),
                channel: data.channel,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerResourcePackStatusEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Event::PlayerResourcePackStatusEvent(PlayerResourcePackStatusEventData {
            player,
            pack_id: self.pack_id.clone(),
            status: self.status.clone(),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerResourcePackStatusEvent(data) = event {
            self.cancelled = data.cancelled;
            self.status = data.status;
        }
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerResourcePackStatusEvent(data) => Self {
                player: consume_player(state, &data.player),
                pack_id: data.pack_id,
                status: data.status,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}

impl ToFromWasmEvent for PlayerSpawnLocationEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Event::PlayerSpawnLocationEvent(PlayerSpawnLocationEventData {
            player,
            spawn_pos: to_wasm_position(self.spawn_pos),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerSpawnLocationEvent(data) = event {
            self.spawn_pos = from_wasm_position(data.spawn_pos);
            self.cancelled = data.cancelled;
        }
    }

    fn from_wasm_event(_event: Event, _state: &mut PluginHostState) -> Self {
        panic!("Cannot construct PlayerSpawnLocationEvent from WASM")
    }
}

impl ToFromWasmEvent for PlayerUnregisterChannelEvent {
    fn to_wasm_event(&self, state: &mut PluginHostState) -> Event {
        let player = state
            .add(self.player.clone())
            .expect("failed to add player resource");
        Event::PlayerUnregisterChannelEvent(PlayerUnregisterChannelEventData {
            player,
            channel: self.channel.clone(),
            cancelled: self.cancelled,
        })
    }

    fn apply_wasm_event(&mut self, event: Event, state: &mut PluginHostState) {
        cleanup_event(&event, state);
        if let Event::PlayerUnregisterChannelEvent(data) = event {
            self.cancelled = data.cancelled;
            self.channel = data.channel;
        }
    }

    fn from_wasm_event(event: Event, state: &mut PluginHostState) -> Self {
        match event {
            Event::PlayerUnregisterChannelEvent(data) => Self {
                player: consume_player(state, &data.player),
                channel: data.channel,
                cancelled: data.cancelled,
            },
            _ => panic!("unexpected event type"),
        }
    }
}
