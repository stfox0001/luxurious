//! What item frames and paintings have in common: they hang on a wall and come off with it.

use std::sync::atomic::{AtomicU32, Ordering};

use pumpkin_data::{
    BlockDirection,
    damage::DamageType,
    entity::EntityType,
    tag::{self, Taggable},
};
use pumpkin_nbt::{compound::NbtCompound, tag::NbtTag};
use pumpkin_util::math::{boundingbox::BoundingBox, position::BlockPos, vector3::Vector3};

use crate::{
    block::blocks::redstone::is_diode,
    entity::decoration::{item_frame::ItemFrameEntity, painting::PaintingEntity},
    entity::{Entity, EntityBase},
    plugin::api::events::hanging::{
        hanging_break::{HangingBreakCause, HangingBreakEvent},
        hanging_break_by_entity::HangingBreakByEntityEvent,
    },
    world::World,
};

/// Distance from the middle of a block to the middle of an entity hanging in it.
const CENTER_OFFSET: f64 = 0.46875;
const HALF_THICKNESS: f64 = 0.03125;
const EPSILON: f64 = 1.0e-7;

/// The part of the wall a hanging entity covers.
pub struct HangingShape {
    /// In blocks.
    pub width: u32,
    /// In blocks.
    pub height: u32,
    /// What the entity leaves free on each side.
    pub margin: f64,
}

impl HangingShape {
    /// The box of an entity at `pos`, moved to where an entity facing `facing` can hang.
    #[must_use]
    pub fn bounding_box(&self, pos: Vector3<f64>, facing: BlockDirection) -> BoundingBox {
        let normal = facing.to_offset().to_f64();
        let axis = |pos: f64, normal: f64, size: u32| {
            let (center, half) = if normal != 0.0 {
                (
                    normal.mul_add(-CENTER_OFFSET, pos.floor() + 0.5),
                    HALF_THICKNESS,
                )
            } else if size.is_multiple_of(2) {
                (pos.round(), f64::from(size) / 2.0 - self.margin)
            } else {
                (pos.floor() + 0.5, f64::from(size) / 2.0 - self.margin)
            };
            (center - half + EPSILON, center + half - EPSILON)
        };
        let (min_x, max_x) = axis(pos.x, normal.x, self.width);
        let (min_y, max_y) = axis(pos.y, normal.y, self.height);
        let (min_z, max_z) = axis(pos.z, normal.z, self.width);
        BoundingBox::new(
            Vector3::new(min_x, min_y, min_z),
            Vector3::new(max_x, max_y, max_z),
        )
    }
}

/// Counts the ticks between two looks at the wall.
pub struct WallCheck(AtomicU32);

impl WallCheck {
    const INTERVAL: u32 = 100;

    #[must_use]
    pub const fn new() -> Self {
        Self(AtomicU32::new(0))
    }

    /// Counts a tick. Returns whether to look at the wall in it.
    pub fn is_due(&self) -> bool {
        let due = self.0.fetch_add(1, Ordering::Relaxed) >= Self::INTERVAL;
        if due {
            self.0.store(0, Ordering::Relaxed);
        }
        due
    }
}

impl Default for WallCheck {
    fn default() -> Self {
        Self::new()
    }
}

const BLOCK_POS_KEY: &str = "block_pos";
/// How far the saved block may be from the saved position.
const MAX_BLOCK_POS_DISTANCE: f64 = 16.0;

pub fn write_block_pos(nbt: &mut NbtCompound, pos: BlockPos) {
    nbt.put(
        BLOCK_POS_KEY,
        NbtTag::IntArray(vec![pos.0.x, pos.0.y, pos.0.z]),
    );
}

/// The saved block in front of the wall, unless it is too far from the entity to be true.
#[must_use]
pub fn read_block_pos(nbt: &NbtCompound, entity_block: BlockPos) -> Option<BlockPos> {
    let &[x, y, z] = nbt.get_int_array(BLOCK_POS_KEY)? else {
        return None;
    };
    let distance = Vector3::new(x, y, z).sub(&entity_block.0).to_f64();
    (distance.length_squared() < MAX_BLOCK_POS_DISTANCE * MAX_BLOCK_POS_DISTANCE)
        .then_some(BlockPos::new(x, y, z))
}

