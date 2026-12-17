//! The item slots of entities, blocks and items that commands and loot read and change.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, PoisonError};

use pumpkin_data::data_component::DataComponent;
use pumpkin_data::data_component_impl::{
    BundleContentsImpl, ChargedProjectilesImpl, ContainerImpl, EquipmentSlot, EquippableImpl,
};
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::slot_ranges::get_slot_range;
use pumpkin_inventory::Inventory;
use serde_json::Value;

use crate::entity::EntityBase;
use crate::entity::decoration::armor_stand::ArmorStandEntity;
use crate::entity::decoration::display::ItemDisplayEntity;
use crate::entity::decoration::item_frame::ItemFrameEntity;
use crate::entity::item::ItemEntity;
use crate::entity::mob::piglin::PiglinEntity;
use crate::entity::mob::pillager::PillagerEntity;
use crate::entity::passive::villager::VillagerEntity;
use crate::entity::player::Player;
use crate::entity::projectile::arrow::ArrowEntity;
use crate::entity::projectile::fireball::FireballEntity;
use crate::server::Server;
use crate::world::loot::item_matches;

const CURSOR_SLOT: usize = 499;
const CRAFTING_SLOTS: std::ops::Range<usize> = 500..504;
const ENDER_CHEST_SLOTS: std::ops::Range<usize> = 200..227;

const fn equipment_slot(slot: usize) -> Option<EquipmentSlot> {
    Some(match slot {
        98 => EquipmentSlot::MAIN_HAND,
        99 => EquipmentSlot::OFF_HAND,
        100 => EquipmentSlot::FEET,
        101 => EquipmentSlot::LEGS,
        102 => EquipmentSlot::CHEST,
        103 => EquipmentSlot::HEAD,
        105 => EquipmentSlot::BODY,
        106 => EquipmentSlot::SADDLE,
        _ => return None,
    })
}

/// The inventories that Pumpkin keeps as lists without empty stacks at the end, with their sizes.
fn mob_inventory(entity: &dyn EntityBase) -> Option<(&std::sync::Mutex<Vec<ItemStack>>, usize)> {
    let entity = entity.cast_any();
    if let Some(villager) = entity.downcast_ref::<VillagerEntity>() {
        Some((&villager.inventory, 8))
    } else if let Some(piglin) = entity.downcast_ref::<PiglinEntity>() {
        Some((&piglin.inventory, 8))
    } else {
        let pillager = entity.downcast_ref::<PillagerEntity>()?;
        Some((&pillager.inventory, 5))
    }
}

fn get_player_slot(player: &Player, slot: usize) -> Option<ItemStack> {
    if slot == CURSOR_SLOT {
        let handler = player
            .current_screen_handler
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let handler = handler.lock().unwrap_or_else(PoisonError::into_inner);
        let cursor = handler
            .get_behaviour()
            .cursor_stack
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        return Some(cursor.clone());
    }
    if CRAFTING_SLOTS.contains(&slot) {
        let handler = player
            .player_screen_handler
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        return Some(
            handler
                .crafting_inventory()
                .get_stack(slot - CRAFTING_SLOTS.start),
        );
    }
    if slot < 36 {
        return Some(player.inventory().get_stack(slot));
    }
    if ENDER_CHEST_SLOTS.contains(&slot) {
        let slot = slot - ENDER_CHEST_SLOTS.start;
        return Some(player.ender_chest_inventory.get_stack(slot));
    }
    if slot == 98 {
        return Some(player.inventory().held_item());
    }
    None
}

