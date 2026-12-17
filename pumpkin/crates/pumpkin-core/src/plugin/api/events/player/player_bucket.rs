use crate::entity::player::Player;
use pumpkin_data::{BlockDirection, item_stack::ItemStack};
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::{Hand, math::position::BlockPos};
use std::sync::Arc;

/// An event that occurs when a player empties a bucket, before the world changes.
#[cancellable]
#[derive(Event, Clone)]
pub struct PlayerBucketEmptyEvent {
    /// The player emptying the bucket.
    pub player: Arc<Player>,

    /// The target block position where the bucket is emptied.
    pub block_pos: BlockPos,

    /// The position of the block the player clicked.
    pub clicked_pos: BlockPos,

    /// The face of the block the player clicked.
    pub face: BlockDirection,

    /// The hand that holds the bucket.
    pub hand: Hand,

    /// The bucket item used.
    pub bucket: String,

    /// What the player holds afterwards, usually an empty bucket.
    pub item_stack: ItemStack,
}

impl PlayerBucketEmptyEvent {
    #[must_use]
    pub const fn new(
        player: Arc<Player>,
        block_pos: BlockPos,
        clicked_pos: BlockPos,
        face: BlockDirection,
        hand: Hand,
        bucket: String,
        item_stack: ItemStack,
    ) -> Self {
        Self {
            player,
            block_pos,
            clicked_pos,
            face,
            hand,
            bucket,
            item_stack,
            cancelled: false,
        }
    }
}

/// An event that occurs when a player fills a bucket, before the world changes.
#[cancellable]
#[derive(Event, Clone)]
pub struct PlayerBucketFillEvent {
    /// The player filling the bucket.
    pub player: Arc<Player>,

    /// The target block position being targeted for filling.
    pub block_pos: BlockPos,

    /// The face of the block the player clicked.
    pub face: BlockDirection,

    /// The hand that holds the bucket.
    pub hand: Hand,

    /// The filled bucket the player gets.
    pub bucket: String,

    /// The stack the player gets, usually just that bucket.
    pub item_stack: ItemStack,
}

impl PlayerBucketFillEvent {
    #[must_use]
    pub const fn new(
        player: Arc<Player>,
        block_pos: BlockPos,
        face: BlockDirection,
        hand: Hand,
        bucket: String,
        item_stack: ItemStack,
    ) -> Self {
        Self {
            player,
            block_pos,
            face,
            hand,
            bucket,
            item_stack,
            cancelled: false,
        }
    }
}
