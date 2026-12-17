#![allow(clippy::all)]

use std::sync::atomic::{AtomicBool, Ordering};

use crate::{
    java::native_callbacks::{
        fast_path::PACKET_INTERCEPTION_ENABLED,
        itemstack::{proto_item_or_air, proto_item_to_wit, wit_item_to_proto},
        utils::{EventPlayerGuard, is_in_native_bridge_write},
        world::find_world_exact,
    },
    proto::patchbukkit::{
        common::{BlockChange, BlockPosition, CommandBlockSender, Uuid, Vec3},
        events::{Event, FireEventResponse, event::Data, *},
        itemstack::ItemStack as ProtoItemStack,
    },
    wit::{
        WitBlockDirection, WitBlockPos, WitEvent, WitEventType, WitHand, WitInventoryCloseReason,
        WitItemStack, WitPlayer, WitServer, WitSplashedEntity, WitTeleportCause, WitTextComponent,
        WitWorld, format_block_state_id, from_wit_uuid, parse_block_state_id, perm_level_to_i32,
        wit_event,
    },
};

pub static JVM_READY: AtomicBool = AtomicBool::new(false);

/// Lightweight player identity snapshot passed across JNI to `VirtualChannelManager`
/// without holding a Pumpkin `Player` handle across threads.
#[derive(Debug, Clone)]
pub struct PlayerMeta {
    pub uuid: uuid::Uuid,
    pub name: String,
    pub entity_id: i32,
    pub is_op: bool,
}

impl PlayerMeta {
    #[must_use]
    pub fn from_wit(player: &WitPlayer) -> Self {
        let uuid = from_wit_uuid(player.get_id());
        let name = player.get_name();
        let entity_id = player.as_entity().get_id() as i32;
        let is_op = perm_level_to_i32(player.get_permission_level()) > 0;
        Self {
            uuid,
            name,
            entity_id,
            is_op,
        }
    }
}

pub struct EventContext {
    pub player: Option<PlayerMeta>,
}

pub struct JvmEventPayload {
    pub event: Event,
    pub context: EventContext,
}

#[inline]
fn proto_uuid(u: uuid::Uuid) -> Option<Uuid> {
    Some(Uuid {
        value: u.to_string(),
    })
}

/// Bukkit's `Raid` as the event gives it.
fn wit_raid_to_proto(raid: &wit_event::RaidSnapshot) -> RaidInfo {
    let status = match raid.status {
        wit_event::RaidStatus::Ongoing => "ONGOING",
        wit_event::RaidStatus::Victory => "VICTORY",
        wit_event::RaidStatus::Loss => "LOSS",
        wit_event::RaidStatus::Stopped => "STOPPED",
    };
    let uuids = |list: &[crate::wit::WitUuid]| {
        list.iter()
            .filter_map(|u| proto_uuid(from_wit_uuid(*u)))
            .collect()
    };
    RaidInfo {
        id: raid.id,
        center_x: raid.center.x,
        center_y: raid.center.y,
        center_z: raid.center.z,
        started: raid.started,
        active_ticks: raid.active_ticks,
        bad_omen_level: raid.raid_omen_level,
        status: status.to_owned(),
        spawned_groups: raid.groups_spawned,
        total_waves: raid.num_groups,
        total_health: raid.living_health,
        heroes: uuids(&raid.heroes),
        raiders: uuids(&raid.raiders),
    }
}

#[inline]
fn wit_player_proto_uuid(player: &WitPlayer) -> Option<Uuid> {
    proto_uuid(from_wit_uuid(player.get_id()))
}

#[inline]
fn wit_world_proto_uuid(world: &WitWorld) -> Option<Uuid> {
    proto_uuid(from_wit_uuid(world.get_uuid()))
}

/// Bukkit's `BoundingBox` of a structure event, inclusive block corners.
fn structure_box(min: &WitBlockPos, max: &WitBlockPos) -> StructureBox {
    StructureBox {
        min_x: min.x,
        min_y: min.y,
        min_z: min.z,
        max_x: max.x,
        max_y: max.y,
        max_z: max.z,
    }
}

/// A server link for Java: the vanilla `KnownLinkType` id, or the JSON name of a custom link.
fn proto_server_link(link: &crate::wit::pumpkin::plugin::player::ServerLink) -> ServerLink {
    use crate::wit::pumpkin::plugin::player::ServerLinkLabel;
    match &link.label {
        ServerLinkLabel::Known(known) => ServerLink {
            known_type: Some(*known as i32),
            display_name: String::new(),
            url: link.url.clone(),
        },
        ServerLinkLabel::Custom(name) => ServerLink {
            known_type: None,
            display_name: name.to_json(),
            url: link.url.clone(),
        },
    }
}

/// The reverse of [`proto_server_link`]; an unknown link type is left out.
fn wit_server_link(link: &ServerLink) -> Option<crate::wit::pumpkin::plugin::player::ServerLink> {
    use crate::wit::pumpkin::plugin::player::{KnownServerLink, ServerLinkLabel};
    let label = match link.known_type {
        Some(id) => ServerLinkLabel::Known(match id {
            0 => KnownServerLink::BugReport,
            1 => KnownServerLink::CommunityGuidelines,
            2 => KnownServerLink::Support,
            3 => KnownServerLink::Status,
            4 => KnownServerLink::Feedback,
            5 => KnownServerLink::Community,
            6 => KnownServerLink::Website,
            7 => KnownServerLink::Forums,
            8 => KnownServerLink::News,
            9 => KnownServerLink::Announcements,
            _ => return None,
        }),
        None => ServerLinkLabel::Custom(wit_text_from_proto(&link.display_name)),
    };
    Some(crate::wit::pumpkin::plugin::player::ServerLink {
        label,
        url: link.url.clone(),
    })
}

fn proto_block_position(pos: &WitBlockPos) -> BlockPosition {
    BlockPosition {
        x: pos.x,
        y: pos.y,
        z: pos.z,
    }
}

/// The command block or command block minecart that sends a command.
fn proto_command_block(sender: &wit_event::CommandBlockSender) -> CommandBlockSender {
    match sender {
        wit_event::CommandBlockSender::Block((world, pos)) => CommandBlockSender {
            world_uuid: wit_world_proto_uuid(world),
            pos: Some(proto_block_position(pos)),
            minecart_entity_id: None,
        },
        wit_event::CommandBlockSender::Minecart(entity_id) => CommandBlockSender {
            world_uuid: None,
            pos: None,
            minecart_entity_id: Some(*entity_id),
        },
    }
}

fn proto_vec3(at: (f64, f64, f64)) -> Option<Vec3> {
    Some(Vec3 {
        x: at.0,
        y: at.1,
        z: at.2,
    })
}

fn wit_block_position(pos: &BlockPosition) -> WitBlockPos {
    WitBlockPos {
        x: pos.x,
        y: pos.y,
        z: pos.z,
    }
}

fn proto_block_changes(blocks: &[(WitBlockPos, u16)]) -> Vec<BlockChange> {
    blocks
        .iter()
        .map(|(pos, state_id)| BlockChange {
            position: Some(proto_block_position(pos)),
            state_id: i32::from(*state_id),
        })
        .collect()
}

fn wit_block_changes(blocks: &[BlockChange]) -> Vec<(WitBlockPos, u16)> {
    blocks
        .iter()
        .filter_map(|block| {
            let pos = wit_block_position(block.position.as_ref()?);
            Some((pos, u16::try_from(block.state_id).ok()?))
        })
        .collect()
}

fn wit_item_or_empty(item: Option<&ProtoItemStack>) -> WitItemStack {
    proto_item_to_wit(item).unwrap_or_else(|| WitItemStack::new("air", 0))
}

/// The name of the matching `org.bukkit.block.BlockFace`.
fn face_name(face: WitBlockDirection) -> String {
    match face {
        WitBlockDirection::Down => "DOWN",
        WitBlockDirection::Up => "UP",
        WitBlockDirection::North => "NORTH",
        WitBlockDirection::South => "SOUTH",
        WitBlockDirection::West => "WEST",
        WitBlockDirection::East => "EAST",
    }
    .to_string()
}

const fn close_reason_name(reason: WitInventoryCloseReason) -> &'static str {
    match reason {
        WitInventoryCloseReason::Unknown => "UNKNOWN",
        WitInventoryCloseReason::CantUse => "CANT_USE",
        WitInventoryCloseReason::Unloaded => "UNLOADED",
        WitInventoryCloseReason::OpenNew => "OPEN_NEW",
        WitInventoryCloseReason::Player => "PLAYER",
        WitInventoryCloseReason::Disconnect => "DISCONNECT",
        WitInventoryCloseReason::Death => "DEATH",
        WitInventoryCloseReason::Plugin => "PLUGIN",
        WitInventoryCloseReason::Teleport => "TELEPORT",
    }
}

/// The generated `Debug` writes `GameMode::Creative`.
fn variant_name(value: &impl std::fmt::Debug) -> String {
    let name = format!("{value:?}");
    match name.split_once("::") {
        Some((_, variant)) => variant.to_owned(),
        None => name,
    }
}

fn wit_text_from_proto(s: &str) -> WitTextComponent {
    WitTextComponent::from_json(s).unwrap_or_else(|_| WitTextComponent::from_legacy_string(s))
}

fn proto_damage_modifiers(modifiers: &wit_event::DamageModifiers) -> DamageModifiers {
    DamageModifiers {
        invulnerability_reduction: modifiers.invulnerability_reduction,
        freezing: modifiers.freezing,
        hard_hat: modifiers.hard_hat,
        blocking: modifiers.blocking,
        armor: modifiers.armor,
        resistance: modifiers.resistance,
        magic: modifiers.magic,
        absorption: modifiers.absorption,
    }
}

fn wit_damage_modifiers(modifiers: &DamageModifiers) -> wit_event::DamageModifiers {
    wit_event::DamageModifiers {
        invulnerability_reduction: modifiers.invulnerability_reduction,
        freezing: modifiers.freezing,
        hard_hat: modifiers.hard_hat,
        blocking: modifiers.blocking,
        armor: modifiers.armor,
        resistance: modifiers.resistance,
        magic: modifiers.magic,
        absorption: modifiers.absorption,
    }
}

fn proto_damage_reductions(reductions: &wit_event::DamageReductions) -> DamageReductions {
    DamageReductions {
        last_damage: reductions.last_damage,
        freezing_factor: reductions.freezing_factor,
        helmet_factor: reductions.helmet_factor,
        can_block: reductions.blocked.is_some(),
        blocked: reductions
            .blocked
            .iter()
            .flatten()
            .map(|blocked| BlockedDamage {
                base: blocked.base,
                factor: blocked.factor,
            })
            .collect(),
        armor: reductions.armor,
        armor_toughness: reductions.armor_toughness,
        armor_effectiveness_change: reductions.armor_effectiveness_change,
        resistance_level: reductions.resistance_level,
        protection: reductions.protection,
        absorption: reductions.absorption,
    }
}

fn damage_cause_name(cause: wit_event::DamageCause) -> &'static str {
    match cause {
        wit_event::DamageCause::SweepAttack => "ENTITY_SWEEP_ATTACK",
        wit_event::DamageCause::Poison => "POISON",
        wit_event::DamageCause::DryOut => "DRYOUT",
        wit_event::DamageCause::Melting => "MELTING",
        wit_event::DamageCause::Contact => "CONTACT",
    }
}

fn proto_death_drops(drops: &[WitItemStack]) -> Vec<DeathDrop> {
    drops
        .iter()
        .map(|stack| DeathDrop {
            item: Some(wit_item_to_proto(Some(stack))),
            sent_index: None,
        })
        .collect()
}

/// The drops of the response. The ones a plugin left alone are the sent stacks themselves.
fn changed_death_drops(sent: Vec<WitItemStack>, drops: &[DeathDrop]) -> Vec<WitItemStack> {
    let mut sent: Vec<Option<WitItemStack>> = sent.into_iter().map(Some).collect();
    drops
        .iter()
        .filter_map(|drop| {
            drop.sent_index
                .and_then(|index| sent.get_mut(index as usize)?.take())
                .or_else(|| proto_item_to_wit(drop.item.as_ref()))
        })
        .collect()
}

fn proto_merchant_recipe(recipe: &wit_event::MerchantRecipe) -> MerchantRecipe {
    MerchantRecipe {
        result: Some(wit_item_to_proto(Some(&recipe.result))),
        ingredients: recipe
            .ingredients
            .iter()
            .map(|stack| wit_item_to_proto(Some(stack)))
            .collect(),
        uses: recipe.uses,
        max_uses: recipe.max_uses,
        experience_reward: recipe.experience_reward,
        villager_experience: recipe.villager_experience,
        price_multiplier: recipe.price_multiplier,
        demand: recipe.demand,
        special_price: recipe.special_price,
    }
}

/// The stack of the answer; the sent one if the plugins left it as it was.
fn changed_recipe_item(sent: WitItemStack, answer: &ProtoItemStack) -> WitItemStack {
    if wit_item_to_proto(Some(&sent)) == *answer {
        sent
    } else {
        proto_item_or_air(answer)
    }
}

/// Copies the recipe the listeners left; with `items`, also its result and ingredients.
fn apply_merchant_recipe(
    recipe: &mut wit_event::MerchantRecipe,
    answer: &MerchantRecipe,
    items: bool,
) {
    recipe.uses = answer.uses;
    recipe.max_uses = answer.max_uses;
    recipe.experience_reward = answer.experience_reward;
    recipe.villager_experience = answer.villager_experience;
    recipe.price_multiplier = answer.price_multiplier;
    recipe.demand = answer.demand;
    recipe.special_price = answer.special_price;
    if !items {
        return;
    }
    if let Some(result) = &answer.result {
        let sent = std::mem::replace(&mut recipe.result, WitItemStack::new("air", 0));
        recipe.result = changed_recipe_item(sent, result);
    }
    let mut sent: Vec<Option<WitItemStack>> = std::mem::take(&mut recipe.ingredients)
        .into_iter()
        .map(Some)
        .collect();
    recipe.ingredients = answer
        .ingredients
        .iter()
        .enumerate()
        .map(
            |(index, ingredient)| match sent.get_mut(index).and_then(Option::take) {
                Some(stack) => changed_recipe_item(stack, ingredient),
                None => proto_item_or_air(ingredient),
            },
        )
        .collect();
}

fn resolve_entity_uuid_in_world(world: &WitWorld, entity_id: i32) -> Option<Uuid> {
    world
        .get_entity_by_id(entity_id)
        .and_then(|e| proto_uuid(from_wit_uuid(e.get_uuid())))
}

/// The slots of a minecart that takes part in an event instead of a block.
fn proto_container_items(world: &WitWorld, entity_id: Option<i32>) -> Vec<ProtoItemStack> {
    entity_id
        .and_then(|id| world.get_container_entity_items(id))
        .unwrap_or_default()
        .iter()
        .map(|item| wit_item_to_proto(Some(item)))
        .collect()
}

fn resolve_entity_uuid(server: &WitServer, entity_id: i32) -> Option<Uuid> {
    for world in server.get_all_worlds() {
        if let Some(uuid) = resolve_entity_uuid_in_world(&world, entity_id) {
            return Some(uuid);
        }
    }
    None
}

fn dispatch_event_with_meta(
    data: Data,
    player_meta: Option<PlayerMeta>,
) -> Option<FireEventResponse> {
    let payload = JvmEventPayload {
        event: Event { data: Some(data) },
        context: EventContext {
            player: player_meta,
        },
    };
    crate::java::jvm::worker::fire_event_direct(payload, String::new())
}

fn dispatch_event(data: Data, player: Option<&WitPlayer>) -> Option<FireEventResponse> {
    let player_meta = player.map(PlayerMeta::from_wit);
    let _player_guard = player
        .zip(player_meta.as_ref())
        .map(|(p, meta)| EventPlayerGuard::enter(meta.uuid, p));
    dispatch_event_with_meta(data, player_meta)
}

/// The answer to an event that puts `new_state` in the world: the state a plugin chose instead.
fn chosen_state(resp: FireEventResponse, new_state: u16) -> u16 {
    match resp.data.and_then(|event| event.data) {
        Some(Data::BlockGrow(event)) if !event.new_state.is_empty() => {
            parse_block_state_id(&event.new_state)
        }
        _ => new_state,
    }
}

