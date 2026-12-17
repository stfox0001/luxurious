use crate::command::argument_builder::{ArgumentBuilder, argument, command, literal};
use crate::command::argument_types::dialog::{DialogArg, DialogArgumentType};
use crate::command::argument_types::entity::EntityArgumentType;
use crate::command::context::command_context::CommandContext;
use crate::command::node::dispatcher::CommandDispatcher;
use crate::command::node::{CommandExecutor, CommandExecutorResult};
use crate::command::response_tracker::ResponseTracker;
use pumpkin_data::translation;
use pumpkin_protocol::IdOr;
use pumpkin_protocol::java::client::dialog::DialogNBT;
use pumpkin_protocol::java::client::play::{CPlayClearDialog, CPlayShowDialog};
use pumpkin_util::PermissionLvl;
use pumpkin_util::permission::{Permission, PermissionDefault, PermissionRegistry};

const DESCRIPTION: &str = "Manages player dialog screens.";
const PERMISSION: &str = "minecraft:command.dialog";

const ARG_TARGETS: &str = "targets";
const ARG_DIALOG: &str = "dialog";

struct DialogClearExecutor;

impl CommandExecutor for DialogClearExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        let targets = EntityArgumentType::get_players(context, ARG_TARGETS)?;
        let mut tracker = ResponseTracker::new();
        for player in &targets {
            player.try_send_client_packet(&CPlayClearDialog::new());
            tracker.track(player.as_ref(), 1);
        }
        Ok(tracker.send_feedback(
            &context.source,
            true,
            [
                translation::java::COMMANDS_DIALOG_CLEAR_SINGLE,
                translation::java::COMMANDS_DIALOG_CLEAR_MULTIPLE,
            ],
            |who| vec![who],
        ))
    }
}

struct DialogShowExecutor;

impl CommandExecutor for DialogShowExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        let targets = EntityArgumentType::get_players(context, ARG_TARGETS)?;
        let dialog = match DialogArgumentType::get(context, ARG_DIALOG)? {
            DialogArg::Nbt(compound) => IdOr::Value(DialogNBT::from_nbt(compound)),
            DialogArg::Id(id) => IdOr::Id(*id),
        };
        let packet = CPlayShowDialog::new(dialog);
        let mut tracker = ResponseTracker::new();
        for player in &targets {
            player.try_send_client_packet(&packet);
            tracker.track(player.as_ref(), 1);
        }
        Ok(tracker.send_feedback(
            &context.source,
            true,
            [
                translation::java::COMMANDS_DIALOG_SHOW_SINGLE,
                translation::java::COMMANDS_DIALOG_SHOW_MULTIPLE,
            ],
            |who| vec![who],
        ))
    }
}

pub fn register(dispatcher: &mut CommandDispatcher, registry: &PermissionRegistry) {
    registry.register_permission_or_panic(Permission::new(
        PERMISSION,
        DESCRIPTION,
        PermissionDefault::Op(PermissionLvl::Two),
    ));

    dispatcher.register(
        command("dialog", DESCRIPTION)
            .requires(PERMISSION)
            .then(literal("clear").then(
                argument(ARG_TARGETS, EntityArgumentType::Players).executes(DialogClearExecutor),
            ))
            .then(
                literal("show").then(
                    argument(ARG_TARGETS, EntityArgumentType::Players).then(
                        argument(ARG_DIALOG, DialogArgumentType).executes(DialogShowExecutor),
                    ),
                ),
            ),
    );
}
