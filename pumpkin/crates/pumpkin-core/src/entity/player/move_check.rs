//! The movement checks of Paper's `ServerGamePacketListenerImpl`.
//!
//! `handleMovePlayer` and `handleMoveVehicle`: "moved too quickly", "moved wrongly" and moving
//! into new collisions. This module keeps the per-connection state and the arithmetic; the moves themselves are
//! checked in `client_move.rs` and `net/java/play/move_vehicle.rs`.

use pumpkin_util::math::{boundingbox::BoundingBox, vector3::Vector3, wrap_degrees};

use crate::world::border::Worldborder;

/// Spigot `settings.moved-too-quickly-multiplier` (default 10.0).
pub const MOVED_TOO_QUICKLY_MULTIPLIER: f64 = 10.0;
/// Spigot `settings.moved-wrongly-threshold` (default 0.0625).
pub const MOVED_WRONGLY_THRESHOLD: f64 = 0.0625;
/// `metersPerTick` of a player that is not fall flying.
pub const PLAYER_METERS_PER_TICK: f64 = 100.0;
/// `metersPerTick` of a fall flying player.
pub const FALL_FLYING_METERS_PER_TICK: f64 = 300.0;
/// The fixed `Math.max(100.0, ...)` of a vehicle.
pub const VEHICLE_METERS_PER_TICK: f64 = 100.0;

/// The movement check fields of one Java connection.
#[derive(Clone, Copy, Debug)]
pub struct MoveCheck {
    /// `tickCount` of the connection.
    pub tick_count: i32,
    pub first_good: Vector3<f64>,
    pub last_good: Vector3<f64>,
    pub vehicle_first_good: Vector3<f64>,
    pub vehicle_last_good: Vector3<f64>,
    received_move_packet_count: i32,
    known_move_packet_count: i32,
    allowed_player_ticks: i32,
    last_tick: i32,
    /// Paper `lastPosX/Y/Z`: where plugins last saw the player (`PlayerMoveEvent`,
    /// `PlayerJumpEvent` `from`).
    last_pos: Vector3<f64>,
    /// Paper `lastYRot`, `lastXRot`.
    last_rotation: (f32, f32),
    /// Paper `hasMoved`.
    has_moved: bool,
}

/// Paper's `PlayerMoveEvent` threshold: more than 1/16 of a block.
const REPORTED_MOVE_SQ: f64 = 0.003_906_25;
/// Paper's `PlayerMoveEvent` threshold for turning, in degrees (yaw + pitch).
const REPORTED_TURN: f32 = 10.0;

impl MoveCheck {
    /// Paper's field initialisers: `allowedPlayerTicks = 1`, `lastTick = MinecraftServer.currentTick`.
    #[must_use]
    pub const fn new(server_tick: i32) -> Self {
        Self {
            tick_count: 0,
            first_good: Vector3::new(0.0, 0.0, 0.0),
            last_good: Vector3::new(0.0, 0.0, 0.0),
            vehicle_first_good: Vector3::new(0.0, 0.0, 0.0),
            vehicle_last_good: Vector3::new(0.0, 0.0, 0.0),
            received_move_packet_count: 0,
            known_move_packet_count: 0,
            allowed_player_ticks: 1,
            last_tick: server_tick,
            last_pos: Vector3::new(f64::MAX, f64::MAX, f64::MAX),
            last_rotation: (f32::MAX, f32::MAX),
            has_moved: false,
        }
    }

    /// Paper `internalTeleport`: plugins next see the player where it was sent.
    pub const fn teleported(&mut self, position: Vector3<f64>, yaw: f32, pitch: f32) {
        self.last_pos = position;
        self.last_rotation = (yaw, pitch);
    }

    /// Paper's `lastPos` and `lastRot`: the `from` of `PlayerJumpEvent`.
    #[must_use]
    pub const fn reported(&self) -> (Vector3<f64>, f32, f32) {
        (self.last_pos, self.last_rotation.0, self.last_rotation.1)
    }

    /// Paper's accepted move from `start` to `target`: the first one sets `lastPos` to the
    /// start, and one going more than 1/16 block or turning more than 10 degrees moves it to the
    /// target, unless the player is immobile.
    pub fn accepted_move(
        &mut self,
        start: (Vector3<f64>, f32, f32),
        target: (Vector3<f64>, f32, f32),
        immobile: bool,
    ) {
        if !self.has_moved {
            self.teleported(start.0, start.1, start.2);
            self.has_moved = true;
        }
        let (position, yaw, pitch) = target;
        let delta = (self.last_pos.x - position.x).powi(2)
            + (self.last_pos.y - position.y).powi(2)
            + (self.last_pos.z - position.z).powi(2);
        let turn =
            wrap_degrees(self.last_rotation.0 - yaw).abs() + (self.last_rotation.1 - pitch).abs();
        if (delta > REPORTED_MOVE_SQ || turn > REPORTED_TURN) && !immobile {
            self.teleported(position, yaw, pitch);
        }
    }

    /// `resetPosition`.
    pub const fn reset_position(&mut self, position: Vector3<f64>) {
        self.first_good = position;
        self.last_good = position;
    }

