use std::ops::RangeInclusive;

use pumpkin_nbt::compound::NbtCompound;
use pumpkin_protocol::java::client::play::{
    CInitializeWorldBorder, CSetBorderCenter, CSetBorderLerpSize, CSetBorderSize,
    CSetBorderWarningDelay, CSetBorderWarningDistance,
};
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world_info::LevelData;

use crate::entity::Entity;

use super::World;

/// Vanilla `WorldBorder.MAX_SIZE`.
pub const MAX_SIZE: f64 = 5.999_996_8E7;
/// Vanilla `WorldBorder.MAX_CENTER_COORDINATE`.
pub const MAX_CENTER_COORDINATE: f64 = 2.999_998_4E7;

/// A border on its way to another size.
struct Movement {
    from: f64,
    to: f64,
    /// Vanilla `MovingBorderExtent.previousSize`: the size before the last tick, which the edges
    /// (`getMinX()` = `getMinX(0.0F)`) use.
    previous: f64,
    ticks: i64,
    ticks_left: i64,
}

pub struct Worldborder {
    pub center_x: f64,
    pub center_z: f64,
    /// The current diameter, also while the border moves.
    size: f64,
    movement: Option<Movement>,
    pub portal_teleport_boundary: i32,
    pub warning_blocks: i32,
    pub warning_time: i32,
    pub damage_per_block: f64,
    pub buffer: f64,
}

/// The packet of a border change. Plugins may read the border while they handle it, so it is sent
/// after the border is unlocked.
#[must_use = "the clients do not see the change until this is sent"]
pub enum BorderUpdate {
    Init(CInitializeWorldBorder),
    Center(CSetBorderCenter),
    Size(CSetBorderSize),
    LerpSize(CSetBorderLerpSize),
    WarningDelay(CSetBorderWarningDelay),
    WarningDistance(CSetBorderWarningDistance),
}

impl BorderUpdate {
    pub fn broadcast(&self, world: &World) {
        match self {
            Self::Init(packet) => world.broadcast_packet_all(packet),
            Self::Center(packet) => world.broadcast_packet_all(packet),
            Self::Size(packet) => world.broadcast_packet_all(packet),
            Self::LerpSize(packet) => world.broadcast_packet_all(packet),
            Self::WarningDelay(packet) => world.broadcast_packet_all(packet),
            Self::WarningDistance(packet) => world.broadcast_packet_all(packet),
        }
    }
}

impl Worldborder {
    #[must_use]
    pub const fn new(x: f64, z: f64, size: f64, warning_blocks: i32, warning_time: i32) -> Self {
        Self {
            center_x: x,
            center_z: z,
            size,
            movement: None,
            portal_teleport_boundary: 29_999_984,
            warning_blocks,
            warning_time,
            // Vanilla `WorldBorder.Settings.DEFAULT`
            damage_per_block: 0.2,
            buffer: 5.0,
        }
    }

    /// The border of a world without a `world_border.dat`. Worlds from before that file have one
    /// border in `level.dat`, which vanilla `LevelDatToSavedDataFileFix` hands to every dimension.
    #[must_use]
    pub fn from_level_info(level_info: &LevelData, coordinate_scale: f64) -> Self {
        let mut data = NbtCompound::new();
        data.put_double("center_x", level_info.border_center_x / coordinate_scale);
        data.put_double("center_z", level_info.border_center_z / coordinate_scale);
        data.put_double("size", level_info.border_size);
        data.put_double("lerp_target", level_info.border_size_lerp_target);
        data.put_long("lerp_time", level_info.border_size_lerp_time);
        data.put_double("damage_per_block", level_info.border_damage_per_block);
        data.put_double("safe_zone", level_info.border_safe_zone);
        data.put_int("warning_blocks", level_info.border_warning_blocks as i32);
        // Seconds in level.dat, ticks in the border.
        let warning_time = level_info.border_warning_time * 20.0;
        data.put_int("warning_time", warning_time as i32);

        let mut border = Self::new(0.0, 0.0, MAX_SIZE, 5, 300);
        border.read_nbt(&data);
        border
    }

