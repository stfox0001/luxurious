use pumpkin_data::game_rules::{GameRule, GameRuleRegistry, GameRuleValue};
use pumpkin_util::PermissionLvl;
use pumpkin_util::permission::{Permission, PermissionDefault, PermissionRegistry};
use pumpkin_util::text::TextComponent;

use crate::command::CommandSource;
use crate::command::argument_builder::{ArgumentBuilder, argument, command, literal};
use crate::command::argument_types::core::bool::BoolArgumentType;
use crate::command::argument_types::core::integer::IntegerArgumentType;
use crate::command::context::command_context::CommandContext;
use crate::command::errors::error_types::CommandErrorType;
use crate::command::node::dispatcher::CommandDispatcher;
use crate::command::node::{CommandExecutor, CommandExecutorResult};

const DESCRIPTION: &str = "Sets or queries a game rule value.";
const PERMISSION: &str = "minecraft:command.gamerule";

static ERROR_NOT_SET: CommandErrorType<2> =
    CommandErrorType::new("commands.gamerule.not_set", "commands.gamerule.not_set");

const fn command_result(value: &GameRuleValue<i64, bool>) -> i32 {
    match value {
        GameRuleValue::Int(value) => *value as i32,
        GameRuleValue::Bool(value) => *value as i32,
    }
}

struct QueryExecutor(GameRule);

impl CommandExecutor for QueryExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        let key = TextComponent::text(self.0.to_string());
        let game_rule = context.world().get_game_rule(&self.0);
        let value = TextComponent::text(game_rule.to_string());

        context.source.send_feedback(
            TextComponent::translate_cross(
                "commands.gamerule.query",
                "commands.gamerule.query",
                [key, value],
            ),
            false,
        );

        Ok(command_result(&game_rule))
    }
}

struct SetExecutor(GameRule);

impl CommandExecutor for SetExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        let world = context.world();
        let current = world.get_game_rule(&self.0);
        let value = match current {
            GameRuleValue::Int(_) => {
                GameRuleValue::Int(i64::from(IntegerArgumentType::get(context, "value")?))
            }
            GameRuleValue::Bool(_) => GameRuleValue::Bool(BoolArgumentType::get(context, "value")?),
        };
        let result = command_result(&value);
        let texts = [
            TextComponent::text(self.0.to_string()),
            TextComponent::text(value.to_string()),
        ];
        if result == command_result(&current) {
            return Err(ERROR_NOT_SET.create_without_context_args_slice(&texts));
        }
        world.set_game_rule(&self.0, value);
        context.source.send_feedback(
            TextComponent::translate_cross("commands.gamerule.set", "commands.gamerule.set", texts),
            true,
        );
        Ok(result)
    }
}

pub fn register(dispatcher: &mut CommandDispatcher, registry: &PermissionRegistry) {
    registry.register_permission_or_panic(Permission::new(
        PERMISSION,
        DESCRIPTION,
        PermissionDefault::Op(PermissionLvl::Two),
    ));

    let mut cmd = command("gamerule", DESCRIPTION).requires(PERMISSION);
    let rule_registry = GameRuleRegistry::default();

    // Vanilla takes each rule by its name and by its namespaced id.
    for rule in GameRule::all() {
        for name in [rule.to_string(), format!("minecraft:{rule}")] {
            let enabled_rule = rule.clone();
            // Vanilla only registers the rules this world's features enable.
            let rule_literal = literal(name)
                .requires(move |source: &CommandSource| {
                    source.server.as_ref().is_none_or(|server| {
                        server.level_info.load().is_game_rule_enabled(&enabled_rule)
                    })
                })
                .executes(QueryExecutor(rule.clone()));
            let branch = match rule_registry.get(rule) {
                GameRuleValue::Int(_) => {
                    let arg = rule
                        .int_bounds()
                        .map_or_else(IntegerArgumentType::any, |(min, max)| {
                            IntegerArgumentType::new(min, max)
                        });
                    rule_literal.then(argument("value", arg).executes(SetExecutor(rule.clone())))
                }
                GameRuleValue::Bool(_) => rule_literal
                    .then(argument("value", BoolArgumentType).executes(SetExecutor(rule.clone()))),
            };
            cmd = cmd.then(branch);
        }
    }

    dispatcher.register(cmd);
}
