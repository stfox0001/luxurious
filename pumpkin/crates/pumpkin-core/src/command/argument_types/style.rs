use pumpkin_data::translation;
use pumpkin_util::text::TextComponent;
use pumpkin_util::text::style::Style;

use crate::command::CommandSource;
use crate::command::argument_types::argument_type::{ArgumentType, JavaClientArgumentType};
use crate::command::argument_types::loot_resource::nbt_to_json;
use crate::command::context::command_context::CommandContext;
use crate::command::errors::command_syntax_error::CommandSyntaxError;
use crate::command::errors::error_types::CommandErrorType;
use crate::command::snbt::SnbtParser;
use crate::command::string_reader::StringReader;

const ERROR_INVALID_STYLE: CommandErrorType<1> = CommandErrorType::new(
    translation::java::ARGUMENT_STYLE_INVALID,
    translation::java::ARGUMENT_STYLE_INVALID,
);

/// The style of a text as SNBT.
pub struct StyleArgumentType;

impl ArgumentType<CommandSource> for StyleArgumentType {
    type Item = Style;

    fn parse(&self, reader: &mut StringReader) -> Result<Self::Item, CommandSyntaxError> {
        let start = reader.cursor();
        let tag = SnbtParser::parse_for_commands(reader)?;
        serde_json::from_value(nbt_to_json(&tag)).map_err(|error| {
            reader.set_cursor(start);
            ERROR_INVALID_STYLE.create(reader, TextComponent::text(error.to_string()))
        })
    }

    fn client_side_parser(&self) -> JavaClientArgumentType {
        JavaClientArgumentType::Style
    }

    fn examples(&self) -> Vec<String> {
        examples!("{bold: true}", "{color: 'red'}", "{}")
    }
}

impl StyleArgumentType {
    pub fn get(context: &CommandContext, name: &str) -> Result<Style, CommandSyntaxError> {
        context.get_argument::<Style>(name).cloned()
    }
}