    /// Reads the `data` of `world_border.dat`. The border keeps its value for what is missing or
    /// out of range.
    pub fn read_nbt(&mut self, data: &NbtCompound) {
        let read = |field, range: RangeInclusive<f64>, value: &mut f64| {
            if let Some(saved) = data.get_double(field).filter(|v| range.contains(v)) {
                *value = saved;
            }
        };
        let center = -MAX_CENTER_COORDINATE..=MAX_CENTER_COORDINATE;
        read("center_x", center.clone(), &mut self.center_x);
        read("center_z", center, &mut self.center_z);
        read("size", 1.0..=MAX_SIZE, &mut self.size);
        self.movement = None;
        if let Some(ticks) = data.get_long("lerp_time").filter(|ticks| *ticks > 0) {
            let mut target = self.size;
            read("lerp_target", 1.0..=MAX_SIZE, &mut target);
            self.move_to(target, ticks);
        }
        read(
            "damage_per_block",
            0.0..=f64::MAX,
            &mut self.damage_per_block,
        );
        read("safe_zone", 0.0..=f64::MAX, &mut self.buffer);
        if let Some(warning_blocks) = data.get_int("warning_blocks") {
            self.warning_blocks = warning_blocks;
        }
        if let Some(warning_time) = data.get_int("warning_time") {
            self.warning_time = warning_time;
        }
    }

    /// Writes the fields of vanilla `WorldBorder.Settings`.
    pub fn write_nbt(&self, data: &mut NbtCompound) {
        data.put_double("center_x", self.center_x);
        data.put_double("center_z", self.center_z);
        data.put_double("damage_per_block", self.damage_per_block);
        data.put_double("safe_zone", self.buffer);
        data.put_int("warning_blocks", self.warning_blocks);
        data.put_int("warning_time", self.warning_time);
        data.put_double("size", self.size);
        data.put_long("lerp_time", self.lerp_time());
        data.put_double("lerp_target", self.lerp_target());
    }

    #[must_use]
    pub fn init_packet(&self) -> CInitializeWorldBorder {
        CInitializeWorldBorder::new(
            self.center_x,
            self.center_z,
            self.size,
            self.lerp_target(),
            self.lerp_time().into(),
            self.portal_teleport_boundary.into(),
            self.warning_blocks.into(),
            self.warning_time.into(),
        )
    }

    pub const fn set_center(&mut self, x: f64, z: f64) -> BorderUpdate {
        self.center_x = x;
        self.center_z = z;

        BorderUpdate::Center(CSetBorderCenter::new(self.center_x, self.center_z))
    }

    /// The current diameter.
    #[must_use]
    pub const fn size(&self) -> f64 {
        self.size
    }

    /// The diameter the border moves to, or its current one.
    #[must_use]
    pub const fn lerp_target(&self) -> f64 {
        match &self.movement {
            Some(movement) => movement.to,
            None => self.size,
        }
    }

    /// The ticks until the border arrives at [`Self::lerp_target`].
    #[must_use]
    pub const fn lerp_time(&self) -> i64 {
        match &self.movement {
            Some(movement) => movement.ticks_left,
            None => 0,
        }
    }

    const fn move_to(&mut self, size: f64, ticks: i64) {
        self.movement = Some(Movement {
            from: self.size,
            to: size,
            previous: self.size,
            ticks,
            ticks_left: ticks,
        });
    }

    /// Changes the diameter, over some `ticks` if there are any.
    pub fn set_diameter(&mut self, diameter: f64, ticks: Option<i64>) -> BorderUpdate {
        let ticks = ticks.filter(|ticks| *ticks > 0 && diameter != self.size);
        let Some(ticks) = ticks else {
            self.size = diameter;
            self.movement = None;
            return BorderUpdate::Size(CSetBorderSize::new(diameter));
        };
        self.move_to(diameter, ticks);
        BorderUpdate::LerpSize(CSetBorderLerpSize::new(self.size, diameter, ticks.into()))
    }

