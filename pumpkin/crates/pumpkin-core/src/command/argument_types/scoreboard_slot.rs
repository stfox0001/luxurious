use pumpkin_data::scoreboard::ScoreboardDisplaySlot;
use pumpkin_data::translation;
use pumpkin_util::text::TextComponent;

use crate::command::CommandSource;
use crate::command::argument_types::argument_type::{ArgumentType, JavaClientArgumentType};
use crate::command::context::command_context::CommandContext;
use crate::command::errors::command_syntax_error::CommandSyntaxError;
use crate::command::errors::error_types::CommandErrorType;
use crate::command::string_reader::StringReader;
use crate::command::suggestion::suggestions::{Suggestions, SuggestionsBuilder};
use crate::world::scoreboard::DISPLAY_SLOT_NAMES;

const ERROR_INVALID_SLOT: CommandErrorType<1> = CommandErrorType::new(
    translation::java::ARGUMENT_SCOREBOARDDISPLAYSLOT_INVALID,
    translation::java::ARGUMENT_SCOREBOARDDISPLAYSLOT_INVALID,
);

/// The name of a place where the client shows an objective.
pub struct ScoreboardSlotArgumentType;

type NamedSlot = (&'static str, ScoreboardDisplaySlot);

impl ScoreboardSlotArgumentType {
    /// The slot and its name.
    pub fn get(context: &CommandContext, name: &str) -> Result<NamedSlot, CommandSyntaxError> {
        context.get_argument::<NamedSlot>(name).copied()
    }
}

impl ArgumentType<CommandSource> for ScoreboardSlotArgumentType {
    type Item = NamedSlot;

    fn parse(&self, reader: &mut StringReader) -> Result<Self::Item, CommandSyntaxError> {
        let name = reader.read_unquoted_string();
        DISPLAY_SLOT_NAMES
            .into_iter()
            .find(|(slot, _)| *slot == name)
            .ok_or_else(|| ERROR_INVALID_SLOT.create(reader, TextComponent::text(name)))
    }

    fn client_side_parser(&self) -> JavaClientArgumentType {
        JavaClientArgumentType::ScoreboardSlot
    }

    fn list_suggestions(
        &self,
        _context: &CommandContext,
        builder: SuggestionsBuilder,
    ) -> Suggestions {
        builder
            .filter_and_suggest(&DISPLAY_SLOT_NAMES.map(|(name, _)| name))
            .build()
    }

    fn examples(&self) -> Vec<String> {
        examples!("sidebar", "foo.bar")
    }
}