/// Returns whether the slot is one of the player's own.
fn set_player_slot(player: &Player, slot: usize, stack: &ItemStack) -> bool {
    let inventory = player.inventory();
    if slot == CURSOR_SLOT {
        let handler = player
            .current_screen_handler
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let handler = handler.lock().unwrap_or_else(PoisonError::into_inner);
        *handler
            .get_behaviour()
            .cursor_stack
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = stack.clone();
    } else if CRAFTING_SLOTS.contains(&slot) {
        player
            .player_screen_handler
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .crafting_inventory()
            .set_stack(slot - CRAFTING_SLOTS.start, stack.clone());
    } else if ENDER_CHEST_SLOTS.contains(&slot) {
        player
            .ender_chest_inventory
            .set_stack(slot - ENDER_CHEST_SLOTS.start, stack.clone());
    } else {
        let selected = inventory.get_selected_slot() as usize;
        let index = match slot {
            0..36 => slot,
            98 => selected,
            _ => return false,
        };
        inventory.set_stack(index, stack.clone());
        if index == selected {
            player
                .living_entity
                .send_equipment_changes(&[(EquipmentSlot::MAIN_HAND, stack.clone())]);
        }
    }
    true
}

/// Vanilla `Entity.getSlot`: the item in a slot, or [`None`] if the entity has no such slot.
#[must_use]
pub fn get_entity_slot(entity: &dyn EntityBase, slot: usize) -> Option<ItemStack> {
    if let Some(player) = entity.get_player()
        && let Some(stack) = get_player_slot(player, slot)
    {
        return Some(stack);
    }
    if let Some(inventory) = entity.get_container_inventory() {
        return (slot < inventory.size()).then(|| inventory.get_stack(slot));
    }
    if let Some((inventory, size)) = mob_inventory(entity)
        && (300..300 + size).contains(&slot)
    {
        let inventory = inventory.lock().unwrap_or_else(PoisonError::into_inner);
        return Some(
            inventory
                .get(slot - 300)
                .unwrap_or(ItemStack::EMPTY)
                .clone(),
        );
    }
    if let Some(horse) = entity.get_mob().and_then(|mob| mob.as_abstract_horse()) {
        if slot == CURSOR_SLOT && horse.can_carry_chest() {
            return Some(if horse.has_chest() {
                ItemStack::new(1, &Item::CHEST)
            } else {
                ItemStack::EMPTY.clone()
            });
        }
        let inventory = horse.inventory();
        if (500..500 + inventory.size()).contains(&slot) {
            return Some(inventory.get_stack(slot - 500));
        }
    }
    if let Some(living) = entity.get_living_entity() {
        let slot = equipment_slot(slot)?;
        let equipment = living
            .entity_equipment
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        return Some(equipment.get(&slot));
    }
    if slot != 0 {
        return None;
    }
    let entity = entity.cast_any();
    if let Some(item) = entity.downcast_ref::<ItemEntity>() {
        let stack = item
            .get_item_stack()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        Some(stack.clone())
    } else if let Some(frame) = entity.downcast_ref::<ItemFrameEntity>() {
        Some(frame.get_item())
    } else if let Some(display) = entity.downcast_ref::<ItemDisplayEntity>() {
        Some(display.get_item())
    } else if let Some(arrow) = entity.downcast_ref::<ArrowEntity>() {
        let stack = arrow
            .item_stack
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        Some(stack.clone())
    } else {
        let fireball = entity.downcast_ref::<FireballEntity>()?;
        Some(fireball.get_item())
    }
}

/// Vanilla `LivingEntity.createEquipmentSlotAccess`: hands and the head take everything, the
/// other slots only what belongs there.
fn accepts_equipment(entity: &dyn EntityBase, slot: &EquipmentSlot, stack: &ItemStack) -> bool {
    if stack.is_empty()
        || matches!(
            slot,
            EquipmentSlot::Head(_) | EquipmentSlot::MainHand(_) | EquipmentSlot::OffHand(_)
        )
    {
        return true;
    }
    stack
        .get_data_component::<EquippableImpl>()
        .is_some_and(|equippable| {
            let can_use = entity.get_mob().map_or_else(
                || {
                    entity
                        .cast_any()
                        .downcast_ref::<ArmorStandEntity>()
                        .map_or_else(
                            || {
                                entity.get_player().is_none()
                                    || !matches!(
                                        slot,
                                        EquipmentSlot::Body(_) | EquipmentSlot::Saddle(_)
                                    )
                            },
                            |stand| stand.can_use_slot(slot),
                        )
                },
                |mob| mob.can_use_slot(slot),
            );
            equippable.slot == slot && can_use
        })
}

