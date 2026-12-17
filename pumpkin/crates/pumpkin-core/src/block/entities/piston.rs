use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};

use crossbeam::atomic::AtomicCell;
use pumpkin_data::{
    Block, BlockDirection, BlockState, FacingExt,
    block_properties::{PistonHeadLikeProperties, PistonType},
};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::{
    boundingbox::BoundingBox,
    position::BlockPos,
    vector3::{Axis, Vector3},
};
use pumpkin_world::block::BlockStateCodec;

use crate::block::blocks::piston::piston::PistonProps;
use crate::entity::EntityBase;
use crate::world::{BlockFlags, World};

use super::BlockEntity;

const PUSH_OFFSET: f64 = 0.01;

/// Moving blocks in all worlds, so collision checks can skip looking for them.
static MOVING_BLOCKS: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /// Vanilla `NOCLIP`: blocks moving this way do not stop the entity a piston is moving.
    static NOCLIP: Cell<Option<BlockDirection>> = const { Cell::new(None) };
}

/// Counts the block entity in [`MOVING_BLOCKS`] for as long as it exists.
struct MovingBlock;

impl MovingBlock {
    fn new() -> Self {
        MOVING_BLOCKS.fetch_add(1, Ordering::Relaxed);
        Self
    }
}

impl Drop for MovingBlock {
    fn drop(&mut self) {
        MOVING_BLOCKS.fetch_sub(1, Ordering::Relaxed);
    }
}

pub struct PistonBlockEntity {
    pub position: BlockPos,
    pub pushed_block_state: &'static BlockState,
    pub facing: BlockDirection,
    pub current_progress: AtomicCell<f32>,
    pub last_progress: AtomicCell<f32>,
    pub extending: bool,
    pub source: bool,
    last_ticked: AtomicI64,
    removed: AtomicBool,
    _moving: MovingBlock,
}

#[cfg(test)]
impl PistonBlockEntity {
    /// The game time of the last tick (the stamp the S10 merge test checks).
    pub(crate) fn last_ticked(&self) -> i64 {
        self.last_ticked.load(Ordering::Relaxed)
    }
}

impl PistonBlockEntity {
    pub const ID: &'static str = "minecraft:piston";

    #[must_use]
    pub fn new(
        position: BlockPos,
        pushed_block_state: &'static BlockState,
        facing: BlockDirection,
        extending: bool,
        source: bool,
    ) -> Self {
        Self::with_progress(position, pushed_block_state, facing, extending, source, 0.0)
    }

    fn with_progress(
        position: BlockPos,
        pushed_block_state: &'static BlockState,
        facing: BlockDirection,
        extending: bool,
        source: bool,
        progress: f32,
    ) -> Self {
        Self {
            position,
            pushed_block_state,
            facing,
            current_progress: progress.into(),
            last_progress: progress.into(),
            extending,
            source,
            last_ticked: AtomicI64::new(0),
            removed: AtomicBool::new(false),
            _moving: MovingBlock::new(),
        }
    }

    /// Whether the block entity already had its tick at this game time.
    pub fn ticked_at(&self, game_time: i64) -> bool {
        self.last_ticked.load(Ordering::Relaxed) == game_time
    }

    const fn movement_direction(&self) -> BlockDirection {
        if self.extending {
            self.facing
        } else {
            self.facing.opposite()
        }
    }

    /// Vanilla `getExtendedProgress`: how far the block is from its final position.
    fn extended_progress(&self, progress: f32) -> f32 {
        if self.extending {
            progress - 1.0
        } else {
            1.0 - progress
        }
    }

    fn dir_vec(dir: BlockDirection, scale: f64) -> Vector3<f64> {
        dir.to_offset().to_f64().multiply(scale, scale, scale)
    }

    const fn axis(dir: BlockDirection) -> Axis {
        match dir {
            BlockDirection::West | BlockDirection::East => Axis::X,
            BlockDirection::Down | BlockDirection::Up => Axis::Y,
            BlockDirection::North | BlockDirection::South => Axis::Z,
        }
    }

