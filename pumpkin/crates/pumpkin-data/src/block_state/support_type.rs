//! Vanilla `SupportType.RIGID` (and the shape helpers it needs).
//!
//! `BlockState.isFaceSturdy(level, pos, side, SupportType.RIGID)` asks whether the face
//! shape of the block's support shape covers the outer 2-pixel ring of that face, i.e.
//! `Shapes.block()` minus `Block.column(12, 0, 16)`. A hopper, cauldron or composter top
//! does that even though the face is not full, so rails, repeaters, comparators and
//! pressure plates stay on them.
//!
//! The extractor only ships the `FULL` and `CENTER` results (`side_flags`), so the
//! `RIGID` result is computed here from the same shapes vanilla uses: the support shape
//! (`getBlockSupportShape`, by default the empty-context collision shape, which is what
//! `collision_shapes` holds) and vanilla's face slicing (`VoxelShape.getFaceShape`).

use pumpkin_util::math::{boundingbox::BoundingBox, vector3::Vector3};

use crate::block_properties::COLLISION_SHAPES;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU16, Ordering::Relaxed};

use crate::{Block, BlockDirection, BlockState, BlockStateId};

const PX: f64 = 1.0 / 16.0;

/// The 2-dimensional region of a face that must be covered.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum FaceRegion {
    /// `SupportType.FULL`: the whole face.
    Full,
    /// `SupportType.CENTER`: `Block.column(2, 0, 10)`, the 2x2 pixel square in the middle.
    Center,
    /// `SupportType.RIGID`: the whole face minus the middle 12x12 pixels.
    Rigid,
    /// `SupportType.CENTER` on a horizontal face: `Block.column(2, 0, 10)` seen from the
    /// side is 2 pixels wide and covers y 0..10.
    CenterSide,
}

impl FaceRegion {
    fn contains(self, u: f64, v: f64) -> bool {
        if !(0.0..=1.0).contains(&u) || !(0.0..=1.0).contains(&v) {
            return false;
        }
        match self {
            Self::Full => true,
            Self::Center => {
                (7.0 * PX..=9.0 * PX).contains(&u) && (7.0 * PX..=9.0 * PX).contains(&v)
            }
            Self::Rigid => {
                let inner = 2.0 * PX..=14.0 * PX;
                !(inner.contains(&u) && inner.contains(&v))
            }
            Self::CenterSide => (7.0 * PX..=9.0 * PX).contains(&u) && v <= 10.0 * PX,
        }
    }

    /// Region edges along u and v.
    const fn edges(self) -> (&'static [f64], &'static [f64]) {
        match self {
            Self::Full => (&[0.0, 1.0], &[0.0, 1.0]),
            Self::Center => (
                &[0.0, 7.0 * PX, 9.0 * PX, 1.0],
                &[0.0, 7.0 * PX, 9.0 * PX, 1.0],
            ),
            Self::Rigid => (
                &[0.0, 2.0 * PX, 14.0 * PX, 1.0],
                &[0.0, 2.0 * PX, 14.0 * PX, 1.0],
            ),
            Self::CenterSide => (&[0.0, 7.0 * PX, 9.0 * PX, 1.0], &[0.0, 10.0 * PX, 1.0]),
        }
    }

    /// The vanilla support shapes are 3D (`RIGID` is a full-height block minus a
    /// full-height column, `CENTER` is a column 10 pixels tall) and the face shape spans
    /// the whole depth, so on a horizontal face `RIGID` needs the full face and `CENTER`
    /// needs the column's side view.
    const fn for_side(self, side: BlockDirection) -> Self {
        match (self, side) {
            (_, BlockDirection::Up | BlockDirection::Down) | (Self::Full | Self::CenterSide, _) => {
                self
            }
            (Self::Rigid, _) => Self::Full,
            (Self::Center, _) => Self::CenterSide,
        }
    }
}