/// Vanilla `HangingEntity.survives`: nothing is in the way and all blocks behind hold the entity.
///
/// `own_id` is the id of an entity that already hangs there.
#[must_use]
pub fn fits(
    world: &World,
    pos: Vector3<f64>,
    facing: BlockDirection,
    shape: &HangingShape,
    entity_type: &EntityType,
    own_id: Option<i32>,
) -> bool {
    let bounding_box = shape.bounding_box(pos, facing);
    if !world.no_block_collision(bounding_box) {
        return false;
    }
    let behind = facing.opposite().to_offset();
    let min = bounding_box.min_block_pos().offset(behind);
    let max = bounding_box.max_block_pos().offset(behind);
    BlockPos::iterate(min, max).all(|pos| {
        let (block, state) = world.get_block_and_state(&pos);
        state.is_solid() || (facing.is_horizontal() && is_diode(block))
    }) && can_coexist(world, &bounding_box, facing, entity_type, own_id)
}

/// Vanilla `HangingEntity.canCoexist`: no other hanging entity on the same wall, and no painting
/// through another one in a corner.
fn can_coexist(
    world: &World,
    bounding_box: &BoundingBox,
    facing: BlockDirection,
    entity_type: &EntityType,
    own_id: Option<i32>,
) -> bool {
    // The entity list knows frames by a box that is off by less than this.
    let near = bounding_box.expand_all(1.0);
    let is_hanging = |entity_type: &'static EntityType| {
        [
            &EntityType::PAINTING,
            &EntityType::ITEM_FRAME,
            &EntityType::GLOW_ITEM_FRAME,
        ]
        .contains(&entity_type)
    };
    !world
        .get_entities_of_type_at_box(&near, is_hanging)
        .iter()
        .any(|other| {
            let (other_box, other_facing) =
                if let Some(painting) = other.cast_any().downcast_ref::<PaintingEntity>() {
                    (painting.bounding_box(), painting.facing())
                } else if let Some(frame) = other.cast_any().downcast_ref::<ItemFrameEntity>() {
                    (frame.bounding_box(), frame.get_facing())
                } else {
                    return false;
                };
            let other = other.get_entity();
            let both_paintings =
                entity_type == &EntityType::PAINTING && other.entity_type == entity_type;
            own_id != Some(other.entity_id)
                && !other.is_removed()
                && (both_paintings || other_facing == facing)
                && other_box.intersects(bounding_box)
        })
}

/// Whether the entity has to come off because its wall is gone or something is in the way.
pub fn lost_wall(entity: &Entity, facing: BlockDirection, shape: &HangingShape) -> bool {
    let world = entity.world.load();
    let pos = entity.pos.load();
    let bounding_box = shape.bounding_box(pos, facing);
    let min = bounding_box.min_block_pos();
    let max = bounding_box.max_block_pos();
    // Blocks in chunks that are not loaded look like air.
    if entity.is_removed()
        || !world.has_chunks_at(min.0.x - 1, min.0.z - 1, max.0.x + 1, max.0.z + 1)
        || fits(
            &world,
            pos,
            facing,
            shape,
            entity.entity_type,
            Some(entity.entity_id),
        )
    {
        return false;
    }
    let cause = if world.get_block_state(&entity.block_pos.load()).is_air() {
        HangingBreakCause::Physics
    } else {
        HangingBreakCause::Obstruction
    };
    !break_cancelled(entity, cause, None)
}