    /// Moves the border for one tick. The clients do the same on their own.
    pub fn tick(&mut self) {
        let Some(movement) = &mut self.movement else {
            return;
        };
        movement.ticks_left -= 1;
        if movement.ticks_left <= 0 {
            self.size = movement.to;
            self.movement = None;
            return;
        }
        let progress = (movement.ticks - movement.ticks_left) as f64 / movement.ticks as f64;
        movement.previous = self.size;
        self.size = (movement.to - movement.from).mul_add(progress, movement.from);
    }

    /// The edges `[west, north, east, south]`.
    fn edges(&self) -> [f64; 4] {
        // Vanilla `getMinX()` = `getMinX(0.0F)`: a moving border's size before the last tick.
        let size = self
            .movement
            .as_ref()
            .map_or(self.size, |movement| movement.previous);
        let half = size / 2.0;
        let limit = f64::from(self.portal_teleport_boundary);
        [
            self.center_x - half,
            self.center_z - half,
            self.center_x + half,
            self.center_z + half,
        ]
        .map(|edge| edge.max(-limit).min(limit))
    }

    pub fn set_warning_delay(&mut self, delay: i32) -> BorderUpdate {
        self.warning_time = delay;

        BorderUpdate::WarningDelay(CSetBorderWarningDelay::new(self.warning_time.into()))
    }

    pub fn set_warning_distance(&mut self, distance: i32) -> BorderUpdate {
        self.warning_blocks = distance;

        BorderUpdate::WarningDistance(CSetBorderWarningDistance::new(self.warning_blocks.into()))
    }

    pub const fn set_damage_buffer(&mut self, buffer: f64) {
        self.buffer = buffer;
    }

    pub const fn set_damage_per_block(&mut self, damage: f64) {
        self.damage_per_block = damage;
    }

    pub fn reset(&mut self) -> BorderUpdate {
        self.center_x = 0.0;
        self.center_z = 0.0;
        self.size = MAX_SIZE;
        self.movement = None;
        self.portal_teleport_boundary = 29_999_984;
        self.warning_blocks = 5;
        self.warning_time = 300;
        self.damage_per_block = 0.2;
        self.buffer = 5.0;

        BorderUpdate::Init(self.init_packet())
    }

    #[must_use]
    pub fn get_distance_to_border(&self, x: f64, z: f64) -> f64 {
        let [west, north, east, south] = self.edges();
        (x - west).min(east - x).min(z - north).min(south - z)
    }

    /// Pulls `x` and `z` just inside the border.
    #[must_use]
    pub fn clamp_to_bounds(&self, position: Vector3<f64>) -> Vector3<f64> {
        let (x, z) = self.clamp_to_bound(position.x, position.z);
        Vector3::new(x, position.y, z)
    }

    #[must_use]
    pub fn is_within_bounds(&self, x: f64, z: f64, margin: f64) -> bool {
        let [west, north, east, south] = self.edges();
        x >= west - margin && x < east + margin && z >= north - margin && z < south + margin
    }

    #[must_use]
    pub fn is_inside_close_to_border(&self, entity: &Entity, bounding_box: &BoundingBox) -> bool {
        self.is_inside_close_to_border_at(entity.pos.load(), bounding_box)
    }

    /// `isInsideCloseToBorder` for an entity standing at `pos`.
    #[must_use]
    pub fn is_inside_close_to_border_at(
        &self,
        pos: Vector3<f64>,
        bounding_box: &BoundingBox,
    ) -> bool {
        let size = (bounding_box.max.x - bounding_box.min.x)
            .abs()
            .max((bounding_box.max.z - bounding_box.min.z).abs())
            .max(1.0);
        self.get_distance_to_border(pos.x, pos.z) < size * 2.0
            && self.is_within_bounds(pos.x, pos.z, size)
    }

