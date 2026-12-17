use std::sync::{Arc, PoisonError};

use pumpkin_data::dimension::Dimension;
use pumpkin_data::translation;
use pumpkin_util::PermissionLvl;
use pumpkin_util::identifier::Identifier;
use pumpkin_util::permission::{Permission, PermissionDefault, PermissionRegistry};
use pumpkin_util::text::TextComponent;

use crate::command::argument_builder::{ArgumentBuilder, argument, command, literal};
use crate::command::argument_types::core::float::FloatArgumentType;
use crate::command::argument_types::identifier::IdentifierArgumentType;
use crate::command::argument_types::registry_id::RegistryIdArgumentType;
use crate::command::argument_types::time::TimeArgumentType;
use crate::command::context::command_context::CommandContext;
use crate::command::errors::command_syntax_error::CommandSyntaxError;
use crate::command::errors::error_types::CommandErrorType;
use crate::command::node::dispatcher::CommandDispatcher;
use crate::command::node::{CommandExecutor, CommandExecutorResult};
use crate::command::suggestion::provider::{SuggestionProvider, SuggestionProviderResult};
use crate::command::suggestion::suggestions::SuggestionsBuilder;
use crate::plugin::api::events::world::time_skip::TimeSkipEvent;
use crate::world::World;
use crate::world::time::LevelTime;

const DESCRIPTION: &str = "Query or modify the world time and clocks.";
const PERMISSION: &str = "minecraft:command.time";

const OVERWORLD_CLOCK: &str = "minecraft:overworld";
const END_CLOCK: &str = "minecraft:the_end";

const NO_DEFAULT_CLOCK_ERROR: CommandErrorType<1> = CommandErrorType::new(
    translation::java::COMMANDS_TIME_NO_DEFAULT_CLOCK,
    translation::java::COMMANDS_TIME_NO_DEFAULT_CLOCK,
);
const NO_TIME_MARKER_FOUND_ERROR: CommandErrorType<2> = CommandErrorType::new(
    translation::java::COMMANDS_TIME_NO_TIME_MARKER_FOUND,
    translation::java::COMMANDS_TIME_NO_TIME_MARKER_FOUND,
);
const WRONG_TIMELINE_FOR_CLOCK_ERROR: CommandErrorType<2> = CommandErrorType::new(
    translation::java::COMMANDS_TIME_WRONG_TIMELINE_FOR_CLOCK,
    translation::java::COMMANDS_TIME_WRONG_TIMELINE_FOR_CLOCK,
);
const ALREADY_AT_TIME_MARKER_ERROR: CommandErrorType<2> = CommandErrorType::new(
    translation::java::COMMANDS_TIME_SET_ALREADY_AT_TIME_MARKER,
    translation::java::COMMANDS_TIME_SET_ALREADY_AT_TIME_MARKER,
);
const ALREADY_AT_TIME_ERROR: CommandErrorType<2> = CommandErrorType::new(
    translation::java::COMMANDS_TIME_SET_ALREADY_AT_TIME,
    translation::java::COMMANDS_TIME_SET_ALREADY_AT_TIME,
);
const ALREADY_PAUSED_ERROR: CommandErrorType<1> = CommandErrorType::new(
    translation::java::COMMANDS_TIME_PAUSE_ALREADY_PAUSED,
    translation::java::COMMANDS_TIME_PAUSE_ALREADY_PAUSED,
);
const ALREADY_RUNNING_ERROR: CommandErrorType<1> = CommandErrorType::new(
    translation::java::COMMANDS_TIME_PAUSE_ALREADY_RUNNING,
    translation::java::COMMANDS_TIME_PAUSE_ALREADY_RUNNING,
);
const ALREADY_SAME_RATE_ERROR: CommandErrorType<2> = CommandErrorType::new(
    translation::java::COMMANDS_TIME_RATE_ALREADY_SAME,
    translation::java::COMMANDS_TIME_RATE_ALREADY_SAME,
);

/// The timelines of the overworld clock with their period.
const TIMELINES: [(&str, Option<i64>); 4] = [
    ("minecraft:day", Some(24_000)),
    ("minecraft:early_game", None),
    ("minecraft:moon", Some(192_000)),
    ("minecraft:villager_schedule", Some(24_000)),
];

