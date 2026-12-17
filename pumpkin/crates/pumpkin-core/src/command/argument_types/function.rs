use crate::command::argument_types::argument_type::{ArgumentType, JavaClientArgumentType};
use crate::command::{
    CommandSource, context::command_context::CommandContext,
    errors::command_syntax_error::CommandSyntaxError, string_reader::StringReader,
};
use pumpkin_command::argument_types::FromStringReader;
use pumpkin_data::translation;
use pumpkin_util::identifier::Identifier;
use pumpkin_util::text::TextComponent;
use std::sync::Arc;

use crate::command::errors::error_types::CommandErrorType;
use crate::data::datapack::function_library::CommandFunction;

const ERROR_UNKNOWN_FUNCTION: CommandErrorType<1> = CommandErrorType::new(
    translation::java::ARGUMENTS_FUNCTION_UNKNOWN,
    translation::java::ARGUMENTS_FUNCTION_UNKNOWN,
);

const ERROR_UNKNOWN_TAG: CommandErrorType<1> = CommandErrorType::new(
    translation::java::ARGUMENTS_FUNCTION_TAG_UNKNOWN,
    translation::java::ARGUMENTS_FUNCTION_TAG_UNKNOWN,
);

/// Parses a function name: `name`, `namespace:name` or a tag such as `#tag`.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub struct FunctionArgumentType;

impl ArgumentType<CommandSource> for FunctionArgumentType {
    type Item = String;

    fn parse(&self, reader: &mut StringReader) -> Result<Self::Item, CommandSyntaxError> {
        if reader.peek() == Some('#') {
            reader.skip();
            Ok(format!("#{}", Identifier::from_reader(reader)?))
        } else {
            Ok(Identifier::from_reader(reader)?.to_string())
        }
    }

    fn client_side_parser(&'_ self) -> JavaClientArgumentType {
        JavaClientArgumentType::Function
    }

    fn examples(&self) -> Vec<String> {
        examples!("foo", "foo:bar", "#tag")
    }
}

impl FunctionArgumentType {
    /// Returns a [`CommandContext`]'s parsed function name as a string slice.
    pub fn get<'a>(context: &'a CommandContext, name: &str) -> Result<&'a str, CommandSyntaxError> {
        Ok(context.get_argument::<String>(name)?.as_str())
    }

    /// The function, or the functions of the tag.
    pub fn get_functions(
        context: &CommandContext,
        name: &str,
    ) -> Result<Vec<Arc<CommandFunction>>, CommandSyntaxError> {
        let name = Self::get(context, name)?;
        let server = context.server();
        let library = server.datapack_manager.functions();
        if let Some(tag) = name.strip_prefix('#') {
            return library.get_tag(server, tag).ok_or_else(|| {
                ERROR_UNKNOWN_TAG.create_without_context(TextComponent::text(tag.to_owned()))
            });
        }
        let function = library.get(server, name).ok_or_else(|| {
            ERROR_UNKNOWN_FUNCTION.create_without_context(TextComponent::text(name.to_owned()))
        })?;
        Ok(vec![function])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_function_names_and_tags() {
        for (input, expected) in [
            ("ping", "minecraft:ping"),
            ("#mcgrp", "#minecraft:mcgrp"),
            (":ping", "minecraft:ping"),
            ("#:mcgrp", "#minecraft:mcgrp"),
            ("nores:tick", "nores:tick"),
            ("#minecraft:tick", "#minecraft:tick"),
            ("nores:folder/tick", "nores:folder/tick"),
        ] {
            let mut reader = StringReader::new(input);
            assert_eq!(FunctionArgumentType.parse(&mut reader).unwrap(), expected);
            assert_eq!(reader.remaining_length(), 0);
        }
    }

    #[test]
    fn stops_at_whitespace() {
        let mut reader = StringReader::new("nores:tick extra");
        assert_eq!(
            FunctionArgumentType.parse(&mut reader).unwrap(),
            "nores:tick".to_string()
        );
        assert_eq!(reader.remaining_part(), " extra");
    }

    #[test]
    fn rejects_invalid_identifiers_with_the_standard_error() {
        for input in [
            "bad/namespace:ping",
            "minecraft:bad:ping",
            "#bad/namespace:ping",
            "#minecraft:bad:ping",
        ] {
            let mut reader = StringReader::new(input);
            let error = FunctionArgumentType.parse(&mut reader).unwrap_err();
            assert_eq!(
                serde_json::to_value(error.message).unwrap()["translate"],
                translation::java::ARGUMENT_ID_INVALID
            );
            assert_eq!(reader.cursor(), usize::from(input.starts_with('#')));
        }
    }
}
