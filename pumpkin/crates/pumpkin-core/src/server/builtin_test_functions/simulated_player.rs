use std::sync::Arc;

use pumpkin_data::Block;
use pumpkin_data::{
    attributes::Attributes, data_component_impl::EquipmentSlot, item::Item, item_stack::ItemStack,
};
use pumpkin_gametest::{GameTestContext, GameTestError, GameTestResult};
use pumpkin_inventory::{
    Inventory, player::player_inventory::PlayerInventory, screen_handler::ScreenHandler,
};
use pumpkin_util::{GameMode, Hand, math::vector3::Vector3};

use crate::{
    entity::{EntityBase, item::ItemEntity, player::Player},
    server::server_test_manager::server_world,
};

pub(super) async fn test_simulated_player_is_ephemeral(
    test: GameTestContext,
) -> GameTestResult<()> {
    test.set_dimensions(3, 3, 3).await?;
    test.build_floor(3, 3, &Block::STONE).await?;

    let world = server_world(&test)?;
    let server = world
        .server
        .upgrade()
        .ok_or_else(|| GameTestError::World("Server stopped".to_string()))?;
    let simulated_player = test
        .spawn_simulated_player(
            "EphemeralPlayer",
            Vector3::new(1.5, 1.0, 1.5),
            GameMode::Survival,
        )
        .await?;
    let player = world
        .get_player_by_id(simulated_player.entity_id())
        .ok_or_else(|| GameTestError::World("Simulated player is missing".to_string()))?;
    let uuid = player.gameprofile.id;

    let save_server = server.clone();
    let save_player = player.clone();
    tokio::task::spawn_blocking(move || {
        save_server
            .player_data_storage
            .extract_data_and_save_player(&save_player)
    })
    .await
    .map_err(|error| GameTestError::World(error.to_string()))?
    .map_err(|error| GameTestError::World(error.to_string()))?;
    server
        .advancement_manager
        .save_player(&player)
        .map_err(|error| GameTestError::World(error.to_string()))?;
    simulated_player.disconnect().await?;

    let cached = server
        .data
        .user_cache
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get_by_uuid(uuid)
        .is_some();
    test.assert_true(!cached, "A simulated player was added to the user cache")?;

    let data = tokio::task::spawn_blocking(move || server.player_data_storage.load_data(&uuid))
        .await
        .map_err(|error| GameTestError::World(error.to_string()))?
        .map_err(|error| GameTestError::World(error.to_string()))?;
    test.assert_true(data.is_none(), "A simulated player's data was saved")?;

    let advancement_path = player
        .advancements
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .path
        .clone();
    let advancement_file = tokio::fs::try_exists(advancement_path)
        .await
        .map_err(|error| GameTestError::World(error.to_string()))?;
    test.assert_true(
        !advancement_file,
        "A simulated player's advancements were saved",
    )?;
    test.succeed();
    Ok(())
}

pub(super) async fn test_simulated_player_lifecycle(test: GameTestContext) -> GameTestResult<()> {
    test.set_dimensions(5, 5, 5).await?;
    test.build_floor(5, 5, &Block::STONE).await?;

    let name = "GameTestPlayer";
    let start = test.absolute_vec(Vector3::new(1.5, 1.0, 1.5));
    let destination = test.absolute_vec(Vector3::new(2.5, 1.0, 1.5));
    let second_position = test.absolute_vec(Vector3::new(3.5, 1.0, 1.5));
    let simulated_player = test
        .spawn_simulated_player(name, Vector3::new(1.5, 1.0, 1.5), GameMode::Creative)
        .await?;

    test.assert_true(
        test.simulated_player_position(name).await == Some(start),
        "Simulated player was not admitted to the world",
    )?;

    let second = test
        .spawn_simulated_player(name, Vector3::new(3.5, 1.0, 1.5), GameMode::Creative)
        .await?;
    test.assert_true(
        simulated_player.name() != second.name()
            && test.simulated_player_position(name).await == Some(second_position),
        "Simulated players with the same requested name were not admitted independently",
    )?;

    simulated_player.move_to(destination).await?;
    test.assert_true(
        simulated_player.position() == destination
            && test.simulated_player_position(name).await == Some(second_position),
        "Simulated player movement did not update the world roster",
    )?;

    second.disconnect().await?;
    test.assert_true(
        test.simulated_player_position(name).await == Some(destination),
        "Disconnecting one simulated player removed the other",
    )?;
    let world = server_world(&test)?;
    let server = world
        .server
        .upgrade()
        .ok_or_else(|| GameTestError::World("Server stopped".to_string()))?;
    let other_world = server
        .worlds
        .load()
        .iter()
        .find(|candidate| !Arc::ptr_eq(candidate, &world))
        .cloned()
        .ok_or_else(|| GameTestError::World("Cross-world teleport needs two worlds".to_string()))?;
    let player_id = simulated_player.entity_id();
    let player = world
        .get_player_by_id(player_id)
        .ok_or_else(|| GameTestError::World("Simulated player is missing".to_string()))?;
    player.teleport(start, None, None, other_world.clone());

    let destination_world = other_world.clone();
    test.start_sequence()
        .then_wait_until(move |test| {
            let player = player.clone();
            let world = world.clone();
            let destination_world = destination_world.clone();
            async move {
                test.assert_true(
                    Arc::ptr_eq(&player.world(), &destination_world)
                        && player.position() == start
                        && world.get_player_by_id(player_id).is_none()
                        && destination_world.get_player_by_id(player_id).is_some(),
                    "Simulated player did not teleport to the destination world",
                )
            }
        })
        .then_execute(move |test| {
            let simulated_player = simulated_player.clone();
            let other_world = other_world.clone();
            async move {
                simulated_player.disconnect().await?;
                test.assert_true(
                    other_world.get_player_by_id(player_id).is_none(),
                    "Simulated player remained in the destination world after disconnect",
                )
            }
        })
        .then_succeed();
    Ok(())
}

