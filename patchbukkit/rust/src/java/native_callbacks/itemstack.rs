use std::collections::HashMap;

use crate::{
    java::native_callbacks::{
        CALLBACK_CONTEXT,
        nbt::{bytes_to_tree, tree_to_bytes},
        utils::with_player,
        world::{ensure_chunk_loaded, find_world},
    },
    proto::patchbukkit::{
        common::{BlockPosition, Uuid},
        itemstack::{
            CloseContainerRequest, CloseContainerResponse, GetEntityEquipmentResponse,
            GetPlayerEnderChestResponse, GetPlayerInventoryResponse, ItemStack as ProtoItemStack,
            OpenScreen, SetBlockInventorySlotRequest, SetContainerSlotRequest,
            SetOpenScreenRequest, SetPlayerEnderChestSlotRequest, SetPlayerEquipmentRequest,
            SetPlayerInventorySlotRequest, SetPlayerSelectedSlotRequest,
        },
    },
    wit::{
        WitBlockPos, WitEquipmentSlot, WitInventory, WitInventoryCloseReason, WitItemSnapshot,
        WitItemStack, WitNbtTree, WitTextComponent, enchantment_from_name, enchantment_to_name,
        to_wit_uuid,
    },
};

pub(crate) fn empty_proto_item() -> ProtoItemStack {
    ProtoItemStack {
        r#type: "minecraft:air".to_string(),
        amount: 0,
        damage: 0,
        custom_name: String::new(),
        lore: Vec::new(),
        enchantments: HashMap::new(),
        unbreakable: false,
        custom_data: Vec::new(),
        item_nbt: Vec::new(),
    }
}

pub(crate) fn wit_item_to_proto(stack: Option<&WitItemStack>) -> ProtoItemStack {
    let Some(stack) = stack else {
        return empty_proto_item();
    };
    let WitItemSnapshot {
        registry_key,
        count,
        damage,
        unbreakable,
        custom_name,
        lore,
        enchantments,
        raw_custom_data,
        nbt,
    } = stack.snapshot().unwrap_or_else(|| read_item(stack));
    if count == 0 || registry_key == "air" || registry_key == "minecraft:air" {
        return empty_proto_item();
    }

    let r#type = if registry_key.starts_with("minecraft:") {
        registry_key
    } else {
        format!("minecraft:{registry_key}")
    };
    let to_bytes = |tree: Option<WitNbtTree>| {
        tree.and_then(|tree| tree_to_bytes(&tree))
            .unwrap_or_default()
    };

    ProtoItemStack {
        r#type,
        amount: u32::from(count),
        damage: damage.max(0) as u32,
        custom_name: custom_name.unwrap_or_default(),
        lore,
        enchantments: enchantments
            .into_iter()
            .map(|value| {
                let key = format!("minecraft:{}", enchantment_to_name(value.enchantment));
                (key, value.level.max(1))
            })
            .collect(),
        unbreakable,
        custom_data: to_bytes(raw_custom_data),
        item_nbt: to_bytes(nbt),
    }
}

/// Like [`WitItemStack::snapshot`], but waits while something else is using the stack.
fn read_item(stack: &WitItemStack) -> WitItemSnapshot {
    WitItemSnapshot {
        registry_key: stack.get_registry_key(),
        count: stack.get_count(),
        damage: stack.get_damage(),
        unbreakable: stack.is_unbreakable(),
        custom_name: stack.get_custom_name().map(|name| name.get_text()),
        lore: stack
            .get_lore()
            .into_iter()
            .map(|line| line.get_text())
            .collect(),
        enchantments: stack.get_enchantments(),
        raw_custom_data: stack.get_raw_custom_data(),
        nbt: stack.to_nbt().ok().flatten(),
    }
}

fn set_custom_data_bytes(stack: &WitItemStack, data: &[u8]) {
    if let Some(tree) = bytes_to_tree(data) {
        let _ = stack.set_raw_custom_data(&tree);
    }
}