/// Puts an item into a slot and returns whether it was accepted.
pub fn set_entity_slot(entity: &dyn EntityBase, slot: usize, stack: ItemStack) -> bool {
    if let Some(player) = entity.get_player()
        && set_player_slot(player, slot, &stack)
    {
        return true;
    }
    if let Some(inventory) = entity.get_container_inventory() {
        let exists = slot < inventory.size();
        if exists {
            inventory.set_stack(slot, stack);
        }
        return exists;
    }
    if let Some((inventory, size)) = mob_inventory(entity)
        && (300..300 + size).contains(&slot)
    {
        let slot = slot - 300;
        let mut inventory = inventory.lock().unwrap_or_else(PoisonError::into_inner);
        if inventory.len() <= slot {
            inventory.resize(slot + 1, ItemStack::EMPTY.clone());
        }
        inventory[slot] = stack;
        while inventory.last().is_some_and(ItemStack::is_empty) {
            inventory.pop();
        }
        return true;
    }
    if let Some(horse) = entity.get_mob().and_then(|mob| mob.as_abstract_horse()) {
        if slot == CURSOR_SLOT && horse.can_carry_chest() {
            let has_chest = !stack.is_empty();
            if has_chest && stack.item != &Item::CHEST {
                return false;
            }
            if horse.has_chest() != has_chest {
                horse.set_chest(has_chest);
                horse.create_inventory();
            }
            return true;
        }
        let inventory = horse.inventory();
        if (500..500 + inventory.size()).contains(&slot) {
            inventory.set_stack(slot - 500, stack);
            return true;
        }
    }
    if let Some(living) = entity.get_living_entity() {
        let Some(slot) = equipment_slot(slot) else {
            return false;
        };
        if !accepts_equipment(entity, &slot, &stack) {
            return false;
        }
        living
            .entity_equipment
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .put(&slot, stack.clone());
        living.send_equipment_changes(&[(slot, stack)]);
        return true;
    }
    if slot != 0 {
        return false;
    }
    let entity = entity.cast_any();
    if let Some(item) = entity.downcast_ref::<ItemEntity>() {
        item.set_item_stack(stack);
    } else if let Some(frame) = entity.downcast_ref::<ItemFrameEntity>() {
        frame.set_item(stack, true);
    } else if let Some(display) = entity.downcast_ref::<ItemDisplayEntity>() {
        display.set_item(stack);
    } else if let Some(arrow) = entity.downcast_ref::<ArrowEntity>() {
        // Vanilla `AbstractArrow.setPickupItemStack`.
        if stack.is_empty() {
            return true;
        }
        *arrow
            .item_stack
            .write()
            .unwrap_or_else(PoisonError::into_inner) = stack;
    } else if let Some(fireball) = entity.downcast_ref::<FireballEntity>() {
        fireball.set_item(stack);
    } else {
        return false;
    }
    true
}

/// What has slots with numbers.
#[derive(Clone)]
pub enum SlotProvider {
    Entity(Arc<dyn EntityBase>),
    Block(Arc<dyn Inventory>),
}

impl SlotProvider {
    fn get(&self, slot: usize) -> Option<ItemStack> {
        match self {
            Self::Entity(entity) => get_entity_slot(entity.as_ref(), slot),
            Self::Block(inventory) => (slot < inventory.size()).then(|| inventory.get_stack(slot)),
        }
    }

    fn set(&self, slot: usize, stack: ItemStack) -> bool {
        match self {
            Self::Entity(entity) => set_entity_slot(entity.as_ref(), slot, stack),
            Self::Block(inventory) => {
                inventory.set_stack(slot, stack);
                true
            }
        }
    }

