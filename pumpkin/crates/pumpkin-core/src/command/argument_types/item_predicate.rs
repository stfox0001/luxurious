use std::sync::Arc;

use pumpkin_command::argument_types::FromStringReader;
use pumpkin_data::data_component::DataComponent;
use pumpkin_data::data_component_impl::{DataComponentImpl, read_data};
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::tag::{RegistryKey, get_tag_ids};
use pumpkin_data::translation;
use pumpkin_util::identifier::Identifier;
use pumpkin_util::text::TextComponent;
use serde_json::Value;

use crate::command::CommandSource;
use crate::command::argument_types::argument_type::{ArgumentType, JavaClientArgumentType};
use crate::command::argument_types::item::{ERROR_MALFORMED_COMPONENT, ERROR_UNKNOWN_COMPONENT};
use crate::command::argument_types::loot_resource::nbt_to_json;
use crate::command::context::command_context::CommandContext;
use crate::command::errors::command_syntax_error::CommandSyntaxError;
use crate::command::errors::error_types::CommandErrorType;
use crate::command::snbt::SnbtParser;
use crate::command::string_reader::StringReader;
use crate::world::loot::{COMPONENT_PREDICATES, integer_matches, match_component};

pub const ERROR_UNKNOWN_ITEM: CommandErrorType<1> = CommandErrorType::new(
    translation::java::ARGUMENT_ITEM_ID_INVALID,
    translation::java::ARGUMENT_ITEM_ID_INVALID,
);

pub const ERROR_UNKNOWN_TAG: CommandErrorType<1> = CommandErrorType::new(
    translation::java::ARGUMENTS_ITEM_TAG_UNKNOWN,
    translation::java::ARGUMENTS_ITEM_TAG_UNKNOWN,
);

const ERROR_UNKNOWN_PREDICATE: CommandErrorType<1> = CommandErrorType::new(
    translation::java::ARGUMENTS_ITEM_PREDICATE_UNKNOWN,
    translation::java::ARGUMENTS_ITEM_PREDICATE_UNKNOWN,
);

const ERROR_MALFORMED_PREDICATE: CommandErrorType<2> = CommandErrorType::new(
    translation::java::ARGUMENTS_ITEM_PREDICATE_MALFORMED,
    translation::java::ARGUMENTS_ITEM_PREDICATE_MALFORMED,
);

