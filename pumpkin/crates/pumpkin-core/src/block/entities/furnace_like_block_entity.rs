use pumpkin_data::{BlockId, item_stack::ItemStack, recipes::CookingRecipe};

use crate::block::entities::{BlockEntity, PropertyDelegate};
pub use pumpkin_inventory::ExperienceContainer;
use pumpkin_inventory::{Clearable, Inventory};

/// `FurnaceLikeProperties::handles_block_id` also matches `REDSTONE_WALL_TORCH`, which shares the
/// same `lit`+`facing` property layout as the cooking blocks - so it can't be used to guard
/// against a furnace/blast furnace/smoker entity outliving its block.
pub(crate) const fn is_cooking_block(id: BlockId) -> bool {
    matches!(
        id,
        BlockId::FURNACE | BlockId::BLAST_FURNACE | BlockId::SMOKER
    )
}

/// Vanilla `AbstractFurnaceBlockEntity.createExperience`: a fraction is the chance of one more
/// point.
pub(crate) fn roll_experience(count: u32, experience: f32) -> i32 {
    let total = count as f32 * experience;
    total.floor() as i32 + i32::from(rand::random::<f32>() < total.fract())
}

/// Trait for extracting smelting experience from cooking block entities.
pub trait CookingBlockEntityBase:
    Sync + Send + Inventory + PropertyDelegate + BlockEntity + Clearable
{
    fn get_cooking_time_spent(&self) -> u16;
    fn get_cooking_total_time(&self) -> u16;
    fn get_lit_time_remaining(&self) -> u16;
    fn get_lit_total_time(&self) -> u16;
    fn get_speed_multiplier(&self) -> f32;

    /// Vanilla `AbstractFurnaceBlockEntity.getTotalCookTime`.
    fn get_total_cook_time(&self, recipe: &CookingRecipe) -> u16 {
        let speed_multiplier = self.get_speed_multiplier();
        if speed_multiplier > 0.0 {
            (recipe.cookingtime as f32 / speed_multiplier).ceil() as u16
        } else {
            recipe.cookingtime as u16
        }
    }

    /// Track that a recipe was used (for XP calculation on extraction)
    /// Uses the result item ID as the recipe identifier
    fn add_recipe_used(&self, recipe: &CookingRecipe);
    /// Extract and reset accumulated experience, returning the total as an integer
    /// Calculates the XP of each tracked recipe and clears the `recipes_used` map
    fn extract_experience_from_recipes(&self) -> Vec<(String, i32)>;

    fn get_input_item(&self) -> ItemStack;
    fn get_fuel_item(&self) -> ItemStack;
    fn get_output_item(&self) -> ItemStack;

    fn set_cooking_time_spent(&self, spent_time: u16);
    fn set_cooking_total_time(&self, total_time: u16);
    fn set_lit_time_remaining(&self, remaining_time: u16);
    fn set_lit_total_time(&self, total_time: u16);
    fn set_speed_multiplier(&self, speed_multiplier: f32);

    fn is_burning(&self) -> bool;
    fn can_accept_recipe_output(&self, recipe: Option<&CookingRecipe>, max_count: u8) -> bool;
    /// Vanilla `AbstractFurnaceBlockEntity.burn`: turns one `ingredient` into `result`.
    fn craft_recipe(
        &self,
        recipe: &CookingRecipe,
        ingredient: &ItemStack,
        result: ItemStack,
    ) -> bool;
}

