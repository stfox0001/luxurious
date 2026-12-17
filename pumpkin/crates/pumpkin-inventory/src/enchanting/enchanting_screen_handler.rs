use std::any::Any;
use std::sync::Arc;

use crate::inventory::Inventory;
use pumpkin_data::Enchantment;
use pumpkin_data::data_component_impl::{EnchantableImpl, StoredEnchantmentsImpl};
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::screen::WindowType;
use pumpkin_data::sound::Sound;
use pumpkin_data::statistic::{CustomStatistic, StatisticCategory};
use pumpkin_data::tag::{Enchantment as EnchantmentTag, Taggable};
use pumpkin_util::random::{RandomImpl, legacy_rand::LegacyRand};

use crate::{
    player::player_inventory::PlayerInventory,
    screen_handler::{InventoryPlayer, ScreenHandler, ScreenHandlerBehaviour, offer_or_drop_stack},
    slot::{NormalSlot, Slot},
    window_property::{EnchantmentTable, WindowProperty},
};

/// The slot for the item, which holds only one.
struct EnchantSlot(NormalSlot);

impl Slot for EnchantSlot {
    fn get_inventory(&self) -> Arc<dyn Inventory> {
        self.0.get_inventory()
    }

    fn get_index(&self) -> usize {
        self.0.get_index()
    }

    fn set_id(&self, id: usize) {
        self.0.set_id(id);
    }

    fn mark_dirty(&self) {
        self.0.mark_dirty();
    }

    fn get_max_item_count(&self) -> u8 {
        1
    }
}

struct LapisSlot(NormalSlot);

fn is_lapis(stack: &ItemStack) -> bool {
    stack.item == &Item::LAPIS_LAZULI
}

impl LapisSlot {
    fn new(inventory: Arc<dyn Inventory>) -> Self {
        Self(NormalSlot::new(inventory, 1))
    }
}

impl Slot for LapisSlot {
    fn get_inventory(&self) -> Arc<dyn Inventory> {
        self.0.get_inventory()
    }

    fn get_index(&self) -> usize {
        self.0.get_index()
    }

    fn set_id(&self, id: usize) {
        self.0.set_id(id);
    }

    fn can_insert(&self, stack: &ItemStack) -> bool {
        is_lapis(stack)
    }

    fn mark_dirty(&self) {
        self.0.mark_dirty();
    }
}

/// What the table rolled for an item, until plugins have seen it.
#[derive(Clone)]
pub struct EnchantingOffers {
    pub item: ItemStack,
    pub costs: [i32; 3],
    pub enchantment_id: [i32; 3],
    pub enchantment_level: [i32; 3],
    /// The table shows none of the offers.
    pub refused: bool,
}

