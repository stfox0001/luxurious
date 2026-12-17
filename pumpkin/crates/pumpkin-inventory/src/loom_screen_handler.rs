use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, AtomicI64, AtomicU8, Ordering};

use crate::player::player_inventory::PlayerInventory;
use crate::screen_handler::{
    InventoryPlayer, ScreenHandler, ScreenHandlerBehaviour, ScreenProperty,
};
use crate::slot::Slot;

use crate::inventory::Inventory;
use crate::inventory::SimpleInventory;
use crate::window_property::PropertyDelegate;
use pumpkin_data::data_component_impl::{
    BannerPatternLayer, BannerPatternsImpl, DyeImpl, ProvidesBannerPatternsImpl,
};
use pumpkin_data::dye_color::DyeColor;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::screen::WindowType;
use pumpkin_data::sound::Sound;
use pumpkin_data::tag::{self, BannerPattern, RegistryKey, Taggable, get_tag_values};
use pumpkin_protocol::java::server::play::SlotActionType;

pub const NO_ITEM_REQUIRED_PATTERNS: &[&str] = BannerPattern::MINECRAFT_NO_ITEM_REQUIRED.0;

#[must_use]
pub fn is_banner_item(item: &Item) -> bool {
    item.registry_key.ends_with("_banner")
}

#[must_use]
pub fn is_dye_item(stack: &ItemStack) -> bool {
    stack.item.has_tag(&tag::Item::MINECRAFT_LOOM_DYES)
        && stack.get_data_component::<DyeImpl>().is_some()
}

#[must_use]
pub fn is_pattern_item(stack: &ItemStack) -> bool {
    stack.item.has_tag(&tag::Item::MINECRAFT_LOOM_PATTERNS)
        && stack
            .get_data_component::<ProvidesBannerPatternsImpl>()
            .is_some()
}

#[must_use]
pub fn get_dye_color(stack: &ItemStack) -> Option<DyeColor> {
    stack.get_data_component::<DyeImpl>().map(|d| d.color)
}

#[must_use]
pub fn get_selectable_patterns(pattern_stack: &ItemStack) -> Vec<String> {
    if pattern_stack.is_empty() {
        return BannerPattern::MINECRAFT_NO_ITEM_REQUIRED
            .0
            .iter()
            .map(|s| {
                if s.contains(':') {
                    (*s).to_string()
                } else {
                    format!("minecraft:{s}")
                }
            })
            .collect();
    }

    let Some(provides) = pattern_stack.get_data_component::<ProvidesBannerPatternsImpl>() else {
        return Vec::new();
    };
    let tag_name = provides.key.strip_prefix('#').unwrap_or(&provides.key);
    get_tag_values(RegistryKey::BannerPattern, tag_name).map_or_else(Vec::new, |values| {
        values
            .iter()
            .map(|s| {
                if s.contains(':') {
                    (*s).to_string()
                } else {
                    format!("minecraft:{s}")
                }
            })
            .collect()
    })
}

pub struct LoomPropertyDelegate(Arc<AtomicI32>);

impl PropertyDelegate for LoomPropertyDelegate {
    fn get_property(&self, index: i32) -> i32 {
        if index == 0 {
            self.0.load(Ordering::Relaxed)
        } else {
            0
        }
    }

    fn set_property(&self, index: i32, value: i32) {
        if index == 0 {
            self.0.store(value, Ordering::Relaxed);
        }
    }

    fn get_properties_size(&self) -> i32 {
        1
    }
}

pub struct LoomScreenHandler {
    behaviour: ScreenHandlerBehaviour,
    pub input_inventory: Arc<SimpleInventory>,
    pub output_inventory: Arc<SimpleInventory>,
    pub selected_banner_pattern_index: Arc<AtomicI32>,
    pub selectable_patterns: Vec<String>,
}

impl LoomScreenHandler {
    pub const PATTERN_NOT_SET: i32 = -1;

