use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::recipes::RecipeIngredientTypes;
use pumpkin_inventory::player::player_inventory::PlayerInventory;
use pumpkin_protocol::codec::recipe::OwnedRecipeIngredient;

#[derive(Clone, Copy)]
pub enum GenericIngredient<'a> {
    Vanilla(&'a RecipeIngredientTypes),
    Dynamic(&'a OwnedRecipeIngredient),
}

impl GenericIngredient<'_> {
    #[must_use]
    pub fn match_item(&self, item: &Item) -> bool {
        match self {
            Self::Vanilla(v) => v.match_item(item),
            Self::Dynamic(d) => d.match_item(item),
        }
    }
}

/// Groups identical stacks, so each placed stack comes from a single item with the same components.
fn group_stacks<'a>(stacks: impl Iterator<Item = &'a ItemStack>) -> Vec<(&'a ItemStack, u32)> {
    let mut groups: Vec<(&ItemStack, u32)> = Vec::new();
    for stack in stacks.filter(|stack| !stack.is_empty()) {
        if let Some(group) = groups
            .iter_mut()
            .find(|(other, _)| other.are_items_and_components_equal(stack))
        {
            group.1 += u32::from(stack.item_count);
        } else {
            groups.push((stack, u32::from(stack.item_count)));
        }
    }
    groups
}

