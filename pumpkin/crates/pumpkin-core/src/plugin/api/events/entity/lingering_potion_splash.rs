use pumpkin_data::BlockDirection;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;

use crate::entity::projectile::ProjectileHit;

/// An event that occurs when a lingering potion splashes.
#[cancellable]
#[derive(Event, Clone)]
pub struct LingeringPotionSplashEvent {
    /// Potion entity ID.
    pub entity_id: i32,
    /// Location of the splash.
    pub location: BlockPos,
    /// Potion item name.
    pub potion_item: String,
    /// The ID of the area effect cloud, which is not in the world yet.
    pub cloud_id: i32,
    /// The ID of the entity that was hit.
    pub hit_entity_id: Option<i32>,
    /// The block that was hit and its face.
    pub hit_block: Option<(BlockPos, BlockDirection)>,
    /// Whether a cloud without effects is put into the world too.
    pub allow_empty_cloud: bool,
}

impl LingeringPotionSplashEvent {
    #[must_use]
    pub fn new(
        entity_id: i32,
        location: BlockPos,
        potion_item: String,
        cloud_id: i32,
        hit: &ProjectileHit,
    ) -> Self {
        Self {
            entity_id,
            location,
            potion_item,
            cloud_id,
            hit_entity_id: hit.entity_id(),
            hit_block: hit.block(),
            allow_empty_cloud: false,
            cancelled: false,
        }
    }
}