    /// The slots of a range that exist here.
    #[must_use]
    pub fn slots(&self, range: &[usize]) -> SlotCollection {
        SlotCollection::Slots(
            range
                .iter()
                .filter(|slot| self.get(**slot).is_some())
                .map(|slot| (self.clone(), *slot))
                .collect(),
        )
    }
}

/// The items that go into slots one after the other.
pub struct ItemProvider {
    items: Vec<ItemStack>,
    mode: ItemProviderMode,
    position: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ItemProviderMode {
    /// Every item once.
    Once,
    /// The items again and again.
    Cycle,
    /// Every item once, and then empty stacks.
    OrElseEmpty,
}

impl ItemProvider {
    #[must_use]
    pub const fn new(items: Vec<ItemStack>, mode: ItemProviderMode) -> Self {
        Self {
            items,
            mode,
            position: 0,
        }
    }

    pub const fn restart(&mut self) {
        self.position = 0;
    }

    fn peek(&self) -> Option<&ItemStack> {
        match self.mode {
            ItemProviderMode::Once => self.items.get(self.position),
            ItemProviderMode::Cycle => self.items.get(self.position.checked_rem(self.items.len())?),
            ItemProviderMode::OrElseEmpty => {
                Some(self.items.get(self.position).unwrap_or(ItemStack::EMPTY))
            }
        }
    }

    fn next(&mut self) -> Option<ItemStack> {
        let item = self.peek()?.clone();
        self.position += 1;
        Some(item)
    }

    /// Goes to the next item that is not empty, if there is one.
    fn find_non_empty(&mut self) -> bool {
        let start = self.position;
        for _ in 0..=self.items.len() {
            match self.peek() {
                Some(item) if !item.is_empty() => return true,
                Some(_) => self.position += 1,
                None => break,
            }
        }
        self.position = start;
        false
    }
}

type Filter = Rc<dyn Fn(&ItemStack) -> bool>;

/// Vanilla's `SlotSelector`. Once there is a counter, all limits below share it.
#[derive(Clone, Default)]
pub struct SlotSelector {
    filters: Vec<Filter>,
    counter: Option<(usize, Rc<Cell<usize>>)>,
}

impl SlotSelector {
    /// Selects every slot and counts them.
    #[must_use]
    pub fn counting(counter: &Rc<Cell<usize>>) -> Self {
        Self {
            filters: Vec::new(),
            counter: Some((usize::MAX, counter.clone())),
        }
    }

    #[must_use]
    pub fn filter(&self, filter: Filter) -> Self {
        let mut selector = self.clone();
        selector.filters.push(filter);
        selector
    }

    fn limit(&self, limit: usize) -> Self {
        let mut selector = self.clone();
        match &mut selector.counter {
            Some((current, _)) => *current = limit.min(*current),
            None => selector.counter = Some((limit, Rc::default())),
        }
        selector
    }

    fn try_select(&self, item: &ItemStack) -> bool {
        if self
            .counter
            .as_ref()
            .is_some_and(|(limit, count)| count.get() >= *limit)
            || !self.filters.iter().all(|filter| filter(item))
        {
            return false;
        }
        if let Some((_, count)) = &self.counter {
            count.set(count.get() + 1);
        }
        true
    }
}

/// An item component that holds other items.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ContentsComponent {
    Container,
    Bundle,
    ChargedProjectiles,
}