/// Vanilla `BlockAttachedEntity.hurtServer` up to the removal.
///
/// Returns the result of the damage if the entity stays on its wall.
pub fn stays_on_wall(
    entity: &Entity,
    damage_type: DamageType,
    source: Option<&dyn EntityBase>,
    cause: Option<&dyn EntityBase>,
) -> Option<bool> {
    let attacker = cause.or(source);
    if entity.is_invulnerable_to(&damage_type, attacker) {
        return Some(false);
    }
    let mob_griefing = entity
        .world
        .load()
        .level_info
        .load()
        .game_rules
        .mob_griefing;
    if !mob_griefing && attacker.is_some_and(|attacker| attacker.get_mob().is_some()) {
        return Some(false);
    }
    let break_cause = if damage_type.has_tag(&tag::DamageType::MINECRAFT_IS_EXPLOSION) {
        HangingBreakCause::Explosion
    } else if source.is_some() {
        HangingBreakCause::Entity
    } else {
        HangingBreakCause::Default
    };
    (break_cancelled(entity, break_cause, source) || entity.is_removed()).then_some(true)
}

/// Vanilla `BlockAttachedEntity.move`: whether a piston takes the entity off its wall.
pub fn moved_off_wall(entity: &Entity, motion: Vector3<f64>) -> bool {
    !entity.is_removed()
        && motion.length_squared() > 0.0
        && !break_cancelled(entity, HangingBreakCause::Physics, None)
        && !entity.is_removed()
}

/// Whether a plugin keeps the entity on its wall.
fn break_cancelled(
    entity: &Entity,
    cause: HangingBreakCause,
    remover: Option<&dyn EntityBase>,
) -> bool {
    let world = entity.world.load();
    let Some(hanging) = world.get_entity_by_id(entity.entity_id) else {
        return false;
    };
    let remover = remover.and_then(|it| world.get_entity_by_id(it.get_entity().entity_id));
    world.cancelled_by_plugin(|| HangingBreakEvent::new(hanging.clone(), remover.clone(), cause))
        || remover.is_some_and(|remover| {
            world.cancelled_by_plugin(|| HangingBreakByEntityEvent::new(hanging.clone(), remover))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: HangingShape = HangingShape {
        width: 1,
        height: 1,
        margin: 0.125,
    };

    fn assert_box(bounding_box: BoundingBox, min: [f64; 3], max: [f64; 3]) {
        let close = |a: Vector3<f64>, b: [f64; 3]| {
            (a.x - b[0]).abs() < 1.0e-6
                && (a.y - b[1]).abs() < 1.0e-6
                && (a.z - b[2]).abs() < 1.0e-6
        };
        assert!(
            close(bounding_box.min, min) && close(bounding_box.max, max),
            "{:?} {:?}",
            bounding_box.min,
            bounding_box.max
        );
    }

    #[test]
    fn a_frame_lies_flat_on_its_wall() {
        // On the south side of the wall, and on the floor.
        let south = FRAME.bounding_box(Vector3::new(0.5, 64.5, 0.03125), BlockDirection::South);
        assert_box(south, [0.125, 64.125, 0.0], [0.875, 64.875, 0.0625]);
        let floor = FRAME.bounding_box(Vector3::new(0.5, 64.03125, 0.5), BlockDirection::Up);
        assert_box(floor, [0.125, 64.0, 0.125], [0.875, 64.0625, 0.875]);
    }

    #[test]
    fn a_position_off_the_grid_is_moved_to_the_wall() {
        // `/summon` puts the entity at any position in the block.
        let west = FRAME.bounding_box(Vector3::new(-3.1, 64.0, 2.9), BlockDirection::West);
        assert_box(west, [-3.0625, 64.125, 2.125], [-3.0, 64.875, 2.875]);
    }

    #[test]
    fn a_large_painting_covers_whole_blocks() {
        let shape = HangingShape {
            width: 4,
            height: 3,
            margin: 0.0,
        };
        let pos = Vector3::new(10.0, 65.5, 19.96875);
        let bounding_box = shape.bounding_box(pos, BlockDirection::North);
        assert_box(bounding_box, [8.0, 64.0, 19.9375], [12.0, 67.0, 20.0]);
        assert_eq!(bounding_box.min_block_pos(), BlockPos::new(8, 64, 19));
        assert_eq!(bounding_box.max_block_pos(), BlockPos::new(11, 66, 19));
    }
}
