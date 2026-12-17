use std::sync::Arc;

use pumpkin_command::argument_types::FromStringReader;
use pumpkin_data::slot_ranges::{SLOT_RANGE_ALL_NAMES, get_slot_range};
use pumpkin_data::translation;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::identifier::Identifier;
use pumpkin_util::text::TextComponent;
use serde_json::{Value, json};

use crate::command::CommandSource;
use crate::command::argument_types::argument_type::{ArgumentType, JavaClientArgumentType};
use crate::command::context::command_context::CommandContext;
use crate::command::errors::command_syntax_error::CommandSyntaxError;
use crate::command::errors::error_types::CommandErrorType;
use crate::command::snbt::SnbtParser;
use crate::command::string_reader::StringReader;
use crate::command::suggestion::suggestions::{Suggestions, SuggestionsBuilder};
use crate::server::Server;

pub const ERROR_NO_SUCH_ELEMENT: CommandErrorType<2> = CommandErrorType::new(
    translation::java::ARGUMENT_RESOURCE_OR_ID_NO_SUCH_ELEMENT,
    translation::java::ARGUMENT_RESOURCE_OR_ID_NO_SUCH_ELEMENT,
);

/// A value of a data pack registry: the id of one, or the value itself as SNBT.
#[derive(Clone, Debug)]
pub struct LootResource {
    pub id: Option<Identifier>,
    pub value: Arc<Value>,
    slot_range: Option<String>,
}

impl LootResource {
    /// The name for messages. A slot range has its own.
    #[must_use]
    pub fn name(&self) -> Option<String> {
        self.slot_range
            .clone()
            .or_else(|| self.id.as_ref().map(ToString::to_string))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LootResourceArgumentType {
    Predicate,
    ItemModifier,
    SlotSource,
}

impl LootResourceArgumentType {
    const fn registry(self) -> &'static str {
        match self {
            Self::Predicate => "minecraft:predicate",
            Self::ItemModifier => "minecraft:item_modifier",
            Self::SlotSource => "minecraft:slot_source",
        }
    }

    fn find(self, server: &Server, id: &str) -> Option<Value> {
        let datapacks = &server.datapack_manager;
        match self {
            Self::Predicate => datapacks
                .get_predicate(id)
                .or_else(|| pumpkin_data::loot_table::get_loot_predicate(id).cloned()),
            Self::ItemModifier => datapacks.get_item_modifier(id),
            Self::SlotSource => datapacks.get_slot_source(id),
        }
    }

    fn parse_with_server(
        self,
        reader: &mut StringReader,
        server: Option<&Server>,
    ) -> Result<LootResource, CommandSyntaxError> {
        if self == Self::SlotSource {
            let start = reader.cursor();
            reader.read_until_space();
            let name = reader.string()[start..reader.cursor()].to_owned();
            if get_slot_range(&name).is_some() {
                return Ok(LootResource {
                    id: None,
                    value: Arc::new(json!({"type": "slot_range", "slots": name})),
                    slot_range: Some(name),
                });
            }
            reader.set_cursor(start);
        }
        let is_id = reader
            .peek()
            .is_some_and(|c| Identifier::is_valid_char(c) || c == ':');
        if !is_id {
            let tag = SnbtParser::parse_for_commands(reader)?;
            return Ok(LootResource {
                id: None,
                value: Arc::new(nbt_to_json(&tag)),
                slot_range: None,
            });
        }
        let id = Identifier::from_reader(reader)?;
        let value = server.map_or(Some(Value::Null), |server| {
            self.find(server, &id.to_string())
        });
        let Some(value) = value else {
            return Err(ERROR_NO_SUCH_ELEMENT.create(
                reader,
                TextComponent::text(id.to_string()),
                TextComponent::text(self.registry()),
            ));
        };
        Ok(LootResource {
            id: Some(id),
            value: Arc::new(value),
            slot_range: None,
        })
    }

    pub fn get(context: &CommandContext, name: &str) -> Result<LootResource, CommandSyntaxError> {
        context.get_argument::<LootResource>(name).cloned()
    }
}

impl ArgumentType<CommandSource> for LootResourceArgumentType {
    type Item = LootResource;

    fn parse(&self, reader: &mut StringReader) -> Result<Self::Item, CommandSyntaxError> {
        self.parse_with_server(reader, None)
    }

    fn parse_with_source(
        &self,
        reader: &mut StringReader,
        source: &CommandSource,
    ) -> Result<Self::Item, CommandSyntaxError> {
        self.parse_with_server(reader, source.server.as_deref())
    }

    fn client_side_parser(&self) -> JavaClientArgumentType {
        match self {
            Self::Predicate => JavaClientArgumentType::LootPredicate,
            Self::ItemModifier => JavaClientArgumentType::LootModifier,
            Self::SlotSource => JavaClientArgumentType::SlotSource,
        }
    }

    fn list_suggestions(
        &self,
        context: &CommandContext,
        builder: SuggestionsBuilder,
    ) -> Suggestions {
        let datapacks = &context.server().datapack_manager;
        let ids = match self {
            Self::Predicate => datapacks.get_predicate_ids(),
            Self::ItemModifier => datapacks.get_item_modifier_ids(),
            Self::SlotSource => datapacks.get_slot_source_ids(),
        };
        let builder = if *self == Self::SlotSource {
            builder.filter_and_suggest(&SLOT_RANGE_ALL_NAMES)
        } else {
            builder
        };
        builder.filter_and_suggest_iter(ids).build()
    }

    fn examples(&self) -> Vec<String> {
        examples!("foo", "foo:bar", "012", "{}", "true")
    }
}

/// The JSON form of a tag. NBT has no booleans, so that the bytes 0 and 1 become them.
#[must_use]
pub fn nbt_to_json(tag: &NbtTag) -> Value {
    match tag {
        NbtTag::End => Value::Null,
        NbtTag::Byte(0) => Value::Bool(false),
        NbtTag::Byte(1) => Value::Bool(true),
        NbtTag::Byte(value) => Value::from(*value),
        NbtTag::Short(value) => Value::from(*value),
        NbtTag::Int(value) => Value::from(*value),
        NbtTag::Long(value) => Value::from(*value),
        NbtTag::Float(value) => Value::from(*value),
        NbtTag::Double(value) => Value::from(*value),
        NbtTag::String(value) => Value::from(value.to_string()),
        NbtTag::ByteArray(values) => values.iter().map(|value| Value::from(*value)).collect(),
        NbtTag::IntArray(values) => values.iter().map(|value| Value::from(*value)).collect(),
        NbtTag::LongArray(values) => values.iter().map(|value| Value::from(*value)).collect(),
        NbtTag::List(values) => values.iter().map(nbt_to_json).collect(),
        NbtTag::Compound(compound) => compound
            .child_tags
            .iter()
            .map(|(key, value)| {
                // These keep the types of their tags, which JSON cannot express.
                let is_nbt = matches!(
                    key.strip_prefix("minecraft:").unwrap_or(key),
                    "custom_data" | "nbt" | "tag"
                );
                let value = if is_nbt && matches!(value, NbtTag::Compound(_)) {
                    Value::from(value.to_string())
                } else {
                    nbt_to_json(value)
                };
                (key.to_string(), value)
            })
            .collect(),
    }
}