impl ContentsComponent {
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name.strip_prefix("minecraft:").unwrap_or(name) {
            "container" => Some(Self::Container),
            "bundle_contents" => Some(Self::Bundle),
            "charged_projectiles" => Some(Self::ChargedProjectiles),
            _ => None,
        }
    }

    #[must_use]
    pub const fn component(self) -> DataComponent {
        match self {
            Self::Container => DataComponent::Container,
            Self::Bundle => DataComponent::BundleContents,
            Self::ChargedProjectiles => DataComponent::ChargedProjectiles,
        }
    }

    /// The items in the component, with empty stacks for the slots between them.
    #[must_use]
    pub fn get(self, stack: &ItemStack) -> Vec<ItemStack> {
        match self {
            Self::Container => {
                let mut items = Vec::new();
                if let Some(contents) = stack.get_data_component::<ContainerImpl>() {
                    for (slot, item) in &contents.items {
                        let slot = usize::from(*slot);
                        if items.len() <= slot {
                            items.resize(slot + 1, ItemStack::EMPTY.clone());
                        }
                        items[slot] = item.clone();
                    }
                }
                items
            }
            Self::Bundle => stack
                .get_data_component::<BundleContentsImpl>()
                .map(|contents| contents.items.clone())
                .unwrap_or_default(),
            Self::ChargedProjectiles => stack
                .get_data_component::<ChargedProjectilesImpl>()
                .map(|contents| {
                    contents
                        .projectiles
                        .iter()
                        .filter_map(ItemStack::read_item_stack)
                        .collect()
                })
                .unwrap_or_default(),
        }
    }

    pub fn set(self, stack: &mut ItemStack, items: Vec<ItemStack>) {
        match self {
            Self::Container => {
                let items = items
                    .into_iter()
                    .zip(0..=u8::MAX)
                    .filter(|(item, _)| !item.is_empty())
                    .map(|(item, slot)| (slot, item))
                    .collect();
                stack.set_data_component(ContainerImpl { items });
            }
            Self::Bundle => {
                let mut merged: Vec<ItemStack> = Vec::with_capacity(items.len());
                // Like vanilla, equal stacks end up at the place of the last one.
                for item in items.into_iter().filter(|item| !item.is_empty()) {
                    let same = merged.iter().position(|other| {
                        item.is_stackable() && other.are_items_and_components_equal(&item)
                    });
                    let mut item = item;
                    if let Some(index) = same {
                        item.increment(merged.remove(index).item_count);
                    }
                    merged.push(item);
                }
                let selected_item = stack
                    .get_data_component::<BundleContentsImpl>()
                    .map_or(-1, |contents| contents.selected_item);
                stack.set_data_component(BundleContentsImpl {
                    items: merged,
                    selected_item,
                });
            }
            Self::ChargedProjectiles => {
                let projectiles = items.iter().filter_map(ItemStack::to_nbt).collect();
                stack.set_data_component(ChargedProjectilesImpl { projectiles });
            }
        }
    }

    const fn max_slots(self) -> usize {
        match self {
            Self::Container => 256,
            Self::Bundle => usize::MAX,
            Self::ChargedProjectiles => 1024,
        }
    }

    /// Whether the component takes an item besides `others`.
    fn accepts(self, others: impl Iterator<Item = ItemStack>, item: &ItemStack) -> bool {
        self != Self::Bundle
            || item.is_empty()
            || (BundleContentsImpl {
                items: others.filter(|item| !item.is_empty()).collect(),
                selected_item: -1,
            })
            .max_amount_to_add(item)
                >= item.item_count
    }

    fn set_item(self, items: &mut [ItemStack], index: usize, item: ItemStack) -> bool {
        let others = items
            .iter()
            .enumerate()
            .filter(|(other, _)| *other != index)
            .map(|(_, item)| item.clone());
        let accepted = self.accepts(others, &item);
        if accepted {
            items[index] = item;
        }
        accepted
    }

    fn replace(
        self,
        contents: &mut Vec<ItemStack>,
        items: &mut ItemProvider,
        selector: &SlotSelector,
    ) -> usize {
        let mut replaced = 0;
        for index in 0..contents.len() {
            if items.peek().is_none() {
                break;
            }
            if selector.try_select(&contents[index])
                && let Some(item) = items.next()
                && self.set_item(contents, index, item)
            {
                replaced += 1;
            }
        }
        while items.peek().is_some()
            && contents.len() < self.max_slots()
            && selector.try_select(ItemStack::EMPTY)
        {
            if self != Self::Container && !items.find_non_empty() {
                break;
            }
            let fits = items
                .peek()
                .is_some_and(|item| self.accepts(contents.iter().cloned(), item));
            let Some(item) = fits.then(|| items.next()).flatten() else {
                break;
            };
            contents.push(item);
            replaced += 1;
        }
        replaced
    }
}