pub(crate) fn proto_item_to_wit(proto: Option<&ProtoItemStack>) -> Option<WitItemStack> {
    let proto = proto?;
    if proto.amount == 0 || proto.r#type.is_empty() {
        return None;
    }
    let clean_type = proto
        .r#type
        .strip_prefix("minecraft:")
        .unwrap_or(&proto.r#type);
    if clean_type == "air" {
        return None;
    }

    if !proto.item_nbt.is_empty()
        && let Some(stack) =
            bytes_to_tree(&proto.item_nbt).and_then(|tree| WitItemStack::from_nbt(&tree))
    {
        if !proto.custom_data.is_empty() && stack.get_raw_custom_data().is_none() {
            set_custom_data_bytes(&stack, &proto.custom_data);
        }
        return Some(stack);
    }

    let stack = WitItemStack::new(clean_type, proto.amount.min(255) as u8);
    if proto.damage > 0 {
        stack.set_damage(proto.damage as i32);
    }
    if !proto.custom_name.is_empty() {
        stack.set_custom_name(Some(WitTextComponent::text(&proto.custom_name)));
    }
    if !proto.lore.is_empty() {
        let lines: Vec<WitTextComponent> = proto
            .lore
            .iter()
            .map(|line| WitTextComponent::text(line))
            .collect();
        stack.set_lore(lines);
    }
    for (enc_key, lvl) in &proto.enchantments {
        if let Some(enc) = enchantment_from_name(enc_key) {
            stack.add_enchantment(enc, (*lvl).max(1));
        }
    }
    if proto.unbreakable {
        stack.set_unbreakable(true);
    }
    if !proto.custom_data.is_empty() {
        set_custom_data_bytes(&stack, &proto.custom_data);
    }
    Some(stack)
}

pub(crate) fn proto_item_or_air(proto: &ProtoItemStack) -> WitItemStack {
    proto_item_to_wit(Some(proto)).unwrap_or_else(|| WitItemStack::new("air", 0))
}

/// Whether `now` is the stack `before` with another count or wear.
fn is_used_stack(before: &ProtoItemStack, now: &ProtoItemStack) -> bool {
    let Some(expected) = proto_item_to_wit(Some(before)) else {
        return false;
    };
    expected.set_count(now.amount.min(255) as u8);
    if now.damage != before.damage {
        expected.set_damage(now.damage as i32);
    }
    wit_item_to_proto(Some(&expected)) == *now
}

/// Carries a change that a plugin made to the stack in `slot` over to Pumpkin.
///
/// `before` is the stack as the plugin saw it. Pumpkin may have used the stack since then, so only
/// the difference in count and wear counts. If the slot holds another stack by now, the plugin's
/// stack is no longer in the inventory and the change has no effect there. Returns that other stack.
fn change_stack(
    inventory: &WitInventory,
    slot: u32,
    before: &ProtoItemStack,
    after: &ProtoItemStack,
) -> Option<ProtoItemStack> {
    let only_count = ProtoItemStack {
        amount: before.amount,
        ..after.clone()
    } == *before;
    // Fails only if the slot changes between the two calls.
    for _ in 0..3 {
        let current = inventory.get_item(slot);
        let now = wit_item_to_proto(current.as_ref());
        if now != *before && !is_used_stack(before, &now) {
            return Some(now);
        }
        let count = (now.amount + after.amount)
            .saturating_sub(before.amount)
            .min(255) as u8;
        let changed = if count == 0 {
            None
        } else if only_count {
            inventory.get_item(slot)
        } else {
            proto_item_to_wit(Some(after))
        };
        if let Some(changed) = &changed {
            changed.set_count(count);
            if !only_count && now.damage != before.damage {
                let wear = now.damage as i32 - before.damage as i32;
                changed.set_damage((after.damage as i32 + wear).max(0));
            }
        }
        if inventory.replace_item(slot, current, changed) {
            break;
        }
    }
    None
}

pub fn ffi_native_bridge_set_block_inventory_slot_impl(
    request: SetBlockInventorySlotRequest,
) -> Option<ProtoItemStack> {
    let world = find_world(request.world_uuid.as_ref())?;
    let position = request.position?;
    ensure_chunk_loaded(&world, position.x, position.z);
    let inventory = world.get_block_inventory(WitBlockPos {
        x: position.x,
        y: position.y,
        z: position.z,
    })?;
    if request.slot >= inventory.get_size() {
        return None;
    }
    if let Some(before) = &request.changed_from {
        return change_stack(&inventory, request.slot, before, request.item.as_ref()?);
    }
    inventory.set_item(request.slot, proto_item_to_wit(request.item.as_ref()));
    None
}

pub fn ffi_native_bridge_get_player_inventory_impl(
    request: Uuid,
) -> Option<GetPlayerInventoryResponse> {
    with_player(Some(&request), |player| {
        let inv = player.get_inventory();
        let selected_slot = u32::from(inv.get_selected_slot());
        let main_inventory = inv
            .get_storage_contents()
            .iter()
            .map(|opt| wit_item_to_proto(opt.as_ref()))
            .collect();

        GetPlayerInventoryResponse {
            main_inventory,
            selected_slot,
            off_hand: Some(wit_item_to_proto(inv.get_off_hand().as_ref())),
            helmet: Some(wit_item_to_proto(inv.get_helmet().as_ref())),
            chestplate: Some(wit_item_to_proto(inv.get_chestplate().as_ref())),
            leggings: Some(wit_item_to_proto(inv.get_leggings().as_ref())),
            boots: Some(wit_item_to_proto(inv.get_boots().as_ref())),
        }
    })
}

