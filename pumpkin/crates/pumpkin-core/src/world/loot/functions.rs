//! The loot functions that change the components of an item.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, PoisonError};

use pumpkin_data::Block;
use pumpkin_data::Enchantment;
use pumpkin_data::data_component::DataComponent;
use pumpkin_data::data_component_impl::{
    CustomNameImpl, DataComponentImpl, DyedColorImpl, EnchantableImpl, EnchantmentsImpl,
    MapDecorationEntry, MapDecorationsImpl, MapIdImpl, ProfileImpl, ProfileProperty,
    StoredEnchantmentsImpl, read_data,
};
use pumpkin_data::dye_color::DyeColor;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::potion::Potion;
use pumpkin_data::tag::{RegistryKey, get_tag_values};
use pumpkin_inventory::crafting::crafting_screen_handler::apply_dyes_rgb;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::loot_table::parser::{parse_entries, parse_functions, parse_number};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::random::{RandomImpl, xoroshiro128::Xoroshiro};
use serde_json::Value;

use super::generation::{Generator, Stack};
use super::predicates::{item_matches, json_to_nbt, nbt_predicate, read_json_component};
use super::{DynamicLootTable, LootContextParameters, find_predicate, vanilla_tables};
use crate::command::CommandSource;
use crate::command::argument_types::argument_type::ArgumentType;
use crate::command::argument_types::nbt_path::{NbtPath, NbtPathArgumentType};
use crate::command::commands::locate::{find_structure, structures_by_name};
use crate::command::slots::ContentsComponent;
use crate::command::string_reader::StringReader;
use crate::entity::EntityBase;
use crate::world::map::MapData;

/// References can form a circle.
const MAX_DEPTH: u8 = 32;

fn plain(name: &str) -> &str {
    name.strip_prefix("minecraft:").unwrap_or(name)
}

fn full(name: &str) -> String {
    if name.contains(':') {
        name.to_owned()
    } else {
        format!("minecraft:{name}")
    }
}

fn string<'a>(function: &'a Value, key: &str) -> Option<&'a str> {
    function.get(key).and_then(Value::as_str)
}

fn flag(function: &Value, key: &str, default: bool) -> bool {
    function
        .get(key)
        .and_then(Value::as_bool)
        .unwrap_or(default)
}

fn set_boxed(stack: &mut ItemStack, component: DataComponent, value: Box<dyn DataComponentImpl>) {
    stack.patch.retain(|(id, _)| *id != component);
    let is_default = stack
        .get_data_component_by_id(component)
        .is_some_and(|default| default.equal(value.as_ref()));
    if !is_default {
        stack.patch.push((component, Some(value)));
    }
}

fn component_tag(stack: &ItemStack, component: DataComponent) -> Option<NbtTag> {
    stack
        .get_data_component_by_id(component)
        .map(DataComponentImpl::write_data)
}

fn set_tag(stack: &mut ItemStack, component: DataComponent, tag: &NbtTag) {
    if let Some(value) = read_data(component, tag) {
        set_boxed(stack, component, value);
    }
}

/// Changes the fields of a component, which starts empty if the item does not have it.
fn update_compound(
    stack: &mut ItemStack,
    component: DataComponent,
    update: impl FnOnce(&mut NbtCompound),
) {
    let mut compound = match component_tag(stack, component) {
        Some(NbtTag::Compound(compound)) => compound,
        _ => NbtCompound::new(),
    };
    update(&mut compound);
    set_tag(stack, component, &NbtTag::Compound(compound));
}

fn copy_fields(compound: &mut NbtCompound, function: &Value, fields: &[(&str, &str)]) {
    for (from, to) in fields {
        if let Some(tag) = function.get(from).and_then(json_to_nbt) {
            compound.put(to, tag);
        }
    }
}

fn into_list(tag: Option<NbtTag>) -> Vec<NbtTag> {
    match tag {
        Some(NbtTag::List(list)) => list,
        Some(NbtTag::IntArray(list)) => list.iter().copied().map(NbtTag::Int).collect(),
        _ => Vec::new(),
    }
}

fn json_list(value: Option<&Value>) -> Vec<NbtTag> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(json_to_nbt)
        .collect()
}

/// Vanilla's `ListOperation`, whose fields stand in `operation`.
fn combine_lists<T>(operation: &Value, mut old: Vec<T>, new: Vec<T>, max: usize) -> Vec<T> {
    let number = |key| {
        operation
            .get(key)
            .and_then(Value::as_u64)
            .map(|value| value as usize)
    };
    let offset = number("offset").unwrap_or(0);
    let (start, end) = match string(operation, "mode") {
        Some("replace_all") => return new,
        Some("insert") => (offset, offset),
        Some("replace_section") => (
            offset,
            offset.saturating_add(number("size").unwrap_or(new.len())),
        ),
        _ => (old.len(), old.len()),
    };
    if start > old.len() {
        tracing::error!("The offset of a list operation is out of bounds");
        return old;
    }
    let end = end.min(old.len());
    if old.len() - (end - start) + new.len() > max {
        tracing::error!("The list of a list operation becomes too long");
        return old;
    }
    old.splice(start..end, new);
    old
}

