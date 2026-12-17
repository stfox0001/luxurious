#![allow(
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::cast_possible_truncation,
    clippy::missing_const_for_fn
)]

use std::sync::Arc;

use pumpkin_data::translation;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::snbt::{java_double, java_float, quote_and_escape};
use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::PermissionLvl;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::permission::{Permission, PermissionDefault, PermissionRegistry};
use pumpkin_util::text::TextComponent;
use pumpkin_util::text::color::NamedColor;

use crate::command::argument_builder::{
    ArgumentBuilder, LiteralArgumentBuilder, RequiredArgumentBuilder, argument, command, literal,
};
use crate::command::argument_types::coordinates::block_pos::BlockPosArgumentType;
use crate::command::argument_types::core::double::DoubleArgumentType;
use crate::command::argument_types::core::integer::IntegerArgumentType;
use crate::command::argument_types::entity::EntityArgumentType;
use crate::command::argument_types::entity_selector::entity_tag_to_compare;
use crate::command::argument_types::identifier::IdentifierArgumentType;
use crate::command::argument_types::nbt::{NbtCompoundArgumentType, NbtTagArgumentType};
use crate::command::argument_types::nbt_path::{
    ERROR_DATA_TOO_DEEP, NbtPath, NbtPathArgumentType, is_too_deep,
};
use crate::command::commands::compute::{
    add_context_sources, compute_float, compute_int, float_provider_argument, int_provider_argument,
};
use crate::command::context::command_context::CommandContext;
use crate::command::errors::command_syntax_error::CommandSyntaxError;
use crate::command::errors::error_types::CommandErrorType;
use crate::command::node::CommandExecutorResult;
use crate::command::node::dispatcher::CommandDispatcher;
use crate::command::suggestion::provider::{SuggestionProvider, SuggestionProviderResult};
use crate::command::suggestion::suggestions::SuggestionsBuilder;
use crate::entity::EntityBase;
use crate::server::Server;
use crate::world::World;

const DESCRIPTION: &str = "Queries or modifies NBT data of entities, blocks, and storages.";
const PERMISSION: &str = "minecraft:command.data";

pub const ERROR_MERGE_UNCHANGED: CommandErrorType<0> = CommandErrorType::new(
    translation::java::COMMANDS_DATA_MERGE_FAILED,
    translation::java::COMMANDS_DATA_MERGE_FAILED,
);

pub const ERROR_GET_NOT_NUMBER: CommandErrorType<1> = CommandErrorType::new(
    translation::java::COMMANDS_DATA_GET_INVALID,
    translation::java::COMMANDS_DATA_GET_INVALID,
);

pub const ERROR_GET_NON_EXISTENT: CommandErrorType<1> = CommandErrorType::new(
    translation::java::COMMANDS_DATA_GET_UNKNOWN,
    translation::java::COMMANDS_DATA_GET_UNKNOWN,
);

pub const ERROR_MULTIPLE_TAGS: CommandErrorType<0> = CommandErrorType::new(
    translation::java::COMMANDS_DATA_GET_MULTIPLE,
    translation::java::COMMANDS_DATA_GET_MULTIPLE,
);

pub const ERROR_EXPECTED_OBJECT: CommandErrorType<1> = CommandErrorType::new(
    translation::java::COMMANDS_DATA_MODIFY_EXPECTED_OBJECT,
    translation::java::COMMANDS_DATA_MODIFY_EXPECTED_OBJECT,
);

pub const ERROR_EXPECTED_VALUE: CommandErrorType<1> = CommandErrorType::new(
    translation::java::COMMANDS_DATA_MODIFY_EXPECTED_VALUE,
    translation::java::COMMANDS_DATA_MODIFY_EXPECTED_VALUE,
);

pub const ERROR_INVALID_SUBSTRING: CommandErrorType<2> = CommandErrorType::new(
    translation::java::COMMANDS_DATA_MODIFY_INVALID_SUBSTRING,
    translation::java::COMMANDS_DATA_MODIFY_INVALID_SUBSTRING,
);

