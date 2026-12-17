use std::sync::atomic::Ordering;

use pumpkin_util::PermissionLvl;
use pumpkin_util::math::experience;
use pumpkin_util::permission::{Permission, PermissionDefault, PermissionRegistry};
use pumpkin_util::text::TextComponent;

use crate::command::argument_builder::{ArgumentBuilder, argument, command, literal};
use crate::command::argument_types::core::integer::IntegerArgumentType;
use crate::command::argument_types::entity::EntityArgumentType;
use crate::command::context::command_context::CommandContext;
use crate::command::errors::error_types::CommandErrorType;
use crate::command::node::dispatcher::CommandDispatcher;
use crate::command::node::{CommandExecutor, CommandExecutorResult};
use crate::command::response_tracker::ResponseTracker;
use crate::entity::EntityBase;
use crate::entity::player::Player;

const DESCRIPTION: &str = "Add, set or query player experience.";
const PERMISSION: &str = "minecraft:command.experience";

const ERROR_SET_POINTS_INVALID: CommandErrorType<0> = CommandErrorType::new(
    "commands.experience.set.points.invalid",
    "commands.experience.set.points.invalid",
);

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Add,
    Set,
    Query,
}

#[derive(Clone, Copy, PartialEq)]
enum ExpType {
    Points,
    Levels,
}

struct ExperienceExecutor {
    mode: Mode,
    exp_type: ExpType,
}

impl ExperienceExecutor {
    fn query(&self, target: &Player) -> i32 {
        let level = target.experience_level.load(Ordering::Relaxed);
        match self.exp_type {
            ExpType::Levels => level,
            ExpType::Points => {
                let points = experience::points_in_level(level) as f32;
                (target.experience_progress.load() * points).floor() as i32
            }
        }
    }

    fn add(&self, target: &Player, amount: i32) {
        match self.exp_type {
            ExpType::Levels => target.add_experience_levels(amount),
            ExpType::Points => target.give_experience_points(amount),
        }
    }

    fn set(&self, target: &Player, amount: i32) -> bool {
        match self.exp_type {
            ExpType::Levels => target.set_experience_level(amount, true),
            ExpType::Points => {
                let level = target.experience_level.load(Ordering::Relaxed);
                if amount >= experience::points_in_level(level) {
                    return false;
                }
                target.set_experience_points(amount);
            }
        }
        true
    }

    const fn success_keys(&self) -> [&'static str; 2] {
        match (self.mode, self.exp_type) {
            (Mode::Set, ExpType::Points) => [
                "commands.experience.set.points.success.single",
                "commands.experience.set.points.success.multiple",
            ],
            (Mode::Set, ExpType::Levels) => [
                "commands.experience.set.levels.success.single",
                "commands.experience.set.levels.success.multiple",
            ],
            (_, ExpType::Points) => [
                "commands.experience.add.points.success.single",
                "commands.experience.add.points.success.multiple",
            ],
            (_, ExpType::Levels) => [
                "commands.experience.add.levels.success.single",
                "commands.experience.add.levels.success.multiple",
            ],
        }
    }
}

impl CommandExecutor for ExperienceExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        let targets = EntityArgumentType::get_players(context, "target")?;
        if self.mode == Mode::Query {
            let target = &targets[0];
            let value = self.query(target);
            let key = match self.exp_type {
                ExpType::Levels => "commands.experience.query.levels",
                ExpType::Points => "commands.experience.query.points",
            };
            context.source.send_feedback(
                TextComponent::translate_cross(
                    key,
                    key,
                    [
                        target.get_display_name(),
                        TextComponent::text(value.to_string()),
                    ],
                ),
                false,
            );
            return Ok(value);
        }

        let amount = IntegerArgumentType::get(context, "amount")?;
        let mut tracker = ResponseTracker::new();
        for target in &targets {
            let is_changed = if self.mode == Mode::Add {
                self.add(target, amount);
                true
            } else {
                self.set(target, amount)
            };
            tracker.track(target.as_ref(), i32::from(is_changed));
        }
        if tracker.total() == 0 {
            return Err(ERROR_SET_POINTS_INVALID.create_without_context());
        }
        Ok(
            tracker.send_feedback(&context.source, true, self.success_keys(), |who| {
                vec![TextComponent::text(amount.to_string()), who]
            }),
        )
    }
}

pub fn register(dispatcher: &mut CommandDispatcher, registry: &PermissionRegistry) {
    registry.register_permission_or_panic(Permission::new(
        PERMISSION,
        DESCRIPTION,
        PermissionDefault::Op(PermissionLvl::Two),
    ));

    let add_node = literal("add").then(
        argument("target", EntityArgumentType::Players).then(
            argument("amount", IntegerArgumentType::any())
                .executes(ExperienceExecutor {
                    mode: Mode::Add,
                    exp_type: ExpType::Points,
                })
                .then(literal("points").executes(ExperienceExecutor {
                    mode: Mode::Add,
                    exp_type: ExpType::Points,
                }))
                .then(literal("levels").executes(ExperienceExecutor {
                    mode: Mode::Add,
                    exp_type: ExpType::Levels,
                })),
        ),
    );

    let set_node = literal("set").then(
        argument("target", EntityArgumentType::Players).then(
            argument("amount", IntegerArgumentType::with_min(0))
                .executes(ExperienceExecutor {
                    mode: Mode::Set,
                    exp_type: ExpType::Points,
                })
                .then(literal("points").executes(ExperienceExecutor {
                    mode: Mode::Set,
                    exp_type: ExpType::Points,
                }))
                .then(literal("levels").executes(ExperienceExecutor {
                    mode: Mode::Set,
                    exp_type: ExpType::Levels,
                })),
        ),
    );

    let query_node = literal("query").then(
        argument("target", EntityArgumentType::Player)
            .then(literal("points").executes(ExperienceExecutor {
                mode: Mode::Query,
                exp_type: ExpType::Points,
            }))
            .then(literal("levels").executes(ExperienceExecutor {
                mode: Mode::Query,
                exp_type: ExpType::Levels,
            })),
    );

    let cmd = command("experience", DESCRIPTION)
        .requires(PERMISSION)
        .then(add_node)
        .then(set_node)
        .then(query_node);

    dispatcher.register_with_aliases(cmd, &["xp"]);
}