    /// The end of `tickPlayer`: the position of this tick is the good one, the move packets so
    /// far are known, and the vehicle the player drives starts from where it is.
    pub const fn end_tick(&mut self, position: Vector3<f64>, driven_vehicle: Option<Vector3<f64>>) {
        self.reset_position(position);
        self.tick_count = self.tick_count.wrapping_add(1);
        self.known_move_packet_count = self.received_move_packet_count;
        if let Some(vehicle) = driven_vehicle {
            self.vehicle_first_good = vehicle;
            self.vehicle_last_good = vehicle;
        }
    }

    /// `updateAwaitingTeleport` while a teleport is awaited.
    pub const fn awaiting_teleport(&mut self) {
        self.allowed_player_ticks = 20;
    }

    /// The `movedDist` of a move to `target`: the largest of the distances to the first good
    /// position, the current one and the last good one (the last two minus one block squared).
    #[must_use]
    pub fn moved_distance_sq(
        target: Vector3<f64>,
        first_good: Vector3<f64>,
        current: Vector3<f64>,
        last_good: Vector3<f64>,
    ) -> f64 {
        let first = (target - first_good).length_squared();
        let current = (target - current).length_squared() - 1.0;
        let last = (target - last_good).length_squared() - 1.0;
        first.max(current).max(last)
    }

    /// Paper's move packet counting: how many move packets the check allows for this one.
    /// `now_ticks` is `System.currentTimeMillis() / 50`.
    fn count_move_packet(&mut self, now_ticks: i64) -> i32 {
        self.received_move_packet_count = self.received_move_packet_count.wrapping_add(1);
        let mut delta_packets = self
            .received_move_packet_count
            .wrapping_sub(self.known_move_packet_count);
        self.update_allowed_ticks(now_ticks);
        if delta_packets > self.allowed_player_ticks.max(5) {
            delta_packets = 1;
        }
        delta_packets
    }

    /// `allowedPlayerTicks = (int) (allowedPlayerTicks + (millis / 50 - lastTick))`, at least 1.
    /// The `(int)` cast truncates like Java's.
    #[expect(
        clippy::cast_possible_truncation,
        reason = "Paper casts the long sum to int"
    )]
    const fn update_allowed_ticks(&mut self, now_ticks: i64) {
        let sum = self.allowed_player_ticks as i64 + (now_ticks - self.last_tick as i64);
        self.allowed_player_ticks = sum as i32;
        if self.allowed_player_ticks < 1 {
            self.allowed_player_ticks = 1;
        }
        self.last_tick = now_ticks as i32;
    }

    /// The "moved too quickly" check of `handlePlayerPositionChange`, with its packet counting.
    /// `runs_normally` is `tickRateManager().runsNormally()` (no counting otherwise), `check` is
    /// `shouldCheckPlayerMovement`. `speed` is the flying or walking speed as Paper scales it.
    #[expect(clippy::too_many_arguments, reason = "the inputs of Paper's check")]
    pub fn player_moved_too_quickly(
        &mut self,
        moved_dist: f64,
        expected_dist: f64,
        turned_or_moved: bool,
        speed: f64,
        meters_per_tick: f64,
        runs_normally: bool,
        check: bool,
        now_ticks: i64,
    ) -> bool {
        if !runs_normally {
            return false;
        }
        let delta_packets = self.count_move_packet(now_ticks);
        if turned_or_moved {
            self.allowed_player_ticks -= 1;
        } else {
            self.allowed_player_ticks = 20;
        }
        check
            && Self::too_quick(
                moved_dist,
                expected_dist,
                meters_per_tick,
                delta_packets,
                speed,
            )
    }

    /// The "moved too quickly" check of `handleMoveVehicle`. `speed` is already doubled.
    pub fn vehicle_moved_too_quickly(
        &mut self,
        moved_dist: f64,
        expected_dist: f64,
        speed: f64,
        now_ticks: i64,
    ) -> bool {
        let delta_packets = self.count_move_packet(now_ticks);
        if moved_dist > 0.0 {
            self.allowed_player_ticks -= 1;
        } else {
            self.allowed_player_ticks = 20;
        }
        Self::too_quick(
            moved_dist,
            expected_dist,
            VEHICLE_METERS_PER_TICK,
            delta_packets,
            speed,
        )
    }

    fn too_quick(
        moved_dist: f64,
        expected_dist: f64,
        meters_per_tick: f64,
        delta_packets: i32,
        speed: f64,
    ) -> bool {
        let allowed = MOVED_TOO_QUICKLY_MULTIPLIER * f64::from(delta_packets) * speed;
        moved_dist - expected_dist > meters_per_tick.max(allowed * allowed)
    }
}

/// "moved wrongly": the horizontal distance (squared) left to the requested position.
///
/// It is measured after the server repeated the move. Vertical distance never counts: vanilla's `yDist > -0.5 || yDist < 0.5`
/// is always true and zeroes it.
#[must_use]
pub fn moved_wrongly_distance_sq(target: Vector3<f64>, reached: Vector3<f64>) -> f64 {
    let x = target.x - reached.x;
    let z = target.z - reached.z;
    x * x + z * z
}

/// Moonrise `CollisionUtil.voxelShapeIntersect`: overlapping by more than 1e-7 on every axis.
#[must_use]
pub fn intersects_strictly(a: &BoundingBox, b: &BoundingBox) -> bool {
    const EPSILON: f64 = 1.0E-7;
    a.min.x - b.max.x < -EPSILON
        && a.max.x - b.min.x > EPSILON
        && a.min.y - b.max.y < -EPSILON
        && a.max.y - b.min.y > EPSILON
        && a.min.z - b.max.z < -EPSILON
        && a.max.z - b.min.z > EPSILON
}