pub const ERROR_BLOCK_INVALID: CommandErrorType<0> = CommandErrorType::new(
    translation::java::COMMANDS_DATA_BLOCK_INVALID,
    translation::java::COMMANDS_DATA_BLOCK_INVALID,
);

pub const ERROR_ENTITY_INVALID: CommandErrorType<0> = CommandErrorType::new(
    translation::java::COMMANDS_DATA_ENTITY_INVALID,
    translation::java::COMMANDS_DATA_ENTITY_INVALID,
);

/// How many levels of a tag are shown.
const MAX_DISPLAY_DEPTH: usize = 64;
const MAX_DISPLAY_LENGTH: usize = 128;

/// A tag as text with colors.
#[must_use]
pub fn snbt_colorful_display(tag: &NbtTag) -> TextComponent {
    append_tag(TextComponent::empty(), tag, 0)
}

fn append_number(result: TextComponent, number: String, suffix: &'static str) -> TextComponent {
    let result = result.add_child(TextComponent::text(number).color_named(NamedColor::Gold));
    if suffix.is_empty() {
        result
    } else {
        result.add_child(TextComponent::text(suffix).color_named(NamedColor::Red))
    }
}

fn append_array<T: ToString>(
    result: TextComponent,
    prefix: &'static str,
    values: &[T],
    suffix: &'static str,
) -> TextComponent {
    let mut result = result
        .add_text("[")
        .add_child(TextComponent::text(prefix).color_named(NamedColor::Red))
        .add_text(";");
    for (i, value) in values.iter().take(MAX_DISPLAY_LENGTH).enumerate() {
        result = append_number(result.add_text(" "), value.to_string(), suffix);
        if i + 1 != values.len() {
            result = result.add_text(",");
        }
    }
    append_folded(result, values.len() > MAX_DISPLAY_LENGTH).add_text("]")
}

fn append_folded(result: TextComponent, is_folded: bool) -> TextComponent {
    if is_folded {
        result.add_child(TextComponent::text("<...>").color_named(NamedColor::Gray))
    } else {
        result
    }
}

fn append_quoted(result: TextComponent, text: &str, color: NamedColor) -> TextComponent {
    let quoted = quote_and_escape(text);
    let quote = quoted[..1].to_owned();
    let inner = quoted[1..quoted.len() - 1].to_owned();
    result
        .add_text(quote.clone())
        .add_child(TextComponent::text(inner).color_named(color))
        .add_text(quote)
}

fn append_tag(result: TextComponent, tag: &NbtTag, depth: usize) -> TextComponent {
    match tag {
        NbtTag::End => result,
        NbtTag::Byte(value) => append_number(result, value.to_string(), "b"),
        NbtTag::Short(value) => append_number(result, value.to_string(), "s"),
        NbtTag::Int(value) => append_number(result, value.to_string(), ""),
        NbtTag::Long(value) => append_number(result, value.to_string(), "L"),
        NbtTag::Float(value) => append_number(result, java_float(*value), "f"),
        NbtTag::Double(value) => append_number(result, java_double(*value), "d"),
        NbtTag::String(value) => append_quoted(result, value, NamedColor::Green),
        NbtTag::ByteArray(values) => append_array(result, "B", values, "b"),
        NbtTag::IntArray(values) => append_array(result, "I", values, ""),
        NbtTag::LongArray(values) => append_array(result, "L", values, "L"),
        NbtTag::List(values) => {
            let mut result = result.add_text("[");
            if depth >= MAX_DISPLAY_DEPTH {
                return append_folded(result, !values.is_empty()).add_text("]");
            }
            for (i, value) in values.iter().enumerate() {
                if i != 0 {
                    result = result.add_text(", ");
                }
                result = append_tag(result, value, depth + 1);
            }
            result.add_text("]")
        }
        NbtTag::Compound(compound) => {
            let mut result = result.add_text("{");
            if depth >= MAX_DISPLAY_DEPTH {
                return append_folded(result, !compound.is_empty()).add_text("}");
            }
            let mut entries: Vec<_> = compound.child_tags.iter().collect();
            entries.sort_unstable_by_key(|(key, _)| *key);
            for (i, (key, value)) in entries.into_iter().enumerate() {
                if i != 0 {
                    result = result.add_text(", ");
                }
                let is_simple = !key.is_empty()
                    && key
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'));
                result = if is_simple {
                    let key = TextComponent::text(key.to_string());
                    result.add_child(key.color_named(NamedColor::Aqua))
                } else {
                    append_quoted(result, key, NamedColor::Aqua)
                };
                result = append_tag(result.add_text(": "), value, depth + 1);
            }
            result.add_text("}")
        }
    }
}

