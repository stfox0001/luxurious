use pumpkin_data::BlockDirection;
use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::{position::BlockPos, vector3::Vector3};

use crate::entity::projectile::ProjectileHit;

/// An event that occurs when a projectile hits an entity or block.
#[cancellable]
#[derive(Event, Clone)]
pub struct ProjectileHitEvent {
    /// The ID of the projectile entity.
    pub entity_id: i32,
    /// Hit position.
    pub hit_position: Vector3<f64>,
    /// ID of hit entity if applicable.
    pub hit_entity_id: Option<i32>,
    /// The block that was hit and its face.
    pub hit_block: Option<(BlockPos, BlockDirection)>,
}

impl ProjectileHitEvent {
    #[must_use]
    pub fn new(entity_id: i32, hit: &ProjectileHit) -> Self {
        Self {
            entity_id,
            hit_position: hit.hit_pos(),
            hit_entity_id: hit.entity_id(),
            hit_block: hit.block(),
            cancelled: false,
        }
    }
}
