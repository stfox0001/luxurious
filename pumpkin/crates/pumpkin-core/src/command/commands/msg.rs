use pumpkin_data::world::{MSG_COMMAND_INCOMING, MSG_COMMAND_OUTGOING};
use pumpkin_util::PermissionLvl;
use pumpkin_util::permission::{Permission, PermissionDefault, PermissionRegistry};

use crate::command::argument_builder::{ArgumentBuilder, argument, command};
use crate::command::argument_types::entity::EntityArgumentType;
use crate::command::argument_types::message::MessageArgumentType;
use crate::command::context::command_context::CommandContext;
use crate::command::node::Redirection;
use crate::command::node::dispatcher::CommandDispatcher;
use crate::command::node::{CommandExecutor, CommandExecutorResult};
use crate::entity::EntityBase;

const NAMES: [&str; 3] = ["msg", "tell", "w"];
const DESCRIPTION: &str = "Sends a private message to one or more players.";
const PERMISSION: &str = "minecraft:command.msg";

struct MsgExecutor;

impl CommandExecutor for MsgExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        let targets = EntityArgumentType::get_players(context, "targets")?;
        let message = MessageArgumentType::get(context, "message")?;
        let source = &context.source;

        for target in &targets {
            source.send_chat_message(
                &message,
                MSG_COMMAND_OUTGOING,
                &source.display_name,
                Some(&target.get_display_name()),
            );
            target.send_message(&message, MSG_COMMAND_INCOMING, &source.display_name, None);
        }

        Ok(targets.len() as i32)
    }
}

pub fn register(dispatcher: &mut CommandDispatcher, registry: &PermissionRegistry) {
    registry.register_permission_or_panic(Permission::new(
        PERMISSION,
        DESCRIPTION,
        PermissionDefault::Op(PermissionLvl::Zero),
    ));

    let [main, aliases @ ..] = NAMES;
    let msg = dispatcher.register(
        command(main, DESCRIPTION).requires(PERMISSION).then(
            argument("targets", EntityArgumentType::Players)
                .then(argument("message", MessageArgumentType).executes(MsgExecutor)),
        ),
    );
    // `tell` and `w` redirect to `msg`, as in vanilla's `MsgCommand`.
    for alias in aliases {
        dispatcher.register(
            command(alias, DESCRIPTION)
                .requires(PERMISSION)
                .redirect(Redirection::Local(msg.into())),
        );
    }
}