#[macro_export]
macro_rules! impl_cooking_block_entity_base {
    ($struct_name:ty) => {
        impl CookingBlockEntityBase for $struct_name {
            fn get_cooking_time_spent(&self) -> u16 {
                self.cooking_time_spent.load(Ordering::Relaxed)
            }

            fn get_cooking_total_time(&self) -> u16 {
                self.cooking_total_time.load(Ordering::Relaxed)
            }

            fn get_lit_time_remaining(&self) -> u16 {
                self.lit_time_remaining.load(Ordering::Relaxed)
            }

            fn get_lit_total_time(&self) -> u16 {
                self.lit_total_time.load(Ordering::Relaxed)
            }

            fn get_speed_multiplier(&self) -> f32 {
                f32::from_bits(self.speed_multiplier_bits.load(Ordering::Relaxed))
            }

            fn get_input_item(&self) -> ItemStack {
                let items = self
                    .items
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                items[0].clone()
            }

            fn get_fuel_item(&self) -> ItemStack {
                let items = self
                    .items
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                items[1].clone()
            }

            fn get_output_item(&self) -> ItemStack {
                let items = self
                    .items
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                items[2].clone()
            }

            fn set_cooking_time_spent(&self, spent_time: u16) {
                self.cooking_time_spent.store(spent_time, Ordering::Relaxed);
            }

            fn set_cooking_total_time(&self, total_time: u16) {
                self.cooking_total_time.store(total_time, Ordering::Relaxed);
            }

            fn set_lit_time_remaining(&self, remaining_time: u16) {
                self.lit_time_remaining
                    .store(remaining_time, Ordering::Relaxed);
            }

            fn set_lit_total_time(&self, total_time: u16) {
                self.lit_total_time.store(total_time, Ordering::Relaxed);
            }

            fn set_speed_multiplier(&self, speed_multiplier: f32) {
                self.speed_multiplier_bits
                    .store(speed_multiplier.to_bits(), Ordering::Relaxed);
            }

            fn is_burning(&self) -> bool {
                self.get_lit_time_remaining() > 0
            }

            fn add_recipe_used(&self, recipe: &pumpkin_data::recipes::CookingRecipe) {
                // Track recipe usage by recipe ID for XP calculation
                let recipe_id = recipe.recipe_id.to_string();
                let mut recipes = self
                    .recipes_used
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                *recipes.entry(recipe_id).or_insert(0) += 1;
            }

            fn extract_experience_from_recipes(&self) -> Vec<(String, i32)> {
                let recipes = std::mem::take(
                    &mut *self
                        .recipes_used
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner),
                );
                recipes
                    .into_iter()
                    .filter_map(|(recipe_id, count)| {
                        let xp = pumpkin_data::recipes::get_recipe_experience(&recipe_id)?;
                        let xp =
                            $crate::block::entities::furnace_like_block_entity::roll_experience(
                                count, xp,
                            );
                        Some((recipe_id, xp))
                    })
                    .collect()
            }

            fn can_accept_recipe_output(
                &self,
                recipe: Option<&pumpkin_data::recipes::CookingRecipe>,
                max_count: u8,
            ) -> bool {
                let Some(recipe) = recipe else { return false };
                let Ok(items) = self.items.try_read() else {
                    return false;
                };

                let is_top_items_empty = items[0].is_empty();
                let side_item_stack = &items[2];

                if side_item_stack.is_empty() {
                    return !is_top_items_empty;
                }

                if let Some(recipe_output_item) = pumpkin_data::item::Item::from_registry_key(
                    recipe
                        .result
                        .id
                        .strip_prefix("minecraft:")
                        .unwrap_or(&recipe.result.id),
                ) && !is_top_items_empty
                    && recipe_output_item.id == side_item_stack.item.id
                    && side_item_stack.item_count < max_count
                    && side_item_stack.item_count < side_item_stack.get_max_stack_size()
                {
                    return true;
                }
                false
            }

            fn craft_recipe(
                &self,
                recipe: &pumpkin_data::recipes::CookingRecipe,
                ingredient: &ItemStack,
                result: ItemStack,
            ) -> bool {
                let mut items = self
                    .items
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if items[0].is_empty() || !items[0].are_items_and_components_equal(ingredient) {
                    return false;
                }
                if !result.is_empty() {
                    if items[2].is_empty() {
                        items[2] = result;
                    } else if items[2].are_items_and_components_equal(&result) {
                        items[2].increment(result.item_count);
                    } else {
                        return false;
                    }
                }

                // Track recipe usage for XP calculation (vanilla RecipesUsed format)
                self.add_recipe_used(recipe);

                if items[0].item.id == pumpkin_data::item::Item::WET_SPONGE.id
                    && !items[1].is_empty()
                    && items[1].item.id == pumpkin_data::item::Item::BUCKET.id
                {
                    items[1] = ItemStack::new(1, &pumpkin_data::item::Item::WATER_BUCKET);
                }

                items[0].decrement(1);
                true
            }
        }
    };
}

