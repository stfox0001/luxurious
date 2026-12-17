use std::sync::Arc;

use crate::command::argument_builder::{
    ArgumentBuilder, LiteralArgumentBuilder, argument, command, literal,
};
use crate::command::argument_types::entity::EntityArgumentType;
use crate::command::argument_types::named::{NamedArgumentType, SwingAnimationType};
use crate::command::argument_types::time::TimeArgumentType;
use crate::command::context::command_context::CommandContext;
use crate::command::context::command_source::CommandSource;
use crate::command::errors::error_types::CommandErrorType;
use crate::command::node::dispatcher::CommandDispatcher;
use crate::command::node::{CommandExecutor, CommandExecutorResult};
use crate::entity::EntityBase;
use pumpkin_data::translation;
use pumpkin_protocol::java::client::play::CSwingArm;
use pumpkin_util::PermissionLvl;
use pumpkin_util::permission::{Permission, PermissionDefault, PermissionRegistry};
use pumpkin_util::text::TextComponent;

const DESCRIPTION: &str = "Causes entities to swing their arm.";

const PERMISSION: &str = "minecraft:command.swing";

const ARG_TARGETS: &str = "targets";

const ERROR_NO_LIVING_ENTITY: CommandErrorType<0> = CommandErrorType::new(
    translation::java::COMMANDS_SWING_FAILED_NOTLIVING,
    translation::java::COMMANDS_SWING_FAILED_NOTLIVING,
);

const ARG_ANIMATION: &str = "animation";
const ARG_DURATION: &str = "duration";

#[derive(Clone, Copy)]
enum HandType {
    MainHand,
    OffHand,
}

const DEFAULT_ANIMATION: (SwingAnimationType, i32) = (SwingAnimationType(1), 6);

fn perform_swing(
    source: &CommandSource,
    targets: &[Arc<dyn EntityBase>],
    hand: HandType,
    (animation, duration): (SwingAnimationType, i32),
) -> CommandExecutorResult {
    let mut living_count = 0;
    let mut first_living = None;

    for target in targets {
        if let Some(living) = target.get_living_entity() {
            living.swing(&CSwingArm {
                entity_id: living.entity_id().into(),
                off_hand: matches!(hand, HandType::OffHand),
                animation: animation.0,
                duration,
            });
            if first_living.is_none() {
                first_living = Some(target);
            }
            living_count += 1;
        }
    }

    if living_count == 0 {
        return Err(ERROR_NO_LIVING_ENTITY.create_without_context());
    }

    let msg = if living_count == 1 {
        let target = first_living.unwrap_or(&targets[0]);
        TextComponent::translate_cross(
            translation::java::COMMANDS_SWING_SUCCESS_SINGLE,
            translation::java::COMMANDS_SWING_SUCCESS_SINGLE,
            [target.get_display_name()],
        )
    } else {
        TextComponent::translate_cross(
            translation::java::COMMANDS_SWING_SUCCESS_MULTIPLE,
            translation::java::COMMANDS_SWING_SUCCESS_MULTIPLE,
            [TextComponent::text(living_count.to_string())],
        )
    };

    source.send_feedback(msg, true);

    Ok(living_count)
}

struct TargetsExecutor(HandType);

impl CommandExecutor for TargetsExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        let targets = EntityArgumentType::get_entities(context, ARG_TARGETS)?;
        let animation = context
            .get_argument::<SwingAnimationType>(ARG_ANIMATION)
            .copied()
            .unwrap_or(DEFAULT_ANIMATION.0);
        let duration = TimeArgumentType::get(context, ARG_DURATION).unwrap_or(DEFAULT_ANIMATION.1);
        perform_swing(
            context.source.as_ref(),
            &targets,
            self.0,
            (animation, duration),
        )
    }
}

struct SelfExecutor;

impl CommandExecutor for SelfExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        let target = context.source.entity_or_err()?;
        perform_swing(
            context.source.as_ref(),
            &[target],
            HandType::MainHand,
            DEFAULT_ANIMATION,
        )
    }
}

fn hand_branch(name: &'static str, hand: HandType) -> LiteralArgumentBuilder {
    literal(name).executes(TargetsExecutor(hand)).then(
        argument(ARG_ANIMATION, NamedArgumentType::swing_animation())
            .executes(TargetsExecutor(hand))
            .then(argument(ARG_DURATION, TimeArgumentType::new(1)).executes(TargetsExecutor(hand))),
    )
}

pub fn register(dispatcher: &mut CommandDispatcher, registry: &PermissionRegistry) {
    registry.register_permission_or_panic(Permission::new(
        PERMISSION,
        DESCRIPTION,
        PermissionDefault::Op(PermissionLvl::Two),
    ));

    dispatcher.register(
        command("swing", DESCRIPTION)
            .requires(PERMISSION)
            .then(
                argument(ARG_TARGETS, EntityArgumentType::Entities)
                    .executes(TargetsExecutor(HandType::MainHand))
                    .then(hand_branch("mainhand", HandType::MainHand))
                    .then(hand_branch("offhand", HandType::OffHand)),
            )
            .executes(SelfExecutor),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn parse_swing() {
        let mut dispatcher = CommandDispatcher::new();
        let registry = PermissionRegistry::default();
        register(&mut dispatcher, &registry);

        let source = Arc::new(CommandSource::dummy());

        let result = dispatcher.parse_input("swing", &source);
        assert!(result.errors.is_empty());

        let result = dispatcher.parse_input("swing @e", &source);
        assert!(result.errors.is_empty());

        let result = dispatcher.parse_input("swing @e mainhand", &source);
        assert!(result.errors.is_empty());

        let result = dispatcher.parse_input("swing @e mainhand stab 2s", &source);
        assert!(result.errors.is_empty());

        let result = dispatcher.parse_input("swing @e offhand", &source);
        assert!(result.errors.is_empty());
    }
}