pub trait DataAccessor: Send + Sync {
    fn set_data(&self, data: &NbtCompound) -> Result<(), CommandSyntaxError>;
    /// `data` is the full snapshot without the `removed` top-level keys.
    fn remove_data(
        &self,
        data: &NbtCompound,
        _removed: &[Box<str>],
    ) -> Result<(), CommandSyntaxError> {
        self.set_data(data)
    }
    fn get_data(&self) -> Result<NbtCompound, CommandSyntaxError>;
    fn get_modified_success(&self) -> TextComponent;
    fn get_print_success(&self, data: &NbtTag) -> TextComponent;
    fn get_print_scaled_success(&self, path: &NbtPath, scale: f64, value: i32) -> TextComponent;
}

pub struct EntityDataAccessor {
    entity: Arc<dyn EntityBase>,
}

impl EntityDataAccessor {
    #[must_use]
    pub fn new(entity: Arc<dyn EntityBase>) -> Self {
        Self { entity }
    }
}

impl DataAccessor for EntityDataAccessor {
    fn set_data(&self, tag: &NbtCompound) -> Result<(), CommandSyntaxError> {
        if self.entity.get_player().is_some() {
            return Err(ERROR_ENTITY_INVALID.create_without_context());
        }
        self.entity.read_nbt_non_mut(tag);
        Ok(())
    }

    fn remove_data(
        &self,
        data: &NbtCompound,
        removed: &[Box<str>],
    ) -> Result<(), CommandSyntaxError> {
        self.set_data(data)?;
        self.entity.remove_nbt(removed);
        Ok(())
    }

    fn get_data(&self) -> Result<NbtCompound, CommandSyntaxError> {
        Ok(entity_tag_to_compare(&*self.entity))
    }

    fn get_modified_success(&self) -> TextComponent {
        TextComponent::translate_cross(
            translation::java::COMMANDS_DATA_ENTITY_MODIFIED,
            translation::java::COMMANDS_DATA_ENTITY_MODIFIED,
            [self.entity.get_display_name()],
        )
    }

    fn get_print_success(&self, data: &NbtTag) -> TextComponent {
        TextComponent::translate_cross(
            translation::java::COMMANDS_DATA_ENTITY_QUERY,
            translation::java::COMMANDS_DATA_ENTITY_QUERY,
            [self.entity.get_display_name(), snbt_colorful_display(data)],
        )
    }

    fn get_print_scaled_success(&self, path: &NbtPath, scale: f64, value: i32) -> TextComponent {
        TextComponent::translate_cross(
            translation::java::COMMANDS_DATA_ENTITY_GET,
            translation::java::COMMANDS_DATA_ENTITY_GET,
            [
                TextComponent::text(path.as_str().to_string()),
                self.entity.get_display_name(),
                TextComponent::text(format!("{scale:.2}")),
                TextComponent::text(value.to_string()),
            ],
        )
    }
}

pub struct BlockDataAccessor {
    pos: BlockPos,
    world: Arc<World>,
}

impl BlockDataAccessor {
    pub fn new(pos: BlockPos, world: Arc<World>) -> Result<Self, CommandSyntaxError> {
        if world.get_block_entity(&pos).is_none() {
            return Err(ERROR_BLOCK_INVALID.create_without_context());
        }
        Ok(Self { pos, world })
    }
}