#[macro_export]
macro_rules! impl_property_delegate_for_cooking {
    ($struct_name:ty) => {
        impl $crate::block::entities::PropertyDelegate for $struct_name {
            fn get_property(&self, index: i32) -> i32 {
                match index {
                    0 => self.get_lit_time_remaining() as i32,
                    1 => self.get_lit_total_time() as i32,
                    2 => self.get_cooking_time_spent() as i32,
                    3 => self.get_cooking_total_time() as i32,
                    _ => 0,
                }
            }

            fn set_property(&self, index: i32, value: i32) {
                let value = value as u16;
                match index {
                    0 => self.set_lit_time_remaining(value),
                    1 => self.set_lit_total_time(value),
                    2 => self.set_cooking_time_spent(value),
                    3 => self.set_cooking_total_time(value),
                    _ => {}
                }
                // After the write: a sleeping furnace that sees the stamp also sees the new time.
                pumpkin_util::lith::stamps::bump_block(
                    self.position.0.x,
                    self.position.0.y,
                    self.position.0.z,
                );
            }

            fn get_properties_size(&self) -> i32 {
                4
            }
        }
    };
}

#[macro_export]
macro_rules! impl_clearable_for_cooking {
    ($struct_name:ty) => {
        impl pumpkin_inventory::Clearable for $struct_name {
            fn clear(&self) {
                let mut items = self
                    .items
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                items.fill_with(|| ItemStack::EMPTY.clone());
                self.mark_dirty();
            }
        }
    };
}

#[macro_export]
macro_rules! impl_experience_container_for_cooking {
    ($struct_name:ty) => {
        impl $crate::block::entities::furnace_like_block_entity::ExperienceContainer
            for $struct_name
        {
            fn extract_experience(&self) -> Vec<(String, i32)> {
                // Delegate to the CookingBlockEntityBase method
                self.extract_experience_from_recipes()
            }
        }
    };
}

