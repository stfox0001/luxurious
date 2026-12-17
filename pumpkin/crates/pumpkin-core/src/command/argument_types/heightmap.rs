use pumpkin_command::argument_types::sound_category::ERROR_INVALID_SOURCE as ERROR_INVALID_VALUE;
use pumpkin_util::text::TextComponent;
use pumpkin_world::chunk::ChunkHeightmapType;

use crate::command::CommandSource;
use crate::command::argument_types::argument_type::{ArgumentType, JavaClientArgumentType};
use crate::command::context::command_context::CommandContext;
use crate::command::errors::command_syntax_error::CommandSyntaxError;
use crate::command::string_reader::StringReader;
use crate::command::suggestion::suggestions::{Suggestions, SuggestionsBuilder};

const HEIGHTMAPS: [(&str, ChunkHeightmapType); 4] = [
    ("world_surface", ChunkHeightmapType::WorldSurface),
    ("ocean_floor", ChunkHeightmapType::OceanFloor),
    ("motion_blocking", ChunkHeightmapType::MotionBlocking),
    (
        "motion_blocking_no_leaves",
        ChunkHeightmapType::MotionBlockingNoLeaves,
    ),
];

/// A heightmap that chunks keep after their generation.
pub struct HeightmapArgumentType;

impl ArgumentType<CommandSource> for HeightmapArgumentType {
    type Item = ChunkHeightmapType;

    fn parse(&self, reader: &mut StringReader) -> Result<Self::Item, CommandSyntaxError> {
        let value = reader.read_unquoted_string();
        HEIGHTMAPS
            .iter()
            .find(|(name, _)| *name == value)
            .map(|(_, heightmap)| *heightmap)
            .ok_or_else(|| ERROR_INVALID_VALUE.create(reader, TextComponent::text(value)))
    }

    fn client_side_parser(&self) -> JavaClientArgumentType {
        JavaClientArgumentType::Heightmap
    }

    fn list_suggestions(
        &self,
        _context: &CommandContext,
        builder: SuggestionsBuilder,
    ) -> Suggestions {
        builder
            .filter_and_suggest(&HEIGHTMAPS.map(|(name, _)| name))
            .build()
    }

    fn examples(&self) -> Vec<String> {
        examples!("world_surface", "ocean_floor")
    }
}

impl HeightmapArgumentType {
    pub fn get(
        context: &CommandContext,
        name: &str,
    ) -> Result<ChunkHeightmapType, CommandSyntaxError> {
        context.get_argument::<ChunkHeightmapType>(name).copied()
    }
}
