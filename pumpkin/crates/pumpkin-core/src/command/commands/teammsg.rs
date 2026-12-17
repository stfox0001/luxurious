use crate::command::argument_builder::{ArgumentBuilder, argument, command};
use crate::command::argument_types::message::MessageArgumentType;
use crate::command::context::command_context::CommandContext;
use crate::command::errors::error_types::CommandErrorType;
use crate::command::node::Redirection;
use crate::command::node::dispatcher::CommandDispatcher;
use crate::command::node::{CommandExecutor, CommandExecutorResult};
use pumpkin_data::translation;
use pumpkin_data::world::{TEAM_MSG_COMMAND_INCOMING, TEAM_MSG_COMMAND_OUTGOING};
use pumpkin_util::permission::{Permission, PermissionDefault, PermissionRegistry};
use pumpkin_util::text::TextComponent;
use pumpkin_util::text::click::ClickEvent;
use pumpkin_util::text::hover::HoverEvent;

const DESCRIPTION: &str = "Sends a message to your team.";
const PERMISSION: &str = "minecraft:command.teammsg";
const ARG_MESSAGE: &str = "message";

const NO_TEAM_ERROR: CommandErrorType<0> = CommandErrorType::new(
    translation::java::COMMANDS_TEAMMSG_FAILED_NOTEAM,
    translation::java::COMMANDS_TEAMMSG_FAILED_NOTEAM,
);

struct TeamMsgCommandExecutor;

impl CommandExecutor for TeamMsgCommandExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        let source = &context.source;
        let entity = source.entity_or_err()?;
        let server = context.server();
        let sender = entity.get_scoreboard_name();
        let team = server
            .scoreboard
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_entity_team(&sender)
            .cloned()
            .ok_or_else(|| NO_TEAM_ERROR.create_without_context())?;

        let receivers: Vec<_> = server
            .get_all_players()
            .into_iter()
            .filter(|player| team.players.contains(&player.gameprofile.name))
            .collect();
        if receivers.is_empty() {
            return Ok(0);
        }
        let message = MessageArgumentType::get(context, ARG_MESSAGE)?;
        let team_name = team
            .formatted_display_name()
            .hover_event(HoverEvent::show_text(TextComponent::translate_cross(
                translation::java::CHAT_TYPE_TEAM_HOVER,
                translation::java::CHAT_TYPE_TEAM_HOVER,
                [],
            )))
            .click_event(ClickEvent::SuggestCommand {
                command: "/teammsg ".into(),
            });
        for player in &receivers {
            let chat_type = if player.gameprofile.name == sender {
                TEAM_MSG_COMMAND_OUTGOING
            } else {
                TEAM_MSG_COMMAND_INCOMING
            };
            player.send_message(&message, chat_type, &source.display_name, Some(&team_name));
        }
        Ok(receivers.len() as i32)
    }
}

pub fn register(dispatcher: &mut CommandDispatcher, registry: &PermissionRegistry) {
    registry.register_permission_or_panic(Permission::new(
        PERMISSION,
        DESCRIPTION,
        PermissionDefault::Allow,
    ));

    let teammsg = dispatcher.register(
        command("teammsg", DESCRIPTION)
            .requires(PERMISSION)
            .then(argument(ARG_MESSAGE, MessageArgumentType).executes(TeamMsgCommandExecutor)),
    );

    // `tm` redirects to `teammsg`, as in vanilla's `TeamMsgCommand`.
    dispatcher.register(
        command("tm", DESCRIPTION)
            .requires(PERMISSION)
            .redirect(Redirection::Local(teammsg.into())),
    );
}