impl DataAccessor for BlockDataAccessor {
    fn set_data(&self, tag: &NbtCompound) -> Result<(), CommandSyntaxError> {
        if self.world.load_block_entity_nbt(self.pos, tag).is_some() {
            self.world.flush_block_updates();
            Ok(())
        } else {
            Err(ERROR_BLOCK_INVALID.create_without_context())
        }
    }

    fn get_data(&self) -> Result<NbtCompound, CommandSyntaxError> {
        self.world.get_block_entity(&self.pos).map_or_else(
            || Err(ERROR_BLOCK_INVALID.create_without_context()),
            |block_entity| {
                let mut nbt = NbtCompound::new();
                block_entity.write_internal(&mut nbt);
                Ok(nbt)
            },
        )
    }

    fn get_modified_success(&self) -> TextComponent {
        TextComponent::translate_cross(
            translation::java::COMMANDS_DATA_BLOCK_MODIFIED,
            translation::java::COMMANDS_DATA_BLOCK_MODIFIED,
            [
                TextComponent::text(self.pos.0.x.to_string()),
                TextComponent::text(self.pos.0.y.to_string()),
                TextComponent::text(self.pos.0.z.to_string()),
            ],
        )
    }

    fn get_print_success(&self, data: &NbtTag) -> TextComponent {
        TextComponent::translate_cross(
            translation::java::COMMANDS_DATA_BLOCK_QUERY,
            translation::java::COMMANDS_DATA_BLOCK_QUERY,
            [
                TextComponent::text(self.pos.0.x.to_string()),
                TextComponent::text(self.pos.0.y.to_string()),
                TextComponent::text(self.pos.0.z.to_string()),
                snbt_colorful_display(data),
            ],
        )
    }

    fn get_print_scaled_success(&self, path: &NbtPath, scale: f64, value: i32) -> TextComponent {
        TextComponent::translate_cross(
            translation::java::COMMANDS_DATA_BLOCK_GET,
            translation::java::COMMANDS_DATA_BLOCK_GET,
            [
                TextComponent::text(path.as_str().to_string()),
                TextComponent::text(format!("{}", self.pos.0.x)),
                TextComponent::text(format!("{}", self.pos.0.y)),
                TextComponent::text(format!("{}", self.pos.0.z)),
                TextComponent::text(format!("{scale:.2}")),
                TextComponent::text(value.to_string()),
            ],
        )
    }
}

pub struct StorageDataAccessor {
    id: String,
    server: Arc<Server>,
}

impl StorageDataAccessor {
    #[must_use]
    pub fn new(id: String, server: Arc<Server>) -> Self {
        Self { id, server }
    }
}

impl DataAccessor for StorageDataAccessor {
    fn set_data(&self, tag: &NbtCompound) -> Result<(), CommandSyntaxError> {
        let mut storage = self
            .server
            .command_storage
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        storage.insert(self.id.clone(), tag.clone());
        Ok(())
    }

    fn get_data(&self) -> Result<NbtCompound, CommandSyntaxError> {
        let storage = self
            .server
            .command_storage
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(storage.get(&self.id).cloned().unwrap_or_default())
    }

    fn get_modified_success(&self) -> TextComponent {
        TextComponent::translate_cross(
            translation::java::COMMANDS_DATA_STORAGE_MODIFIED,
            translation::java::COMMANDS_DATA_STORAGE_MODIFIED,
            [TextComponent::text(self.id.clone())],
        )
    }

    fn get_print_success(&self, data: &NbtTag) -> TextComponent {
        TextComponent::translate_cross(
            translation::java::COMMANDS_DATA_STORAGE_QUERY,
            translation::java::COMMANDS_DATA_STORAGE_QUERY,
            [
                TextComponent::text(self.id.clone()),
                snbt_colorful_display(data),
            ],
        )
    }

    fn get_print_scaled_success(&self, path: &NbtPath, scale: f64, value: i32) -> TextComponent {
        TextComponent::translate_cross(
            translation::java::COMMANDS_DATA_STORAGE_GET,
            translation::java::COMMANDS_DATA_STORAGE_GET,
            [
                TextComponent::text(path.as_str().to_string()),
                TextComponent::text(self.id.clone()),
                TextComponent::text(format!("{scale:.2}")),
                TextComponent::text(value.to_string()),
            ],
        )
    }
}