/// The names of a registry in a list, a single name or a `#tag`.
fn names_in(options: &Value, registry: RegistryKey) -> Vec<&str> {
    match options {
        Value::String(name) => name.strip_prefix('#').map_or_else(
            || vec![name.as_str()],
            |tag| {
                get_tag_values(registry, &full(tag))
                    .unwrap_or_default()
                    .to_vec()
            },
        ),
        Value::Array(names) => names.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    }
}

fn enchantment_options(function: &Value) -> Vec<&'static Enchantment> {
    function.get("options").map_or_else(
        || Enchantment::all().copied().collect(),
        |options| {
            names_in(options, RegistryKey::Enchantment)
                .into_iter()
                .filter_map(Enchantment::from_name)
                .collect()
        },
    )
}

type Levels = Vec<(&'static Enchantment, i32)>;

fn enchantment_levels(stack: &ItemStack) -> Levels {
    if stack.item == &Item::ENCHANTED_BOOK {
        stack
            .get_data_component::<StoredEnchantmentsImpl>()
            .map(|levels| levels.enchantment.to_vec())
    } else {
        stack
            .get_data_component::<EnchantmentsImpl>()
            .map(|levels| levels.enchantment.to_vec())
    }
    .unwrap_or_default()
}

fn set_enchantment_levels(stack: &mut ItemStack, levels: Levels) {
    let enchantment = Cow::Owned(levels);
    if stack.item == &Item::ENCHANTED_BOOK {
        stack.set_data_component(StoredEnchantmentsImpl { enchantment });
    } else {
        stack.set_data_component(EnchantmentsImpl { enchantment });
    }
}

fn level_of(levels: &Levels, enchantment: &'static Enchantment) -> i32 {
    levels
        .iter()
        .find(|(other, _)| *other == enchantment)
        .map_or(0, |(_, level)| *level)
}

fn set_level(levels: &mut Levels, enchantment: &'static Enchantment, level: i32) {
    let level = level.min(255);
    if level <= 0 {
        levels.retain(|(other, _)| *other != enchantment);
    } else if let Some((_, old)) = levels.iter_mut().find(|(other, _)| *other == enchantment) {
        *old = level;
    } else {
        levels.push((enchantment, level));
    }
}

fn enchant(stack: &mut ItemStack, enchantment: &'static Enchantment, level: i32) {
    let mut levels = enchantment_levels(stack);
    let level = level.max(level_of(&levels, enchantment));
    set_level(&mut levels, enchantment, level);
    set_enchantment_levels(stack, levels);
}

fn weighted(rng: &mut Xoroshiro, available: &Levels) -> Option<(&'static Enchantment, i32)> {
    let total: i32 = available
        .iter()
        .map(|(enchantment, _)| enchantment.weight)
        .sum();
    if total <= 0 {
        return None;
    }
    let mut choice = rng.next_bounded_i32(total);
    available.iter().copied().find(|(enchantment, _)| {
        choice -= enchantment.weight;
        choice < 0
    })
}

/// Vanilla `EnchantmentHelper.selectEnchantment`.
fn select_enchantments(
    rng: &mut Xoroshiro,
    stack: &ItemStack,
    mut cost: i32,
    options: &[&'static Enchantment],
) -> Levels {
    let mut selected = Vec::new();
    let Some(value) = stack
        .get_data_component::<EnchantableImpl>()
        .map(|enchantable| enchantable.value)
    else {
        return selected;
    };
    cost += 1 + rng.next_bounded_i32(value / 4 + 1) + rng.next_bounded_i32(value / 4 + 1);
    let span = (rng.next_f32() + rng.next_f32() - 1.0) * 0.15;
    cost = ((cost as f32 + cost as f32 * span + 0.5).floor() as i32).max(1);
    let is_book = stack.item == &Item::BOOK;
    let mut available: Levels = options
        .iter()
        .filter(|enchantment| is_book || enchantment.is_primary_item(stack.item))
        .filter_map(|enchantment| {
            (1..=enchantment.max_level)
                .rev()
                .find(|level| {
                    (enchantment.min_cost.calculate(*level)
                        ..=enchantment.max_cost.calculate(*level))
                        .contains(&cost)
                })
                .map(|level| (*enchantment, level))
        })
        .collect();
    if available.is_empty() {
        return selected;
    }
    selected.extend(weighted(rng, &available));
    while rng.next_bounded_i32(50) <= cost {
        if let Some((last, _)) = selected.last() {
            available.retain(|(enchantment, _)| enchantment.are_compatible(last));
        }
        if available.is_empty() {
            break;
        }
        selected.extend(weighted(rng, &available));
        cost /= 2;
    }
    selected
}

fn parse_path(operation: &Value, key: &str) -> Option<NbtPath> {
    let mut reader = StringReader::new(string(operation, key)?);
    ArgumentType::<CommandSource>::parse(&NbtPathArgumentType, &mut reader).ok()
}

impl Generator<'_, '_> {
    fn int(&mut self, value: Option<&Value>) -> Option<i32> {
        let number = value.and_then(parse_number)?;
        Some(self.number_int(number))
    }

    fn float(&mut self, value: Option<&Value>) -> Option<f32> {
        let number = value.and_then(parse_number)?;
        Some(self.number_float(number))
    }

    fn pick<T: Copy>(&mut self, options: &[T]) -> Option<T> {
        (!options.is_empty())
            .then(|| options[self.rng.next_bounded_i32(options.len() as i32) as usize])
    }

    fn entity(&self, target: &str) -> Option<&dyn EntityBase> {
        match target {
            "this" => self.params.this_entity,
            "attacker" => self.params.killer_entity,
            "direct_attacker" => self.params.direct_killer_entity,
            "attacking_player" => self
                .params
                .killer_entity
                .filter(|entity| entity.get_player().is_some()),
            _ => None,
        }
    }

    /// Applies a function, a list of functions or the name of a modifier from a data pack.
    pub(super) fn apply(&mut self, functions: &Value, stack: ItemStack) -> ItemStack {
        if self.depth >= MAX_DEPTH {
            return stack;
        }
        let params = self.params;
        let functions = parse_functions(functions, &|name| find_predicate(params, name));
        self.depth += 1;
        let result = self.run_functions(Stack::from(stack), &functions);
        self.depth -= 1;
        result.into()
    }

    fn set_attributes(&mut self, function: &Value, stack: &mut ItemStack) {
        let mut modifiers = if flag(function, "replace", true) {
            Vec::new()
        } else {
            into_list(component_tag(stack, DataComponent::AttributeModifiers))
        };
        let added = function.get("modifiers").and_then(Value::as_array);
        for modifier in added.into_iter().flatten() {
            let (Some(attribute), Some(id)) =
                (string(modifier, "attribute"), string(modifier, "id"))
            else {
                continue;
            };
            let slot = match modifier.get("slot") {
                Some(Value::Array(slots)) => {
                    let slots: Vec<_> = slots.iter().filter_map(Value::as_str).collect();
                    self.pick(&slots)
                }
                slot => slot.and_then(Value::as_str),
            };
            let amount = self.float(modifier.get("amount")).unwrap_or(0.0);
            modifiers.retain(|other| {
                other.extract_compound().is_none_or(|other| {
                    other.get_string("id").map(plain) != Some(plain(id))
                        || other.get_string("type").map(plain) != Some(plain(attribute))
                })
            });
            let mut compound = NbtCompound::new();
            compound.put_string("type", full(attribute));
            compound.put_string("id", full(id));
            compound.put_double("amount", f64::from(amount));
            let operation = string(modifier, "operation").unwrap_or("add_value");
            compound.put_string("operation", operation.to_owned());
            compound.put_string("slot", slot.unwrap_or("any").to_owned());
            modifiers.push(NbtTag::Compound(compound));
        }
        set_tag(
            stack,
            DataComponent::AttributeModifiers,
            &NbtTag::List(modifiers),
        );
    }

    /// The data of an NBT provider.
    fn provided_nbt(&self, source: &Value) -> Option<NbtTag> {
        let compound = if string(source, "type").map(plain) == Some("storage") {
            let server = self.params.world?.server.upgrade()?;
            let storage = server
                .command_storage
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            storage
                .get(&full(string(source, "source")?))
                .cloned()
                .unwrap_or_default()
        } else {
            let mut compound = NbtCompound::new();
            let target = source.as_str().or_else(|| string(source, "target"))?;
            if target == "block_entity" {
                let pos = BlockPos::floored_v(self.params.position?);
                let block_entity = self.params.world?.get_block_entity(&pos)?;
                block_entity.write_nbt(&mut compound);
            } else {
                self.entity(target)?.write_nbt(&mut compound);
            }
            compound
        };
        Some(NbtTag::Compound(compound))
    }

    fn copy_custom_data(&self, function: &Value, stack: &mut ItemStack) -> Option<()> {
        let source = self.provided_nbt(function.get("source")?)?;
        let mut target = component_tag(stack, DataComponent::CustomData)
            .unwrap_or_else(|| NbtTag::Compound(NbtCompound::new()));
        for operation in function.get("ops")?.as_array()? {
            let values = parse_path(operation, "source")?
                .get(&source)
                .unwrap_or_default();
            let to = parse_path(operation, "target")?;
            let Some(last) = values.last() else {
                continue;
            };
            match string(operation, "op")? {
                "replace" => {
                    to.set(&mut target, last).ok();
                }
                "append" => {
                    let lists = to.get_or_create(&mut target, &|| NbtTag::List(Vec::new()));
                    for list in lists.into_iter().flatten() {
                        if let NbtTag::List(list) = list {
                            list.extend(values.iter().cloned());
                        }
                    }
                }
                _ => {
                    let compounds =
                        to.get_or_create(&mut target, &|| NbtTag::Compound(NbtCompound::new()));
                    for compound in compounds.into_iter().flatten() {
                        for value in &values {
                            if let (NbtTag::Compound(compound), NbtTag::Compound(value)) =
                                (&mut *compound, value)
                            {
                                compound.merge(value);
                            }
                        }
                    }
                }
            }
        }
        set_tag(stack, DataComponent::CustomData, &target);
        Some(())
    }

    /// Vanilla's `ExplorationMapFunction`.
    fn exploration_map(&self, function: &Value, stack: &mut ItemStack) -> Option<()> {
        let world = self.params.world?;
        let origin = BlockPos::floored_v(self.params.position?);
        let structures = match function.get("destination")? {
            Value::Array(names) => names
                .iter()
                .filter_map(Value::as_str)
                .filter_map(structures_by_name)
                .flatten()
                .collect(),
            name => structures_by_name(name.as_str()?)?,
        };
        let number = |key| function.get(key).and_then(Value::as_i64);
        let radius = number("search_radius").map_or(50, |radius| radius as i32);
        let (target, _) = find_structure(world, &origin, structures, radius).ok()??;
        let (x, z) = (f64::from(target.0.x), f64::from(target.0.z));
        let id = world.server.upgrade()?.create_map(MapData::create_fresh(
            world.dimension.minecraft_name,
            x,
            z,
            number("zoom").map_or(2, |zoom| zoom as i8),
            true,
            true,
        ));
        stack.set_data_component(MapIdImpl { id });
        let mut decorations = stack
            .get_data_component::<MapDecorationsImpl>()
            .map(|decorations| decorations.decorations.clone())
            .unwrap_or_default();
        decorations.insert(
            "+".to_owned(),
            MapDecorationEntry {
                decoration_type: full(string(function, "decoration").unwrap_or("mansion")),
                x,
                z,
                rotation: 180.0,
            },
        );
        stack.set_data_component(MapDecorationsImpl { decorations });
        Some(())
    }

    fn copy_name(&self, function: &Value, stack: &mut ItemStack) -> Option<()> {
        let source = function.get("source")?;
        let target = source.as_str().or_else(|| string(source, "target"))?;
        let name = if target == "block_entity" {
            let pos = BlockPos::floored_v(self.params.position?);
            self.params
                .world?
                .get_block_entity(&pos)?
                .get_custom_name()?
        } else {
            let name = self.entity(target)?.get_entity().custom_name.load();
            name.as_ref().clone()?
        };
        stack.set_data_component(CustomNameImpl { name });
        Some(())
    }

    /// Only the components of the tool: the blocks of Pumpkin hand over theirs on their own.
    fn copy_components(&self, function: &Value, stack: &mut ItemStack) -> Option<()> {
        let tool = self.params.tool.as_ref();
        let source = tool.filter(|_| string(function, "source") == Some("tool"))?;
        let contains = |key, component: DataComponent| {
            let names = function.get(key)?.as_array()?;
            let name = plain(component.to_name());
            Some(
                names
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|other| plain(other) == name),
            )
        };
        let defaults = source.item.components.iter().map(|(id, _)| *id);
        for component in defaults.chain(source.patch.iter().map(|(id, _)| *id)) {
            if contains("include", component).unwrap_or(true)
                && !contains("exclude", component).unwrap_or(false)
                && let Some(value) = source.get_data_component_by_id(component)
            {
                set_boxed(stack, component, value.clone_dyn());
            }
        }
        Some(())
    }

    fn copy_state(&self, function: &Value, stack: &mut ItemStack) -> Option<()> {
        let state = self.params.block_state?;
        let block = Block::from_state_id(state.id);
        if plain(string(function, "block")?) != block.name {
            return None;
        }
        let wanted = function.get("properties")?.as_array()?;
        let properties = block.properties(state.id)?.to_props();
        update_compound(stack, DataComponent::BlockState, |compound| {
            for property in properties {
                let name = property.key_str();
                if wanted.iter().any(|wanted| wanted == name) {
                    compound.put_string(name, property.value_str().to_owned());
                }
            }
        });
        Some(())
    }

    fn fill_player_head(&self, function: &Value, stack: &mut ItemStack) -> Option<()> {
        let player = self.entity(string(function, "entity")?)?.get_player()?;
        let profile = &player.gameprofile;
        let id = profile.id.as_u128();
        let properties = profile.properties.load();
        stack.set_data_component(ProfileImpl {
            name: Some(profile.name.clone()),
            id: Some([96, 64, 32, 0].map(|shift| (id >> shift) as i32)),
            properties: properties
                .iter()
                .map(|property| ProfileProperty {
                    name: property.name.to_string(),
                    value: property.value.to_string(),
                    signature: property.signature.as_ref().map(ToString::to_string),
                })
                .collect(),
            ..Default::default()
        });
        Some(())
    }

    fn set_components(function: &Value, stack: &mut ItemStack) {
        let before = stack.clone();
        let components = function.get("components").and_then(Value::as_object);
        for (name, value) in components.into_iter().flatten() {
            let (name, removed) = name
                .strip_prefix('!')
                .map_or((name.as_str(), false), |name| (name, true));
            let Some(component) = DataComponent::try_from_name(&full(name)) else {
                continue;
            };
            if removed {
                stack.remove_data_component(component);
            } else if let Some(value) = read_json_component(component, value) {
                set_boxed(stack, component, value);
            }
        }
        // Vanilla `ItemStack.validateComponents`.
        if stack.has_data_component(DataComponent::MaxDamage) && stack.get_max_stack_size() > 1 {
            *stack = before;
        }
    }

    fn set_damage(&mut self, function: &Value, stack: &mut ItemStack) {
        let Some(max) = stack.get_max_damage().filter(|_| stack.is_damageable()) else {
            let name = stack.item.registry_key;
            tracing::warn!("Couldn't set damage of loot item {name}");
            return;
        };
        let base = if flag(function, "add", false) {
            1.0 - stack.get_damage() as f32 / max as f32
        } else {
            0.0
        };
        let damage = self.float(function.get("damage")).unwrap_or(0.0);
        let lost = 1.0 - (damage + base).clamp(0.0, 1.0);
        stack.set_damage((lost * max as f32).floor() as i32);
    }

    fn set_enchantments(&mut self, function: &Value, stack: &mut ItemStack) {
        if stack.item == &Item::BOOK {
            *stack = stack.transmute_copy(&Item::ENCHANTED_BOOK, stack.item_count);
        }
        let mut levels = enchantment_levels(stack);
        let add = flag(function, "add", false);
        let changes = function.get("enchantments").and_then(Value::as_object);
        for (name, level) in changes.into_iter().flatten() {
            if let Some(enchantment) = Enchantment::from_name(name) {
                let mut level = self.int(Some(level)).unwrap_or(0);
                if add {
                    level += level_of(&levels, enchantment);
                }
                set_level(&mut levels, enchantment, level);
            }
        }
        set_enchantment_levels(stack, levels);
    }

    fn enchant_randomly(&mut self, function: &Value, stack: &mut ItemStack) {
        let is_book = stack.item == &Item::BOOK;
        let mut options = enchantment_options(function);
        if !is_book && flag(function, "only_compatible", true) {
            options.retain(|enchantment| enchantment.can_enchant(stack.item));
        }
        let Some(enchantment) = self.pick(&options) else {
            let name = stack.item.registry_key;
            tracing::warn!("Couldn't find a compatible enchantment for {name}");
            return;
        };
        let level = self.between(1, enchantment.max_level);
        if is_book {
            *stack = ItemStack::new(1, &Item::ENCHANTED_BOOK);
        }
        enchant(stack, enchantment, level);
    }

    fn enchant_with_levels(&mut self, function: &Value, stack: &mut ItemStack) {
        let cost = self.int(function.get("levels")).unwrap_or(0);
        let options = enchantment_options(function);
        let selected = select_enchantments(&mut self.rng, stack, cost, &options);
        if stack.item == &Item::BOOK {
            *stack = ItemStack::new(1, &Item::ENCHANTED_BOOK);
        }
        for (enchantment, level) in selected {
            enchant(stack, enchantment, level);
        }
    }

    fn set_potion(&mut self, function: &Value, random: bool, stack: &mut ItemStack) {
        let potion = if !random {
            string(function, "id")
        } else if let Some(options) = function.get("options") {
            self.pick(&names_in(options, RegistryKey::Potion))
        } else {
            let potions: Vec<_> = (0..=u8::MAX).map_while(Potion::from_id).collect();
            self.pick(&potions).map(|potion| potion.name)
        };
        if let Some(potion) = potion {
            update_compound(stack, DataComponent::PotionContents, |contents| {
                contents.put_string("potion", full(potion));
            });
        }
    }

    fn set_random_dyes(&mut self, function: &Value, stack: &mut ItemStack) {
        let rolls = self.int(function.get("number_of_dyes")).unwrap_or(0);
        if rolls > 0 {
            let dyes: Vec<_> = (0..rolls)
                .filter_map(|_| self.pick(DyeColor::ALL))
                .collect();
            let color = apply_dyes_rgb(stack.get_data_component::<DyedColorImpl>(), &dyes);
            stack.item_count = 1;
            stack.set_data_component(color);
        }
    }

    fn set_custom_model_data(&mut self, function: &Value, stack: &mut ItemStack) {
        let mut lists = Vec::new();
        for key in ["floats", "flags", "strings", "colors"] {
            let Some(operation) = function.get(key) else {
                continue;
            };
            let values = operation.get("values").and_then(Value::as_array);
            let values: Vec<_> = values
                .into_iter()
                .flatten()
                .filter_map(|value| match key {
                    "floats" => self.float(Some(value)).map(NbtTag::Float),
                    "colors" if !value.is_array() => self.int(Some(value)).map(NbtTag::Int),
                    _ => json_to_nbt(value),
                })
                .collect();
            lists.push((key, operation, values));
        }
        update_compound(stack, DataComponent::CustomModelData, |data| {
            for (key, operation, values) in lists {
                let old = into_list(data.get(key).cloned());
                let values = combine_lists(operation, old, values, usize::MAX);
                data.put(key, NbtTag::List(values));
            }
        });
    }

    fn set_contents(&mut self, function: &Value, stack: &mut ItemStack) -> Option<()> {
        let component = ContentsComponent::from_name(string(function, "component")?)?;
        let params = self.params;
        let entries = parse_entries(function.get("entries")?, &|name| {
            find_predicate(params, name)
        })?;
        let items = self.create_all(&entries);
        component.set(stack, items);
        Some(())
    }

    fn modify_contents(&mut self, function: &Value, stack: &mut ItemStack) -> Option<()> {
        let component = ContentsComponent::from_name(string(function, "component")?)?;
        let modifier = function.get("modifier")?;
        if !stack.has_data_component(component.component()) {
            return None;
        }
        let items = component.get(stack).into_iter().map(|item| {
            if item.is_empty() {
                item
            } else {
                self.apply(modifier, item)
            }
        });
        let items = items.collect();
        component.set(stack, items);
        Some(())
    }

    /// Runs a function that is not only about the number of items.
    #[expect(clippy::too_many_lines)]
    pub(super) fn change(&mut self, function: &Value, mut stack: ItemStack) -> ItemStack {
        let kind = string(function, "type")
            .or_else(|| string(function, "function"))
            .unwrap_or_default();
        match plain(kind) {
            "reference" => {
                let modifier = string(function, "name").and_then(|name| {
                    let server = self.params.world?.server.upgrade()?;
                    server.datapack_manager.get_item_modifier(name)
                });
                if let Some(modifier) = modifier {
                    return self.apply(&modifier, stack);
                }
            }
            "sequence" => {
                if let Some(functions) = function.get("functions") {
                    return self.apply(functions, stack);
                }
            }
            "filtered" => {
                let passes = function
                    .get("item_filter")
                    .is_none_or(|filter| item_matches(&stack, filter));
                if let Some(function) = function.get(if passes { "on_pass" } else { "on_fail" }) {
                    return self.apply(function, stack);
                }
            }
            "discard" => return ItemStack::EMPTY.clone(),
            _ if stack.is_empty() => {}
            "set_item" => {
                if let Some(item) =
                    string(function, "item").and_then(|name| Item::from_registry_key(plain(name)))
                {
                    return stack.transmute_copy(item, stack.item_count);
                }
            }
            "set_components" => Self::set_components(function, &mut stack),
            "set_name" => {
                let component = if string(function, "target") == Some("item_name") {
                    DataComponent::ItemName
                } else {
                    DataComponent::CustomName
                };
                if let Some(name) = function.get("name").and_then(json_to_nbt) {
                    set_tag(&mut stack, component, &name);
                }
            }
            "set_lore" => {
                let old = into_list(component_tag(&stack, DataComponent::Lore));
                let lines = combine_lists(function, old, json_list(function.get("lore")), 256);
                set_tag(&mut stack, DataComponent::Lore, &NbtTag::List(lines));
            }
            "set_damage" => self.set_damage(function, &mut stack),
            "set_enchantments" => self.set_enchantments(function, &mut stack),
            "enchant_randomly" => self.enchant_randomly(function, &mut stack),
            "enchant_with_levels" => self.enchant_with_levels(function, &mut stack),
            "set_custom_data" => {
                if let Some(NbtTag::Compound(tag)) = function.get("tag").and_then(nbt_predicate) {
                    update_compound(&mut stack, DataComponent::CustomData, |data| {
                        data.merge(&tag);
                    });
                }
            }
            "copy_custom_data" => {
                self.copy_custom_data(function, &mut stack);
            }
            "set_potion" => self.set_potion(function, false, &mut stack),
            "set_random_potion" => self.set_potion(function, true, &mut stack),
            "set_instrument" => {
                let options = function
                    .get("options")
                    .map(|options| names_in(options, RegistryKey::Instrument))
                    .unwrap_or_default();
                if let Some(name) = self.pick(&options) {
                    let tag = NbtTag::String(full(name).into());
                    set_tag(&mut stack, DataComponent::Instrument, &tag);
                }
            }
            "set_ominous_bottle_amplifier" => {
                let amplifier = self.int(function.get("amplifier")).unwrap_or(0);
                set_tag(
                    &mut stack,
                    DataComponent::OminousBottleAmplifier,
                    &NbtTag::Int(amplifier.clamp(0, 4)),
                );
            }
            "set_random_dyes" => self.set_random_dyes(function, &mut stack),
            "copy_name" => {
                self.copy_name(function, &mut stack);
            }
            "copy_components" => {
                self.copy_components(function, &mut stack);
            }
            "copy_state" => {
                self.copy_state(function, &mut stack);
            }
            "set_attributes" => self.set_attributes(function, &mut stack),
            "set_contents" => {
                self.set_contents(function, &mut stack);
            }
            "modify_contents" => {
                self.modify_contents(function, &mut stack);
            }
            "set_loot_table" => {
                let mut loot = NbtCompound::new();
                let table = string(function, "loot_table_id").unwrap_or_default();
                loot.put_string("loot_table", full(table));
                let seed = function.get("seed").and_then(Value::as_i64).unwrap_or(0);
                loot.put_long("seed", seed);
                set_tag(
                    &mut stack,
                    DataComponent::ContainerLoot,
                    &NbtTag::Compound(loot),
                );
            }
            "toggle_tooltips" => {
                let toggles = function.get("toggles").and_then(Value::as_object);
                update_compound(&mut stack, DataComponent::TooltipDisplay, |display| {
                    let mut hidden = into_list(display.get("hidden_components").cloned());
                    for (name, shown) in toggles.into_iter().flatten() {
                        let name = NbtTag::String(full(name).into());
                        hidden.retain(|other| *other != name);
                        if shown.as_bool() == Some(false) {
                            hidden.push(name);
                        }
                    }
                    display.put("hidden_components", NbtTag::List(hidden));
                });
            }
            "set_custom_model_data" => self.set_custom_model_data(function, &mut stack),
            "set_firework_explosion" => {
                update_compound(&mut stack, DataComponent::FireworkExplosion, |explosion| {
                    if explosion.get("shape").is_none() {
                        explosion.put_string("shape", "small_ball".to_owned());
                    }
                    let fields = [
                        ("shape", "shape"),
                        ("colors", "colors"),
                        ("fade_colors", "fade_colors"),
                        ("trail", "has_trail"),
                        ("twinkle", "has_twinkle"),
                    ];
                    copy_fields(explosion, function, &fields);
                });
            }
            "set_fireworks" => {
                update_compound(&mut stack, DataComponent::Fireworks, |fireworks| {
                    let fields = [("flight_duration", "flight_duration")];
                    copy_fields(fireworks, function, &fields);
                    if let Some(operation) = function.get("explosions") {
                        let old = into_list(fireworks.get("explosions").cloned());
                        let new = json_list(operation.get("values"));
                        let explosions = combine_lists(operation, old, new, 256);
                        fireworks.put("explosions", NbtTag::List(explosions));
                    }
                });
            }
            kind @ ("set_writable_book_pages" | "set_written_book_pages") => {
                let (component, max) = if kind == "set_writable_book_pages" {
                    (DataComponent::WritableBookContent, 100)
                } else {
                    (DataComponent::WrittenBookContent, usize::MAX)
                };
                update_compound(&mut stack, component, |book| {
                    let old = into_list(book.get("pages").cloned());
                    let pages = combine_lists(function, old, json_list(function.get("pages")), max);
                    book.put("pages", NbtTag::List(pages));
                });
            }
            "set_book_cover" => {
                update_compound(&mut stack, DataComponent::WrittenBookContent, |book| {
                    let fields = [
                        ("title", "title"),
                        ("author", "author"),
                        ("generation", "generation"),
                    ];
                    copy_fields(book, function, &fields);
                });
            }
            "set_banner_pattern" => {
                let mut layers = if flag(function, "append", false) {
                    into_list(component_tag(&stack, DataComponent::BannerPatterns))
                } else {
                    Vec::new()
                };
                layers.extend(json_list(function.get("patterns")));
                set_tag(
                    &mut stack,
                    DataComponent::BannerPatterns,
                    &NbtTag::List(layers),
                );
            }
            "fill_player_head" => {
                if stack.item == &Item::PLAYER_HEAD {
                    self.fill_player_head(function, &mut stack);
                }
            }
            "exploration_map" => {
                self.exploration_map(function, &mut stack);
            }
            kind => tracing::warn!("Unknown loot function {kind}"),
        }
        stack
    }
}

/// Applies an item modifier of a command.
#[must_use]
pub fn apply_item_modifier(
    modifier: &Value,
    stack: ItemStack,
    params: &LootContextParameters<'_>,
) -> ItemStack {
    Generator::new(params, rand::random()).apply(modifier, stack)
}

/// The vanilla tables with functions that the generated tables do not have.
pub fn vanilla_table(key: &str) -> Option<Arc<DynamicLootTable>> {
    static TABLES: LazyLock<HashMap<&'static str, Arc<DynamicLootTable>>> = LazyLock::new(|| {
        vanilla_tables::TABLES
            .iter()
            .filter_map(|(key, json)| {
                let table = crate::data::datapack::loot_table_loader::parse_loot_table(json)?;
                Some((*key, Arc::new(table)))
            })
            .collect()
    });
    TABLES.get(plain(key)).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn apply(modifier: &Value, stack: ItemStack) -> ItemStack {
        apply_item_modifier(modifier, stack, &LootContextParameters::default())
    }

    #[test]
    fn functions_change_components() {
        let result = apply(
            &json!([
                {"function": "set_name", "name": {"text": "A"}},
                {"function": "set_lore", "lore": ["a", "c"], "mode": "append"},
                {"function": "set_lore", "lore": ["b"], "mode": "insert", "offset": 1},
                {"function": "set_damage", "damage": 0.25},
                {"function": "set_enchantments", "enchantments": {"sharpness": 3, "looting": 0}},
                {"function": "set_enchantments", "enchantments": {"sharpness": 1}, "add": true},
                {"function": "set_custom_data", "tag": "{a:1b}"},
                {"function": "set_components", "components": {"!attribute_modifiers": {}}},
            ]),
            ItemStack::new(1, &Item::DIAMOND_SWORD),
        );
        assert!(result.has_custom_name());
        let lore = into_list(component_tag(&result, DataComponent::Lore));
        assert_eq!(lore.len(), 3);
        assert_eq!(result.get_damage(), 1170);
        assert!(enchantment_levels(&result) == [(&Enchantment::SHARPNESS, 4)]);
        assert!(!result.has_data_component(DataComponent::AttributeModifiers));
        let data = component_tag(&result, DataComponent::CustomData).unwrap();
        let data = data.extract_compound().unwrap();
        assert_eq!(data.get("a"), Some(&NbtTag::Byte(1)));
    }

    #[test]
    fn lists_are_combined() {
        for (operation, expected) in [
            (json!({"mode": "append"}), vec![1, 2, 3, 8, 9]),
            (json!({"mode": "replace_all"}), vec![8, 9]),
            (json!({"mode": "insert", "offset": 1}), vec![1, 8, 9, 2, 3]),
            (json!({"mode": "insert", "offset": 4}), vec![1, 2, 3]),
            (json!({"mode": "replace_section"}), vec![8, 9, 3]),
            (
                json!({"mode": "replace_section", "offset": 2, "size": 9}),
                vec![1, 2, 8, 9],
            ),
            (
                json!({"mode": "replace_section", "offset": 1, "size": 0}),
                vec![1, 8, 9, 2, 3],
            ),
        ] {
            let result = combine_lists(&operation, vec![1, 2, 3], vec![8, 9], 5);
            assert_eq!(result, expected, "{operation}");
        }
        assert_eq!(combine_lists(&json!({}), vec![1, 2], vec![3], 2), [1, 2]);
    }

    #[test]
    fn books_are_enchanted() {
        for function in [
            json!({"function": "enchant_randomly"}),
            json!({"function": "enchant_with_levels", "levels": 30}),
        ] {
            let book = apply(&function, ItemStack::new(1, &Item::BOOK));
            assert_eq!(book.item, &Item::ENCHANTED_BOOK);
            assert!(!enchantment_levels(&book).is_empty());
        }
    }

    #[test]
    fn contents_are_set_and_modified() {
        let chest = apply(
            &json!([
                {"function": "set_contents", "component": "container", "entries": [
                    {"type": "item", "name": "stone", "functions": [
                        {"function": "set_count", "count": 3},
                    ]},
                    {"type": "item", "name": "dirt"},
                ]},
                {"function": "modify_contents", "component": "container", "modifier": {
                    "function": "filtered",
                    "item_filter": {"items": "dirt"},
                    "on_pass": {"function": "discard"},
                    "on_fail": {"function": "set_count", "count": 5},
                }},
            ]),
            ItemStack::new(1, &Item::CHEST),
        );
        let items = ContentsComponent::Container.get(&chest);
        assert_eq!(items.len(), 1);
        assert_eq!((items[0].item, items[0].item_count), (&Item::STONE, 5));
    }

    #[test]
    fn every_vanilla_table_is_parsed() {
        for (key, _) in vanilla_tables::TABLES {
            assert!(vanilla_table(key).is_some(), "{key}");
        }
    }
}