/// Picks a group for every ingredient that can supply `amount` items without going over its max stack size.
fn pick_groups(
    groups: &[(&ItemStack, u32)],
    ingredients: &[GenericIngredient<'_>],
    amount: u8,
) -> Option<Vec<usize>> {
    let mut budget: Vec<u32> = groups.iter().map(|(_, count)| *count).collect();
    ingredients
        .iter()
        .map(|ingredient| {
            let idx = groups.iter().zip(&budget).position(|((stack, _), count)| {
                *count >= u32::from(amount)
                    && amount <= stack.get_max_stack_size()
                    && ingredient.match_item(stack.item)
            })?;
            budget[idx] -= u32::from(amount);
            Some(idx)
        })
        .collect()
}

/// Takes `amount` items for every ingredient, or nothing if the inventory can't supply all of them.
pub fn take_ingredients(
    inventory: &PlayerInventory,
    ingredients: &[GenericIngredient<'_>],
    amount: u8,
) -> Option<Vec<ItemStack>> {
    let mut main_inventory = inventory
        .main_inventory
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let templates: Vec<ItemStack> = {
        let groups = group_stacks(main_inventory.iter());
        pick_groups(&groups, ingredients, amount)?
            .into_iter()
            .map(|idx| groups[idx].0.clone())
            .collect()
    };

    let taken = templates
        .into_iter()
        .map(|template| {
            let mut missing = amount;
            for stack in main_inventory.iter_mut() {
                if missing == 0 {
                    break;
                }
                if stack.are_items_and_components_equal(&template) {
                    missing -= stack.split(missing).item_count;
                }
            }
            template.copy_with_count(amount)
        })
        .collect();
    Some(taken)
}

/// Counts the items in the inventory and in the crafting grid.
pub fn compute_biggest_craftable(
    ingredients: &[GenericIngredient<'_>],
    inventory: &PlayerInventory,
    grid: &[ItemStack],
) -> u8 {
    let main_inventory = inventory
        .main_inventory
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let groups = group_stacks(main_inventory.iter().chain(grid));
    (1..=64)
        .rev()
        .find(|amount| pick_groups(&groups, ingredients, *amount).is_some())
        .unwrap_or(0)
}

/// Checks that the inventory has room for the items in the crafting grid.
///
/// Mojang name: `testClearGrid`
pub fn can_clear_grid(inventory: &PlayerInventory, grid: &[ItemStack]) -> bool {
    let free_slots = inventory
        .main_inventory
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .filter(|stack| stack.is_empty())
        .count();
    let mut new_stacks: Vec<ItemStack> = Vec::new();
    for stack in grid.iter().filter(|stack| !stack.is_empty()) {
        if inventory.get_occupied_slot_with_room_for_stack(stack) != -1 {
            continue;
        }
        if let Some(other) = new_stacks.iter_mut().find(|other| {
            other.item == stack.item
                && other.item_count + stack.item_count <= other.get_max_stack_size()
        }) {
            other.item_count += stack.item_count;
        } else if new_stacks.len() < free_slots {
            new_stacks.push(stack.clone());
        } else {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use pumpkin_inventory::{Inventory, entity_equipment::EntityEquipment};

    use super::*;

    fn inventory(stacks: &[(u8, &'static Item)]) -> PlayerInventory {
        let inventory = PlayerInventory::new(
            Arc::new(Mutex::new(EntityEquipment::new())),
            Arc::new(pumpkin_inventory::build_equipment_slots()),
        );
        for (slot, (count, item)) in stacks.iter().enumerate() {
            inventory.set_stack(slot, ItemStack::new(*count, item));
        }
        inventory
    }

    #[test]
    fn amount_is_limited_by_the_smallest_max_stack_size() {
        let pearl = RecipeIngredientTypes::Simple("minecraft:ender_pearl");
        let powder = RecipeIngredientTypes::Simple("minecraft:blaze_powder");
        let ingredients = [
            GenericIngredient::Vanilla(&pearl),
            GenericIngredient::Vanilla(&powder),
        ];
        let inventory = inventory(&[
            (16, &Item::ENDER_PEARL),
            (16, &Item::ENDER_PEARL),
            (64, &Item::BLAZE_POWDER),
        ]);

        assert_eq!(compute_biggest_craftable(&ingredients, &inventory, &[]), 16);
        assert!(take_ingredients(&inventory, &ingredients, 17).is_none());
        assert_eq!(inventory.get_stack(2).item_count, 64);

        let taken = take_ingredients(&inventory, &ingredients, 16).unwrap();
        assert_eq!(
            taken.iter().map(|s| s.item_count).collect::<Vec<_>>(),
            [16, 16]
        );
        assert!(inventory.get_stack(0).is_empty());
        assert_eq!(inventory.get_stack(1).item_count, 16);
        assert_eq!(inventory.get_stack(2).item_count, 48);
    }

    #[test]
    fn missing_ingredients_leave_the_inventory_alone() {
        let planks = RecipeIngredientTypes::Simple("minecraft:oak_planks");
        let ingredients = [GenericIngredient::Vanilla(&planks); 2];
        let inventory = inventory(&[(1, &Item::OAK_PLANKS), (2, &Item::OAK_PLANKS)]);

        assert_eq!(compute_biggest_craftable(&ingredients, &inventory, &[]), 1);
        assert!(take_ingredients(&inventory, &ingredients, 2).is_none());
        assert_eq!(inventory.get_stack(0).item_count, 1);
        assert_eq!(inventory.get_stack(1).item_count, 2);

        assert!(take_ingredients(&inventory, &ingredients, 1).is_some());
        assert!(inventory.get_stack(0).is_empty());
        assert_eq!(inventory.get_stack(1).item_count, 1);
    }

    #[test]
    fn grid_is_only_cleared_into_free_space() {
        let grid = [(); 2].map(|()| ItemStack::new(32, &Item::GOLD_INGOT));
        let mut stacks = [(64, &Item::STONE); PlayerInventory::MAIN_SIZE];
        assert!(!can_clear_grid(&inventory(&stacks), &grid));

        stacks[5] = (1, &Item::GOLD_INGOT);
        assert!(can_clear_grid(&inventory(&stacks), &grid));

        // Both grid stacks share the free slot
        stacks[5] = (0, &Item::AIR);
        assert!(can_clear_grid(&inventory(&stacks), &grid));
        let grid = [(); 2].map(|()| ItemStack::new(33, &Item::GOLD_INGOT));
        assert!(!can_clear_grid(&inventory(&stacks), &grid));
    }
}