    /// Moonrise `CollisionUtil.isCollidingWithBorder`: `bounding_box` reaches more than 1e-7
    /// past the border rounded out to whole blocks.
    #[must_use]
    pub fn is_colliding_with_border(&self, bounding_box: &BoundingBox) -> bool {
        let [west, north, east, south] = self.edges();
        west.floor() - bounding_box.min.x > 1.0e-7
            || east.ceil() - bounding_box.max.x < -1.0e-7
            || north.floor() - bounding_box.min.z > 1.0e-7
            || south.ceil() - bounding_box.max.z < -1.0e-7
    }

    /// Moonrise `getCollisionsForBlocksOrWorldBorder`: the border shape joins the colliders of
    /// a box reaching past it, if the entity at `pos` is near it.
    #[must_use]
    pub fn collides_at(&self, pos: Vector3<f64>, bounding_box: &BoundingBox) -> bool {
        self.is_colliding_with_border(bounding_box)
            && self.is_inside_close_to_border_at(pos, bounding_box)
    }

    /// `WorldBorder.getCollisionShape` as boxes: everything outside the border rounded out to
    /// whole blocks, from far below to far above the world.
    #[must_use]
    pub fn collision_boxes(&self) -> [BoundingBox; 8] {
        // Far past any coordinate an entity can reach, finite so collision maths stays exact.
        const FAR: f64 = 1.0e9;
        let [west, north, east, south] = self.edges();
        let (west, north, east, south) = (west.floor(), north.floor(), east.ceil(), south.ceil());
        // The cells of the voxel shape around the border box: its grid lines stay faces of
        // their own, where collisions stop as in Moonrise `collideX`/`collideZ`.
        let xs = [(-FAR, west), (west, east), (east, FAR)];
        let zs = [(-FAR, north), (north, south), (south, FAR)];
        let mut cells = [BoundingBox::new(Vector3::default(), Vector3::default()); 8];
        let mut i = 0;
        for (xi, &(min_x, max_x)) in xs.iter().enumerate() {
            for (zi, &(min_z, max_z)) in zs.iter().enumerate() {
                if xi == 1 && zi == 1 {
                    continue;
                }
                cells[i] = BoundingBox::new(
                    Vector3::new(min_x, -FAR, min_z),
                    Vector3::new(max_x, FAR, max_z),
                );
                i += 1;
            }
        }
        cells
    }

    #[must_use]
    pub fn collision_shape_contains(&self, bounding_box: &BoundingBox) -> bool {
        let [west, north, east, south] = self.edges();
        bounding_box.min.x >= west.floor()
            && bounding_box.max.x <= east.ceil()
            && bounding_box.min.z >= north.floor()
            && bounding_box.max.z <= south.ceil()
    }

    #[must_use]
    pub fn contains(&self, x: f64, z: f64) -> bool {
        self.is_within_bounds(x, z, 0.0)
    }

    /// Vanilla `WorldBorder.isWithinBounds(AABB)`: checks half-open `[min, max)` border bounds.
    #[must_use]
    pub fn is_within_bounds_aabb(&self, bounding_box: &BoundingBox) -> bool {
        let inset = f64::from(1.0e-5f32);
        self.is_within_bounds(bounding_box.min.x, bounding_box.min.z, 0.0)
            && self.is_within_bounds(bounding_box.max.x - inset, bounding_box.max.z - inset, 0.0)
    }

    #[must_use]
    pub fn contains_block(&self, x: i32, z: i32) -> bool {
        self.contains(f64::from(x), f64::from(z))
            && self.contains(f64::from(x + 1), f64::from(z + 1))
    }

    #[must_use]
    pub fn clamp_block(&self, x: i32, z: i32) -> (i32, i32) {
        let [west, north, east, south] = self.edges();
        // Vanilla `WorldBorder.clampToBounds`: the block that holds the clamped coordinate. The
        // upper bound may lie below the lower one, so this is not `f64::clamp`.
        let clamp = |value: i32, min: f64, max: f64| {
            f64::from(value)
                .min(max - f64::from(1.0e-5f32))
                .max(min)
                .floor() as i32
        };
        (clamp(x, west, east), clamp(z, north, south))
    }

