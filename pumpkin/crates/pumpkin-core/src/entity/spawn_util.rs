use crate::world::CreatureSpawnReason;
use std::sync::Arc;

use pumpkin_data::{
    Block, BlockState,
    entity::EntityType,
    tag::{Block as BlockTag, Taggable},
};
use pumpkin_util::math::{
    boundingbox::{BoundingBox, EntityDimensions},
    position::BlockPos,
    vector3::Vector3,
};
use rand::RngExt;
use uuid::Uuid;

use crate::entity::{Entity, EntityBase, mob::Mob};
use crate::world::World;

#[derive(Clone, Copy)]
pub enum SpawnStrategy {
    OnTopOfCollider,
    LegacyIronGolem,
}

impl SpawnStrategy {
    fn can_spawn_on(self, state: &BlockState, above_state: &BlockState) -> bool {
        match self {
            Self::OnTopOfCollider => {
                above_state.get_block_collision_shapes().next().is_none() && is_face_full_up(state)
            }
            Self::LegacyIronGolem => {
                let block = Block::from_state_id(state.id);
                let forbidden = block == &Block::COBWEB
                    || block == &Block::CACTUS
                    || block == &Block::GLASS_PANE
                    || block.name.ends_with("_stained_glass_pane")
                    || block.name.ends_with("_stained_glass")
                    || block.has_tag(&BlockTag::MINECRAFT_LEAVES)
                    || block == &Block::CONDUIT
                    || block == &Block::ICE
                    || block == &Block::TNT
                    || block == &Block::GLOWSTONE
                    || block == &Block::BEACON
                    || block == &Block::SEA_LANTERN
                    || block == &Block::FROSTED_ICE
                    || block == &Block::TINTED_GLASS
                    || block == &Block::GLASS;
                !forbidden
                    && (above_state.is_air() || is_legacy_liquid(above_state))
                    && (state.is_solid() || block == &Block::POWDER_SNOW)
            }
        }
    }
}

/// Vanilla `BlockState.liquid()`: the legacy `Properties.liquid()` flag, set only on water,
/// lava and bubble columns (not on waterlogged blocks, kelp or seagrass, unlike a
/// non-empty fluid state).
fn is_legacy_liquid(state: &BlockState) -> bool {
    let block = Block::from_state_id(state.id);
    block == &Block::WATER || block == &Block::LAVA || block == &Block::BUBBLE_COLUMN
}

/// Vanilla `Block.isFaceFull(collisionShape, Direction.UP)`: the union of the collision boxes
/// that reach the top voxel layer (`y = 1 - 1e-7`) must cover the whole 1x1 top face. A
/// single box need not do it alone: upside-down stairs, piston heads, azaleas and the like
/// are split into several boxes that only cover the face together.
pub(crate) fn is_face_full_up(state: &BlockState) -> bool {
    const TOP: f64 = 1.0 - 1.0e-7;
    if state.is_full_cube() {
        return true;
    }
    let tops: Vec<BoundingBox> = state
        .get_block_collision_shapes()
        .filter(|shape| shape.min.y <= TOP && shape.max.y > TOP)
        .collect();
    if tops.is_empty() {
        return false;
    }
    let mut xs = vec![0.0, 1.0];
    let mut zs = vec![0.0, 1.0];
    for shape in &tops {
        xs.extend([shape.min.x.clamp(0.0, 1.0), shape.max.x.clamp(0.0, 1.0)]);
        zs.extend([shape.min.z.clamp(0.0, 1.0), shape.max.z.clamp(0.0, 1.0)]);
    }
    xs.sort_by(f64::total_cmp);
    xs.dedup();
    zs.sort_by(f64::total_cmp);
    zs.dedup();
    // Every grid cell between consecutive box edges must lie inside some top box.
    xs.windows(2).all(|x| {
        let cx = f64::midpoint(x[0], x[1]);
        zs.windows(2).all(|z| {
            let cz = f64::midpoint(z[0], z[1]);
            tops.iter().any(|shape| {
                shape.min.x <= cx && cx <= shape.max.x && shape.min.z <= cz && cz <= shape.max.z
            })
        })
    })
}