    fn is_retracting_base(&self) -> bool {
        let block = self.pushed_block_state.id.to_block();
        !self.extending
            && self.source
            && (block == &Block::PISTON || block == &Block::STICKY_PISTON)
    }

    fn head_state(facing: BlockDirection, short: bool) -> &'static BlockState {
        let mut props = PistonHeadLikeProperties::default(&Block::PISTON_HEAD);
        props.facing = facing.to_facing();
        props.short = short;
        props.r#type = PistonType::Normal;
        BlockState::from_id(props.to_state_id(&Block::PISTON_HEAD))
    }

    /// Vanilla `getCollisionRelatedBlockState`.
    fn pushing_state(&self) -> &'static BlockState {
        if self.is_retracting_base() {
            Self::head_state(
                PistonProps::from_state_id(self.pushed_block_state.id)
                    .facing
                    .to_block_direction(),
                self.current_progress.load() > 0.25,
            )
        } else {
            self.pushed_block_state
        }
    }

    fn shapes_at(&self, state: &'static BlockState, offset: Vector3<f64>) -> Vec<BoundingBox> {
        state
            .get_block_collision_shapes_at(&self.position)
            .map(|shape| shape.at_pos(self.position).shift(offset))
            .collect()
    }

    fn progress_offset(&self) -> Vector3<f64> {
        let amount = self.extended_progress(self.current_progress.load());
        Self::dir_vec(self.facing, f64::from(amount))
    }

    /// Vanilla `getCollisionShape`, in world coordinates.
    fn collision_shapes(&self) -> Vec<BoundingBox> {
        let mut shapes = if self.is_retracting_base() {
            let block = self.pushed_block_state.id.to_block();
            let mut props = PistonProps::from_state_id(self.pushed_block_state.id);
            props.extended = true;
            self.shapes_at(
                BlockState::from_id(props.to_state_id(block)),
                Vector3::default(),
            )
        } else {
            Vec::new()
        };
        let progress = self.current_progress.load();
        if progress < 1.0 && NOCLIP.get() == Some(self.movement_direction()) {
            return shapes;
        }
        let state = if self.source {
            Self::head_state(self.facing, self.extending != (1.0 - progress < 0.25))
        } else {
            self.pushed_block_state
        };
        shapes.extend(self.shapes_at(state, self.progress_offset()));
        shapes
    }

    /// Vanilla `isFaceSturdy(level, pos, face)` (`SupportType.FULL`) of the `moving_piston` at
    /// `pos`: see [`Self::face_supports_at`].
    #[must_use]
    pub fn is_face_sturdy_at(world: &World, pos: &BlockPos, face: BlockDirection) -> bool {
        Self::face_supports_at(world, pos, face, FaceSupport::Full)
    }

    /// Vanilla `isFaceSturdy(level, pos, face, support)` of the `moving_piston` at `pos` (sandfix):
    /// its shape is dynamic (`MovingPistonBlock.getCollisionShape` = the block entity's collision
    /// shape, the moved block where it is now; `getBlockSupportShape` is the collision shape), so
    /// a block that arrived but whose moving piston did not finish yet (progress 1) still holds a
    /// wall attachment that finishes before it, as a coral wall fan in a TNT duper. False without
    /// the block entity (vanilla: empty shape).
    #[must_use]
    pub fn face_supports_at(
        world: &World,
        pos: &BlockPos,
        face: BlockDirection,
        support: FaceSupport,
    ) -> bool {
        let Some(entity) = world.get_block_entity(pos) else {
            return false;
        };
        let Some(piston) = entity.as_any().downcast_ref::<Self>() else {
            return false;
        };
        let origin = pos.0.to_f64();
        let boxes: Vec<([f64; 3], [f64; 3])> = piston
            .collision_shapes()
            .iter()
            .map(|shape| {
                let min = shape.min.sub(&origin);
                let max = shape.max.sub(&origin);
                ([min.x, min.y, min.z], [max.x, max.y, max.z])
            })
            .collect();
        face_shape_supports(&boxes, face, support)
    }

    /// The moving blocks that `area` touches, with their shapes. They can reach one block out
    /// of their own position.
    #[must_use]
    pub fn collisions_in(world: &World, area: &BoundingBox) -> Vec<(BlockPos, Vec<BoundingBox>)> {
        if MOVING_BLOCKS.load(Ordering::Relaxed) == 0 {
            return Vec::new();
        }
        let one = Vector3::new(1, 1, 1);
        let min = BlockPos(area.min_block_pos().0 - one);
        let max = BlockPos(area.max_block_pos().0 + one);
        BlockPos::iterate(min, max)
            .filter(|pos| world.get_block(pos) == &Block::MOVING_PISTON)
            .filter_map(|pos| {
                let entity = world.get_block_entity(&pos)?;
                let piston = entity.as_any().downcast_ref::<Self>()?;
                let mut shapes = piston.collision_shapes();
                shapes.retain(|shape| shape.intersects(area));
                (!shapes.is_empty()).then_some((pos, shapes))
            })
            .collect()
    }

    /// Vanilla `PistonMath.getMovementArea`: what the leading face of `aabb` passes through.
    fn movement_area(aabb: &BoundingBox, dir: BlockDirection, amount: f64) -> BoundingBox {
        let mut area = *aabb;
        let axis = Self::axis(dir);
        if dir.positive() {
            let face = aabb.max.get_axis(axis);
            area.min.set_axis(axis, face);
            area.max.set_axis(axis, face + amount);
        } else {
            let face = aabb.min.get_axis(axis);
            area.min.set_axis(axis, face - amount);
            area.max.set_axis(axis, face);
        }
        area
    }

    const fn union(a: &BoundingBox, b: &BoundingBox) -> BoundingBox {
        BoundingBox::new(
            Vector3::new(
                a.min.x.min(b.min.x),
                a.min.y.min(b.min.y),
                a.min.z.min(b.min.z),
            ),
            Vector3::new(
                a.max.x.max(b.max.x),
                a.max.y.max(b.max.y),
                a.max.z.max(b.max.z),
            ),
        )
    }

    /// Vanilla `moveCollidedEntities`. Players are left out: their clients run the piston
    /// themselves and report where they end up.
    fn move_collided_entities(&self, world: &Arc<World>, new_progress: f32) {
        let movement = self.movement_direction();
        let delta_progress = f64::from(new_progress - self.current_progress.load());
        let shapes = self.shapes_at(self.pushing_state(), self.progress_offset());
        let Some(bounds) = shapes.iter().copied().reduce(|a, b| Self::union(&a, &b)) else {
            return;
        };
        let search = Self::union(
            &Self::movement_area(&bounds, movement, delta_progress),
            &bounds,
        );
        let cause_bounce = self.pushed_block_state.id.to_block() == &Block::SLIME_BLOCK;

        for entity in world.get_entities_at_box(&search) {
            if entity.ignores_pistons() {
                continue;
            }
            let base = entity.get_entity();
            if cause_bounce {
                let mut velocity = base.velocity.load();
                let axis = Self::axis(movement);
                velocity.set_axis(axis, Self::dir_vec(movement, 1.0).get_axis(axis));
                base.velocity.store(velocity);
            }

            let mut delta: f64 = 0.0;
            for shape in &shapes {
                let moving = Self::movement_area(shape, movement, delta_progress);
                let entity_box = base.bounding_box.load();
                if moving.intersects(&entity_box) {
                    delta = delta.max(Self::get_movement(&moving, movement, &entity_box));
                    if delta >= delta_progress {
                        break;
                    }
                }
            }
            if delta <= 0.0 {
                continue;
            }
            let delta = delta.min(delta_progress) + PUSH_OFFSET;
            Self::move_entity_by_piston(movement, entity.as_ref(), delta, movement);
            if !self.extending && self.source {
                self.fix_entity_within_piston_base(entity.as_ref(), movement, delta_progress);
            }
        }
    }

    /// Vanilla `getMovement`: how far `aabb` has to move to be outside of `outside_of`.
    fn get_movement(outside_of: &BoundingBox, movement: BlockDirection, aabb: &BoundingBox) -> f64 {
        let axis = Self::axis(movement);
        if movement.positive() {
            outside_of.max.get_axis(axis) - aabb.min.get_axis(axis)
        } else {
            aabb.max.get_axis(axis) - outside_of.min.get_axis(axis)
        }
    }

    fn move_entity_by_piston(
        piston_direction: BlockDirection,
        entity: &dyn EntityBase,
        delta: f64,
        movement: BlockDirection,
    ) {
        NOCLIP.set(Some(piston_direction));
        entity
            .get_entity()
            .move_by_piston(entity, Self::dir_vec(movement, delta));
        NOCLIP.set(None);
        entity.get_entity().tick_block_collisions(entity);
    }

    /// Vanilla `moveStuckEntities`: honey carries what stands on it.
    fn move_stuck_entities(&self, world: &Arc<World>, new_progress: f32) {
        let movement = self.movement_direction();
        if self.pushed_block_state.id.to_block() != &Block::HONEY_BLOCK
            || Self::axis(movement) == Axis::Y
        {
            return;
        }
        let sticky_top = self
            .pushed_block_state
            .get_block_collision_shapes_at(&self.position)
            .map(|shape| shape.max.y)
            .fold(0.0, f64::max);
        let area = BoundingBox::new(
            Vector3::new(0.0, sticky_top, 0.0),
            Vector3::new(1.0, 1.500_001_000_000_000_1, 1.0),
        )
        .at_pos(self.position)
        .shift(self.progress_offset());
        let delta_progress = f64::from(new_progress - self.current_progress.load());

        for entity in world.get_entities_at_box(&area) {
            let base = entity.get_entity();
            let pos = base.pos.load();
            let is_stuck = !entity.ignores_pistons()
                && base.on_ground.load(Ordering::Relaxed)
                && (base.get_supporting_block_pos() == Some(self.position)
                    || (pos.x >= area.min.x
                        && pos.x <= area.max.x
                        && pos.z >= area.min.z
                        && pos.z <= area.max.z));
            if is_stuck {
                Self::move_entity_by_piston(movement, entity.as_ref(), delta_progress, movement);
            }
        }
    }

    fn fix_entity_within_piston_base(
        &self,
        entity: &dyn EntityBase,
        direction: BlockDirection,
        delta_progress: f64,
    ) {
        let entity_box = entity.get_entity().bounding_box.load();
        let base_box = BoundingBox::from_block(&self.position);
        if !entity_box.intersects(&base_box) {
            return;
        }
        let intersection = BoundingBox::new(
            Vector3::new(
                entity_box.min.x.max(base_box.min.x),
                entity_box.min.y.max(base_box.min.y),
                entity_box.min.z.max(base_box.min.z),
            ),
            Vector3::new(
                entity_box.max.x.min(base_box.max.x),
                entity_box.max.y.min(base_box.max.y),
                entity_box.max.z.min(base_box.max.z),
            ),
        );
        let opposite = direction.opposite();
        let delta = Self::get_movement(&base_box, opposite, &entity_box) + PUSH_OFFSET;
        let delta_intersected =
            Self::get_movement(&base_box, opposite, &intersection) + PUSH_OFFSET;
        if (delta - delta_intersected).abs() < PUSH_OFFSET {
            let delta = delta.min(delta_progress) + PUSH_OFFSET;
            Self::move_entity_by_piston(direction, entity, delta, opposite);
        }
    }

    /// Vanilla `finalTick`: puts the block down at once.
    pub fn finish(&self, world: &Arc<World>) {
        if self.last_progress.load() >= 1.0 {
            return;
        }
        self.current_progress.store(1.0);
        self.last_progress.store(1.0);
        self.removed.store(true, Ordering::Relaxed);
        let pos = &self.position;
        world.remove_block_entity(pos);
        if world.get_block(pos) == &Block::MOVING_PISTON {
            let state = if self.source {
                Block::AIR.default_state.id
            } else {
                world.update_from_neighbor_shapes(self.pushed_block_state.id, pos)
            };
            world.set_block_state(pos, state, BlockFlags::NOTIFY_ALL);
            world.update_neighbor(pos, Block::from_state_id(state));
        }
    }

    fn arrive(&self, world: &Arc<World>) {
        let pos = &self.position;
        self.removed.store(true, Ordering::Relaxed);
        world.remove_block_entity(pos);
        if world.get_block(pos) != &Block::MOVING_PISTON {
            return;
        }
        let moved_state = self.pushed_block_state.id;
        let new_state = world.update_from_neighbor_shapes(moved_state, pos);
        if new_state.to_state().is_air() {
            world.set_block_state(
                pos,
                moved_state,
                BlockFlags::MOVED
                    | BlockFlags::UPDATE_KNOWN_SHAPE
                    | BlockFlags::SKIP_BLOCK_ENTITY_REPLACED_CALLBACK,
            );
            if moved_state != new_state {
                world.break_block(pos, None, BlockFlags::NOTIFY_ALL);
            }
            return;
        }
        let new_state = new_state
            .to_state()
            .set_waterlogged(false)
            .map_or(new_state, |dry| dry.id);
        world.set_block_state(pos, new_state, BlockFlags::NOTIFY_ALL | BlockFlags::MOVED);
        world.update_neighbor(pos, Block::from_state_id(new_state));
    }
}

