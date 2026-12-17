#[allow(clippy::wildcard_imports)]
use super::*;
use crate::block::accurate_placement::AccurateClick;
use crate::entity::player::BlockClick;
use crate::item::registry::should_try_block_placement;
use crate::net::java::building_tools::resync_refused_placement;
use pumpkin_data::block_properties::BlockProperties;

/// Vanilla `handleUseItemOn`: the hit must be less than a block from the centre on every axis.
/// `false` for a coordinate that is no number.
fn is_hit_on_block(cursor: Vector3<f32>) -> bool {
    const LIMIT: f64 = 1.000_000_1;
    [cursor.x, cursor.y, cursor.z]
        .into_iter()
        .all(|coordinate| (f64::from(coordinate) - 0.5).abs() < LIMIT)
}

fn holds_block_item(player: &Player, hand: Hand) -> bool {
    let inventory = player.inventory();
    let item = inventory.get_slot(inventory.hand_slot(hand));
    !item.is_empty() && Block::from_item_id(item.item.id).is_some()
}

impl JavaClient {
    #[allow(clippy::too_many_lines)]
    pub fn handle_use_item_on(
        &self,
        player: &Arc<Player>,
        use_item_on: &SUseItemOn,
        server: &Arc<Server>,
    ) -> Result<(), BlockPlacingError> {
        if !player.has_client_loaded() {
            return Ok(());
        }
        player.update_last_action_time();
        self.update_sequence(use_item_on.sequence.0);

        let position = use_item_on.position;
        let cursor_pos = use_item_on.cursor_pos;
        if ![cursor_pos.x, cursor_pos.y, cursor_pos.z]
            .iter()
            .all(|part| part.is_finite())
        {
            return Err(BlockPlacingError::InvalidCursor);
        }
        // Only the placement itself reads what a schematic mod added to the click.
        let cursor_pos = AccurateClick::read(
            cursor_pos.x,
            &server.advanced_config.networking.java.building_tools,
        )
        .map_or(cursor_pos, |click| click.plain_cursor(cursor_pos));

        let mut should_try_decrement = false;

        if !player.can_interact_with_block_at(&position, 1.0) {
            // TODO: maybe log?
            // Only a block item leaves a ghost block on the client.
            if let Ok(face) = BlockDirection::try_from(use_item_on.face.0)
                && let Ok(hand) = Hand::from_packet_id(use_item_on.hand.0)
                && holds_block_item(player, hand)
            {
                resync_refused_placement(player, position, face);
            }
            return Err(BlockPlacingError::BlockOutOfReach);
        }
        if !is_hit_on_block(cursor_pos) {
            debug!("Ignoring a use of {position:?} at {cursor_pos:?}, which is not on the block");
            return Ok(());
        }

        let Ok(face) = BlockDirection::try_from(use_item_on.face.0) else {
            return Err(BlockPlacingError::InvalidBlockFace);
        };

        let Ok(hand) = Hand::from_packet_id(use_item_on.hand.0) else {
            return Err(BlockPlacingError::InvalidHand);
        };

        if player.gamemode.load() == GameMode::Spectator {
            let entity = &player.get_entity();
            let world = entity.world.load_full();
            let block = world.get_block(&position);

            let event = PlayerInteractEvent::new(
                player,
                InteractAction::RightClickBlock,
                block,
                Some(position),
                face,
                hand,
            );

            send_cancellable_blocking! {{
                server;
                event;
                'cancelled: {
                    let state_id = world.get_block_state_id(&position);
                    player.try_send_client_packet(&CBlockUpdate::new(
                        position,
                        VarInt(i32::from(state_id.as_u16())),
                    ));
                    return Ok(());
                }
            }}

            if let Some(factory) = server
                .block_registry
                .get_screen_handler_factory(block, player, &position, server, &world)
            {
                player.open_handled_screen(factory.as_ref(), Some(position));
            }
            return Ok(());
        }

        let inventory = player.inventory();
        let clicked_slot = inventory.hand_slot(hand);
        let clicked_item = inventory.get_slot(clicked_slot);

        let entity = &player.get_entity();
        let world = entity.world.load_full();
        let block = world.get_block(&position);