#[macro_export]
macro_rules! impl_inventory_for_cooking {
    ($struct_name:ty, $recipe_kind:expr) => {
        impl pumpkin_inventory::Inventory for $struct_name {
            fn size(&self) -> usize {
                Self::INVENTORY_SIZE
            }

            fn is_empty(&self) -> bool {
                let items = self
                    .items
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                items.iter().all(|s| s.is_empty())
            }

            fn get_stack(&self, slot: usize) -> ItemStack {
                let items = self
                    .items
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                items[slot].clone()
            }

            fn remove_stack(&self, slot: usize) -> ItemStack {
                let mut items = self
                    .items
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let removed = std::mem::replace(&mut items[slot], ItemStack::EMPTY.clone());
                self.mark_dirty();
                removed
            }

            fn remove_stack_specific(&self, slot: usize, amount: u8) -> ItemStack {
                let mut items = self
                    .items
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let res = if !items[slot].is_empty() && amount > 0 {
                    items[slot].split(amount)
                } else {
                    ItemStack::EMPTY.clone()
                };
                self.mark_dirty();
                res
            }

            fn set_stack(&self, slot: usize, stack: ItemStack) {
                let mut items = self
                    .items
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let is_same_item = !stack.is_empty()
                    && ItemStack::are_items_and_components_equal(&items[slot], &stack);

                items[slot] = stack.clone();
                self.on_stack_set(slot, is_same_item, &stack);

                // Always consider the inventory changed when setting a stack
                self.mark_dirty();
            }

            fn update_stack(
                &self,
                slot: usize,
                update: &mut dyn FnMut(&mut ItemStack) -> bool,
            ) -> bool {
                let mut items = self
                    .items
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let Some(stack) = items.get_mut(slot) else {
                    return false;
                };
                let old = (slot == 0).then(|| stack.clone());
                if !update(stack) {
                    return false;
                }
                let is_same_item = old.is_some_and(|old| {
                    !stack.is_empty() && ItemStack::are_items_and_components_equal(&old, stack)
                });
                self.on_stack_set(slot, is_same_item, stack);
                drop(items);
                // Also without a `mark_dirty` from the caller, a sleeping furnace looks again.
                $crate::block::entities::stamp_contents(self.position);
                true
            }

            fn mark_dirty(&self) {
                self.dirty.store(true, Ordering::Relaxed);
                $crate::block::entities::output_signal::mark_output_signal_changed(
                    &self.comparator_dirty,
                    self.position,
                );
            }

            fn is_valid_slot_for(&self, slot: usize, stack: &ItemStack) -> bool {
                match slot {
                    2 => false,
                    1 => stack
                        .get_data_component::<pumpkin_data::data_component_impl::CookingFuelImpl>()
                        .is_some()
                        || (stack.item.id == pumpkin_data::item::Item::BUCKET.id
                            && self.get_stack(1).item.id != pumpkin_data::item::Item::BUCKET.id),
                    _ => slot < Self::INVENTORY_SIZE,
                }
            }

            fn is_sided(&self) -> bool {
                true
            }

            fn get_slots_for_face(
                &self,
                direction: pumpkin_data::BlockDirection,
            ) -> &'static [usize] {
                match direction {
                    pumpkin_data::BlockDirection::Down => &[2, 1],
                    pumpkin_data::BlockDirection::Up => &[0],
                    _ => &[1],
                }
            }

            fn can_take_item_through_face(
                &self,
                slot: usize,
                stack: &ItemStack,
                direction: pumpkin_data::BlockDirection,
            ) -> bool {
                use pumpkin_data::tag::Taggable;
                if direction == pumpkin_data::BlockDirection::Down && slot == 1 {
                    stack
                        .item
                        .has_tag(&pumpkin_data::tag::Item::MINECRAFT_FURNACE_FUEL_BOTTOM_TAKEABLE)
                } else {
                    true
                }
            }

            fn as_any(&self) -> &dyn std::any::Any {
                self
            }
        }

        impl $struct_name {
            /// Vanilla `AbstractFurnaceBlockEntity.consumeFuel`.
            fn consume_fuel(&self, world: &Arc<$crate::world::World>, fuel: &ItemStack) {
                let remainder = {
                    let mut items = self
                        .items
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if items[1].is_empty() || !items[1].are_items_and_components_equal(fuel) {
                        return;
                    }
                    let Some(remainder) = items[1].item.crafting_remainder else {
                        items[1].decrement(1);
                        return;
                    };
                    items[1].decrement(1);
                    let remainder = ItemStack::new(1, remainder);
                    if items[1].is_empty() {
                        items[1] = remainder;
                        return;
                    }
                    remainder
                };
                let entity = $crate::entity::Entity::new(
                    world.clone(),
                    self.position.to_centered_f64(),
                    &pumpkin_data::entity::EntityType::ITEM,
                );
                world.spawn_entity(std::sync::Arc::new($crate::entity::item::ItemEntity::new(
                    entity, remainder,
                )));
            }

            fn smelt(
                &self,
                world: &Arc<$crate::world::World>,
                recipe: &pumpkin_data::recipes::CookingRecipe,
                ingredient: &ItemStack,
            ) {
                let Some(result_item) = pumpkin_data::item::Item::from_registry_key(
                    recipe
                        .result
                        .id
                        .strip_prefix("minecraft:")
                        .unwrap_or(&recipe.result.id),
                ) else {
                    return;
                };
                let mut result = ItemStack::new(recipe.result.count, result_item);
                if let Some(event) = world.plugin_event(|| {
                    $crate::plugin::api::events::inventory::furnace_smelt::FurnaceSmeltEvent::new(
                        world.clone(),
                        self.position,
                        ingredient.clone(),
                        result.clone(),
                        recipe.recipe_id.to_string(),
                    )
                }) {
                    if event.cancelled {
                        return;
                    }
                    result = event.result;
                }
                self.craft_recipe(recipe, ingredient, result);
            }

            /// Vanilla `AbstractFurnaceBlockEntity.setItem`: a different input item restarts cooking.
            fn on_stack_set(&self, slot: usize, is_same_item: bool, stack: &ItemStack) {
                if slot == 0 && !is_same_item {
                    if let Some(recipe) = pumpkin_data::recipes::get_cooking_recipe_with_ingredient(
                        stack.item,
                        $recipe_kind,
                    ) {
                        self.set_cooking_total_time(self.get_total_cook_time(recipe));
                    } else {
                        self.set_cooking_total_time(0);
                    }
                    self.set_cooking_time_spent(0);
                }
            }
        }
    };
}