/// What a click on an offer is about to do.
pub struct PendingEnchantment {
    pub option: i32,
    /// The item in the table, and what plugins made of it.
    pub item: ItemStack,
    pub new_item: ItemStack,
    pub level_cost: i32,
    pub enchantments: Vec<(&'static Enchantment, i32)>,
    pub hint: (&'static Enchantment, i32),
}

pub struct EnchantingTableScreenHandler {
    pub inventory: Arc<dyn Inventory>,
    behaviour: ScreenHandlerBehaviour,
    pub level_requirements: [i32; 3],
    pub enchantment_id: [i32; 3],
    pub enchantment_level: [i32; 3],
    pub enchantment_seed: i32,
    pub bookshelf_count: i32,
    pub new_offers: Option<EnchantingOffers>,
}

impl EnchantingTableScreenHandler {
    pub fn new(
        sync_id: u8,
        player_inventory: &Arc<PlayerInventory>,
        inventory: &Arc<dyn Inventory>,
        enchantment_seed: i32,
        bookshelf_count: i32,
    ) -> Self {
        let mut handler = Self {
            inventory: inventory.clone(),
            behaviour: ScreenHandlerBehaviour::new(sync_id, Some(WindowType::Enchantment)),
            level_requirements: [0; 3],
            enchantment_id: [-1; 3],
            enchantment_level: [-1; 3],
            enchantment_seed,
            bookshelf_count,
            new_offers: None,
        };

        // Enchanting slots: 0 is item, 1 is lapis
        handler.add_slot(Arc::new(EnchantSlot(NormalSlot::new(inventory.clone(), 0))));
        handler.add_slot(Arc::new(LapisSlot::new(inventory.clone())));

        let player_inventory: Arc<dyn Inventory> = player_inventory.clone();
        handler.add_player_slots(&player_inventory);

        handler
    }

    pub fn update_enchantments(&mut self) {
        let item = self.inventory.get_stack(0);

        self.level_requirements = [0; 3];
        self.enchantment_id = [-1; 3];
        self.enchantment_level = [-1; 3];
        self.new_offers = None;
        if !item.is_empty() {
            let enchantability = item
                .get_data_component::<EnchantableImpl>()
                .map_or(0, |e| e.value);
            if enchantability > 0 {
                self.roll_offers(&item);
            }
            let offers = EnchantingOffers {
                refused: enchantability <= 0 || item.has_enchantments(),
                item,
                costs: self.level_requirements,
                enchantment_id: self.enchantment_id,
                enchantment_level: self.enchantment_level,
            };
            self.show_offers(&offers);
            self.new_offers = Some(offers);
        }
        self.send_property_updates();
    }

    pub const fn show_offers(&mut self, offers: &EnchantingOffers) {
        if offers.refused {
            self.level_requirements = [0; 3];
            self.enchantment_id = [-1; 3];
            self.enchantment_level = [-1; 3];
        } else {
            self.level_requirements = offers.costs;
            self.enchantment_id = offers.enchantment_id;
            self.enchantment_level = offers.enchantment_level;
        }
    }

    /// The first half of vanilla `EnchantmentMenu.clickMenuButton`.
    pub fn start_enchanting(
        &self,
        player: &dyn InventoryPlayer,
        id: i32,
    ) -> Option<PendingEnchantment> {
        if !(0..3).contains(&id) {
            return None;
        }

        let level_cost = self.level_requirements[id as usize];
        if level_cost <= 0
            || (player.experience_level() < level_cost.max(id + 1) && !player.is_creative())
        {
            return None;
        }

        let lapis_stack = self.inventory.get_stack(1);
        if !player.is_creative()
            && (lapis_stack.is_empty()
                || !is_lapis(&lapis_stack)
                || lapis_stack.item_count < (id + 1) as u8)
        {
            return None;
        }

        let item = self.inventory.get_stack(0);
        if item.is_empty() {
            return None;
        }

        let mut random = self.create_enchantment_random(id as usize);
        let enchantments = Self::get_enchantment_list(&mut random, &item, level_cost);
        let hint = u8::try_from(self.enchantment_id[id as usize])
            .ok()
            .and_then(Enchantment::from_id)?;
        Some(PendingEnchantment {
            option: id,
            new_item: item.clone(),
            item,
            level_cost,
            enchantments,
            hint: (hint, self.enchantment_level[id as usize]),
        })
    }

    /// The second half, with what plugins changed.
    pub fn finish_enchanting(
        &mut self,
        player: &dyn InventoryPlayer,
        pending: PendingEnchantment,
    ) -> bool {
        let id = pending.option;
        let enchantments = pending.enchantments;
        let mut item_stack = pending.new_item;
        let mut lapis_stack = self.inventory.get_stack(1);
        if (pending.level_cost > player.experience_level() && !player.is_creative())
            || enchantments.is_empty()
            || !self.inventory.get_stack(0).are_equal(&pending.item)
            || (!player.is_creative() && lapis_stack.item_count < (id + 1) as u8)
        {
            return true;
        }

        if !player.is_creative() {
            player.add_experience_levels(-(id + 1));
            lapis_stack.decrement((id + 1) as u8);
            self.inventory.set_stack(1, lapis_stack);
        }

        if item_stack.item == &Item::BOOK {
            item_stack = item_stack.transmute_copy(&Item::ENCHANTED_BOOK, item_stack.item_count);
            if let Some(stored) = item_stack.get_data_component_mut::<StoredEnchantmentsImpl>() {
                stored.enchantment.to_mut().extend(enchantments);
            }
        } else {
            for (enchant, level) in enchantments {
                item_stack.add_enchantment(enchant, level as u16);
            }
        }
        self.inventory.set_stack(0, item_stack);

        // Update seed
        player.set_enchantment_seed(rand::random());
        self.enchantment_seed = player.enchantment_seed();

        self.update_enchantments();
        self.send_content_updates();

        // Vanilla plays the table use sound at a random pitch in [0.9, 1.0)
        let pitch = rand::random::<f32>().mul_add(0.1, 0.9);
        player.play_block_sound(Sound::BlockEnchantmentTableUse, pitch);

        player.increment_stat(
            StatisticCategory::Custom,
            CustomStatistic::EnchantItem as i32,
            1,
        );

        player.on_enchanted_item(id + 1);

        true
    }

    fn roll_offers(&mut self, item: &ItemStack) {
        let mut random = LegacyRand::from_seed(self.enchantment_seed as u64);
        for i in 0..3 {
            self.level_requirements[i] =
                Self::calculate_level_requirement(&mut random, i, self.bookshelf_count);
        }
        for i in 0..3 {
            if self.level_requirements[i] <= 0 {
                continue;
            }
            let mut random = self.create_enchantment_random(i);
            let enchantments =
                Self::get_enchantment_list(&mut random, item, self.level_requirements[i]);
            if !enchantments.is_empty() {
                let clue_index = random.next_bounded_i32(enchantments.len() as i32) as usize;
                let clue = enchantments[clue_index];
                self.enchantment_id[i] = clue.0.id as i32;
                self.enchantment_level[i] = clue.1;
            }
        }
    }

    /// Vanilla `EnchantmentHelper.getEnchantmentCost`, where zero means no offer.
    fn calculate_level_requirement(
        random: &mut LegacyRand,
        slot: usize,
        bookshelf_count: i32,
    ) -> i32 {
        let b = bookshelf_count;
        let level = random.next_bounded_i32(8) + 1 + (b >> 1) + random.next_bounded_i32(b + 1);

        let cost = match slot {
            0 => (level / 3).max(1),
            1 => level * 2 / 3 + 1,
            _ => level.max(b * 2),
        };
        // `EnchantmentMenu.slotsChanged` drops an offer below the levels its button takes.
        if cost > slot as i32 { cost } else { 0 }
    }

    const fn create_enchantment_random(&self, slot: usize) -> LegacyRand {
        LegacyRand::from_seed(self.enchantment_seed.wrapping_add(slot as i32) as u64)
    }

    fn get_enchantment_list(
        random: &mut LegacyRand,
        item: &ItemStack,
        level: i32,
    ) -> Vec<(&'static Enchantment, i32)> {
        let enchantability = item
            .get_data_component::<EnchantableImpl>()
            .map_or(0, |e| e.value);
        let mut enchant_level = level
            + 1
            + random.next_bounded_i32(enchantability / 4 + 1)
            + random.next_bounded_i32(enchantability / 4 + 1);
        let bonus = (random.next_f32() + random.next_f32() - 1.0) * 0.15;
        enchant_level = (enchant_level as f32 * (1.0 + bonus)).round() as i32;
        enchant_level = enchant_level.max(1);

        let is_book = item.item == &Item::BOOK;
        let mut available = Vec::new();
        for enchant in Enchantment::all() {
            if enchant.has_tag(&EnchantmentTag::MINECRAFT_IN_ENCHANTING_TABLE)
                && (is_book || enchant.is_primary_item(item.item))
            {
                for l in (1..=enchant.max_level).rev() {
                    if enchant_level >= enchant.min_cost.calculate(l)
                        && enchant_level <= enchant.max_cost.calculate(l)
                    {
                        available.push((*enchant, l));
                        break;
                    }
                }
            }
        }

        if available.is_empty() {
            return Vec::new();
        }

        let total_weight: i32 = available.iter().map(|(e, _)| e.weight).sum();
        if total_weight <= 0 {
            return Vec::new();
        }

        let mut weight = random.next_bounded_i32(total_weight);
        let mut selected = None;
        for (e, l) in &available {
            weight -= e.weight;
            if weight < 0 {
                selected = Some((*e, *l));
                break;
            }
        }

        let mut result = Vec::new();
        if let Some(s) = selected {
            result.push(s);

            // Add more?
            let mut current_level = enchant_level;
            while random.next_bounded_i32(50) <= current_level {
                available.retain(|(e, _)| {
                    for (se, _) in &result {
                        if !e.are_compatible(se) {
                            return false;
                        }
                    }
                    true
                });

                if available.is_empty() {
                    break;
                }

                let total_weight: i32 = available.iter().map(|(e, _)| e.weight).sum();
                let mut weight = random.next_bounded_i32(total_weight);
                for (e, l) in &available {
                    weight -= e.weight;
                    if weight < 0 {
                        result.push((*e, *l));
                        break;
                    }
                }
                current_level /= 2;
            }
        }

        // `EnchantmentMenu.getEnchantmentList` takes one back from a book.
        if is_book && result.len() > 1 {
            result.remove(random.next_bounded_i32(result.len() as i32) as usize);
        }

        result
    }

    pub fn send_property_updates(&self) {
        if let Some(sync_handler) = self.behaviour.sync_handler.as_ref() {
            for i in 0..3 {
                let (id, val) = WindowProperty::new(
                    EnchantmentTable::LevelRequirement { slot: i as u8 },
                    self.level_requirements[i] as i16,
                )
                .into_tuple();
                sync_handler.update_property(&self.behaviour, id as i32, val as i32);

                let (id, val) = WindowProperty::new(
                    EnchantmentTable::EnchantmentId { slot: i as u8 },
                    self.enchantment_id[i] as i16,
                )
                .into_tuple();
                sync_handler.update_property(&self.behaviour, id as i32, val as i32);

                let (id, val) = WindowProperty::new(
                    EnchantmentTable::EnchantmentLevel { slot: i as u8 },
                    self.enchantment_level[i] as i16,
                )
                .into_tuple();
                sync_handler.update_property(&self.behaviour, id as i32, val as i32);
            }

            let (id, val) = WindowProperty::new(
                EnchantmentTable::EnchantmentSeed,
                (self.enchantment_seed & 0xFFFF) as i16,
            )
            .into_tuple();
            sync_handler.update_property(&self.behaviour, id as i32, val as i32);
        }
    }
}

impl ScreenHandler for EnchantingTableScreenHandler {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn get_behaviour(&self) -> &ScreenHandlerBehaviour {
        &self.behaviour
    }

    fn get_behaviour_mut(&mut self) -> &mut ScreenHandlerBehaviour {
        &mut self.behaviour
    }

    fn on_closed(&mut self, player: &dyn InventoryPlayer) {
        self.default_on_closed(player);
        self.inventory.on_close();
        // Return items to player
        for i in 0..2 {
            let stack = self.inventory.remove_stack(i);
            if !stack.is_empty() {
                offer_or_drop_stack(player, stack);
            }
        }
    }

    fn on_button_click(&mut self, player: &dyn InventoryPlayer, id: i32) -> bool {
        self.start_enchanting(player, id)
            .is_some_and(|pending| self.finish_enchanting(player, pending))
    }

    fn quick_move(&mut self, _player: &dyn InventoryPlayer, slot_index: i32) -> ItemStack {
        let mut stack_left = ItemStack::EMPTY.clone();
        let slot = self.get_behaviour().slots[slot_index as usize].clone();

        if slot.has_stack() {
            let mut slot_stack = slot.get_stack();
            stack_left = slot_stack.clone();

            if slot_index < 2 {
                // From enchanting to player
                if !self.insert_item(
                    &mut slot_stack,
                    2,
                    self.get_behaviour().slots.len() as i32,
                    true,
                ) {
                    return ItemStack::EMPTY.clone();
                }
            } else {
                // From player to enchanting
                // Lapis check
                if slot_stack.item == &Item::LAPIS_LAZULI {
                    if !self.insert_item(&mut slot_stack, 1, 2, false) {
                        return ItemStack::EMPTY.clone();
                    }
                } else if !self.insert_item(&mut slot_stack, 0, 1, false) {
                    return ItemStack::EMPTY.clone();
                }
            }

            if slot_stack.is_empty() {
                slot.set_stack(ItemStack::EMPTY.clone());
            } else {
                slot.set_stack(slot_stack);
            }

            // CRITICAL FIX: Ensure the client is notified when shift-clicking items into the slots
            self.update_enchantments();
        }

        stack_left
    }

    fn on_slot_click(
        &mut self,
        slot_index: i32,
        button: i32,
        action_type: pumpkin_protocol::java::server::play::SlotActionType,
        player: &dyn InventoryPlayer,
    ) {
        self.internal_on_slot_click(slot_index, button, action_type, player);
        if slot_index == 0 || slot_index == 1 {
            self.update_enchantments();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lapis_slot_only_accepts_lapis_lazuli() {
        assert!(is_lapis(&ItemStack::new(1, &Item::LAPIS_LAZULI)));
        assert!(!is_lapis(&ItemStack::new(1, &Item::DIRT)));
    }

    #[test]
    fn level_requirements_match_vanilla() {
        for (seed, bookshelf_count, expected) in [
            (1, 0, [2, 3, 0]),
            (5, 0, [2, 0, 4]),
            (0, 15, [8, 13, 30]),
            (12345, 15, [6, 20, 30]),
        ] {
            let mut random = LegacyRand::from_seed(seed);
            let costs = [0, 1, 2].map(|slot| {
                EnchantingTableScreenHandler::calculate_level_requirement(
                    &mut random,
                    slot,
                    bookshelf_count,
                )
            });
            assert_eq!(
                costs, expected,
                "seed {seed}, {bookshelf_count} bookshelves"
            );
        }
    }
}