/// Which part of a face must be covered (vanilla `SupportType`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FaceSupport {
    /// `FULL`: the whole face.
    Full,
    /// `CENTER`: `Block.column(2, 0, 10)` (x/z 7..9, y 0..10 sixteenths) seen from the face.
    Center,
    /// `RIGID`: the block without the `column(12, 0, 16)` hole (a ring on a top or bottom face,
    /// the whole face on a side).
    Rigid,
}

/// Vanilla `SupportType.isSupporting` on a shape given as boxes relative to the block.
///
/// As `getFaceShape(face)`: the union of the boxes that contain the voxel layer next to the
/// face, projected on it, so a face covered by several boxes together (stairs) counts as
/// covered.
#[must_use]
pub fn face_shape_supports(
    boxes: &[([f64; 3], [f64; 3])],
    face: BlockDirection,
    support: FaceSupport,
) -> bool {
    const EPSILON: f64 = 1.0e-7;
    let axis = match face {
        BlockDirection::West | BlockDirection::East => 0,
        BlockDirection::Down | BlockDirection::Up => 1,
        BlockDirection::North | BlockDirection::South => 2,
    };
    let layer = if face.positive() {
        1.0 - EPSILON
    } else {
        EPSILON
    };
    let (u, v) = match axis {
        0 => (1, 2),
        1 => (0, 2),
        _ => (0, 1),
    };
    // The face slice, clipped to the block's face.
    let slice: Vec<[f64; 4]> = boxes
        .iter()
        .filter(|(min, max)| min[axis] <= layer && layer < max[axis])
        .map(|(min, max)| {
            [
                min[u].max(0.0),
                max[u].min(1.0),
                min[v].max(0.0),
                max[v].min(1.0),
            ]
        })
        .filter(|b| b[0] < b[1] && b[2] < b[3])
        .collect();
    let sixteenth = |n: f64| n / 16.0;
    // Whether a point of the face (in block coordinates, `axis` free) must be covered.
    let required = |point: [f64; 3]| match support {
        FaceSupport::Full => true,
        FaceSupport::Center => {
            let center = |c: f64| (sixteenth(7.0)..=sixteenth(9.0)).contains(&c);
            (axis == 0 || center(point[0]))
                && (axis == 1 || point[1] <= sixteenth(10.0))
                && (axis == 2 || center(point[2]))
        }
        FaceSupport::Rigid => {
            let hole = |c: f64| sixteenth(2.0) < c && c < sixteenth(14.0);
            axis != 1 || !(hole(point[0]) && hole(point[2]))
        }
    };
    let mut us = vec![0.0, 1.0];
    let mut vs = vec![0.0, 1.0];
    for edge in [2.0, 7.0, 9.0, 10.0, 14.0] {
        us.push(sixteenth(edge));
        vs.push(sixteenth(edge));
    }
    for b in &slice {
        us.extend([b[0], b[1]]);
        vs.extend([b[2], b[3]]);
    }
    for list in [&mut us, &mut vs] {
        list.sort_by(f64::total_cmp);
        list.dedup_by(|a, b| (*a - *b).abs() < EPSILON);
    }
    for cell_u in us.windows(2) {
        let cu = f64::midpoint(cell_u[0], cell_u[1]);
        for cell_v in vs.windows(2) {
            let cv = f64::midpoint(cell_v[0], cell_v[1]);
            let mut point = [0.5; 3];
            point[u] = cu;
            point[v] = cv;
            if required(point)
                && !slice
                    .iter()
                    .any(|b| b[0] <= cu && cu <= b[1] && b[2] <= cv && cv <= b[3])
            {
                return false;
            }
        }
    }
    true
}