/// Reads and changes the item in one slot.
pub trait SlotAccess {
    fn get(&self) -> ItemStack;
    /// Returns whether the slot took the item.
    fn set(&mut self, stack: ItemStack) -> bool;
}

struct NumberedSlot<'a>(&'a SlotProvider, usize);

impl SlotAccess for NumberedSlot<'_> {
    fn get(&self) -> ItemStack {
        self.0
            .get(self.1)
            .unwrap_or_else(|| ItemStack::EMPTY.clone())
    }

    fn set(&mut self, stack: ItemStack) -> bool {
        self.0.set(self.1, stack)
    }
}

struct ContentsSlot<'a> {
    component: ContentsComponent,
    items: &'a mut Vec<ItemStack>,
    index: usize,
}

impl SlotAccess for ContentsSlot<'_> {
    fn get(&self) -> ItemStack {
        self.items[self.index].clone()
    }

    fn set(&mut self, stack: ItemStack) -> bool {
        self.component.set_item(self.items, self.index, stack)
    }
}

/// Vanilla's `SlotCollection`.
pub enum SlotCollection {
    Slots(Vec<(SlotProvider, usize)>),
    Concat(Vec<Self>),
    Filtered(Box<Self>, Arc<Value>),
    Contents(Box<Self>, ContentsComponent),
    Limited(Box<Self>, usize),
}

impl SlotCollection {
    pub const EMPTY: Self = Self::Slots(Vec::new());

    /// Copies of the items in the slots.
    #[must_use]
    pub fn items(&self) -> Vec<ItemStack> {
        match self {
            Self::Slots(slots) => slots
                .iter()
                .map(|(provider, slot)| NumberedSlot(provider, *slot).get())
                .collect(),
            Self::Concat(terms) => terms.iter().flat_map(Self::items).collect(),
            Self::Filtered(slots, filter) => {
                let mut items = slots.items();
                items.retain(|item| item_matches(item, filter));
                items
            }
            Self::Contents(slots, component) => slots
                .items()
                .iter()
                .flat_map(|item| component.get(item))
                .collect(),
            Self::Limited(slots, limit) => {
                let mut items = slots.items();
                items.truncate(*limit);
                items
            }
        }
    }

    /// Puts the items into the selected slots and returns how many slots took one.
    pub fn replace(&self, items: &mut ItemProvider, selector: &SlotSelector) -> usize {
        match self {
            Self::Slots(slots) => {
                let mut replaced = 0;
                for (provider, slot) in slots {
                    if items.peek().is_none() {
                        break;
                    }
                    let mut slot = NumberedSlot(provider, *slot);
                    if selector.try_select(&slot.get())
                        && let Some(item) = items.next()
                        && slot.set(item)
                    {
                        replaced += 1;
                    }
                }
                replaced
            }
            Self::Concat(terms) => terms
                .iter()
                .map(|slots| slots.replace(items, selector))
                .sum(),
            Self::Filtered(slots, filter) => {
                let filter = filter.clone();
                slots.replace(
                    items,
                    &selector.filter(Rc::new(move |item| item_matches(item, &filter))),
                )
            }
            Self::Contents(slots, component) => {
                let mut replaced = 0;
                slots.modify(
                    &mut |slot| {
                        let mut stack = slot.get();
                        if !stack.is_empty() {
                            let mut contents = component.get(&stack);
                            replaced += component.replace(&mut contents, items, selector);
                            component.set(&mut stack, contents);
                            slot.set(stack);
                        }
                    },
                    &SlotSelector::default(),
                );
                replaced
            }
            Self::Limited(slots, limit) => slots.replace(items, &selector.limit(*limit)),
        }
    }

