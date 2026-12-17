use pumpkin_data::translation;
use pumpkin_util::PermissionLvl;
use pumpkin_util::permission::{Permission, PermissionDefault, PermissionRegistry};
use pumpkin_util::text::TextComponent;

use crate::command::argument_builder::{ArgumentBuilder, argument, command};
use crate::command::argument_types::entity::EntityArgumentType;
use crate::command::argument_types::gamemode::GameModeArgumentType;
use crate::command::context::command_context::CommandContext;
use crate::command::node::dispatcher::CommandDispatcher;
use crate::command::node::{CommandExecutor, CommandExecutorResult};
use crate::entity::EntityBase;

const DESCRIPTION: &str = "Change a player's gamemode.";
const PERMISSION: &str = "minecraft:command.gamemode";

struct GamemodeExecutor {
    is_self: bool,
}

impl CommandExecutor for GamemodeExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        let gamemode = GameModeArgumentType::get(context, "gamemode")?;

        let targets = if self.is_self {
            let player = context.source.as_player_or_err()?;
            vec![player]
        } else {
            EntityArgumentType::get_players(context, "target")?
        };

        let source = &context.source;
        let key = format!("gameMode.{}", format!("{gamemode:?}").to_lowercase());
        let name = TextComponent::translate_cross(key.clone(), key, []);
        let mut succeeded = 0;

        for target in &targets {
            if !target.set_gamemode(gamemode) {
                continue;
            }
            succeeded += 1;
            if source
                .player_or_none()
                .is_some_and(|player| player.entity_id() == target.entity_id())
            {
                source.send_feedback(
                    TextComponent::translate_cross(
                        translation::java::COMMANDS_GAMEMODE_SUCCESS_SELF,
                        translation::bedrock::COMMANDS_GAMEMODE_SUCCESS_SELF,
                        [name.clone()],
                    ),
                    true,
                );
                continue;
            }
            if source
                .server()
                .level_info
                .load()
                .game_rules
                .send_command_feedback
            {
                target.send_system_message(&TextComponent::translate_cross(
                    translation::java::GAMEMODE_CHANGED,
                    translation::bedrock::GAMEMODE_CHANGED,
                    [name.clone()],
                ));
            }
            source.send_feedback(
                TextComponent::translate_cross(
                    translation::java::COMMANDS_GAMEMODE_SUCCESS_OTHER,
                    translation::bedrock::COMMANDS_GAMEMODE_SUCCESS_OTHER,
                    [target.get_display_name(), name.clone()],
                ),
                true,
            );
        }

        Ok(succeeded)
    }
}

pub fn register(dispatcher: &mut CommandDispatcher, registry: &PermissionRegistry) {
    registry.register_permission_or_panic(Permission::new(
        PERMISSION,
        DESCRIPTION,
        PermissionDefault::Op(PermissionLvl::Two),
    ));

    dispatcher.register(
        command("gamemode", DESCRIPTION).requires(PERMISSION).then(
            argument("gamemode", GameModeArgumentType)
                .executes(GamemodeExecutor { is_self: true })
                .then(
                    argument("target", EntityArgumentType::Players)
                        .executes(GamemodeExecutor { is_self: false }),
                ),
        ),
    );
}