    /// Clamps a position into the border on the horizontal axes.
    #[must_use]
    pub fn clamp_to_bound(&self, x: f64, z: f64) -> (f64, f64) {
        // Unlike `f64::clamp`, an inverted range does not panic.
        let clamp = |value: f64, min: f64, max: f64| if value < min { min } else { value.min(max) };
        let [west, north, east, south] = self.edges();
        let margin = f64::from(1.0E-5f32);
        (
            clamp(x, west, east - margin),
            clamp(z, north, south - margin),
        )
    }
}

#[cfg(test)]
mod tests {
    use pumpkin_util::math::boundingbox::BoundingBox;
    use pumpkin_util::math::vector3::Vector3;
    use pumpkin_util::world_seed::Seed;

    use super::{LevelData, NbtCompound, Worldborder};

    /// Vanilla `MovingBorderExtent`: `getMinX()` is `getMinX(0.0F)`, the size before the last
    /// tick, so collisions lag one tick behind the moving size.
    #[test]
    fn a_moving_border_collides_where_it_was_a_tick_ago() {
        let mut border = Worldborder::new(0.0, 0.0, 100.0, 5, 300);
        let _ = border.set_diameter(10.0, Some(4));
        border.tick();
        assert!((border.size() - 77.5).abs() < 1e-9);
        // Inside the old 100, outside the new 77.5.
        let near = BoundingBox::new(Vector3::new(44.0, 0.0, 0.0), Vector3::new(45.0, 1.0, 1.0));
        assert!(!border.is_colliding_with_border(&near));
        border.tick();
        assert!(border.is_colliding_with_border(&near));
        border.tick();
        border.tick();
        // Arrived: one size again.
        assert!((border.size() - 10.0).abs() < 1e-9);
        let past = BoundingBox::new(Vector3::new(4.5, 0.0, 0.0), Vector3::new(5.5, 1.0, 1.0));
        assert!(border.is_colliding_with_border(&past));
    }

    /// The border shape is a voxel shape: in the column west of the border its north and south
    /// lines are faces too.
    #[test]
    fn the_border_cells_keep_the_grid_lines() {
        let border = Worldborder::new(0.0, 0.0, 10.0, 5, 300);
        let cells = border.collision_boxes();
        assert_eq!(cells.len(), 8);
        assert!(
            cells
                .iter()
                .any(|cell| cell.max.x == -5.0 && cell.max.z == 5.0)
        );
        assert!(
            cells
                .iter()
                .any(|cell| cell.max.x == -5.0 && cell.min.z == 5.0)
        );
        // Nothing inside the border.
        let inside = BoundingBox::new(Vector3::new(-4.9, 0.0, -4.9), Vector3::new(4.9, 1.0, 4.9));
        assert!(!cells.iter().any(|cell| cell.intersects(&inside)));
    }

    /// Vanilla `LevelDatToSavedDataFileFix` gives every dimension the border of an old
    /// `level.dat`, with the center scaled. The warning time is in ticks since then.
    #[test]
    fn a_border_comes_from_level_dat_until_it_has_its_own_file() {
        let level_info = LevelData {
            border_center_x: 80.0,
            border_center_z: -16.0,
            border_size: 1000.0,
            border_warning_time: 15.0,
            ..LevelData::default(Seed(0))
        };
        let mut border = Worldborder::from_level_info(&level_info, 8.0);
        assert_eq!((border.center_x, border.center_z), (10.0, -2.0));
        assert_eq!(border.size(), 1000.0);
        assert_eq!(border.warning_time, 300);

        let mut saved = NbtCompound::new();
        saved.put_double("size", 64.0);
        saved.put_double("center_x", f64::NAN);
        border.read_nbt(&saved);
        assert_eq!((border.size(), border.center_x), (64.0, 10.0));
    }

    fn centered_border(diameter: f64) -> Worldborder {
        Worldborder::new(0.0, 0.0, diameter, 5, 300)
    }

