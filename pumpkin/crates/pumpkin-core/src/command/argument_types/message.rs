use std::ops::Range;

use pumpkin_data::translation;
use pumpkin_util::text::TextComponent;

use crate::command::CommandSource;
use crate::command::argument_types::argument_type::{ArgumentType, JavaClientArgumentType};
use crate::command::argument_types::entity::ENTITY_SELECTOR_PERMISSION;
use crate::command::argument_types::entity_selector::EntitySelector;
use crate::command::argument_types::entity_selector::parser::{
    EntitySelectorParser, MISSING_SELECTOR_TYPE_ERROR_TYPE, UNKNOWN_SELECTOR_TYPE_ERROR_TYPE,
};
use crate::command::context::command_context::CommandContext;
use crate::command::errors::command_syntax_error::CommandSyntaxError;
use crate::command::errors::error_types::CommandErrorType;
use crate::command::string_reader::StringReader;
use crate::command::text_resolver::{default_separator, join_texts};

const MAX_LENGTH: usize = 256;

const ERROR_TOO_LONG: CommandErrorType<2> = CommandErrorType::new(
    translation::java::ARGUMENT_MESSAGE_TOO_LONG,
    translation::java::ARGUMENT_MESSAGE_TOO_LONG,
);

/// The rest of the line. The selectors in it stand for the names of the entities.
pub struct MessageArgumentType;

pub struct Message {
    text: String,
    selectors: Vec<(Range<usize>, EntitySelector)>,
}

impl MessageArgumentType {
    fn parse_message(
        reader: &mut StringReader,
        allow_selectors: bool,
    ) -> Result<Message, CommandSyntaxError> {
        let text = reader.remaining_part().to_owned();
        let length = text.encode_utf16().count();
        if length > MAX_LENGTH {
            return Err(ERROR_TOO_LONG.create_without_context(
                TextComponent::text(length.to_string()),
                TextComponent::text(MAX_LENGTH.to_string()),
            ));
        }
        let offset = reader.cursor();
        let mut selectors = Vec::new();
        if !allow_selectors {
            reader.set_cursor(reader.total_length());
        }
        while let Some(c) = reader.peek() {
            let start = reader.cursor();
            if c != '@' {
                reader.skip();
                continue;
            }
            match EntitySelectorParser::new(reader, true).parse_and_consume() {
                Ok(selector) => {
                    selectors.push((start - offset..reader.cursor() - offset, selector));
                }
                Err(error)
                    if error.is(&MISSING_SELECTOR_TYPE_ERROR_TYPE)
                        || error.is(&UNKNOWN_SELECTOR_TYPE_ERROR_TYPE) =>
                {
                    reader.set_cursor(start + 1);
                }
                Err(error) => return Err(error),
            }
        }
        Ok(Message { text, selectors })
    }

    pub fn get(context: &CommandContext, name: &str) -> Result<TextComponent, CommandSyntaxError> {
        let message = context.get_argument::<Message>(name)?;
        let source = &context.source;
        let (Some((first, _)), true) = (
            message.selectors.first(),
            source.has_permission(ENTITY_SELECTOR_PERMISSION),
        ) else {
            return Ok(TextComponent::text(message.text.clone()));
        };
        let mut read_to = first.start;
        let mut result = TextComponent::text(message.text[..read_to].to_owned());
        for (range, selector) in &message.selectors {
            if read_to < range.start {
                result = result.add_text(message.text[read_to..range.start].to_owned());
            }
            let entities = selector.find_entities(source)?;
            result = result.add_child(join_texts(
                entities.iter().map(|entity| entity.get_display_name()),
                &default_separator(),
            ));
            read_to = range.end;
        }
        if read_to < message.text.len() {
            result = result.add_text(message.text[read_to..].to_owned());
        }
        Ok(result)
    }
}

impl ArgumentType<CommandSource> for MessageArgumentType {
    type Item = Message;

    fn parse(&self, reader: &mut StringReader) -> Result<Self::Item, CommandSyntaxError> {
        Self::parse_message(reader, true)
    }

    fn parse_with_source(
        &self,
        reader: &mut StringReader,
        source: &CommandSource,
    ) -> Result<Self::Item, CommandSyntaxError> {
        Self::parse_message(reader, source.has_permission(ENTITY_SELECTOR_PERMISSION))
    }

    fn client_side_parser(&self) -> JavaClientArgumentType {
        JavaClientArgumentType::Message
    }

    fn examples(&self) -> Vec<String> {
        examples!("Hello world!", "foo", "@e", "Hello @p :)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selectors(text: &str) -> Option<Vec<String>> {
        let mut reader = StringReader::new(text.to_owned());
        let message = MessageArgumentType.parse(&mut reader).ok()?;
        assert!(reader.peek().is_none());
        Some(
            message
                .selectors
                .iter()
                .map(|(range, _)| message.text[range.clone()].to_owned())
                .collect(),
        )
    }

    #[test]
    fn selectors_are_found_in_the_message() {
        assert_eq!(selectors("Hello @p :)"), Some(vec!["@p".to_owned()]));
        assert_eq!(
            selectors("\u{e9}@a[limit=1]@s"),
            Some(vec!["@a[limit=1]".to_owned(), "@s".to_owned()])
        );
        assert_eq!(selectors("a@ b@x.de @"), Some(Vec::new()));
        assert_eq!(selectors("@e[nonsense=1]"), None);
        assert_eq!(selectors(&"x".repeat(257)), None);
    }
}
