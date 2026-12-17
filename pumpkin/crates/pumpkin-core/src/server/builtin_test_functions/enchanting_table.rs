use std::sync::{PoisonError, atomic::Ordering};

use pumpkin_data::{
    Block, data_component_impl::StoredEnchantmentsImpl, item::Item, item_stack::ItemStack,
};
use pumpkin_gametest::{GameTestContext, GameTestError, GameTestResult};
use pumpkin_inventory::enchanting::enchanting_screen_handler::EnchantingTableScreenHandler;
use pumpkin_protocol::java::server::play::SlotActionType;
use pumpkin_util::{
    GameMode, Hand,
    math::{position::BlockPos, vector3::Vector3},
};

use crate::server::server_test_manager::server_world;

pub(super) async fn test_enchanting_table_enchants_books(
    test: GameTestContext,
) -> GameTestResult<()> {
    test.set_dimensions(7, 4, 7).await?;
    test.build_floor(7, 7, &Block::STONE).await?;
    let table = BlockPos::new(3, 1, 3);
    test.set_block_default(&table, &Block::ENCHANTING_TABLE)
        .await?;
    for x in 1..=5 {
        for z in 1..=5 {
            if x == 1 || x == 5 || z == 1 || z == 5 {
                test.set_block_default(&BlockPos::new(x, 2, z), &Block::BOOKSHELF)
                    .await?;
            }
        }
    }

    let simulated_player = test
        .spawn_simulated_player("Enchanter", Vector3::new(3.5, 1.0, 4.5), GameMode::Survival)
        .await?;
    let player = server_world(&test)?
        .get_player_by_id(simulated_player.entity_id())
        .ok_or_else(|| GameTestError::World("Simulated player is missing".to_string()))?;
    player.add_experience_levels(35);
    simulated_player.use_block(&test.absolute_pos(&table), Hand::Right)?;
    {
        let mut items = player
            .inventory
            .main_inventory
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        items[0] = ItemStack::new(16, &Item::BOOK);
        items[1] = ItemStack::new(16, &Item::LAPIS_LAZULI);
    };

    let screen_handler = player
        .current_screen_handler
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let mut screen_handler = screen_handler
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    // Slots 29 and 30 are the first two hotbar slots.
    for slot in [29, 30] {
        screen_handler.on_slot_click(slot, 0, SlotActionType::QuickMove, player.as_ref());
    }
    let clicked = screen_handler.on_button_click(player.as_ref(), 2);
    let handler = screen_handler
        .as_any()
        .downcast_ref::<EnchantingTableScreenHandler>()
        .ok_or_else(|| GameTestError::World("The enchanting table did not open".to_string()))?;

    let book = handler.inventory.get_stack(0);
    let enchantments = book
        .get_data_component::<StoredEnchantmentsImpl>()
        .map_or(0, |stored| stored.enchantment.len());
    let level = player.experience_level.load(Ordering::Relaxed);
    let lapis = handler.inventory.get_stack(1).item_count;
    let books_left = simulated_player.inventory_count(&Item::BOOK);
    test.assert_true(
        clicked
            && book.item == &Item::ENCHANTED_BOOK
            && book.item_count == 1
            && enchantments > 0
            && (level, lapis, books_left) == (32, 13, 15),
        format!(
            "clicked: {clicked}, result: {} {} with {enchantments} enchantments, level {level}, \
             {lapis} lapis and {books_left} books left",
            book.item_count, book.item.registry_key
        ),
    )?;
    test.succeed();
    Ok(())
}
