use std::sync::Arc;

use pumpkin_command::execution::{
    ChainModifiers, ExecutionControl, ModifierStep, QueuedExecutor, QueuedModifier,
};
use pumpkin_command::source::ReturnValue;
use pumpkin_util::PermissionLvl;
use pumpkin_util::permission::{Permission, PermissionDefault, PermissionRegistry};

use crate::command::CommandSource;
use crate::command::argument_builder::{ArgumentBuilder, argument, command, literal};
use crate::command::argument_types::core::integer::IntegerArgumentType;
use crate::command::context::command_context::CommandContext;
use crate::command::errors::command_syntax_error::CommandSyntaxError;
use crate::command::node::dispatcher::CommandDispatcher;
use crate::command::node::{RedirectModifier, Redirection};

const DESCRIPTION: &str = "Controls execution flow in functions and sets return values.";
const PERMISSION: &str = "minecraft:command.return";

struct ReturnExecutor {
    is_failure: bool,
}

impl QueuedExecutor<CommandSource> for ReturnExecutor {
    fn run(
        &self,
        context: &CommandContext,
        _modifiers: ChainModifiers,
        control: &mut ExecutionControl<'_, CommandSource>,
    ) -> Result<(), CommandSyntaxError> {
        let value = if self.is_failure {
            ReturnValue::Failure
        } else {
            ReturnValue::Success(IntegerArgumentType::get(context, "value")?)
        };
        context.source.command_result_taker.call(value);
        control.return_from_frame(value);
        Ok(())
    }
}

struct ReturnRunModifier;

impl QueuedModifier<CommandSource> for ReturnRunModifier {
    fn apply(
        &self,
        mut step: ModifierStep<CommandSource>,
        control: &mut ExecutionControl<'_, CommandSource>,
    ) {
        if step.sources.is_empty() {
            if step.modifiers.returns {
                control.queue_fallthrough();
            }
            return;
        }
        control.discard_frame();
        step.modifiers.returns = true;
        control.queue_continuation(step);
    }
}

pub fn register(dispatcher: &mut CommandDispatcher, registry: &PermissionRegistry) {
    registry.register_permission_or_panic(Permission::new(
        PERMISSION,
        DESCRIPTION,
        PermissionDefault::Op(PermissionLvl::Two),
    ));

    dispatcher.register(
        command("return", DESCRIPTION)
            .requires(PERMISSION)
            .then(
                argument("value", IntegerArgumentType::any())
                    .executes_queued(ReturnExecutor { is_failure: false }),
            )
            .then(literal("fail").executes_queued(ReturnExecutor { is_failure: true }))
            .then(literal("run").redirect_with_modifier(
                Redirection::Root,
                RedirectModifier::Queued(Arc::new(ReturnRunModifier)),
            )),
    );
}