enum ItemType {
    Any,
    Item(&'static Item),
    Tag(&'static [u16]),
}

enum Test {
    Always,
    Count(Value),
    Has(DataComponent),
    Equals(DataComponent, Box<dyn DataComponentImpl>),
    Predicate(String, Value),
}

struct Condition {
    test: Test,
    negated: bool,
}

impl Condition {
    fn test(&self, stack: &ItemStack) -> bool {
        let matches = match &self.test {
            Test::Always => true,
            Test::Count(bounds) => integer_matches(i32::from(stack.item_count), bounds),
            Test::Has(component) => stack.has_data_component(*component),
            Test::Equals(component, expected) => stack
                .get_data_component_by_id(*component)
                .is_some_and(|actual| actual.equal(expected.as_ref())),
            Test::Predicate(kind, value) => match_component(stack, kind, value),
        };
        matches != self.negated
    }
}

/// An item, a tag or `*`, and conditions of which each is a list of alternatives.
#[derive(Clone)]
pub struct ItemPredicate {
    item_type: Arc<ItemType>,
    conditions: Arc<[Vec<Condition>]>,
}

impl ItemPredicate {
    /// The predicate that every item matches.
    #[must_use]
    pub fn any() -> Self {
        Self {
            item_type: Arc::new(ItemType::Any),
            conditions: Arc::default(),
        }
    }

    #[must_use]
    pub fn test(&self, stack: &ItemStack) -> bool {
        let item = if stack.is_empty() {
            &Item::AIR
        } else {
            stack.item
        };
        let type_matches = match &*self.item_type {
            ItemType::Any => true,
            ItemType::Item(expected) => item.id == expected.id,
            ItemType::Tag(ids) => ids.contains(&item.id),
        };
        type_matches
            && self
                .conditions
                .iter()
                .all(|alternatives| alternatives.iter().any(|condition| condition.test(stack)))
    }
}

fn read_item_type(reader: &mut StringReader) -> Result<ItemType, CommandSyntaxError> {
    match reader.peek() {
        Some('*') => {
            reader.skip();
            Ok(ItemType::Any)
        }
        Some('#') => {
            reader.skip();
            let start = reader.cursor();
            let id = Identifier::from_reader(reader)?.to_string();
            get_tag_ids(RegistryKey::Item, &id)
                .map(ItemType::Tag)
                .ok_or_else(|| {
                    reader.set_cursor(start);
                    ERROR_UNKNOWN_TAG.create(reader, TextComponent::text(id))
                })
        }
        _ => {
            let start = reader.cursor();
            let id = Identifier::from_reader(reader)?.to_string();
            Item::from_registry_key(&id)
                .map(ItemType::Item)
                .ok_or_else(|| {
                    reader.set_cursor(start);
                    ERROR_UNKNOWN_ITEM.create(reader, TextComponent::text(id))
                })
        }
    }
}

fn is_int_bounds(value: &Value) -> bool {
    value.is_i64()
        || value.as_object().is_some_and(|bounds| {
            bounds
                .iter()
                .all(|(key, value)| !matches!(key.as_str(), "min" | "max") || value.is_i64())
        })
}

fn read_condition(reader: &mut StringReader) -> Result<Condition, CommandSyntaxError> {
    reader.skip_whitespace();
    let negated = reader.peek() == Some('!');
    if negated {
        reader.skip();
        reader.skip_whitespace();
    }
    let start = reader.cursor();
    let id = Identifier::from_reader(reader)?.to_string();
    reader.skip_whitespace();
    let is_count = id == "minecraft:count";
    let component = DataComponent::try_from_name(&id);
    let operator = reader.peek().filter(|c| matches!(c, '=' | '~'));
    if operator == Some('~') {
        let kind = id.strip_prefix("minecraft:").unwrap_or(&id);
        if !is_count && component.is_none() && !COMPONENT_PREDICATES.contains(&kind) {
            reader.set_cursor(start);
            return Err(ERROR_UNKNOWN_PREDICATE.create(reader, TextComponent::text(id)));
        }
    } else if !is_count && component.is_none() {
        reader.set_cursor(start);
        return Err(ERROR_UNKNOWN_COMPONENT.create(reader, TextComponent::text(id)));
    }

    let Some(operator) = operator else {
        let test = component.map_or(Test::Always, Test::Has);
        return Ok(Condition { test, negated });
    };
    reader.skip();
    reader.skip_whitespace();
    let value_start = reader.cursor();
    let tag = SnbtParser::parse_for_commands(reader)?;
    let text = reader.string()[value_start..reader.cursor()].to_owned();
    let malformed = if operator == '~' {
        &ERROR_MALFORMED_PREDICATE
    } else {
        &ERROR_MALFORMED_COMPONENT
    };
    let test = if is_count {
        // The type of a number does not matter here, so that a byte is no boolean.
        let value = match &tag {
            pumpkin_nbt::tag::NbtTag::Byte(value) => Value::from(*value),
            _ => nbt_to_json(&tag),
        };
        is_int_bounds(&value).then_some(Test::Count(value))
    } else if operator == '~' {
        // Custom data is compared with the types of its tags.
        let value = if id == "minecraft:custom_data"
            && matches!(tag, pumpkin_nbt::tag::NbtTag::Compound(_))
        {
            Value::from(tag.to_string())
        } else {
            nbt_to_json(&tag)
        };
        Some(Test::Predicate(id.clone(), value))
    } else {
        component.and_then(|component| {
            read_data(component, &tag).map(|value| Test::Equals(component, value))
        })
    };
    let Some(test) = test else {
        return Err(malformed.create(reader, TextComponent::text(id), TextComponent::text(text)));
    };
    Ok(Condition { test, negated })
}

pub struct ItemPredicateArgumentType;

impl ArgumentType<CommandSource> for ItemPredicateArgumentType {
    type Item = ItemPredicate;

    fn parse(&self, reader: &mut StringReader) -> Result<Self::Item, CommandSyntaxError> {
        let item_type = read_item_type(reader)?;
        let mut conditions = Vec::new();
        if reader.peek() == Some('[') {
            reader.skip();
            reader.skip_whitespace();
            while reader.peek() != Some(']') {
                let mut alternatives = vec![read_condition(reader)?];
                reader.skip_whitespace();
                while reader.peek() == Some('|') {
                    reader.skip();
                    alternatives.push(read_condition(reader)?);
                    reader.skip_whitespace();
                }
                conditions.push(alternatives);
                if reader.peek() != Some(',') {
                    break;
                }
                reader.skip();
                reader.skip_whitespace();
                if reader.peek() == Some(']') {
                    break;
                }
            }
            reader.expect(']')?;
        }
        Ok(ItemPredicate {
            item_type: Arc::new(item_type),
            conditions: conditions.into(),
        })
    }

    fn client_side_parser(&self) -> JavaClientArgumentType {
        JavaClientArgumentType::ItemPredicate
    }

    fn examples(&self) -> Vec<String> {
        examples!("stick", "minecraft:stick", "#stick", "#stick{foo:'bar'}")
    }
}

impl ItemPredicateArgumentType {
    pub fn get(context: &CommandContext, name: &str) -> Result<ItemPredicate, CommandSyntaxError> {
        context.get_argument::<ItemPredicate>(name).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stack(input: &str) -> ItemStack {
        let mut reader = StringReader::new(input);
        ArgumentType::<CommandSource>::parse(
            &crate::command::argument_types::item::ItemStackArgumentType,
            &mut reader,
        )
        .unwrap()
    }

    fn matches(predicate: &str, stack: &ItemStack) -> bool {
        let mut reader = StringReader::new(predicate);
        let predicate = ItemPredicateArgumentType.parse(&mut reader).unwrap();
        assert!(!reader.can_read_char());
        predicate.test(stack)
    }

    #[test]
    fn conditions_are_tested() {
        let sword =
            stack("diamond_sword[damage=5,custom_data={a:1b,l:[1,2]},enchantments={sharpness:3}]");
        for predicate in [
            "*",
            "diamond_sword",
            "#swords",
            "*[damage]",
            "*[damage=5]",
            "*[!damage=6]",
            "*[damage=6|damage=5]",
            "*[ damage = 6 | count = 1 , !food ]",
            "*[count~{min:1,max:2}]",
            "*[damage~{damage:{min:5}}]",
            "*[custom_data~{a:1b}]",
            "*[custom_data~{l:[2]}]",
            "*[enchantments~[{enchantments:sharpness,levels:{min:3}}]]",
            "*[]",
        ] {
            assert!(matches(predicate, &sword), "{predicate}");
        }
        for predicate in [
            "stick",
            "#pickaxes",
            "*[food]",
            "*[!damage]",
            "*[damage=5,count=2]",
            "*[custom_data={a:1b}]",
            "*[custom_data~{a:1}]",
            "*[enchantments~[{enchantments:sharpness,levels:4}]]",
            "*[food~{}]",
        ] {
            assert!(!matches(predicate, &sword), "{predicate}");
        }
        assert!(matches("air", ItemStack::EMPTY));
        assert!(matches(
            "*[container~{items:{contains:[{items:\"stone\",count:3}],size:1}}]",
            &stack("chest[container=[{slot:2,item:{id:stone,count:3}}]]"),
        ));
    }

    #[test]
    fn mistakes_are_reported() {
        for predicate in [
            "nope",
            "#nope",
            "*[nope]",
            "*[nope=1]",
            "*[nope~1]",
            "*[damage=x]",
            "*[count=x]",
            "*[damage",
            "*[damage=5|]",
        ] {
            let mut reader = StringReader::new(predicate);
            assert!(
                ItemPredicateArgumentType.parse(&mut reader).is_err(),
                "{predicate}"
            );
        }
    }
}