pub fn get_single_tag(
    path: &NbtPath,
    accessor: &dyn DataAccessor,
) -> Result<NbtTag, CommandSyntaxError> {
    let mut tags = path.get(&NbtTag::Compound(accessor.get_data()?))?;
    if tags.len() > 1 {
        return Err(ERROR_MULTIPLE_TAGS.create_without_context());
    }
    Ok(tags.pop().unwrap_or(NbtTag::End))
}

#[must_use]
pub fn tag_as_double(tag: &NbtTag) -> Option<f64> {
    match *tag {
        NbtTag::Byte(value) => Some(value.into()),
        NbtTag::Short(value) => Some(value.into()),
        NbtTag::Int(value) => Some(value.into()),
        NbtTag::Long(value) => Some(value as f64),
        NbtTag::Float(value) => Some(value.into()),
        NbtTag::Double(value) => Some(value),
        _ => None,
    }
}

fn tag_as_text(tag: &NbtTag) -> Result<String, CommandSyntaxError> {
    match tag {
        NbtTag::String(value) => Ok(value.to_string()),
        _ if tag_as_double(tag).is_some() => Ok(tag.to_string()),
        _ => Err(ERROR_EXPECTED_VALUE.create_without_context(TextComponent::text(tag.to_string()))),
    }
}

/// A part of a string. Indices count UTF-16 units, negative ones from the end.
fn substring(input: &str, start: i32, end: Option<i32>) -> Result<String, CommandSyntaxError> {
    let units: Vec<u16> = input.encode_utf16().collect();
    let len = units.len() as i32;
    let offset = |index: i32| if index >= 0 { index } else { len + index };
    let start = offset(start);
    let end = end.map_or(len, offset);
    if start >= 0 && end <= len && start <= end {
        Ok(String::from_utf16_lossy(
            &units[start as usize..end as usize],
        ))
    } else {
        Err(ERROR_INVALID_SUBSTRING.create_without_context(
            TextComponent::text(start.to_string()),
            TextComponent::text(end.to_string()),
        ))
    }
}

struct StorageSuggestionProvider;

impl SuggestionProvider for StorageSuggestionProvider {
    fn suggest(
        &self,
        context: &CommandContext,
        mut builder: SuggestionsBuilder,
    ) -> SuggestionProviderResult {
        let storage = context
            .server()
            .command_storage
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for id in storage.keys() {
            builder = builder.filter_and_suggest_one(id.clone());
        }
        drop(storage);
        builder.build()
    }
}

/// What has data: the branches `entity`, `block` and `storage` of a command.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TargetKind {
    Entity,
    Block,
    Storage,
}

impl TargetKind {
    pub const ALL: [Self; 3] = [Self::Entity, Self::Block, Self::Storage];

    /// The branch, with the argument that `access` reads. `children` adds what comes after it.
    pub fn branch(
        self,
        argument_name: &'static str,
        children: impl FnOnce(RequiredArgumentBuilder) -> RequiredArgumentBuilder,
    ) -> LiteralArgumentBuilder {
        let (name, target) = match self {
            Self::Entity => (
                "entity",
                argument(argument_name, EntityArgumentType::Entity),
            ),
            Self::Block => ("block", argument(argument_name, BlockPosArgumentType)),
            Self::Storage => (
                "storage",
                argument(argument_name, IdentifierArgumentType).suggests(StorageSuggestionProvider),
            ),
        };
        literal(name).then(children(target))
    }

    pub fn access(
        self,
        context: &CommandContext,
        argument_name: &str,
    ) -> Result<Box<dyn DataAccessor>, CommandSyntaxError> {
        Ok(match self {
            Self::Entity => Box::new(EntityDataAccessor::new(EntityArgumentType::get_entity(
                context,
                argument_name,
            )?)),
            Self::Block => Box::new(BlockDataAccessor::new(
                BlockPosArgumentType::get_loaded_block_pos(context, argument_name)?,
                context.world().clone(),
            )?),
            Self::Storage => Box::new(StorageDataAccessor::new(
                context
                    .get_argument::<pumpkin_util::identifier::Identifier>(argument_name)?
                    .to_string(),
                context.server().clone(),
            )),
        })
    }
}

