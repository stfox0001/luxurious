use std::sync::{PoisonError, atomic::Ordering};

use pumpkin_data::{Block, block_properties::FurnaceLikeProperties};
use pumpkin_gametest::{GameTestContext, GameTestError, GameTestResult};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_protocol::java::server::play::SlotActionType;
use pumpkin_util::{
    GameMode, Hand,
    math::{experience, position::BlockPos, vector3::Vector3},
};

use crate::server::server_test_manager::server_world;

pub(super) async fn test_furnace_ignites_and_smelts(test: GameTestContext) -> GameTestResult<()> {
    test.set_dimensions(3, 4, 3).await?;
    test.build_floor(3, 3, &Block::STONE).await?;

    let furnace_pos = BlockPos::new(1, 1, 1);
    test.set_block_default(&furnace_pos, &Block::FURNACE)
        .await?;

    // Slot 0 = input (raw_iron), Slot 1 = fuel (coal)
    test.set_container_item(&furnace_pos, 0, "minecraft:raw_iron", 1)
        .await?;
    test.set_container_item(&furnace_pos, 1, "minecraft:coal", 1)
        .await?;

    test.succeed_when(move |test| async move {
        let props = FurnaceLikeProperties::from_state_id(test.block_state_id(&furnace_pos).await);
        test.assert_true(
            props.lit,
            "Expected furnace to ignite (lit=true) when loaded with raw_iron and coal",
        )?;
        test.assert_container_contains_count(&furnace_pos, "minecraft:coal", 0)
            .await
    })?;
    Ok(())
}

pub(super) async fn test_furnace_returns_empty_bucket_from_lava_bucket_fuel(
    test: GameTestContext,
) -> GameTestResult<()> {
    test.set_dimensions(3, 4, 3).await?;
    test.build_floor(3, 3, &Block::STONE).await?;

    let furnace_pos = BlockPos::new(1, 1, 1);
    test.set_block_default(&furnace_pos, &Block::FURNACE)
        .await?;
    test.set_container_item(&furnace_pos, 0, "minecraft:raw_iron", 1)
        .await?;
    test.set_container_item(&furnace_pos, 1, "minecraft:lava_bucket", 1)
        .await?;

    test.start_sequence()
        .then_wait_until(move |test| async move {
            test.assert_container_contains_count(&furnace_pos, "minecraft:lava_bucket", 0)
                .await?;
            test.assert_container_contains_count(&furnace_pos, "minecraft:bucket", 1)
                .await
        })
        .then_idle(1)
        .then_execute(move |test| async move {
            test.assert_container_contains_count(&furnace_pos, "minecraft:bucket", 1)
                .await
        })
        .then_succeed();
    Ok(())
}

pub(super) async fn test_cooking_time_per_cooking_block(
    test: GameTestContext,
) -> GameTestResult<()> {
    test.set_dimensions(7, 4, 3).await?;
    test.build_floor(7, 3, &Block::STONE).await?;

    let furnace = BlockPos::new(1, 1, 1);
    let smoker = BlockPos::new(3, 1, 1);
    let blast_furnace = BlockPos::new(5, 1, 1);
    for (pos, block, input) in [
        (furnace, &Block::FURNACE, "minecraft:beef"),
        (smoker, &Block::SMOKER, "minecraft:beef"),
        (blast_furnace, &Block::BLAST_FURNACE, "minecraft:raw_iron"),
    ] {
        test.set_block_default(&pos, block).await?;
        test.set_container_item(&pos, 0, input, 2).await?;
        test.set_container_item(&pos, 1, "minecraft:coal", 1)
            .await?;
    }

    let check = move |furnace_count, fast_count| {
        move |test: GameTestContext| async move {
            test.assert_container_contains_count(&furnace, "minecraft:cooked_beef", furnace_count)
                .await?;
            test.assert_container_contains_count(&smoker, "minecraft:cooked_beef", fast_count)
                .await?;
            test.assert_container_contains_count(&blast_furnace, "minecraft:iron_ingot", fast_count)
                .await
        }
    };
    // 200 ticks per item in a furnace, 100 in a smoker or blast furnace.
    test.start_sequence()
        .then_idle(95)
        .then_execute(check(0, 0))
        .then_idle(10)
        .then_execute(check(0, 1))
        .then_idle(90)
        .then_execute(check(0, 1))
        .then_idle(10)
        .then_execute(check(1, 2))
        .then_succeed();
    Ok(())
}

pub(super) async fn test_furnace_gives_stored_experience(
    test: GameTestContext,
) -> GameTestResult<()> {
    test.set_dimensions(7, 4, 5).await?;
    test.build_floor(7, 5, &Block::STONE).await?;

    // Raw gold gives exactly one point, so no amount is left to chance.
    let mut recipes_used = NbtCompound::new();
    recipes_used.put_int("minecraft:gold_ingot_from_smelting_raw_gold", 3);
    let mut nbt = NbtCompound::new();
    nbt.put_string("id", "minecraft:furnace".to_string());
    nbt.put_compound("RecipesUsed", recipes_used);
    let [clicked, shift_clicked, broken] = [1, 3, 5].map(|x| BlockPos::new(x, 1, 1));
    for pos in [clicked, shift_clicked, broken] {
        test.set_block_with_nbt(&pos, Block::FURNACE.default_state.id, &nbt)
            .await?;
        test.set_container_item(&pos, 2, "minecraft:gold_ingot", 3)
            .await?;
    }

    let simulated_player = test
        .spawn_simulated_player("Smelter", Vector3::new(3.5, 1.0, 3.5), GameMode::Survival)
        .await?;
    let player = server_world(&test)?
        .get_player_by_id(simulated_player.entity_id())
        .ok_or_else(|| GameTestError::World("Simulated player is missing".to_string()))?;

    for (pos, action) in [
        (clicked, SlotActionType::Pickup),
        (shift_clicked, SlotActionType::QuickMove),
    ] {
        simulated_player.use_block(&test.absolute_pos(&pos), Hand::Right)?;
        let screen_handler = player
            .current_screen_handler
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        screen_handler
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .on_slot_click(2, 0, action, player.as_ref());
        test.assert_container_empty(&pos).await?;
    }
    simulated_player.break_block(&test.absolute_pos(&broken))?;

    let check = move |test: GameTestContext| {
        let total = experience::points_to_level(player.get_experience_level())
            + player.experience_points.load(Ordering::Relaxed);
        async move {
            test.assert_true(
                total == 9,
                format!("Expected 3 points per furnace, the player has {total} in total"),
            )
        }
    };
    test.start_sequence()
        .then_wait_until(check.clone())
        .then_idle(20)
        .then_execute(check)
        .then_succeed();
    Ok(())
}