const BLOCK_STATE: &str = "blockState";
const FACING: &str = "facing";
const LAST_PROGRESS: &str = "progress";
const EXTENDING: &str = "extending";
const SOURCE: &str = "source";

impl BlockEntity for PistonBlockEntity {
    fn shift_stamps(&self, delta: i64) {
        crate::server::regions::clock::shift_stamp_atomic(&self.last_ticked, delta);
    }

    fn resource_location(&self) -> &'static str {
        Self::ID
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn tick(&self, world: &Arc<World>) {
        if self.removed.load(Ordering::Relaxed) {
            return;
        }
        let now = world.get_world_age();
        let last = self.last_ticked.swap(now, Ordering::Relaxed);
        crate::server::regions::clock::check_past_stamp("piston.ticked_at", last, now);
        let progress = self.current_progress.load();
        self.last_progress.store(progress);
        if progress >= 1.0 {
            self.arrive(world);
            return;
        }
        let new_progress = progress + 0.5;
        self.move_collided_entities(world, new_progress);
        self.move_stuck_entities(world, new_progress);
        self.current_progress.store(new_progress.min(1.0));
    }

    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, _position: &BlockPos) {
        self.finish(world);
    }

    fn from_nbt(nbt: &pumpkin_nbt::compound::NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        let pushed_block_state = nbt
            .get(BLOCK_STATE)
            .and_then(BlockStateCodec::state_from_nbt)
            .map_or(Block::AIR.default_state, BlockState::from_id);
        let facing = nbt.get_byte(FACING).unwrap_or(0);
        let progress = nbt.get_float(LAST_PROGRESS).unwrap_or(0.0);
        let extending = nbt.get_bool(EXTENDING).unwrap_or(false);
        let source = nbt.get_bool(SOURCE).unwrap_or(false);
        Self::with_progress(
            position,
            pushed_block_state,
            BlockDirection::from_index(facing as u8).unwrap_or(BlockDirection::Down),
            extending,
            source,
            progress,
        )
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        nbt.put(
            BLOCK_STATE,
            BlockStateCodec::state_to_nbt(self.pushed_block_state.id),
        );
        nbt.put_byte(FACING, self.facing.to_index() as i8);
        nbt.put_float(LAST_PROGRESS, self.last_progress.load());
        nbt.put_bool(EXTENDING, self.extending);
        nbt.put_bool(SOURCE, self.source);
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        self.write_nbt(&mut nbt);
        Some(nbt)
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[cfg(test)]
mod face_support_tests {
    use super::{FaceSupport, face_shape_supports};
    use pumpkin_data::BlockDirection;

    const FULL: ([f64; 3], [f64; 3]) = ([0.0; 3], [1.0; 3]);
    /// A north-facing bottom stair (`assets/blocks.json` collision boxes): the bottom slab and
    /// the north half of the top.
    const STAIR: [([f64; 3], [f64; 3]); 2] = [
        ([0.0, 0.0, 0.0], [1.0, 0.5, 1.0]),
        ([0.0, 0.5, 0.0], [1.0, 1.0, 0.5]),
    ];

    /// Vanilla `getFaceShape` is the union of the boxes: the stair's back (north) face is full
    /// although no single box covers it; its south face is not.
    #[test]
    fn a_face_covered_by_two_boxes_is_full() {
        assert!(face_shape_supports(
            &STAIR,
            BlockDirection::North,
            FaceSupport::Full
        ));
        assert!(!face_shape_supports(
            &STAIR,
            BlockDirection::South,
            FaceSupport::Full
        ));
        assert!(!face_shape_supports(
            &STAIR,
            BlockDirection::East,
            FaceSupport::Full
        ));
        assert!(face_shape_supports(
            &STAIR,
            BlockDirection::Down,
            FaceSupport::Full
        ));
        // Top: only the north half reaches y = 1; the centre column (z 7..9) is not covered.
        assert!(!face_shape_supports(
            &STAIR,
            BlockDirection::Up,
            FaceSupport::Center
        ));
        // East side: the slab and the top half cover y 0..10 at z 7..9? z 7..9 above y 0.5 is
        // open, so the side centre (y 0..10) is not covered.
        assert!(!face_shape_supports(
            &STAIR,
            BlockDirection::East,
            FaceSupport::Center
        ));
    }

    /// A full block on its cell supports every kind; moved half way it supports none (vanilla's
    /// moving piston shape is offset by the progress).
    #[test]
    fn a_moving_block_supports_only_where_it_is() {
        for face in BlockDirection::all() {
            for support in [FaceSupport::Full, FaceSupport::Center, FaceSupport::Rigid] {
                assert!(face_shape_supports(&[FULL], face, support));
            }
        }
        let half = ([0.0, 0.0, -0.5], [1.0, 1.0, 0.5]);
        assert!(!face_shape_supports(
            &[half],
            BlockDirection::South,
            FaceSupport::Full
        ));
        assert!(!face_shape_supports(
            &[half],
            BlockDirection::Up,
            FaceSupport::Full
        ));
        assert!(face_shape_supports(
            &[half],
            BlockDirection::North,
            FaceSupport::Full
        ));
        assert!(!face_shape_supports(
            &[],
            BlockDirection::Up,
            FaceSupport::Center
        ));
    }

    /// `CENTER` and `RIGID` regions: a top ring (hopper-like) is rigid but not centre; a post
    /// (x/z 6..10) is centre but not rigid.
    #[test]
    fn centre_and_rigid_regions() {
        let s = |n: f64| n / 16.0;
        let ring = [
            ([0.0, 0.0, 0.0], [1.0, 1.0, s(2.0)]),
            ([0.0, 0.0, s(14.0)], [1.0, 1.0, 1.0]),
            ([0.0, 0.0, 0.0], [s(2.0), 1.0, 1.0]),
            ([s(14.0), 0.0, 0.0], [1.0, 1.0, 1.0]),
        ];
        assert!(face_shape_supports(
            &ring,
            BlockDirection::Up,
            FaceSupport::Rigid
        ));
        assert!(!face_shape_supports(
            &ring,
            BlockDirection::Up,
            FaceSupport::Center
        ));
        assert!(!face_shape_supports(
            &ring,
            BlockDirection::Up,
            FaceSupport::Full
        ));
        let post = [([s(6.0), 0.0, s(6.0)], [s(10.0), 1.0, s(10.0)])];
        assert!(face_shape_supports(
            &post,
            BlockDirection::Up,
            FaceSupport::Center
        ));
        assert!(!face_shape_supports(
            &post,
            BlockDirection::Up,
            FaceSupport::Rigid
        ));
        assert!(face_shape_supports(
            &post,
            BlockDirection::Down,
            FaceSupport::Center
        ));
    }
}