    pub fn new(sync_id: u8, player_inventory: &Arc<PlayerInventory>) -> Self {
        let behaviour = ScreenHandlerBehaviour::new(sync_id, Some(WindowType::Loom));
        let input_inventory = Arc::new(SimpleInventory::new(3));
        let output_inventory = Arc::new(SimpleInventory::new(1));
        let selected_banner_pattern_index = Arc::new(AtomicI32::new(Self::PATTERN_NOT_SET));

        let property_delegate =
            Arc::new(LoomPropertyDelegate(selected_banner_pattern_index.clone()));

        let mut handler = Self {
            behaviour,
            input_inventory: input_inventory.clone(),
            output_inventory: output_inventory.clone(),
            selected_banner_pattern_index: selected_banner_pattern_index.clone(),
            selectable_patterns: Vec::new(),
        };

        handler.add_property(ScreenProperty::new(property_delegate, 0));

        handler.add_slot(Arc::new(LoomSlot::new(
            input_inventory.clone() as Arc<dyn Inventory>,
            0,
            LoomSlotType::Banner,
        )));
        handler.add_slot(Arc::new(LoomSlot::new(
            input_inventory.clone() as Arc<dyn Inventory>,
            1,
            LoomSlotType::Dye,
        )));
        handler.add_slot(Arc::new(LoomSlot::new(
            input_inventory.clone() as Arc<dyn Inventory>,
            2,
            LoomSlotType::Pattern,
        )));
        handler.add_slot(Arc::new(LoomResultSlot::new(
            output_inventory as Arc<dyn Inventory>,
            input_inventory as Arc<dyn Inventory>,
            selected_banner_pattern_index,
            0,
        )));

        let player_inventory: Arc<dyn Inventory> = player_inventory.clone();
        handler.add_player_slots(&player_inventory);

        handler
    }

    fn input_stacks(&self) -> [ItemStack; 3] {
        std::array::from_fn(|i| self.input_inventory.get_stack(i))
    }

    /// Vanilla's `LoomMenu.slotsChanged` runs only when the input container changes. A result a
    /// plugin put there (Paper's `PrepareResultEvent`) must stay until then.
    fn slots_changed_since(&mut self, before: &[ItemStack; 3]) {
        if self
            .input_stacks()
            .iter()
            .zip(before)
            .any(|(now, then)| !now.are_equal(then))
        {
            self.slots_changed();
        }
    }

    pub fn slots_changed(&mut self) {
        let banner_stack = self.input_inventory.get_stack(0);
        let dye_stack = self.input_inventory.get_stack(1);
        let pattern_stack = self.input_inventory.get_stack(2);

        if !banner_stack.is_empty() && !dye_stack.is_empty() {
            let selected_pattern = self.selected_banner_pattern_index.load(Ordering::Relaxed);
            let valid_pattern_index = selected_pattern >= 0
                && (selected_pattern as usize) < self.selectable_patterns.len();
            let previous_selectable_patterns = self.selectable_patterns.clone();
            self.selectable_patterns = get_selectable_patterns(&pattern_stack);

            let pattern_to_display = if self.selectable_patterns.len() == 1 {
                self.selected_banner_pattern_index
                    .store(0, Ordering::Relaxed);
                self.selectable_patterns.first().cloned()
            } else if !valid_pattern_index {
                self.selected_banner_pattern_index
                    .store(Self::PATTERN_NOT_SET, Ordering::Relaxed);
                None
            } else {
                let selected_value = &previous_selectable_patterns[selected_pattern as usize];
                if let Some(new_selected_index) = self
                    .selectable_patterns
                    .iter()
                    .position(|p| p == selected_value)
                {
                    self.selected_banner_pattern_index
                        .store(new_selected_index as i32, Ordering::Relaxed);
                    Some(selected_value.clone())
                } else {
                    self.selected_banner_pattern_index
                        .store(Self::PATTERN_NOT_SET, Ordering::Relaxed);
                    None
                }
            };

            if let Some(pattern) = pattern_to_display {
                let layers_count = banner_stack
                    .get_data_component::<BannerPatternsImpl>()
                    .map_or(0, |bp| bp.layers.len());
                let has_max_patterns = layers_count >= 6;
                if has_max_patterns {
                    self.selected_banner_pattern_index
                        .store(Self::PATTERN_NOT_SET, Ordering::Relaxed);
                    self.output_inventory.set_stack(0, ItemStack::EMPTY.clone());
                } else {
                    self.setup_result_slot(&pattern);
                }
            } else {
                self.output_inventory.set_stack(0, ItemStack::EMPTY.clone());
            }
        } else {
            self.output_inventory.set_stack(0, ItemStack::EMPTY.clone());
            self.selectable_patterns = Vec::new();
            self.selected_banner_pattern_index
                .store(Self::PATTERN_NOT_SET, Ordering::Relaxed);
        }
    }

    pub fn select_pattern(&mut self, pattern: &str) {
        let clean_pattern = pattern.strip_prefix("minecraft:").unwrap_or(pattern);
        self.setup_result_slot(clean_pattern);
    }

