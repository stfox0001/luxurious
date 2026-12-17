use std::collections::BTreeSet;

use pumpkin_data::translation;
use pumpkin_util::PermissionLvl;
use pumpkin_util::permission::{Permission, PermissionDefault, PermissionRegistry};
use pumpkin_util::text::TextComponent;
use pumpkin_util::text::color::NamedColor;

use crate::command::argument_builder::{ArgumentBuilder, argument, command, literal};
use crate::command::argument_types::core::string::StringArgumentType;
use crate::command::argument_types::entity::EntityArgumentType;
use crate::command::context::command_context::CommandContext;
use crate::command::errors::error_types::CommandErrorType;
use crate::command::node::dispatcher::CommandDispatcher;
use crate::command::node::{CommandExecutor, CommandExecutorResult};
use crate::command::response_tracker::ResponseTracker;
use crate::command::suggestion::provider::{SuggestionProvider, SuggestionProviderResult};
use crate::command::suggestion::suggestions::SuggestionsBuilder;
use crate::command::text_resolver::{default_separator, join_texts};

const DESCRIPTION: &str = "Manages the scoreboard tags of entities.";

const PERMISSION: &str = "minecraft:command.tag";

const ARG_TARGETS: &str = "targets";
const ARG_NAME: &str = "name";

const ADD_FAILED_ERROR_TYPE: CommandErrorType<0> = CommandErrorType::new(
    translation::java::COMMANDS_TAG_ADD_FAILED,
    translation::bedrock::COMMANDS_TAG_ADD_FAILED,
);

const REMOVE_FAILED_ERROR_TYPE: CommandErrorType<0> = CommandErrorType::new(
    translation::java::COMMANDS_TAG_REMOVE_FAILED,
    translation::bedrock::COMMANDS_TAG_REMOVE_FAILED,
);

#[derive(Clone, Copy)]
enum Action {
    Add,
    Remove,
}

struct ChangeExecutor(Action);

impl CommandExecutor for ChangeExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        let targets = EntityArgumentType::get_entities(context, ARG_TARGETS)?;
        let tag = StringArgumentType::get(context, ARG_NAME)?.to_owned();

        let mut tracker = ResponseTracker::new();
        for target in &targets {
            let entity = target.get_entity();
            let changed = match self.0 {
                Action::Add => entity.add_scoreboard_tag(&tag),
                Action::Remove => entity.remove_scoreboard_tag(&tag),
            };
            tracker.track(target.as_ref(), i32::from(changed));
        }

        if tracker.total() == 0 {
            return Err(match self.0 {
                Action::Add => ADD_FAILED_ERROR_TYPE.create_without_context(),
                Action::Remove => REMOVE_FAILED_ERROR_TYPE.create_without_context(),
            });
        }

        let keys = match self.0 {
            Action::Add => [
                translation::java::COMMANDS_TAG_ADD_SUCCESS_SINGLE,
                translation::java::COMMANDS_TAG_ADD_SUCCESS_MULTIPLE,
            ],
            Action::Remove => [
                translation::java::COMMANDS_TAG_REMOVE_SUCCESS_SINGLE,
                translation::java::COMMANDS_TAG_REMOVE_SUCCESS_MULTIPLE,
            ],
        };
        Ok(tracker.send_feedback(&context.source, true, keys, |who| {
            vec![TextComponent::text(tag), who]
        }))
    }
}

struct ListExecutor;

impl CommandExecutor for ListExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        let targets = EntityArgumentType::get_entities(context, ARG_TARGETS)?;

        let mut tracker = ResponseTracker::new();
        let mut tags = BTreeSet::new();
        for target in &targets {
            let entity_tags = target
                .get_entity()
                .scoreboard_tags
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            tracker.track(target.as_ref(), entity_tags.len() as i32);
            tags.extend(entity_tags.iter().cloned());
        }

        // Only the entities with tags count, so nobody having one reads as "0 entities".
        if tags.is_empty() {
            tracker.send_feedback(
                &context.source,
                false,
                [
                    translation::java::COMMANDS_TAG_LIST_SINGLE_EMPTY,
                    translation::java::COMMANDS_TAG_LIST_MULTIPLE_EMPTY,
                ],
                |who| vec![who],
            );
        } else {
            let list = join_texts(
                tags.iter()
                    .map(|tag| TextComponent::text(tag.clone()).color_named(NamedColor::Green)),
                &default_separator(),
            );
            tracker.send_feedback(
                &context.source,
                false,
                [
                    translation::java::COMMANDS_TAG_LIST_SINGLE_SUCCESS,
                    translation::java::COMMANDS_TAG_LIST_MULTIPLE_SUCCESS,
                ],
                |who| vec![who, TextComponent::text(tags.len().to_string()), list],
            );
        }

        Ok(tags.len() as i32)
    }
}

struct TagsProvider;

impl SuggestionProvider for TagsProvider {
    fn suggest(
        &self,
        context: &CommandContext,
        builder: SuggestionsBuilder,
    ) -> SuggestionProviderResult {
        let mut tags = BTreeSet::new();
        for target in EntityArgumentType::get_entities(context, ARG_TARGETS).unwrap_or_default() {
            tags.extend(
                target
                    .get_entity()
                    .scoreboard_tags
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .iter()
                    .cloned(),
            );
        }
        builder.filter_and_suggest_iter(tags).build()
    }
}

pub fn register(dispatcher: &mut CommandDispatcher, registry: &PermissionRegistry) {
    registry.register_permission_or_panic(Permission::new(
        PERMISSION,
        DESCRIPTION,
        PermissionDefault::Op(PermissionLvl::Two),
    ));

    dispatcher.register(
        command("tag", DESCRIPTION).requires(PERMISSION).then(
            argument(ARG_TARGETS, EntityArgumentType::Entities)
                .then(
                    literal("add").then(
                        argument(ARG_NAME, StringArgumentType::SingleWord)
                            .executes(ChangeExecutor(Action::Add)),
                    ),
                )
                .then(literal("list").executes(ListExecutor))
                .then(
                    literal("remove").then(
                        argument(ARG_NAME, StringArgumentType::SingleWord)
                            .suggests(TagsProvider)
                            .executes(ChangeExecutor(Action::Remove)),
                    ),
                ),
        ),
    );
}
