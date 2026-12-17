use std::sync::Arc;

use crate::entity::player::Player;
use pumpkin_data::{Block, BlockDirection};
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::{Hand, math::position::BlockPos};

use super::PlayerEvent;

/// Event that is triggered when a player interacts with a block or air.
///
/// This event includes information about the player, the action performed,
/// the item in the player's hand, the block interacted with, and the position clicked (if any).
/// It can be cancelled to prevent the default interaction behavior.
#[cancellable]
#[derive(Event, Clone)]
pub struct PlayerInteractEvent {
    /// The player who performed the interaction.
    pub player: Arc<Player>,

    /// The type of action the player performed.
    pub action: InteractAction,

    /// The position of the block that was clicked, if any.
    pub clicked_pos: Option<BlockPos>,

    /// The block that was interacted with.
    pub block: &'static Block,

    /// The face that was clicked. South for clicks in the air, as in Paper.
    pub face: BlockDirection,

    /// The hand that was used.
    pub hand: Hand,

    /// Whether the held item may not be used, if a plugin decided that apart from the clicked
    /// block. Otherwise the item follows `cancelled`.
    pub item_cancelled: Option<bool>,

    /// Whether a plugin put another stack in the used slot instead of changing the one there. The
    /// old item is still used then, but what it costs is taken from the new stack.
    pub item_replaced: bool,
}

impl PlayerInteractEvent {
    /// Whether the held item may not be used.
    #[must_use]
    pub fn is_item_cancelled(&self) -> bool {
        self.item_cancelled.unwrap_or(self.cancelled)
    }

    /// Creates a new instance of `PlayerInteractEvent`.
    ///
    /// # Arguments
    ///
    /// - `player`: A reference-counted pointer to the player who triggered the event.
    /// - `action`: The type of interaction performed.
    /// - `block`: The block that was interacted with.
    /// - `clicked_pos`: The optional position of the block that was clicked.
    /// - `face`: The face that was clicked.
    /// - `hand`: The hand that was used.
    ///
    /// # Returns
    ///
    /// A new `PlayerInteractEvent` instance with the specified data.
    pub fn new(
        player: &Arc<Player>,
        action: InteractAction,
        block: &'static Block,
        clicked_pos: Option<BlockPos>,
        face: BlockDirection,
        hand: Hand,
    ) -> Self {
        Self {
            player: Arc::clone(player),
            action,
            block,
            clicked_pos,
            face,
            hand,
            item_cancelled: None,
            item_replaced: false,
            cancelled: false,
        }
    }
}

/// Enum representing possible player interaction actions.
#[derive(Clone, PartialEq, Eq)]
pub enum InteractAction {
    /// Left-clicking a block
    LeftClickBlock,

    /// Left-clicking the air
    LeftClickAir,

    /// Right-clicking the air
    RightClickAir,

    /// Right-clicking a block
    RightClickBlock,

    /// Touching a block that reacts to it, like a pressure plate, a tripwire or farmland
    Physical,
}

impl InteractAction {
    /// Gets whether this action is a result of a left click.
    #[must_use]
    #[inline]
    pub fn is_left_click(&self) -> bool {
        Self::LeftClickAir.eq(self) || Self::LeftClickBlock.eq(self)
    }

    /// Gets whether this action is a result of a right click.
    #[must_use]
    #[inline]
    pub fn is_right_click(&self) -> bool {
        Self::RightClickAir.eq(self) || Self::RightClickBlock.eq(self)
    }
}

impl PlayerEvent for PlayerInteractEvent {
    fn get_player(&self) -> &Arc<Player> {
        &self.player
    }
}