fn execute_get(context: &CommandContext, target: TargetKind) -> CommandExecutorResult {
    let accessor = target.access(context, "target")?;
    let data = NbtTag::Compound(accessor.get_data()?);
    context
        .source
        .send_feedback(accessor.get_print_success(&data), false);
    Ok(1)
}

fn execute_get_path(context: &CommandContext, target: TargetKind) -> CommandExecutorResult {
    let accessor = target.access(context, "target")?;
    let path = NbtPathArgumentType::get(context, "path")?;
    let tag = get_single_tag(path, accessor.as_ref())?;
    let result = match &tag {
        NbtTag::ByteArray(array) => array.len() as i32,
        NbtTag::IntArray(array) => array.len() as i32,
        NbtTag::LongArray(array) => array.len() as i32,
        NbtTag::List(list) => list.len() as i32,
        NbtTag::Compound(compound) => compound.child_tags.len() as i32,
        NbtTag::String(value) => value.encode_utf16().count() as i32,
        _ => match tag_as_double(&tag) {
            Some(value) => value.floor() as i32,
            None => {
                return Err(ERROR_GET_NON_EXISTENT
                    .create_without_context(TextComponent::text(path.as_str().to_owned())));
            }
        },
    };
    context
        .source
        .send_feedback(accessor.get_print_success(&tag), false);
    Ok(result)
}

fn execute_get_scaled(context: &CommandContext, target: TargetKind) -> CommandExecutorResult {
    let accessor = target.access(context, "target")?;
    let path = NbtPathArgumentType::get(context, "path")?;
    let scale = DoubleArgumentType::get(context, "scale")?;
    let Some(value) = tag_as_double(&get_single_tag(path, accessor.as_ref())?) else {
        return Err(ERROR_GET_NOT_NUMBER
            .create_without_context(TextComponent::text(path.as_str().to_owned())));
    };
    let result = (value * scale).floor() as i32;
    context.source.send_feedback(
        accessor.get_print_scaled_success(path, scale, result),
        false,
    );
    Ok(result)
}

fn execute_merge(context: &CommandContext, target: TargetKind) -> CommandExecutorResult {
    let accessor = target.access(context, "target")?;
    let nbt = NbtCompoundArgumentType::get(context, "nbt")?;
    let old = accessor.get_data()?;
    if is_too_deep(&NbtTag::Compound(nbt.clone()), 0) {
        return Err(ERROR_DATA_TOO_DEEP.create_without_context());
    }
    let mut updated = old.clone();
    updated.merge(nbt);
    if old == updated {
        return Err(ERROR_MERGE_UNCHANGED.create_without_context());
    }
    accessor.set_data(&updated)?;
    context
        .source
        .send_feedback(accessor.get_modified_success(), true);
    Ok(1)
}

/// Writes changed data. Keys that are gone are named, as loading data does not reset them.
fn write_changed(
    context: &CommandContext,
    accessor: &dyn DataAccessor,
    old: NbtCompound,
    new: NbtTag,
) -> Result<(), CommandSyntaxError> {
    let NbtTag::Compound(new) = new else {
        return Err(ERROR_MERGE_UNCHANGED.create_without_context());
    };
    let removed: Vec<Box<str>> = old
        .child_tags
        .into_keys()
        .filter(|key| !new.child_tags.contains_key(key))
        .collect();
    if removed.is_empty() {
        accessor.set_data(&new)?;
    } else {
        accessor.remove_data(&new, &removed)?;
    }
    context
        .source
        .send_feedback(accessor.get_modified_success(), true);
    Ok(())
}