        let event = PlayerInteractEvent::new(
            player,
            InteractAction::RightClickBlock,
            block,
            Some(position),
            face,
            hand,
        );
        let event = server.plugin_manager.fire_blocking(server, event);
        let item_cancelled = event.is_item_cancelled();

        // Plugins may have changed the item. If it is a different stack now, the clicked item is
        // still the one that is used, but what it costs is taken from the new stack.
        let slot_index = inventory.hand_slot(hand);
        let before = inventory.get_slot(slot_index);
        let item_replaced = event.item_replaced || slot_index != clicked_slot;
        let used_item = if item_replaced {
            clicked_item
        } else {
            before.clone()
        };
        *player
            .last_block_click
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(BlockClick {
            position,
            hand,
            item: used_item.clone(),
            item_cancelled,
        });
        if event.cancelled {
            let state_id = world.get_block_state_id(&position);
            player.try_send_client_packet(&CBlockUpdate::new(
                position,
                VarInt(i32::from(state_id.as_u16())),
            ));
            player.resend_inventory();
            return Ok(());
        }

        let equipment_slot = if matches!(hand, Hand::Right) {
            EquipmentSlot::MAIN_HAND
        } else {
            EquipmentSlot::OFF_HAND
        };

        let hands_empty = inventory.held_item().is_empty() && inventory.off_hand_item().is_empty();
        let sneaking = player.get_entity().is_sneaking();

        // Code based on the java class ServerPlayerInteractionManager
        if !sneaking || hands_empty {
            let mut item = before.clone();
            let result = Self::call_use_item_on(
                player,
                &position,
                &cursor_pos,
                face,
                &mut item,
                &equipment_slot,
                &world,
                block,
                server,
            );
            if result.consumes_action() {
                trigger_item_used_on_block_advancement(
                    player, &world, &position, block, &used_item,
                );
                sync_used_hand_item(player, slot_index, &before, &item);

                if matches!(result, BlockActionResult::SuccessServer) {
                    player.swing_hand(hand, true);
                }
                return Ok(());
            }
        }

        let mut item = used_item.clone();
        if item.is_empty() {
            // TODO item cool down
            // If the hand is empty we stop here
            return Ok(());
        }
        if item_cancelled {
            // The client already used the item.
            player.resend_inventory();
            return Ok(());
        }

        let item_result = server
            .item_registry
            .use_on_block(&mut item, player, position, face, cursor_pos, block, server);

        let item_id = item.item.id;
        if should_try_block_placement(&item_result) {
            // Check if the item is a block, because not every item can be placed :D
            if let Some(block) = Block::from_item_id(item_id) {
                should_try_decrement =
                    Self::run_is_block_place(player, block, server, use_item_on, position, face)
                        .inspect_err(|_| resync_refused_placement(player, position, face))?;
                if !should_try_decrement {
                    resync_refused_placement(player, position, face);
                }
            }
        }

        if should_try_decrement {
            // TODO: Config
            // Decrease block count
            if player.gamemode.load() != GameMode::Creative {
                item.decrement(1);
                // Vanilla `SolidBucketItem.useOn`
                if item_id == Item::POWDER_SNOW_BUCKET.id {
                    item = ItemStack::new(1, &Item::BUCKET);
                }
            }
        }

        // Vanilla `ItemStack.useOn`: `ITEM_USED` only after the item's `useOn` succeeded (a
        // placed block is `BlockItem.useOn`'s success). A block's own use or an update that
        // throws while the block is placed award nothing.
        if item_result.consumes_action() || should_try_decrement {
            player.increment_stat(StatisticCategory::Used, i32::from(used_item.item.id), 1);
        }

        if item_result.consumes_action() || !item.are_equal(&used_item) {
            trigger_item_used_on_block_advancement(player, &world, &position, block, &used_item);
        }

        if matches!(item_result, BlockActionResult::SuccessServer) {
            player.swing_hand(hand, true);
        }

        if item_replaced {
            let cost = used_item.item_count.saturating_sub(item.item_count);
            item = before.copy_with_count(before.item_count.saturating_sub(cost));
        }
        sync_used_hand_item(player, slot_index, &before, &item);

