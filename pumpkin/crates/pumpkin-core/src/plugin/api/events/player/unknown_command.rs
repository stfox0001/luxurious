use pumpkin_macros::Event;
use pumpkin_util::text::TextComponent;
use std::sync::Arc;

use crate::entity::player::Player;
use crate::plugin::api::events::server::server_command::CommandBlockSender;

/// Fired when a player, the console, a command block or a command block minecart enters a
/// command that cannot be parsed.
///
/// A player sets `sender`, a command block or a command block minecart sets `command_block`,
/// and the console sets neither.
#[derive(Event, Clone)]
pub struct UnknownCommandEvent {
    pub sender: Option<Arc<Player>>,
    pub command: String,
    pub message: Option<TextComponent>,
    pub command_block: Option<CommandBlockSender>,
}