/// A whole block: one box of exactly one block at block coordinates.
fn is_full_block(part: &BoundingBox) -> bool {
    let unit = |min: f64, max: f64| min.fract() == 0.0 && (max - min - 1.0).abs() == 0.0;
    unit(part.min.x, part.max.x) && unit(part.min.y, part.max.y) && unit(part.min.z, part.max.z)
}

/// `hasNewCollision` over shapes: each entry is the boxes of one block (or one entity). A shape
/// that the new box overlaps but the old box does not is a new collision.
#[must_use]
pub fn has_new_collision<'a>(
    shapes: impl IntoIterator<Item = &'a [BoundingBox]>,
    old_box: &BoundingBox,
    new_box: &BoundingBox,
) -> bool {
    shapes.into_iter().any(|shape| {
        let touches_new = match shape {
            // Moonrise keeps a full block that plainly overlaps the new box.
            [part] if is_full_block(part) => part.intersects(new_box),
            _ => shape.iter().any(|part| intersects_strictly(part, new_box)),
        };
        touches_new && !shape.iter().any(|part| intersects_strictly(part, old_box))
    })
}

/// The world border part of Moonrise `hasNewCollision`.
///
/// The border shape is a collider of the new box (`getCollisionsForBlocksOrWorldBorder`, the
/// entity standing at `position`), and the old box was not already past it
/// (`voxelShapeIntersectNoEmpty`).
#[must_use]
pub fn border_is_new(
    border: &Worldborder,
    position: Vector3<f64>,
    old_box: &BoundingBox,
    new_box: &BoundingBox,
) -> bool {
    border.collides_at(position, new_box) && !border.is_colliding_with_border(old_box)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(x: f64, y: f64, z: f64) -> Vector3<f64> {
        Vector3::new(x, y, z)
    }

    fn walk(check: &mut MoveCheck, moved_dist: f64, now: i64) -> bool {
        check.player_moved_too_quickly(
            moved_dist,
            0.0,
            true,
            1.0,
            PLAYER_METERS_PER_TICK,
            true,
            true,
            now,
        )
    }

    /// Walking speed 0.1 * 10, multiplier 10: one packet may move 10 blocks (100 squared).
    #[test]
    fn a_player_may_move_ten_blocks_per_packet() {
        let mut check = MoveCheck::new(0);
        let now = 1_000;
        check.end_tick(v(0.0, 0.0, 0.0), None);
        assert!(!walk(&mut check, 100.0, now));
        let mut check = MoveCheck::new(0);
        assert!(walk(&mut check, 100.0001, now));
    }

    /// More packets since the last tick allow more distance: (10 * n)^2.
    #[test]
    fn packets_since_the_last_tick_add_up() {
        let mut check = MoveCheck::new(0);
        let now = 1_000;
        assert!(!walk(&mut check, 1.0, now));
        // The second packet in the same tick may move 20 blocks.
        assert!(!walk(&mut check, 400.0, now));
        assert!(walk(&mut check, 900.1, now));
        // A tick: the count starts again.
        check.end_tick(v(0.0, 0.0, 0.0), None);
        assert!(walk(&mut check, 100.1, now));
    }

    /// Paper: more packets than `max(allowedPlayerTicks, 5)` count as one.
    #[test]
    fn too_many_packets_count_as_one() {
        let mut check = MoveCheck::new(0);
        let now = 0;
        // last_tick = now: no extra allowed ticks; allowed drops to 1 with every move.
        for _ in 0..5 {
            assert!(!walk(&mut check, 1.0, now));
        }
        // The sixth packet in one tick: 6 > max(1, 5) -> counts as 1 -> 100 squared again.
        assert!(walk(&mut check, 100.1, now));
    }

    /// The fall flying threshold is 300, the expected (server velocity) distance is subtracted.
    #[test]
    fn fall_flying_and_expected_distance() {
        let mut check = MoveCheck::new(0);
        assert!(!check.player_moved_too_quickly(
            300.0,
            0.0,
            true,
            1.0,
            FALL_FLYING_METERS_PER_TICK,
            true,
            true,
            5
        ));
        let mut check = MoveCheck::new(0);
        assert!(check.player_moved_too_quickly(
            300.1,
            0.0,
            true,
            1.0,
            FALL_FLYING_METERS_PER_TICK,
            true,
            true,
            5
        ));
        assert!(!check.player_moved_too_quickly(
            400.0,
            200.0,
            true,
            1.0,
            PLAYER_METERS_PER_TICK,
            true,
            true,
            5
        ));
    }

    /// Off (game rule) or a frozen tick rate: never too quick.
    #[test]
    fn disabled_checks_pass() {
        let mut check = MoveCheck::new(0);
        assert!(!check.player_moved_too_quickly(
            1.0e9,
            0.0,
            true,
            1.0,
            PLAYER_METERS_PER_TICK,
            true,
            false,
            5
        ));
        assert!(!check.player_moved_too_quickly(
            1.0e9,
            0.0,
            true,
            1.0,
            PLAYER_METERS_PER_TICK,
            false,
            true,
            5
        ));
    }

    /// A vehicle: 100 squared, speed already doubled by the caller.
    #[test]
    fn vehicle_threshold() {
        let mut check = MoveCheck::new(0);
        assert!(!check.vehicle_moved_too_quickly(100.0, 0.0, 2.0, 5));
        let mut check = MoveCheck::new(0);
        // speed 2: 20 blocks per packet (400).
        assert!(!check.vehicle_moved_too_quickly(400.0, 0.0, 2.0, 5));
        let mut check = MoveCheck::new(0);
        assert!(check.vehicle_moved_too_quickly(400.1, 0.0, 2.0, 5));
    }

    #[test]
    fn moved_distance_takes_the_largest() {
        let target = v(10.0, 0.0, 0.0);
        // first good 10 away (100), current 3 away (9 - 1), last good 12 away (144 - 1).
        let d = MoveCheck::moved_distance_sq(
            target,
            v(0.0, 0.0, 0.0),
            v(7.0, 0.0, 0.0),
            v(-2.0, 0.0, 0.0),
        );
        assert!((d - 143.0).abs() < 1e-9);
    }

    #[test]
    fn moved_wrongly_ignores_height() {
        assert!(
            (moved_wrongly_distance_sq(v(1.0, 5.0, 0.0), v(0.0, 0.0, 0.0)) - 1.0).abs() < 1e-12
        );
        assert!(
            moved_wrongly_distance_sq(v(0.25, 3.0, 0.0), v(0.0, 0.0, 0.0))
                <= MOVED_WRONGLY_THRESHOLD
        );
    }

    #[test]
    fn touching_is_not_a_new_collision() {
        let floor = [BoundingBox::new(v(0.0, 0.0, 0.0), v(1.0, 1.0, 1.0))];
        let old_box = BoundingBox::new(v(0.2, 1.0, 0.2), v(0.8, 2.8, 0.8));
        // Walking on the floor: both boxes touch it, neither overlaps it.
        let new_box = old_box.shift(v(0.1, 0.0, 0.0));
        assert!(!has_new_collision([&floor[..]], &old_box, &new_box));
        // Sinking 0.1 into it is new.
        let sunk = old_box.shift(v(0.0, -0.1, 0.0));
        assert!(has_new_collision([&floor[..]], &old_box, &sunk));
        // Already inside before: not new.
        assert!(!has_new_collision(
            [&floor[..]],
            &sunk,
            &sunk.shift(v(0.05, 0.0, 0.0))
        ));
    }

    #[test]
    fn a_shape_counts_as_one() {
        // A stair: the old box overlaps the lower part only, the new box both parts.
        let stair = [
            BoundingBox::new(v(0.0, 0.0, 0.0), v(1.0, 0.5, 1.0)),
            BoundingBox::new(v(0.0, 0.5, 0.5), v(1.0, 1.0, 1.0)),
        ];
        let old_box = BoundingBox::new(v(0.2, 0.4, 0.0), v(0.8, 2.2, 0.4));
        let new_box = old_box.shift(v(0.0, 0.0, 0.3));
        assert!(!has_new_collision([&stair[..]], &old_box, &new_box));
    }
    #[test]
    fn plugins_see_moves_past_the_paper_thresholds() {
        let mut check = MoveCheck::new(0);
        let start = (v(0.0, 64.0, 0.0), 0.0, 0.0);
        // The first move starts from where the player was.
        check.accepted_move(start, (v(0.05, 64.0, 0.0), 0.0, 0.0), false);
        assert_eq!(check.reported(), start);
        // 1/16 block is not more than 1/16.
        check.accepted_move(start, (v(0.0625, 64.0, 0.0), 0.0, 0.0), false);
        assert_eq!(check.reported(), start);
        check.accepted_move(start, (v(0.07, 64.0, 0.0), 0.0, 0.0), false);
        assert_eq!(check.reported(), (v(0.07, 64.0, 0.0), 0.0, 0.0));
        // Turning: 10 degrees is not enough, yaw wraps.
        let here = v(0.07, 64.0, 0.0);
        check.accepted_move(start, (here, 6.0, 4.0), false);
        assert_eq!(check.reported(), (here, 0.0, 0.0));
        check.accepted_move(start, (here, 355.0, 6.0), false);
        assert_eq!(check.reported(), (here, 355.0, 6.0));
        // An immobile player keeps it, a teleport sets it.
        check.accepted_move(start, (v(5.0, 64.0, 0.0), 0.0, 0.0), true);
        assert_eq!(check.reported(), (here, 355.0, 6.0));
        check.teleported(v(9.0, 70.0, 9.0), 1.0, 2.0);
        assert_eq!(check.reported(), (v(9.0, 70.0, 9.0), 1.0, 2.0));
    }

    #[test]
    fn the_border_is_new_only_when_the_old_box_was_inside() {
        let mut border = Worldborder::new(0.0, 0.0, 10.0, 5, 300);
        let _ = border.set_center(0.0, 0.0);
        let inside = BoundingBox::new(v(4.0, 64.0, 0.0), v(4.6, 65.8, 0.6));
        let past = BoundingBox::new(v(4.5, 64.0, 0.0), v(5.1, 65.8, 0.6));
        let touching = BoundingBox::new(v(4.4, 64.0, 0.0), v(5.0, 65.8, 0.6));
        let at = v(4.8, 64.0, 0.3);
        assert!(border_is_new(&border, at, &inside, &past));
        // Touching the border is not past it.
        assert!(!border_is_new(&border, at, &inside, &touching));
        // Already past it: moving on is fine.
        let further = BoundingBox::new(v(4.6, 64.0, 0.0), v(5.2, 65.8, 0.6));
        assert!(!border_is_new(&border, at, &past, &further));
        // Far from the border (isInsideCloseToBorder), it does not collide.
        assert!(!border_is_new(&border, v(0.0, 64.0, 0.0), &inside, &past));
        // A border of 9.5 rounds out to whole blocks: 5 as well.
        let _ = border.set_diameter(9.5, None);
        assert!(!border_is_new(&border, at, &inside, &touching));
        assert!(border_is_new(&border, at, &inside, &past));
    }
}