/// The markers of the day timeline: name, tick of the day, shown in suggestions.
const TIME_MARKERS: [(&str, i64, bool); 6] = [
    ("minecraft:day", 1000, true),
    ("minecraft:midnight", 18_000, true),
    ("minecraft:night", 13_000, true),
    ("minecraft:noon", 6000, true),
    ("minecraft:roll_village_siege", 18_000, false),
    ("minecraft:wake_up_from_sleep", 0, false),
];
const DAY_TICKS: i64 = 24_000;

#[derive(Clone, Copy)]
enum Action {
    Set,
    SetToMarker,
    Add,
    Pause(bool),
    Rate,
    QueryTime,
    QueryTimeline,
    QueryRepetitions,
}

fn wrap_time(ticks: i64) -> i32 {
    (ticks % i64::from(i32::MAX)) as i32
}

/// The next time after `total` at which the marker is reached.
const fn next_marker_time(total: i64, marker: i64) -> i64 {
    let duration = marker - total % DAY_TICKS;
    total
        + if duration > 0 {
            duration
        } else {
            DAY_TICKS + duration
        }
}

fn default_clock(world: &World) -> Option<&'static str> {
    let dimension = &world.dimension;
    if *dimension == Dimension::THE_NETHER {
        None
    } else if *dimension == Dimension::THE_END {
        Some(END_CLOCK)
    } else {
        Some(OVERWORLD_CLOCK)
    }
}

fn clock_name(context: &CommandContext, has_clock: bool) -> Result<String, CommandSyntaxError> {
    if has_clock {
        return Ok(IdentifierArgumentType::get(context, "clock")?.to_string());
    }
    let world = context.source.world();
    default_clock(world).map(str::to_string).ok_or_else(|| {
        NO_DEFAULT_CLOCK_ERROR
            .create_without_context(TextComponent::text(world.dimension.minecraft_name))
    })
}

/// Each world keeps the clock of its dimension; the clock of another dimension is that of the
/// first world with it.
fn clock_world(context: &CommandContext, clock: &str) -> Arc<World> {
    let world = context.source.world();
    if default_clock(world) == Some(clock) {
        return world.clone();
    }
    context
        .server()
        .worlds
        .load()
        .iter()
        .find(|other| default_clock(other) == Some(clock))
        .unwrap_or(world)
        .clone()
}

