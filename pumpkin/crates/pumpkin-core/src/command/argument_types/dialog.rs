use pumpkin_command::argument_types::FromStringReader;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::identifier::Identifier;
use pumpkin_util::text::TextComponent;

use crate::command::CommandSource;
use crate::command::argument_types::argument_type::{ArgumentType, JavaClientArgumentType};
use crate::command::argument_types::loot_resource::ERROR_NO_SUCH_ELEMENT;
use crate::command::argument_types::nbt::NbtCompoundArgumentType;
use crate::command::context::command_context::CommandContext;
use crate::command::errors::command_syntax_error::CommandSyntaxError;
use crate::command::string_reader::StringReader;
use crate::command::suggestion::suggestions::{Suggestions, SuggestionsBuilder};
use crate::server::Server;

const REGISTRY: &str = "minecraft:dialog";

#[derive(Clone, Debug, PartialEq)]
pub enum DialogArg {
    /// The network id in the registry.
    Id(u16),
    Nbt(NbtCompound),
}

/// The id of a dialog, or the dialog itself as SNBT.
pub struct DialogArgumentType;

/// The network id of a dialog of the registry.
#[must_use]
pub fn dialog_id(server: &Server, id: &str) -> Option<u16> {
    server
        .datapack_manager
        .get_dynamic_registry_raw_id(REGISTRY, id)
        .and_then(|id| u16::try_from(id).ok())
}

impl DialogArgumentType {
    pub fn get<'a>(
        context: &'a CommandContext,
        name: &str,
    ) -> Result<&'a DialogArg, CommandSyntaxError> {
        context.get_argument(name)
    }

    fn parse_with_server(
        reader: &mut StringReader,
        server: Option<&Server>,
    ) -> Result<DialogArg, CommandSyntaxError> {
        if reader.peek() == Some('{') {
            return ArgumentType::<CommandSource>::parse(&NbtCompoundArgumentType, reader)
                .map(DialogArg::Nbt);
        }
        let id = Identifier::from_reader(reader)?.to_string();
        let Some(server) = server else {
            return Ok(DialogArg::Id(0));
        };
        dialog_id(server, &id).map(DialogArg::Id).ok_or_else(|| {
            ERROR_NO_SUCH_ELEMENT.create(
                reader,
                TextComponent::text(id),
                TextComponent::text(REGISTRY),
            )
        })
    }
}

impl ArgumentType<CommandSource> for DialogArgumentType {
    type Item = DialogArg;

    fn parse(&self, reader: &mut StringReader) -> Result<Self::Item, CommandSyntaxError> {
        Self::parse_with_server(reader, None)
    }

    fn parse_with_source(
        &self,
        reader: &mut StringReader,
        source: &CommandSource,
    ) -> Result<Self::Item, CommandSyntaxError> {
        Self::parse_with_server(reader, source.server.as_deref())
    }

    fn client_side_parser(&self) -> JavaClientArgumentType {
        JavaClientArgumentType::Dialog
    }

    fn list_suggestions(
        &self,
        context: &CommandContext,
        builder: SuggestionsBuilder,
    ) -> Suggestions {
        let ids = context
            .server()
            .datapack_manager
            .get_dynamic_registry_entries(REGISTRY)
            .into_iter()
            .map(|entry| entry.entry_id);
        builder.filter_and_suggest_iter(ids).build()
    }

    fn examples(&self) -> Vec<String> {
        examples!("foo", "foo:bar", "012", "{}", "true")
    }
}