pub fn ffi_native_bridge_set_player_inventory_slot_impl(
    request: SetPlayerInventorySlotRequest,
) -> Option<()> {
    let slot = request.slot;
    let item = proto_item_to_wit(request.item.as_ref());

    with_player(request.uuid.as_ref(), |player| {
        let inv = player.get_inventory();
        if let (Some(before), Some(after)) = (&request.changed_from, &request.item) {
            change_stack(&inv.as_inventory(), slot, before, after);
            return;
        }
        if slot < 36 {
            inv.as_inventory().set_item(slot, item);
        } else {
            match slot {
                36 => inv.set_boots(item),
                37 => inv.set_leggings(item),
                38 => inv.set_chestplate(item),
                39 => inv.set_helmet(item),
                40 => inv.set_off_hand(item),
                _ => {}
            }
        }
        inv.sync();
    })
}

pub fn ffi_native_bridge_get_open_screen_impl(request: Uuid) -> Option<OpenScreen> {
    with_player(Some(&request), |player| {
        let screen = player.get_open_screen();
        OpenScreen {
            window_id: u32::from(screen.window_id),
            window_type: screen.window_type.map(u32::from),
            block_pos: screen.block_pos.map(|pos| BlockPosition {
                x: pos.x,
                y: pos.y,
                z: pos.z,
            }),
            entity_id: screen.entity_id,
            slots: screen
                .slots
                .iter()
                .map(|stack| wit_item_to_proto(stack.as_ref()))
                .collect(),
            cursor: Some(wit_item_to_proto(screen.cursor.as_ref())),
            properties: screen.properties,
            item_name: screen.item_name,
        }
    })
}

pub fn ffi_native_bridge_set_open_screen_impl(request: SetOpenScreenRequest) -> Option<()> {
    with_player(request.uuid.as_ref(), |player| {
        let window_id = request.window_id as u8;
        if let Some(cost) = request.anvil_cost {
            player.set_open_anvil_cost(window_id, cost);
        } else {
            let item = proto_item_to_wit(request.item.as_ref());
            player.set_open_screen_slot(window_id, request.slot, item);
        }
    })
}

pub fn ffi_native_bridge_close_container_impl(
    request: CloseContainerRequest,
) -> Option<CloseContainerResponse> {
    let reason = match request.reason.as_str() {
        "CANT_USE" => WitInventoryCloseReason::CantUse,
        "UNLOADED" => WitInventoryCloseReason::Unloaded,
        "OPEN_NEW" => WitInventoryCloseReason::OpenNew,
        "PLAYER" => WitInventoryCloseReason::Player,
        "DISCONNECT" => WitInventoryCloseReason::Disconnect,
        "DEATH" => WitInventoryCloseReason::Death,
        "PLUGIN" => WitInventoryCloseReason::Plugin,
        "TELEPORT" => WitInventoryCloseReason::Teleport,
        _ => WitInventoryCloseReason::Unknown,
    };
    with_player(request.uuid.as_ref(), |player| {
        if player.close_container(reason) {
            return CloseContainerResponse {
                closed: true,
                own_inventory_closed: false,
            };
        }
        // Only the own inventory is open. Pumpkin closes it as the client does: it sends the close
        // packet, fires the event (its reason is always PLUGIN here, PatchBukkit gives the event
        // the requested one) and returns the 2x2 grid and the cursor.
        let own_inventory_closed = request.own_inventory && !player.has_open_inventory();
        if own_inventory_closed {
            player.close_inventory();
        }
        CloseContainerResponse {
            closed: own_inventory_closed,
            own_inventory_closed,
        }
    })
}

pub fn ffi_native_bridge_set_container_slot_impl(request: SetContainerSlotRequest) -> Option<()> {
    let world = find_world(request.world_uuid.as_ref())?;
    let pos = WitBlockPos {
        x: request.x,
        y: request.y,
        z: request.z,
    };
    world.set_container_slot(pos, request.slot, proto_item_to_wit(request.item.as_ref()));
    Some(())
}

pub fn ffi_native_bridge_set_player_selected_slot_impl(
    request: SetPlayerSelectedSlotRequest,
) -> Option<()> {
    with_player(request.uuid.as_ref(), |player| {
        if request.slot < 9 {
            player.get_inventory().set_selected_slot(request.slot as u8);
        }
    })
}

