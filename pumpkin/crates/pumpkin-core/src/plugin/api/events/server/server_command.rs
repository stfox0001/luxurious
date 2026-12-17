use std::sync::Arc;

use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;

use crate::world::World;

/// The command block that sends a command (Bukkit `BlockCommandSender` or `CommandMinecart`).
#[derive(Clone)]
pub enum CommandBlockSender {
    /// A command block (Bukkit `BlockCommandSender`).
    Block { world: Arc<World>, pos: BlockPos },
    /// A command block minecart (Bukkit `CommandMinecart`), by its entity id.
    Minecart { entity_id: i32 },
}

/// An event that occurs when the server console, a command block or a command block minecart
/// runs a command.
///
/// This event contains information about the command being executed.
#[cancellable]
#[derive(Event, Clone)]
pub struct ServerCommandEvent {
    /// The command being executed.
    pub command: String,
    /// The command block that runs the command, or `None` for the console.
    pub command_block: Option<CommandBlockSender>,
}

impl ServerCommandEvent {
    /// Creates a new instance of `ServerCommandEvent` for a command of the console.
    ///
    /// # Arguments
    /// * `command` - The command being executed.
    ///
    /// # Returns
    /// A new instance of `ServerCommandEvent`.
    #[must_use]
    pub const fn new(command: String) -> Self {
        Self {
            command,
            command_block: None,
            cancelled: false,
        }
    }

    /// Creates a `ServerCommandEvent` for a command that a command block or a command block
    /// minecart runs, as Paper's `BaseCommandBlock.performCommand`.
    #[must_use]
    pub const fn from_command_block(command: String, sender: CommandBlockSender) -> Self {
        Self {
            command,
            command_block: Some(sender),
            cancelled: false,
        }
    }
}

/// Vanilla `Commands.trimOptionalPrefix`: removes exactly one leading `/`.
#[must_use]
pub fn trim_optional_prefix(command: &str) -> &str {
    command.strip_prefix('/').unwrap_or(command)
}