    fn setup_result_slot(&self, pattern: &str) {
        let mut banner_stack = self.input_inventory.get_stack(0);
        let dye_stack = self.input_inventory.get_stack(1);

        let result = if !banner_stack.is_empty()
            && !dye_stack.is_empty()
            && let Some(pattern_color) = get_dye_color(&dye_stack)
        {
            banner_stack.item_count = 1;

            let mut existing_layers = banner_stack
                .get_data_component::<BannerPatternsImpl>()
                .cloned()
                .unwrap_or_default();
            existing_layers.layers.push(BannerPatternLayer {
                pattern: pattern.to_string(),
                color: pattern_color,
            });
            banner_stack.set_data_component(existing_layers);
            banner_stack
        } else {
            ItemStack::EMPTY.clone()
        };

        let current_result = self.output_inventory.get_stack(0);
        if !current_result.are_items_and_components_equal(&result) {
            self.output_inventory.set_stack(0, result);
        }
    }
}

impl ScreenHandler for LoomScreenHandler {
    fn get_behaviour(&self) -> &ScreenHandlerBehaviour {
        &self.behaviour
    }

    fn get_behaviour_mut(&mut self) -> &mut ScreenHandlerBehaviour {
        &mut self.behaviour
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn on_slot_click(
        &mut self,
        slot_index: i32,
        button: i32,
        action_type: SlotActionType,
        player: &dyn InventoryPlayer,
    ) {
        let before = self.input_stacks();
        self.internal_on_slot_click(slot_index, button, action_type, player);
        self.slots_changed_since(&before);
    }

    fn on_button_click(&mut self, _player: &dyn InventoryPlayer, button_id: i32) -> bool {
        if button_id >= 0 && (button_id as usize) < self.selectable_patterns.len() {
            self.selected_banner_pattern_index
                .store(button_id, Ordering::Relaxed);
            let pattern = self.selectable_patterns[button_id as usize].clone();
            self.setup_result_slot(&pattern);
            true
        } else {
            false
        }
    }

    fn quick_move(&mut self, player: &dyn InventoryPlayer, slot_index: i32) -> ItemStack {
        let Some(slot) = self.get_behaviour().slots.get(slot_index as usize).cloned() else {
            return ItemStack::EMPTY.clone();
        };
        if !slot.has_stack() {
            return ItemStack::EMPTY.clone();
        }

        let before = self.input_stacks();
        let mut stack = slot.get_cloned_stack();
        let clicked = stack.clone();
        match slot_index.cmp(&3) {
            std::cmp::Ordering::Equal => {
                if !self.insert_item(&mut stack, 4, 40, true) {
                    return ItemStack::EMPTY.clone();
                }
                slot.on_quick_move_crafted(stack.clone(), clicked.clone());
            }
            std::cmp::Ordering::Less => {
                if !self.insert_item(&mut stack, 4, 40, false) {
                    return ItemStack::EMPTY.clone();
                }
            }
            std::cmp::Ordering::Greater => {
                if is_banner_item(stack.item) {
                    if !self.insert_item(&mut stack, 0, 1, false) {
                        return ItemStack::EMPTY.clone();
                    }
                } else if is_dye_item(&stack) {
                    if !self.insert_item(&mut stack, 1, 2, false) {
                        return ItemStack::EMPTY.clone();
                    }
                } else if is_pattern_item(&stack) {
                    if !self.insert_item(&mut stack, 2, 3, false) {
                        return ItemStack::EMPTY.clone();
                    }
                } else if (4..31).contains(&slot_index) {
                    if !self.insert_item(&mut stack, 31, 40, false) {
                        return ItemStack::EMPTY.clone();
                    }
                } else if (31..40).contains(&slot_index)
                    && !self.insert_item(&mut stack, 4, 31, false)
                {
                    return ItemStack::EMPTY.clone();
                }
            }
        }

        slot.set_stack(if stack.is_empty() {
            ItemStack::EMPTY.clone()
        } else {
            stack.clone()
        });
        slot.mark_dirty();
        self.slots_changed_since(&before);

        if stack.item_count == clicked.item_count {
            return ItemStack::EMPTY.clone();
        }

        let before = self.input_stacks();
        slot.on_take_item(player, &stack);
        self.slots_changed_since(&before);
        clicked
    }

    fn on_closed(&mut self, player: &dyn InventoryPlayer) {
        self.default_on_closed(player);
        self.drop_inventory(player, self.input_inventory.clone());
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LoomSlotType {
    Banner,
    Dye,
    Pattern,
}

pub struct LoomSlot {
    inventory: Arc<dyn Inventory>,
    index: usize,
    id: AtomicU8,
    slot_type: LoomSlotType,
}

impl LoomSlot {
    pub fn new(inventory: Arc<dyn Inventory>, index: usize, slot_type: LoomSlotType) -> Self {
        Self {
            inventory,
            index,
            id: AtomicU8::new(0),
            slot_type,
        }
    }
}

impl Slot for LoomSlot {
    fn get_inventory(&self) -> Arc<dyn Inventory> {
        self.inventory.clone()
    }

    fn get_index(&self) -> usize {
        self.index
    }

    fn set_id(&self, id: usize) {
        self.id.store(id as u8, Ordering::Relaxed);
    }

    fn can_insert(&self, stack: &ItemStack) -> bool {
        match self.slot_type {
            LoomSlotType::Banner => is_banner_item(stack.item),
            LoomSlotType::Dye => is_dye_item(stack),
            LoomSlotType::Pattern => is_pattern_item(stack),
        }
    }

    fn get_stack(&self) -> ItemStack {
        self.inventory.get_stack(self.index)
    }

    fn get_cloned_stack(&self) -> ItemStack {
        self.inventory.get_stack(self.index)
    }

    fn has_stack(&self) -> bool {
        !self.inventory.get_stack(self.index).is_empty()
    }

    fn set_stack(&self, stack: ItemStack) {
        self.inventory.set_stack(self.index, stack);
    }

    fn set_stack_prev(&self, _stack: ItemStack, _previous_stack: ItemStack) {}

    fn mark_dirty(&self) {
        self.inventory.mark_dirty();
    }
}

pub struct LoomResultSlot {
    inventory: Arc<dyn Inventory>,
    input_inventory: Arc<dyn Inventory>,
    selected_pattern_index: Arc<AtomicI32>,
    last_sound_time: AtomicI64,
    index: usize,
    id: AtomicU8,
}

impl LoomResultSlot {
    pub fn new(
        inventory: Arc<dyn Inventory>,
        input_inventory: Arc<dyn Inventory>,
        selected_pattern_index: Arc<AtomicI32>,
        index: usize,
    ) -> Self {
        Self {
            inventory,
            input_inventory,
            selected_pattern_index,
            last_sound_time: AtomicI64::new(0),
            index,
            id: AtomicU8::new(0),
        }
    }
}

impl Slot for LoomResultSlot {
    fn get_inventory(&self) -> Arc<dyn Inventory> {
        self.inventory.clone()
    }

    fn get_index(&self) -> usize {
        self.index
    }

    fn set_id(&self, id: usize) {
        self.id.store(id as u8, Ordering::Relaxed);
    }

    fn can_insert(&self, _stack: &ItemStack) -> bool {
        false
    }

    fn on_take_item(&self, player: &dyn InventoryPlayer, _stack: &ItemStack) {
        self.input_inventory.remove_stack_specific(0, 1);
        self.input_inventory.remove_stack_specific(1, 1);
        if self.input_inventory.get_stack(0).is_empty()
            || self.input_inventory.get_stack(1).is_empty()
        {
            self.selected_pattern_index
                .store(LoomScreenHandler::PATTERN_NOT_SET, Ordering::Relaxed);
        }
        let game_time = player.game_time();
        if self.last_sound_time.swap(game_time, Ordering::Relaxed) != game_time {
            player.play_block_sound(Sound::UiLoomTakeResult, 1.0);
        }
        self.mark_dirty();
    }

    fn get_stack(&self) -> ItemStack {
        self.inventory.get_stack(self.index)
    }

    fn get_cloned_stack(&self) -> ItemStack {
        self.inventory.get_stack(self.index)
    }

    fn has_stack(&self) -> bool {
        !self.inventory.get_stack(self.index).is_empty()
    }

    fn set_stack(&self, stack: ItemStack) {
        self.inventory.set_stack(self.index, stack);
    }

    fn set_stack_prev(&self, _stack: ItemStack, _previous_stack: ItemStack) {}

    fn mark_dirty(&self) {
        self.inventory.mark_dirty();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity_equipment::EntityEquipment;
    use pumpkin_data::{data_component_impl::EquipmentSlot, statistic::StatisticCategory};
    use pumpkin_protocol::java::client::play::{
        CSetContainerContent, CSetContainerProperty, CSetContainerSlot, CSetCursorItem,
        CSetPlayerInventory, CSetSelectedSlot,
    };
    use std::sync::Mutex;

    struct DummyPlayer {
        inventory: Arc<PlayerInventory>,
    }

    impl InventoryPlayer for DummyPlayer {
        fn as_any(&self) -> &dyn Any {
            self
        }
        fn drop_item(&self, _item: ItemStack, _retain_ownership: bool) {}
        fn get_inventory(&self) -> Arc<PlayerInventory> {
            self.inventory.clone()
        }
        fn has_infinite_materials(&self) -> bool {
            false
        }
        fn is_creative(&self) -> bool {
            false
        }
        fn experience_level(&self) -> i32 {
            0
        }
        fn add_experience_levels(&self, _levels: i32) {}
        fn enchantment_seed(&self) -> i32 {
            0
        }
        fn set_enchantment_seed(&self, _seed: i32) {}
        fn enqueue_inventory_packet(
            &self,
            _packet: &CSetContainerContent,
            _window_type: Option<WindowType>,
        ) {
        }
        fn enqueue_slot_packet(
            &self,
            _packet: &CSetContainerSlot,
            _window_type: Option<WindowType>,
            _total_slots: usize,
        ) {
        }
        fn enqueue_cursor_packet(&self, _packet: &CSetCursorItem) {}
        fn enqueue_property_packet(
            &self,
            _packet: &CSetContainerProperty,
            _window_type: Option<WindowType>,
        ) {
        }
        fn enqueue_slot_set_packet(&self, _packet: &CSetPlayerInventory) {}
        fn enqueue_set_held_item_packet(&self, _packet: &CSetSelectedSlot) {}
        fn enqueue_equipment_change(&self, _slot: &EquipmentSlot, _stack: &ItemStack) {}
        fn award_experience(&self, _amount: i32) {}
        fn increment_stat(&self, _category: StatisticCategory, _stat_id: i32, _amount: i32) {}
        fn play_block_sound(&self, _sound: Sound, _pitch: f32) {}
    }

    /// Paper's `PrepareResultEvent` result stays in the loom until the inputs change, as vanilla
    /// looks for a new result only then (`LoomMenu.slotsChanged`).
    #[test]
    fn a_plugins_result_stays_until_the_inputs_change() {
        let player_inventory = Arc::new(PlayerInventory::new(
            Arc::new(Mutex::new(EntityEquipment::new())),
            Arc::new(rustc_hash::FxHashMap::default()),
        ));
        let player = DummyPlayer {
            inventory: player_inventory.clone(),
        };
        let mut handler = LoomScreenHandler::new(1, &player_inventory);
        handler
            .input_inventory
            .set_stack(0, ItemStack::new(1, &Item::WHITE_BANNER));
        handler
            .input_inventory
            .set_stack(1, ItemStack::new(1, &Item::RED_DYE));
        handler.slots_changed();
        assert!(handler.on_button_click(&player, 0));
        let pattern = handler.output_inventory.get_stack(0);
        assert_eq!(pattern.item, &Item::WHITE_BANNER);

        // The plugin's result.
        handler.get_behaviour().slots[3].set_stack_by_plugin(ItemStack::new(1, &Item::DIAMOND));
        // A click that does not touch the inputs.
        handler.on_slot_click(10, 0, SlotActionType::Pickup, &player);
        assert_eq!(handler.output_inventory.get_stack(0).item, &Item::DIAMOND);

        // More dye: the loom looks for its result again.
        handler.get_behaviour().slots[31].set_stack(ItemStack::new(1, &Item::RED_DYE));
        handler.on_slot_click(31, 0, SlotActionType::QuickMove, &player);
        assert_eq!(handler.input_inventory.get_stack(1).item_count, 2);
        assert!(
            handler
                .output_inventory
                .get_stack(0)
                .are_items_and_components_equal(&pattern)
        );

        // Taking the plugin's result uses a banner and a dye, as vanilla.
        handler.get_behaviour().slots[3].set_stack_by_plugin(ItemStack::new(1, &Item::DIAMOND));
        handler.on_slot_click(3, 0, SlotActionType::Pickup, &player);
        let cursor = handler
            .get_behaviour()
            .cursor_stack
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert_eq!(cursor.item, &Item::DIAMOND);
        assert!(handler.input_inventory.get_stack(0).is_empty());
        assert_eq!(handler.input_inventory.get_stack(1).item_count, 1);
        assert!(handler.output_inventory.get_stack(0).is_empty());
    }
}
