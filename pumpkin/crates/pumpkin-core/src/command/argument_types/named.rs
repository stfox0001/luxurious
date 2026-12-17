use pumpkin_command::argument_types::sound_category::ERROR_INVALID_SOURCE as ERROR_INVALID_VALUE;
use pumpkin_data::{Mirror, Rotation};
use pumpkin_util::text::TextComponent;

use crate::command::CommandSource;
use crate::command::argument_types::argument_type::{ArgumentType, JavaClientArgumentType};
use crate::command::context::command_context::CommandContext;
use crate::command::errors::command_syntax_error::CommandSyntaxError;
use crate::command::string_reader::StringReader;
use crate::command::suggestion::suggestions::{Suggestions, SuggestionsBuilder};

/// One of a fixed set of values, each with a name (vanilla's `StringRepresentableArgument`).
pub struct NamedArgumentType<T: 'static> {
    client: JavaClientArgumentType,
    values: &'static [(&'static str, T)],
}

impl NamedArgumentType<Rotation> {
    #[must_use]
    pub const fn rotation() -> Self {
        Self {
            client: JavaClientArgumentType::TemplateRotation,
            values: &[
                ("none", Rotation::None),
                ("clockwise_90", Rotation::Clockwise90),
                ("180", Rotation::Rotate180),
                ("counterclockwise_90", Rotation::CounterClockwise90),
            ],
        }
    }
}

impl NamedArgumentType<Mirror> {
    #[must_use]
    pub const fn mirror() -> Self {
        Self {
            client: JavaClientArgumentType::TemplateMirror,
            values: &[
                ("none", Mirror::None),
                ("left_right", Mirror::LeftRight),
                ("front_back", Mirror::FrontBack),
            ],
        }
    }
}

/// The network id of a swing animation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SwingAnimationType(pub i32);

impl NamedArgumentType<SwingAnimationType> {
    #[must_use]
    pub const fn swing_animation() -> Self {
        Self {
            client: JavaClientArgumentType::SwingAnimation,
            values: &[
                ("none", SwingAnimationType(0)),
                ("whack", SwingAnimationType(1)),
                ("stab", SwingAnimationType(2)),
            ],
        }
    }
}

impl<T: Copy + Send + Sync + 'static> ArgumentType<CommandSource> for NamedArgumentType<T> {
    type Item = T;

    fn parse(&self, reader: &mut StringReader) -> Result<Self::Item, CommandSyntaxError> {
        let value = reader.read_unquoted_string();
        self.values
            .iter()
            .find(|(name, _)| *name == value)
            .map(|(_, item)| *item)
            .ok_or_else(|| ERROR_INVALID_VALUE.create(reader, TextComponent::text(value)))
    }

    fn client_side_parser(&self) -> JavaClientArgumentType {
        self.client.clone()
    }

    fn list_suggestions(
        &self,
        _context: &CommandContext,
        builder: SuggestionsBuilder,
    ) -> Suggestions {
        builder
            .filter_and_suggest_iter(self.values.iter().map(|(name, _)| *name))
            .build()
    }

    fn examples(&self) -> Vec<String> {
        self.values
            .iter()
            .take(2)
            .map(|(name, _)| (*name).to_string())
            .collect()
    }
}