fn execute_remove(context: &CommandContext, target: TargetKind) -> CommandExecutorResult {
    let accessor = target.access(context, "target")?;
    let path = NbtPathArgumentType::get(context, "path")?;
    let old = accessor.get_data()?;
    let mut root = NbtTag::Compound(old.clone());
    let count = path.remove(&mut root);
    if count == 0 {
        return Err(ERROR_MERGE_UNCHANGED.create_without_context());
    }
    write_changed(context, accessor.as_ref(), old, root)?;
    Ok(count)
}

#[derive(Clone, Copy)]
enum ModifyMode {
    Insert,
    Prepend,
    Append,
    Set,
    Merge,
}

impl ModifyMode {
    fn apply(
        self,
        context: &CommandContext,
        root: &mut NbtTag,
        path: &NbtPath,
        source: &[NbtTag],
    ) -> CommandExecutorResult {
        match self {
            Self::Insert => path.insert(IntegerArgumentType::get(context, "index")?, root, source),
            Self::Prepend => path.insert(0, root, source),
            Self::Append => path.insert(-1, root, source),
            Self::Set => path.set(root, source.last().unwrap_or(&NbtTag::End)),
            Self::Merge => {
                let expected_object = |tag: &NbtTag| {
                    ERROR_EXPECTED_OBJECT
                        .create_without_context(TextComponent::text(tag.to_string()))
                };
                let mut combined = NbtCompound::new();
                for tag in source {
                    if is_too_deep(tag, 0) {
                        return Err(ERROR_DATA_TOO_DEEP.create_without_context());
                    }
                    let NbtTag::Compound(compound) = tag else {
                        return Err(expected_object(tag));
                    };
                    combined.merge(compound);
                }
                let mut changed = 0;
                for target in path.get_or_create(root, &|| NbtCompound::new().into())? {
                    let NbtTag::Compound(target) = target else {
                        return Err(expected_object(target));
                    };
                    let old = target.clone();
                    target.merge(&combined);
                    changed += i32::from(old != *target);
                }
                Ok(changed)
            }
        }
    }
}

fn execute_modify(
    context: &CommandContext,
    target: TargetKind,
    mode: ModifyMode,
    source: &[NbtTag],
) -> CommandExecutorResult {
    let accessor = target.access(context, "target")?;
    let path = NbtPathArgumentType::get(context, "targetPath")?;
    let old = accessor.get_data()?;
    let mut root = NbtTag::Compound(old.clone());
    let result = mode.apply(context, &mut root, path, source)?;
    if result == 0 {
        return Err(ERROR_MERGE_UNCHANGED.create_without_context());
    }
    write_changed(context, accessor.as_ref(), old, root)?;
    Ok(result)
}

fn source_data(
    context: &CommandContext,
    source: TargetKind,
    has_path: bool,
) -> Result<Vec<NbtTag>, CommandSyntaxError> {
    let data = NbtTag::Compound(source.access(context, "source")?.get_data()?);
    if has_path {
        NbtPathArgumentType::get(context, "sourcePath")?.get(&data)
    } else {
        Ok(vec![data])
    }
}

/// `arguments` is how many of the arguments `sourcePath`, `start` and `end` were given.
fn execute_modify_string(
    context: &CommandContext,
    target: TargetKind,
    mode: ModifyMode,
    source: TargetKind,
    arguments: usize,
) -> CommandExecutorResult {
    let mut texts = source_data(context, source, arguments > 0)?
        .iter()
        .map(tag_as_text)
        .collect::<Result<Vec<_>, _>>()?;
    if arguments > 1 {
        let start = IntegerArgumentType::get(context, "start")?;
        let end = (arguments > 2)
            .then(|| IntegerArgumentType::get(context, "end"))
            .transpose()?;
        for text in &mut texts {
            *text = substring(text, start, end)?;
        }
    }
    let source: Vec<_> = texts
        .into_iter()
        .map(|text| NbtTag::String(text.into()))
        .collect();
    execute_modify(context, target, mode, &source)
}