    /// Calls `change` with every selected slot.
    pub fn modify(&self, change: &mut dyn FnMut(&mut dyn SlotAccess), selector: &SlotSelector) {
        match self {
            Self::Slots(slots) => {
                for (provider, slot) in slots {
                    let mut slot = NumberedSlot(provider, *slot);
                    if selector.try_select(&slot.get()) {
                        change(&mut slot);
                    }
                }
            }
            Self::Concat(terms) => {
                for slots in terms {
                    slots.modify(change, selector);
                }
            }
            Self::Filtered(slots, filter) => {
                let filter = filter.clone();
                slots.modify(
                    change,
                    &selector.filter(Rc::new(move |item| item_matches(item, &filter))),
                );
            }
            Self::Contents(slots, component) => slots.modify(
                &mut |slot| {
                    let mut stack = slot.get();
                    if stack.is_empty() {
                        return;
                    }
                    let mut contents = component.get(&stack);
                    for index in 0..contents.len() {
                        if selector.try_select(&contents[index]) {
                            change(&mut ContentsSlot {
                                component: *component,
                                items: &mut contents,
                                index,
                            });
                        }
                    }
                    component.set(&mut stack, contents);
                    slot.set(stack);
                },
                &SlotSelector::default(),
            ),
            Self::Limited(slots, limit) => slots.modify(change, &selector.limit(*limit)),
        }
    }
}