fn fill_grid_and_cursor(player: &Player, grid: ItemStack, cursor: ItemStack) {
    let screen = player
        .player_screen_handler
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    screen.get_slot(1).set_stack(grid);
    *screen
        .get_behaviour()
        .cursor_stack
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = cursor;
}

pub(super) async fn test_player_death_drops_every_item_undamaged(
    test: GameTestContext,
) -> GameTestResult<()> {
    test.set_dimensions(5, 5, 5).await?;
    test.build_floor(5, 5, &Block::STONE).await?;
    let simulated_player = test
        .spawn_simulated_player(
            "DeathTester",
            Vector3::new(2.5, 1.0, 2.5),
            GameMode::Survival,
        )
        .await?;

    let world = server_world(&test)?;
    let player = world
        .get_player_by_id(simulated_player.entity_id())
        .ok_or_else(|| GameTestError::World("Simulated player is missing".to_string()))?;
    let inventory = player.inventory();
    let helmet_slot = PlayerInventory::MAIN_SIZE + 3;
    inventory.set_stack(0, ItemStack::new(3, &Item::DIAMOND));
    inventory.set_stack(helmet_slot, ItemStack::new(1, &Item::DIAMOND_HELMET));
    inventory.set_stack(
        PlayerInventory::OFF_HAND_SLOT,
        ItemStack::new(1, &Item::SHIELD),
    );
    player
        .living_entity
        .send_current_equipment_attribute_modifiers();
    // The equipment drops of mobs would always damage the helmet
    player
        .living_entity
        .equipment_drop_chances
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(EquipmentSlot::HEAD, 1.0);
    fill_grid_and_cursor(
        &player,
        ItemStack::new(2, &Item::OAK_LOG),
        ItemStack::new(4, &Item::EMERALD),
    );

    player.kill();
    simulated_player.disconnect().await?;

    let position = player.position();
    let mut drops: Vec<_> = world
        .entities
        .load()
        .iter()
        .filter(|entity| {
            entity
                .get_entity()
                .pos
                .load()
                .squared_distance_to_vec(&position)
                < 9.0
        })
        .filter_map(|entity| entity.cast_any().downcast_ref::<ItemEntity>())
        .map(|entity| {
            let stack = entity
                .get_item_stack()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                stack.item.registry_key,
                stack.item_count,
                stack.get_damage(),
            )
        })
        .collect();
    drops.sort_unstable();
    test.assert_true(
        drops
            == [
                ("diamond", 3, 0),
                ("diamond_helmet", 1, 0),
                ("emerald", 4, 0),
                ("oak_log", 2, 0),
                ("shield", 1, 0),
            ],
        format!("Unexpected drops: {drops:?}"),
    )?;
    test.assert_true(
        inventory.is_empty(),
        "The dead player kept items in the inventory",
    )?;
    let armor = player.living_entity.get_attribute_value(&Attributes::ARMOR);
    test.assert_true(
        armor == 0.0,
        format!("The dropped armor still protects the player: {armor}"),
    )?;
    test.succeed();
    Ok(())
}

pub(super) async fn test_simulated_player_actions(test: GameTestContext) -> GameTestResult<()> {
    test.set_dimensions(5, 5, 5).await?;
    test.build_floor(5, 5, &Block::STONE).await?;
    let simulated_player = test
        .spawn_simulated_player(
            "ActionTester",
            Vector3::new(2.5, 1.0, 2.5),
            GameMode::Survival,
        )
        .await?;

    let main_hand = ItemStack::new(2, &Item::DIAMOND);
    let off_hand = ItemStack::new(1, &Item::SHIELD);
    simulated_player.set_selected_hotbar_slot(4)?;
    simulated_player.set_held_item(Hand::Right, main_hand.clone())?;
    simulated_player.set_held_item(Hand::Left, off_hand.clone())?;
    test.assert_true(
        simulated_player.selected_hotbar_slot() == 4
            && simulated_player
                .held_item(Hand::Right)
                .are_equal(&main_hand)
            && simulated_player.held_item(Hand::Left).are_equal(&off_hand),
        "Simulated player did not equip the requested items",
    )?;
    simulated_player.set_selected_hotbar_slot(0)?;
    test.assert_true(
        simulated_player.held_item(Hand::Right).is_empty()
            && simulated_player.held_item(Hand::Left).are_equal(&off_hand),
        "Changing hotbar slot did not change the held item",
    )?;
    simulated_player.set_selected_hotbar_slot(4)?;
    test.assert_true(
        simulated_player
            .held_item(Hand::Right)
            .are_equal(&main_hand),
        "Returning to the hotbar slot did not restore its item",
    )?;

    simulated_player.set_sprinting(true)?;
    test.assert_true(
        simulated_player.is_sprinting(),
        "Starting sprint did not update player state",
    )?;
    simulated_player.set_sprinting(false)?;
    test.assert_true(
        !simulated_player.is_sprinting(),
        "Stopping sprint did not update player state",
    )?;
    test.succeed();
    Ok(())
}