    #[test]
    fn a_border_moves_tick_by_tick_and_continues_after_a_restart() {
        let mut border = centered_border(100.0);
        let _ = border.set_diameter(60.0, Some(4));
        assert_eq!((border.size(), border.lerp_target()), (100.0, 60.0));
        border.tick();
        assert_eq!((border.size(), border.lerp_time()), (90.0, 3));
        // Vanilla `isWithinBounds` uses `getMinX()`: the size before this tick, 100.
        assert!(border.contains(49.0, 0.0) && !border.contains(51.0, 0.0));

        let mut saved = NbtCompound::new();
        border.write_nbt(&mut saved);
        let mut loaded = centered_border(1.0);
        loaded.read_nbt(&saved);
        loaded.tick();
        assert_eq!(loaded.size(), 80.0);
        loaded.tick();
        loaded.tick();
        assert_eq!((loaded.size(), loaded.lerp_time()), (60.0, 0));
        loaded.tick();
        assert_eq!(loaded.size(), 60.0);
    }

    /// `find_safe_location` only falls through to the `clamp_block` fallback
    /// because a zero-width border rejects every candidate it scans: `contains`
    /// reduces to `x >= center && x < center`, which no coordinate satisfies.
    #[test]
    fn a_zero_width_border_contains_no_block() {
        let border = centered_border(0.0);

        assert!(!border.contains_block(0, 0));
        assert!(
            (-32..=32).all(|x| (-32..=32).all(|z| !border.contains_block(x, z))),
            "a zero-width border should contain no block in the portal search area"
        );
    }

    /// `/worldborder set 0` is accepted, because the command's consumer is
    /// `BoundedNumArgumentConsumer::new().min(0.0)` and that bound is inclusive.
    #[test]
    fn clamp_block_handles_a_zero_width_border() {
        let border = centered_border(0.0);

        assert_eq!(border.clamp_block(0, 0), (0, 0));
        assert_eq!(border.clamp_block(100, -100), (0, 0));
    }

    /// A centre off the block grid puts both edges inside the same block, so the
    /// border spans no block boundary even though its diameter is not zero.
    #[test]
    fn clamp_block_handles_a_border_narrower_than_one_block() {
        let border = Worldborder::new(0.5, 0.5, 0.5, 5, 300);

        assert_eq!(border.clamp_block(100, -100), (0, 0));
    }

    /// Both edges of an axis lie in different blocks here, but no whole block fits.
    #[test]
    fn clamp_block_keeps_the_centre_of_a_narrow_border_across_a_block_edge() {
        let border = Worldborder::new(0.1, 0.1, 0.5, 5, 300);

        assert_eq!(border.clamp_block(0, 0), (0, 0));
        assert_eq!(border.clamp_block(100, -100), (0, -1));
    }

    #[test]
    fn clamp_block_still_clamps_a_normal_border() {
        let border = centered_border(10.0);

        assert_eq!(border.clamp_block(100, 100), (4, 4));
        assert_eq!(border.clamp_block(-100, -100), (-5, -5));
        assert_eq!(border.clamp_block(2, -3), (2, -3));
    }

    #[test]
    fn is_within_bounds_aabb_checks_unrounded_border_edges() {
        let border = centered_border(3.0); // [-1.5, 1.5)
        let inside = BoundingBox::new(Vector3::new(-1.5, 0.0, -1.5), Vector3::new(1.5, 2.0, 1.5));
        let crossing_max =
            BoundingBox::new(Vector3::new(1.0, 0.0, 0.0), Vector3::new(1.51, 2.0, 1.0));
        let outside_min =
            BoundingBox::new(Vector3::new(-1.51, 0.0, 0.0), Vector3::new(0.0, 2.0, 1.0));

        assert!(border.is_within_bounds_aabb(&inside));
        assert!(!border.is_within_bounds_aabb(&crossing_max));
        assert!(!border.is_within_bounds_aabb(&outside_min));
    }
}
