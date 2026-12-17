use pumpkin_data::translation;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::text::TextComponent;

use crate::command::CommandSource;
use crate::command::argument_types::argument_type::{ArgumentType, JavaClientArgumentType};
use crate::command::context::command_context::CommandContext;
use crate::command::errors::command_syntax_error::CommandSyntaxError;
use crate::command::errors::error_types::CommandErrorType;
use crate::command::snbt::SnbtParser;
use crate::command::string_reader::StringReader;
use crate::command::text_resolver::resolve_text;
use crate::entity::EntityBase;

pub const ERROR_INVALID_COMPONENT: CommandErrorType<1> = CommandErrorType::new(
    translation::java::ARGUMENT_COMPONENT_INVALID,
    translation::java::ARGUMENT_COMPONENT_INVALID,
);

/// A text as SNBT, not yet resolved.
pub struct RawText(NbtTag);

#[derive(Clone, Copy)]
pub struct ComponentArgumentType;

impl ArgumentType<CommandSource> for ComponentArgumentType {
    type Item = RawText;

    fn parse(&self, reader: &mut StringReader) -> Result<Self::Item, CommandSyntaxError> {
        let start = reader.cursor();
        let tag = SnbtParser::parse_for_commands(reader)?;
        if is_text(&tag) {
            return Ok(RawText(tag));
        }
        reader.set_cursor(start);
        Err(ERROR_INVALID_COMPONENT.create(reader, TextComponent::text(tag.to_string())))
    }

    fn client_side_parser(&self) -> JavaClientArgumentType {
        JavaClientArgumentType::Component
    }

    fn examples(&self) -> Vec<String> {
        examples!(
            "\"hello world\"",
            "'hello world'",
            "\"\"",
            "{text:\"hello world\"}",
            "[\"\"]"
        )
    }
}

/// Whether the tag is a text: a string, a list of texts or a compound with contents.
fn is_text(tag: &NbtTag) -> bool {
    const CONTENTS: [&str; 8] = [
        "text",
        "translate",
        "keybind",
        "score",
        "selector",
        "nbt",
        "sprite",
        "player",
    ];
    match tag {
        NbtTag::String(_) => true,
        NbtTag::List(texts) => !texts.is_empty() && texts.iter().all(is_text),
        NbtTag::Compound(text) => {
            CONTENTS.iter().any(|contents| text.get(contents).is_some())
                && text.get("extra").is_none_or(is_text)
        }
        _ => false,
    }
}

impl ComponentArgumentType {
    /// The text as the source of the command sees it.
    pub fn get(context: &CommandContext, name: &str) -> Result<TextComponent, CommandSyntaxError> {
        Self::resolve(context, name, context.source.entity.as_deref())
    }

    /// The text for an entity that will see it.
    pub fn get_for(
        context: &CommandContext,
        name: &str,
        reader: &dyn EntityBase,
    ) -> Result<TextComponent, CommandSyntaxError> {
        Self::resolve(context, name, Some(reader))
    }

    fn resolve(
        context: &CommandContext,
        name: &str,
        reader: Option<&dyn EntityBase>,
    ) -> Result<TextComponent, CommandSyntaxError> {
        let RawText(text) = context.get_argument::<RawText>(name)?;
        resolve_text(&context.source, reader, text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<RawText, CommandSyntaxError> {
        ComponentArgumentType.parse(&mut StringReader::new(text.to_owned()))
    }

    #[test]
    fn texts_are_snbt() {
        for text in [
            "\"hello world\"",
            "'hello world'",
            "{text:'a',color:red}",
            "{\"text\":\"a\",\"bold\":true}",
            "['',{selector:'@s'}]",
            "hello",
        ] {
            assert!(parse(text).is_ok(), "{text}");
        }
        for text in ["{}", "[]", "{color:red}", "3", "{text:''"] {
            assert!(parse(text).is_err(), "{text}");
        }
    }
}