/// Vanilla `getBlockSupportShape(state, EmptyBlockGetter, ORIGIN)` as a list of boxes.
///
/// Blocks that override `getBlockSupportShape` (see `SupportType` callers) are handled
/// here; every other block uses its empty-context collision shape.
pub(crate) fn support_shapes(state: &BlockState) -> Vec<BoundingBox> {
    let block = Block::from_state_id(state.id);
    let collision = || {
        state
            .collision_shapes
            .iter()
            .map(|&id| COLLISION_SHAPES[id as usize])
            .collect::<Vec<_>>()
    };
    let full = || {
        vec![BoundingBox::new(
            Vector3::new(0.0, 0.0, 0.0),
            Vector3::new(1.0, 1.0, 1.0),
        )]
    };
    let name = block.name;
    if name.ends_with("_leaves") {
        // LeavesBlock: Shapes.empty().
        Vec::new()
    } else if block == &Block::CHORUS_FLOWER {
        // ChorusFlowerBlock.SHAPE_BLOCK_SUPPORT = Block.column(14, 0, 15).
        vec![BoundingBox::new(
            Vector3::new(PX, 0.0, PX),
            Vector3::new(15.0 * PX, 15.0 * PX, 15.0 * PX),
        )]
    } else if block == &Block::MUD || block == &Block::SOUL_SAND || name.ends_with("shulker_box") {
        // MudBlock / SoulSandBlock: Shapes.block(). ShulkerBoxBlock: Shapes.block() while
        // closed; the open lid is block-entity state the static data does not know about.
        full()
    } else if block == &Block::SNOW {
        // SnowLayerBlock: SHAPES[layers] = Block.column(16, 0, layers * 2).
        let layers = f64::from(state.id.as_u16() - Block::SNOW.states[0].id.as_u16() + 1);
        vec![BoundingBox::new(
            Vector3::new(0.0, 0.0, 0.0),
            Vector3::new(1.0, layers * 2.0 * PX, 1.0),
        )]
    } else if name.ends_with("_fence_gate") {
        // FenceGateBlock: open -> empty; closed -> SHAPE_SUPPORT, which is SHAPE_COLLISION
        // starting at y = 5 instead of 0.
        let mut shapes = collision();
        for shape in &mut shapes {
            shape.min.y = shape.min.y.max(5.0 * PX);
        }
        shapes
    } else if name.ends_with("_hanging_sign") {
        // CeilingHangingSignBlock / WallHangingSignBlock: getShape (the outline shape).
        state
            .outline_shapes
            .iter()
            .map(|&id| COLLISION_SHAPES[id as usize])
            .collect()
    } else {
        collision()
    }
}

/// `VoxelShape.getFaceShape(side)` projected onto the face plane: the boxes that fill the
/// voxel layer touching that face, as `(u_min, v_min, u_max, v_max)`.
fn face_rects(shapes: &[BoundingBox], side: BlockDirection) -> Vec<[f64; 4]> {
    // getFaceShape slices the cell containing 0.9999999 (positive) or 1.0E-7 (negative).
    let axis_value = match side {
        BlockDirection::Down | BlockDirection::North | BlockDirection::West => 1.0E-7,
        BlockDirection::Up | BlockDirection::South | BlockDirection::East => 0.999_999_9,
    };
    shapes
        .iter()
        .filter_map(|b| {
            let (a_min, a_max, u_min, u_max, v_min, v_max) = match side {
                BlockDirection::Down | BlockDirection::Up => {
                    (b.min.y, b.max.y, b.min.x, b.max.x, b.min.z, b.max.z)
                }
                BlockDirection::North | BlockDirection::South => {
                    (b.min.z, b.max.z, b.min.x, b.max.x, b.min.y, b.max.y)
                }
                BlockDirection::West | BlockDirection::East => {
                    (b.min.x, b.max.x, b.min.z, b.max.z, b.min.y, b.max.y)
                }
            };
            (a_min <= axis_value && a_max > axis_value && u_max > u_min && v_max > v_min)
                .then_some([u_min, v_min, u_max, v_max])
        })
        .collect()
}

