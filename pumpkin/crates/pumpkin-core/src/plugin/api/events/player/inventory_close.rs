use std::sync::Arc;

use crate::entity::player::Player;
use pumpkin_data::screen::WindowType;
use pumpkin_macros::Event;

use super::PlayerEvent;

/// Why an inventory was closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InventoryCloseReason {
    Unknown,
    /// The screen can no longer be used, for example because its block is gone.
    CantUse,
    Unloaded,
    /// Another inventory is opened instead.
    OpenNew,
    /// The player closed it.
    Player,
    Disconnect,
    Death,
    Plugin,
    Teleport,
}

/// Event that is triggered when a player closes an inventory.
#[derive(Event, Clone)]
pub struct InventoryCloseEvent {
    /// The player who closed the inventory.
    pub player: Arc<Player>,

    /// The window type of the inventory that was closed.
    pub window_type: Option<WindowType>,

    /// Why the inventory was closed.
    pub reason: InventoryCloseReason,
}

impl InventoryCloseEvent {
    /// Creates a new instance of `InventoryCloseEvent`.
    ///
    /// # Arguments
    ///
    /// - `player`: A reference-counted pointer to the player who triggered the event.
    /// - `window_type`: The window type of the inventory.
    /// - `reason`: Why the inventory was closed.
    ///
    /// # Returns
    ///
    /// A new `InventoryCloseEvent` instance with the specified data.
    pub fn new(
        player: &Arc<Player>,
        window_type: Option<WindowType>,
        reason: InventoryCloseReason,
    ) -> Self {
        Self {
            player: Arc::clone(player),
            window_type,
            reason,
        }
    }
}

impl PlayerEvent for InventoryCloseEvent {
    fn get_player(&self) -> &Arc<Player> {
        &self.player
    }
}
