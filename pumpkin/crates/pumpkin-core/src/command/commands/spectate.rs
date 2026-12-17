use pumpkin_data::entity::EntityType;
use pumpkin_data::translation;
use pumpkin_util::PermissionLvl;
use pumpkin_util::permission::{Permission, PermissionDefault, PermissionRegistry};
use pumpkin_util::text::TextComponent;

use crate::command::argument_builder::{ArgumentBuilder, argument, command};
use crate::command::argument_types::entity::EntityArgumentType;
use crate::command::context::command_context::CommandContext;
use crate::command::errors::command_syntax_error::CommandSyntaxError;
use crate::command::errors::error_types::CommandErrorType;
use crate::command::node::dispatcher::CommandDispatcher;
use crate::command::node::{CommandExecutor, CommandExecutorResult};
use crate::entity::EntityBase;
use crate::entity::player::Player;

const DESCRIPTION: &str = "Allows a player in spectator mode to spectate a given target entity.";
const PERMISSION: &str = "minecraft:command.spectate";

const ERROR_NOT_SPECTATOR: CommandErrorType<1> = CommandErrorType::new(
    translation::java::COMMANDS_SPECTATE_NOT_SPECTATOR,
    translation::java::COMMANDS_SPECTATE_NOT_SPECTATOR,
);

const ERROR_SELF: CommandErrorType<0> = CommandErrorType::new(
    translation::java::COMMANDS_SPECTATE_SELF,
    translation::java::COMMANDS_SPECTATE_SELF,
);

const ERROR_CANNOT_SPECTATE: CommandErrorType<1> = CommandErrorType::new(
    translation::java::COMMANDS_SPECTATE_CANNOT_SPECTATE,
    translation::java::COMMANDS_SPECTATE_CANNOT_SPECTATE,
);

fn check_spectator(player: &Player) -> Result<(), CommandSyntaxError> {
    if player.is_spectator() {
        Ok(())
    } else {
        Err(ERROR_NOT_SPECTATOR.create_without_context(player.get_display_name()))
    }
}

struct StopSpectateExecutor;

impl CommandExecutor for StopSpectateExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        let player = context.source.as_player_or_err()?;
        check_spectator(&player)?;
        if player.camera_target_id.load().is_some() {
            player.reset_camera();
        }
        context.source.send_feedback(
            TextComponent::translate_cross(
                translation::java::COMMANDS_SPECTATE_SUCCESS_STOPPED,
                translation::java::COMMANDS_SPECTATE_SUCCESS_STOPPED,
                [],
            ),
            false,
        );
        Ok(1)
    }
}

struct SpectateTargetExecutor {
    is_self: bool,
}

impl CommandExecutor for SpectateTargetExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        let target = EntityArgumentType::get_entity(context, "target")?;
        let player = if self.is_self {
            context.source.as_player_or_err()?
        } else {
            EntityArgumentType::get_player(context, "player")?
        };
        if target.get_entity().entity_id == player.entity_id() {
            return Err(ERROR_SELF.create_without_context());
        }
        check_spectator(&player)?;
        // The only type that clients never know of.
        if target.get_entity().entity_type == &EntityType::MARKER {
            return Err(ERROR_CANNOT_SPECTATE.create_without_context(target.get_display_name()));
        }
        player.spectate(&target);
        context.source.send_feedback(
            TextComponent::translate_cross(
                translation::java::COMMANDS_SPECTATE_SUCCESS_STARTED,
                translation::java::COMMANDS_SPECTATE_SUCCESS_STARTED,
                [target.get_display_name()],
            ),
            false,
        );
        Ok(1)
    }
}

pub fn register(dispatcher: &mut CommandDispatcher, registry: &PermissionRegistry) {
    registry.register_permission_or_panic(Permission::new(
        PERMISSION,
        DESCRIPTION,
        PermissionDefault::Op(PermissionLvl::Two),
    ));

    dispatcher.register(
        command("spectate", DESCRIPTION)
            .requires(PERMISSION)
            .executes(StopSpectateExecutor)
            .then(
                argument("target", EntityArgumentType::Entity)
                    .executes(SpectateTargetExecutor { is_self: true })
                    .then(
                        argument("player", EntityArgumentType::Player)
                            .executes(SpectateTargetExecutor { is_self: false }),
                    ),
            ),
    );
}