/// `!Shapes.joinIsNotEmpty(face, region, ONLY_SECOND)`: the face covers the region.
fn covers(rects: &[[f64; 4]], region: FaceRegion) -> bool {
    let (u_edges, v_edges) = region.edges();
    let mut us: Vec<f64> = u_edges.to_vec();
    let mut vs: Vec<f64> = v_edges.to_vec();
    for r in rects {
        us.extend([r[0].clamp(0.0, 1.0), r[2].clamp(0.0, 1.0)]);
        vs.extend([r[1].clamp(0.0, 1.0), r[3].clamp(0.0, 1.0)]);
    }
    let sort = |c: &mut Vec<f64>| {
        c.sort_by(f64::total_cmp);
        c.dedup_by(|a, b| (*a - *b).abs() < 1.0E-9);
    };
    sort(&mut us);
    sort(&mut vs);
    for u in us.windows(2) {
        let mu = f64::midpoint(u[0], u[1]);
        for v in vs.windows(2) {
            let mv = f64::midpoint(v[0], v[1]);
            if region.contains(mu, mv)
                && !rects
                    .iter()
                    .any(|r| r[0] < mu && mu < r[2] && r[1] < mv && mv < r[3])
            {
                return false;
            }
        }
    }
    true
}

/// `state.isFaceSturdy(level, pos, side, support)` computed from the shapes.
pub(crate) fn is_face_sturdy(state: &BlockState, side: BlockDirection, region: FaceRegion) -> bool {
    covers(
        &face_rects(&support_shapes(state), side),
        region.for_side(side),
    )
}

/// `isFaceSturdy(.., side, SupportType.RIGID)`, computed once per state and side: rails,
/// repeaters, comparators and pressure plates ask it on every neighbour update.
/// Bits 0-5 mark a side as computed, bits 8-13 hold the result.
pub(crate) fn is_rigid_sturdy(state: &BlockState, side: BlockDirection) -> bool {
    static CACHE: OnceLock<Box<[AtomicU16]>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| {
        (0..BlockStateId::STATE_COUNT)
            .map(|_| AtomicU16::new(0))
            .collect()
    });
    let entry = &cache[usize::from(state.id.0)];
    let bit = side.to_index();
    let known = entry.load(Relaxed);
    if known & (1 << bit) != 0 {
        return known & (1 << (bit + 8)) != 0;
    }
    let rigid = is_face_sturdy(state, side, FaceRegion::Rigid);
    entry.fetch_or((1 << bit) | (u16::from(rigid) << (bit + 8)), Relaxed);
    rigid
}

#[cfg(test)]
mod tests {
    use super::{FaceRegion, is_face_sturdy, is_rigid_sturdy};
    use crate::{Block, BlockDirection, BlockStateId};

    const ALL: [BlockDirection; 6] = [
        BlockDirection::Down,
        BlockDirection::Up,
        BlockDirection::North,
        BlockDirection::South,
        BlockDirection::West,
        BlockDirection::East,
    ];

    /// The shapes and face slicing reproduce the extractor's `FULL` and `CENTER` flags
    /// (which came from vanilla's own `isFaceSturdy`) for every state and side, so the
    /// same shapes can be trusted for `RIGID`.
    #[test]
    fn computed_full_and_center_match_extracted_flags() {
        let mut mismatches = Vec::new();
        for raw in 0..BlockStateId::STATE_COUNT {
            let state = BlockStateId::new(raw).unwrap().to_state();
            let name = Block::from_state_id(state.id).name;
            for side in ALL {
                let full = is_face_sturdy(state, side, FaceRegion::Full);
                if full != state.is_side_solid(side) {
                    mismatches.push(format!("{name} {raw} {side:?} FULL computed={full}"));
                }
                if matches!(side, BlockDirection::Up | BlockDirection::Down) {
                    let center = full || is_face_sturdy(state, side, FaceRegion::Center);
                    if center != state.is_center_solid(side) {
                        mismatches.push(format!("{name} {raw} {side:?} CENTER computed={center}"));
                    }
                }
            }
        }
        assert!(
            mismatches.is_empty(),
            "{} mismatches: {:#?}",
            mismatches.len(),
            &mismatches[..mismatches.len().min(40)]
        );
    }

