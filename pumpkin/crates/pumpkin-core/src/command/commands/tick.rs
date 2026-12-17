use crate::command::argument_builder::{ArgumentBuilder, argument, command, literal};
use crate::command::argument_types::core::float::FloatArgumentType;
use crate::command::argument_types::time::TimeArgumentType;
use crate::command::context::command_context::CommandContext;
use crate::command::context::command_source::CommandSource;
use crate::command::errors::error_types::CommandErrorType;
use crate::command::node::dispatcher::CommandDispatcher;
use crate::command::node::{CommandExecutor, CommandExecutorResult};
use crate::command::suggestion::provider::{SuggestionProvider, SuggestionProviderResult};
use crate::command::suggestion::suggestions::SuggestionsBuilder;
use pumpkin_data::translation;
use pumpkin_util::PermissionLvl;
use pumpkin_util::permission::{Permission, PermissionDefault, PermissionRegistry};
use pumpkin_util::text::TextComponent;

const DESCRIPTION: &str = "Controls or queries the game's ticking state.";
const PERMISSION: &str = "minecraft:command.tick";

const fn plain_error(key: &'static str) -> CommandErrorType<0> {
    CommandErrorType::new(key, key)
}

static ERROR_STEP: CommandErrorType<0> = plain_error(translation::java::COMMANDS_TICK_STEP_FAIL);
static ERROR_STEP_STOP: CommandErrorType<0> =
    plain_error(translation::java::COMMANDS_TICK_STEP_STOP_FAIL);
static ERROR_SPRINT_STOP: CommandErrorType<0> =
    plain_error(translation::java::COMMANDS_TICK_SPRINT_STOP_FAIL);

fn millis(nanos: i64) -> TextComponent {
    TextComponent::text(format!("{:.1}", nanos as f32 / 1_000_000.0))
}

fn send(source: &CommandSource, key: &'static str, arguments: Vec<TextComponent>, broadcast: bool) {
    source.send_feedback(
        TextComponent::translate_cross(key, key, arguments),
        broadcast,
    );
}

enum SubCommand {
    Query,
    Rate,
    Freeze(bool),
    StepDefault,
    StepTimed,
    StepStop,
    SprintTimed,
    SprintStop,
}

struct TickExecutor(SubCommand);

impl TickExecutor {
    fn query(source: &CommandSource) -> i32 {
        let server = source.server();
        let manager = &server.tick_rate_manager;
        let average = server.get_average_tick_time_nanos();
        let target = manager.nanoseconds_per_tick();
        let rate = TextComponent::text(format!("{:.1}", manager.tickrate()));
        if manager.is_sprinting() {
            send(
                source,
                translation::java::COMMANDS_TICK_STATUS_SPRINTING,
                vec![],
                false,
            );
            send(
                source,
                translation::java::COMMANDS_TICK_QUERY_RATE_SPRINTING,
                vec![rate, millis(average)],
                false,
            );
        } else {
            let status = if manager.is_frozen() {
                translation::java::COMMANDS_TICK_STATUS_FROZEN
            } else if target < average {
                translation::java::COMMANDS_TICK_STATUS_LAGGING
            } else {
                translation::java::COMMANDS_TICK_STATUS_RUNNING
            };
            send(source, status, vec![], false);
            send(
                source,
                translation::java::COMMANDS_TICK_QUERY_RATE_RUNNING,
                vec![rate, millis(average), millis(target)],
                false,
            );
        }

        let mut samples = server.get_tick_times_nanos_copy();
        samples.sort_unstable();
        let count = samples.len();
        send(
            source,
            translation::java::COMMANDS_TICK_QUERY_PERCENTILES,
            vec![
                millis(samples[count / 2]),
                millis(samples[count * 95 / 100]),
                millis(samples[count * 99 / 100]),
                TextComponent::text(count.to_string()),
            ],
            false,
        );
        // S11 (FINAL §3.13): in `regions` mode the lines above are the server tick's (G); one
        // more line names the region at the sender, the slowest region and the count.
        if let Some(line) =
            super::regions::summary_line(server, source.world.as_ref(), source.position)
        {
            source.send_feedback(line, false);
        }
        manager.tickrate() as i32
    }

    fn step(source: &CommandSource, ticks: i32) -> CommandExecutorResult {
        let server = source.server();
        if !server.tick_rate_manager.step_game_if_paused(server, ticks) {
            return Err(ERROR_STEP.create_without_context());
        }
        send(
            source,
            translation::java::COMMANDS_TICK_STEP_SUCCESS,
            vec![TextComponent::text(ticks.to_string())],
            true,
        );
        Ok(1)
    }
}

