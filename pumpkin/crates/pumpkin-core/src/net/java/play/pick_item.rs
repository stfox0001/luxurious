#[allow(clippy::wildcard_imports)]
use super::*;
use crate::plugin::api::events::player::player_pick_item::PlayerPickItemEvent;
use pumpkin_data::entity::EntityType;

impl JavaClient {
    pub fn handle_pick_item_from_block(
        &self,
        player: &Arc<Player>,
        pick_item: &SPickItemFromBlock,
    ) {
        if !player.can_interact_with_block_at(&pick_item.pos, 1.0) {
            return;
        }

        let world = player.world();
        let block = world.get_block(&pick_item.pos);

        if block.item_id == 0 {
            // Invalid block id (blocks such as tall seagrass)
            return;
        }

        let Some(item) = Item::from_id(block.item_id) else {
            return;
        };
        let mut stack = ItemStack::new(1, item);
        if player.gamemode.load() == GameMode::Creative
            && pick_item.include_data
            && let Some(block_entity) = world.get_block_entity(&pick_item.pos)
        {
            let mut nbt = pumpkin_nbt::compound::NbtCompound::new();
            block_entity.write_nbt(&mut nbt);
            if !nbt.is_empty() {
                nbt.put_string("id", block_entity.resource_location().to_string());
                stack.set_data_component(pumpkin_data::data_component_impl::BlockEntityDataImpl {
                    nbt,
                });
            }
            block_entity.collect_pick_item_components(&mut stack);
        }

        pick_item_stack(
            player,
            stack,
            (Some(pick_item.pos), None),
            pick_item.include_data,
        );
    }

    pub fn handle_pick_item_from_entity(
        &self,
        player: &Arc<Player>,
        pick_item: &SPickItemFromEntity,
    ) {
        use pumpkin_data::entity::{entity_from_egg, spawn_egg_ids};

        let world = player.world();
        let Some(target) = world.get_entity_by_id(pick_item.id.0) else {
            return;
        };

        let p_eye = player.get_entity().get_eye_pos();
        let t_eye = target.get_eye_pos();
        let dx = p_eye.x - t_eye.x;
        let dy = p_eye.y - t_eye.y;
        let dz = p_eye.z - t_eye.z;
        if dx * dx + dy * dy + dz * dz > 64.0 {
            return;
        }

        if let Some(stack) = entity_pick_result(target.as_ref()) {
            pick_item_stack(
                player,
                stack,
                (None, Some(pick_item.id.0)),
                pick_item.include_data,
            );
            return;
        }

        let target_type_id = target.get_entity().entity_type.id;
        let mut found_egg: Option<u16> = None;
        for &egg_id in &spawn_egg_ids() {
            if let Some(et) = entity_from_egg(egg_id)
                && et.id == target_type_id
            {
                found_egg = Some(egg_id);
                break;
            }
        }

        if let Some(item) = found_egg.and_then(Item::from_id) {
            let stack = ItemStack::new(1, item);
            pick_item_stack(
                player,
                stack,
                (None, Some(pick_item.id.0)),
                pick_item.include_data,
            );
        }
    }
}

/// Vanilla `Entity.getPickResult` of the entities that are not mobs.
fn entity_pick_result(target: &dyn EntityBase) -> Option<ItemStack> {
    if let Some(frame) = target
        .cast_any()
        .downcast_ref::<crate::entity::decoration::item_frame::ItemFrameEntity>()
    {
        return Some(frame.get_pick_result());
    }
    if let Some(cushion) = target
        .cast_any()
        .downcast_ref::<crate::entity::decoration::cushion::CushionEntity>()
    {
        let item =
            crate::entity::decoration::cushion::CushionEntity::item_for_color(cushion.color());
        return Some(ItemStack::new(1, item));
    }
    pick_item_of(target.get_entity().entity_type).map(|item| ItemStack::new(1, item))
}

/// The item of a vehicle or a decoration.
fn pick_item_of(entity_type: &EntityType) -> Option<&'static Item> {
    if entity_type == &EntityType::SPAWNER_MINECART {
        return Some(&Item::MINECART);
    }
    if entity_type == &EntityType::LEASH_KNOT {
        return Some(&Item::LEAD);
    }
    let named_like_its_item = entity_type.boat.is_some()
        || [
            &EntityType::MINECART,
            &EntityType::CHEST_MINECART,
            &EntityType::FURNACE_MINECART,
            &EntityType::HOPPER_MINECART,
            &EntityType::TNT_MINECART,
            &EntityType::COMMAND_BLOCK_MINECART,
            &EntityType::ARMOR_STAND,
            &EntityType::PAINTING,
            &EntityType::END_CRYSTAL,
        ]
        .contains(&entity_type);
    named_like_its_item
        .then(|| Item::from_registry_key(entity_type.resource_name))
        .flatten()
}

#[cfg(test)]
mod pick_tests {
    use super::{EntityType, Item, pick_item_of};

    #[test]
    fn vehicles_and_decorations_give_their_item() {
        for (entity_type, item) in [
            (&EntityType::OAK_BOAT, Some(&Item::OAK_BOAT)),
            (
                &EntityType::BAMBOO_CHEST_RAFT,
                Some(&Item::BAMBOO_CHEST_RAFT),
            ),
            (&EntityType::HOPPER_MINECART, Some(&Item::HOPPER_MINECART)),
            (&EntityType::SPAWNER_MINECART, Some(&Item::MINECART)),
            (&EntityType::ARMOR_STAND, Some(&Item::ARMOR_STAND)),
            (&EntityType::END_CRYSTAL, Some(&Item::END_CRYSTAL)),
            (&EntityType::TNT, None),
            (&EntityType::COW, None),
        ] {
            assert_eq!(
                pick_item_of(entity_type).map(|item| item.id),
                item.map(|item| item.id),
                "{}",
                entity_type.resource_name
            );
        }
    }
}

/// Vanilla `tryPickItem`; `from` is the block or the entity.
fn pick_item_stack(
    player: &Arc<Player>,
    stack: ItemStack,
    from: (Option<BlockPos>, Option<i32>),
    include_data: bool,
) {
    let inventory = player.inventory();
    let mut source = i32::from(inventory.get_slot_with_stack(&stack));
    let in_hotbar =
        |slot: i32| usize::try_from(slot).is_ok_and(PlayerInventory::is_valid_hotbar_index);
    let mut target = if in_hotbar(source) {
        source
    } else {
        inventory.get_swappable_hotbar_slot() as i32
    };
    if let Some(event) = player.world().plugin_event(|| PlayerPickItemEvent {
        player: player.clone(),
        block_pos: from.0,
        entity_id: from.1,
        item: stack.clone(),
        include_data,
        target_slot: target,
        source_slot: source,
        cancelled: false,
    }) {
        if event.cancelled {
            return;
        }
        (source, target) = (event.source_slot, event.target_slot);
    }
    let target = target.clamp(0, 8) as usize;

    if in_hotbar(source) {
        inventory.set_selected_slot(target as u8);
    } else if let Ok(source) = usize::try_from(source) {
        inventory.swap_slot_with_hotbar(source, target);
    } else if player.gamemode.load() == GameMode::Creative {
        inventory.swap_stack_with_hotbar(stack, target);
    }

    player.try_send_client_packet(&CSetSelectedSlot::new(inventory.get_selected_slot() as i8));
    player
        .player_screen_handler
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .send_content_updates();
}
