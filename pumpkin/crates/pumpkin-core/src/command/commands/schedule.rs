use pumpkin_data::translation;
use pumpkin_util::PermissionLvl;
use pumpkin_util::permission::{Permission, PermissionDefault, PermissionRegistry};
use pumpkin_util::text::TextComponent;

use crate::command::argument_builder::{ArgumentBuilder, argument, command, literal};
use crate::command::argument_types::client_parsed::IdStringArgumentType;
use crate::command::argument_types::core::string::StringArgumentType;
use crate::command::argument_types::function::FunctionArgumentType;
use crate::command::argument_types::time::TimeArgumentType;
use crate::command::commands::function::FunctionSuggestionProvider;
use crate::command::context::command_context::CommandContext;
use crate::command::errors::command_syntax_error::CommandSyntaxError;
use crate::command::errors::error_types::CommandErrorType;
use crate::command::node::dispatcher::CommandDispatcher;
use crate::command::node::{CommandExecutor, CommandExecutorResult};
use crate::command::suggestion::provider::{SuggestionProvider, SuggestionProviderResult};
use crate::command::suggestion::suggestions::SuggestionsBuilder;

const DESCRIPTION: &str = "Schedules an action or function to execute after a given duration.";
const PERMISSION: &str = "minecraft:command.schedule";

pub const ERROR_SAME_TICK: CommandErrorType<0> = CommandErrorType::new(
    translation::java::COMMANDS_SCHEDULE_SAME_TICK,
    translation::java::COMMANDS_SCHEDULE_SAME_TICK,
);

pub const ERROR_CANT_REMOVE: CommandErrorType<1> = CommandErrorType::new(
    translation::java::COMMANDS_SCHEDULE_CLEARED_FAILURE,
    translation::java::COMMANDS_SCHEDULE_CLEARED_FAILURE,
);

pub const ERROR_MACRO: CommandErrorType<0> = CommandErrorType::new(
    translation::java::COMMANDS_SCHEDULE_MACRO,
    translation::java::COMMANDS_SCHEDULE_MACRO,
);

struct ScheduleSuggestionProvider;

impl SuggestionProvider for ScheduleSuggestionProvider {
    fn suggest(
        &self,
        context: &CommandContext,
        builder: SuggestionsBuilder,
    ) -> SuggestionProviderResult {
        let ids = context.source.world().scheduled_functions.get_event_ids();
        builder.filter_and_suggest_iter(ids).build()
    }
}

fn execute_schedule(context: &CommandContext, replace: bool) -> Result<i32, CommandSyntaxError> {
    let functions = FunctionArgumentType::get_functions(context, "function")?;
    let time = TimeArgumentType::get(context, "time")?;
    if time == 0 {
        return Err(ERROR_SAME_TICK.create_without_context());
    }

    let schedule_id = FunctionArgumentType::get(context, "function")?;
    let (id, key) = if let Some(tag) = schedule_id.strip_prefix('#') {
        (tag, translation::java::COMMANDS_SCHEDULE_CREATED_TAG)
    } else {
        if functions.iter().any(|function| function.is_macro()) {
            return Err(ERROR_MACRO.create_without_context());
        }
        (
            schedule_id,
            translation::java::COMMANDS_SCHEDULE_CREATED_FUNCTION,
        )
    };

    let world = context.source.world();
    // The world clock, which the G phase fires them by (FINAL §3.8), never a region time.
    let tick_time = world.world_clock_age() + i64::from(time);
    world
        .scheduled_functions
        .schedule(schedule_id.to_owned(), tick_time, replace);
    context.source.send_feedback(
        TextComponent::translate_cross(
            key,
            key,
            [
                TextComponent::text(id.to_owned()),
                TextComponent::text(time.to_string()),
                TextComponent::text(tick_time.to_string()),
            ],
        ),
        true,
    );
    Ok(tick_time.rem_euclid(i64::from(i32::MAX)) as i32)
}

struct ScheduleExecutor {
    replace: bool,
}

impl CommandExecutor for ScheduleExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        execute_schedule(context, self.replace)
    }
}

struct ClearExecutor;

impl CommandExecutor for ClearExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        let function_name = StringArgumentType::get(context, "function")?;
        let count = context
            .source
            .world()
            .scheduled_functions
            .remove(function_name);

        if count == 0 {
            return Err(ERROR_CANT_REMOVE
                .create_without_context(TextComponent::text(function_name.to_string())));
        }

        context.source.send_feedback(
            TextComponent::translate_cross(
                translation::java::COMMANDS_SCHEDULE_CLEARED_SUCCESS,
                translation::java::COMMANDS_SCHEDULE_CLEARED_SUCCESS,
                [
                    TextComponent::text(count.to_string()),
                    TextComponent::text(function_name.to_string()),
                ],
            ),
            true,
        );

        Ok(count as i32)
    }
}

pub fn register(dispatcher: &mut CommandDispatcher, registry: &PermissionRegistry) {
    registry.register_permission_or_panic(Permission::new(
        PERMISSION,
        DESCRIPTION,
        PermissionDefault::Op(PermissionLvl::Two),
    ));

    dispatcher.register(
        command("schedule", DESCRIPTION)
            .requires(PERMISSION)
            .then(
                literal("function").then(
                    argument("function", FunctionArgumentType)
                        .suggests(FunctionSuggestionProvider)
                        .then(
                            argument("time", TimeArgumentType::any())
                                .executes(ScheduleExecutor { replace: true })
                                .then(
                                    literal("append").executes(ScheduleExecutor { replace: false }),
                                )
                                .then(
                                    literal("replace").executes(ScheduleExecutor { replace: true }),
                                ),
                        ),
                ),
            )
            .then(
                literal("clear").then(
                    argument("function", IdStringArgumentType)
                        .suggests(ScheduleSuggestionProvider)
                        .executes(ClearExecutor),
                ),
            ),
    );
}
