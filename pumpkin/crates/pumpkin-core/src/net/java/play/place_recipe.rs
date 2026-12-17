#[allow(clippy::wildcard_imports)]
use super::*;

impl JavaClient {
    #[allow(clippy::too_many_lines)]
    pub fn handle_place_recipe(
        &self,
        server: &Arc<Server>,
        player: &Arc<Player>,
        packet: &SPlaceRecipe,
    ) {
        use crate::net::java::recipe_helper::{
            GenericIngredient, can_clear_grid, compute_biggest_craftable, take_ingredients,
        };
        use crate::server::recipe::DynamicRecipe;
        use pumpkin_data::recipes::{
            CookingRecipeType, CraftingRecipeTypes, RECIPES_COOKING, RECIPES_CRAFTING,
        };
        use pumpkin_data::screen::WindowType;
        use pumpkin_inventory::crafting::recipe_provider::RecipeProvider;

        let mut target_id = packet.recipe_display_id.0 as usize;
        let mut use_max = packet.use_max_items;

        // Count crafting display IDs.
        let crafting_display_count = RECIPES_CRAFTING
            .iter()
            .filter(|r| {
                !matches!(
                    r,
                    CraftingRecipeTypes::CraftingSpecial(_)
                        | CraftingRecipeTypes::CraftingDecoratedPot { .. }
                )
            })
            .count();
        let cooking_display_count = RECIPES_COOKING.len();
        let dynamic_recipes = server.recipe_manager.get_dynamic_recipes();

        let (window_type, grid_width, crafting_inv) = {
            let screen_handler_arc = player
                .current_screen_handler
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            let handler = screen_handler_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let win_type = handler.window_type();
            match win_type {
                Some(WindowType::Crafting) => (
                    win_type,
                    3usize,
                    handler.get_behaviour().slots[1].get_inventory(),
                ),
                None => (
                    win_type,
                    2usize,
                    handler.get_behaviour().slots[1].get_inventory(),
                ),
                Some(WindowType::Furnace | WindowType::BlastFurnace | WindowType::Smoker) => (
                    win_type,
                    1usize,
                    handler.get_behaviour().slots[0].get_inventory(),
                ),
                _ => return,
            }
        };

        // Paper fires `PlayerRecipeBookClickEvent` with the recipe key once the recipe and the recipe book menu are
        // known, then places the recipe and the shift click its listeners chose.
        {
            use pumpkin_protocol::java::client::play::displayed_recipes;
            let displayed = server.recipe_manager.get_dynamic_recipes_internal();
            let Some(recipe_id) = usize::try_from(packet.recipe_display_id.0)
                .ok()
                .and_then(|display| displayed_recipes(&displayed).nth(display))
                .map(str::to_string)
            else {
                return;
            };
            let click_event = server.plugin_manager.fire_blocking(
                server,
                crate::plugin::api::events::player::player_recipe_book_click::PlayerRecipeBookClickEvent::new(
                    player.clone(),
                    recipe_id.clone(),
                    use_max,
                ),
            );
            if click_event.cancelled {
                return;
            }
            use_max = click_event.make_all;
            if click_event.recipe_id != recipe_id {
                // Paper: a recipe that does not exist places nothing.
                let Some(display) =
                    displayed_recipes(&server.recipe_manager.get_dynamic_recipes_internal())
                        .position(|id| id == click_event.recipe_id)
                else {
                    return;
                };
                target_id = display;
            }
        }

        let is_cooking_window = matches!(
            window_type,
            Some(WindowType::Furnace | WindowType::BlastFurnace | WindowType::Smoker)
        );
        let grid_size = if is_cooking_window {
            1
        } else {
            grid_width * grid_width
        };
        let mut ingredient_slots: Vec<Option<GenericIngredient<'_>>> = vec![None; grid_size];

        if is_cooking_window {
            if target_id < crafting_display_count
                || target_id >= crafting_display_count + cooking_display_count
            {
                return;
            }
            let cooking_recipe = &RECIPES_COOKING[target_id - crafting_display_count];
            let ingredient = match (window_type, cooking_recipe) {
                (Some(WindowType::Furnace), CookingRecipeType::Smelting(r))
                | (Some(WindowType::BlastFurnace), CookingRecipeType::Blasting(r))
                | (Some(WindowType::Smoker), CookingRecipeType::Smoking(r)) => &r.ingredient,
                _ => return,
            };
            ingredient_slots[0] = Some(GenericIngredient::Vanilla(ingredient));
        } else if target_id < crafting_display_count {
            // Crafting recipe
            let mut counter = 0usize;
            let recipe = RECIPES_CRAFTING.iter().find(|r| {
                if matches!(
                    r,
                    CraftingRecipeTypes::CraftingSpecial(_)
                        | CraftingRecipeTypes::CraftingDecoratedPot { .. }
                ) {
                    return false;
                }
                let found = counter == target_id;
                counter += 1;
                found
            });
            let Some(recipe) = recipe else { return };

            match recipe {
                CraftingRecipeTypes::CraftingShaped { pattern, key, .. } => {
                    for (row, row_str) in pattern.iter().enumerate() {
                        for (col, ch) in row_str.chars().enumerate() {
                            if ch != ' '
                                && let Some(ing) =
                                    key.iter().find_map(|(k, v)| (*k == ch).then_some(v))
                                && row * grid_width + col < grid_size
                            {
                                ingredient_slots[row * grid_width + col] =
                                    Some(GenericIngredient::Vanilla(ing));
                            }
                        }
                    }
                }
                CraftingRecipeTypes::CraftingShapeless { ingredients, .. } => {
                    for (i, ing) in ingredients.iter().enumerate().take(grid_size) {
                        ingredient_slots[i] = Some(GenericIngredient::Vanilla(ing));
                    }
                }
                CraftingRecipeTypes::CraftingTransmute {
                    input,
                    material,
                    material_count,
                    ..
                } => {
                    let needed_materials = usize::from(material_count.0.max(1));
                    if grid_size > needed_materials {
                        ingredient_slots[0] = Some(GenericIngredient::Vanilla(input));
                        for slot in ingredient_slots.iter_mut().skip(1).take(needed_materials) {
                            *slot = Some(GenericIngredient::Vanilla(material));
                        }
                    }
                }
                _ => return,
            }
        } else {
            if target_id < crafting_display_count + cooking_display_count {
                return;
            }
            let dynamic_id = target_id - crafting_display_count - cooking_display_count;
            let Some(DynamicRecipe::Crafting(crafting)) = dynamic_recipes.get(dynamic_id) else {
                return;
            };

            match crafting {
                pumpkin_protocol::codec::recipe::OwnedCraftingRecipe::Shaped {
                    pattern,
                    key,
                    ..
                } => {
                    for (row, row_str) in pattern.iter().enumerate() {
                        for (col, ch) in row_str.chars().enumerate() {
                            if ch != ' '
                                && let Some((_, ing)) = key.iter().find(|(k, _)| *k == ch)
                                && row * grid_width + col < grid_size
                            {
                                ingredient_slots[row * grid_width + col] =
                                    Some(GenericIngredient::Dynamic(ing));
                            }
                        }
                    }
                }

                pumpkin_protocol::codec::recipe::OwnedCraftingRecipe::Shapeless {
                    ingredients,
                    ..
                } => {
                    for (i, ing) in ingredients.iter().enumerate().take(grid_size) {
                        ingredient_slots[i] = Some(GenericIngredient::Dynamic(ing));
                    }
                }
            }
        }

        // Check if this exact recipe is already placed (determines stacking vs fresh fill).
        let recipe_matches = {
            let mut ok = true;
            for (idx, ing) in ingredient_slots.iter().enumerate() {
                let stack = crafting_inv.get_stack(idx);
                match ing {
                    None => {
                        if !stack.is_empty() {
                            ok = false;
                            break;
                        }
                    }
                    Some(ingredient) => {
                        if stack.is_empty() || !ingredient.match_item(stack.item) {
                            ok = false;
                            break;
                        }
                    }
                }
            }
            ok
        };

        // Read minimum count from occupied slots before clearing (needed for stacking).
        let current_min = if recipe_matches && !use_max {
            let mut min = u8::MAX;
            for (idx, ing) in ingredient_slots.iter().enumerate() {
                if ing.is_some() {
                    let stack = crafting_inv.get_stack(idx);
                    if !stack.is_empty() {
                        min = min.min(stack.item_count);
                    }
                }
            }
            if min == u8::MAX { 0 } else { min }
        } else {
            0
        };

        let grid: Vec<_> = (0..grid_size).map(|i| crafting_inv.get_stack(i)).collect();
        if !player.is_creative() && !can_clear_grid(&player.inventory, &grid) {
            return;
        }
        let active_ingredients: Vec<GenericIngredient<'_>> =
            ingredient_slots.iter().flatten().copied().collect();
        if recipe_matches {
            let biggest_craftable =
                compute_biggest_craftable(&active_ingredients, &player.inventory, &grid);
            // Vanilla changes nothing if a slot of the placed recipe can't take one more item
            if grid.iter().any(|stack| {
                !stack.is_empty()
                    && stack.item_count >= biggest_craftable.min(stack.get_max_stack_size())
            }) {
                return;
            }
        }

        // Clear the grid, returning items to inventory.
        for i in 0..grid_size {
            let stack = crafting_inv.remove_stack(i);
            if !stack.is_empty() {
                player.inventory.offer(stack, false, player.as_ref());
            }
        }

        // Determine how many of each ingredient to place per slot. Counted again, because some of
        // the grid items may be in the off hand now.
        let biggest_craftable =
            compute_biggest_craftable(&active_ingredients, &player.inventory, &[]);
        let amount_to_craft = if use_max {
            biggest_craftable
        } else {
            // `current_min` is 0 unless the recipe is already placed
            current_min.saturating_add(1).min(biggest_craftable)
        };

        // Fill each grid slot with exactly `amount_to_craft` matching items.
        if amount_to_craft > 0
            && let Some(taken) =
                take_ingredients(&player.inventory, &active_ingredients, amount_to_craft)
        {
            let slots = ingredient_slots
                .iter()
                .enumerate()
                .filter_map(|(idx, ingredient)| ingredient.is_some().then_some(idx));
            for (idx, stack) in slots.zip(taken) {
                crafting_inv.set_stack(idx, stack);
            }
        }

        let screen_handler_arc = player
            .current_screen_handler
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        screen_handler_arc
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .send_content_updates();
        player.finish_screen_actions();
        player.prepare_result(Some(&Vec::new()));
    }
}