#[expect(clippy::too_many_arguments)]
pub fn try_spawn_mob<T: Mob + 'static>(
    entity_type: &'static EntityType,
    create: fn(Entity) -> Arc<T>,
    world: &Arc<World>,
    start: &BlockPos,
    spawn_attempts: i32,
    spawn_range_xz: i32,
    spawn_range_y: i32,
    strategy: SpawnStrategy,
    check_collisions: bool,
    reason: CreatureSpawnReason,
) -> Option<Arc<T>> {
    for _ in 0..spawn_attempts {
        let (dx, dz) = {
            let mut random = rand::rng();
            (
                random.random_range(-spawn_range_xz..=spawn_range_xz),
                random.random_range(-spawn_range_xz..=spawn_range_xz),
            )
        };
        let search_pos = start.add(dx, spawn_range_y, dz);
        let in_border = world
            .worldborder
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_block(search_pos.0.x, search_pos.0.z);
        if !in_border {
            continue;
        }
        let Some(spawn_pos) =
            move_to_possible_spawn_position(world, spawn_range_y, search_pos, strategy)
        else {
            continue;
        };

        let position = Vector3::new(
            f64::from(spawn_pos.0.x) + 0.5,
            f64::from(spawn_pos.0.y),
            f64::from(spawn_pos.0.z) + 0.5,
        );
        if check_collisions {
            let dimensions = EntityDimensions::new(
                entity_type.dimension[0],
                entity_type.dimension[1],
                entity_type.eye_height,
            );
            let bounding_box =
                BoundingBox::new_from_pos(position.x, position.y, position.z, &dimensions);
            if !world.is_space_empty(bounding_box) {
                continue;
            }
        }

        if world
            .pre_spawn_refused(entity_type, start.to_f64(), reason, None, None)
            .is_some()
        {
            return None;
        }

        let mob = create(Entity::from_uuid(
            Uuid::new_v4(),
            world.clone(),
            position,
            entity_type,
        ));
        // Vanilla: `mob.checkSpawnRules(level, spawnReason) && mob.checkSpawnObstruction(level)`.
        let level = world.as_ref();
        if !(mob.check_spawn_rules(level) && mob.check_spawn_obstruction(level)) {
            continue;
        }
        if !world.spawn_entity_for(mob.clone() as Arc<dyn EntityBase>, reason) {
            return None;
        }
        mob.play_ambient_sound();
        return Some(mob);
    }

    None
}

fn move_to_possible_spawn_position(
    world: &World,
    spawn_range_y: i32,
    mut search_pos: BlockPos,
    strategy: SpawnStrategy,
) -> Option<BlockPos> {
    let mut above_state = world.get_block_state(&search_pos);

    for _ in -spawn_range_y..=spawn_range_y {
        search_pos = search_pos.down();
        let current_state = world.get_block_state(&search_pos);
        if strategy.can_spawn_on(current_state, above_state) {
            return Some(search_pos.up());
        }
        above_state = current_state;
    }

    None
}

#[cfg(test)]
mod tests {
    use pumpkin_data::Block;

    use super::SpawnStrategy;

    fn legacy(below: &Block, above: &Block) -> bool {
        SpawnStrategy::LegacyIronGolem.can_spawn_on(below.default_state, above.default_state)
    }

    /// Vanilla `LEGACY_IRON_GOLEM` needs `aboveState.isAir() || aboveState.liquid()`, where
    /// `liquid()` is the legacy block flag (water, lava, bubble column), not "has a fluid".
    #[test]
    fn legacy_iron_golem_accepts_water_but_not_waterlogged_plants_above() {
        assert!(legacy(&Block::STONE, &Block::AIR));
        assert!(legacy(&Block::STONE, &Block::WATER));
        assert!(legacy(&Block::STONE, &Block::BUBBLE_COLUMN));
        assert!(!legacy(&Block::STONE, &Block::SEAGRASS));
        assert!(!legacy(&Block::STONE, &Block::KELP));
        assert!(!legacy(&Block::GLASS, &Block::AIR));
        assert!(!legacy(&Block::OAK_LEAVES, &Block::AIR));
    }

    /// Vanilla `Block.isFaceFull(shape, UP)` looks at the union of the boxes: upside-down
    /// stairs (stored as two boxes, neither covering the top alone) have a full top face, so
    /// iron golems may stand on them; bottom-half stairs, soul sand and slabs-bottom do not.
    #[test]
    fn face_full_up_uses_the_union_of_the_collision_boxes() {
        use pumpkin_data::BlockState;
        use pumpkin_data::block_properties::{
            Half, HorizontalFacing, StairsShape, WhiteWoolStairsLikeProperties,
        };

        use super::is_face_full_up;

        for facing in [
            HorizontalFacing::North,
            HorizontalFacing::South,
            HorizontalFacing::East,
            HorizontalFacing::West,
        ] {
            for shape in [
                StairsShape::Straight,
                StairsShape::InnerLeft,
                StairsShape::InnerRight,
                StairsShape::OuterLeft,
                StairsShape::OuterRight,
            ] {
                let mut props = WhiteWoolStairsLikeProperties::default(&Block::OAK_STAIRS);
                props.facing = facing;
                props.shape = shape;
                props.half = Half::Top;
                let top = BlockState::from_id(props.to_state_id(&Block::OAK_STAIRS));
                assert!(
                    is_face_full_up(top),
                    "upside-down stairs {facing:?} {shape:?}"
                );
                props.half = Half::Bottom;
                let bottom = BlockState::from_id(props.to_state_id(&Block::OAK_STAIRS));
                assert!(
                    !is_face_full_up(bottom),
                    "bottom stairs {facing:?} {shape:?}"
                );
            }
        }
        assert!(is_face_full_up(Block::STONE.default_state));
        assert!(!is_face_full_up(Block::SOUL_SAND.default_state));
        assert!(!is_face_full_up(Block::MUD.default_state));
        assert!(!is_face_full_up(Block::OAK_SLAB.default_state));
        assert!(!is_face_full_up(Block::HOPPER.default_state));
        assert!(!is_face_full_up(Block::AIR.default_state));
    }
}