/// The slots of a slot source in a data pack's format. `this` is the entity that runs the command.
#[must_use]
pub fn resolve_slot_source(
    source: &Value,
    container: &SlotProvider,
    this: Option<&Arc<dyn EntityBase>>,
    server: &Server,
) -> SlotCollection {
    fn resolve(
        source: &Value,
        container: &SlotProvider,
        this: Option<&Arc<dyn EntityBase>>,
        server: &Server,
        depth: u8,
    ) -> SlotCollection {
        // References can form a circle.
        if depth == 0 {
            return SlotCollection::EMPTY;
        }
        let resolve_term = |source: &Value| resolve(source, container, this, server, depth - 1);
        if let Some(id) = source.as_str() {
            let id = if id.contains(':') {
                id.to_owned()
            } else {
                format!("minecraft:{id}")
            };
            return server
                .datapack_manager
                .get_slot_source(&id)
                .map_or(SlotCollection::EMPTY, |source| resolve_term(&source));
        }
        if let Some(terms) = source.as_array() {
            return SlotCollection::Concat(terms.iter().map(resolve_term).collect());
        }
        let kind = source.get("type").and_then(Value::as_str).unwrap_or("");
        let inner = || {
            source
                .get("slot_source")
                .map_or(SlotCollection::EMPTY, resolve_term)
        };
        match kind.strip_prefix("minecraft:").unwrap_or(kind) {
            "group" => match source.get("terms") {
                Some(Value::Array(terms)) => {
                    SlotCollection::Concat(terms.iter().map(resolve_term).collect())
                }
                Some(term) => resolve_term(term),
                None => SlotCollection::EMPTY,
            },
            "filtered" => SlotCollection::Filtered(
                Box::new(inner()),
                Arc::new(source.get("item_filter").cloned().unwrap_or_default()),
            ),
            "limit_slots" => SlotCollection::Limited(
                Box::new(inner()),
                source
                    .get("limit")
                    .and_then(Value::as_u64)
                    .map_or(0, |limit| limit as usize),
            ),
            "contents" => source
                .get("component")
                .and_then(Value::as_str)
                .and_then(ContentsComponent::from_name)
                .map_or(SlotCollection::EMPTY, |component| {
                    SlotCollection::Contents(Box::new(inner()), component)
                }),
            "slot_range" => {
                let Some(range) = source
                    .get("slots")
                    .and_then(Value::as_str)
                    .and_then(get_slot_range)
                else {
                    return SlotCollection::EMPTY;
                };
                match source.get("source").and_then(Value::as_str) {
                    None | Some("container") => container.slots(range),
                    Some("this") => this.map_or(SlotCollection::EMPTY, |this| {
                        SlotProvider::Entity(this.clone()).slots(range)
                    }),
                    Some(_) => SlotCollection::EMPTY,
                }
            }
            _ => SlotCollection::EMPTY,
        }
    }
    resolve(source, container, this, server, 32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pumpkin_inventory::inventory::SimpleInventory;
    use serde_json::json;

    fn chest(items: &[(usize, &'static Item, u8)]) -> SlotProvider {
        let inventory = SimpleInventory::new(6);
        for (slot, item, count) in items {
            inventory.set_stack(*slot, ItemStack::new(*count, item));
        }
        SlotProvider::Block(Arc::new(inventory))
    }

    fn counts(chest: &SlotProvider) -> Vec<u8> {
        (0..6)
            .map(|slot| chest.get(slot).unwrap().item_count)
            .collect()
    }

    #[test]
    fn items_are_distributed() {
        let items = || {
            vec![
                ItemStack::new(1, &Item::STONE),
                ItemStack::new(2, &Item::DIRT),
            ]
        };
        for (mode, expected, replaced) in [
            (ItemProviderMode::Once, [1, 2, 9, 9, 9, 9], 2),
            (ItemProviderMode::Cycle, [1, 2, 1, 2, 9, 9], 4),
            (ItemProviderMode::OrElseEmpty, [1, 2, 0, 0, 9, 9], 4),
        ] {
            let chest = chest(&[0, 1, 2, 3, 4, 5].map(|slot| (slot, &Item::STICK, 9)));
            let count = Rc::default();
            let slots = chest.slots(&[0, 1, 2, 3, 60]);
            let mut items = ItemProvider::new(items(), mode);
            assert_eq!(
                slots.replace(&mut items, &SlotSelector::counting(&count)),
                replaced
            );
            assert_eq!(counts(&chest), expected);
        }
    }

    #[test]
    fn filters_and_limits_share_a_counter() {
        let chest = chest(&[
            (0, &Item::STICK, 1),
            (1, &Item::STONE, 1),
            (2, &Item::STONE, 1),
        ]);
        let filtered = SlotCollection::Filtered(
            Box::new(chest.slots(&[0, 1, 2])),
            Arc::new(json!({"items": "minecraft:stone"})),
        );
        assert_eq!(filtered.items().len(), 2);
        let slots = SlotCollection::Limited(Box::new(filtered), 1);
        assert_eq!(slots.items().len(), 1);
        let mut changed = 0;
        let count = Rc::default();
        slots.modify(&mut |_| changed += 1, &SlotSelector::counting(&count));
        assert_eq!((changed, count.get()), (1, 1));
        // The limit counts what was selected before.
        slots.modify(&mut |_| changed += 1, &SlotSelector::counting(&count));
        assert_eq!((changed, count.get()), (1, 1));
    }

    #[test]
    fn contents_are_written_back() {
        let mut bundle = ItemStack::new(1, &Item::BUNDLE);
        ContentsComponent::Bundle.set(&mut bundle, vec![ItemStack::new(60, &Item::STONE)]);
        let inventory = SimpleInventory::new(6);
        inventory.set_stack(0, bundle);
        let chest = SlotProvider::Block(Arc::new(inventory));
        let slots =
            SlotCollection::Contents(Box::new(chest.slots(&[0])), ContentsComponent::Bundle);
        let mut items = ItemProvider::new(
            vec![
                ItemStack::new(50, &Item::STONE),
                ItemStack::new(14, &Item::DIRT),
                ItemStack::new(1, &Item::DIRT),
            ],
            ItemProviderMode::Once,
        );
        // The third one does not fit any more.
        assert_eq!(slots.replace(&mut items, &SlotSelector::default()), 2);
        let counts: Vec<_> = slots.items().iter().map(|item| item.item_count).collect();
        assert_eq!(counts, [50, 14]);
    }
}