    #[test]
    fn rigid_tops_match_vanilla() {
        let rigid = |b: &Block| {
            b.states
                .iter()
                .map(|s| s.is_rigid_supporting(BlockDirection::Up))
                .collect::<Vec<_>>()
        };
        // Hopper top is the 2-pixel rim: rigid for every facing, never FULL.
        assert!(rigid(&Block::HOPPER).iter().all(|r| *r));
        assert!(
            Block::HOPPER
                .states
                .iter()
                .all(|s| !s.is_side_solid(BlockDirection::Up))
        );
        assert!(rigid(&Block::CAULDRON).iter().all(|r| *r));
        assert!(rigid(&Block::WATER_CAULDRON).iter().all(|r| *r));
        assert!(rigid(&Block::COMPOSTER).iter().all(|r| *r));
        assert!(rigid(&Block::STONE).iter().all(|r| *r));
        assert!(rigid(&Block::SOUL_SAND).iter().all(|r| *r));
        assert!(rigid(&Block::MUD).iter().all(|r| *r));
        // Not rigid: leaves (empty support shape), chorus flower, glass panes, fences,
        // walls, snow below 8 layers, air.
        assert!(rigid(&Block::OAK_LEAVES).iter().all(|r| !*r));
        assert!(rigid(&Block::CHORUS_FLOWER).iter().all(|r| !*r));
        assert!(rigid(&Block::OAK_FENCE).iter().all(|r| !*r));
        assert!(rigid(&Block::COBBLESTONE_WALL).iter().all(|r| !*r));
        assert!(rigid(&Block::GLASS_PANE).iter().all(|r| !*r));
        assert!(rigid(&Block::AIR).iter().all(|r| !*r));
        let snow = rigid(&Block::SNOW);
        assert_eq!(
            snow,
            [false, false, false, false, false, false, false, true]
        );
    }

    /// The per-state cache gives the computed answer, the first time and after.
    #[test]
    fn rigid_cache_matches_the_computation() {
        for _ in 0..2 {
            for raw in 0..BlockStateId::STATE_COUNT {
                let state = BlockStateId::new(raw).unwrap().to_state();
                for side in ALL {
                    assert_eq!(
                        is_rigid_sturdy(state, side),
                        is_face_sturdy(state, side, FaceRegion::Rigid),
                        "{raw} {side:?}"
                    );
                }
            }
        }
    }

    /// `RIGID_SUPPORT_SHAPE` is the block minus a full-height column, so on a horizontal
    /// face nothing short of the full face covers it.
    #[test]
    fn rigid_on_a_horizontal_face_is_full() {
        for raw in 0..BlockStateId::STATE_COUNT {
            let state = BlockStateId::new(raw).unwrap().to_state();
            for side in [
                BlockDirection::North,
                BlockDirection::South,
                BlockDirection::West,
                BlockDirection::East,
            ] {
                assert_eq!(
                    state.is_rigid_supporting(side),
                    state.is_side_solid(side),
                    "{} {raw} {side:?}",
                    Block::from_state_id(state.id).name
                );
            }
        }
        // Without the side mapping a block whose side face is only a ring would count.
        assert!(!super::covers(
            &[
                [0.0, 0.0, 1.0, 0.125],
                [0.0, 0.875, 1.0, 1.0],
                [0.0, 0.0, 0.125, 1.0],
                [0.875, 0.0, 1.0, 1.0]
            ],
            FaceRegion::Rigid.for_side(BlockDirection::North)
        ));
    }
}