impl CommandExecutor for TickExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        let source = context.source.as_ref();
        let server = source.server();
        let manager = &server.tick_rate_manager;

        match self.0 {
            SubCommand::Query => return Ok(Self::query(source)),
            SubCommand::Rate => {
                let rate = FloatArgumentType::get(context, "rate")?;
                manager.set_tick_rate(server, rate);
                send(
                    source,
                    translation::java::COMMANDS_TICK_RATE_SUCCESS,
                    vec![TextComponent::text(format!("{rate:.1}"))],
                    true,
                );
                return Ok(rate as i32);
            }
            SubCommand::Freeze(freeze) => {
                if freeze {
                    manager.stop_sprinting(server);
                    manager.stop_stepping(server);
                }
                manager.set_frozen(server, freeze);
                let status = if freeze {
                    translation::java::COMMANDS_TICK_STATUS_FROZEN
                } else {
                    translation::java::COMMANDS_TICK_STATUS_RUNNING
                };
                send(source, status, vec![], true);
                return Ok(i32::from(freeze));
            }
            SubCommand::StepDefault => return Self::step(source, 1),
            SubCommand::StepTimed => {
                return Self::step(source, TimeArgumentType::get(context, "time")?);
            }
            SubCommand::StepStop => {
                if !manager.stop_stepping(server) {
                    return Err(ERROR_STEP_STOP.create_without_context());
                }
                send(
                    source,
                    translation::java::COMMANDS_TICK_STEP_STOP_SUCCESS,
                    vec![],
                    true,
                );
            }
            SubCommand::SprintTimed => {
                let ticks = TimeArgumentType::get(context, "time")?;
                if manager.request_game_to_sprint(server, i64::from(ticks)) {
                    send(
                        source,
                        translation::java::COMMANDS_TICK_SPRINT_STOP_SUCCESS,
                        vec![],
                        true,
                    );
                }
                send(
                    source,
                    translation::java::COMMANDS_TICK_STATUS_SPRINTING,
                    vec![],
                    true,
                );
            }
            SubCommand::SprintStop => {
                if !manager.stop_sprinting(server) {
                    return Err(ERROR_SPRINT_STOP.create_without_context());
                }
                send(
                    source,
                    translation::java::COMMANDS_TICK_SPRINT_STOP_SUCCESS,
                    vec![],
                    true,
                );
            }
        }
        Ok(1)
    }
}

struct TickSuggestionProvider(&'static [&'static str]);

impl SuggestionProvider for TickSuggestionProvider {
    fn suggest(
        &self,
        _context: &CommandContext,
        mut builder: SuggestionsBuilder,
    ) -> SuggestionProviderResult {
        for suggestion in self.0 {
            builder = builder.filter_and_suggest_one(*suggestion);
        }
        builder.build()
    }
}

const fn time_argument() -> TimeArgumentType {
    TimeArgumentType::new(1)
}

pub fn register(dispatcher: &mut CommandDispatcher, registry: &PermissionRegistry) {
    registry.register_permission_or_panic(Permission::new(
        PERMISSION,
        DESCRIPTION,
        PermissionDefault::Op(PermissionLvl::Three),
    ));

    dispatcher.register(
        command("tick", DESCRIPTION)
            .requires(PERMISSION)
            .then(literal("query").executes(TickExecutor(SubCommand::Query)))
            .then(
                literal("rate").then(
                    argument("rate", FloatArgumentType::new(1.0, 10000.0))
                        .suggests(TickSuggestionProvider(&["20"]))
                        .executes(TickExecutor(SubCommand::Rate)),
                ),
            )
            .then(literal("freeze").executes(TickExecutor(SubCommand::Freeze(true))))
            .then(literal("unfreeze").executes(TickExecutor(SubCommand::Freeze(false))))
            .then(
                literal("step")
                    .then(literal("stop").executes(TickExecutor(SubCommand::StepStop)))
                    .then(
                        argument("time", time_argument())
                            .suggests(TickSuggestionProvider(&["1t", "1s"]))
                            .executes(TickExecutor(SubCommand::StepTimed)),
                    )
                    .executes(TickExecutor(SubCommand::StepDefault)),
            )
            .then(
                literal("sprint")
                    .then(literal("stop").executes(TickExecutor(SubCommand::SprintStop)))
                    .then(
                        argument("time", time_argument())
                            .suggests(TickSuggestionProvider(&["60s", "1d", "3d"]))
                            .executes(TickExecutor(SubCommand::SprintTimed)),
                    ),
            ),
    );
}
