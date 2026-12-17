use std::sync::Arc;

use pumpkin_command::argument_types::FromStringReader;
use pumpkin_data::translation;
use pumpkin_util::identifier::Identifier;
use pumpkin_util::loot_table::parser::parse_loot_table_with_predicates;
use pumpkin_util::text::TextComponent;

use crate::command::CommandSource;
use crate::command::argument_types::argument_type::{ArgumentType, JavaClientArgumentType};
use crate::command::argument_types::loot_resource::{ERROR_NO_SUCH_ELEMENT, nbt_to_json};
use crate::command::context::command_context::CommandContext;
use crate::command::errors::command_syntax_error::CommandSyntaxError;
use crate::command::errors::error_types::CommandErrorType;
use crate::command::snbt::SnbtParser;
use crate::command::string_reader::StringReader;
use crate::command::suggestion::suggestions::{Suggestions, SuggestionsBuilder};
use crate::server::Server;
use crate::world::loot::{DynamicLootTable, LootTableHandle};

const ERROR_FAILED_TO_PARSE: CommandErrorType<1> = CommandErrorType::new(
    translation::java::ARGUMENT_RESOURCE_OR_ID_FAILED_TO_PARSE,
    translation::java::ARGUMENT_RESOURCE_OR_ID_FAILED_TO_PARSE,
);

/// The id of a loot table, or the table itself as SNBT.
pub struct LootTableArgumentType;

impl LootTableArgumentType {
    pub fn get(
        context: &CommandContext,
        name: &str,
    ) -> Result<LootTableHandle, CommandSyntaxError> {
        context.get_argument::<LootTableHandle>(name).cloned()
    }

    fn parse_with_server(
        reader: &mut StringReader,
        server: Option<&Server>,
    ) -> Result<LootTableHandle, CommandSyntaxError> {
        let is_id = reader
            .peek()
            .is_some_and(|c| Identifier::is_valid_char(c) || c == ':');
        if is_id {
            let id = Identifier::from_reader(reader)?.to_string();
            let Some(server) = server else {
                return Ok(LootTableHandle::Dynamic(Arc::new(
                    DynamicLootTable::default(),
                )));
            };
            return server.datapack_manager.get_loot_table(&id).ok_or_else(|| {
                ERROR_NO_SUCH_ELEMENT.create(
                    reader,
                    TextComponent::text(id),
                    TextComponent::text("minecraft:loot_table"),
                )
            });
        }
        let json = nbt_to_json(&SnbtParser::parse_for_commands(reader)?).to_string();
        let find_predicate = |name: &str| {
            server
                .and_then(|server| server.datapack_manager.get_predicate(name))
                .or_else(|| pumpkin_data::loot_table::get_loot_predicate(name).cloned())
        };
        parse_loot_table_with_predicates(&json, &find_predicate)
            .map(|table| LootTableHandle::Dynamic(Arc::new(table)))
            .ok_or_else(|| ERROR_FAILED_TO_PARSE.create(reader, TextComponent::text(json)))
    }
}

impl ArgumentType<CommandSource> for LootTableArgumentType {
    type Item = LootTableHandle;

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
        JavaClientArgumentType::LootTable
    }

    fn list_suggestions(
        &self,
        context: &CommandContext,
        builder: SuggestionsBuilder,
    ) -> Suggestions {
        let mut ids = context.server().datapack_manager.get_loot_table_names();
        ids.extend(
            pumpkin_data::loot_table::loot_table_keys().map(|key| format!("minecraft:{key}")),
        );
        builder.filter_and_suggest_iter(ids).build()
    }

    fn examples(&self) -> Vec<String> {
        examples!("foo", "foo:bar", "012", "{}", "true")
    }
}