fn read_time(world: &World) -> LevelTime {
    world
        .level_time
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

fn change_time(world: &World, change: impl FnOnce(&mut LevelTime)) -> i64 {
    let time = {
        let mut guard = world
            .level_time
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        change(&mut guard);
        guard.clone()
    };
    time.send_time(world);
    time.time_of_day
}

/// The ticks to skip after the plugins had their say, or `None` if one of them cancelled it.
fn skip_amount(context: &CommandContext, ticks: i64) -> Option<i64> {
    let server = context.server();
    let event = server.plugin_manager.fire_blocking(
        server,
        TimeSkipEvent::new(ticks).in_world(context.source.world().clone()),
    );
    (!event.cancelled).then_some(event.skip_amount)
}

fn timeline(
    context: &CommandContext,
    clock: &str,
) -> Result<(String, Option<i64>), CommandSyntaxError> {
    let name = IdentifierArgumentType::get(context, "timeline")?.to_string();
    TIMELINES
        .iter()
        .find(|(timeline, _)| *timeline == name && clock == OVERWORLD_CLOCK)
        .map(|(_, period)| (name.clone(), *period))
        .ok_or_else(|| {
            WRONG_TIMELINE_FOR_CLOCK_ERROR.create_without_context(
                TextComponent::text(name),
                TextComponent::text(clock.to_string()),
            )
        })
}

struct TimeExecutor {
    action: Action,
    has_clock: bool,
}

impl CommandExecutor for TimeExecutor {
    #[expect(
        clippy::too_many_lines,
        reason = "one arm for each branch of the command"
    )]
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        let clock = clock_name(context, self.has_clock)?;
        let world = clock_world(context, &clock);
        let current = read_time(&world);
        let total = current.time_of_day;
        let clock_text = TextComponent::text(clock.clone());
        let feedback = |java: &'static str, bedrock: &'static str, value: Option<String>, ops| {
            let mut arguments = vec![clock_text.clone()];
            arguments.extend(value.map(TextComponent::text));
            context.source.send_feedback(
                TextComponent::translate_cross(java, bedrock, arguments),
                ops,
            );
        };

        match self.action {
            Action::Set => {
                let wanted = i64::from(TimeArgumentType::get(context, "time")?);
                let time =
                    skip_amount(context, wanted - total).map_or(wanted, |skipped| total + skipped);
                if time == total {
                    return Err(ALREADY_AT_TIME_ERROR.create_without_context(
                        clock_text,
                        TextComponent::text(time.to_string()),
                    ));
                }
                change_time(&world, |level| level.set_time(time));
                feedback(
                    translation::java::COMMANDS_TIME_SET_ABSOLUTE,
                    translation::bedrock::COMMANDS_TIME_SET,
                    Some(time.to_string()),
                    true,
                );
                Ok(wrap_time(time))
            }
            Action::SetToMarker => {
                let marker = IdentifierArgumentType::get(context, "timemarker")?.to_string();
                let found = TIME_MARKERS
                    .iter()
                    .find(|(name, ..)| *name == marker && clock == OVERWORLD_CLOCK);
                let Some((_, ticks, _)) = found else {
                    return Err(NO_TIME_MARKER_FOUND_ERROR
                        .create_without_context(TextComponent::text(marker), clock_text));
                };
                let skipped = skip_amount(context, next_marker_time(total, *ticks) - total)
                    .filter(|skipped| *skipped != 0);
                let Some(skipped) = skipped else {
                    return Err(ALREADY_AT_TIME_MARKER_ERROR
                        .create_without_context(clock_text, TextComponent::text(marker)));
                };
                let time = change_time(&world, |level| level.set_time(total + skipped));
                feedback(
                    translation::java::COMMANDS_TIME_SET_TIME_MARKER,
                    translation::bedrock::COMMANDS_TIME_SET,
                    Some(marker),
                    true,
                );
                Ok(wrap_time(time))
            }
            Action::Add => {
                let ticks = i64::from(TimeArgumentType::get(context, "time")?);
                let time = skip_amount(context, ticks).map_or(total, |skipped| {
                    change_time(&world, |level| level.add_time(skipped))
                });
                feedback(
                    translation::java::COMMANDS_TIME_SET_ABSOLUTE,
                    translation::bedrock::COMMANDS_TIME_ADDED,
                    Some(time.to_string()),
                    true,
                );
                Ok(wrap_time(time))
            }
            Action::Pause(paused) => {
                if current.paused == paused {
                    let error = if paused {
                        &ALREADY_PAUSED_ERROR
                    } else {
                        &ALREADY_RUNNING_ERROR
                    };
                    return Err(error.create_without_context(clock_text));
                }
                change_time(&world, |level| level.set_paused(paused));
                let key = if paused {
                    translation::java::COMMANDS_TIME_PAUSE
                } else {
                    translation::java::COMMANDS_TIME_RESUME
                };
                feedback(key, key, None, true);
                Ok(1)
            }
            Action::Rate => {
                let rate = FloatArgumentType::get(context, "rate")?;
                let shown = format!("{rate:?}");
                if current.rate == rate {
                    return Err(ALREADY_SAME_RATE_ERROR
                        .create_without_context(clock_text, TextComponent::text(shown)));
                }
                change_time(&world, |level| level.set_rate(rate));
                feedback(
                    translation::java::COMMANDS_TIME_RATE,
                    translation::java::COMMANDS_TIME_RATE,
                    Some(shown),
                    true,
                );
                Ok(1)
            }
            Action::QueryTime => {
                feedback(
                    translation::java::COMMANDS_TIME_QUERY_ABSOLUTE,
                    translation::java::COMMANDS_TIME_QUERY_ABSOLUTE,
                    Some(total.to_string()),
                    false,
                );
                Ok(wrap_time(total))
            }
            Action::QueryTimeline | Action::QueryRepetitions => {
                let (name, period) = timeline(context, &clock)?;
                let (key, value) = if matches!(self.action, Action::QueryTimeline) {
                    (
                        translation::java::COMMANDS_TIME_QUERY_TIMELINE,
                        period.map_or(total, |period| total % period),
                    )
                } else {
                    (
                        translation::java::COMMANDS_TIME_QUERY_TIMELINE_REPETITIONS,
                        period.map_or(0, |period| total / period),
                    )
                };
                context.source.send_feedback(
                    TextComponent::translate_cross(
                        key,
                        key,
                        [
                            TextComponent::text(name),
                            TextComponent::text(value.to_string()),
                        ],
                    ),
                    false,
                );
                Ok(wrap_time(value))
            }
        }
    }
}