#[macro_export]
macro_rules! impl_block_entity_for_cooking {
    ($struct_name:ty,$recipe_kind:expr) => {
        impl $crate::block::entities::BlockEntity for $struct_name {
            #[expect(clippy::too_many_lines)]
            fn tick(
                &self,
                world: &Arc<$crate::world::World>,
            ) {
                // Lithium `world.block_entity_ticking.sleeping.furnace`: unlit, no cooking
                // progress and no input or no fuel, the tick below would change nothing.
                if pumpkin_util::lith::BLOCK_ENTITY_SLEEPING.on() {
                    if self.sleep.keeps_sleeping(world, self.position) {
                        return;
                    }
                    if let Some(stamps) =
                        $crate::block::entities::OwnSleep::admission(world, self.position)
                        && !self.is_burning()
                        && self.get_cooking_time_spent() == 0
                        && self.items.try_read().is_ok_and(|items| {
                            items[0].is_empty() || items[1].is_empty()
                        })
                    {
                        self.sleep.fall_asleep(stamps);
                        return;
                    }
                } else {
                    self.sleep.wake();
                }
                let was_lit = self.is_burning();
                let mut is_dirty = false;
                if was_lit {
                    let _ = self.lit_time_remaining.fetch_update(
                        Ordering::Relaxed,
                        Ordering::Relaxed,
                        |time| time.checked_sub(1),
                    );
                }
                let mut is_lit = self.is_burning();

                let (top_item, bottom_item) = if let Ok(items_guard) = self.items.try_read() {
                    (items_guard[0].clone(), items_guard[1].clone())
                } else {
                    return;
                };

                let is_top_items_empty = top_item.is_empty();

                let furnace_recipe = pumpkin_data::recipes::get_cooking_recipe_with_ingredient(
                    top_item.item,
                    $recipe_kind,
                );

                let can_accept_output = self
                    .can_accept_recipe_output(furnace_recipe, self.get_max_count_per_stack());

                let bottom_items_is_empty = bottom_item.is_empty();
                if is_lit || !bottom_items_is_empty && !is_top_items_empty {
                    if !is_lit
                        && let Some(recipe) = furnace_recipe
                        && can_accept_output
                    {
                        let is_fast = matches!(
                            $recipe_kind,
                            CookingRecipeKind::Blasting | CookingRecipeKind::Smoking
                        );
                        let fuel_component = bottom_item
                            .get_data_component::<pumpkin_data::data_component_impl::CookingFuelImpl>();
                        let burn_ticks = fuel_component
                            .map_or(0, |fuel| fuel.get_burn_ticks(is_fast));
                        let event = world.plugin_event(|| {
                            $crate::plugin::api::events::inventory::furnace_burn::FurnaceBurnEvent::new(
                                world.clone(),
                                self.position,
                                bottom_item.clone(),
                                u32::from(burn_ticks),
                            )
                        });
                        // Paper leaves the whole tick.
                        if event.as_ref().is_some_and(|event| event.cancelled) {
                            return;
                        }
                        let (burn_ticks, burning, consume_fuel) =
                            event.map_or((burn_ticks, true, true), |event| {
                                (
                                    u16::try_from(event.burn_time).unwrap_or(u16::MAX),
                                    event.burning,
                                    event.consume_fuel,
                                )
                            });
                        self.set_lit_time_remaining(burn_ticks);
                        self.set_lit_total_time(burn_ticks);
                        self.set_speed_multiplier(
                            fuel_component.map_or(1.0, |fuel| fuel.get_speed_multiplier(is_fast)),
                        );

                        // The new fuel keeps the share of the work that is already done.
                        let time_spent = self.get_cooking_time_spent();
                        let total_time = self.get_cooking_total_time();
                        if time_spent < total_time {
                            let completion_ratio = f32::from(time_spent) / f32::from(total_time);
                            let total_time = self.get_total_cook_time(recipe);
                            self.set_cooking_total_time(total_time);
                            self.set_cooking_time_spent(
                                (completion_ratio * f32::from(total_time)).ceil() as u16,
                            );
                        }

                        if burn_ticks > 0 && burning {
                            is_lit = true;
                            is_dirty = true;
                            if consume_fuel {
                                self.consume_fuel(world, &bottom_item);
                            }
                        }
                    }

                    if is_lit
                        && let Some(recipe) = furnace_recipe
                        && can_accept_output
                    {
                        let mut start_cancelled = false;
                        if self.get_cooking_time_spent() == 0 {
                            let mut total_time = self.get_total_cook_time(recipe);
                            if let Some(event) = world.plugin_event(|| {
                                $crate::plugin::api::events::inventory::furnace_start_smelt::FurnaceStartSmeltEvent::new(
                                    world.clone(),
                                    self.position,
                                    top_item.clone(),
                                    recipe.recipe_id.to_string(),
                                    u32::from(total_time),
                                )
                            }) {
                                start_cancelled = event.cancelled;
                                total_time = u16::try_from(event.cooking_time).unwrap_or(u16::MAX);
                            }
                            self.set_cooking_total_time(total_time);
                        }
                        if !start_cancelled {
                            self.cooking_time_spent.fetch_add(1, Ordering::Relaxed);

                            if self.get_cooking_time_spent() >= self.get_cooking_total_time() {
                                self.set_cooking_time_spent(0);
                                self.set_cooking_total_time(self.get_total_cook_time(recipe));
                                self.smelt(world, recipe, &top_item);
                                is_dirty = true;
                            }
                        }
                    } else {
                        self.set_cooking_time_spent(0);
                    }
                } else if self.get_cooking_time_spent() > 0 {
                    let _ = self.cooking_time_spent.try_update(
                        Ordering::Acquire,
                        Ordering::Acquire,
                        |v| {
                            Some(
                                v.saturating_sub(2)
                                    .min(self.cooking_total_time.load(Ordering::Acquire)),
                            )
                        },
                    );
                }

                if was_lit != is_lit {
                    is_dirty = true;
                    let (furnace_block, furnace_block_state) =
                        world.get_block_and_state(&self.position);
                    if $crate::block::entities::furnace_like_block_entity::is_cooking_block(
                        furnace_block.id,
                    ) {
                        let mut props =
                            pumpkin_data::block_properties::FurnaceLikeProperties::from_state_id(
                                furnace_block_state.id,
                            );

                        props.lit = is_lit;
                        world.set_block_state(
                            &self.position,
                            props.to_state_id(furnace_block),
                            $crate::world::BlockFlags::NOTIFY_ALL,
                        );
                    }
                }

                if is_dirty {
                    self.mark_dirty();
                }
            }

            fn load_from(&self, read: &dyn $crate::block::entities::BlockEntity) -> bool {
                let Some(read) = read.as_any().downcast_ref::<Self>() else {
                    return false;
                };
                $crate::block::entities::load_slots(&self.items, &read.items);
                $crate::block::entities::load_value(&self.recipes_used, &read.recipes_used);
                self.metadata.load_from(&read.metadata);
                $crate::block::entities::load_atomic!(
                    self,
                    read,
                    cooking_time_spent,
                    cooking_total_time,
                    lit_time_remaining,
                    lit_total_time,
                    speed_multiplier_bits
                );
                true
            }

            fn resource_location(&self) -> &'static str {
                Self::ID
            }

            fn get_position(&self) -> BlockPos {
                self.position
            }

            fn from_nbt(nbt: &pumpkin_nbt::compound::NbtCompound, position: BlockPos) -> Self
            where
                Self: Sized,
            {
                // Ints since 26.3, shorts in older worlds.
                let read_ticks = |key: &str| {
                    let ticks = nbt.get_numeric_int(key).unwrap_or(0).max(0);
                    u16::try_from(ticks).unwrap_or(u16::MAX)
                };
                let cooking_total_time = AtomicU16::new(read_ticks("cooking_total_time"));
                let cooking_time_spent = AtomicU16::new(read_ticks("cooking_time_spent"));
                let lit_total_time = AtomicU16::new(read_ticks("lit_total_time"));
                let lit_time_remaining = AtomicU16::new(read_ticks("lit_time_remaining"));
                let speed_multiplier = nbt
                    .get_numeric_float("Paper.CookSpeedMultiplier")
                    .or_else(|| nbt.get_numeric_float("speed_multiplier"))
                    .unwrap_or(1.0);
                // Load RecipesUsed from NBT (vanilla format: map of recipe ID -> craft count)
                let mut recipes_used_map = HashMap::new();
                if let Some(recipes_compound) = nbt.get_compound("RecipesUsed") {
                    for (recipe_id, tag) in &recipes_compound.child_tags {
                        if let pumpkin_nbt::tag::NbtTag::Int(count) = tag {
                            recipes_used_map.insert(recipe_id.to_string(), *count as u32);
                        }
                    }
                }

                let mut furnace = Self {
                    position,
                    dirty: AtomicBool::new(false),
                    comparator_dirty: AtomicBool::new(false),
                    items: std::sync::RwLock::new(from_fn(|_| ItemStack::EMPTY.clone())),
                    cooking_total_time,
                    cooking_time_spent,
                    lit_total_time,
                    lit_time_remaining,
                    speed_multiplier_bits: AtomicU32::new(speed_multiplier.to_bits()),
                    recipes_used: std::sync::Mutex::new(recipes_used_map),
                    metadata: $crate::block::entities::ContainerMetadata::from_nbt(nbt),
                    sleep: $crate::block::entities::OwnSleep::default(),
                };
                pumpkin_inventory::sync_read_items_from_nbt(nbt, furnace.items.get_mut().unwrap_or_else(std::sync::PoisonError::into_inner));

                furnace
            }

            fn write_nbt(&self, nbt: &mut pumpkin_nbt::compound::NbtCompound) {
                nbt.put_int("cooking_total_time", i32::from(self.get_cooking_total_time()));
                nbt.put_int("cooking_time_spent", i32::from(self.get_cooking_time_spent()));
                nbt.put_int("lit_total_time", i32::from(self.get_lit_total_time()));
                nbt.put_int("lit_time_remaining", i32::from(self.get_lit_time_remaining()));
                nbt.put_double(
                    "Paper.CookSpeedMultiplier",
                    f64::from(self.get_speed_multiplier()),
                );

                // Save RecipesUsed in vanilla format (map of recipe ID -> craft count)
                {
                    let recipes = self
                        .recipes_used
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if !recipes.is_empty() {
                        let mut recipes_compound = pumpkin_nbt::compound::NbtCompound::new();
                        for (recipe_id, count) in recipes.iter() {
                            recipes_compound.put(
                                recipe_id.as_str(),
                                pumpkin_nbt::tag::NbtTag::Int(*count as i32),
                            );
                        }
                        nbt.put(
                            "RecipesUsed",
                            pumpkin_nbt::tag::NbtTag::Compound(recipes_compound),
                        );
                    }
                }

                self.write_inventory_nbt(nbt, true);
                self.metadata.write_nbt(nbt);
            }

            fn apply_item_components(&self, stack: &ItemStack) {
                self.metadata.apply_item_components(stack);
                let mut items = self
                    .items
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                $crate::block::entities::apply_container_items_to_slice(stack, &mut *items);
            }

            fn collect_item_components(&self, stack: &mut ItemStack) {
                self.metadata.collect_name_only(stack);
            }

            fn collect_pick_item_components(&self, stack: &mut ItemStack) {
                self.metadata.collect_item_components(stack);
                let items = self
                    .items
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                $crate::block::entities::collect_container_items_from_slice(&*items, stack);
            }

            fn get_lock(&self) -> Option<pumpkin_data::data_component_impl::LockImpl> {
                self.metadata.get_lock()
            }

            fn get_custom_name(&self) -> Option<pumpkin_util::text::TextComponent> {
                self.metadata.get_custom_name()
            }

            fn get_inventory(
                self: Arc<Self>,
            ) -> Option<Arc<dyn pumpkin_inventory::Inventory>> {
                Some(self)
            }

            /// Vanilla `AbstractFurnaceBlockEntity.preRemoveSideEffects`
            fn on_block_replaced(
                self: Arc<Self>,
                world: &Arc<$crate::world::World>,
                position: &BlockPos,
            ) {
                let recipes = self.extract_experience_from_recipes();
                let experience: i32 = recipes.iter().map(|(_, experience)| experience).sum();
                let inventory: Arc<dyn pumpkin_inventory::Inventory> = self;
                world.scatter_inventory(position, &inventory);
                $crate::entity::experience_orb::ExperienceOrbEntity::spawn(
                    world,
                    position.to_centered_f64(),
                    experience as u32,
                );
            }

            fn is_comparator_dirty(&self) -> bool {
                self.comparator_dirty.load(Ordering::Relaxed)
            }

            fn clear_comparator_dirty(&self) {
                self.comparator_dirty.store(false, Ordering::Relaxed);
            }


            fn is_dirty(&self) -> bool {
                self.dirty.load(Ordering::Relaxed)
            }

            fn bedrock_block_actor_data(&self, _state_id: pumpkin_data::BlockStateId) -> Option<pumpkin_nbt::compound::NbtCompound> {
                let bedrock_id = match $recipe_kind {
                    pumpkin_data::recipes::CookingRecipeKind::Smelting => "Furnace",
                    pumpkin_data::recipes::CookingRecipeKind::Blasting => "BlastFurnace",
                    pumpkin_data::recipes::CookingRecipeKind::Smoking => "Smoker",
                    _ => "Furnace",
                };
                Some($crate::block::entities::furnace_like_block_entity::build_furnace_actor(
                    bedrock_id,
                    self.position,
                    self.get_cooking_time_spent(),
                    self.get_lit_time_remaining(),
                    self.get_lit_total_time(),
                    0,
                    None,
                ))
            }

            fn as_any(&self) -> &dyn std::any::Any {
                self
            }

            fn to_property_delegate(
                self: Arc<Self>,
            ) -> Option<Arc<dyn $crate::block::entities::PropertyDelegate>> {
                Some(self as Arc<dyn $crate::block::entities::PropertyDelegate>)
            }

            fn to_experience_container(
                self: Arc<Self>,
            ) -> Option<
                Arc<dyn $crate::block::entities::furnace_like_block_entity::ExperienceContainer>,
            > {
                Some(
                    self as Arc<
                        dyn $crate::block::entities::furnace_like_block_entity::ExperienceContainer,
                    >,
                )
            }
        }
    };
}