pub fn ffi_native_bridge_set_player_equipment_impl(
    request: SetPlayerEquipmentRequest,
) -> Option<()> {
    let slot_type = request.slot_type;

    if let Some(()) = with_player(request.uuid.as_ref(), |player| {
        let item = proto_item_to_wit(request.item.as_ref());
        let inv = player.get_inventory();
        match slot_type {
            0 => inv.set_main_hand(item),
            1 => inv.set_off_hand(item),
            2 => inv.set_boots(item),
            3 => inv.set_leggings(item),
            4 => inv.set_chestplate(item),
            5 => inv.set_helmet(item),
            _ => {}
        }
        inv.sync();
    }) {
        return Some(());
    }

    // Fallback: non-player living entities
    let ctx = CALLBACK_CONTEXT.get()?;
    let target_uuid = uuid::Uuid::parse_str(&request.uuid.as_ref()?.value).ok()?;
    let eq_slot = match slot_type {
        0 => WitEquipmentSlot::MainHand,
        1 => WitEquipmentSlot::OffHand,
        2 => WitEquipmentSlot::Feet,
        3 => WitEquipmentSlot::Legs,
        4 => WitEquipmentSlot::Chest,
        5 => WitEquipmentSlot::Head,
        _ => return Some(()),
    };

    let wit_uuid = to_wit_uuid(target_uuid);
    for world in ctx.server.get_all_worlds() {
        if let Some(entity) = world.get_entity_by_uuid(wit_uuid)
            && let Some(living) = entity.as_living()
        {
            let item = proto_item_to_wit(request.item.as_ref());
            living.set_equipment(eq_slot, item);
            return Some(());
        }
    }

    None
}

pub fn ffi_native_bridge_get_entity_equipment_impl(
    request: Uuid,
) -> Option<GetEntityEquipmentResponse> {
    if let Some(resp) = with_player(Some(&request), |player| {
        let inv = player.get_inventory();
        GetEntityEquipmentResponse {
            main_hand: Some(wit_item_to_proto(inv.get_main_hand().as_ref())),
            off_hand: Some(wit_item_to_proto(inv.get_off_hand().as_ref())),
            helmet: Some(wit_item_to_proto(inv.get_helmet().as_ref())),
            chestplate: Some(wit_item_to_proto(inv.get_chestplate().as_ref())),
            leggings: Some(wit_item_to_proto(inv.get_leggings().as_ref())),
            boots: Some(wit_item_to_proto(inv.get_boots().as_ref())),
        }
    }) {
        return Some(resp);
    }

    let ctx = CALLBACK_CONTEXT.get()?;
    let target_uuid = uuid::Uuid::parse_str(&request.value).ok()?;
    let wit_uuid = to_wit_uuid(target_uuid);
    for world in ctx.server.get_all_worlds() {
        if let Some(entity) = world.get_entity_by_uuid(wit_uuid)
            && let Some(living) = entity.as_living()
        {
            return Some(GetEntityEquipmentResponse {
                main_hand: Some(wit_item_to_proto(
                    living.get_equipment(WitEquipmentSlot::MainHand).as_ref(),
                )),
                off_hand: Some(wit_item_to_proto(
                    living.get_equipment(WitEquipmentSlot::OffHand).as_ref(),
                )),
                helmet: Some(wit_item_to_proto(
                    living.get_equipment(WitEquipmentSlot::Head).as_ref(),
                )),
                chestplate: Some(wit_item_to_proto(
                    living.get_equipment(WitEquipmentSlot::Chest).as_ref(),
                )),
                leggings: Some(wit_item_to_proto(
                    living.get_equipment(WitEquipmentSlot::Legs).as_ref(),
                )),
                boots: Some(wit_item_to_proto(
                    living.get_equipment(WitEquipmentSlot::Feet).as_ref(),
                )),
            });
        }
    }

    None
}

pub fn ffi_native_bridge_get_player_ender_chest_impl(
    request: Uuid,
) -> Option<GetPlayerEnderChestResponse> {
    with_player(Some(&request), |player| {
        let items = player
            .get_ender_chest()
            .get_all_items()
            .iter()
            .map(|opt| wit_item_to_proto(opt.as_ref()))
            .collect();
        GetPlayerEnderChestResponse { items }
    })
}

pub fn ffi_native_bridge_set_player_ender_chest_slot_impl(
    request: SetPlayerEnderChestSlotRequest,
) -> Option<()> {
    let slot = request.slot;
    let item = proto_item_to_wit(request.item.as_ref());
    with_player(request.uuid.as_ref(), |player| {
        if let (Some(before), Some(after)) = (&request.changed_from, &request.item) {
            change_stack(&player.get_ender_chest(), slot, before, after);
        } else if slot < 27 {
            player.get_ender_chest().set_item(slot, item);
        }
    })
}

pub fn ffi_native_bridge_clear_player_ender_chest_impl(request: Uuid) -> Option<()> {
    with_player(Some(&request), |player| {
        player.get_ender_chest().clear();
    })
}

pub fn ffi_native_bridge_clear_player_inventory_impl(request: Uuid) -> Option<()> {
    with_player(Some(&request), |player| {
        let inv = player.get_inventory();
        inv.clear_all();
        inv.sync();
    })
}