/// Adds the sources of values to a kind of change.
fn modify_sources<B: ArgumentBuilder>(node: B, target: TargetKind, mode: ModifyMode) -> B {
    let mut from = literal("from");
    let mut string = literal("string");
    for source in TargetKind::ALL {
        let data = move |has_path| {
            move |context: &CommandContext| {
                let source = source_data(context, source, has_path)?;
                execute_modify(context, target, mode, &source)
            }
        };
        from = from.then(source.branch("source", |node| {
            node.executes(data(false))
                .then(argument("sourcePath", NbtPathArgumentType).executes(data(true)))
        }));
        let text = move |arguments| {
            move |context: &CommandContext| {
                execute_modify_string(context, target, mode, source, arguments)
            }
        };
        string = string.then(source.branch("source", |node| {
            node.executes(text(0)).then(
                argument("sourcePath", NbtPathArgumentType)
                    .executes(text(1))
                    .then(
                        argument("start", IntegerArgumentType::any())
                            .executes(text(2))
                            .then(argument("end", IntegerArgumentType::any()).executes(text(3))),
                    ),
            )
        }));
    }
    let compute = add_context_sources(literal("compute"), |node, context_source| {
        let float =
            float_provider_argument("provider").executes(move |context: &CommandContext| {
                let value = compute_float(context, context_source, "provider")?;
                execute_modify(context, target, mode, &[NbtTag::Float(value)])
            });
        let integer =
            int_provider_argument("provider").executes(move |context: &CommandContext| {
                let value = compute_int(context, context_source, "provider")?;
                execute_modify(context, target, mode, &[NbtTag::Int(value)])
            });
        node.then(literal("float").then(float))
            .then(literal("integer").then(integer))
    });
    let value = argument("value", NbtTagArgumentType).executes(move |context: &CommandContext| {
        let value = NbtTagArgumentType::get(context, "value")?;
        execute_modify(context, target, mode, std::slice::from_ref(value))
    });
    node.then(from)
        .then(string)
        .then(compute)
        .then(literal("value").then(value))
}

fn modify_path(target: TargetKind) -> RequiredArgumentBuilder {
    let index = argument("index", IntegerArgumentType::any());
    let simple = |name, mode| modify_sources(literal(name), target, mode);
    argument("targetPath", NbtPathArgumentType)
        .then(literal("insert").then(modify_sources(index, target, ModifyMode::Insert)))
        .then(simple("prepend", ModifyMode::Prepend))
        .then(simple("append", ModifyMode::Append))
        .then(simple("set", ModifyMode::Set))
        .then(simple("merge", ModifyMode::Merge))
}

pub fn register(dispatcher: &mut CommandDispatcher, registry: &PermissionRegistry) {
    registry.register_permission_or_panic(Permission::new(
        PERMISSION,
        DESCRIPTION,
        PermissionDefault::Op(PermissionLvl::Two),
    ));

    let mut merge = literal("merge");
    let mut get = literal("get");
    let mut remove = literal("remove");
    let mut modify = literal("modify");
    for target in TargetKind::ALL {
        merge = merge.then(target.branch("target", |node| {
            node.then(
                argument("nbt", NbtCompoundArgumentType)
                    .executes(move |context: &CommandContext| execute_merge(context, target)),
            )
        }));
        get = get.then(target.branch("target", |node| {
            let scale = argument("scale", DoubleArgumentType::any())
                .executes(move |context: &CommandContext| execute_get_scaled(context, target));
            let path = argument("path", NbtPathArgumentType)
                .executes(move |context: &CommandContext| execute_get_path(context, target));
            node.executes(move |context: &CommandContext| execute_get(context, target))
                .then(path.then(scale))
        }));
        remove = remove.then(target.branch("target", |node| {
            node.then(
                argument("path", NbtPathArgumentType)
                    .executes(move |context: &CommandContext| execute_remove(context, target)),
            )
        }));
        modify = modify.then(target.branch("target", |node| node.then(modify_path(target))));
    }
    dispatcher.register(
        command("data", DESCRIPTION)
            .requires(PERMISSION)
            .then(merge)
            .then(get)
            .then(remove)
            .then(modify),
    );
}
