use pumpkin_data::entity::{EntityStatus, EntityType};
use pumpkin_data::sound::Sound;
use pumpkin_data::tag::Taggable;
use pumpkin_macros::pumpkin_block;
use pumpkin_protocol::bedrock::server::actor_event::ActorEventID;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use rand::RngExt;

use crate::block::{
    BlockBehaviour, OnEntityCollisionArgs, OnLandedUponArgs, PathComputationType,
    UpdateEntityMovementAfterFallOnArgs, stop_vertical_movement_after_fall,
};
use crate::entity::{Entity, EntityBase};

#[pumpkin_block("minecraft:honey_block")]
pub struct HoneyBlock;

impl BlockBehaviour for HoneyBlock {
    fn on_landed_upon(&self, args: OnLandedUponArgs<'_>) {
        args.entity
            .cause_fall_damage(args.entity, args.fall_distance, 0.2);
    }

    fn update_entity_movement_after_fall_on(&self, args: UpdateEntityMovementAfterFallOnArgs<'_>) {
        stop_vertical_movement_after_fall(args.entity);
    }

    /// sandfix: vanilla 26.3 `HoneyBlock.entityInside`: an entity against a honey block's side
    /// slides down slowly (falling blocks too: a duper's powder slides down honey walls).
    fn on_entity_collision(&self, args: OnEntityCollisionArgs<'_>) {
        let entity = args.entity.get_entity();
        if !is_sliding_down(args.position, entity) {
            return;
        }
        do_slide_movement(entity);
        if does_slide_effects(args.entity) {
            // Vanilla `maybeDoSlideEffects` (sound and particles, 1 in 5 each).
            let mut rng = rand::rng();
            if rng.random_range(0..5) == 0 {
                entity.play_sound(Sound::BlockHoneyBlockSlide);
            }
            if rng.random_range(0..5) == 0 {
                args.world
                    .send_entity_status(entity, EntityStatus::HoneySlide, ActorEventID::None);
            }
        }
    }

    fn is_pathfindable(
        &self,
        _state: &pumpkin_data::BlockState,
        _computation_type: PathComputationType,
    ) -> bool {
        false
    }
}

/// Vanilla `0.98F` as a double (`f64::from(0.98f32)`).
const DRAG: f64 = 0.980_000_019_073_486_3;

/// Vanilla `getOldDeltaY`.
fn old_delta_y(delta_y: f64) -> f64 {
    delta_y / DRAG + 0.08
}

/// Vanilla `getNewDeltaY`.
fn new_delta_y(delta_y: f64) -> f64 {
    (delta_y - 0.08) * DRAG
}

/// Vanilla `HoneyBlock.isSlidingDown`.
fn is_sliding_down(pos: &BlockPos, entity: &Entity) -> bool {
    if entity.on_ground.load(std::sync::atomic::Ordering::Relaxed) {
        return false;
    }
    let at = entity.pos.load();
    if at.y > f64::from(pos.0.y) + 0.9375 - 1.0E-7 {
        return false;
    }
    if old_delta_y(entity.velocity.load().y) >= -0.08 {
        return false;
    }
    let dx = (f64::from(pos.0.x) + 0.5 - at.x).abs();
    let dz = (f64::from(pos.0.z) + 0.5 - at.z).abs();
    let overlap = 0.4375 + f64::from(entity.entity_dimension.load().width / 2.0);
    dx + 1.0E-7 > overlap || dz + 1.0E-7 > overlap
}

/// Vanilla `HoneyBlock.doSlideMovement`.
fn do_slide_movement(entity: &Entity) {
    let velocity = entity.velocity.load();
    let old = old_delta_y(velocity.y);
    let new = if old < -0.13 {
        let factor = -0.05 / old;
        Vector3::new(velocity.x * factor, new_delta_y(-0.05), velocity.z * factor)
    } else {
        Vector3::new(velocity.x, new_delta_y(-0.05), velocity.z)
    };
    entity.velocity.store(new);
    entity.fall_distance.store(0.0);
}

/// Vanilla `doesEntityDoHoneyBlockSlideEffects`: living entities, minecarts, primed TNT, boats.
fn does_slide_effects(entity: &dyn EntityBase) -> bool {
    let entity_type = entity.get_entity().entity_type;
    entity.get_living_entity().is_some()
        || crate::entity::vehicle::minecart::is_minecart(entity_type)
        || entity_type == &EntityType::TNT
        || entity_type.has_tag(&pumpkin_data::tag::EntityType::MINECRAFT_BOAT)
        || entity_type.has_tag(&pumpkin_data::tag::EntityType::C_BOATS)
}

#[cfg(test)]
mod tests {
    use super::{new_delta_y, old_delta_y};

    /// A falling block that slid has `-0.1249...` after its own end-of-tick drag, as the
    /// vanilla 26.3 owner machine's powder against its honey walls (`-0.125` in the save).
    #[test]
    fn slide_speed_is_vanillas() {
        let slid = new_delta_y(-0.05);
        assert!((slid - (-0.05 - 0.08) * 0.980_000_019_073_486_3).abs() < 1e-15);
        assert!((slid * 0.98 - (-0.1249)).abs() < 1e-3);
        assert!((old_delta_y(slid) - (-0.05)).abs() < 1e-12);
    }
}