/// Builds the Bedrock block-actor NBT for cooking appliances (Furnace, Smoker, `BlastFurnace`).
#[must_use]
pub fn build_furnace_actor(
    id: &'static str,
    position: pumpkin_util::math::position::BlockPos,
    cook_time: u16,
    lit_remaining: u16,
    lit_total: u16,
    stored_xp: i32,
    custom_name: Option<&str>,
) -> pumpkin_nbt::compound::NbtCompound {
    super::bedrock::BedrockBlockActorBuilder::new(id, position)
        .custom_name(custom_name)
        .put_short("BurnTime", lit_remaining as i16)
        .put_short("BurnDuration", lit_total as i16)
        .put_short("CookTime", cook_time as i16)
        .put_short("StoredXPInt", stored_xp.clamp(0, i16::MAX as i32) as i16)
        .finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::block::entities::furnace::FurnaceBlockEntity;
    use pumpkin_data::{
        item::Item,
        recipes::{CookingRecipeKind, get_cooking_recipe_with_ingredient},
    };
    use pumpkin_nbt::compound::NbtCompound;
    use pumpkin_util::math::position::BlockPos;

    /// A fraction is the chance of one more point, so single iron ingots (0.7) are not worthless.
    #[test]
    fn fractional_experience_is_a_chance() {
        let furnace = FurnaceBlockEntity::new(BlockPos::ZERO);
        let recipe =
            get_cooking_recipe_with_ingredient(&Item::RAW_IRON, CookingRecipeKind::Smelting)
                .expect("raw iron can be smelted");
        let total: i32 = (0..200)
            .map(|_| {
                furnace.add_recipe_used(recipe);
                furnace
                    .extract_experience_from_recipes()
                    .iter()
                    .map(|(_, experience)| experience)
                    .sum::<i32>()
            })
            .sum();
        assert!(
            (100..=180).contains(&total),
            "{total} points for 200 ingots"
        );
        assert!(furnace.extract_experience_from_recipes().is_empty());
    }

    /// Vanilla 26.3 saves ints, older worlds hold shorts.
    #[test]
    fn burn_time_of_a_vanilla_furnace_is_read() {
        let mut nbt = NbtCompound::new();
        nbt.put_int("lit_time_remaining", 1600);
        nbt.put_short("cooking_time_spent", 20);
        let furnace = FurnaceBlockEntity::from_nbt(&nbt, BlockPos::ZERO);
        assert_eq!(furnace.get_lit_time_remaining(), 1600);
        assert_eq!(furnace.get_cooking_time_spent(), 20);

        let mut saved = NbtCompound::new();
        furnace.write_nbt(&mut saved);
        assert_eq!(saved.get_int("lit_time_remaining"), Some(1600));
    }

    #[test]
    fn furnace_actor_builder() {
        let pos = BlockPos::new(10, 60, 20);
        let nbt = build_furnace_actor("Smoker", pos, 150, 40, 200, 5, Some("Custom Smoker"));
        assert_eq!(nbt.get_string("id"), Some("Smoker"));
        assert_eq!(nbt.get_string("CustomName"), Some("Custom Smoker"));
        assert_eq!(nbt.get_short("CookTime"), Some(150));
        assert_eq!(nbt.get_short("BurnTime"), Some(40));
        assert_eq!(nbt.get_short("BurnDuration"), Some(200));
        assert_eq!(nbt.get_short("StoredXPInt"), Some(5));
        assert_eq!(nbt.get_bool("isMovable"), Some(true));
    }
}