pub fn handle_wit_event(event_id: u32, server: &WitServer, event: &WitEvent) {
    if event_id == crate::JOIN_GATE_HANDLER_ID {
        if !JVM_READY.load(Ordering::Acquire)
            && let Ok(mut data) = event.get_player_login()
        {
            data.cancelled = true;
            data.kick_message =
                WitTextComponent::text("The server is still starting. Please rejoin in a moment.");
            let _ = event.set_player_login(data);
        }
        return;
    }

    if !JVM_READY.load(Ordering::Acquire) || is_in_native_bridge_write() {
        return;
    }

    let Some((event_type, blocking)) =
        crate::java::native_callbacks::events::lookup_registered_event(event_id)
    else {
        return;
    };

    match event_type {
        WitEventType::EndermanAttackPlayer => {
            let Ok(mut data) = event.get_enderman_attack_player() else {
                return;
            };
            let proto_data = Data::EndermanAttackPlayer(EndermanAttackPlayerEvent {
                entity_id: data.entity_id,
                player_uuid: wit_player_proto_uuid(&data.player),
                staring: data.staring,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_enderman_attack_player(data);
            }
        }
        WitEventType::UnknownCommand => {
            let Ok(mut data) = event.get_unknown_command() else {
                return;
            };
            let proto_data = Data::UnknownCommand(UnknownCommandEvent {
                sender_uuid: data.sender.as_ref().and_then(wit_player_proto_uuid),
                command: data.command.clone(),
                message: data.message.as_ref().map(|text| text.to_json()),
                command_block: data.command_block.as_ref().map(proto_command_block),
            });
            if let Some(resp) = dispatch_event(proto_data, data.sender.as_ref()) {
                if let Some(Data::UnknownCommand(ev)) = resp.data.and_then(|d| d.data) {
                    data.message = ev.message.as_deref().map(wit_text_from_proto);
                }
            }
            if blocking {
                let _ = event.set_unknown_command(data);
            }
        }
        WitEventType::AsyncTabComplete => {
            let Ok(mut data) = event.get_async_tab_complete() else {
                return;
            };
            let proto_data = Data::AsyncTabComplete(AsyncTabCompleteEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                buffer: data.buffer.clone(),
                completions: data.completions.clone(),
                tooltips: data.tooltips.clone(),
                handled: data.handled,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(Data::AsyncTabComplete(ev)) = resp.data.and_then(|d| d.data) {
                    data.completions = ev.completions.clone();
                    data.tooltips = ev.tooltips.clone();
                    data.handled = ev.handled;
                }
            }
            if blocking {
                let _ = event.set_async_tab_complete(data);
            }
        }
        WitEventType::PlayerInventorySlotChange => {
            let Ok(data) = event.get_player_inventory_slot_change() else {
                return;
            };
            let proto_data = Data::PlayerInventorySlotChange(PlayerInventorySlotChangeEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                raw_slot: data.raw_slot,
                old_item: Some(wit_item_to_proto(Some(&data.old_item))),
                new_item: Some(wit_item_to_proto(Some(&data.new_item))),
            });
            dispatch_event(proto_data, Some(&data.player));
        }
        WitEventType::PlayerArmorChange => {
            let Ok(data) = event.get_player_armor_change() else {
                return;
            };
            let proto_data = Data::PlayerArmorChange(PlayerArmorChangeEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                slot: data.slot.clone(),
                old_item: Some(wit_item_to_proto(Some(&data.old_item))),
                new_item: Some(wit_item_to_proto(Some(&data.new_item))),
            });
            dispatch_event(proto_data, Some(&data.player));
        }
        WitEventType::PlayerSpectate => {
            let Ok(mut data) = event.get_player_spectate() else {
                return;
            };
            let proto_data = Data::PlayerSpectate(PlayerSpectateEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                old_id: data.old_id,
                new_id: data.new_id,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_player_spectate(data);
            }
        }
        WitEventType::PlayerClientLoadedWorld => {
            let Ok(data) = event.get_player_client_loaded_world() else {
                return;
            };
            let proto_data = Data::PlayerClientLoadedWorld(PlayerClientLoadedWorldEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                timeout: data.timeout,
            });
            dispatch_event(proto_data, Some(&data.player));
        }
        WitEventType::PlayerFlowerPotManipulate => {
            let Ok(mut data) = event.get_player_flower_pot_manipulate() else {
                return;
            };
            let proto_data = Data::PlayerFlowerPotManipulate(PlayerFlowerPotManipulateEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                block_pos: Some(proto_block_position(&data.block_pos)),
                item: Some(wit_item_to_proto(Some(&data.item))),
                placing: data.placing,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_player_flower_pot_manipulate(data);
            }
        }
        WitEventType::PlayerStopUsingItem => {
            let Ok(data) = event.get_player_stop_using_item() else {
                return;
            };
            let proto_data = Data::PlayerStopUsingItem(PlayerStopUsingItemEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                item: Some(wit_item_to_proto(Some(&data.item))),
                ticks: data.ticks,
            });
            dispatch_event(proto_data, Some(&data.player));
        }
        WitEventType::PlayerPickItem => {
            let Ok(mut data) = event.get_player_pick_item() else {
                return;
            };
            let proto_data = Data::PlayerPickItem(PlayerPickItemEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                block_pos: data.block_pos.as_ref().map(proto_block_position),
                entity_id: data.entity_id,
                item: Some(wit_item_to_proto(Some(&data.item))),
                include_data: data.include_data,
                target_slot: data.target_slot,
                source_slot: data.source_slot,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(Data::PlayerPickItem(ev)) = resp.data.and_then(|d| d.data) {
                    data.target_slot = ev.target_slot;
                    data.source_slot = ev.source_slot;
                }
            }
            if blocking {
                let _ = event.set_player_pick_item(data);
            }
        }
        WitEventType::PrePlayerAttackEntity => {
            let Ok(mut data) = event.get_pre_player_attack_entity() else {
                return;
            };
            let proto_data = Data::PrePlayerAttackEntity(PrePlayerAttackEntityEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                target_id: data.target_id,
                will_attack: data.will_attack,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_pre_player_attack_entity(data);
            }
        }
        WitEventType::PlayerAdvancementCriterionGrant => {
            let Ok(mut data) = event.get_player_advancement_criterion_grant() else {
                return;
            };
            let proto_data =
                Data::PlayerAdvancementCriterionGrant(PlayerAdvancementCriterionGrantEvent {
                    player_uuid: wit_player_proto_uuid(&data.player),
                    advancement: data.advancement.clone(),
                    criterion: data.criterion.clone(),
                });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_player_advancement_criterion_grant(data);
            }
        }
        WitEventType::FishHookStateChange => {
            let Ok(data) = event.get_fish_hook_state_change() else {
                return;
            };
            let proto_data = Data::FishHookStateChange(FishHookStateChangeEvent {
                entity_id: data.entity_id,
                new_state: data.new_state.clone(),
            });
            dispatch_event(proto_data, None);
        }
        WitEventType::TargetHit => {
            let Ok(mut data) = event.get_target_hit() else {
                return;
            };
            let proto_data = Data::TargetHit(TargetHitEvent {
                block_pos: Some(proto_block_position(&data.block_pos)),
                world_uuid: wit_world_proto_uuid(&data.target_world),
                projectile_id: data.projectile_id,
                face: face_name(data.face),
                signal_strength: data.signal_strength,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::TargetHit(ev)) = resp.data.and_then(|d| d.data) {
                    data.signal_strength = ev.signal_strength;
                }
            }
            if blocking {
                let _ = event.set_target_hit(data);
            }
        }
        WitEventType::VaultChangeState => {
            let Ok(mut data) = event.get_vault_change_state() else {
                return;
            };
            let proto_data = Data::VaultChangeState(VaultChangeStateEvent {
                block_pos: Some(proto_block_position(&data.block_pos)),
                world_uuid: wit_world_proto_uuid(&data.target_world),
                player_uuid: data.player.as_ref().and_then(wit_player_proto_uuid),
                old_state: data.old_state.clone(),
                new_state: data.new_state.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, data.player.as_ref()) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_vault_change_state(data);
            }
        }
        WitEventType::EntityPortalReady => {
            let Ok(mut data) = event.get_entity_portal_ready() else {
                return;
            };
            let proto_data = Data::EntityPortalReady(EntityPortalReadyEvent {
                entity_id: data.entity_id,
                target_uuid: wit_world_proto_uuid(&data.target),
                portal_type: data.portal_type.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::EntityPortalReady(ev)) = resp.data.and_then(|d| d.data) {
                    data.target = ev
                        .target_uuid
                        .and_then(|uuid| uuid::Uuid::parse_str(&uuid.value).ok())
                        .and_then(find_world_exact)
                        .unwrap_or(data.target);
                }
            }
            if blocking {
                let _ = event.set_entity_portal_ready(data);
            }
        }
        WitEventType::PlayerBedFailEnter => {
            let Ok(mut data) = event.get_player_bed_fail_enter() else {
                return;
            };
            let proto_data = Data::PlayerBedFailEnter(PlayerBedFailEnterEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                bed_pos: Some(proto_block_position(&data.bed_pos)),
                reason: data.reason.clone(),
                will_explode: data.will_explode,
                message: data.message.as_ref().map(|text| text.to_json()),
                can_sleep: data.can_sleep.clone(),
                can_set_spawn: data.can_set_spawn.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(Data::PlayerBedFailEnter(ev)) = resp.data.and_then(|d| d.data) {
                    data.will_explode = ev.will_explode;
                    data.message = ev.message.as_deref().map(wit_text_from_proto);
                }
            }
            if blocking {
                let _ = event.set_player_bed_fail_enter(data);
            }
        }
        WitEventType::PlayerPickupExperience => {
            let Ok(mut data) = event.get_player_pickup_experience() else {
                return;
            };
            let proto_data = Data::PlayerPickupExperience(PlayerPickupExperienceEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                orb_id: data.orb_id,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_player_pickup_experience(data);
            }
        }
        WitEventType::PreCreatureSpawn => {
            let Ok(mut data) = event.get_pre_creature_spawn() else {
                return;
            };
            let proto_data = Data::PreCreatureSpawn(PreCreatureSpawnEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                position: proto_vec3(data.position),
                entity_type: data.entity_type.clone(),
                spawn_reason: data.spawn_reason.clone(),
                spawner_pos: data.spawner_pos.as_ref().map(proto_block_position),
                player_uuid: data.player.as_ref().and_then(wit_player_proto_uuid),
                abort: data.abort,
            });
            if let Some(resp) = dispatch_event(proto_data, data.player.as_ref()) {
                data.cancelled = resp.cancelled;
                if let Some(Data::PreCreatureSpawn(ev)) = resp.data.and_then(|d| d.data) {
                    data.abort = ev.abort;
                }
            }
            if blocking {
                let _ = event.set_pre_creature_spawn(data);
            }
        }
        WitEventType::PlayerJoin => {
            let Ok(mut data) = event.get_player_join() else {
                return;
            };
            let proto_data = Data::PlayerJoin(PlayerJoinEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                join_message: data.join_message.to_json(),
                entity_id: data.player.as_entity().get_id() as i32,
                clear_join_message: data.cancelled,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(ev_data) = resp.data.and_then(|d| d.data) {
                    if let Data::PlayerJoin(ev) = ev_data {
                        if ev.clear_join_message {
                            data.cancelled = true;
                        } else if !ev.join_message.is_empty() {
                            data.join_message = wit_text_from_proto(&ev.join_message);
                        }
                    }
                }
            }
            if blocking {
                let _ = event.set_player_join(data);
            }
        }
        WitEventType::PlayerLeave => {
            let Ok(mut data) = event.get_player_leave() else {
                return;
            };
            let proto_data = Data::PlayerLeave(PlayerLeaveEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                leave_message: data.leave_message.to_json(),
                clear_leave_message: data.cancelled,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(ev_data) = resp.data.and_then(|d| d.data) {
                    if let Data::PlayerLeave(ev) = ev_data {
                        if ev.clear_leave_message {
                            data.cancelled = true;
                        } else if !ev.leave_message.is_empty() {
                            data.leave_message = wit_text_from_proto(&ev.leave_message);
                        }
                    }
                }
            }
            if blocking {
                let _ = event.set_player_leave(data);
            }
        }
        WitEventType::PlayerLogin => {
            let Ok(mut data) = event.get_player_login() else {
                return;
            };
            let proto_data = {
                let ip_address = data.player.get_ip();
                let hostname = data
                    .player
                    .as_java()
                    .map_or_else(|| "localhost".to_string(), |java| java.get_server_address());
                let hostname = format!("{hostname}:{}", server.get_port());
                Data::PlayerLogin(PlayerLoginEvent {
                    player_uuid: wit_player_proto_uuid(&data.player),
                    kick_message: data.kick_message.to_json(),
                    ip_address,
                    hostname,
                })
            };
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(ev_data) = resp.data.and_then(|d| d.data) {
                    if let Data::PlayerLogin(ev) = ev_data
                        && !ev.kick_message.is_empty()
                    {
                        data.kick_message = wit_text_from_proto(&ev.kick_message);
                    }
                }
            }
            if blocking {
                let _ = event.set_player_login(data);
            }
        }
        WitEventType::PlayerChat => {
            let Ok(mut data) = event.get_player_chat() else {
                return;
            };
            if data.cancelled {
                return;
            }
            let proto_data = Data::PlayerChat(PlayerChatEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                message: data.message.clone(),
                recipients_uuids: data
                    .recipients
                    .iter()
                    .map(|p| Uuid {
                        value: from_wit_uuid(p.get_id()).to_string(),
                    })
                    .collect(),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_player_chat(data);
            }
        }
        WitEventType::PlayerPermissionCheck => {
            let Ok(mut data) = event.get_player_permission_check() else {
                return;
            };
            let proto_data = Data::PlayerPermissionCheck(PlayerPermissionCheckEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                permission: data.permission.clone(),
                result: data.permission_result,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                if let Some(ev_data) = resp.data.and_then(|d| d.data) {
                    if let Data::PlayerPermissionCheck(ev) = ev_data {
                        data.permission_result = ev.result;
                    }
                }
            }
            if blocking {
                let _ = event.set_player_permission_check(data);
            }
        }
        WitEventType::PlayerMove => {
            let Ok(mut data) = event.get_player_move() else {
                return;
            };
            let proto_data = {
                let yaw = data.player.get_yaw();
                let pitch = data.player.get_pitch();
                Data::PlayerMove(PlayerMoveEvent {
                    player_uuid: wit_player_proto_uuid(&data.player),
                    from_x: data.from_position.0,
                    from_y: data.from_position.1,
                    from_z: data.from_position.2,
                    to_x: data.to_position.0,
                    to_y: data.to_position.1,
                    to_z: data.to_position.2,
                    from_yaw: yaw,
                    from_pitch: pitch,
                    to_yaw: yaw,
                    to_pitch: pitch,
                })
            };
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(ev_data) = resp.data.and_then(|d| d.data) {
                    if let Data::PlayerMove(ev) = ev_data {
                        let to = (ev.to_x, ev.to_y, ev.to_z);
                        if to != data.to_position && !data.cancelled {
                            let finite = to.0.is_finite() && to.1.is_finite() && to.2.is_finite();
                            let teleported = finite && to != data.from_position && {
                                let yaw = data.player.get_yaw();
                                let pitch = data.player.get_pitch();
                                let world = data.player.get_world();
                                data.player.teleport(to, Some(yaw), Some(pitch), world);
                                data.player.get_position() == to
                            };
                            if !teleported {
                                data.cancelled = true;
                            }
                        }
                        data.to_position = to;
                    }
                }
            }
            if blocking {
                let _ = event.set_player_move(data);
            }
        }
        WitEventType::PlayerJump => {
            let Ok(mut data) = event.get_player_jump() else {
                return;
            };
            let proto_data = Data::PlayerJump(PlayerJumpEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                from_x: data.from_position.0,
                from_y: data.from_position.1,
                from_z: data.from_position.2,
                from_yaw: data.from_yaw,
                from_pitch: data.from_pitch,
                to_x: data.to_position.0,
                to_y: data.to_position.1,
                to_z: data.to_position.2,
                to_yaw: data.to_yaw,
                to_pitch: data.to_pitch,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                // Paper `setFrom`: where a cancelled jump sends the player.
                if let Some(Data::PlayerJump(ev)) = resp.data.and_then(|d| d.data) {
                    let from = (ev.from_x, ev.from_y, ev.from_z);
                    if from.0.is_finite() && from.1.is_finite() && from.2.is_finite() {
                        data.from_position = from;
                        data.from_yaw = ev.from_yaw;
                        data.from_pitch = ev.from_pitch;
                    }
                }
            }
            if blocking {
                let _ = event.set_player_jump(data);
            }
        }
        WitEventType::PlayerTeleport => {
            let Ok(mut data) = event.get_player_teleport() else {
                return;
            };
            let proto_data = {
                Data::PlayerTeleport(PlayerTeleportEvent {
                    player_uuid: wit_player_proto_uuid(&data.player),
                    from_x: data.from_position.0,
                    from_y: data.from_position.1,
                    from_z: data.from_position.2,
                    to_x: data.to_position.0,
                    to_y: data.to_position.1,
                    to_z: data.to_position.2,
                    from_yaw: data.player.get_yaw(),
                    from_pitch: data.player.get_pitch(),
                    to_yaw: data.yaw,
                    to_pitch: data.pitch,
                    from_world_uuid: wit_world_proto_uuid(&data.player.get_world()),
                    to_world_uuid: wit_world_proto_uuid(&data.to_world),
                    end_gateway: data.end_gateway.as_ref().map(proto_block_position),
                    cause: match data.cause {
                        WitTeleportCause::EnderPearl => "ENDER_PEARL",
                        WitTeleportCause::Command => "COMMAND",
                        WitTeleportCause::Plugin => "PLUGIN",
                        WitTeleportCause::NetherPortal => "NETHER_PORTAL",
                        WitTeleportCause::EndPortal => "END_PORTAL",
                        WitTeleportCause::Spectate => "SPECTATE",
                        WitTeleportCause::EndGateway => "END_GATEWAY",
                        WitTeleportCause::ConsumableEffect => "CONSUMABLE_EFFECT",
                        WitTeleportCause::Dismount => "DISMOUNT",
                        WitTeleportCause::Unknown => "UNKNOWN",
                    }
                    .to_string(),
                })
            };
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(ev_data) = resp.data.and_then(|d| d.data) {
                    if let Data::PlayerTeleport(ev) = ev_data {
                        data.to_position = (ev.to_x, ev.to_y, ev.to_z);
                        data.yaw = ev.to_yaw;
                        data.pitch = ev.to_pitch;
                        if let Some(world) = ev
                            .to_world_uuid
                            .and_then(|uuid| uuid::Uuid::parse_str(&uuid.value).ok())
                            .and_then(find_world_exact)
                        {
                            data.to_world = world;
                        }
                    }
                }
            }
            if blocking {
                let _ = event.set_player_teleport(data);
            }
        }
        WitEventType::PlayerChangeWorld => {
            let Ok(mut data) = event.get_player_change_world() else {
                return;
            };
            let proto_data = Data::PlayerChangeWorld(PlayerChangeWorldEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                previous_world_uuid: wit_world_proto_uuid(&data.previous_world),
                new_world_uuid: wit_world_proto_uuid(&data.new_world),
                pos_x: data.position.0,
                pos_y: data.position.1,
                pos_z: data.position.2,
                yaw: data.yaw,
                pitch: data.pitch,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(ev_data) = resp.data.and_then(|d| d.data) {
                    if let Data::PlayerChangeWorld(ev) = ev_data {
                        data.position = (ev.pos_x, ev.pos_y, ev.pos_z);
                        data.yaw = ev.yaw;
                        data.pitch = ev.pitch;
                    }
                }
            }
            if blocking {
                let _ = event.set_player_change_world(data);
            }
        }
        WitEventType::PlayerRespawn => {
            let Ok(mut data) = event.get_player_respawn() else {
                return;
            };
            let proto_data = Data::PlayerRespawn(PlayerRespawnEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                previous_world_uuid: wit_world_proto_uuid(&data.previous_world),
                respawned_world_uuid: wit_world_proto_uuid(&data.respawned_world),
                pos_x: data.position.0,
                pos_y: data.position.1,
                pos_z: data.position.2,
                yaw: data.yaw,
                pitch: data.pitch,
                alive: data.alive,
                bed_spawn: data.bed_spawn,
                anchor_spawn: data.anchor_spawn,
                missing_respawn_block: data.missing_respawn_block,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                if let Some(ev_data) = resp.data.and_then(|d| d.data) {
                    if let Data::PlayerRespawn(ev) = ev_data {
                        data.position = (ev.pos_x, ev.pos_y, ev.pos_z);
                        data.yaw = ev.yaw;
                        data.pitch = ev.pitch;
                        if let Some(world) = ev
                            .respawned_world_uuid
                            .and_then(|uuid| uuid::Uuid::parse_str(&uuid.value).ok())
                            .and_then(find_world_exact)
                        {
                            data.respawned_world = world;
                        }
                    }
                }
            }
            if blocking {
                let _ = event.set_player_respawn(data);
            }
        }
        WitEventType::PlayerExpChange => {
            let Ok(mut data) = event.get_player_exp_change() else {
                return;
            };
            let proto_data = Data::PlayerExpChange(PlayerExpChangeEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                orb_id: data.orb_id,
                amount: data.amount,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                if let Some(Data::PlayerExpChange(ev)) = resp.data.and_then(|d| d.data) {
                    data.amount = ev.amount;
                }
            }
            if blocking {
                let _ = event.set_player_exp_change(data);
            }
        }
        WitEventType::PlayerItemHeld => {
            let Ok(mut data) = event.get_player_item_held() else {
                return;
            };
            let proto_data = Data::PlayerItemHeld(PlayerItemHeldEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                previous_slot: u32::from(data.previous_slot),
                new_slot: u32::from(data.new_slot),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_player_item_held(data);
            }
        }
        WitEventType::PlayerChangedMainHand => {
            let Ok(data) = event.get_player_changed_main_hand() else {
                return;
            };
            let proto_data = Data::PlayerChangedMainHand(PlayerChangedMainHandEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                main_hand: variant_name(&data.main_hand).to_uppercase(),
            });
            let _ = dispatch_event(proto_data, Some(&data.player));
        }
        WitEventType::PlayerGamemodeChange => {
            let Ok(mut data) = event.get_player_gamemode_change() else {
                return;
            };
            let proto_data = Data::PlayerGamemodeChange(PlayerGamemodeChangeEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                previous_gamemode: variant_name(&data.previous_gamemode),
                new_gamemode: variant_name(&data.new_gamemode),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_player_gamemode_change(data);
            }
        }
        WitEventType::PlayerCustomPayload => {
            let Ok(data) = event.get_player_custom_payload() else {
                return;
            };
            let proto_data = Data::PlayerCustomPayload(PlayerCustomPayloadEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                channel: data.channel.clone(),
                data: data.data.to_vec(),
            });
            let _ = dispatch_event(proto_data, Some(&data.player));
        }
        WitEventType::PlayerFish => {
            let Ok(mut data) = event.get_player_fish() else {
                return;
            };
            let proto_data = Data::PlayerFish(PlayerFishEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                caught_uuid: data.caught_uuid.and_then(|u| proto_uuid(from_wit_uuid(u))),
                caught_type: data.caught_type.clone(),
                hook_uuid: proto_uuid(from_wit_uuid(data.hook_uuid)),
                state: match data.state {
                    wit_event::PlayerFishState::Fishing => "FISHING",
                    wit_event::PlayerFishState::CaughtFish => "CAUGHT_FISH",
                    wit_event::PlayerFishState::CaughtEntity => "CAUGHT_ENTITY",
                    wit_event::PlayerFishState::InGround => "IN_GROUND",
                    wit_event::PlayerFishState::FailedAttempt => "FAILED_ATTEMPT",
                    wit_event::PlayerFishState::ReelIn => "REEL_IN",
                    wit_event::PlayerFishState::Bite => "BITE",
                    wit_event::PlayerFishState::Lured => "LURED",
                }
                .to_string(),
                hand: format!("{:?}", data.hand),
                exp_to_drop: data.exp_to_drop,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(Data::PlayerFish(ev)) = resp.data.and_then(|d| d.data) {
                    data.exp_to_drop = ev.exp_to_drop;
                }
            }
            if blocking {
                let _ = event.set_player_fish(data);
            }
        }
        WitEventType::PlayerEggThrow => {
            let Ok(mut data) = event.get_player_egg_throw() else {
                return;
            };
            let proto_data = Data::PlayerEggThrow(PlayerEggThrowEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                egg_uuid: proto_uuid(from_wit_uuid(data.egg_uuid)),
                hatching: data.hatching,
                num_hatches: u32::from(data.num_hatches),
                hatching_type: data.hatching_type.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(Data::PlayerEggThrow(ev)) = resp.data.and_then(|d| d.data) {
                    data.hatching = ev.hatching;
                    data.num_hatches = ev.num_hatches as u8;
                    data.hatching_type = ev.hatching_type;
                }
            }
            if blocking {
                let _ = event.set_player_egg_throw(data);
            }
        }
        WitEventType::PlayerInteractUnknownEntity => {
            let Ok(mut data) = event.get_player_interact_unknown_entity() else {
                return;
            };
            let proto_data = Data::PlayerInteractUnknownEntity(PlayerInteractUnknownEntityEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                entity_id: data.entity_id,
                action: format!("{:?}", data.action),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_player_interact_unknown_entity(data);
            }
        }
        WitEventType::PlayerInteractEntity => {
            let Ok(mut data) = event.get_player_interact_entity() else {
                return;
            };
            let proto_data = Data::PlayerInteractEntity(PlayerInteractEntityEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                target_uuid: resolve_entity_uuid_in_world(&data.player.get_world(), data.entity_id),
                action: format!("{:?}", data.action),
                target_position_x: 0.0,
                target_position_y: 0.0,
                target_position_z: 0.0,
                sneaking: data.sneaking,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_player_interact_entity(data);
            }
        }
        WitEventType::PlayerInteract => {
            let Ok(mut data) = event.get_player_interact() else {
                return;
            };
            let proto_data = Data::PlayerInteract(PlayerInteractEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                action: match data.action {
                    wit_event::InteractAction::LeftClickBlock => "LEFT_CLICK_BLOCK",
                    wit_event::InteractAction::LeftClickAir => "LEFT_CLICK_AIR",
                    wit_event::InteractAction::RightClickAir => "RIGHT_CLICK_AIR",
                    wit_event::InteractAction::RightClickBlock => "RIGHT_CLICK_BLOCK",
                    wit_event::InteractAction::Physical => "PHYSICAL",
                }
                .to_string(),
                clicked_pos_x: data.clicked_pos.map_or(0, |p| p.x),
                clicked_pos_y: data.clicked_pos.map_or(0, |p| p.y),
                clicked_pos_z: data.clicked_pos.map_or(0, |p| p.z),
                block: data.block.clone(),
                face: face_name(data.face),
                off_hand: matches!(data.hand, WitHand::Left),
                item_cancelled: data.item_cancelled.unwrap_or(data.cancelled),
                item_replaced: false,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(Data::PlayerInteract(ev)) = resp.data.and_then(|d| d.data) {
                    data.item_cancelled = Some(ev.item_cancelled);
                    data.item_replaced = ev.item_replaced;
                }
            }
            if blocking {
                let _ = event.set_player_interact(data);
            }
        }
        WitEventType::PlayerToggleSneak => {
            let Ok(mut data) = event.get_player_toggle_sneak() else {
                return;
            };
            let proto_data = Data::PlayerToggleSneak(PlayerToggleSneakEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                is_sneaking: data.is_sneaking,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_player_toggle_sneak(data);
            }
        }
        WitEventType::PlayerToggleFlight => {
            let Ok(mut data) = event.get_player_toggle_flight() else {
                return;
            };
            let proto_data = Data::PlayerToggleFlight(PlayerToggleFlightEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                is_flying: data.is_flying,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_player_toggle_flight(data);
            }
        }
        WitEventType::PlayerToggleSprint => {
            let Ok(mut data) = event.get_player_toggle_sprint() else {
                return;
            };
            let proto_data = Data::PlayerToggleSprint(PlayerToggleSprintEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                is_sprinting: data.is_sprinting,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_player_toggle_sprint(data);
            }
        }
        WitEventType::InventoryClick => {
            let Ok(mut data) = event.get_inventory_click() else {
                return;
            };
            let proto_data = Data::InventoryClick(InventoryClickEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                click_type: variant_name(&data.click_type),
                slot: i32::from(data.slot),
                raw_slot: i32::from(data.raw_slot),
                clicked_item_name: data
                    .clicked_item
                    .as_ref()
                    .map(|i| i.get_registry_key())
                    .unwrap_or_default(),
                clicked_item_count: data
                    .clicked_item
                    .as_ref()
                    .map(|i| i32::from(i.get_count()))
                    .unwrap_or(0),
                cursor_name: data
                    .cursor
                    .as_ref()
                    .map(|i| i.get_registry_key())
                    .unwrap_or_default(),
                cursor_count: data
                    .cursor
                    .as_ref()
                    .map(|i| i32::from(i.get_count()))
                    .unwrap_or(0),
                hotbar_button: data.hotbar_button,
                window_id: data.window_id,
                plugin_window: data.plugin_window,
                mode: u32::from(data.mode),
                button: i32::from(data.button),
                clicked_item: Some(wit_item_to_proto(data.clicked_item.as_ref())),
                cursor_item: Some(wit_item_to_proto(data.cursor.as_ref())),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_inventory_click(data);
            }
        }
        WitEventType::InventoryClose => {
            let Ok(data) = event.get_inventory_close() else {
                return;
            };
            let proto_data = Data::InventoryClose(InventoryCloseEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                reason: close_reason_name(data.reason).to_owned(),
            });
            let _ = dispatch_event(proto_data, Some(&data.player));
        }
        WitEventType::BlockRedstone => {
            let Ok(mut data) = event.get_block_redstone() else {
                return;
            };
            let proto_data = Data::BlockRedstone(BlockRedstoneEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                block_state_id: i32::from(data.state_id),
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                old_current: data.old_current,
                new_current: data.new_current,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(ev_data) = resp.data.and_then(|d| d.data) {
                    if let Data::BlockRedstone(ev) = ev_data {
                        data.new_current = ev.new_current;
                    }
                }
            }
            if blocking {
                let _ = event.set_block_redstone(data);
            }
        }
        WitEventType::BlockBreak => {
            let Ok(mut data) = event.get_block_break() else {
                return;
            };
            // Bukkit's event is only about players.
            if data.player.is_none() {
                return;
            }
            let proto_data = Data::BlockBreak(BlockBreakEvent {
                player_uuid: data.player.as_ref().and_then(wit_player_proto_uuid),
                block: data.block.clone(),
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                exp: data.exp,
                drop: data.should_drop,
            });
            if let Some(resp) = dispatch_event(proto_data, data.player.as_ref()) {
                data.cancelled = resp.cancelled;
                if let Some(ev_data) = resp.data.and_then(|d| d.data) {
                    if let Data::BlockBreak(ev) = ev_data {
                        data.exp = ev.exp;
                        data.should_drop = ev.drop;
                    }
                }
            }
            if blocking {
                let _ = event.set_block_break(data);
            }
        }
        WitEventType::BlockBurn => {
            let Ok(mut data) = event.get_block_burn() else {
                return;
            };
            let proto_data = Data::BlockBurn(BlockBurnEvent {
                igniting_block: data.igniting_block.clone(),
                block: data.block.clone(),
                world_uuid: wit_world_proto_uuid(&data.target_world),
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                igniting_pos: Some(proto_block_position(&data.igniting_pos)),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_block_burn(data);
            }
        }
        WitEventType::BlockCanBuild => {
            let Ok(mut data) = event.get_block_can_build() else {
                return;
            };
            let proto_data = Data::BlockCanBuild(BlockCanBuildEvent {
                block_to_build: data.block_to_build.clone(),
                buildable: data.buildable,
                player_uuid: wit_player_proto_uuid(&data.player),
                block: data.block.clone(),
                position: Some(proto_block_position(&data.block_pos)),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(ev_data) = resp.data.and_then(|d| d.data) {
                    if let Data::BlockCanBuild(ev) = ev_data {
                        data.buildable = ev.buildable;
                    }
                }
            }
            if blocking {
                let _ = event.set_block_can_build(data);
            }
        }
        WitEventType::BlockGrow => {
            let Ok(mut data) = event.get_block_grow() else {
                return;
            };
            let proto_data = Data::BlockGrow(BlockGrowEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                old_block: data.old_block.clone(),
                old_state_id: i32::from(data.old_state_id),
                new_block: data.new_block.clone(),
                new_state_id: i32::from(data.new_state_id),
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                new_state: format_block_state_id(data.new_state_id),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                data.new_state_id = chosen_state(resp, data.new_state_id);
            }
            if blocking {
                let _ = event.set_block_grow(data);
            }
        }
        WitEventType::BlockPlace => {
            let Ok(mut data) = event.get_block_place() else {
                return;
            };
            let proto_data = Data::BlockPlace(BlockPlaceEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                block_placed: data.block_placed.clone(),
                block_placed_against: data.block_placed_against.clone(),
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                can_build: data.can_build,
                placed_state: format_block_state_id(data.placed_state_id),
                against_position: Some(proto_block_position(&data.against_pos)),
                off_hand: matches!(data.hand, WitHand::Left),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(ev_data) = resp.data.and_then(|d| d.data) {
                    if let Data::BlockPlace(ev) = ev_data {
                        data.can_build = ev.can_build;
                        if !ev.placed_state.is_empty() {
                            data.placed_state_id = parse_block_state_id(&ev.placed_state);
                        }
                    }
                }
            }
            if blocking {
                let _ = event.set_block_place(data);
            }
        }
        WitEventType::DialogClickAction => {
            let Ok(mut data) = event.get_dialog_click_action() else {
                return;
            };
            let proto_data = Data::DialogClickAction(DialogClickActionEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                id: data.id.clone(),
                payload: data.payload.clone().unwrap_or_default(),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_dialog_click_action(data);
            }
        }
        WitEventType::DialogShow => {
            let Ok(mut data) = event.get_dialog_show() else {
                return;
            };
            let proto_data = Data::DialogShow(DialogShowEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_dialog_show(data);
            }
        }
        WitEventType::DialogClear => {
            let Ok(mut data) = event.get_dialog_clear() else {
                return;
            };
            let proto_data = Data::DialogClear(DialogClearEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_dialog_clear(data);
            }
        }
        WitEventType::BedrockFormResponse => {
            let Ok(data) = event.get_bedrock_form_response() else {
                return;
            };
            let proto_data = Data::BedrockFormResponse(BedrockFormResponseEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                form_id: data.form_id,
                response_data: data.response_data.clone().unwrap_or_default(),
            });
            let _ = dispatch_event(proto_data, Some(&data.player));
        }
        WitEventType::ServerCommand => {
            let Ok(mut data) = event.get_server_command() else {
                return;
            };
            let proto_data = Data::ServerCommand(ServerCommandEvent {
                command: data.command.clone(),
                command_block: data.command_block.as_ref().map(proto_command_block),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(ev_data) = resp.data.and_then(|d| d.data) {
                    if let Data::ServerCommand(ev) = ev_data
                        && !ev.command.is_empty()
                    {
                        data.command = ev.command;
                    }
                }
            }
            if blocking {
                let _ = event.set_server_command(data);
            }
        }
        WitEventType::ServerListPing => {
            let Ok(mut data) = event.get_server_list_ping() else {
                return;
            };
            let proto_data = Data::ServerListPing(ServerListPingEvent {
                motd: data.motd.to_json(),
                max_players: data.max_players,
                num_players: data.num_players,
                favicon: data.favicon.clone().unwrap_or_default(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                if let Some(ev_data) = resp.data.and_then(|d| d.data) {
                    if let Data::ServerListPing(ev) = ev_data {
                        if !ev.motd.is_empty() {
                            data.motd = wit_text_from_proto(&ev.motd);
                        }
                        data.max_players = ev.max_players;
                        data.num_players = ev.num_players;
                    }
                }
            }
            if blocking {
                let _ = event.set_server_list_ping(data);
            }
        }
        WitEventType::ServerLoad => {
            let Ok(data) = event.get_server_load() else {
                return;
            };
            let proto_data = Data::ServerLoad(ServerLoadEvent {
                load_type: format!("{:?}", data.load_type),
            });
            let _ = dispatch_event(proto_data, None);
        }
        WitEventType::SpawnChange => {
            let Ok(data) = event.get_spawn_change() else {
                return;
            };
            let proto_data = Data::SpawnChange(SpawnChangeEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                previous_position_x: data.previous_position.x,
                previous_position_y: data.previous_position.y,
                previous_position_z: data.previous_position.z,
                previous_yaw: data.previous_yaw,
                previous_pitch: data.previous_pitch,
                new_position_x: data.new_position.x,
                new_position_y: data.new_position.y,
                new_position_z: data.new_position.z,
                new_yaw: data.new_yaw,
                new_pitch: data.new_pitch,
            });
            let _ = dispatch_event(proto_data, None);
        }
        WitEventType::ServerBroadcast => {
            let Ok(mut data) = event.get_server_broadcast() else {
                return;
            };
            let proto_data = Data::ServerBroadcast(ServerBroadcastEvent {
                message: data.message.to_json(),
                sender: data.sender.to_json(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(ev_data) = resp.data.and_then(|d| d.data) {
                    if let Data::ServerBroadcast(ev) = ev_data {
                        if !ev.message.is_empty() {
                            data.message = wit_text_from_proto(&ev.message);
                        }
                    }
                }
            }
            if blocking {
                let _ = event.set_server_broadcast(data);
            }
        }
        WitEventType::ServerTickStart => {
            if let Ok(data) = event.get_server_tick_start() {
                crate::java::jvm::worker::dispatch_server_tick_direct(data.tick);
            }
        }
        WitEventType::ServerTickEnd => {
            let Ok(data) = event.get_server_tick_end() else {
                return;
            };
            let proto_data = Data::ServerTickEnd(ServerTickEndEvent {
                tick: data.tick,
                duration_nanos: data.duration_nanos,
            });
            let _ = dispatch_event(proto_data, None);
        }
        WitEventType::TabComplete => {
            let Ok(mut data) = event.get_tab_complete() else {
                return;
            };
            let proto_data = Data::TabComplete(TabCompleteEvent {
                buffer: data.buffer.clone(),
                completions: data.completions.clone(),
                player_uuid: None,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(ev_data) = resp.data.and_then(|d| d.data) {
                    if let Data::TabComplete(ev) = ev_data {
                        data.completions = ev.completions;
                    }
                }
            }
            if blocking {
                let _ = event.set_tab_complete(&data);
            }
        }
        WitEventType::PluginEnable => {
            let Ok(mut data) = event.get_plugin_enable() else {
                return;
            };
            let proto_data = Data::PluginEnable(PluginEnableEvent {
                plugin_name: data.plugin_name.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_plugin_enable(&data);
            }
        }
        WitEventType::PluginDisable => {
            let Ok(mut data) = event.get_plugin_disable() else {
                return;
            };
            let proto_data = Data::PluginDisable(PluginDisableEvent {
                plugin_name: data.plugin_name.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_plugin_disable(&data);
            }
        }
        WitEventType::ServiceRegister => {
            let Ok(mut data) = event.get_service_register() else {
                return;
            };
            let proto_data = Data::ServiceRegister(ServiceRegisterEvent {
                service_name: data.service_name.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_service_register(&data);
            }
        }
        WitEventType::ServiceUnregister => {
            let Ok(mut data) = event.get_service_unregister() else {
                return;
            };
            let proto_data = Data::ServiceUnregister(ServiceUnregisterEvent {
                service_name: data.service_name.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_service_unregister(&data);
            }
        }
        WitEventType::PacketReceived => {
            if !PACKET_INTERCEPTION_ENABLED.load(Ordering::Relaxed) {
                return;
            }
            let Ok(mut data) = event.get_packet_received() else {
                return;
            };
            {
                let meta = PlayerMeta::from_wit(&data.player);
                let _guard = EventPlayerGuard::enter(meta.uuid, &data.player);
                if !crate::java::jvm::worker::dispatch_packet_direct(
                    &meta,
                    data.packet_id,
                    &data.raw_payload,
                    false,
                ) {
                    let proto_data = Data::PacketReceived(PacketReceivedEvent {
                        player_uuid: proto_uuid(meta.uuid),
                        packet_id: data.packet_id,
                        payload: data.raw_payload.clone(),
                    });
                    if let Some(resp) = dispatch_event_with_meta(proto_data, Some(meta)) {
                        data.cancelled = resp.cancelled;
                    }
                }
            }
            if blocking && data.cancelled {
                let _ = event.set_packet_received(data);
            }
        }
        WitEventType::PacketSent => {
            if !PACKET_INTERCEPTION_ENABLED.load(Ordering::Relaxed) {
                return;
            }
            let Ok(mut data) = event.get_packet_sent() else {
                return;
            };
            {
                let meta = PlayerMeta::from_wit(&data.player);
                let _guard = EventPlayerGuard::enter(meta.uuid, &data.player);
                if let Some(res) = crate::java::jvm::worker::dispatch_packet_direct_result(
                    &meta,
                    data.packet_id,
                    &data.raw_payload,
                    true,
                ) {
                    if res == 1 {
                        data.cancelled = true;
                    }
                } else {
                    let proto_data = Data::PacketSent(PacketSentEvent {
                        player_uuid: proto_uuid(meta.uuid),
                        packet_id: data.packet_id,
                        payload: data.raw_payload.clone(),
                    });
                    if let Some(resp) = dispatch_event_with_meta(proto_data, Some(meta)) {
                        data.cancelled = resp.cancelled;
                    }
                }
            }
            if blocking && data.cancelled {
                let _ = event.set_packet_sent(data);
            }
        }
        WitEventType::ChunkLoad => {
            let Ok(mut data) = event.get_chunk_load() else {
                return;
            };
            let proto_data = Data::ChunkLoad(ChunkLoad {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                chunk_x: data.chunk_x,
                chunk_z: data.chunk_z,
                is_new_chunk: data.is_new_chunk,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_chunk_load(data);
            }
        }
        WitEventType::ChunkSave => {
            let Ok(mut data) = event.get_chunk_save() else {
                return;
            };
            let proto_data = Data::ChunkSave(ChunkSave {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                chunk_x: data.chunk_x,
                chunk_z: data.chunk_z,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_chunk_save(data);
            }
        }
        WitEventType::ChunkSend => {
            let Ok(mut data) = event.get_chunk_send() else {
                return;
            };
            let proto_data = Data::ChunkSend(ChunkSend {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                chunk_x: data.chunk_x,
                chunk_z: data.chunk_z,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_chunk_send(data);
            }
        }
        WitEventType::EntityDamage => {
            let Ok(mut data) = event.get_entity_damage() else {
                return;
            };
            let proto_data = Data::EntityDamage(EntityDamageEvent {
                entity_id: data.entity_id,
                damage: data.damage,
                damage_type: crate::wit::damage_type_to_name(data.damage_type).to_string(),
                damager_id: data.damager_id,
                causing_entity_id: data.causing_entity_id,
                damager_pos: data.damager_pos.as_ref().map(proto_block_position),
                modifiers: Some(proto_damage_modifiers(&data.modifiers)),
                reductions: data.reductions.as_ref().map(proto_damage_reductions),
                known_cause: data
                    .known_cause
                    .map_or_else(String::new, |cause| damage_cause_name(cause).to_string()),
                critical: data.critical,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(ev_data) = resp.data.and_then(|d| d.data) {
                    if let Data::EntityDamage(ev) = ev_data {
                        data.damage = ev.damage;
                        if let Some(modifiers) = ev.modifiers {
                            data.modifiers = wit_damage_modifiers(&modifiers);
                        }
                    }
                }
            }
            if blocking {
                let _ = event.set_entity_damage(&data);
            }
        }
        WitEventType::EntityDeath => {
            let Ok(mut data) = event.get_entity_death() else {
                return;
            };
            let proto_data = Data::EntityDeath(EntityDeathEvent {
                entity_id: data.entity_id,
                dropped_exp: data.dropped_exp,
                details: Some(DeathDetails {
                    damage_type: crate::wit::damage_type_to_name(data.damage_type).to_string(),
                    damager_id: data.damager_id,
                    causing_entity_id: data.causing_entity_id,
                    killer_id: data.killer_id,
                    drops: proto_death_drops(&data.drops),
                    play_death_sound: data.play_death_sound,
                    revive_health: data.revive_health,
                }),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(ev_data) = resp.data.and_then(|d| d.data) {
                    if let Data::EntityDeath(ev) = ev_data {
                        data.dropped_exp = ev.dropped_exp;
                        if let Some(details) = ev.details {
                            data.drops = changed_death_drops(data.drops, &details.drops);
                            data.play_death_sound = details.play_death_sound;
                            data.revive_health = details.revive_health;
                        }
                    }
                }
            }
            if blocking {
                let _ = event.set_entity_death(data);
            }
        }
        WitEventType::PlayerDeath => {
            let Ok(mut data) = event.get_player_death() else {
                return;
            };
            let proto_data = Data::PlayerDeath(PlayerDeathEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                death_message: data.death_message.to_json(),
                dropped_exp: data.dropped_exp,
                keep_inventory: data.keep_inventory,
                clear_death_message: false,
                details: Some(DeathDetails {
                    damage_type: crate::wit::damage_type_to_name(data.damage_type).to_string(),
                    damager_id: data.damager_id,
                    causing_entity_id: data.causing_entity_id,
                    killer_id: data.killer_id,
                    drops: proto_death_drops(&data.drops),
                    play_death_sound: data.play_death_sound,
                    revive_health: data.revive_health,
                }),
                items_to_keep: proto_death_drops(&data.items_to_keep),
                death_screen_message: data
                    .death_screen_message
                    .as_ref()
                    .map(WitTextComponent::to_json),
                show_death_messages: data.show_death_messages,
                keep_level: data.keep_level,
                new_level: data.new_level,
                new_exp: data.new_exp,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(ev_data) = resp.data.and_then(|d| d.data) {
                    if let Data::PlayerDeath(ev) = ev_data {
                        data.dropped_exp = ev.dropped_exp;
                        data.keep_inventory = ev.keep_inventory;
                        if ev.clear_death_message {
                            data.death_message = WitTextComponent::text("");
                        } else if !ev.death_message.is_empty() {
                            data.death_message = wit_text_from_proto(&ev.death_message);
                        }
                        data.death_screen_message =
                            ev.death_screen_message.as_deref().map(wit_text_from_proto);
                        data.show_death_messages = ev.show_death_messages;
                        data.keep_level = ev.keep_level;
                        data.new_level = ev.new_level;
                        data.new_exp = ev.new_exp;
                        data.items_to_keep =
                            changed_death_drops(data.items_to_keep, &ev.items_to_keep);
                        if let Some(details) = ev.details {
                            data.drops = changed_death_drops(data.drops, &details.drops);
                            data.play_death_sound = details.play_death_sound;
                            data.revive_health = details.revive_health;
                        }
                    }
                }
            }
            if blocking {
                let _ = event.set_player_death(data);
            }
        }
        WitEventType::EntitySpawn => {
            let Ok(mut data) = event.get_entity_spawn() else {
                return;
            };
            let proto_data = Data::EntitySpawn(EntitySpawnEvent {
                entity_id: data.entity_id,
                entity_type: data.entity_type.clone(),
                position: proto_vec3(data.position),
                world_uuid: wit_world_proto_uuid(&data.target_world),
                spawn_reason: data.spawn_reason.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_entity_spawn(data);
            }
        }
        WitEventType::EntityCombust => {
            let Ok(mut data) = event.get_entity_combust() else {
                return;
            };
            let proto_data = Data::EntityCombust(EntityCombustEvent {
                entity_id: data.entity_id,
                duration_secs: data.duration_secs,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::EntityCombust(ev)) = resp.data.and_then(|d| d.data) {
                    data.duration_secs = ev.duration_secs;
                }
            }
            if blocking {
                let _ = event.set_entity_combust(data);
            }
        }
        WitEventType::EntityRegainHealth => {
            let Ok(mut data) = event.get_entity_regain_health() else {
                return;
            };
            let proto_data = Data::EntityRegainHealth(EntityRegainHealthEvent {
                entity_id: data.entity_id,
                amount: data.amount,
                reason: data.reason.clone(),
                is_fast_regen: data.is_fast_regen,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::EntityRegainHealth(ev)) = resp.data.and_then(|d| d.data) {
                    data.amount = ev.amount;
                }
            }
            if blocking {
                let _ = event.set_entity_regain_health(&data);
            }
        }
        WitEventType::EntityAirChange => {
            let Ok(mut data) = event.get_entity_air_change() else {
                return;
            };
            let proto_data = Data::EntityAirChange(EntityAirChangeEvent {
                entity_id: data.entity_id,
                amount: data.amount,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(ev_data) = resp.data.and_then(|d| d.data) {
                    if let Data::EntityAirChange(ev) = ev_data {
                        data.amount = ev.amount;
                    }
                }
            }
            if blocking {
                let _ = event.set_entity_air_change(data);
            }
        }
        WitEventType::EntityBreed => {
            let Ok(mut data) = event.get_entity_breed() else {
                return;
            };
            let proto_data = Data::EntityBreed(EntityBreedEvent {
                father_id: data.father_id,
                mother_id: data.mother_id,
                child_id: data.child_id,
                breeder_uuid: data.breeder.as_ref().and_then(wit_player_proto_uuid),
                bred_with: data
                    .bred_with
                    .as_ref()
                    .map(|item| wit_item_to_proto(Some(item))),
                experience: data.experience,
            });
            if let Some(resp) = dispatch_event(proto_data, data.breeder.as_ref()) {
                data.cancelled = resp.cancelled;
                if let Some(Data::EntityBreed(ev)) = resp.data.and_then(|d| d.data) {
                    data.experience = ev.experience;
                }
            }
            if blocking {
                let _ = event.set_entity_breed(data);
            }
        }
        WitEventType::EntityDismount => {
            let Ok(mut data) = event.get_entity_dismount() else {
                return;
            };
            let proto_data = Data::EntityDismount(EntityDismountEvent {
                entity_id: data.entity_id,
                dismounted_id: data.dismounted_id,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_entity_dismount(data);
            }
        }
        WitEventType::EntityDye => {
            let Ok(mut data) = event.get_entity_dye() else {
                return;
            };
            let proto_data = Data::EntityDye(EntityDyeEvent {
                entity_id: data.entity_id,
                color: data.color.clone(),
                player_uuid: data.player.as_ref().and_then(wit_player_proto_uuid),
            });
            if let Some(resp) = dispatch_event(proto_data, data.player.as_ref()) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_entity_dye(data);
            }
        }
        WitEventType::EntityEnterLoveMode => {
            let Ok(mut data) = event.get_entity_enter_love_mode() else {
                return;
            };
            let proto_data = Data::EntityEnterLoveMode(EntityEnterLoveModeEvent {
                entity_id: data.entity_id,
                human_entity_id: data.human_entity_id,
                ticks_in_love: data.ticks_in_love,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::EntityEnterLoveMode(ev)) = resp.data.and_then(|d| d.data) {
                    data.ticks_in_love = ev.ticks_in_love;
                }
            }
            if blocking {
                let _ = event.set_entity_enter_love_mode(data);
            }
        }
        WitEventType::EntityExplode => {
            let Ok(mut data) = event.get_entity_explode() else {
                return;
            };
            let proto_data = Data::EntityExplode(EntityExplodeEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                blocks: data.blocks.iter().map(proto_block_position).collect(),
                entity_id: data.entity_id,
                pos_x: data.position.0,
                pos_y: data.position.1,
                pos_z: data.position.2,
                yield_rate: data.yield_rate,
                triggers_blocks: data.triggers_blocks,
                drop_decay: data.drop_decay,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::EntityExplode(ev)) = resp.data.and_then(|d| d.data) {
                    data.blocks = ev.blocks.iter().map(wit_block_position).collect();
                    data.yield_rate = ev.yield_rate;
                }
            }
            if blocking {
                let _ = event.set_entity_explode(data);
            }
        }
        WitEventType::EntityMount => {
            let Ok(mut data) = event.get_entity_mount() else {
                return;
            };
            let proto_data = Data::EntityMount(EntityMountEvent {
                entity_id: data.entity_id,
                mount_id: data.mounted_id,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_entity_mount(data);
            }
        }
        WitEventType::EntityPickupItem => {
            let Ok(mut data) = event.get_entity_pickup_item() else {
                return;
            };
            let proto_data = Data::EntityPickupItem(EntityPickupItemEvent {
                entity_id: data.entity_id,
                item_name: data.item_name.clone(),
                count: u32::from(data.count),
                item_id: data.item_id,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_entity_pickup_item(&data);
            }
        }
        WitEventType::EntityPortal => {
            let Ok(mut data) = event.get_entity_portal() else {
                return;
            };
            let proto_data = Data::EntityPortal(EntityPortalEvent {
                entity_id: data.entity_id,
                portal_pos: Some(proto_block_position(&data.portal_pos)),
                portal_type: data.portal_type.clone(),
                to_world_uuid: wit_world_proto_uuid(&data.to_world),
                to_position: proto_vec3(data.to_position),
                yaw: data.yaw,
                pitch: data.pitch,
                search_radius: data.search_radius,
                can_create_portal: data.can_create_portal,
                creation_radius: data.creation_radius,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::EntityPortal(ev)) = resp.data.and_then(|d| d.data) {
                    data.to_world = ev
                        .to_world_uuid
                        .and_then(|uuid| uuid::Uuid::parse_str(&uuid.value).ok())
                        .and_then(find_world_exact)
                        .unwrap_or(data.to_world);
                    data.to_position = wit_vec3(ev.to_position.as_ref(), data.to_position);
                    data.yaw = ev.yaw;
                    data.pitch = ev.pitch;
                    data.search_radius = ev.search_radius;
                    data.can_create_portal = ev.can_create_portal;
                    data.creation_radius = ev.creation_radius;
                }
            }
            if blocking {
                let _ = event.set_entity_portal(data);
            }
        }
        WitEventType::EntityResurrect => {
            let Ok(mut data) = event.get_entity_resurrect() else {
                return;
            };
            let proto_data = Data::EntityResurrect(EntityResurrectEvent {
                entity_id: data.entity_id,
                hand: data.hand.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_entity_resurrect(&data);
            }
        }
        WitEventType::EntityShootBow => {
            let Ok(mut data) = event.get_entity_shoot_bow() else {
                return;
            };
            let proto_data = Data::EntityShootBow(Box::new(EntityShootBowEvent {
                entity_id: data.entity_id,
                weapon_name: data.weapon_name.clone(),
                force: data.force,
                weapon: Some(wit_item_to_proto(Some(&data.weapon))),
                consumable: Some(wit_item_to_proto(Some(&data.consumable))),
                projectile_id: data.projectile_id,
                off_hand: matches!(data.hand, WitHand::Left),
                spawn_projectile: data.spawn_projectile,
            }));
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::EntityShootBow(ev)) = resp.data.and_then(|d| d.data) {
                    data.spawn_projectile = ev.spawn_projectile;
                }
            }
            if blocking {
                let _ = event.set_entity_shoot_bow(data);
            }
        }
        WitEventType::EntityTame => {
            let Ok(mut data) = event.get_entity_tame() else {
                return;
            };
            let proto_data = Data::EntityTame(EntityTameEvent {
                entity_id: data.entity_id,
                owner_uuid: wit_player_proto_uuid(&data.owner),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.owner)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_entity_tame(data);
            }
        }
        WitEventType::EntityTarget => {
            let Ok(mut data) = event.get_entity_target() else {
                return;
            };
            let proto_data = Data::EntityTarget(EntityTargetEvent {
                entity_id: data.entity_id,
                target_id: data.target_id.unwrap_or(-1),
                reason: format!("{:?}", data.reason),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_entity_target(data);
            }
        }
        WitEventType::EntityTeleport => {
            let Ok(mut data) = event.get_entity_teleport() else {
                return;
            };
            let proto_data = Data::EntityTeleport(EntityTeleportEvent {
                entity_id: data.entity_id,
                from_position_x: data.from_position.0,
                from_position_y: data.from_position.1,
                from_position_z: data.from_position.2,
                to_position_x: data.to_position.0,
                to_position_y: data.to_position.1,
                to_position_z: data.to_position.2,
                end_gateway: data.end_gateway.as_ref().map(proto_block_position),
                to_yaw: data.to_rotation.map(|(yaw, _)| yaw),
                to_pitch: data.to_rotation.map(|(_, pitch)| pitch),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::EntityTeleport(ev)) = resp.data.and_then(|d| d.data) {
                    data.to_position = (ev.to_position_x, ev.to_position_y, ev.to_position_z);
                    if let (Some(yaw), Some(pitch)) = (ev.to_yaw, ev.to_pitch) {
                        data.to_rotation = Some((yaw, pitch));
                    }
                }
            }
            if blocking {
                let _ = event.set_entity_teleport(data);
            }
        }
        WitEventType::EntityToggleGlide => {
            let Ok(mut data) = event.get_entity_toggle_glide() else {
                return;
            };
            let proto_data = Data::EntityToggleGlide(EntityToggleGlideEvent {
                entity_id: data.entity_id,
                is_gliding: data.is_gliding,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_entity_toggle_glide(data);
            }
        }
        WitEventType::EntityTransform => {
            let Ok(mut data) = event.get_entity_transform() else {
                return;
            };
            let proto_data = Data::EntityTransform(EntityTransformEvent {
                entity_id: data.entity_id,
                new_entity_ids: data.new_entity_ids.clone(),
                transform_reason: data.transform_reason.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_entity_transform(&data);
            }
        }
        WitEventType::PlayerItemConsume => {
            let Ok(mut data) = event.get_player_item_consume() else {
                return;
            };
            let proto_data = Data::PlayerItemConsume(PlayerItemConsumeEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                item_name: data.item_name.clone(),
                off_hand: matches!(data.hand, WitHand::Left),
                other_item: None,
                replacement: None,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(Data::PlayerItemConsume(ev)) = resp.data.and_then(|d| d.data) {
                    data.other_item = ev.other_item.as_ref().map(proto_item_or_air);
                    data.replacement = ev.replacement.as_ref().map(proto_item_or_air);
                }
            }
            if blocking {
                let _ = event.set_player_item_consume(data);
            }
        }
        WitEventType::PlayerItemDamage => {
            let Ok(mut data) = event.get_player_item_damage() else {
                return;
            };
            let proto_data = Data::PlayerItemDamage(PlayerItemDamageEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                item_name: data.item_name.clone(),
                damage: data.damage,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(ev_data) = resp.data.and_then(|d| d.data) {
                    if let Data::PlayerItemDamage(ev) = ev_data {
                        data.damage = ev.damage;
                    }
                }
            }
            if blocking {
                let _ = event.set_player_item_damage(data);
            }
        }
        WitEventType::PlayerDropItem => {
            let Ok(mut data) = event.get_player_drop_item() else {
                return;
            };
            let proto_data = Data::PlayerDropItem(PlayerDropItemEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                item_name: data.item_name.clone(),
                count: u32::from(data.count),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_player_drop_item(data);
            }
        }
        WitEventType::PlayerBedEnter => {
            let Ok(mut data) = event.get_player_bed_enter() else {
                return;
            };
            let proto_data = Data::PlayerBedEnter(PlayerBedEnterEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                bed_pos: Some(proto_block_position(&data.bed_pos)),
                result: data.result.clone(),
                error_message: data.error_message.as_ref().map(|text| text.to_json()),
                denied: data.denied,
                can_sleep: data.can_sleep.clone(),
                can_set_spawn: data.can_set_spawn.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(Data::PlayerBedEnter(ev)) = resp.data.and_then(|d| d.data) {
                    data.denied = ev.denied;
                }
            }
            if blocking {
                let _ = event.set_player_bed_enter(data);
            }
        }
        WitEventType::PlayerBedLeave => {
            let Ok(mut data) = event.get_player_bed_leave() else {
                return;
            };
            let proto_data = Data::PlayerBedLeave(PlayerBedLeaveEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                bed_pos: Some(proto_block_position(&data.bed_pos)),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_player_bed_leave(data);
            }
        }
        WitEventType::PlayerBucketEmpty => {
            let Ok(mut data) = event.get_player_bucket_empty() else {
                return;
            };
            let proto_data = Data::PlayerBucketEmpty(PlayerBucketEmptyEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                bucket: data.bucket.clone(),
                clicked_position: Some(proto_block_position(&data.clicked_pos)),
                face: face_name(data.face),
                off_hand: matches!(data.hand, WitHand::Left),
                item_stack: Some(wit_item_to_proto(Some(&data.item_stack))),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(Data::PlayerBucketEmpty(ev)) = resp.data.and_then(|d| d.data)
                    && let Some(item) = &ev.item_stack
                {
                    data.item_stack = proto_item_or_air(item);
                }
            }
            if blocking {
                let _ = event.set_player_bucket_empty(data);
            }
        }
        WitEventType::PlayerBucketFill => {
            let Ok(mut data) = event.get_player_bucket_fill() else {
                return;
            };
            let proto_data = Data::PlayerBucketFill(PlayerBucketFillEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                bucket: data.bucket.clone(),
                face: face_name(data.face),
                off_hand: matches!(data.hand, WitHand::Left),
                item_stack: Some(wit_item_to_proto(Some(&data.item_stack))),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(Data::PlayerBucketFill(ev)) = resp.data.and_then(|d| d.data)
                    && let Some(item) = &ev.item_stack
                {
                    data.item_stack = proto_item_or_air(item);
                }
            }
            if blocking {
                let _ = event.set_player_bucket_fill(data);
            }
        }
        WitEventType::BlockDamage => {
            let Ok(mut data) = event.get_block_damage() else {
                return;
            };
            let proto_data = Data::BlockDamage(BlockDamageEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                block_pos: Some(proto_block_position(&data.block_pos)),
                face: face_name(data.face),
                item: Some(wit_item_to_proto(Some(&data.item))),
                insta_break: data.insta_break,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(Data::BlockDamage(ev)) = resp.data.and_then(|d| d.data) {
                    data.insta_break = ev.insta_break;
                }
            }
            if blocking {
                let _ = event.set_block_damage(data);
            }
        }
        WitEventType::BlockIgnite => {
            let Ok(mut data) = event.get_block_ignite() else {
                return;
            };
            let proto_data = Data::BlockIgnite(BlockIgniteEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                igniting_block: data.igniting_block.clone(),
                igniting_position: data.igniting_block_pos.as_ref().map(proto_block_position),
                cause: data.cause.clone(),
                entity_id: data.entity_id.unwrap_or_default(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_block_ignite(data);
            }
        }
        WitEventType::BlockFromTo => {
            let Ok(mut data) = event.get_block_from_to() else {
                return;
            };
            let proto_data = Data::BlockFromTo(BlockFromToEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                from_pos_x: data.from_pos.x,
                from_pos_y: data.from_pos.y,
                from_pos_z: data.from_pos.z,
                to_pos_x: data.to_pos.x,
                to_pos_y: data.to_pos.y,
                to_pos_z: data.to_pos.z,
                block: data.block.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_block_from_to(data);
            }
        }
        WitEventType::BlockForm => {
            let Ok(mut data) = event.get_block_form() else {
                return;
            };
            let proto_data = Data::BlockForm(BlockFormEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                block: data.block.clone(),
                new_state: format_block_state_id(data.new_state_id),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                data.new_state_id = chosen_state(resp, data.new_state_id);
            }
            if blocking {
                let _ = event.set_block_form(data);
            }
        }
        WitEventType::BlockFade => {
            let Ok(mut data) = event.get_block_fade() else {
                return;
            };
            let proto_data = Data::BlockFade(BlockFadeEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                block: data.block.clone(),
                new_state: format_block_state_id(data.new_state_id),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_block_fade(data);
            }
        }
        WitEventType::BlockDispense => {
            let Ok(mut data) = event.get_block_dispense() else {
                return;
            };
            let proto_data = Data::BlockDispense(BlockDispenseEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                item_name: data.item_name.clone(),
                item: Some(wit_item_to_proto(Some(&data.item))),
                velocity: Some(Vec3 {
                    x: data.velocity.0,
                    y: data.velocity.1,
                    z: data.velocity.2,
                }),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::BlockDispense(ev)) = resp.data.and_then(|d| d.data) {
                    data.item = wit_item_or_empty(ev.item.as_ref());
                    if let Some(velocity) = ev.velocity {
                        data.velocity = (velocity.x, velocity.y, velocity.z);
                    }
                }
            }
            if blocking {
                let _ = event.set_block_dispense(data);
            }
        }
        WitEventType::BlockExplode => {
            let Ok(mut data) = event.get_block_explode() else {
                return;
            };
            let proto_data = Data::BlockExplode(BlockExplodeEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                blocks: data.blocks.iter().map(proto_block_position).collect(),
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                yield_rate: data.yield_rate,
                triggers_blocks: data.triggers_blocks,
                drop_decay: data.drop_decay,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::BlockExplode(ev)) = resp.data.and_then(|d| d.data) {
                    data.blocks = ev.blocks.iter().map(wit_block_position).collect();
                    data.yield_rate = ev.yield_rate;
                }
            }
            if blocking {
                let _ = event.set_block_explode(data);
            }
        }
        WitEventType::BlockPhysics => {
            let Ok(mut data) = event.get_block_physics() else {
                return;
            };
            let proto_data = Data::BlockPhysics(BlockPhysicsEvent {
                world_uuid: proto_uuid(from_wit_uuid(data.world_id)),
                state: u32::from(data.state),
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                changed_pos_x: data.changed_pos.x,
                changed_pos_y: data.changed_pos.y,
                changed_pos_z: data.changed_pos.z,
            });
            if dispatch_event(proto_data, None).is_some_and(|resp| resp.cancelled) && blocking {
                data.cancelled = true;
                let _ = event.set_block_physics(data);
            }
        }
        WitEventType::BlockPistonExtend => {
            let Ok(mut data) = event.get_block_piston_extend() else {
                return;
            };
            let proto_data = Data::BlockPistonExtend(BlockPistonExtendEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                blocks: data.blocks.iter().map(proto_block_position).collect(),
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                direction: data.direction.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_block_piston_extend(data);
            }
        }
        WitEventType::BlockPistonRetract => {
            let Ok(mut data) = event.get_block_piston_retract() else {
                return;
            };
            let proto_data = Data::BlockPistonRetract(BlockPistonRetractEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                blocks: data.blocks.iter().map(proto_block_position).collect(),
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                direction: data.direction.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_block_piston_retract(data);
            }
        }
        WitEventType::NotePlay => {
            let Ok(mut data) = event.get_note_play() else {
                return;
            };
            let proto_data = Data::NotePlay(NotePlayEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                instrument: data.instrument.clone(),
                note: u32::from(data.note),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::NotePlay(ev)) = resp.data.and_then(|d| d.data) {
                    data.instrument = ev.instrument;
                    data.note = ev.note.try_into().unwrap_or(data.note);
                }
            }
            if blocking {
                let _ = event.set_note_play(data);
            }
        }
        WitEventType::SignChange => {
            let Ok(mut data) = event.get_sign_change() else {
                return;
            };
            let proto_data = Data::SignChange(SignChangeEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                lines: data.lines.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(ev_data) = resp.data.and_then(|d| d.data) {
                    if let Data::SignChange(ev) = ev_data
                        && !ev.lines.is_empty()
                    {
                        data.lines = ev.lines;
                    }
                }
            }
            if blocking {
                let _ = event.set_sign_change(data);
            }
        }
        WitEventType::SpongeAbsorb => {
            let Ok(mut data) = event.get_sponge_absorb() else {
                return;
            };
            let proto_data = Data::SpongeAbsorb(SpongeAbsorbEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                blocks: data.blocks.iter().map(proto_block_position).collect(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::SpongeAbsorb(ev)) = resp.data.and_then(|d| d.data) {
                    data.blocks = ev.blocks.iter().map(wit_block_position).collect();
                }
            }
            if blocking {
                let _ = event.set_sponge_absorb(data);
            }
        }
        WitEventType::TntPrime => {
            let Ok(mut data) = event.get_tnt_prime() else {
                return;
            };
            let proto_data = Data::TntPrime(TntPrimeEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                prime_reason: data.prime_reason.clone(),
                priming_entity_id: data.priming_entity_id.unwrap_or_default(),
                priming_block: data.priming_block_pos.as_ref().map(proto_block_position),
                legacy_paper_event: data.legacy_paper_event,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_tnt_prime(data);
            }
        }
        WitEventType::WeatherChange => {
            let Ok(mut data) = event.get_weather_change() else {
                return;
            };
            let proto_data = Data::WeatherChange(WeatherChangeEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                to_weather_state: data.to_weather_state,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_weather_change(data);
            }
        }
        WitEventType::ThunderChange => {
            let Ok(mut data) = event.get_thunder_change() else {
                return;
            };
            let proto_data = Data::ThunderChange(ThunderChangeEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                to_thunder_state: data.to_thunder_state,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_thunder_change(data);
            }
        }
        WitEventType::WorldLoad => {
            let Ok(data) = event.get_world_load() else {
                return;
            };
            let proto_data = Data::WorldLoad(WorldLoadEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
            });
            let _ = dispatch_event(proto_data, None);
        }
        WitEventType::WorldUnload => {
            let Ok(mut data) = event.get_world_unload() else {
                return;
            };
            let proto_data = Data::WorldUnload(WorldUnloadEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_world_unload(data);
            }
        }
        WitEventType::AsyncStructureGenerate => {
            let Ok(mut data) = event.get_async_structure_generate() else {
                return;
            };
            let cause = match data.cause {
                wit_event::StructureGenerateCause::Command => "COMMAND",
                wit_event::StructureGenerateCause::WorldGeneration => "WORLD_GENERATION",
                wit_event::StructureGenerateCause::Custom => "CUSTOM",
            };
            let proto_data = Data::AsyncStructureGenerate(AsyncStructureGenerateEvent {
                structure_name: data.structure.clone(),
                world_uuid: wit_world_proto_uuid(&data.target_world),
                is_async: data.is_async,
                cause: cause.to_string(),
                bounding_box: Some(structure_box(&data.min, &data.max)),
                chunk_x: data.chunk_x,
                chunk_z: data.chunk_z,
                transform_token: 0,
                transform_blocks: false,
                transform_entities: false,
            });
            // Not cancellable. With transformers Java keeps them under a token, and Pumpkin
            // sends the placement back as a StructureTransform event.
            if let Some(Data::AsyncStructureGenerate(answer)) =
                dispatch_event(proto_data, None).and_then(|resp| resp.data.and_then(|d| d.data))
                && answer.transform_token != 0
            {
                data.transform_token = answer.transform_token as u64;
                data.transform_blocks = answer.transform_blocks;
                data.transform_entities = answer.transform_entities;
                if blocking {
                    let _ = event.set_async_structure_generate(data);
                }
            }
        }
        WitEventType::StructureTransform => {
            let Ok(mut data) = event.get_structure_transform() else {
                return;
            };
            let region = data
                .region
                .iter()
                .flat_map(|state| state.to_le_bytes())
                .collect();
            let proto_data = Data::StructureTransform(StructureTransformEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                is_async: data.is_async,
                token: data.token as i64,
                structure_name: data.structure.clone(),
                chunk_x: data.chunk_x,
                chunk_z: data.chunk_z,
                min_y: data.min_y,
                region,
                blocks: data
                    .blocks
                    .iter()
                    .map(|block| StructureTransformBlock {
                        x: block.pos.x,
                        y: block.pos.y,
                        z: block.pos.z,
                        state: i32::from(block.state),
                        has_block_entity: block.block_entity.is_some(),
                        block_entity: block.block_entity.clone().unwrap_or_default(),
                    })
                    .collect(),
                entities: data
                    .entities
                    .iter()
                    .map(|entity| StructureTransformEntity {
                        nbt: entity.nbt.clone(),
                        allowed: entity.allowed,
                        blocks_before: entity.blocks_before,
                    })
                    .collect(),
            });
            let Some(Data::StructureTransform(answer)) =
                dispatch_event(proto_data, None).and_then(|resp| resp.data.and_then(|d| d.data))
            else {
                return;
            };
            // Entry by entry; an answer of another shape changes nothing.
            if answer.blocks.len() == data.blocks.len() {
                for (block, answer) in data.blocks.iter_mut().zip(answer.blocks) {
                    block.state = u16::try_from(answer.state).unwrap_or(block.state);
                    block.block_entity = answer.has_block_entity.then_some(answer.block_entity);
                }
            }
            if answer.entities.len() == data.entities.len() {
                for (entity, answer) in data.entities.iter_mut().zip(answer.entities) {
                    entity.allowed = answer.allowed;
                    if !answer.nbt.is_empty() {
                        entity.nbt = answer.nbt;
                    }
                }
            }
            if blocking {
                let _ = event.set_structure_transform(data);
            }
        }
        WitEventType::AsyncStructureSpawn => {
            let Ok(mut data) = event.get_async_structure_spawn() else {
                return;
            };
            let proto_data = Data::AsyncStructureSpawn(AsyncStructureSpawnEvent {
                structure_name: data.structure.clone(),
                world_uuid: wit_world_proto_uuid(&data.target_world),
                bounding_box: Some(structure_box(&data.min, &data.max)),
                chunk_x: data.chunk_x,
                chunk_z: data.chunk_z,
                cancelled: data.cancelled,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_async_structure_spawn(data);
            }
        }
        WitEventType::ChunkPopulate => {
            let Ok(mut data) = event.get_chunk_populate() else {
                return;
            };
            let proto_data = Data::ChunkPopulate(ChunkPopulateEvent {
                chunk_x: data.chunk_x,
                chunk_z: data.chunk_z,
                world_uuid: wit_world_proto_uuid(&data.target_world),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_chunk_populate(data);
            }
        }
        WitEventType::ChunkUnload => {
            let Ok(data) = event.get_chunk_unload() else {
                return;
            };
            let proto_data = Data::ChunkUnload(ChunkUnloadEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                chunk_x: data.chunk_x,
                chunk_z: data.chunk_z,
            });
            dispatch_event(proto_data, None);
        }
        WitEventType::EntitiesLoad => {
            let Ok(data) = event.get_entities_load() else {
                return;
            };
            let proto_data = Data::EntitiesLoad(EntitiesLoadEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                chunk_x: data.chunk_x,
                chunk_z: data.chunk_z,
                entity_ids: data.entity_ids.clone(),
            });
            dispatch_event(proto_data, None);
        }
        WitEventType::EntitiesUnload => {
            let Ok(data) = event.get_entities_unload() else {
                return;
            };
            let proto_data = Data::EntitiesUnload(EntitiesUnloadEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                chunk_x: data.chunk_x,
                chunk_z: data.chunk_z,
                entity_ids: data.entity_ids.clone(),
            });
            dispatch_event(proto_data, None);
        }
        WitEventType::GenericGame => {
            let Ok(mut data) = event.get_generic_game() else {
                return;
            };
            let proto_data = Data::GenericGame(GenericGameEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                event_key: data.event_id.clone(),
                pos_x: data.pos.0,
                pos_y: data.pos.1,
                pos_z: data.pos.2,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_generic_game(data);
            }
        }
        WitEventType::LootGenerate => {
            let Ok(mut data) = event.get_loot_generate() else {
                return;
            };
            let proto_data = Data::LootGenerate(LootGenerateEvent {
                loot_table: data.loot_table.clone(),
                world_uuid: data.target_world.as_ref().and_then(wit_world_proto_uuid),
                block: data.pos.as_ref().map(proto_block_position),
                entity_id: data.entity_id,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_loot_generate(data);
            }
        }
        WitEventType::PortalCreate => {
            let Ok(mut data) = event.get_portal_create() else {
                return;
            };
            let proto_data = Data::PortalCreate(PortalCreateEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                block_x: data.pos.x,
                block_y: data.pos.y,
                block_z: data.pos.z,
                portal_type: data.portal_type.clone(),
                reason: data.reason.clone(),
                entity_uuid: data
                    .entity_id
                    .and_then(|id| resolve_entity_uuid(server, id)),
                blocks: proto_block_changes(&data.blocks),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::PortalCreate(ev)) = resp.data.and_then(|d| d.data) {
                    data.blocks = wit_block_changes(&ev.blocks);
                }
            }
            if blocking {
                let _ = event.set_portal_create(data);
            }
        }
        WitEventType::StructureGrow => {
            let Ok(mut data) = event.get_structure_grow() else {
                return;
            };
            let proto_data = Data::StructureGrow(StructureGrowEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                block_x: data.pos.x,
                block_y: data.pos.y,
                block_z: data.pos.z,
                species: data.species.clone(),
                bone_meal: data.bone_meal,
                player_uuid: data.player.as_ref().and_then(wit_player_proto_uuid),
                blocks: proto_block_changes(&data.blocks),
            });
            if let Some(resp) = dispatch_event(proto_data, data.player.as_ref()) {
                data.cancelled = resp.cancelled;
                if let Some(Data::StructureGrow(ev)) = resp.data.and_then(|d| d.data) {
                    data.blocks = wit_block_changes(&ev.blocks);
                }
            }
            if blocking {
                let _ = event.set_structure_grow(data);
            }
        }
        WitEventType::TimeSkip => {
            let Ok(mut data) = event.get_time_skip() else {
                return;
            };
            let proto_data = Data::TimeSkip(TimeSkipEvent {
                skip_amount: data.skip_amount,
                world_uuid: data.target_world.as_ref().and_then(wit_world_proto_uuid),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::TimeSkip(ev)) = resp.data.and_then(|d| d.data) {
                    data.skip_amount = ev.skip_amount;
                }
            }
            if blocking {
                let _ = event.set_time_skip(data);
            }
        }
        WitEventType::WorldInit => {
            let Ok(data) = event.get_world_init() else {
                return;
            };
            let proto_data = Data::WorldInit(WorldInitEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
            });
            let _ = dispatch_event(proto_data, None);
        }
        WitEventType::WorldSave => {
            let Ok(mut data) = event.get_world_save() else {
                return;
            };
            let proto_data = Data::WorldSave(WorldSaveEvent {
                world_name: data.world_name.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_world_save(&data);
            }
        }
        WitEventType::InventoryOpen => {
            let Ok(mut data) = event.get_inventory_open() else {
                return;
            };
            let proto_data = Data::InventoryOpen(InventoryOpenEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_inventory_open(data);
            }
        }
        WitEventType::InventoryDrag => {
            let Ok(mut data) = event.get_inventory_drag() else {
                return;
            };
            let proto_data = Data::InventoryDrag(InventoryDragEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_inventory_drag(data);
            }
        }
        WitEventType::CraftItem => {
            let Ok(mut data) = event.get_craft_item() else {
                return;
            };
            let proto_data = Data::CraftItem(CraftItemEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                recipe_id: data.recipe_id.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_craft_item(data);
            }
        }
        WitEventType::FurnaceSmelt => {
            let Ok(mut data) = event.get_furnace_smelt() else {
                return;
            };
            let proto_data = Data::FurnaceSmelt(FurnaceSmeltEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                source_item: data.source_item.clone(),
                result_item: data.result_item.clone(),
                source: Some(wit_item_to_proto(Some(&data.source))),
                result: Some(wit_item_to_proto(Some(&data.result))),
                recipe_id: data.recipe_id.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::FurnaceSmelt(ev)) = resp.data.and_then(|d| d.data) {
                    data.result = wit_item_or_empty(ev.result.as_ref());
                }
            }
            if blocking {
                let _ = event.set_furnace_smelt(data);
            }
        }
        WitEventType::Brew => {
            let Ok(mut data) = event.get_brew() else {
                return;
            };
            let proto_data = Data::Brew(BrewEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                fuel_level: u32::from(data.fuel_level),
                results: data
                    .results
                    .iter()
                    .map(|item| wit_item_to_proto(Some(item)))
                    .collect(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::Brew(ev)) = resp.data.and_then(|d| d.data) {
                    data.results = ev
                        .results
                        .iter()
                        .map(|item| wit_item_or_empty(Some(item)))
                        .collect();
                }
            }
            if blocking {
                let _ = event.set_brew(data);
            }
        }
        WitEventType::BrewingStandFuel => {
            let Ok(mut data) = event.get_brewing_stand_fuel() else {
                return;
            };
            let proto_data = Data::BrewingStandFuel(BrewingStandFuelEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                fuel_power: u32::from(data.fuel_power),
                fuel: Some(wit_item_to_proto(Some(&data.fuel))),
                consuming: data.consuming,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::BrewingStandFuel(ev)) = resp.data.and_then(|d| d.data) {
                    data.fuel_power = ev.fuel_power.min(u32::from(u16::MAX)) as u16;
                    data.consuming = ev.consuming;
                }
            }
            if blocking {
                let _ = event.set_brewing_stand_fuel(data);
            }
        }
        WitEventType::FurnaceBurn => {
            let Ok(mut data) = event.get_furnace_burn() else {
                return;
            };
            let proto_data = Data::FurnaceBurn(FurnaceBurnEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                fuel_item: data.fuel_item.clone(),
                burn_time: data.burn_time,
                fuel: Some(wit_item_to_proto(Some(&data.fuel))),
                burning: data.burning,
                consume_fuel: data.consume_fuel,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::FurnaceBurn(ev)) = resp.data.and_then(|d| d.data) {
                    data.burn_time = ev.burn_time;
                    data.burning = ev.burning;
                    data.consume_fuel = ev.consume_fuel;
                }
            }
            if blocking {
                let _ = event.set_furnace_burn(data);
            }
        }
        WitEventType::FurnaceExtract => {
            let Ok(mut data) = event.get_furnace_extract() else {
                return;
            };
            let proto_data = Data::FurnaceExtract(FurnaceExtractEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                item_id: data.item_id.clone(),
                item_amount: data.item_amount,
                exp_gained: data.exp_gained,
                item: Some(wit_item_to_proto(Some(&data.item))),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player))
                && let Some(Data::FurnaceExtract(ev)) = resp.data.and_then(|d| d.data)
            {
                data.exp_gained = ev.exp_gained;
            }
            if blocking {
                let _ = event.set_furnace_extract(data);
            }
        }
        WitEventType::FurnaceStartSmelt => {
            let Ok(mut data) = event.get_furnace_start_smelt() else {
                return;
            };
            let proto_data = Data::FurnaceStartSmelt(FurnaceStartSmeltEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                source_item: data.source_item.clone(),
                cooking_time: data.cooking_time,
                source: Some(wit_item_to_proto(Some(&data.source))),
                recipe_id: data.recipe_id.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::FurnaceStartSmelt(ev)) = resp.data.and_then(|d| d.data) {
                    data.cooking_time = ev.cooking_time;
                }
            }
            if blocking {
                let _ = event.set_furnace_start_smelt(data);
            }
        }
        WitEventType::HopperInventorySearch => {
            let Ok(mut data) = event.get_hopper_inventory_search() else {
                return;
            };
            let proto_data = Data::HopperInventorySearch(HopperInventorySearchEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                search_pos_x: data.search_pos.x,
                search_pos_y: data.search_pos.y,
                search_pos_z: data.search_pos.z,
                source: data.source,
                has_container: data.has_container,
                container_uuid: data
                    .container_entity_id
                    .and_then(|id| resolve_entity_uuid_in_world(&data.target_world, id)),
                container_items: proto_container_items(
                    &data.target_world,
                    data.container_entity_id,
                ),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_hopper_inventory_search(data);
            }
        }
        WitEventType::InventoryCreative => {
            let Ok(mut data) = event.get_inventory_creative() else {
                return;
            };
            let proto_data = Data::InventoryCreative(InventoryCreativeEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                slot: i32::from(data.slot),
                item_id: data.item_id.clone(),
                item_count: u32::from(data.item_count),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_inventory_creative(data);
            }
        }
        WitEventType::InventoryInteract => {
            let Ok(mut data) = event.get_inventory_interact() else {
                return;
            };
            let proto_data = Data::InventoryInteract(InventoryInteractEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_inventory_interact(data);
            }
        }
        WitEventType::InventoryMoveItem => {
            let Ok(mut data) = event.get_inventory_move_item() else {
                return;
            };
            let proto_data = Data::InventoryMoveItem(InventoryMoveItemEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                source_pos_x: data.source_pos.x,
                source_pos_y: data.source_pos.y,
                source_pos_z: data.source_pos.z,
                target_pos_x: data.target_pos.x,
                target_pos_y: data.target_pos.y,
                target_pos_z: data.target_pos.z,
                item_id: data.item_id.clone(),
                item_amount: data.item_amount,
                source_uuid: data
                    .source_entity_id
                    .and_then(|id| resolve_entity_uuid_in_world(&data.target_world, id)),
                target_uuid: data
                    .target_entity_id
                    .and_then(|id| resolve_entity_uuid_in_world(&data.target_world, id)),
                source_initiated: data.source_initiated,
                item: Some(wit_item_to_proto(Some(&data.item))),
                item_used: data.item_used,
                source_items: proto_container_items(&data.target_world, data.source_entity_id),
                target_items: proto_container_items(&data.target_world, data.target_entity_id),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::InventoryMoveItem(ev)) = resp.data.and_then(|d| d.data) {
                    data.item_used = ev.item_used;
                    if ev.item.is_some() {
                        data.item = wit_item_or_empty(ev.item.as_ref());
                    }
                }
            }
            if blocking {
                let _ = event.set_inventory_move_item(data);
            }
        }
        WitEventType::InventoryPickupItem => {
            let Ok(mut data) = event.get_inventory_pickup_item() else {
                return;
            };
            let proto_data = Data::InventoryPickupItem(InventoryPickupItemEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                item_entity_id: data.item_entity_id,
                item_id: data.item_id.clone(),
                container_uuid: data
                    .container_entity_id
                    .and_then(|id| resolve_entity_uuid_in_world(&data.target_world, id)),
                item_uuid: resolve_entity_uuid_in_world(&data.target_world, data.item_entity_id),
                item: Some(wit_item_to_proto(Some(&data.item))),
                container_items: proto_container_items(
                    &data.target_world,
                    data.container_entity_id,
                ),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_inventory_pickup_item(data);
            }
        }
        WitEventType::PrepareAnvil => {
            let Ok(data) = event.get_prepare_anvil() else {
                return;
            };
            let proto_data = Data::PrepareAnvil(PrepareAnvilEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                rename_text: data.rename_text.clone(),
                repair_cost: data.repair_cost,
            });
            let _ = dispatch_event(proto_data, Some(&data.player));
        }
        WitEventType::PrepareGrindstone => {
            let Ok(data) = event.get_prepare_grindstone() else {
                return;
            };
            let proto_data = Data::PrepareGrindstone(PrepareGrindstoneEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                result_item: data.result_item.clone().unwrap_or_default(),
            });
            let _ = dispatch_event(proto_data, Some(&data.player));
        }
        WitEventType::PrepareInventoryResult => {
            let Ok(data) = event.get_prepare_inventory_result() else {
                return;
            };
            let proto_data = Data::PrepareInventoryResult(PrepareInventoryResultEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                result_item: data.result_item.clone().unwrap_or_default(),
            });
            let _ = dispatch_event(proto_data, Some(&data.player));
        }
        WitEventType::PrepareItemCraft => {
            let Ok(mut data) = event.get_prepare_item_craft() else {
                return;
            };
            let proto_data = Data::PrepareItemCraft(PrepareItemCraftEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                recipe_id: data.recipe_id.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_prepare_item_craft(data);
            }
        }
        WitEventType::PrepareSmithing => {
            let Ok(data) = event.get_prepare_smithing() else {
                return;
            };
            let proto_data = Data::PrepareSmithing(PrepareSmithingEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                result_item: data.result_item.clone().unwrap_or_default(),
            });
            let _ = dispatch_event(proto_data, Some(&data.player));
        }
        WitEventType::SmithItem => {
            let Ok(mut data) = event.get_smith_item() else {
                return;
            };
            let proto_data = Data::SmithItem(SmithItemEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                recipe_id: data.recipe_id.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_smith_item(data);
            }
        }
        WitEventType::TradeSelect => {
            let Ok(mut data) = event.get_trade_select() else {
                return;
            };
            let proto_data = Data::TradeSelect(TradeSelectEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                slot_index: u32::from(data.slot_index),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_trade_select(data);
            }
        }
        WitEventType::VehicleBlockCollision => {
            let Ok(mut data) = event.get_vehicle_block_collision() else {
                return;
            };
            let proto_data = Data::VehicleBlockCollision(VehicleBlockCollisionEvent {
                vehicle_id: data.vehicle_id,
                block_pos: Some(proto_block_position(&data.block_pos)),
                velocity: proto_vec3(data.velocity),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_vehicle_block_collision(data);
            }
        }
        WitEventType::VehicleCollision => {
            let Ok(mut data) = event.get_vehicle_collision() else {
                return;
            };
            let proto_data = Data::VehicleCollision(VehicleCollisionEvent {
                vehicle_id: data.vehicle_id,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_vehicle_collision(data);
            }
        }
        WitEventType::VehicleCreate => {
            let Ok(mut data) = event.get_vehicle_create() else {
                return;
            };
            let proto_data = Data::VehicleCreate(VehicleCreateEvent {
                vehicle_id: data.vehicle_id,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_vehicle_create(data);
            }
        }
        WitEventType::VehicleDamage => {
            let Ok(mut data) = event.get_vehicle_damage() else {
                return;
            };
            let proto_data = Data::VehicleDamage(VehicleDamageEvent {
                vehicle_id: data.vehicle_id,
                damage_type: crate::wit::damage_type_to_name(data.damage_type).to_string(),
                direct_id: data.direct_id,
                attacker_id: data.attacker_id,
                damage: data.damage,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::VehicleDamage(ev)) = resp.data.and_then(|d| d.data) {
                    data.damage = ev.damage;
                }
            }
            if blocking {
                let _ = event.set_vehicle_damage(data);
            }
        }
        WitEventType::VehicleDestroy => {
            let Ok(mut data) = event.get_vehicle_destroy() else {
                return;
            };
            let proto_data = Data::VehicleDestroy(VehicleDestroyEvent {
                vehicle_id: data.vehicle_id,
                damage_type: crate::wit::damage_type_to_name(data.damage_type).to_string(),
                direct_id: data.direct_id,
                attacker_id: data.attacker_id,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_vehicle_destroy(data);
            }
        }
        WitEventType::VehicleEnter => {
            let Ok(mut data) = event.get_vehicle_enter() else {
                return;
            };
            let proto_data = Data::VehicleEnter(VehicleEnterEvent {
                vehicle_id: data.vehicle_id,
                entered_id: data.entered_id,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_vehicle_enter(data);
            }
        }
        WitEventType::VehicleEntityCollision => {
            let Ok(mut data) = event.get_vehicle_entity_collision() else {
                return;
            };
            let proto_data = Data::VehicleEntityCollision(VehicleEntityCollisionEvent {
                vehicle_id: data.vehicle_id,
                collided_entity_id: data.collided_entity_id,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_vehicle_entity_collision(data);
            }
        }
        WitEventType::VehicleExit => {
            let Ok(mut data) = event.get_vehicle_exit() else {
                return;
            };
            let proto_data = Data::VehicleExit(VehicleExitEvent {
                vehicle_id: data.vehicle_id,
                exited_id: data.exited_id,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_vehicle_exit(data);
            }
        }
        WitEventType::VehicleMove => {
            let Ok(mut data) = event.get_vehicle_move() else {
                return;
            };
            let proto_data = Data::VehicleMove(VehicleMoveEvent {
                vehicle_id: data.vehicle_id,
                from_position: proto_vec3(data.from_position),
                from_yaw: data.from_yaw,
                from_pitch: data.from_pitch,
                to_position: proto_vec3(data.to_position),
                to_yaw: data.to_yaw,
                to_pitch: data.to_pitch,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_vehicle_move(data);
            }
        }
        WitEventType::VehicleUpdate => {
            let Ok(mut data) = event.get_vehicle_update() else {
                return;
            };
            let proto_data = Data::VehicleUpdate(VehicleUpdateEvent {
                vehicle_id: data.vehicle_id,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_vehicle_update(data);
            }
        }
        WitEventType::PrepareItemEnchant => {
            let Ok(mut data) = event.get_prepare_item_enchant() else {
                return;
            };
            let proto_data = Data::PrepareItemEnchant(PrepareItemEnchantEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                block_pos: Some(proto_block_position(&data.block_pos)),
                item: Some(wit_item_to_proto(Some(&data.item))),
                costs: data.costs.clone(),
                enchantments: data.enchantments.clone(),
                levels: data.levels.clone(),
                bookshelf_count: data.bookshelf_count,
                refused: data.cancelled,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(Data::PrepareItemEnchant(ev)) = resp.data.and_then(|d| d.data) {
                    data.costs = ev.costs.clone();
                    data.enchantments = ev.enchantments.clone();
                    data.levels = ev.levels.clone();
                }
            }
            if blocking {
                let _ = event.set_prepare_item_enchant(data);
            }
        }
        WitEventType::EnchantItem => {
            let Ok(mut data) = event.get_enchant_item() else {
                return;
            };
            let proto_data = Data::EnchantItem(EnchantItemEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                block_pos: Some(proto_block_position(&data.block_pos)),
                item: Some(wit_item_to_proto(Some(&data.item))),
                exp_level_cost: data.exp_level_cost,
                enchantments_to_add: data.enchantments_to_add.iter().cloned().collect(),
                hint: data.hint.clone(),
                hint_level: data.hint_level,
                option: data.option,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(Data::EnchantItem(ev)) = resp.data.and_then(|d| d.data) {
                    data.item = wit_item_or_empty(ev.item.as_ref());
                    data.exp_level_cost = ev.exp_level_cost;
                    data.enchantments_to_add = ev.enchantments_to_add.clone().into_iter().collect();
                }
            }
            if blocking {
                let _ = event.set_enchant_item(data);
            }
        }
        WitEventType::MapInitialize => {
            let Ok(data) = event.get_map_initialize() else {
                return;
            };
            let proto_data = Data::MapInitialize(MapInitializeEvent {
                map_id: data.map_id,
            });
            let _ = dispatch_event(proto_data, None);
        }
        WitEventType::HangingBreak => {
            let Ok(mut data) = event.get_hanging_break() else {
                return;
            };
            let proto_data = Data::HangingBreak(HangingBreakEvent {
                entity_uuid: resolve_entity_uuid(server, data.entity_id),
                remover_uuid: data
                    .remover_entity_id
                    .and_then(|id| resolve_entity_uuid(server, id)),
                cause: data.cause.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_hanging_break(&data);
            }
        }
        WitEventType::HangingBreakByEntity => {
            let Ok(mut data) = event.get_hanging_break_by_entity() else {
                return;
            };
            let proto_data = Data::HangingBreakByEntity(HangingBreakByEntityEvent {
                entity_uuid: resolve_entity_uuid(server, data.entity_id),
                remover_uuid: resolve_entity_uuid(server, data.remover_entity_id),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_hanging_break_by_entity(data);
            }
        }
        WitEventType::HangingPlace => {
            let Ok(mut data) = event.get_hanging_place() else {
                return;
            };
            let proto_data = Data::HangingPlace(HangingPlaceEvent {
                entity_type: data.entity_type.clone(),
                player_uuid: data.player.as_ref().and_then(wit_player_proto_uuid),
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                block_face: face_name(data.block_face),
                off_hand: matches!(data.hand, WitHand::Left),
                painting_variant: data.painting_variant.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, data.player.as_ref()) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_hanging_place(data);
            }
        }
        WitEventType::BellResonate => {
            let Ok(mut data) = event.get_bell_resonate() else {
                return;
            };
            let proto_data = Data::BellResonate(BellResonateEvent {
                block_pos: Some(proto_block_position(&data.block_pos)),
                world_uuid: wit_world_proto_uuid(&data.target_world),
                entity_ids: data.entity_ids.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::BellResonate(ev)) = resp.data.and_then(|d| d.data) {
                    data.entity_ids = ev.entity_ids.clone();
                }
            }
            if blocking {
                let _ = event.set_bell_resonate(data);
            }
        }
        WitEventType::BellRing => {
            let Ok(mut data) = event.get_bell_ring() else {
                return;
            };
            let proto_data = Data::BellRing(BellRingEvent {
                block_pos: Some(proto_block_position(&data.block_pos)),
                world_uuid: wit_world_proto_uuid(&data.target_world),
                direction: face_name(data.direction),
                entity_id: data.entity_id,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_bell_ring(data);
            }
        }
        WitEventType::BlockBrush => {
            let Ok(mut data) = event.get_block_brush() else {
                return;
            };
            let proto_data = Data::BlockBrush(BlockBrushEvent {
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                world_uuid: wit_world_proto_uuid(&data.target_world),
                player_uuid: wit_player_proto_uuid(&data.player),
                item_name: data.item.get_registry_key(),
                item_count: i32::from(data.item.get_count()),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_block_brush(data);
            }
        }
        WitEventType::BlockCook => {
            let Ok(mut data) = event.get_block_cook() else {
                return;
            };
            let proto_data = Data::BlockCook(BlockCookEvent {
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                world_uuid: wit_world_proto_uuid(&data.target_world),
                source_name: data.source.get_registry_key(),
                source_count: i32::from(data.source.get_count()),
                result_name: data.result.get_registry_key(),
                result_count: i32::from(data.result.get_count()),
                source: Some(wit_item_to_proto(Some(&data.source))),
                result: Some(wit_item_to_proto(Some(&data.result))),
                recipe_id: data.recipe_id.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::BlockCook(ev)) = resp.data.and_then(|d| d.data) {
                    data.result = wit_item_or_empty(ev.result.as_ref());
                }
            }
            if blocking {
                let _ = event.set_block_cook(data);
            }
        }
        WitEventType::BlockDamageAbort => {
            let Ok(data) = event.get_block_damage_abort() else {
                return;
            };
            let proto_data = Data::BlockDamageAbort(BlockDamageAbortEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                world_uuid: wit_world_proto_uuid(&data.target_world),
                item_in_hand_name: data.item_in_hand.get_registry_key(),
                item_in_hand_count: i32::from(data.item_in_hand.get_count()),
            });
            let _ = dispatch_event(proto_data, Some(&data.player));
        }
        WitEventType::BlockDispenseArmor => {
            let Ok(mut data) = event.get_block_dispense_armor() else {
                return;
            };
            let proto_data = Data::BlockDispenseArmor(BlockDispenseArmorEvent {
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                world_uuid: wit_world_proto_uuid(&data.target_world),
                target_uuid: resolve_entity_uuid_in_world(
                    &data.target_world,
                    data.target_entity_id,
                ),
                item_name: data.item.get_registry_key(),
                item_count: i32::from(data.item.get_count()),
                item: Some(wit_item_to_proto(Some(&data.item))),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::BlockDispenseArmor(ev)) = resp.data.and_then(|d| d.data) {
                    data.item = wit_item_or_empty(ev.item.as_ref());
                }
            }
            if blocking {
                let _ = event.set_block_dispense_armor(data);
            }
        }
        WitEventType::BlockDispenseLoot => {
            let Ok(mut data) = event.get_block_dispense_loot() else {
                return;
            };
            let proto_data = Data::BlockDispenseLoot(BlockDispenseLootEvent {
                block_pos: Some(proto_block_position(&data.block_pos)),
                world_uuid: wit_world_proto_uuid(&data.target_world),
                items: data
                    .items
                    .iter()
                    .map(|item| wit_item_to_proto(Some(item)))
                    .collect(),
                player_uuid: data.player.as_ref().and_then(wit_player_proto_uuid),
                loot_table: data.loot_table.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, data.player.as_ref()) {
                data.cancelled = resp.cancelled;
                if let Some(Data::BlockDispenseLoot(ev)) = resp.data.and_then(|d| d.data) {
                    data.items = ev
                        .items
                        .iter()
                        .map(|item| wit_item_or_empty(Some(item)))
                        .collect();
                }
            }
            if blocking {
                let _ = event.set_block_dispense_loot(data);
            }
        }
        WitEventType::BlockDropItem => {
            let Ok(mut data) = event.get_block_drop_item() else {
                return;
            };
            let proto_data = Data::BlockDropItem(BlockDropItemEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                block_pos: Some(proto_block_position(&data.block_pos)),
                player_uuid: wit_player_proto_uuid(&data.player),
                old_state: i32::from(data.old_state),
                block_entity: data.block_entity.clone(),
                items: data.items.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(Data::BlockDropItem(ev)) = resp.data.and_then(|d| d.data) {
                    data.items = ev.items.clone();
                }
            }
            if blocking {
                let _ = event.set_block_drop_item(data);
            }
        }
        WitEventType::BlockExp => {
            let Ok(mut data) = event.get_block_exp() else {
                return;
            };
            let proto_data = Data::BlockExp(BlockExpEvent {
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                world_uuid: wit_world_proto_uuid(&data.target_world),
                exp: data.exp,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                if let Some(ev_data) = resp.data.and_then(|d| d.data) {
                    if let Data::BlockExp(ev) = ev_data {
                        data.exp = ev.exp;
                    }
                }
            }
            if blocking {
                let _ = event.set_block_exp(data);
            }
        }
        WitEventType::BlockFertilize => {
            let Ok(mut data) = event.get_block_fertilize() else {
                return;
            };
            let proto_data = Data::BlockFertilize(BlockFertilizeEvent {
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                world_uuid: wit_world_proto_uuid(&data.target_world),
                player_uuid: data.player.as_ref().and_then(wit_player_proto_uuid),
                blocks: proto_block_changes(&data.changed_blocks),
                cancelled: data.cancelled,
            });
            if let Some(resp) = dispatch_event(proto_data, data.player.as_ref()) {
                data.cancelled = resp.cancelled;
                if let Some(Data::BlockFertilize(ev)) = resp.data.and_then(|d| d.data) {
                    data.changed_blocks = wit_block_changes(&ev.blocks);
                }
            }
            if blocking {
                let _ = event.set_block_fertilize(data);
            }
        }
        WitEventType::BlockMultiPlace => {
            let Ok(mut data) = event.get_block_multi_place() else {
                return;
            };
            let proto_data = Data::BlockMultiPlace(BlockMultiPlaceEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                world_uuid: wit_world_proto_uuid(&data.target_world),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_block_multi_place(data);
            }
        }
        WitEventType::BlockReceiveGame => {
            let Ok(mut data) = event.get_block_receive_game() else {
                return;
            };
            let proto_data = Data::BlockReceiveGame(BlockReceiveGameEvent {
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                world_uuid: wit_world_proto_uuid(&data.target_world),
                game_event: data.game_event.clone(),
                source_entity_uuid: data
                    .source_entity_id
                    .and_then(|id| resolve_entity_uuid_in_world(&data.target_world, id)),
                refused: data.cancelled,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_block_receive_game(data);
            }
        }
        WitEventType::BlockShearEntity => {
            let Ok(mut data) = event.get_block_shear_entity() else {
                return;
            };
            let proto_data = Data::BlockShearEntity(BlockShearEntityEvent {
                block_pos: Some(proto_block_position(&data.block_pos)),
                world_uuid: wit_world_proto_uuid(&data.target_world),
                entity_id: data.entity_id,
                item: Some(wit_item_to_proto(Some(&data.item))),
                drops: data
                    .drops
                    .iter()
                    .map(|item| wit_item_to_proto(Some(item)))
                    .collect(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::BlockShearEntity(ev)) = resp.data.and_then(|d| d.data) {
                    data.drops = ev
                        .drops
                        .iter()
                        .map(|item| wit_item_or_empty(Some(item)))
                        .collect();
                }
            }
            if blocking {
                let _ = event.set_block_shear_entity(data);
            }
        }
        WitEventType::BlockSpread => {
            let Ok(mut data) = event.get_block_spread() else {
                return;
            };
            let proto_data = Data::BlockSpread(BlockSpreadEvent {
                source_pos_x: data.source_pos.x,
                source_pos_y: data.source_pos.y,
                source_pos_z: data.source_pos.z,
                target_pos_x: data.target_pos.x,
                target_pos_y: data.target_pos.y,
                target_pos_z: data.target_pos.z,
                world_uuid: wit_world_proto_uuid(&data.target_world),
                new_state_id: i32::from(data.new_state_id),
                new_state: format_block_state_id(data.new_state_id),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                data.new_state_id = chosen_state(resp, data.new_state_id);
            }
            if blocking {
                let _ = event.set_block_spread(data);
            }
        }
        WitEventType::BrewingStart => {
            let Ok(mut data) = event.get_brewing_start() else {
                return;
            };
            let proto_data = Data::BrewingStart(BrewingStartEvent {
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                world_uuid: wit_world_proto_uuid(&data.target_world),
                brewing_time: data.brewing_time,
                source: Some(wit_item_to_proto(Some(&data.source))),
                recipe_brew_time: data.recipe_brew_time,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::BrewingStart(ev)) = resp.data.and_then(|d| d.data) {
                    data.brewing_time = ev.brewing_time;
                    data.recipe_brew_time = ev.recipe_brew_time;
                }
            }
            if blocking {
                let _ = event.set_brewing_start(data);
            }
        }
        WitEventType::CampfireStart => {
            let Ok(mut data) = event.get_campfire_start() else {
                return;
            };
            let proto_data = Data::CampfireStart(CampfireStartEvent {
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                world_uuid: wit_world_proto_uuid(&data.target_world),
                item_name: data.item.get_registry_key(),
                item_count: i32::from(data.item.get_count()),
                slot: u32::from(data.slot),
                cooking_time: data.cooking_time,
                item: Some(wit_item_to_proto(Some(&data.item))),
                recipe_id: data.recipe_id.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::CampfireStart(ev)) = resp.data.and_then(|d| d.data) {
                    data.cooking_time = ev.cooking_time;
                }
            }
            if blocking {
                let _ = event.set_campfire_start(data);
            }
        }
        WitEventType::CauldronLevelChange => {
            let Ok(mut data) = event.get_cauldron_level_change() else {
                return;
            };
            let proto_data = Data::CauldronLevelChange(CauldronLevelChangeEvent {
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                world_uuid: wit_world_proto_uuid(&data.target_world),
                old_level: data.old_level,
                new_level: data.new_level,
                reason: data.reason.clone(),
                entity_uuid: data
                    .entity_id
                    .and_then(|id| resolve_entity_uuid_in_world(&data.target_world, id)),
                new_state_id: i32::from(data.new_state_id),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::CauldronLevelChange(ev)) = resp.data.and_then(|d| d.data) {
                    data.new_state_id = u16::try_from(ev.new_state_id).unwrap_or(data.new_state_id);
                }
            }
            if blocking {
                let _ = event.set_cauldron_level_change(data);
            }
        }
        WitEventType::CrafterCraft => {
            let Ok(mut data) = event.get_crafter_craft() else {
                return;
            };
            let proto_data = Data::CrafterCraft(CrafterCraftEvent {
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                world_uuid: wit_world_proto_uuid(&data.target_world),
                result_name: data.result.get_registry_key(),
                result_count: i32::from(data.result.get_count()),
                result: Some(wit_item_to_proto(Some(&data.result))),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::CrafterCraft(ev)) = resp.data.and_then(|d| d.data) {
                    data.result = wit_item_or_empty(ev.result.as_ref());
                }
            }
            if blocking {
                let _ = event.set_crafter_craft(data);
            }
        }
        WitEventType::EntityBlockForm => {
            let Ok(mut data) = event.get_entity_block_form() else {
                return;
            };
            let proto_data = Data::EntityBlockForm(EntityBlockFormEvent {
                entity_uuid: resolve_entity_uuid_in_world(&data.target_world, data.entity_id),
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                world_uuid: wit_world_proto_uuid(&data.target_world),
                new_state_id: i32::from(data.new_state_id),
                new_state: format_block_state_id(data.new_state_id),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::EntityBlockForm(ev)) = resp.data.and_then(|d| d.data) {
                    data.new_state_id = ev.new_state_id.try_into().unwrap_or(data.new_state_id);
                }
            }
            if blocking {
                let _ = event.set_entity_block_form(data);
            }
        }
        WitEventType::FluidLevelChange => {
            let Ok(mut data) = event.get_fluid_level_change() else {
                return;
            };
            let proto_data = Data::FluidLevelChange(FluidLevelChangeEvent {
                block_pos: Some(proto_block_position(&data.block_pos)),
                world_uuid: wit_world_proto_uuid(&data.target_world),
                new_state_id: i32::from(data.new_state_id),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::FluidLevelChange(ev)) = resp.data.and_then(|d| d.data) {
                    data.new_state_id = ev.new_state_id as u16;
                }
            }
            if blocking {
                let _ = event.set_fluid_level_change(data);
            }
        }
        WitEventType::InventoryBlockStart => {
            let Ok(data) = event.get_inventory_block_start() else {
                return;
            };
            let proto_data = Data::InventoryBlockStart(InventoryBlockStartEvent {
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                world_uuid: wit_world_proto_uuid(&data.target_world),
            });
            let _ = dispatch_event(proto_data, None);
        }
        WitEventType::LeavesDecay => {
            let Ok(mut data) = event.get_leaves_decay() else {
                return;
            };
            let proto_data = Data::LeavesDecay(LeavesDecayEvent {
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                world_uuid: wit_world_proto_uuid(&data.target_world),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_leaves_decay(data);
            }
        }
        WitEventType::MoistureChange => {
            let Ok(mut data) = event.get_moisture_change() else {
                return;
            };
            let proto_data = Data::MoistureChange(MoistureChangeEvent {
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                world_uuid: wit_world_proto_uuid(&data.target_world),
                new_moisture: data.new_moisture,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(ev_data) = resp.data.and_then(|d| d.data) {
                    if let Data::MoistureChange(ev) = ev_data {
                        data.new_moisture = ev.new_moisture;
                    }
                }
            }
            if blocking {
                let _ = event.set_moisture_change(data);
            }
        }
        WitEventType::SculkBloom => {
            let Ok(mut data) = event.get_sculk_bloom() else {
                return;
            };
            let proto_data = Data::SculkBloom(SculkBloomEvent {
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                world_uuid: wit_world_proto_uuid(&data.target_world),
                charge: data.charge,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::SculkBloom(ev)) = resp.data.and_then(|d| d.data) {
                    data.charge = ev.charge;
                }
            }
            if blocking {
                let _ = event.set_sculk_bloom(data);
            }
        }
        WitEventType::VaultDisplayItem => {
            let Ok(mut data) = event.get_vault_display_item() else {
                return;
            };
            let proto_data = Data::VaultDisplayItem(VaultDisplayItemEvent {
                block_pos: Some(proto_block_position(&data.block_pos)),
                world_uuid: wit_world_proto_uuid(&data.target_world),
                item: Some(wit_item_to_proto(Some(&data.item))),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::VaultDisplayItem(ev)) = resp.data.and_then(|d| d.data) {
                    data.item = wit_item_or_empty(ev.item.as_ref());
                }
            }
            if blocking {
                let _ = event.set_vault_display_item(data);
            }
        }
        WitEventType::CreatureSpawn => {
            let Ok(mut data) = event.get_creature_spawn() else {
                return;
            };
            let proto_data = Data::CreatureSpawn(CreatureSpawnEvent {
                entity_id: data.entity_id,
                entity_type: data.entity_type.clone(),
                pos_x: data.position.0,
                pos_y: data.position.1,
                pos_z: data.position.2,
                world_uuid: wit_world_proto_uuid(&data.target_world),
                spawn_reason: data.spawn_reason.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, data.player.as_ref()) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_creature_spawn(data);
            }
        }
        WitEventType::EnderDragonChangePhase => {
            let Ok(mut data) = event.get_ender_dragon_change_phase() else {
                return;
            };
            let proto_data = Data::EnderDragonChangePhase(EnderDragonChangePhaseEvent {
                entity_id: data.entity_id,
                current_phase: data.current_phase.clone(),
                new_phase: data.new_phase.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::EnderDragonChangePhase(ev)) = resp.data.and_then(|d| d.data) {
                    data.new_phase = ev.new_phase;
                }
            }
            if blocking {
                let _ = event.set_ender_dragon_change_phase(&data);
            }
        }
        WitEventType::EntityBreakDoor => {
            let Ok(mut data) = event.get_entity_break_door() else {
                return;
            };
            let proto_data = Data::EntityBreakDoor(EntityBreakDoorEvent {
                entity_id: data.entity_id,
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_entity_break_door(data);
            }
        }
        WitEventType::EntityChangeBlock => {
            let Ok(mut data) = event.get_entity_change_block() else {
                return;
            };
            let proto_data = Data::EntityChangeBlock(EntityChangeBlockEvent {
                entity_id: data.entity_id,
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                new_block: data.new_block.clone(),
                world_uuid: wit_world_proto_uuid(&data.target_world),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_entity_change_block(data);
            }
        }
        WitEventType::EntityDamageByBlock => {
            let Ok(mut data) = event.get_entity_damage_by_block() else {
                return;
            };
            let proto_data = Data::EntityDamageByBlock(EntityDamageByBlockEvent {
                entity_id: data.entity_id,
                damager_pos_x: data.damager_pos.map(|p| p.x).unwrap_or(0),
                damager_pos_y: data.damager_pos.map(|p| p.y).unwrap_or(0),
                damager_pos_z: data.damager_pos.map(|p| p.z).unwrap_or(0),
                damage: data.damage,
                cause: data.cause.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(ev_data) = resp.data.and_then(|d| d.data) {
                    match ev_data {
                        Data::EntityDamageByBlock(ev) => data.damage = ev.damage,
                        Data::EntityDamage(ev) => data.damage = ev.damage,
                        _ => {}
                    }
                }
            }
            if blocking {
                let _ = event.set_entity_damage_by_block(&data);
            }
        }
        WitEventType::EntityDamageByEntity => {
            let Ok(mut data) = event.get_entity_damage_by_entity() else {
                return;
            };
            let proto_data = Data::EntityDamageByEntity(EntityDamageByEntityEvent {
                entity_id: data.entity_id,
                damager_id: data.damager_id,
                damage: data.damage,
                cause: data.cause.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(ev_data) = resp.data.and_then(|d| d.data) {
                    match ev_data {
                        Data::EntityDamageByEntity(ev) => data.damage = ev.damage,
                        Data::EntityDamage(ev) => data.damage = ev.damage,
                        _ => {}
                    }
                }
            }
            if blocking {
                let _ = event.set_entity_damage_by_entity(&data);
            }
        }
        WitEventType::EntityDropItem => {
            let Ok(mut data) = event.get_entity_drop_item() else {
                return;
            };
            let proto_data = Data::EntityDropItem(EntityDropItemEvent {
                entity_id: data.entity_id,
                item_name: data.item_name.clone(),
                count: u32::from(data.count),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_entity_drop_item(&data);
            }
        }
        WitEventType::EntityEnterBlock => {
            let Ok(mut data) = event.get_entity_enter_block() else {
                return;
            };
            let proto_data = Data::EntityEnterBlock(EntityEnterBlockEvent {
                entity_id: data.entity_id,
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_entity_enter_block(data);
            }
        }
        WitEventType::EntityExhaustion => {
            let Ok(mut data) = event.get_entity_exhaustion() else {
                return;
            };
            let proto_data = Data::EntityExhaustion(EntityExhaustionEvent {
                entity_id: data.entity_id,
                reason: data.reason.clone(),
                exhaustion: data.exhaustion,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::EntityExhaustion(ev)) = resp.data.and_then(|d| d.data) {
                    data.exhaustion = ev.exhaustion;
                }
            }
            if blocking {
                let _ = event.set_entity_exhaustion(&data);
            }
        }
        WitEventType::EntityInteract => {
            let Ok(mut data) = event.get_entity_interact() else {
                return;
            };
            let proto_data = Data::EntityInteract(EntityInteractEvent {
                entity_id: data.entity_id,
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_entity_interact(data);
            }
        }
        WitEventType::EntityKnockback => {
            let Ok(mut data) = event.get_entity_knockback() else {
                return;
            };
            let proto_data = Data::EntityKnockback(EntityKnockbackEvent {
                entity_id: data.entity_id,
                hit_by_id: data.hit_by_id,
                attacker_id: data.attacker_id,
                cause: data.cause.clone(),
                strength: data.strength,
                knockback: proto_vec3(data.knockback),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::EntityKnockback(ev)) = resp.data.and_then(|d| d.data) {
                    data.knockback = wit_vec3(ev.knockback.as_ref(), data.knockback);
                }
            }
            if blocking {
                let _ = event.set_entity_knockback(&data);
            }
        }
        WitEventType::EntityPlace => {
            let Ok(mut data) = event.get_entity_place() else {
                return;
            };
            let proto_data = Data::EntityPlace(EntityPlaceEvent {
                entity_id: data.entity_id,
                player_uuid: data.player.as_ref().and_then(wit_player_proto_uuid),
                block_pos: Some(proto_block_position(&data.block_pos)),
                face: face_name(data.face),
                off_hand: matches!(data.hand, WitHand::Left),
            });
            if let Some(resp) = dispatch_event(proto_data, data.player.as_ref()) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_entity_place(data);
            }
        }
        WitEventType::EntityPoseChange => {
            let Ok(data) = event.get_entity_pose_change() else {
                return;
            };
            let proto_data = Data::EntityPoseChange(EntityPoseChangeEvent {
                entity_id: data.entity_id,
                pose: data.pose,
            });
            dispatch_event(proto_data, None);
        }
        WitEventType::EntityPotionEffect => {
            let Ok(mut data) = event.get_entity_potion_effect() else {
                return;
            };
            let proto_data = Data::EntityPotionEffect(EntityPotionEffectEvent {
                entity_id: data.entity_id,
                old_effect: data.old_effect.as_ref().map(proto_effect),
                new_effect: data.new_effect.as_ref().map(proto_effect),
                source_id: data.source_id,
                cause: data.cause.clone(),
                action: data.action.clone(),
                overrides: data.overrides,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::EntityPotionEffect(ev)) = resp.data.and_then(|d| d.data) {
                    data.overrides = ev.overrides;
                }
            }
            if blocking {
                let _ = event.set_entity_potion_effect(&data);
            }
        }
        WitEventType::EntitySpellCast => {
            let Ok(mut data) = event.get_entity_spell_cast() else {
                return;
            };
            let proto_data = Data::EntitySpellCast(EntitySpellCastEvent {
                entity_id: data.entity_id,
                spell: data.spell.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_entity_spell_cast(&data);
            }
        }
        WitEventType::EntityTargetLivingEntity => {
            let Ok(mut data) = event.get_entity_target_living_entity() else {
                return;
            };
            let proto_data = Data::EntityTargetLivingEntity(EntityTargetLivingEntityEvent {
                entity_id: data.entity_id,
                reason: data.reason.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_entity_target_living_entity(&data);
            }
        }
        WitEventType::EntityToggleSit => {
            let Ok(mut data) = event.get_entity_toggle_sit() else {
                return;
            };
            let proto_data = Data::EntityToggleSit(EntityToggleSitEvent {
                entity_id: data.entity_id,
                sitting: data.sitting,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_entity_toggle_sit(data);
            }
        }
        WitEventType::EntityToggleSwim => {
            let Ok(mut data) = event.get_entity_toggle_swim() else {
                return;
            };
            let proto_data = Data::EntityToggleSwim(EntityToggleSwimEvent {
                entity_id: data.entity_id,
                is_swimming: data.is_swimming,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_entity_toggle_swim(data);
            }
        }
        WitEventType::ExplosionPrime => {
            let Ok(mut data) = event.get_explosion_prime() else {
                return;
            };
            let proto_data = Data::ExplosionPrime(ExplosionPrimeEvent {
                entity_id: data.entity_id,
                radius: data.radius,
                fire: data.fire,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::ExplosionPrime(ev)) = resp.data.and_then(|d| d.data) {
                    data.radius = ev.radius;
                    data.fire = ev.fire;
                }
            }
            if blocking {
                let _ = event.set_explosion_prime(data);
            }
        }
        WitEventType::FireworkExplode => {
            let Ok(mut data) = event.get_firework_explode() else {
                return;
            };
            let proto_data = Data::FireworkExplode(FireworkExplodeEvent {
                entity_id: data.entity_id,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_firework_explode(data);
            }
        }
        WitEventType::FoodLevelChange => {
            let Ok(mut data) = event.get_food_level_change() else {
                return;
            };
            let proto_data = Data::FoodLevelChange(FoodLevelChangeEvent {
                entity_id: data.entity_id,
                food_level: u32::from(data.food_level),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(ev_data) = resp.data.and_then(|d| d.data) {
                    if let Data::FoodLevelChange(ev) = ev_data {
                        data.food_level = ev.food_level as u8;
                    }
                }
            }
            if blocking {
                let _ = event.set_food_level_change(data);
            }
        }
        WitEventType::ItemDespawn => {
            let Ok(mut data) = event.get_item_despawn() else {
                return;
            };
            let proto_data = Data::ItemDespawn(ItemDespawnEvent {
                entity_id: data.entity_id,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_item_despawn(data);
            }
        }
        WitEventType::ItemMerge => {
            let Ok(mut data) = event.get_item_merge() else {
                return;
            };
            let proto_data = Data::ItemMerge(ItemMergeEvent {
                entity_id: data.entity_id,
                target_id: data.target_id,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_item_merge(data);
            }
        }
        WitEventType::ItemSpawn => {
            let Ok(mut data) = event.get_item_spawn() else {
                return;
            };
            let proto_data = Data::ItemSpawn(ItemSpawnEvent {
                entity_id: data.entity_id,
                pos_x: data.position.0,
                pos_y: data.position.1,
                pos_z: data.position.2,
                item_name: data.item_name.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_item_spawn(&data);
            }
        }
        WitEventType::PiglinBarter => {
            let Ok(mut data) = event.get_piglin_barter() else {
                return;
            };
            let proto_data = Data::PiglinBarter(PiglinBarterEvent {
                entity_id: data.entity_id,
                input_item: Some(wit_item_to_proto(Some(&data.input_item))),
                outcome: data
                    .outcome
                    .iter()
                    .map(|item| wit_item_to_proto(Some(item)))
                    .collect(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::PiglinBarter(ev)) = resp.data.and_then(|d| d.data) {
                    data.outcome = ev
                        .outcome
                        .iter()
                        .map(|item| wit_item_or_empty(Some(item)))
                        .collect();
                }
            }
            if blocking {
                let _ = event.set_piglin_barter(data);
            }
        }
        WitEventType::ProjectileHit => {
            let Ok(mut data) = event.get_projectile_hit() else {
                return;
            };
            let proto_data = Data::ProjectileHit(ProjectileHitEvent {
                entity_id: data.entity_id,
                hit_position_x: data.hit_position.0,
                hit_position_y: data.hit_position.1,
                hit_position_z: data.hit_position.2,
                hit_entity_id: data.hit_entity_id.unwrap_or(-1),
                hit_block: data.hit_block.map(|(pos, _)| proto_block_position(&pos)),
                hit_face: data
                    .hit_block
                    .map_or_else(String::new, |(_, face)| face_name(face)),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_projectile_hit(data);
            }
        }
        WitEventType::ProjectileLaunch => {
            let Ok(mut data) = event.get_projectile_launch() else {
                return;
            };
            let proto_data = Data::ProjectileLaunch(ProjectileLaunchEvent {
                entity_id: data.entity_id,
                shooter_id: data.shooter_id.unwrap_or(-1),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_projectile_launch(data);
            }
        }
        WitEventType::SheepDyeWool => {
            let Ok(mut data) = event.get_sheep_dye_wool() else {
                return;
            };
            let proto_data = Data::SheepDyeWool(SheepDyeWoolEvent {
                entity_id: data.entity_id,
                dye_color: u32::from(data.dye_color),
                player_id: data.player_id,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::SheepDyeWool(ev)) = resp.data.and_then(|d| d.data) {
                    data.dye_color = ev.dye_color as u8;
                }
            }
            if blocking {
                let _ = event.set_sheep_dye_wool(data);
            }
        }
        WitEventType::SheepRegrowWool => {
            let Ok(mut data) = event.get_sheep_regrow_wool() else {
                return;
            };
            let proto_data = Data::SheepRegrowWool(SheepRegrowWoolEvent {
                entity_id: data.entity_id,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_sheep_regrow_wool(data);
            }
        }
        WitEventType::SlimeSplit => {
            let Ok(mut data) = event.get_slime_split() else {
                return;
            };
            let proto_data = Data::SlimeSplit(SlimeSplitEvent {
                entity_id: data.entity_id,
                count: data.count,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::SlimeSplit(ev)) = resp.data.and_then(|d| d.data) {
                    data.count = ev.count;
                }
            }
            if blocking {
                let _ = event.set_slime_split(data);
            }
        }
        WitEventType::StriderTemperatureChange => {
            let Ok(mut data) = event.get_strider_temperature_change() else {
                return;
            };
            let proto_data = Data::StriderTemperatureChange(StriderTemperatureChangeEvent {
                entity_id: data.entity_id,
                is_shivering: data.is_shivering,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_strider_temperature_change(data);
            }
        }
        WitEventType::VillagerAcquireTrade => {
            let Ok(mut data) = event.get_villager_acquire_trade() else {
                return;
            };
            let proto_data = Data::VillagerAcquireTrade(VillagerAcquireTradeEvent {
                entity_id: data.entity_id,
                recipe_index: data.recipe_index,
                recipe: Some(proto_merchant_recipe(&data.recipe)),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                // AbstractVillager.tryAcquireTrade adds the recipe the listeners left.
                if let Some(Data::VillagerAcquireTrade(ev)) = resp.data.and_then(|d| d.data)
                    && let Some(recipe) = ev.recipe
                {
                    apply_merchant_recipe(&mut data.recipe, &recipe, true);
                }
            }
            if blocking {
                let _ = event.set_villager_acquire_trade(data);
            }
        }
        WitEventType::VillagerCareerChange => {
            let Ok(mut data) = event.get_villager_career_change() else {
                return;
            };
            let proto_data = Data::VillagerCareerChange(VillagerCareerChangeEvent {
                entity_id: data.entity_id,
                profession: data.profession.clone(),
                reason: data.reason.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                // The villager takes the profession the listeners left.
                if let Some(Data::VillagerCareerChange(ev)) = resp.data.and_then(|d| d.data)
                    && !ev.profession.is_empty()
                {
                    data.profession = ev.profession;
                }
            }
            if blocking {
                let _ = event.set_villager_career_change(&data);
            }
        }
        WitEventType::VillagerReplenishTrade => {
            let Ok(mut data) = event.get_villager_replenish_trade() else {
                return;
            };
            let proto_data = Data::VillagerReplenishTrade(VillagerReplenishTradeEvent {
                entity_id: data.entity_id,
                restock_quantity: data.restock_quantity,
                recipe: Some(proto_merchant_recipe(&data.recipe)),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                // Villager.restock keeps what the listeners set on the offer's own recipe, not its items.
                if let Some(Data::VillagerReplenishTrade(ev)) = resp.data.and_then(|d| d.data)
                    && let Some(recipe) = ev.recipe
                {
                    apply_merchant_recipe(&mut data.recipe, &recipe, false);
                }
            }
            if blocking {
                let _ = event.set_villager_replenish_trade(data);
            }
        }
        WitEventType::WardenAngerChange => {
            let Ok(mut data) = event.get_warden_anger_change() else {
                return;
            };
            let proto_data = Data::WardenAngerChange(WardenAngerChangeEvent {
                entity_id: data.entity_id,
                target_id: data.target_id,
                old_anger: data.old_anger,
                new_anger: data.new_anger,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::WardenAngerChange(ev)) = resp.data.and_then(|d| d.data) {
                    data.new_anger = ev.new_anger;
                }
            }
            if blocking {
                let _ = event.set_warden_anger_change(data);
            }
        }
        WitEventType::AreaEffectCloudApply => {
            let Ok(mut data) = event.get_area_effect_cloud_apply() else {
                return;
            };
            let proto_data = Data::AreaEffectCloudApply(AreaEffectCloudApplyEvent {
                entity_id: data.entity_id,
                affected_entities: data.affected_entities.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::AreaEffectCloudApply(ev)) = resp.data.and_then(|d| d.data) {
                    data.affected_entities = ev.affected_entities;
                }
            }
            if blocking {
                let _ = event.set_area_effect_cloud_apply(&data);
            }
        }
        WitEventType::ArrowBodyCountChange => {
            let Ok(mut data) = event.get_arrow_body_count_change() else {
                return;
            };
            let proto_data = Data::ArrowBodyCountChange(ArrowBodyCountChangeEvent {
                entity_id: data.entity_id,
                old_amount: data.old_amount,
                new_amount: data.new_amount,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::ArrowBodyCountChange(ev)) = resp.data.and_then(|d| d.data) {
                    data.new_amount = ev.new_amount;
                }
            }
            if blocking {
                let _ = event.set_arrow_body_count_change(data);
            }
        }
        WitEventType::BatToggleSleep => {
            let Ok(mut data) = event.get_bat_toggle_sleep() else {
                return;
            };
            let proto_data = Data::BatToggleSleep(BatToggleSleepEvent {
                entity_id: data.entity_id,
                is_awake: data.is_awake,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_bat_toggle_sleep(data);
            }
        }
        WitEventType::CreeperPower => {
            let Ok(mut data) = event.get_creeper_power() else {
                return;
            };
            let proto_data = Data::CreeperPower(CreeperPowerEvent {
                entity_id: data.entity_id,
                lightning_id: data.lightning_id,
                cause: data.cause.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_creeper_power(&data);
            }
        }
        WitEventType::EntityCombustByBlock => {
            let Ok(mut data) = event.get_entity_combust_by_block() else {
                return;
            };
            let proto_data = Data::EntityCombustByBlock(EntityCombustByBlockEvent {
                entity_id: data.entity_id,
                combuster_x: data.combuster.x,
                combuster_y: data.combuster.y,
                combuster_z: data.combuster.z,
                duration: data.duration,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::EntityCombustByBlock(ev)) = resp.data.and_then(|d| d.data) {
                    data.duration = ev.duration;
                }
            }
            if blocking {
                let _ = event.set_entity_combust_by_block(data);
            }
        }
        WitEventType::EntityCombustByEntity => {
            let Ok(mut data) = event.get_entity_combust_by_entity() else {
                return;
            };
            let proto_data = Data::EntityCombustByEntity(EntityCombustByEntityEvent {
                entity_id: data.entity_id,
                combuster_id: data.combuster_id,
                duration: data.duration,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::EntityCombustByEntity(ev)) = resp.data.and_then(|d| d.data) {
                    data.duration = ev.duration;
                }
            }
            if blocking {
                let _ = event.set_entity_combust_by_entity(data);
            }
        }
        WitEventType::EntityKnockbackByEntity => {
            let Ok(mut data) = event.get_entity_knockback_by_entity() else {
                return;
            };
            let proto_data = Data::EntityKnockbackByEntity(EntityKnockbackByEntityEvent {
                entity_id: data.entity_id,
                hit_by_id: data.hit_by_id,
                force: data.force,
                x: data.x,
                y: data.y,
                z: data.z,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(ev_data) = resp.data.and_then(|d| d.data) {
                    if let Data::EntityKnockbackByEntity(ev) = ev_data {
                        data.force = ev.force;
                        data.x = ev.x;
                        data.y = ev.y;
                        data.z = ev.z;
                    }
                }
            }
            if blocking {
                let _ = event.set_entity_knockback_by_entity(data);
            }
        }
        WitEventType::EntityPortalEnter => {
            let Ok(mut data) = event.get_entity_portal_enter() else {
                return;
            };
            let proto_data = Data::EntityPortalEnter(EntityPortalEnterEvent {
                entity_id: data.entity_id,
                location: Some(proto_block_position(&data.location)),
                portal_type: data.portal_type.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_entity_portal_enter(&data);
            }
        }
        WitEventType::EntityPortalExit => {
            let Ok(mut data) = event.get_entity_portal_exit() else {
                return;
            };
            let proto_data = Data::EntityPortalExit(EntityPortalExitEvent {
                entity_id: data.entity_id,
                from_world_uuid: wit_world_proto_uuid(&data.from_world),
                from_position: proto_vec3(data.from_position),
                from_yaw: data.from_yaw,
                from_pitch: data.from_pitch,
                to_world_uuid: wit_world_proto_uuid(&data.to_world),
                to_position: proto_vec3(data.to_position),
                to_yaw: data.to_yaw,
                to_pitch: data.to_pitch,
                before: proto_vec3(data.before),
                after: proto_vec3(data.after),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::EntityPortalExit(ev)) = resp.data.and_then(|d| d.data) {
                    data.from_position = wit_vec3(ev.from_position.as_ref(), data.from_position);
                    data.from_yaw = ev.from_yaw;
                    data.from_pitch = ev.from_pitch;
                    data.to_position = wit_vec3(ev.to_position.as_ref(), data.to_position);
                    data.to_yaw = ev.to_yaw;
                    data.to_pitch = ev.to_pitch;
                    data.after = wit_vec3(ev.after.as_ref(), data.after);
                    if let Some(world) = ev
                        .to_world_uuid
                        .and_then(|uuid| uuid::Uuid::parse_str(&uuid.value).ok())
                        .and_then(find_world_exact)
                    {
                        data.to_world = world;
                    }
                }
            }
            if blocking {
                let _ = event.set_entity_portal_exit(data);
            }
        }
        WitEventType::EntityRemove => {
            let Ok(mut data) = event.get_entity_remove() else {
                return;
            };
            let proto_data = Data::EntityRemove(EntityRemoveEvent {
                entity_id: data.entity_id,
                cause: data.cause.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_entity_remove(&data);
            }
        }
        WitEventType::EntityTargetBlock => {
            let Ok(mut data) = event.get_entity_target_block() else {
                return;
            };
            let proto_data = Data::EntityTargetBlock(EntityTargetBlockEvent {
                entity_id: data.entity_id,
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_entity_target_block(data);
            }
        }
        WitEventType::EntityUnleash => {
            let Ok(mut data) = event.get_entity_unleash() else {
                return;
            };
            let proto_data = Data::EntityUnleash(EntityUnleashEvent {
                entity_id: data.entity_id,
                reason: data.reason.clone(),
                drop_leash: data.drop_leash,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::EntityUnleash(ev)) = resp.data.and_then(|d| d.data) {
                    data.drop_leash = ev.drop_leash;
                }
            }
            if blocking {
                let _ = event.set_entity_unleash(&data);
            }
        }
        WitEventType::ExpBottle => {
            let Ok(mut data) = event.get_exp_bottle() else {
                return;
            };
            let proto_data = Data::ExpBottle(ExpBottleEvent {
                entity_id: data.entity_id,
                hit_entity_id: data.hit_entity_id,
                block_pos: data.block_pos.as_ref().map(proto_block_position),
                face: data.face.map(face_name),
                experience: data.experience,
                show_effect: data.show_effect,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::ExpBottle(ev)) = resp.data.and_then(|d| d.data) {
                    data.experience = ev.experience;
                    data.show_effect = ev.show_effect;
                }
            }
            if blocking {
                let _ = event.set_exp_bottle(data);
            }
        }
        WitEventType::HorseJump => {
            let Ok(mut data) = event.get_horse_jump() else {
                return;
            };
            let proto_data = Data::HorseJump(HorseJumpEvent {
                entity_id: data.entity_id,
                power: data.power,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_horse_jump(data);
            }
        }
        WitEventType::LingeringPotionSplash => {
            let Ok(mut data) = event.get_lingering_potion_splash() else {
                return;
            };
            let proto_data = Data::LingeringPotionSplash(LingeringPotionSplashEvent {
                entity_id: data.entity_id,
                location_x: data.location.x,
                location_y: data.location.y,
                location_z: data.location.z,
                potion_item: data.potion_item.clone(),
                cloud_id: data.cloud_id,
                allow_empty_cloud: data.allow_empty_cloud,
                hit_entity_id: data.hit_entity_id,
                hit_block: data.hit_block.map(|(pos, _)| proto_block_position(&pos)),
                hit_face: data
                    .hit_block
                    .map_or_else(String::new, |(_, face)| face_name(face)),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::LingeringPotionSplash(ev)) = resp.data.and_then(|d| d.data) {
                    data.allow_empty_cloud = ev.allow_empty_cloud;
                }
            }
            if blocking {
                let _ = event.set_lingering_potion_splash(&data);
            }
        }
        WitEventType::PigZap => {
            let Ok(mut data) = event.get_pig_zap() else {
                return;
            };
            let proto_data = Data::PigZap(PigZapEvent {
                entity_id: data.entity_id,
                lightning_id: data.lightning_id,
                pig_zombie_id: data.pig_zombie_id,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_pig_zap(data);
            }
        }
        WitEventType::PigZombieAnger => {
            let Ok(mut data) = event.get_pig_zombie_anger() else {
                return;
            };
            let proto_data = Data::PigZombieAnger(PigZombieAngerEvent {
                entity_id: data.entity_id,
                target_id: data.target_id,
                new_anger: data.new_anger,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::PigZombieAnger(ev)) = resp.data.and_then(|d| d.data) {
                    data.new_anger = ev.new_anger;
                }
            }
            if blocking {
                let _ = event.set_pig_zombie_anger(data);
            }
        }
        WitEventType::PotionSplash => {
            let Ok(mut data) = event.get_potion_splash() else {
                return;
            };
            let proto_data = Data::PotionSplash(PotionSplashEvent {
                entity_id: data.entity_id,
                location_x: data.location.x,
                location_y: data.location.y,
                location_z: data.location.z,
                potion_item: data.potion_item.clone(),
                affected_entities: data.affected_entities.iter().map(|e| e.entity_id).collect(),
                intensities: data.affected_entities.iter().map(|e| e.intensity).collect(),
                hit_entity_id: data.hit_entity_id,
                hit_block: data.hit_block.map(|(pos, _)| proto_block_position(&pos)),
                hit_face: data
                    .hit_block
                    .map_or_else(String::new, |(_, face)| face_name(face)),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(Data::PotionSplash(ev)) = resp.data.and_then(|d| d.data) {
                    data.affected_entities = ev
                        .affected_entities
                        .into_iter()
                        .zip(ev.intensities)
                        .map(|(entity_id, intensity)| WitSplashedEntity {
                            entity_id,
                            intensity,
                        })
                        .collect();
                }
            }
            if blocking {
                let _ = event.set_potion_splash(&data);
            }
        }
        WitEventType::SpawnerSpawn => {
            let Ok(mut data) = event.get_spawner_spawn() else {
                return;
            };
            let proto_data = Data::SpawnerSpawn(SpawnerSpawnEvent {
                entity_id: data.entity_id,
                spawner_pos_x: data.spawner_pos.x,
                spawner_pos_y: data.spawner_pos.y,
                spawner_pos_z: data.spawner_pos.z,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_spawner_spawn(data);
            }
        }
        WitEventType::TrialSpawnerSpawn => {
            let Ok(mut data) = event.get_trial_spawner_spawn() else {
                return;
            };
            let proto_data = Data::TrialSpawnerSpawn(TrialSpawnerSpawnEvent {
                entity_id: data.entity_id,
                spawner_pos_x: data.spawner_pos.x,
                spawner_pos_y: data.spawner_pos.y,
                spawner_pos_z: data.spawner_pos.z,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_trial_spawner_spawn(data);
            }
        }
        WitEventType::VillagerReputationChange => {
            let Ok(mut data) = event.get_villager_reputation_change() else {
                return;
            };
            let proto_data = Data::VillagerReputationChange(VillagerReputationChangeEvent {
                entity_id: data.entity_id,
                target_id: data.target_id,
                reputation_change: data.reputation_change,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_villager_reputation_change(data);
            }
        }
        WitEventType::AsyncPlayerPreLogin => {
            let Ok(mut data) = event.get_async_player_pre_login() else {
                return;
            };
            let proto_data = Data::AsyncPlayerPreLogin(AsyncPlayerPreLoginEvent {
                player_name: data.player_name.clone(),
                player_uuid: Some(Uuid {
                    value: data.player_uuid.clone(),
                }),
                ip_address: data.ip_address.clone(),
                kick_message: data.kick_message.to_json(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(ev_data) = resp.data.and_then(|d| d.data) {
                    if let Data::AsyncPlayerPreLogin(ev) = ev_data
                        && !ev.kick_message.is_empty()
                    {
                        data.kick_message = wit_text_from_proto(&ev.kick_message);
                    }
                }
            }
            if blocking {
                let _ = event.set_async_player_pre_login(data);
            }
        }
        WitEventType::PlayerAdvancementDone => {
            let Ok(mut data) = event.get_player_advancement_done() else {
                return;
            };
            let proto_data = Data::PlayerAdvancementDone(PlayerAdvancementDoneEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                advancement_id: data.advancement_id.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_player_advancement_done(data);
            }
        }
        WitEventType::PlayerAnimation => {
            let Ok(mut data) = event.get_player_animation() else {
                return;
            };
            let proto_data = Data::PlayerAnimation(PlayerAnimationEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                animation_type: data.animation_type.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_player_animation(data);
            }
        }
        WitEventType::PlayerArmorStandManipulate => {
            let Ok(mut data) = event.get_player_armor_stand_manipulate() else {
                return;
            };
            let proto_data = Data::PlayerArmorStandManipulate(PlayerArmorStandManipulateEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                armor_stand_id: data.armor_stand_id,
                slot: u32::from(data.slot),
                off_hand: data.off_hand,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_player_armor_stand_manipulate(data);
            }
        }
        WitEventType::PlayerBucketEntity => {
            let Ok(mut data) = event.get_player_bucket_entity() else {
                return;
            };
            let proto_data = Data::PlayerBucketEntity(PlayerBucketEntityEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                entity_id: data.entity_id,
                original_bucket: Some(wit_item_to_proto(Some(&data.original_bucket))),
                entity_bucket: Some(wit_item_to_proto(Some(&data.entity_bucket))),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_player_bucket_entity(data);
            }
        }
        WitEventType::PlayerChangedWorld => {
            let Ok(mut data) = event.get_player_changed_world() else {
                return;
            };
            let proto_data = Data::PlayerChangedWorld(PlayerChangedWorldEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                from_world_uuid: wit_world_proto_uuid(&data.from_world),
                to_world_uuid: wit_world_proto_uuid(&data.to_world),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_player_changed_world(data);
            }
        }
        WitEventType::PlayerChannel => {
            let Ok(mut data) = event.get_player_channel() else {
                return;
            };
            let proto_data = Data::PlayerChannel(PlayerChannelEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                channel: data.channel.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_player_channel(data);
            }
        }
        WitEventType::PlayerCommandPreprocess => {
            let Ok(mut data) = event.get_player_command_preprocess() else {
                return;
            };
            let proto_data = Data::PlayerCommandPreprocess(PlayerCommandPreprocessEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                command: data.command.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(ev_data) = resp.data.and_then(|d| d.data) {
                    match ev_data {
                        Data::PlayerCommandPreprocess(ev) if !ev.command.is_empty() => {
                            data.command = ev.command;
                        }
                        _ => {}
                    }
                }
            }
            if blocking {
                let _ = event.set_player_command_preprocess(data);
            }
        }
        WitEventType::PlayerCommandSend => {
            let Ok(mut data) = event.get_player_command_send() else {
                return;
            };
            let proto_data = Data::PlayerCommandSend(PlayerCommandSendEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                commands: data.commands.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player))
                && let Some(Data::PlayerCommandSend(ev)) = resp.data.and_then(|d| d.data)
            {
                // What the plugins left; Pumpkin sends only names it offered (removals only).
                data.commands = ev.commands;
            }
            if blocking {
                let _ = event.set_player_command_send(data);
            }
        }
        WitEventType::PlayerEditBook => {
            let Ok(mut data) = event.get_player_edit_book() else {
                return;
            };
            let proto_data = Data::PlayerEditBook(PlayerEditBookEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                slot: data.slot,
                pages: data.pages.clone(),
                title: data.title.clone(),
                signing: data.signing,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(Data::PlayerEditBook(ev)) = resp.data.and_then(|d| d.data) {
                    data.pages = ev.pages.clone();
                    data.title = ev.title.clone();
                    data.signing = ev.signing;
                }
            }
            if blocking {
                let _ = event.set_player_edit_book(data);
            }
        }
        WitEventType::PlayerElytraBoost => {
            let Ok(mut data) = event.get_player_elytra_boost() else {
                return;
            };
            let proto_data = Data::PlayerElytraBoost(PlayerElytraBoostEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                firework_id: data.firework_id,
                item: Some(wit_item_to_proto(Some(&data.item))),
                off_hand: matches!(data.hand, WitHand::Left),
                should_consume: data.should_consume,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(Data::PlayerElytraBoost(ev)) = resp.data.and_then(|d| d.data) {
                    data.should_consume = ev.should_consume;
                }
            }
            if blocking {
                let _ = event.set_player_elytra_boost(data);
            }
        }
        WitEventType::PlayerExpCooldownChange => {
            let Ok(mut data) = event.get_player_exp_cooldown_change() else {
                return;
            };
            let proto_data = Data::PlayerExpCooldownChange(PlayerExpCooldownChangeEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                new_cooldown: data.new_cooldown,
                reason: data.reason.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                if let Some(Data::PlayerExpCooldownChange(ev)) = resp.data.and_then(|d| d.data) {
                    data.new_cooldown = ev.new_cooldown;
                }
            }
            if blocking {
                let _ = event.set_player_exp_cooldown_change(data);
            }
        }
        WitEventType::PlayerHarvestBlock => {
            let Ok(mut data) = event.get_player_harvest_block() else {
                return;
            };
            let proto_data = Data::PlayerHarvestBlock(PlayerHarvestBlockEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                block_pos: Some(proto_block_position(&data.block_pos)),
                harvested_items: data
                    .harvested_items
                    .iter()
                    .map(|item| wit_item_to_proto(Some(item)))
                    .collect(),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(Data::PlayerHarvestBlock(ev)) = resp.data.and_then(|d| d.data) {
                    data.harvested_items = ev
                        .harvested_items
                        .iter()
                        .map(|item| wit_item_or_empty(Some(item)))
                        .collect();
                }
            }
            if blocking {
                let _ = event.set_player_harvest_block(data);
            }
        }
        WitEventType::PlayerHideEntity => {
            let Ok(mut data) = event.get_player_hide_entity() else {
                return;
            };
            let proto_data = Data::PlayerHideEntity(PlayerHideEntityEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                entity_id: data.entity_id,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_player_hide_entity(data);
            }
        }
        WitEventType::PlayerItemBreak => {
            let Ok(data) = event.get_player_item_break() else {
                return;
            };
            let proto_data = Data::PlayerItemBreak(PlayerItemBreakEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                item: Some(wit_item_to_proto(Some(&data.item))),
            });
            dispatch_event(proto_data, Some(&data.player));
        }
        WitEventType::PlayerItemMend => {
            let Ok(mut data) = event.get_player_item_mend() else {
                return;
            };
            let proto_data = Data::PlayerItemMend(PlayerItemMendEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                item_name: data.item_name.clone(),
                repair_amount: data.repair_amount,
                exp_consumed: data.exp_consumed,
                orb_id: data.orb_id,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_player_item_mend(data);
            }
        }
        WitEventType::PlayerKick => {
            let Ok(mut data) = event.get_player_kick() else {
                return;
            };
            let proto_data = Data::PlayerKick(PlayerKickEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                reason: data.reason.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(ev_data) = resp.data.and_then(|d| d.data) {
                    if let Data::PlayerKick(ev) = ev_data
                        && !ev.reason.is_empty()
                    {
                        data.reason = ev.reason;
                    }
                }
            }
            if blocking {
                let _ = event.set_player_kick(data);
            }
        }
        WitEventType::PlayerLeashEntity => {
            let Ok(mut data) = event.get_player_leash_entity() else {
                return;
            };
            let proto_data = Data::PlayerLeashEntity(PlayerLeashEntityEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                entity_id: data.entity_id,
                holder_id: data.holder_id,
                off_hand: matches!(data.hand, WitHand::Left),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_player_leash_entity(data);
            }
        }
        WitEventType::PlayerLevelChange => {
            let Ok(data) = event.get_player_level_change() else {
                return;
            };
            let proto_data = Data::PlayerLevelChange(PlayerLevelChangeEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                old_level: data.old_level,
                new_level: data.new_level,
            });
            let _ = dispatch_event(proto_data, Some(&data.player));
        }
        WitEventType::PlayerLocaleChange => {
            let Ok(mut data) = event.get_player_locale_change() else {
                return;
            };
            let proto_data = Data::PlayerLocaleChange(PlayerLocaleChangeEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                new_locale: data.new_locale.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_player_locale_change(data);
            }
        }
        WitEventType::PlayerNameEntity => {
            let Ok(mut data) = event.get_player_name_entity() else {
                return;
            };
            let proto_data = Data::PlayerNameEntity(PlayerNameEntityEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                entity_id: data.entity_id,
                name: data.name.as_ref().map(WitTextComponent::to_json),
                persistent: data.persistent,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(Data::PlayerNameEntity(ev)) = resp.data.and_then(|d| d.data) {
                    data.entity_id = ev.entity_id;
                    data.name = ev.name.as_deref().map(wit_text_from_proto);
                    data.persistent = ev.persistent;
                }
            }
            if blocking {
                let _ = event.set_player_name_entity(data);
            }
        }
        WitEventType::PlayerOpenSign => {
            let Ok(mut data) = event.get_player_open_sign() else {
                return;
            };
            let proto_data = Data::PlayerOpenSign(PlayerOpenSignEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                block_pos: Some(proto_block_position(&data.block_pos)),
                is_front: data.is_front,
                cause: data.cause.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_player_open_sign(data);
            }
        }
        WitEventType::PlayerPortal => {
            let Ok(mut data) = event.get_player_portal() else {
                return;
            };
            let proto_data = Data::PlayerPortal(PlayerPortalEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                from_pos: Some(proto_block_position(&data.from_pos)),
                cause: data.cause.clone(),
                to_world_uuid: wit_world_proto_uuid(&data.to_world),
                to_position: proto_vec3(data.to_position),
                yaw: data.yaw,
                pitch: data.pitch,
                search_radius: data.search_radius,
                can_create_portal: data.can_create_portal,
                creation_radius: data.creation_radius,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(Data::PlayerPortal(ev)) = resp.data.and_then(|d| d.data) {
                    data.to_world = ev
                        .to_world_uuid
                        .and_then(|uuid| uuid::Uuid::parse_str(&uuid.value).ok())
                        .and_then(find_world_exact)
                        .unwrap_or(data.to_world);
                    data.to_position = wit_vec3(ev.to_position.as_ref(), data.to_position);
                    data.yaw = ev.yaw;
                    data.pitch = ev.pitch;
                    data.search_radius = ev.search_radius;
                    data.can_create_portal = ev.can_create_portal;
                    data.creation_radius = ev.creation_radius;
                }
            }
            if blocking {
                let _ = event.set_player_portal(data);
            }
        }
        WitEventType::PlayerPreLogin => {
            let Ok(mut data) = event.get_player_pre_login() else {
                return;
            };
            let proto_data = Data::PlayerPreLogin(PlayerPreLoginEvent {
                player_name: data.player_name.clone(),
                player_uuid: Some(Uuid {
                    value: data.player_uuid.clone(),
                }),
                ip_address: data.ip_address.clone(),
                kick_message: data.kick_message.to_json(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
                if let Some(ev_data) = resp.data.and_then(|d| d.data) {
                    if let Data::PlayerPreLogin(ev) = ev_data
                        && !ev.kick_message.is_empty()
                    {
                        data.kick_message = wit_text_from_proto(&ev.kick_message);
                    }
                }
            }
            if blocking {
                let _ = event.set_player_pre_login(data);
            }
        }
        WitEventType::PlayerRiptide => {
            let Ok(mut data) = event.get_player_riptide() else {
                return;
            };
            let proto_data = Data::PlayerRiptide(PlayerRiptideEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                item: Some(wit_item_to_proto(Some(&data.item))),
                velocity: proto_vec3(data.velocity),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_player_riptide(data);
            }
        }
        WitEventType::PlayerShearEntity => {
            let Ok(mut data) = event.get_player_shear_entity() else {
                return;
            };
            let proto_data = Data::PlayerShearEntity(PlayerShearEntityEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                entity_id: data.entity_id,
                item: Some(wit_item_to_proto(Some(&data.item))),
                off_hand: matches!(data.hand, WitHand::Left),
                drops: data
                    .drops
                    .iter()
                    .map(|item| wit_item_to_proto(Some(item)))
                    .collect(),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(Data::PlayerShearEntity(ev)) = resp.data.and_then(|d| d.data) {
                    data.drops = ev
                        .drops
                        .iter()
                        .map(|item| wit_item_or_empty(Some(item)))
                        .collect();
                }
            }
            if blocking {
                let _ = event.set_player_shear_entity(data);
            }
        }
        WitEventType::PlayerShowEntity => {
            let Ok(mut data) = event.get_player_show_entity() else {
                return;
            };
            let proto_data = Data::PlayerShowEntity(PlayerShowEntityEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                entity_id: data.entity_id,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_player_show_entity(data);
            }
        }
        WitEventType::PlayerSpawnChange => {
            let Ok(mut data) = event.get_player_spawn_change() else {
                return;
            };
            let proto_data = Data::PlayerSpawnChange(PlayerSpawnChangeEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                spawn_world_uuid: wit_world_proto_uuid(&data.spawn_world),
                new_spawn: data.new_spawn.as_ref().map(proto_block_position),
                yaw: data.yaw,
                pitch: data.pitch,
                forced: data.forced,
                cause: data.cause.clone(),
                notify: data.notify,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(Data::PlayerSpawnChange(ev)) = resp.data.and_then(|d| d.data) {
                    data.new_spawn = ev.new_spawn.as_ref().map(wit_block_position);
                    data.yaw = ev.yaw;
                    data.pitch = ev.pitch;
                    data.forced = ev.forced;
                    data.notify = ev.notify;
                }
            }
            if blocking {
                let _ = event.set_player_spawn_change(data);
            }
        }
        WitEventType::PlayerStatisticIncrement => {
            let Ok(mut data) = event.get_player_statistic_increment() else {
                return;
            };
            let proto_data = Data::PlayerStatisticIncrement(PlayerStatisticIncrementEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                statistic_id: data.statistic_id.clone(),
                amount: data.amount,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_player_statistic_increment(data);
            }
        }
        WitEventType::PlayerSwapHands => {
            let Ok(mut data) = event.get_player_swap_hands() else {
                return;
            };
            let proto_data = Data::PlayerSwapHands(PlayerSwapHandsEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                main_hand_item: Some(wit_item_to_proto(Some(&data.main_hand_item))),
                off_hand_item: Some(wit_item_to_proto(Some(&data.off_hand_item))),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(Data::PlayerSwapHands(ev)) = resp.data.and_then(|d| d.data) {
                    data.main_hand_item = wit_item_or_empty(ev.main_hand_item.as_ref());
                    data.off_hand_item = wit_item_or_empty(ev.off_hand_item.as_ref());
                }
            }
            if blocking {
                let _ = event.set_player_swap_hands(data);
            }
        }
        WitEventType::PlayerLecternPageChange => {
            let Ok(mut data) = event.get_player_lectern_page_change() else {
                return;
            };
            let proto_data = Data::PlayerLecternPageChange(PlayerLecternPageChangeEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                old_page: data.old_page,
                new_page: data.new_page,
                forward: data.forward,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(Data::PlayerLecternPageChange(ev)) = resp.data.and_then(|d| d.data) {
                    data.new_page = ev.new_page;
                }
            }
            if blocking {
                let _ = event.set_player_lectern_page_change(data);
            }
        }
        WitEventType::PlayerTakeLecternBook => {
            let Ok(mut data) = event.get_player_take_lectern_book() else {
                return;
            };
            let proto_data = Data::PlayerTakeLecternBook(PlayerTakeLecternBookEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                block_x: data.block_pos.x,
                block_y: data.block_pos.y,
                block_z: data.block_pos.z,
                book_name: data.book.get_registry_key(),
                book_count: i32::from(data.book.get_count()),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_player_take_lectern_book(data);
            }
        }
        WitEventType::PlayerUnleashEntity => {
            let Ok(mut data) = event.get_player_unleash_entity() else {
                return;
            };
            let proto_data = Data::PlayerUnleashEntity(PlayerUnleashEntityEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                entity_id: data.entity_id,
                off_hand: matches!(data.hand, WitHand::Left),
                drop_leash: data.drop_leash,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(Data::PlayerUnleashEntity(ev)) = resp.data.and_then(|d| d.data) {
                    data.drop_leash = ev.drop_leash;
                }
            }
            if blocking {
                let _ = event.set_player_unleash_entity(data);
            }
        }
        WitEventType::PlayerVelocity => {
            let Ok(mut data) = event.get_player_velocity() else {
                return;
            };
            let proto_data = Data::PlayerVelocity(PlayerVelocityEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                velocity_x: data.velocity.0,
                velocity_y: data.velocity.1,
                velocity_z: data.velocity.2,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(ev_data) = resp.data.and_then(|d| d.data) {
                    if let Data::PlayerVelocity(ev) = ev_data {
                        data.velocity = (ev.velocity_x, ev.velocity_y, ev.velocity_z);
                    }
                }
            }
            if blocking {
                let _ = event.set_player_velocity(data);
            }
        }
        WitEventType::PlayerInput => {
            let Ok(data) = event.get_player_input() else {
                return;
            };
            let proto_data = Data::PlayerInput(PlayerInputEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                input: data.input,
            });
            dispatch_event(proto_data, Some(&data.player));
        }
        WitEventType::PlayerInteractAtEntity => {
            let Ok(mut data) = event.get_player_interact_at_entity() else {
                return;
            };
            let proto_data = Data::PlayerInteractAtEntity(PlayerInteractAtEntityEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                entity_id: data.entity_id,
                clicked_x: data.clicked_x,
                clicked_y: data.clicked_y,
                clicked_z: data.clicked_z,
                hand: u32::from(data.hand),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_player_interact_at_entity(data);
            }
        }
        WitEventType::PlayerLinksSend => {
            let Ok(mut data) = event.get_player_links_send() else {
                return;
            };
            // The player is still configured: no player resource, only the profile.
            let proto_data = Data::PlayerLinksSend(PlayerLinksSendEvent {
                player_uuid: data
                    .player_uuid
                    .parse::<uuid::Uuid>()
                    .ok()
                    .and_then(proto_uuid),
                player_name: data.player_name.clone(),
                address: data.ip_address.clone(),
                links: data.links.iter().map(proto_server_link).collect(),
            });
            if let Some(resp) = dispatch_event(proto_data, None)
                && let Some(Data::PlayerLinksSend(ev)) = resp.data.and_then(|d| d.data)
            {
                data.links = ev.links.iter().filter_map(wit_server_link).collect();
            }
            if blocking {
                let _ = event.set_player_links_send(data);
            }
        }
        WitEventType::PlayerPickupArrow => {
            let Ok(mut data) = event.get_player_pickup_arrow() else {
                return;
            };
            let proto_data = Data::PlayerPickupArrow(PlayerPickupArrowEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                arrow_id: data.arrow_id,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_player_pickup_arrow(data);
            }
        }
        WitEventType::PlayerRecipeBookClick => {
            let Ok(mut data) = event.get_player_recipe_book_click() else {
                return;
            };
            let proto_data = Data::PlayerRecipeBookClick(PlayerRecipeBookClickEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                recipe_id: data.recipe_id.clone(),
                make_all: data.make_all,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(Data::PlayerRecipeBookClick(ev)) = resp.data.and_then(|d| d.data) {
                    data.recipe_id = ev.recipe_id;
                    data.make_all = ev.make_all;
                }
            }
            if blocking {
                let _ = event.set_player_recipe_book_click(data);
            }
        }
        WitEventType::PlayerRecipeBookSettingsChange => {
            let Ok(mut data) = event.get_player_recipe_book_settings_change() else {
                return;
            };
            let proto_data =
                Data::PlayerRecipeBookSettingsChange(PlayerRecipeBookSettingsChangeEvent {
                    player_uuid: wit_player_proto_uuid(&data.player),
                    book_type: data.book_type.clone(),
                    is_open: data.is_open,
                    is_filtering: data.is_filtering,
                });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_player_recipe_book_settings_change(data);
            }
        }
        WitEventType::PlayerRecipeDiscover => {
            let Ok(mut data) = event.get_player_recipe_discover() else {
                return;
            };
            let proto_data = Data::PlayerRecipeDiscover(PlayerRecipeDiscoverEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                recipe_id: data.recipe_id.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_player_recipe_discover(data);
            }
        }
        WitEventType::PlayerRegisterChannel => {
            let Ok(mut data) = event.get_player_register_channel() else {
                return;
            };
            let proto_data = Data::PlayerRegisterChannel(PlayerRegisterChannelEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                channel: data.channel.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_player_register_channel(data);
            }
        }
        WitEventType::PlayerResourcePackStatus => {
            let Ok(mut data) = event.get_player_resource_pack_status() else {
                return;
            };
            let proto_data = Data::PlayerResourcePackStatus(PlayerResourcePackStatusEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                pack_id: data.pack_id.clone(),
                status: data.status.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_player_resource_pack_status(data);
            }
        }
        WitEventType::PlayerSpawnLocation => {
            let Ok(mut data) = event.get_player_spawn_location() else {
                return;
            };
            let proto_data = Data::PlayerSpawnLocation(PlayerSpawnLocationEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                spawn_pos: proto_vec3(data.spawn_pos),
                world_uuid: wit_world_proto_uuid(&data.target_world),
                yaw: data.yaw,
                pitch: data.pitch,
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
                if let Some(Data::PlayerSpawnLocation(ev)) = resp.data.and_then(|d| d.data) {
                    data.spawn_pos = wit_vec3(ev.spawn_pos.as_ref(), data.spawn_pos);
                    data.target_world = ev
                        .world_uuid
                        .and_then(|uuid| uuid::Uuid::parse_str(&uuid.value).ok())
                        .and_then(find_world_exact)
                        .unwrap_or(data.target_world);
                    data.yaw = ev.yaw;
                    data.pitch = ev.pitch;
                }
            }
            if blocking {
                let _ = event.set_player_spawn_location(data);
            }
        }
        WitEventType::PlayerUnregisterChannel => {
            let Ok(mut data) = event.get_player_unregister_channel() else {
                return;
            };
            let proto_data = Data::PlayerUnregisterChannel(PlayerUnregisterChannelEvent {
                player_uuid: wit_player_proto_uuid(&data.player),
                channel: data.channel.clone(),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_player_unregister_channel(data);
            }
        }
        WitEventType::RaidFinish => {
            let Ok(mut data) = event.get_raid_finish() else {
                return;
            };
            // The core event has no raid, world or winners yet.
            let proto_data = Data::RaidFinish(RaidFinishEvent {
                victory: data.victory,
                raid: None,
                world_uuid: None,
                winners: Vec::new(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_raid_finish(data);
            }
        }
        WitEventType::RaidSpawnWave => {
            let Ok(mut data) = event.get_raid_spawn_wave() else {
                return;
            };
            let proto_data = Data::RaidSpawnWave(RaidSpawnWaveEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                wave: data.wave,
                block_x: data.pos.x,
                block_y: data.pos.y,
                block_z: data.pos.z,
                // The core event has no raid, leader or raiders yet.
                raid: None,
                leader_uuid: None,
                raiders: Vec::new(),
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_raid_spawn_wave(data);
            }
        }
        WitEventType::RaidStop => {
            let Ok(mut data) = event.get_raid_stop() else {
                return;
            };
            // The core event has no raid or world yet.
            let proto_data = Data::RaidStop(RaidStopEvent {
                reason: data.reason.clone(),
                raid: None,
                world_uuid: None,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_raid_stop(&data);
            }
        }
        WitEventType::RaidTrigger => {
            let Ok(mut data) = event.get_raid_trigger() else {
                return;
            };
            let proto_data = Data::RaidTrigger(RaidTriggerEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                block_x: data.pos.x,
                block_y: data.pos.y,
                block_z: data.pos.z,
                player_uuid: wit_player_proto_uuid(&data.player),
                raid: Some(wit_raid_to_proto(&data.raid)),
            });
            if let Some(resp) = dispatch_event(proto_data, Some(&data.player)) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_raid_trigger(data);
            }
        }
        WitEventType::LightningStrike => {
            let Ok(mut data) = event.get_lightning_strike() else {
                return;
            };
            let proto_data = Data::LightningStrike(LightningStrikeEvent {
                world_uuid: wit_world_proto_uuid(&data.target_world),
                pos_x: data.position.0,
                pos_y: data.position.1,
                pos_z: data.position.2,
                is_effect: data.is_effect,
            });
            if let Some(resp) = dispatch_event(proto_data, None) {
                data.cancelled = resp.cancelled;
            }
            if blocking {
                let _ = event.set_lightning_strike(data);
            }
        }
        _ => {}
    }
}

fn wit_vec3(at: Option<&Vec3>, or: (f64, f64, f64)) -> (f64, f64, f64) {
    at.map_or(or, |at| (at.x, at.y, at.z))
}

fn proto_effect(
    effect: &crate::wit::WitEffectData,
) -> crate::proto::patchbukkit::entity::PotionEffectProto {
    crate::proto::patchbukkit::entity::PotionEffectProto {
        effect_type: effect.effect.clone(),
        duration: effect.duration,
        amplifier: i32::from(effect.amplifier),
        ambient: effect.ambient,
        show_particles: effect.show_particles,
        show_icon: effect.show_icon,
    }
}