struct GameTimeExecutor;

impl CommandExecutor for GameTimeExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        let game_time = read_time(context.source.world()).query_gametime();
        context.source.send_feedback(
            TextComponent::translate_cross(
                translation::java::COMMANDS_TIME_QUERY_GAMETIME,
                translation::bedrock::COMMANDS_TIME_QUERY_GAMETIME,
                [TextComponent::text(game_time.to_string())],
            ),
            false,
        );
        Ok(wrap_time(game_time))
    }
}

/// Suggests the timelines of the clock, or its markers.
struct ClockSuggestions {
    markers: bool,
    has_clock: bool,
}

impl SuggestionProvider for ClockSuggestions {
    fn suggest(
        &self,
        context: &CommandContext,
        builder: SuggestionsBuilder,
    ) -> SuggestionProviderResult {
        if !clock_name(context, self.has_clock).is_ok_and(|clock| clock == OVERWORLD_CLOCK) {
            return builder.build();
        }
        if self.markers {
            builder.filter_and_suggest_iter(
                TIME_MARKERS
                    .iter()
                    .filter(|(_, _, shown)| *shown)
                    .map(|(name, ..)| *name),
            )
        } else {
            builder.filter_and_suggest_iter(TIMELINES.iter().map(|(name, _)| *name))
        }
        .build()
    }
}

macro_rules! clock_branches {
    ($builder:expr, $query:expr, $has_clock:expr) => {{
        let executor = |action| TimeExecutor {
            action,
            has_clock: $has_clock,
        };
        $builder
            .then(
                literal("set")
                    .then(
                        argument("time", TimeArgumentType::new(0)).executes(executor(Action::Set)),
                    )
                    .then(
                        argument("timemarker", IdentifierArgumentType)
                            .suggests(ClockSuggestions {
                                markers: true,
                                has_clock: $has_clock,
                            })
                            .executes(executor(Action::SetToMarker)),
                    ),
            )
            .then(literal("add").then(
                argument("time", TimeArgumentType::new(i32::MIN)).executes(executor(Action::Add)),
            ))
            .then(literal("pause").executes(executor(Action::Pause(true))))
            .then(literal("resume").executes(executor(Action::Pause(false))))
            .then(
                literal("rate").then(
                    argument("rate", FloatArgumentType::new(1.0e-5, 1000.0))
                        .executes(executor(Action::Rate)),
                ),
            )
            .then(
                $query
                    .then(literal("time").executes(executor(Action::QueryTime)))
                    .then(
                        argument(
                            "timeline",
                            RegistryIdArgumentType::known_resource(
                                Identifier::vanilla_static("timeline"),
                                |id| TIMELINES.iter().any(|(timeline, _)| *timeline == id),
                            ),
                        )
                        .suggests(ClockSuggestions {
                            markers: false,
                            has_clock: $has_clock,
                        })
                        .executes(executor(Action::QueryTimeline))
                        .then(literal("repetition").executes(executor(Action::QueryRepetitions))),
                    ),
            )
    }};
}

pub fn register(dispatcher: &mut CommandDispatcher, registry: &PermissionRegistry) {
    registry.register_permission_or_panic(Permission::new(
        PERMISSION,
        DESCRIPTION,
        PermissionDefault::Op(PermissionLvl::Two),
    ));

    let of_clock = literal("of").then(clock_branches!(
        argument(
            "clock",
            RegistryIdArgumentType::known_resource(
                Identifier::vanilla_static("world_clock"),
                |id| id == OVERWORLD_CLOCK || id == END_CLOCK
            )
        ),
        literal("query"),
        true
    ));

    dispatcher.register(
        clock_branches!(
            command("time", DESCRIPTION).requires(PERMISSION),
            literal("query").then(literal("gametime").executes(GameTimeExecutor)),
            false
        )
        .then(of_clock),
    );
}

#[cfg(test)]
mod tests {
    use super::next_marker_time;

    #[test]
    fn a_marker_is_always_reached_in_the_future() {
        assert_eq!(next_marker_time(0, 1000), 1000);
        assert_eq!(next_marker_time(1000, 1000), 25_000);
        assert_eq!(next_marker_time(50_000, 1000), 73_000);
        assert_eq!(next_marker_time(48_500, 1000), 49_000);
    }
}
