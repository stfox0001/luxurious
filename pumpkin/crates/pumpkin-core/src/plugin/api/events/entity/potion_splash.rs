use pumpkin_data::BlockDirection;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::position::BlockPos;

use crate::entity::projectile::ProjectileHit;

/// An event that occurs when a splash potion impacts and applies effects.
#[cancellable]
#[derive(Event, Clone)]
pub struct PotionSplashEvent {
    /// Potion entity ID.
    pub entity_id: i32,
    /// Splash location.
    pub location: BlockPos,
    /// Potion item name.
    pub potion_item: String,
    /// Affected entity IDs and how strongly the potion works on them, from 0 to 1.
    pub affected_entities: Vec<(i32, f64)>,
    /// The ID of the entity that was hit.
    pub hit_entity_id: Option<i32>,
    /// The block that was hit and its face.
    pub hit_block: Option<(BlockPos, BlockDirection)>,
}

impl PotionSplashEvent {
    #[must_use]
    pub fn new(
        entity_id: i32,
        location: BlockPos,
        potion_item: String,
        affected_entities: Vec<(i32, f64)>,
        hit: &ProjectileHit,
    ) -> Self {
        Self {
            entity_id,
            location,
            potion_item,
            affected_entities,
            hit_entity_id: hit.entity_id(),
            hit_block: hit.block(),
            cancelled: false,
        }
    }
}
