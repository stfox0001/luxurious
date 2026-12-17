#[allow(clippy::wildcard_imports)]
use super::*;

/// The hotbar slot that a pick selects: the one that holds the item, else the slot to swap.
/// `max_slots` is the number of hotbar slots the client has (9).
fn pick_target_slot(slot_with_stack: i16, swappable: usize, max_slots: usize) -> usize {
    match usize::try_from(slot_with_stack) {
        Ok(slot) if slot < 9 => slot,
        _ => swappable.min(max_slots.clamp(1, 9) - 1),
    }
}

impl BedrockClient {
    #[allow(clippy::too_many_lines)]
    pub fn handle_block_pick_request(&self, player: &Arc<Player>, packet: &SBlockPickRequest) {
        if !player.can_interact_with_block_at(&packet.position, 1.0) {
            return;
        }

        let world = player.world();
        let block = world.get_block(&packet.position);

        if block.item_id == 0 {
            return;
        }

        let Some(item) = pumpkin_data::item::Item::from_id(block.item_id) else {
            return;
        };
        let stack = ItemStack::new(1, item);

        let slot_with_stack = player.inventory().get_slot_with_stack(&stack);
        let target_hotbar_slot = pick_target_slot(
            slot_with_stack,
            player.inventory().get_swappable_hotbar_slot(),
            packet.max_slots as usize,
        );

        if slot_with_stack != -1 {
            if pumpkin_inventory::player::player_inventory::PlayerInventory::is_valid_hotbar_index(
                slot_with_stack as usize,
            ) {
                if slot_with_stack as usize != target_hotbar_slot {
                    let target_stack = player.inventory().get_stack(target_hotbar_slot);
                    let source_stack = player.inventory().get_stack(slot_with_stack as usize);
                    player
                        .inventory()
                        .set_stack(target_hotbar_slot, source_stack);
                    player
                        .inventory()
                        .set_stack(slot_with_stack as usize, target_stack);
                }
            } else {
                let target_stack = player.inventory().get_stack(target_hotbar_slot);
                let source_stack = player.inventory().get_stack(slot_with_stack as usize);
                player
                    .inventory()
                    .set_stack(target_hotbar_slot, source_stack);
                player
                    .inventory
                    .set_stack(slot_with_stack as usize, target_stack);
            }
        } else if player.gamemode.load() == GameMode::Creative {
            player.inventory.set_stack(target_hotbar_slot, stack);
        } else {
            return;
        }

        player.inventory.set_selected_slot(target_hotbar_slot as u8);

        // Send hotbar updates
        player.client.try_enqueue_packet_editioned(
            &CSetSelectedSlot::new(player.inventory.get_selected_slot() as i8),
            &CPlayerHotbar {
                selected_slot: VarUInt(player.inventory.get_selected_slot() as u32),
                container_id: 0,
                should_select_slot: true,
            },
        );

        // Send screen handler / Java inventory updates
        player
            .player_screen_handler
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .send_content_updates();

        // Sync main hand equipment to other players
        let stack_in_hand = player.inventory().held_item();
        let equipment = &[(EquipmentSlot::MAIN_HAND, stack_in_hand)];
        player.living_entity.send_equipment_changes(equipment);

        // Sync bedrock inventory updates
        let slots = player
            .inventory()
            .main_inventory
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .map(NetworkItemStackDescriptor::from)
            .collect();
        self.try_enqueue_client_packet(&CInventoryContent {
            container_id: VarUInt(0),
            slots,
            full_container_name: FullContainerName {
                container_name: ContainerName::Inventory,
                dynamic_id: None,
            },
            storage_item: NetworkItemStackDescriptor::default(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::pick_target_slot;

    #[test]
    fn max_slots_is_a_count_and_not_a_slot() {
        assert_eq!(pick_target_slot(4, 0, 9), 4);
        assert_eq!(pick_target_slot(-1, 8, 9), 8);
        assert_eq!(pick_target_slot(20, 2, 9), 2);
        assert_eq!(pick_target_slot(-1, 8, 0), 0);
    }
}