        Ok(())
    }

    #[expect(clippy::too_many_arguments)]
    fn call_use_item_on(
        player: &Arc<Player>,
        position: &BlockPos,
        cursor_pos: &Vector3<f32>,
        face: BlockDirection,
        held_item: &mut ItemStack,
        equipment_slot: &EquipmentSlot,
        world: &Arc<World>,
        block: &Block,
        server: &Arc<Server>,
    ) -> BlockActionResult {
        let result = server.block_registry.use_with_item(
            block,
            player,
            position,
            &BlockHitResult {
                face: &face,
                cursor_pos,
            },
            held_item,
            equipment_slot,
            server,
            world,
        );

        if result.consumes_action() {
            return result;
        }

        if matches!(result, BlockActionResult::PassToDefaultBlockAction)
            && equipment_slot == &EquipmentSlot::MAIN_HAND
        {
            let result = server.block_registry.on_use(
                block,
                player,
                position,
                &BlockHitResult {
                    face: &face,
                    cursor_pos,
                },
                server,
                world,
            );

            if result.consumes_action() {
                return result;
            }
        }

        BlockActionResult::Pass
    }

    fn run_is_block_place(
        player: &Arc<Player>,
        block: &'static Block,
        server: &Arc<Server>,
        use_item_on: &SUseItemOn,
        location: BlockPos,
        face: BlockDirection,
    ) -> Result<bool, BlockPlacingError> {
        match server
            .block_registry
            .place_block(player, block, server, use_item_on, location, face)
        {
            Ok(Some((final_block_pos, new_state))) => {
                player.try_send_client_packet(&CBlockUpdate::new(
                    final_block_pos,
                    VarInt(i32::from(new_state.as_u16())),
                ));
                Ok(true)
            }
            Ok(None) => Ok(false),
            Err(crate::block::registry::BlockPlacingError::InvalidGamemode) => {
                Err(BlockPlacingError::InvalidGamemode)
            }
            Err(crate::block::registry::BlockPlacingError::BlockOutOfWorld) => {
                Err(BlockPlacingError::BlockOutOfWorld)
            }
        }
    }
}

fn trigger_item_used_on_block_advancement(
    player: &Player,
    world: &World,
    position: &BlockPos,
    block: &Block,
    used_item: &ItemStack,
) {
    let state = pumpkin_data::block_properties::CopperBulbLikeProperties::handles_block_id(
        block.id,
    )
    .then(|| {
        let props = pumpkin_data::block_properties::CopperBulbLikeProperties::from_state_id(
            world.get_block_state(position).id,
        );
        ("lit".to_string(), props.r#lit.to_string())
    });
    let is_smokey = crate::block::blocks::campfire::CampfireBlock::is_smokey_pos(world, position);
    let biome = Some(world.get_biome(position).registry_id.to_string());

    player.trigger_advancement(
        crate::entity::player::advancement::trigger::AdvancementTrigger::ItemUsedOnBlock {
            block_id: format!("minecraft:{}", block.name),
            item_id: used_item.item.registry_key.to_string(),
            state,
            smokey: Some(is_smokey),
            biome,
        },
    );
}

fn sync_used_hand_item(player: &Player, slot_index: usize, before: &ItemStack, after: &ItemStack) {
    // The item is among the drops of a player who died meanwhile.
    if after.are_equal(before) || player.living_entity.dead.load(Ordering::Relaxed) {
        return;
    }

    // Broadcast the break entity status before the slot sync; the client
    // needs the old item texture in the slot for break particles.
    if before.is_damageable() && after.is_empty() {
        let slot = if slot_index == player.inventory.get_selected_slot() as usize {
            &EquipmentSlot::MAIN_HAND
        } else {
            &EquipmentSlot::OFF_HAND
        };
        player.increment_stat(StatisticCategory::Broken, i32::from(before.item.id), 1);
        player.world().send_entity_status(
            player.get_entity(),
            equipment_break_status(slot),
            ActorEventID::None,
        );
    }

    player.store_used_stack(slot_index, before, after);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hits_off_the_block_are_refused() {
        for on_block in [0.0, 0.5, 1.0, 1.5, -0.5] {
            assert!(is_hit_on_block(Vector3::new(0.5, on_block, 0.5)));
        }
        for off in [1.6, -0.6, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(!is_hit_on_block(Vector3::new(off, 0.5, 0.5)));
            assert!(!is_hit_on_block(Vector3::new(0.5, 0.5, off)));
        }
    }
}
