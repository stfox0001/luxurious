use pumpkin_data::tag::Taggable;
use pumpkin_data::{Block, BlockDirection, BlockState, tag};

/// Whether flowing fluid can take the place of `state`, vanilla `FlowingFluid.canHoldFluid`.
#[must_use]
pub fn can_hold_fluid(state: &BlockState) -> bool {
    let block = Block::from_state_id(state.id);
    block.has_tag(&tag::Block::MINECRAFT_WASHED_AWAY_BY_FLUIDS)
        // Liquid containers only take source water, or nothing.
        && !block.is_waterloggable()
        && block != &Block::KELP
        && block != &Block::KELP_PLANT
        && block != &Block::SEAGRASS
        && block != &Block::TALL_SEAGRASS
}

/// Vanilla `FlowingFluid.canPassThroughWall`: `direction` leads from `from` to `to`.
#[must_use]
pub fn can_pass_through_wall(
    direction: BlockDirection,
    from: &BlockState,
    to: &BlockState,
) -> bool {
    let faces: Vec<[f64; 4]> = face_shape(from, direction)
        .chain(face_shape(to, direction.opposite()))
        .collect();
    !covers_face(&faces)
}

/// The parts of the collision shape that touch the `direction` face, as `[min_a, min_b, max_a, max_b]`.
fn face_shape(state: &BlockState, direction: BlockDirection) -> impl Iterator<Item = [f64; 4]> {
    const EPSILON: f64 = 1.0e-7;
    let (axis, a, b) = match direction {
        BlockDirection::West | BlockDirection::East => (0, 1, 2),
        BlockDirection::Down | BlockDirection::Up => (1, 0, 2),
        BlockDirection::North | BlockDirection::South => (2, 0, 1),
    };
    let positive = direction.positive();
    state.get_block_collision_shapes().filter_map(move |shape| {
        let min = [shape.min.x, shape.min.y, shape.min.z];
        let max = [shape.max.x, shape.max.y, shape.max.z];
        let touches = if positive {
            max[axis] >= 1.0 - EPSILON
        } else {
            min[axis] <= EPSILON
        };
        touches.then(|| [min[a], min[b], max[a], max[b]])
    })
}

fn covers_face(faces: &[[f64; 4]]) -> bool {
    let cuts = |axis: usize| {
        let mut cuts = vec![0.0, 1.0];
        cuts.extend(
            faces
                .iter()
                .flat_map(|face| [face[axis], face[axis + 2]])
                .filter(|cut| (0.0..=1.0).contains(cut)),
        );
        cuts.sort_by(f64::total_cmp);
        cuts
    };
    if faces.is_empty() {
        return false;
    }
    let (cuts_a, cuts_b) = (cuts(0), cuts(1));
    cuts_a.windows(2).filter(|a| a[0] < a[1]).all(|a| {
        cuts_b.windows(2).filter(|b| b[0] < b[1]).all(|b| {
            let (mid_a, mid_b) = (f64::midpoint(a[0], a[1]), f64::midpoint(b[0], b[1]));
            faces.iter().any(|face| {
                face[0] <= mid_a && mid_a <= face[2] && face[1] <= mid_b && mid_b <= face[3]
            })
        })
    })
}

#[cfg(test)]
mod tests {
    use super::{can_hold_fluid, can_pass_through_wall};
    use pumpkin_data::{Block, BlockDirection};

    #[test]
    fn fluids_wash_away_plants_but_no_solid_blocks() {
        for block in [&Block::AIR, &Block::TORCH, &Block::COBWEB, &Block::WATER] {
            assert!(can_hold_fluid(block.default_state), "{}", block.name);
        }
        for block in [
            &Block::MOSS_BLOCK,
            &Block::MELON,
            &Block::PUMPKIN,
            &Block::RAIL,
            &Block::KELP,
            &Block::OAK_SLAB,
        ] {
            assert!(!can_hold_fluid(block.default_state), "{}", block.name);
        }
    }

    #[test]
    fn bottom_slab_is_closed_below_only() {
        let slab = Block::OAK_SLAB.default_state;
        let air = Block::AIR.default_state;
        assert!(!can_pass_through_wall(BlockDirection::Down, slab, air));
        assert!(can_pass_through_wall(BlockDirection::East, slab, air));
        assert!(can_pass_through_wall(BlockDirection::Up, slab, air));
    }
}