/// The checks on a Java player of a test server, as `handleMovePlayer` and `handleMoveVehicle`
/// run them.
#[cfg(test)]
mod server_tests {
    use std::sync::Arc;

    use pumpkin_data::game_rules::{GameRule, GameRuleValue};
    use pumpkin_data::{Block, dimension::Dimension, entity::EntityType};
    use pumpkin_protocol::java::server::play::SMoveVehicle;
    use pumpkin_util::{
        GameMode,
        math::{position::BlockPos, vector2::Vector2, vector3::Vector3},
    };
    use pumpkin_world::world::BlockFlags;

    use crate::entity::{
        Entity, EntityBase,
        player::{ClientMove, Player, client_move::ClientMoveOutcome},
        vehicle::boat::BoatEntity,
    };
    use crate::plugin::player::player_jump::PlayerJumpEvent;
    use crate::plugin::{BoxFuture, EventRwHandler, Payload, api::events::EventPriority};
    use crate::{server::Server, world::World};

    struct Listener<F>(F);

    impl<E: Payload, F: Fn(&mut E) + Send + Sync> EventRwHandler<E> for Listener<F> {
        fn handle<'a>(&'a self, _server: &'a Arc<Server>, event: &'a mut E) -> BoxFuture<'a, ()> {
            Box::pin(async move { (self.0)(event) })
        }
    }

    struct Setup {
        _folder: tempfile::TempDir,
        server: Arc<Server>,
        world: Arc<World>,
        player: Arc<Player>,
        _peer: tokio::io::DuplexStream,
    }

    const START: Vector3<f64> = Vector3::new(0.5, 64.0, 0.5);

    async fn setup() -> Setup {
        let folder = tempfile::tempdir().expect("temp dir");
        let server = crate::entity::ai::test_support::server(&folder)
            .await
            .expect("server");
        let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
        for cx in -1..=1 {
            for cz in -1..=1 {
                world.level.loaded_chunks.insert(
                    Vector2::new(cx, cz),
                    pumpkin_world::chunk::ChunkData::empty_sync(cx, cz),
                );
            }
        }
        let (player, peer) =
            crate::entity::ai::test_support::java_sound_recipient(&server, &world, "MoveTest")
                .expect("player");
        player.get_entity().set_pos(START);
        player.set_client_loaded(true);
        *player.awaiting_teleport.lock().unwrap() = None;
        Setup {
            _folder: folder,
            server,
            world,
            player,
            _peer: peer,
        }
    }

    fn walk(setup: &Setup, to: Vector3<f64>) -> ClientMoveOutcome {
        setup.player.apply_client_move(
            &setup.server,
            ClientMove {
                position: Some(to),
                yaw: None,
                pitch: None,
                head_yaw: None,
                on_ground: false,
                horizontal_collision: false,
            },
        )
    }

    fn walk_on_ground(setup: &Setup, to: Vector3<f64>, on_ground: bool) -> ClientMoveOutcome {
        setup.player.apply_client_move(
            &setup.server,
            ClientMove {
                position: Some(to),
                yaw: None,
                pitch: None,
                head_yaw: None,
                on_ground,
                horizontal_collision: false,
            },
        )
    }

    /// The client confirms the snap back, as it would.
    fn confirm(setup: &Setup) -> Vector3<f64> {
        let (_, position) = setup
            .player
            .awaiting_teleport
            .lock()
            .unwrap()
            .take()
            .expect("a snap back");
        setup.player.lock_move_check().last_good = position;
        position
    }

    fn tick(setup: &Setup) {
        let pos = setup.player.get_entity().pos.load();
        setup.player.lock_move_check().end_tick(pos, None);
    }

    fn tick_vehicle(setup: &Setup, vehicle: &Arc<dyn EntityBase>) {
        let pos = setup.player.get_entity().pos.load();
        let vehicle_pos = vehicle.get_entity().pos.load();
        setup
            .player
            .lock_move_check()
            .end_tick(pos, Some(vehicle_pos));
    }

    fn stone(world: &Arc<World>, x: i32, y: i32, z: i32) {
        world.set_block_state(
            &BlockPos::new(x, y, z),
            Block::STONE.default_state.id,
            BlockFlags::NOTIFY_LISTENERS | BlockFlags::SKIP_BLOCK_ADDED_CALLBACK,
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_far_move_is_sent_back() {
        let setup = setup().await;
        assert_eq!(
            walk(&setup, START.add_raw(30.0, 0.0, 0.0)),
            ClientMoveOutcome::Rejected
        );
        assert_eq!(setup.player.get_entity().pos.load(), START);
        assert_eq!(confirm(&setup), START);
        // A normal step is fine.
        assert_eq!(
            walk(&setup, START.add_raw(0.3, 0.0, 0.0)),
            ClientMoveOutcome::Applied
        );
        assert_eq!(
            setup.player.get_entity().pos.load(),
            START.add_raw(0.3, 0.0, 0.0)
        );
    }

    /// Two packets in one tick may move (10 * 2)^2 from the first good position, the next tick
    /// starts again from one packet.
    #[tokio::test(flavor = "multi_thread")]
    async fn packets_of_one_tick_share_the_distance() {
        let setup = setup().await;
        assert_eq!(
            walk(&setup, START.add_raw(0.3, 0.0, 0.0)),
            ClientMoveOutcome::Applied
        );
        assert_eq!(
            walk(&setup, START.add_raw(15.0, 0.0, 0.0)),
            ClientMoveOutcome::Applied
        );
        tick(&setup);
        let here = setup.player.get_entity().pos.load();
        assert_eq!(
            walk(&setup, here.add_raw(15.0, 0.0, 0.0)),
            ClientMoveOutcome::Rejected
        );
    }

    /// A server teleport (ender pearl, `/tp`) between two ticks resets the good positions, like
    /// vanilla `teleportTo` -> `resetPosition`: the next step from the target is fine.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_server_teleport_resets_the_good_positions() {
        let setup = setup().await;
        tick(&setup);
        let target = START.add_raw(30.0, 0.0, 0.0);
        setup.player.request_teleport(target, 0.0, 0.0);
        assert_eq!(confirm(&setup), target);
        assert_eq!(
            walk(&setup, target.add_raw(0.3, 0.0, 0.0)),
            ClientMoveOutcome::Applied
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_game_rule_turns_the_check_off() {
        let setup = setup().await;
        assert!(
            setup
                .world
                .set_game_rule(&GameRule::PlayerMovementCheck, GameRuleValue::Bool(false))
        );
        assert_eq!(
            walk(&setup, START.add_raw(30.0, 0.0, 0.0)),
            ClientMoveOutcome::Applied
        );
    }

    /// Fall flying: 300 instead of 100, and its own game rule.
    #[tokio::test(flavor = "multi_thread")]
    async fn fall_flying_has_its_own_threshold() {
        let setup = setup().await;
        let far = START.add_raw(16.0, 0.0, 0.0);
        assert_eq!(walk(&setup, far), ClientMoveOutcome::Rejected);
        confirm(&setup);
        tick(&setup);
        setup.player.get_entity().set_fall_flying(true);
        assert_eq!(walk(&setup, far), ClientMoveOutcome::Applied);
        tick(&setup);
        let here = setup.player.get_entity().pos.load();
        assert_eq!(
            walk(&setup, here.add_raw(30.0, 0.0, 0.0)),
            ClientMoveOutcome::Rejected
        );
        confirm(&setup);
        tick(&setup);
        assert!(
            setup
                .world
                .set_game_rule(&GameRule::ElytraMovementCheck, GameRuleValue::Bool(false))
        );
        assert_eq!(
            walk(&setup, here.add_raw(30.0, 0.0, 0.0)),
            ClientMoveOutcome::Applied
        );
    }

    /// Into a wall: survival "moved wrongly", creative still may not move into a new block.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_wall_sends_the_player_back() {
        let setup = setup().await;
        for y in 63..=66 {
            stone(&setup.world, 1, y, 0);
        }
        stone(&setup.world, 0, 63, 0);
        let into = START.add_raw(1.0, 0.0, 0.0);
        assert_eq!(walk(&setup, into), ClientMoveOutcome::Rejected);
        assert_eq!(confirm(&setup), START);
        setup.player.set_gamemode(GameMode::Creative);
        tick(&setup);
        assert_eq!(walk(&setup, into), ClientMoveOutcome::Rejected);
        confirm(&setup);
        // Along the floor up to just before the wall is fine. (At 0.7 the box, 0.6 wide as an f32,
        // reaches 1.0000000119 and overlaps the wall, refused in vanilla as well; the client's
        // own collision stops at 0.6999999881.)
        tick(&setup);
        assert_eq!(
            walk(&setup, START.add_raw(0.19, 0.0, 0.0)),
            ClientMoveOutcome::Applied
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_far_vehicle_move_is_sent_back() {
        let setup = setup().await;
        let boat: Arc<dyn EntityBase> = Arc::new(BoatEntity::new(Entity::new(
            setup.world.clone(),
            START,
            &EntityType::OAK_BOAT,
        )));
        setup.world.spawn_entity(boat.clone());
        let player: Arc<dyn EntityBase> = setup.player.clone();
        assert!(boat.get_entity().add_passenger_forced(boat.clone(), player));
        let java = setup.player.client.java().expect("java");
        java.last_vehicle_id
            .store(Some(boat.get_entity().entity_id));
        // Mounting may send a position of its own; the client has confirmed it.
        *setup.player.awaiting_teleport.lock().unwrap() = None;
        assert_eq!(
            boat.get_controlling_passenger()
                .map(|p| p.get_entity().entity_id),
            Some(setup.player.entity_id())
        );
        let root = setup
            .player
            .get_entity()
            .get_root_vehicle()
            .expect("riding");
        assert_eq!(root.get_entity().entity_id, boat.get_entity().entity_id);
        setup.player.lock_move_check().end_tick(START, Some(START));
        let send = |to: Vector3<f64>| {
            java.handle_move_vehicle(
                &setup.player,
                &SMoveVehicle {
                    x: to.x,
                    y: to.y,
                    z: to.z,
                    yaw: 0.0,
                    pitch: 0.0,
                    on_ground: false,
                },
                &setup.server,
            );
        };
        // Walking speed 0.1, doubled: 2 blocks per packet times 10 = 20 blocks (400 squared).
        send(START.add_raw(25.0, 0.0, 0.0));
        assert_eq!(boat.get_entity().pos.load(), START);
        send(START.add_raw(0.5, 0.0, 0.0));
        assert_eq!(boat.get_entity().pos.load(), START.add_raw(0.5, 0.0, 0.0));
        // Into a wall: the boat stays where it was.
        for y in 63..=66 {
            stone(&setup.world, 2, y, 0);
        }
        tick_vehicle(&setup, &boat);
        let here = boat.get_entity().pos.load();
        send(here.add_raw(1.5, 0.0, 0.0));
        assert_eq!(boat.get_entity().pos.load(), here);
    }

    /// `maybeBackOffFromEdge`: a sneaking player on the ground does not walk off the block; the
    /// server's repeat of the move stops 0.75 out, so a client claiming 1.2 moved wrongly.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_sneaking_player_stops_at_an_edge() {
        let setup = setup().await;
        stone(&setup.world, 0, 63, 0);
        let entity = setup.player.get_entity();
        entity
            .on_ground
            .store(true, std::sync::atomic::Ordering::SeqCst);
        entity.set_sneaking(true);
        let off = START.add_raw(1.2, 0.0, 0.0);
        assert_eq!(
            walk_on_ground(&setup, off, true),
            ClientMoveOutcome::Rejected
        );
        assert_eq!(confirm(&setup), START);
        // Stopping at the edge is fine (the box keeps 0.05 over the block).
        tick(&setup);
        let edge = START.add_raw(0.75, 0.0, 0.0);
        assert_eq!(
            walk_on_ground(&setup, edge, true),
            ClientMoveOutcome::Applied
        );
        // Not sneaking, or flying, the player may walk off.
        tick(&setup);
        entity.set_pos(START);
        setup.player.lock_move_check().reset_position(START);
        entity.set_sneaking(false);
        assert_eq!(
            walk_on_ground(&setup, off, true),
            ClientMoveOutcome::Applied
        );
        tick(&setup);
        entity.set_pos(START);
        setup.player.lock_move_check().reset_position(START);
        entity
            .on_ground
            .store(true, std::sync::atomic::Ordering::SeqCst);
        entity.set_sneaking(true);
        setup.player.abilities.lock().unwrap().flying = true;
        assert_eq!(
            walk_on_ground(&setup, off, false),
            ClientMoveOutcome::Applied
        );
    }

    /// `ScaffoldingBlock.getCollisionShape`: from beside it, scaffolding is open, so walking into it
    /// is no new collision; standing on it, it is solid unless the player sneaks down.
    #[tokio::test(flavor = "multi_thread")]
    async fn scaffolding_is_open_from_the_side() {
        let setup = setup().await;
        stone(&setup.world, 0, 63, 0);
        stone(&setup.world, 1, 63, 0);
        setup.world.set_block_state(
            &BlockPos::new(1, 64, 0),
            Block::SCAFFOLDING.default_state.id,
            BlockFlags::NOTIFY_LISTENERS | BlockFlags::SKIP_BLOCK_ADDED_CALLBACK,
        );
        let into = START.add_raw(1.0, 0.0, 0.0);
        assert_eq!(walk(&setup, into), ClientMoveOutcome::Applied);
        assert_eq!(setup.player.get_entity().pos.load(), into);
    }

    /// The border cells keep their grid lines: outside the border, west of it, a move south
    /// stops at the border's south line as in Moonrise, so claiming past it moved wrongly.
    #[tokio::test(flavor = "multi_thread")]
    async fn outside_the_border_its_lines_still_stop_a_move() {
        let setup = setup().await;
        {
            let mut border = setup.world.worldborder.lock().unwrap();
            let _ = border.set_center(0.0, 0.0);
            let _ = border.set_diameter(10.0, None);
        }
        let outside = Vector3::new(-5.5, 64.0, 4.5);
        setup.player.get_entity().set_pos(outside);
        setup.player.lock_move_check().reset_position(outside);
        assert_eq!(
            walk(&setup, outside.add_raw(0.0, 0.0, 0.6)),
            ClientMoveOutcome::Rejected
        );
    }

    /// Moonrise `hasNewCollision` with the border shape: the player may walk up to the border,
    /// not past it, and one already outside may move on.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_world_border_sends_the_player_back() {
        let setup = setup().await;
        {
            let mut border = setup.world.worldborder.lock().unwrap();
            let _ = border.set_center(0.0, 0.0);
            let _ = border.set_diameter(10.0, None);
        }
        let up_to = START.add_raw(4.2, 0.0, 0.0);
        assert_eq!(walk(&setup, up_to), ClientMoveOutcome::Applied);
        tick(&setup);
        // 0.2 short of the claim is not "moved wrongly"; the border is new.
        let past = START.add_raw(4.4, 0.0, 0.0);
        assert_eq!(walk(&setup, past), ClientMoveOutcome::Rejected);
        assert_eq!(confirm(&setup), up_to);
        // Outside already.
        tick(&setup);
        let outside = Vector3::new(7.5, 64.0, 0.5);
        setup.player.get_entity().set_pos(outside);
        setup.player.lock_move_check().reset_position(outside);
        assert_eq!(
            walk(&setup, outside.add_raw(0.3, 0.0, 0.0)),
            ClientMoveOutcome::Applied
        );
    }

    /// Paper `PlayerJumpEvent`: on the ground, a move up that leaves it. `from` is where plugins
    /// last saw the player; cancelled, the player is sent there (or where a handler moved it).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_jump_fires_the_paper_event() {
        let setup = setup().await;
        stone(&setup.world, 0, 63, 0);
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        setup.server.plugin_manager.register_blocking(
            Arc::new(Listener({
                let seen = seen.clone();
                let cancel = cancel.clone();
                move |event: &mut PlayerJumpEvent| {
                    seen.lock()
                        .unwrap()
                        .push((event.from, event.to, event.to_yaw));
                    if cancel.load(std::sync::atomic::Ordering::SeqCst) {
                        event.cancelled = true;
                        event.from = START.add_raw(0.0, 0.0, 0.25);
                        event.from_yaw = 90.0;
                    }
                }
            })),
            EventPriority::Normal,
            None,
        );
        let entity = setup.player.get_entity();
        entity
            .on_ground
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let step = START.add_raw(0.2, 0.0, 0.0);
        assert_eq!(
            walk_on_ground(&setup, step, true),
            ClientMoveOutcome::Applied
        );
        // Walking on the ground is no jump.
        assert!(seen.lock().unwrap().is_empty());
        tick(&setup);
        let up = step.add_raw(0.0, 0.42, 0.0);
        // Paper wraps the rotation of the packet.
        let jump = ClientMove {
            position: Some(up),
            yaw: Some(370.0),
            pitch: Some(0.0),
            head_yaw: None,
            on_ground: false,
            horizontal_collision: false,
        };
        assert_eq!(
            setup.player.apply_client_move(&setup.server, jump),
            ClientMoveOutcome::Applied
        );
        assert_eq!(seen.lock().unwrap().as_slice(), &[(step, up, 10.0)]);

        tick(&setup);
        entity.set_pos(step);
        setup.player.lock_move_check().reset_position(step);
        entity
            .on_ground
            .store(true, std::sync::atomic::Ordering::SeqCst);
        cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(
            walk_on_ground(&setup, up, false),
            ClientMoveOutcome::Rejected
        );
        // The plugin's `from`.
        let back = START.add_raw(0.0, 0.0, 0.25);
        assert_eq!(entity.pos.load(), back);
        assert!((entity.yaw.load() - 90.0).abs() < f32::EPSILON);
        assert_eq!(confirm(&setup), back);
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    /// Region mode: the packets run as an element of the player's region (FINAL §3.9.1); the
    /// checks read the region's blocks and fire the jump event from there as in `global`.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_checks_run_inside_the_players_region() {
        use crate::server::regions::regionizer::RegionizerConfig;
        use crate::server::regions::roots::test_roots::{MAIN_TOKEN_TESTS, roots};
        use crate::server::regions::{gate, region};

        let _serial = MAIN_TOKEN_TESTS.lock().await;
        let setup = setup().await;
        for y in 63..=66 {
            stone(&setup.world, 1, y, 0);
        }
        stone(&setup.world, 0, 63, 0);
        let regions = setup
            .world
            .enable_regions(RegionizerConfig::default())
            .expect("regions");
        let home = regions
            .region_of_chunk(Vector2::new(0, 0))
            .expect("the player's region");
        assert!(setup.server.plugin_manager.install_core_roots(roots()));
        let jumps = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        setup.server.plugin_manager.register_blocking(
            Arc::new(Listener({
                let jumps = jumps.clone();
                move |_event: &mut PlayerJumpEvent| {
                    jumps.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
            })),
            EventPriority::Normal,
            None,
        );
        let packets = |run: &(dyn Fn(&Setup) -> ClientMoveOutcome + Sync)| {
            std::thread::scope(|scope| {
                scope
                    .spawn(|| {
                        gate::element(&home.gate, || region::with_region(&home, || run(&setup)))
                    })
                    .join()
                    .expect("the element panicked")
            })
        };

        // Moved too quickly.
        assert_eq!(
            packets(&|s| walk(s, START.add_raw(30.0, 0.0, 0.0))),
            ClientMoveOutcome::Rejected
        );
        assert_eq!(confirm(&setup), START);
        // Into the wall.
        tick(&setup);
        assert_eq!(
            packets(&|s| walk(s, START.add_raw(1.0, 0.0, 0.0))),
            ClientMoveOutcome::Rejected
        );
        assert_eq!(confirm(&setup), START);
        // A jump off the floor fires the event once.
        tick(&setup);
        setup
            .player
            .get_entity()
            .on_ground
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(
            packets(&|s| walk_on_ground(s, START.add_raw(0.0, 0.42, 0.0), false)),
            ClientMoveOutcome::Applied
        );
        assert_eq!(jumps.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(
            setup.player.get_entity().pos.load(),
            START.add_raw(0.0, 0.42, 0.0)
        );
    }
}
