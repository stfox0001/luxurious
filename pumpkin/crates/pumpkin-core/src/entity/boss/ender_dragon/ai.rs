//! The ender dragon's server logic, ported from vanilla 26.3 `EnderDragon` and the
//! `DragonPhaseInstance` classes with their float/double math and the order of the calls on the
//! dragon's own random.
//!
//! [`DragonCore`] holds everything the logic changes. It reads the world through
//! [`DragonWorld`] and queues what it does to the world as [`DragonEffect`]s. The entity runs
//! the steps in vanilla's order and applies the queued effects between the steps with its lock
//! released, at the points where vanilla calls into the world (so a hit that comes back to the
//! dragon, like thorns, sees the dragon as vanilla does).

// Vanilla takes `Math.sqrt(x * x + z * z)`, whose bits `hypot` would not give.
#![allow(clippy::imprecise_flops)]

use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::math::{atan2, cos, sin, wrap_degrees, wrap_degrees_f64};
use pumpkin_util::random::RandomImpl;
use pumpkin_util::random::legacy_rand::LegacyRand;

use super::flight_history::DragonFlightHistory;
use super::path::{DragonNodes, DragonPath, NodePos};
use super::phase::{PhaseId, PhaseStates, TargetInfo};

const DEG_TO_RAD: f32 = (std::f64::consts::PI / 180.0) as f32;
/// `(float) Math.PI`, as vanilla divides by it in degree conversions.
const PI_F: f32 = std::f32::consts::PI;

/// The parts in vanilla's `subEntities` order.
pub const PART_HEAD: usize = 0;
pub const PART_NECK: usize = 1;
pub const PART_BODY: usize = 2;
pub const PART_TAIL1: usize = 3;
pub const PART_TAIL2: usize = 4;
pub const PART_TAIL3: usize = 5;
pub const PART_WING1: usize = 6;
pub const PART_WING2: usize = 7;
/// Vanilla part sizes `(width, height)` and names.
pub const PART_SIZES: [(f32, f32); 8] = [
    (1.0, 1.0),
    (3.0, 3.0),
    (5.0, 3.0),
    (2.0, 2.0),
    (2.0, 2.0),
    (2.0, 2.0),
    (4.0, 2.0),
    (4.0, 2.0),
];
pub const PART_NAMES: [&str; 8] = [
    "head", "neck", "body", "tail", "tail", "tail", "wing", "wing",
];

/// An axis-aligned box as vanilla's `AABB`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Aabb {
    pub min: Vector3<f64>,
    pub max: Vector3<f64>,
}

impl Aabb {
    /// `EntityDimensions.makeBoundingBox` for a part at `pos`.
    #[must_use]
    pub fn of_part(pos: Vector3<f64>, part: usize) -> Self {
        let (w, h) = PART_SIZES[part];
        let half = f64::from(w / 2.0);
        Self {
            min: Vector3::new(pos.x - half, pos.y, pos.z - half),
            max: Vector3::new(pos.x + half, pos.y + f64::from(h), pos.z + half),
        }
    }

    #[must_use]
    pub fn inflate(&self, x: f64, y: f64, z: f64) -> Self {
        Self {
            min: Vector3::new(self.min.x - x, self.min.y - y, self.min.z - z),
            max: Vector3::new(self.max.x + x, self.max.y + y, self.max.z + z),
        }
    }

    #[must_use]
    pub fn moved(&self, x: f64, y: f64, z: f64) -> Self {
        Self {
            min: Vector3::new(self.min.x + x, self.min.y + y, self.min.z + z),
            max: Vector3::new(self.max.x + x, self.max.y + y, self.max.z + z),
        }
    }
}

/// Which player query a phase makes (vanilla `TargetingConditions` of the call).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayerQuery {
    /// `forCombat().ignoreLineOfSight()`, no range: the player nearest to the egg.
    NearEgg,
    /// `forCombat().range(20)` with `|player.y - dragon.y| <= 10`, line of sight.
    SittingScan,
    /// `forCombat().range(150)`, line of sight.
    SittingCharge,
}

/// What a block means to `checkWalls`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WallBlock {
    /// Air or `#dragon_transparent`.
    Passable,
    /// `#dragon_immune`: a wall the dragon cannot break.
    Immune,
    /// Any other block: broken if `mobGriefing` is on, else a wall.
    Breakable,
}

/// The world as the dragon's logic reads it. Nothing here may change the world or the dragon.
pub trait DragonWorld {
    /// `getHeightmapPos(MOTION_BLOCKING_NO_LEAVES, (x, _, z)).getY()`.
    fn height_no_leaves(&self, x: i32, z: i32) -> i32;
    /// `getHeightmapPos(MOTION_BLOCKING, (x, _, z)).getY()`.
    fn height_motion_blocking(&self, x: i32, z: i32) -> i32;
    /// `aliveCrystals()` of the dragon's fight, `None` if the dragon has no fight.
    fn alive_crystals(&self) -> Option<i32>;
    /// `level.getNearestPlayer(conditions, dragon, x, y, z)`.
    fn nearest_player(&self, query: PlayerQuery, x: f64, y: f64, z: f64) -> Option<TargetInfo>;
    /// The current state of an entity a phase holds, `None` once it is gone.
    fn target(&self, id: i32) -> Option<TargetInfo>;
    /// `dragon.hasLineOfSight(target)`.
    fn has_line_of_sight(&self, target: &TargetInfo) -> bool;
    /// Whether the crystal is removed (vanilla `nearestCrystal.isRemoved()`).
    fn crystal_removed(&self, id: i32) -> bool;
    /// End crystals in the box with their positions, in the level's entity order.
    fn crystals_in(&self, area: &Aabb) -> Vec<(i32, Vector3<f64>)>;
    fn wall_block(&self, pos: BlockPos) -> WallBlock;
    fn mob_griefing(&self) -> bool;
    fn is_empty_block(&self, pos: BlockPos) -> bool;
}

/// What the logic does to the world, in vanilla's order.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DragonEffect {
    /// `processFlappingMovement`: the FLAP game event.
    Flap,
    /// The ambient sound with the pitch drawn from the dragon's random.
    AmbientSound {
        pitch: f32,
    },
    /// Crystal healing, `EntityRegainHealthEvent` with `ENDER_CRYSTAL`.
    Heal(f32),
    SetHealth(f32),
    /// The new phase, for `DATA_PHASE`.
    PhaseChanged {
        from: Option<PhaseId>,
        to: PhaseId,
    },
    /// `knockBack` of the living entities in the box (wings).
    KnockBack {
        area: Aabb,
        body: Aabb,
        sitting: bool,
    },
    /// `hurt` of the living entities in the box (head and neck): 10 damage.
    HurtIn {
        area: Aabb,
    },
    LevelEvent {
        id: i32,
        pos: BlockPos,
        data: i32,
    },
    /// The strafe phase's fireball, from `start` along `direction`.
    Fireball {
        start: Vector3<f64>,
        direction: Vector3<f64>,
    },
    /// The sitting flame cloud at the position.
    SpawnFlame {
        pos: Vector3<f64>,
    },
    DiscardFlame,
    /// `dragonFight.updateDragon(this)`.
    UpdateFight,
    /// Moves the parts (positions after this tick).
    Parts([Vector3<f64>; 8]),
    /// Experience of the death, at the dragon's position.
    Experience(i32),
    /// The death sound (level event 1028) to every player.
    DeathSound,
    /// `dragonFight.setDragonKilled(this)` (when `dragon_killed`), then removal and `ENTITY_DIE`.
    Died,
}

/// The state of a dragon that the logic changes.
pub struct DragonCore {
    pub random: LegacyRand,
    pub pos: Vector3<f64>,
    pub delta: Vector3<f64>,
    pub y_rot: f32,
    pub x_rot: f32,
    pub y_rot_a: f32,
    pub flap_time: f32,
    pub o_flap_time: f32,
    pub in_wall: bool,
    pub dragon_death_time: i32,
    pub sitting_damage_received: f32,
    pub flight_history: DragonFlightHistory,
    pub nodes: Option<DragonNodes>,
    /// `None` only before the constructor's first `setPhase`.
    pub phase: Option<PhaseId>,
    pub phases: PhaseStates,
    pub nearest_crystal: Option<i32>,
    pub fight_origin: BlockPos,
    pub podium: Option<BlockPos>,
    pub parts: [Vector3<f64>; 8],
    pub effects: Vec<DragonEffect>,
    // Read from the entity at the start of a step.
    pub tick_count: i32,
    pub health: f32,
    pub max_health: f32,
    pub no_ai: bool,
    pub hurt_recently: bool,
    /// The dragon is its level's fight's dragon (vanilla `dragonFight != null`).
    pub has_fight: bool,
    /// `!dragonFight.hasPreviouslyKilledDragon()`, for the experience.
    pub first_kill: bool,
    /// The `doMobLoot` (`MOB_DROPS`) game rule, which guards the death experience.
    pub mob_drops: bool,
}

#[inline]
const fn v(x: f64, y: f64, z: f64) -> Vector3<f64> {
    Vector3::new(x, y, z)
}

/// Vanilla `Vec3.normalize`.
#[must_use]
pub fn normalize(a: Vector3<f64>) -> Vector3<f64> {
    let dist = (a.x * a.x + a.y * a.y + a.z * a.z).sqrt();
    if dist < f64::from(1.0E-5f32) {
        v(0.0, 0.0, 0.0)
    } else {
        v(a.x / dist, a.y / dist, a.z / dist)
    }
}

#[inline]
fn dot(a: Vector3<f64>, b: Vector3<f64>) -> f64 {
    a.x * b.x + a.y * b.y + a.z * b.z
}

#[inline]
fn dist_sqr(a: Vector3<f64>, x: f64, y: f64, z: f64) -> f64 {
    let (xd, yd, zd) = (x - a.x, y - a.y, z - a.z);
    xd * xd + yd * yd + zd * zd
}

#[inline]
fn horizontal_distance(a: Vector3<f64>) -> f64 {
    (a.x * a.x + a.z * a.z).sqrt()
}

/// Vanilla `Entity.calculateViewVector`.
#[must_use]
pub fn view_vector(x_rot: f32, y_rot: f32) -> Vector3<f64> {
    let x_rad = x_rot * DEG_TO_RAD;
    let y_rad = -y_rot * DEG_TO_RAD;
    let y_cos = cos(y_rad);
    let y_sin = sin(y_rad);
    let x_cos = cos(x_rad);
    let x_sin = sin(x_rad);
    v(
        f64::from(y_sin * x_cos),
        f64::from(-x_sin),
        f64::from(y_cos * x_cos),
    )
}

/// Vanilla `BlockPos.distToCenterSqr(Position)`.
fn dist_to_center_sqr(pos: BlockPos, p: Vector3<f64>) -> f64 {
    let xd = f64::from(pos.0.x) + 0.5 - p.x;
    let yd = f64::from(pos.0.y) + 0.5 - p.y;
    let zd = f64::from(pos.0.z) + 0.5 - p.z;
    xd * xd + yd * yd + zd * zd
}

impl DragonCore {
    /// A new dragon, as vanilla's constructor leaves it (phase HOVER).
    #[must_use]
    pub fn new(seed: u64, pos: Vector3<f64>, max_health: f32) -> Self {
        let mut core = Self {
            random: LegacyRand::from_seed(seed),
            pos,
            delta: v(0.0, 0.0, 0.0),
            y_rot: 0.0,
            x_rot: 0.0,
            y_rot_a: 0.0,
            flap_time: 0.0,
            o_flap_time: 0.0,
            in_wall: false,
            dragon_death_time: 0,
            sitting_damage_received: 0.0,
            flight_history: DragonFlightHistory::default(),
            nodes: None,
            phase: None,
            phases: PhaseStates::default(),
            nearest_crystal: None,
            fight_origin: BlockPos::new(0, 0, 0),
            podium: None,
            parts: [pos; 8],
            effects: Vec::new(),
            tick_count: 0,
            health: max_health,
            max_health,
            no_ai: false,
            hurt_recently: false,
            mob_drops: true,
            has_fight: false,
            first_kill: false,
        };
        core.set_phase(PhaseId::Hover);
        core
    }

    #[must_use]
    pub fn phase(&self) -> PhaseId {
        self.phase.unwrap_or(PhaseId::Hover)
    }

    #[must_use]
    pub fn is_sitting(&self) -> bool {
        self.phase().is_sitting()
    }

    /// Vanilla `getPodium`.
    #[must_use]
    pub fn podium(&self) -> BlockPos {
        self.podium.unwrap_or(self.fight_origin)
    }

    fn egg<W: DragonWorld + ?Sized>(&self, world: &W) -> BlockPos {
        let podium = self.podium();
        BlockPos::new(
            podium.0.x,
            world.height_no_leaves(podium.0.x, podium.0.z),
            podium.0.z,
        )
    }

    fn crystals_alive<W: DragonWorld + ?Sized>(world: &W) -> bool {
        world.alive_crystals().is_some_and(|crystals| crystals != 0)
    }

    /// Vanilla `EnderDragonPhaseManager.setPhase` (without the plugin event, which the entity
    /// fires before it calls this).
    pub fn set_phase(&mut self, target: PhaseId) {
        if self.phase == Some(target) {
            return;
        }
        if let Some(current) = self.phase {
            self.phase_end(current);
        }
        let from = self.phase;
        self.phase = Some(target);
        self.effects
            .push(DragonEffect::PhaseChanged { from, to: target });
        self.phase_begin(target);
    }

    fn phase_begin(&mut self, phase: PhaseId) {
        let p = &mut self.phases;
        match phase {
            PhaseId::HoldingPattern => {
                p.holding.current_path = None;
                p.holding.target_location = None;
            }
            PhaseId::StrafePlayer => {
                p.strafe.fireball_charge = 0;
                p.strafe.target_location = None;
                p.strafe.current_path = None;
                p.strafe.attack_target = None;
            }
            PhaseId::LandingApproach => {
                p.approach.current_path = None;
                p.approach.target_location = None;
            }
            PhaseId::Landing => p.landing.target_location = None,
            PhaseId::Takeoff => {
                p.takeoff.first_tick = true;
                p.takeoff.current_path = None;
                p.takeoff.target_location = None;
            }
            PhaseId::SittingFlaming => {
                p.flaming.flame_ticks = 0;
                p.flaming.flame_count += 1;
            }
            PhaseId::SittingScanning => p.scanning.scanning_time = 0,
            PhaseId::SittingAttacking => p.attacking.attacking_ticks = 0,
            PhaseId::ChargingPlayer => {
                p.charge.target_location = None;
                p.charge.time_since_charge = 0;
            }
            PhaseId::Dying => {
                p.dying.target_location = None;
                p.dying.time = 0;
            }
            PhaseId::Hover => p.hover.target_location = None,
        }
    }

    fn phase_end(&mut self, phase: PhaseId) {
        if phase == PhaseId::SittingFlaming && self.phases.flaming.has_flame {
            self.phases.flaming.has_flame = false;
            self.effects.push(DragonEffect::DiscardFlame);
        }
    }

    /// Vanilla `getTurnSpeed` of the current phase.
    fn turn_speed(&self, phase: PhaseId) -> f32 {
        let rot_speed = horizontal_distance(self.delta) as f32 + 1.0;
        let dist = rot_speed.min(40.0);
        if phase == PhaseId::Landing {
            dist / rot_speed
        } else {
            0.7 / dist / rot_speed
        }
    }

    /// Vanilla `getVoicePitch` of an adult.
    pub fn voice_pitch(&mut self) -> f32 {
        let a = self.random.next_f32();
        let b = self.random.next_f32();
        (a - b) * 0.2 + 1.0
    }

    /// Vanilla `findClosestNode()`: places the nodes the first time.
    pub fn find_closest_node<W: DragonWorld + ?Sized>(&mut self, world: &W) -> usize {
        if self.nodes.is_none() {
            self.nodes = Some(DragonNodes::place(|x, z| world.height_no_leaves(x, z)));
        }
        let pos = self.pos;
        self.find_closest_node_to(world, pos.x, pos.y, pos.z)
    }

    fn find_closest_node_to<W: DragonWorld + ?Sized>(
        &self,
        world: &W,
        x: f64,
        y: f64,
        z: f64,
    ) -> usize {
        self.nodes.as_ref().map_or(0, |nodes| {
            nodes.closest(x, y, z, Self::crystals_alive(world))
        })
    }

    fn find_path<W: DragonWorld + ?Sized>(
        &self,
        world: &W,
        start: usize,
        end: usize,
        final_node: Option<NodePos>,
    ) -> Option<DragonPath> {
        self.nodes
            .as_ref()
            .and_then(|nodes| nodes.find_path(start, end, final_node, Self::crystals_alive(world)))
    }

    /// The `targetNodeIndex` adjustment shared by the strafe and holding phases.
    const fn wrap_target_node(mut index: i32, ring_of_12: bool) -> usize {
        if ring_of_12 {
            index %= 12;
            if index < 0 {
                index += 12;
            }
        } else {
            index -= 12;
            index &= 7;
            index += 12;
        }
        index as usize
    }

    /// `navigateToNextPathNode` of the holding, strafe and approach phases.
    fn next_path_target(&mut self, path: &mut Option<DragonPath>) -> Option<Vector3<f64>> {
        let path = path.as_mut()?;
        if path.is_done() {
            return None;
        }
        let current = path.next_node_pos();
        path.advance();
        Some(v(
            f64::from(current.x),
            self.random_y_above(current.y),
            f64::from(current.z),
        ))
    }

    /// The `do { y = node.y + nextFloat() * 20 } while (y < node.y)` of the phases; the sum is
    /// a float in vanilla (`int + float`).
    fn random_y_above(&mut self, node_y: i32) -> f64 {
        loop {
            let y = f64::from(node_y as f32 + self.random.next_f32() * 20.0);
            if y >= f64::from(node_y) {
                return y;
            }
        }
    }

    // ------------------------------------------------------------------ phases, server tick

    fn holding_tick<W: DragonWorld + ?Sized>(&mut self, world: &W) {
        let dist = self
            .phases
            .holding
            .target_location
            .map_or(0.0, |t| dist_sqr(t, self.pos.x, self.pos.y, self.pos.z));
        if !(100.0..=22500.0).contains(&dist) {
            self.holding_find_new_target(world);
        }
    }

    fn holding_find_new_target<W: DragonWorld + ?Sized>(&mut self, world: &W) {
        if self
            .phases
            .holding
            .current_path
            .as_ref()
            .is_some_and(DragonPath::is_done)
        {
            let egg = self.egg(world);
            let crystals = world.alive_crystals().unwrap_or(0);
            if self.random.next_bounded_i32(crystals + 3) == 0 {
                self.set_phase(PhaseId::LandingApproach);
                return;
            }
            let player = world.nearest_player(
                PlayerQuery::NearEgg,
                f64::from(egg.0.x),
                f64::from(egg.0.y),
                f64::from(egg.0.z),
            );
            let dist_sqr = player.map_or(64.0, |p| dist_to_center_sqr(egg, p.pos) / 512.0);
            if let Some(player) = player
                && (self.random.next_bounded_i32((dist_sqr + 2.0) as i32) == 0
                    || self.random.next_bounded_i32(crystals + 2) == 0)
            {
                self.strafe_player(world, player);
                return;
            }
        }

        if self
            .phases
            .holding
            .current_path
            .as_ref()
            .is_none_or(DragonPath::is_done)
        {
            let current = self.find_closest_node(world) as i32;
            let mut target = current;
            if self.random.next_bounded_i32(8) == 0 {
                self.phases.holding.clockwise = !self.phases.holding.clockwise;
                target += 6;
            }
            if self.phases.holding.clockwise {
                target += 1;
            } else {
                target -= 1;
            }
            // Vanilla checks `aliveCrystals() >= 0` here, which is always true with a fight.
            let target = Self::wrap_target_node(target, world.alive_crystals().is_some());
            let mut path = self.find_path(world, current as usize, target, None);
            if let Some(path) = &mut path {
                path.advance();
            }
            self.phases.holding.current_path = path;
        }

        let mut path = self.phases.holding.current_path.take();
        if let Some(target) = self.next_path_target(&mut path) {
            self.phases.holding.target_location = Some(target);
        }
        self.phases.holding.current_path = path;
    }

    fn strafe_player<W: DragonWorld + ?Sized>(&mut self, world: &W, player: TargetInfo) {
        self.set_phase(PhaseId::StrafePlayer);
        self.strafe_set_target(world, player);
    }

    /// Vanilla `DragonStrafePlayerPhase.setTarget`.
    pub fn strafe_set_target<W: DragonWorld + ?Sized>(&mut self, world: &W, target: TargetInfo) {
        self.phases.strafe.attack_target = Some(target);
        let current = self.find_closest_node(world);
        let target_node =
            self.find_closest_node_to(world, target.pos.x, target.pos.y, target.pos.z);
        let final_x = target.pos.x.floor() as i32;
        let final_z = target.pos.z.floor() as i32;
        let xd = f64::from(final_x) - self.pos.x;
        let zd = f64::from(final_z) - self.pos.z;
        let sd = (xd * xd + zd * zd).sqrt();
        let ho = (f64::from(0.4f32) + sd / 80.0 - 1.0).min(10.0);
        let final_y = (target.pos.y + ho).floor() as i32;
        let final_node = NodePos::new(final_x, final_y, final_z);
        let mut path = self.find_path(world, current, target_node, Some(final_node));
        if let Some(p) = &mut path {
            p.advance();
            if let Some(t) = self.next_path_target(&mut path) {
                self.phases.strafe.target_location = Some(t);
            }
        }
        self.phases.strafe.current_path = path;
    }

    fn strafe_tick<W: DragonWorld + ?Sized>(&mut self, world: &W) {
        let Some(stale) = self.phases.strafe.attack_target else {
            self.set_phase(PhaseId::HoldingPattern);
            return;
        };
        let target = world.target(stale.id).unwrap_or(stale);
        self.phases.strafe.attack_target = Some(target);
        if self
            .phases
            .strafe
            .current_path
            .as_ref()
            .is_some_and(DragonPath::is_done)
        {
            let x = target.pos.x;
            let z = target.pos.z;
            let xd = x - self.pos.x;
            let zd = z - self.pos.z;
            let dist = (xd * xd + zd * zd).sqrt();
            let height_offset = (f64::from(0.4f32) + dist / 80.0 - 1.0).min(10.0);
            self.phases.strafe.target_location = Some(v(x, target.pos.y + height_offset, z));
        }

        let dist_to_target = self
            .phases
            .strafe
            .target_location
            .map_or(0.0, |t| dist_sqr(t, self.pos.x, self.pos.y, self.pos.z));
        if !(100.0..=22500.0).contains(&dist_to_target) {
            self.strafe_find_new_target(world);
        }

        let target_dist = dist_sqr(target.pos, self.pos.x, self.pos.y, self.pos.z);
        if target_dist < 4096.0 {
            if world.has_line_of_sight(&target) {
                self.phases.strafe.fireball_charge += 1;
                let aim = normalize(v(target.pos.x - self.pos.x, 0.0, target.pos.z - self.pos.z));
                let dir = normalize(v(
                    f64::from(sin(self.y_rot * DEG_TO_RAD)),
                    0.0,
                    f64::from(-cos(self.y_rot * DEG_TO_RAD)),
                ));
                let d = dot(dir, aim) as f32;
                let mut angle = (f64::from(d).acos() * 180.0 / f64::from(PI_F)) as f32;
                angle += 0.5;
                if self.phases.strafe.fireball_charge >= 5 && (0.0..10.0).contains(&angle) {
                    let view = view_vector(self.x_rot, self.y_rot);
                    let head = self.parts[PART_HEAD];
                    let start_x = head.x - view.x;
                    let start_y = head.y + f64::from(PART_SIZES[PART_HEAD].1) * 0.5 + 0.5;
                    let start_z = head.z - view.z;
                    let direction = normalize(v(
                        target.pos.x - start_x,
                        target.y_at(0.5) - start_y,
                        target.pos.z - start_z,
                    ));
                    self.effects.push(DragonEffect::Fireball {
                        start: v(start_x, start_y, start_z),
                        direction,
                    });
                    self.phases.strafe.fireball_charge = 0;
                    if let Some(path) = &mut self.phases.strafe.current_path {
                        while !path.is_done() {
                            path.advance();
                        }
                    }
                    self.set_phase(PhaseId::HoldingPattern);
                }
            } else if self.phases.strafe.fireball_charge > 0 {
                self.phases.strafe.fireball_charge -= 1;
            }
        } else if self.phases.strafe.fireball_charge > 0 {
            self.phases.strafe.fireball_charge -= 1;
        }
    }

    fn strafe_find_new_target<W: DragonWorld + ?Sized>(&mut self, world: &W) {
        if self
            .phases
            .strafe
            .current_path
            .as_ref()
            .is_none_or(DragonPath::is_done)
        {
            let current = self.find_closest_node(world) as i32;
            let mut target = current;
            if self.random.next_bounded_i32(8) == 0 {
                self.phases.strafe.holding_pattern_clockwise =
                    !self.phases.strafe.holding_pattern_clockwise;
                target += 6;
            }
            if self.phases.strafe.holding_pattern_clockwise {
                target += 1;
            } else {
                target -= 1;
            }
            let target = Self::wrap_target_node(target, Self::crystals_alive(world));
            let mut path = self.find_path(world, current as usize, target, None);
            if let Some(path) = &mut path {
                path.advance();
            }
            self.phases.strafe.current_path = path;
        }
        let mut path = self.phases.strafe.current_path.take();
        if let Some(target) = self.next_path_target(&mut path) {
            self.phases.strafe.target_location = Some(target);
        }
        self.phases.strafe.current_path = path;
    }

    fn approach_tick<W: DragonWorld + ?Sized>(&mut self, world: &W) {
        let dist = self
            .phases
            .approach
            .target_location
            .map_or(0.0, |t| dist_sqr(t, self.pos.x, self.pos.y, self.pos.z));
        if !(100.0..=22500.0).contains(&dist) {
            self.approach_find_new_target(world);
        }
    }

    fn approach_find_new_target<W: DragonWorld + ?Sized>(&mut self, world: &W) {
        if self
            .phases
            .approach
            .current_path
            .as_ref()
            .is_none_or(DragonPath::is_done)
        {
            let current = self.find_closest_node(world);
            let egg = self.egg(world);
            let player = world.nearest_player(
                PlayerQuery::NearEgg,
                f64::from(egg.0.x),
                f64::from(egg.0.y),
                f64::from(egg.0.z),
            );
            let target = player.map_or_else(
                || self.find_closest_node_to(world, 40.0, f64::from(egg.0.y), 0.0),
                |player| {
                    let aim = normalize(v(player.pos.x, 0.0, player.pos.z));
                    self.find_closest_node_to(world, -aim.x * 40.0, 105.0, -aim.z * 40.0)
                },
            );
            let final_node = NodePos::new(egg.0.x, egg.0.y, egg.0.z);
            let mut path = self.find_path(world, current, target, Some(final_node));
            if let Some(path) = &mut path {
                path.advance();
            }
            self.phases.approach.current_path = path;
        }
        let mut path = self.phases.approach.current_path.take();
        if let Some(target) = self.next_path_target(&mut path) {
            self.phases.approach.target_location = Some(target);
        }
        let done = path.as_ref().is_some_and(DragonPath::is_done);
        self.phases.approach.current_path = path;
        if done {
            self.set_phase(PhaseId::Landing);
        }
    }

    fn landing_tick<W: DragonWorld + ?Sized>(&mut self, world: &W) {
        let target = if let Some(target) = self.phases.landing.target_location {
            target
        } else {
            let egg = self.egg(world);
            let target = v(
                f64::from(egg.0.x) + 0.5,
                f64::from(egg.0.y),
                f64::from(egg.0.z) + 0.5,
            );
            self.phases.landing.target_location = Some(target);
            target
        };
        if dist_sqr(target, self.pos.x, self.pos.y, self.pos.z) < 1.0 {
            self.phases.flaming.flame_count = 0;
            self.set_phase(PhaseId::SittingScanning);
        }
    }

    fn flaming_tick<W: DragonWorld + ?Sized>(&mut self, world: &W) {
        self.phases.flaming.flame_ticks += 1;
        if self.phases.flaming.flame_ticks >= 200 {
            if self.phases.flaming.flame_count >= 4 {
                self.set_phase(PhaseId::Takeoff);
            } else {
                self.set_phase(PhaseId::SittingScanning);
            }
        } else if self.phases.flaming.flame_ticks == 10 {
            let head = self.parts[PART_HEAD];
            let look = normalize(v(head.x - self.pos.x, 0.0, head.z - self.pos.z));
            let x = head.x + look.x * 5.0 / 2.0;
            let z = head.z + look.z * 5.0 / 2.0;
            let initial_y = head.y + f64::from(PART_SIZES[PART_HEAD].1) * 0.5;
            let mut y = initial_y;
            let block =
                |y: f64| BlockPos::new(x.floor() as i32, y.floor() as i32, z.floor() as i32);
            let mut pos = block(y);
            while world.is_empty_block(pos) {
                y -= 1.0;
                if y < 0.0 {
                    y = initial_y;
                    break;
                }
                pos = block(y);
            }
            y = f64::from(y.floor() as i32 + 1);
            self.phases.flaming.has_flame = true;
            self.effects
                .push(DragonEffect::SpawnFlame { pos: v(x, y, z) });
        }
    }

    fn scanning_tick<W: DragonWorld + ?Sized>(&mut self, world: &W) {
        self.phases.scanning.scanning_time += 1;
        let target =
            world.nearest_player(PlayerQuery::SittingScan, self.pos.x, self.pos.y, self.pos.z);
        if let Some(target) = target {
            if self.phases.scanning.scanning_time > 25 {
                self.set_phase(PhaseId::SittingAttacking);
            } else {
                let aim = normalize(v(target.pos.x - self.pos.x, 0.0, target.pos.z - self.pos.z));
                let dir = normalize(v(
                    f64::from(sin(self.y_rot * DEG_TO_RAD)),
                    0.0,
                    f64::from(-cos(self.y_rot * DEG_TO_RAD)),
                ));
                let d = dot(dir, aim) as f32;
                let angle = (f64::from(d).acos() * 180.0 / f64::from(PI_F)) as f32 + 0.5;
                if !(0.0..=10.0).contains(&angle) {
                    let head = self.parts[PART_HEAD];
                    let x_attack = target.pos.x - head.x;
                    let z_attack = target.pos.z - head.z;
                    let y_rot_delta = wrap_degrees_f64(
                        180.0
                            - atan2(x_attack, z_attack) * 180.0 / f64::from(PI_F)
                            - f64::from(self.y_rot),
                    )
                    .clamp(-100.0, 100.0);
                    self.y_rot_a *= 0.8;
                    let mut dist = (x_attack * x_attack + z_attack * z_attack).sqrt() as f32 + 1.0;
                    let rot_speed = dist;
                    if dist > 40.0 {
                        dist = 40.0;
                    }
                    self.y_rot_a += y_rot_delta as f32 * (0.7 / dist / rot_speed);
                    self.y_rot += self.y_rot_a;
                }
            }
        } else if self.phases.scanning.scanning_time >= 100 {
            let target = world.nearest_player(
                PlayerQuery::SittingCharge,
                self.pos.x,
                self.pos.y,
                self.pos.z,
            );
            self.set_phase(PhaseId::Takeoff);
            if let Some(target) = target {
                self.set_phase(PhaseId::ChargingPlayer);
                self.phases.charge.target_location = Some(target.pos);
            }
        }
    }

    fn attacking_tick(&mut self) {
        let ticks = self.phases.attacking.attacking_ticks;
        self.phases.attacking.attacking_ticks += 1;
        if ticks >= 40 {
            self.set_phase(PhaseId::SittingFlaming);
        }
    }

    fn takeoff_tick<W: DragonWorld + ?Sized>(&mut self, world: &W) {
        if !self.phases.takeoff.first_tick && self.phases.takeoff.current_path.is_some() {
            let egg = self.egg(world);
            // `closerToCenterThan(position, 10)`.
            if dist_to_center_sqr(egg, self.pos) >= 100.0 {
                self.set_phase(PhaseId::HoldingPattern);
            }
        } else {
            self.phases.takeoff.first_tick = false;
            self.takeoff_find_new_target(world);
        }
    }

    fn takeoff_find_new_target<W: DragonWorld + ?Sized>(&mut self, world: &W) {
        let current = self.find_closest_node(world);
        let look = self.head_look_vector(world);
        let target = self.find_closest_node_to(world, -look.x * 40.0, 105.0, -look.z * 40.0) as i32;
        let target = Self::wrap_target_node(target, Self::crystals_alive(world));
        let mut path = self.find_path(world, current, target, None);
        if let Some(p) = &mut path {
            p.advance();
            if !p.is_done() {
                let current = p.next_node_pos();
                p.advance();
                let y = self.random_y_above(current.y);
                self.phases.takeoff.target_location =
                    Some(v(f64::from(current.x), y, f64::from(current.z)));
            }
        }
        self.phases.takeoff.current_path = path;
    }

    /// Vanilla `getHeadLookVector(1.0F)`.
    #[must_use]
    pub fn head_look_vector<W: DragonWorld + ?Sized>(&self, world: &W) -> Vector3<f64> {
        let phase = self.phase();
        if phase == PhaseId::Landing || phase == PhaseId::Takeoff {
            let egg = self.egg(world);
            let dist = ((dist_to_center_sqr(egg, self.pos)).sqrt() as f32 / 4.0).max(1.0);
            let y_offset = 6.0 / dist;
            view_vector(-y_offset * 1.5 * 5.0, self.y_rot)
        } else if phase.is_sitting() {
            view_vector(-45.0, self.y_rot)
        } else {
            view_vector(self.x_rot, self.y_rot)
        }
    }

    fn charge_tick(&mut self) {
        let Some(target) = self.phases.charge.target_location else {
            self.set_phase(PhaseId::HoldingPattern);
            return;
        };
        let time = self.phases.charge.time_since_charge;
        if time > 0 {
            self.phases.charge.time_since_charge += 1;
            if time >= 10 {
                self.set_phase(PhaseId::HoldingPattern);
                return;
            }
        }
        let dist = dist_sqr(target, self.pos.x, self.pos.y, self.pos.z);
        if !(100.0..=22500.0).contains(&dist) {
            self.phases.charge.time_since_charge += 1;
        }
    }

    fn dying_tick<W: DragonWorld + ?Sized>(&mut self, world: &W) {
        self.phases.dying.time += 1;
        let target = if let Some(target) = self.phases.dying.target_location {
            target
        } else {
            let podium = self.podium();
            let y = world.height_motion_blocking(podium.0.x, podium.0.z);
            let target = v(
                f64::from(podium.0.x) + 0.5,
                f64::from(y),
                f64::from(podium.0.z) + 0.5,
            );
            self.phases.dying.target_location = Some(target);
            target
        };
        let dist = dist_sqr(target, self.pos.x, self.pos.y, self.pos.z);
        let health = if (100.0..=22500.0).contains(&dist) {
            1.0
        } else {
            0.0
        };
        self.health = health;
        self.effects.push(DragonEffect::SetHealth(health));
    }

    const fn hover_tick(&mut self) {
        if self.phases.hover.target_location.is_none() {
            self.phases.hover.target_location = Some(self.pos);
        }
    }

    fn phase_server_tick<W: DragonWorld + ?Sized>(&mut self, world: &W, phase: PhaseId) {
        match phase {
            PhaseId::HoldingPattern => self.holding_tick(world),
            PhaseId::StrafePlayer => self.strafe_tick(world),
            PhaseId::LandingApproach => self.approach_tick(world),
            PhaseId::Landing => self.landing_tick(world),
            PhaseId::Takeoff => self.takeoff_tick(world),
            PhaseId::SittingFlaming => self.flaming_tick(world),
            PhaseId::SittingScanning => self.scanning_tick(world),
            PhaseId::SittingAttacking => self.attacking_tick(),
            PhaseId::ChargingPlayer => self.charge_tick(),
            PhaseId::Dying => self.dying_tick(world),
            PhaseId::Hover => self.hover_tick(),
        }
    }

    /// Vanilla `onCrystalDestroyed` of the current phase.
    pub fn phase_on_crystal_destroyed<W: DragonWorld + ?Sized>(
        &mut self,
        world: &W,
        player: Option<TargetInfo>,
        player_attackable: bool,
    ) {
        if self.phase() == PhaseId::HoldingPattern
            && let Some(player) = player
            && player_attackable
        {
            self.strafe_player(world, player);
        }
    }

    // ------------------------------------------------------------------ aiStep

    /// Vanilla `checkCrystals`.
    fn check_crystals<W: DragonWorld + ?Sized>(&mut self, world: &W) {
        if let Some(crystal) = self.nearest_crystal {
            if world.crystal_removed(crystal) {
                self.nearest_crystal = None;
            } else if self.tick_count % 10 == 0 && self.health < self.max_health {
                self.health += 1.0;
                self.effects.push(DragonEffect::Heal(1.0));
            }
        }
        if self.random.next_bounded_i32(10) == 0 {
            let bb = Aabb::of_dragon(self.pos).inflate(32.0, 32.0, 32.0);
            let mut nearest = None;
            let mut distance = f64::MAX;
            for (id, pos) in world.crystals_in(&bb) {
                let dist = dist_sqr(pos, self.pos.x, self.pos.y, self.pos.z);
                if dist < distance {
                    distance = dist;
                    nearest = Some(id);
                }
            }
            self.nearest_crystal = nearest;
        }
    }

    /// Vanilla `isFlapping`.
    #[must_use]
    pub fn is_flapping(&self) -> bool {
        let flap = cos(self.flap_time * (std::f64::consts::PI * 2.0) as f32);
        let old_flap = cos(self.o_flap_time * (std::f64::consts::PI * 2.0) as f32);
        old_flap <= -0.3 && flap >= -0.3
    }

    /// The first part of `aiStep`, up to the wings. Returns `false` when vanilla stops there
    /// (no AI, or dead).
    #[allow(clippy::too_many_lines)]
    pub fn ai_step_start<W: DragonWorld + ?Sized>(&mut self, world: &W) -> bool {
        if self.is_flapping() {
            self.effects.push(DragonEffect::Flap);
        }
        self.o_flap_time = self.flap_time;
        if self.health <= 0.0 {
            // The death particles (client side only) still draw from the dragon's random.
            for _ in 0..3 {
                self.random.next_f32();
            }
            return false;
        }
        self.check_crystals(world);
        let movement = self.delta;
        let mut flap_speed = 0.2 / (horizontal_distance(movement) as f32 * 10.0 + 1.0);
        flap_speed *= 2.0f64.powf(movement.y) as f32;
        if self.is_sitting() {
            self.flap_time += 0.1;
        } else if self.in_wall {
            self.flap_time += flap_speed * 0.5;
        } else {
            self.flap_time += flap_speed;
        }
        self.y_rot = wrap_degrees(self.y_rot);
        if self.no_ai {
            self.flap_time = 0.5;
            return false;
        }

        self.flight_history.record(self.pos.y, self.y_rot);
        let phase = self.phase();
        self.phase_server_tick(world, phase);
        let mut current = self.phase();
        if current != phase {
            self.phase_server_tick(world, current);
            current = self.phase();
        }

        if let Some(target) = self.phases.fly_target(current)
            && current != PhaseId::Hover
        {
            let xdd = target.x - self.pos.x;
            let aim_y = target.y - self.pos.y;
            let mut ydd = aim_y;
            let zdd = target.z - self.pos.z;
            let dist_to_target = xdd * xdd + ydd * ydd + zdd * zdd;
            let max = current.fly_speed();
            let horizontal_dist = (xdd * xdd + zdd * zdd).sqrt();
            if horizontal_dist > 0.0 {
                ydd = (ydd / horizontal_dist).clamp(f64::from(-max), f64::from(max));
            }
            self.delta = v(self.delta.x, self.delta.y + ydd * 0.01, self.delta.z);
            self.y_rot = wrap_degrees(self.y_rot);
            let aim = normalize(v(xdd, aim_y, zdd));
            let dir = normalize(v(
                f64::from(sin(self.y_rot * DEG_TO_RAD)),
                self.delta.y,
                f64::from(-cos(self.y_rot * DEG_TO_RAD)),
            ));
            let d = ((dot(dir, aim) as f32 + 0.5) / 1.5).max(0.0);
            if xdd.abs() > f64::from(1.0E-5f32) || zdd.abs() > f64::from(1.0E-5f32) {
                let y_rot_d =
                    wrap_degrees(180.0 - atan2(xdd, zdd) as f32 * (180.0 / PI_F) - self.y_rot)
                        .clamp(-50.0, 50.0);
                self.y_rot_a *= 0.8;
                self.y_rot_a += y_rot_d * self.turn_speed(current);
                self.y_rot += self.y_rot_a * 0.1;
            }
            let span = (2.0 / (dist_to_target + 1.0)) as f32;
            self.move_relative(0.06 * (d * span + (1.0 - span)), v(0.0, 0.0, -1.0));
            let step = if self.in_wall {
                v(
                    self.delta.x * f64::from(0.8f32),
                    self.delta.y * f64::from(0.8f32),
                    self.delta.z * f64::from(0.8f32),
                )
            } else {
                self.delta
            };
            self.pos = v(
                self.pos.x + step.x,
                self.pos.y + step.y,
                self.pos.z + step.z,
            );
            let actual = normalize(self.delta);
            let slide = 0.8 + 0.15 * (dot(actual, dir) + 1.0) / 2.0;
            self.delta = v(
                self.delta.x * slide,
                self.delta.y * f64::from(0.91f32),
                self.delta.z * slide,
            );
        }

        // Parts: body and wings, then the wing knockback and head/neck hits (the head and neck
        // still at their old places).
        let rot1 = self.y_rot * DEG_TO_RAD;
        let ss1 = sin(rot1);
        let cc1 = cos(rot1);
        self.tick_part(PART_BODY, ss1 * 0.5, 0.0, -cc1 * 0.5);
        self.tick_part(PART_WING1, cc1 * 4.5, 2.0, ss1 * 4.5);
        self.tick_part(PART_WING2, cc1 * -4.5, 2.0, ss1 * -4.5);
        if !self.hurt_recently {
            let body = Aabb::of_part(self.parts[PART_BODY], PART_BODY);
            let sitting = self.is_sitting();
            for wing in [PART_WING1, PART_WING2] {
                let area = Aabb::of_part(self.parts[wing], wing)
                    .inflate(4.0, 2.0, 4.0)
                    .moved(0.0, -2.0, 0.0);
                self.effects.push(DragonEffect::KnockBack {
                    area,
                    body,
                    sitting,
                });
            }
            for part in [PART_HEAD, PART_NECK] {
                let area = Aabb::of_part(self.parts[part], part).inflate(1.0, 1.0, 1.0);
                self.effects.push(DragonEffect::HurtIn { area });
            }
        }
        true
    }

    fn move_relative(&mut self, speed: f32, input: Vector3<f64>) {
        let length = dot(input, input);
        if length < 1.0E-7 {
            return;
        }
        let m = if length > 1.0 {
            normalize(input)
        } else {
            input
        };
        let m = v(
            m.x * f64::from(speed),
            m.y * f64::from(speed),
            m.z * f64::from(speed),
        );
        let s = f64::from(sin(self.y_rot * DEG_TO_RAD));
        let c = f64::from(cos(self.y_rot * DEG_TO_RAD));
        self.delta = v(
            self.delta.x + (m.x * c - m.z * s),
            self.delta.y + m.y,
            self.delta.z + (m.z * c + m.x * s),
        );
    }

    fn tick_part(&mut self, part: usize, x: f32, y: f64, z: f32) {
        self.parts[part] = v(
            self.pos.x + f64::from(x),
            self.pos.y + y,
            self.pos.z + f64::from(z),
        );
    }

    /// The second part of `aiStep`: head, neck and tail.
    pub fn ai_step_parts(&mut self) {
        let tilt = (self.flight_history.get(5).y - self.flight_history.get(10).y) as f32
            * 10.0
            * DEG_TO_RAD;
        let cc_tilt = cos(tilt);
        let ss_tilt = sin(tilt);
        let rot1 = self.y_rot * DEG_TO_RAD;
        let ss1 = sin(rot1);
        let cc1 = cos(rot1);
        let ss2 = sin(self.y_rot * DEG_TO_RAD - self.y_rot_a * 0.01);
        let cc2 = cos(self.y_rot * DEG_TO_RAD - self.y_rot_a * 0.01);
        let y_offset = if self.is_sitting() {
            -1.0f32
        } else {
            (self.flight_history.get(5).y - self.flight_history.get(0).y) as f32
        };
        self.tick_part(
            PART_HEAD,
            ss2 * 6.5 * cc_tilt,
            f64::from(y_offset + ss_tilt * 6.5),
            -cc2 * 6.5 * cc_tilt,
        );
        self.tick_part(
            PART_NECK,
            ss2 * 5.5 * cc_tilt,
            f64::from(y_offset + ss_tilt * 5.5),
            -cc2 * 5.5 * cc_tilt,
        );
        let p1 = self.flight_history.get(5);
        for i in 0..3 {
            let part = PART_TAIL1 + i as usize;
            let p0 = self.flight_history.get(12 + i * 2);
            let rot = self.y_rot * DEG_TO_RAD
                + wrap_degrees_f64(f64::from(p0.y_rot - p1.y_rot)) as f32 * DEG_TO_RAD;
            let ss = sin(rot);
            let cc = cos(rot);
            let dd = (i + 1) as f32 * 2.0;
            self.tick_part(
                part,
                -(ss1 * 1.5 + ss * dd) * cc_tilt,
                p0.y - p1.y - f64::from((dd + 1.5) * ss_tilt) + 1.5,
                (cc1 * 1.5 + cc * dd) * cc_tilt,
            );
        }
    }

    /// Vanilla `checkWalls` of one part's box. `remove_block` is vanilla `removeBlock` (it
    /// breaks the block at once, as vanilla does inside the scan); the explosion particles are
    /// queued. Returns whether a block stopped the dragon.
    pub fn check_walls<W: DragonWorld + ?Sized>(
        &mut self,
        world: &W,
        part: usize,
        remove_block: &mut dyn FnMut(BlockPos) -> bool,
    ) -> bool {
        let bb = Aabb::of_part(self.parts[part], part);
        let x0 = bb.min.x.floor() as i32;
        let y0 = bb.min.y.floor() as i32;
        let z0 = bb.min.z.floor() as i32;
        let x1 = bb.max.x.floor() as i32;
        let y1 = bb.max.y.floor() as i32;
        let z1 = bb.max.z.floor() as i32;
        let mut hit_wall = false;
        let mut destroyed_block = false;
        for x in x0..=x1 {
            for y in y0..=y1 {
                for z in z0..=z1 {
                    let pos = BlockPos::new(x, y, z);
                    match world.wall_block(pos) {
                        WallBlock::Passable => {}
                        WallBlock::Breakable if world.mob_griefing() => {
                            destroyed_block = remove_block(pos) || destroyed_block;
                        }
                        WallBlock::Immune | WallBlock::Breakable => hit_wall = true,
                    }
                }
            }
        }
        if !destroyed_block {
            return hit_wall;
        }
        let rx = x0 + self.random.next_bounded_i32(x1 - x0 + 1);
        let ry = y0 + self.random.next_bounded_i32(y1 - y0 + 1);
        let rz = z0 + self.random.next_bounded_i32(z1 - z0 + 1);
        self.effects.push(DragonEffect::LevelEvent {
            id: 2008,
            pos: BlockPos::new(rx, ry, rz),
            data: 0,
        });
        hit_wall
    }

    /// The end of `aiStep`: the fight update.
    pub fn ai_step_end(&mut self) {
        self.effects.push(DragonEffect::Parts(self.parts));
        if self.has_fight {
            self.effects.push(DragonEffect::UpdateFight);
        }
    }

    /// The whole server `aiStep` without the world calls in between, for tests and for a world
    /// where nothing can come back to the dragon.
    pub fn ai_step<W: DragonWorld + ?Sized>(&mut self, world: &W) {
        if !self.ai_step_start(world) {
            return;
        }
        self.ai_step_parts();
        let mut keep = |_| false;
        let head = self.check_walls(world, PART_HEAD, &mut keep);
        let neck = self.check_walls(world, PART_NECK, &mut keep);
        let body = self.check_walls(world, PART_BODY, &mut keep);
        self.in_wall = head | neck | body;
        self.ai_step_end();
    }

    /// Vanilla `tickDeath` (the dragon's own). Moves the dragon up by 0.1.
    pub fn tick_death(&mut self) {
        if self.has_fight {
            self.effects.push(DragonEffect::UpdateFight);
        }
        self.dragon_death_time += 1;
        if (180..=200).contains(&self.dragon_death_time) {
            for _ in 0..3 {
                self.random.next_f32();
            }
        }
        let xp_count = if self.has_fight && self.first_kill {
            12000
        } else {
            500
        };
        if self.dragon_death_time > 150 && self.dragon_death_time % 5 == 0 && self.mob_drops {
            self.effects.push(DragonEffect::Experience(
                (xp_count as f32 * 0.08).floor() as i32
            ));
        }
        if self.dragon_death_time == 1 {
            self.effects.push(DragonEffect::DeathSound);
        }
        let up = f64::from(0.1f32);
        self.pos = v(self.pos.x, self.pos.y + up, self.pos.z);
        for part in &mut self.parts {
            *part = v(part.x, part.y + up, part.z);
        }
        self.effects.push(DragonEffect::Parts(self.parts));
        // Vanilla 26.3 tests `>= 200` (javap of the server jar), not `== 200`.
        if self.dragon_death_time >= 200 {
            if self.mob_drops {
                self.effects.push(DragonEffect::Experience(
                    (xp_count as f32 * 0.2).floor() as i32
                ));
            }
            self.effects.push(DragonEffect::Died);
        }
    }

    /// Vanilla `hurt(level, part, source, damage)` before `reallyHurt`: the damage that reaches
    /// the dragon, `None` when the hit does nothing. `sitting_ignites` is the sitting phases'
    /// arrow / wind charge check (the caller sets the projectile on fire).
    #[must_use]
    pub fn damage_for_part(&self, part: usize, damage: f32, sitting_ignites: bool) -> Option<f32> {
        if self.phase() == PhaseId::Dying {
            return None;
        }
        let mut damage = if self.is_sitting() && sitting_ignites {
            0.0
        } else {
            damage
        };
        if part != PART_HEAD && part != PART_NECK {
            damage = damage / 4.0 + damage.min(1.0);
        }
        (damage >= 0.01).then_some(damage)
    }

    /// The part of `hurt` after `reallyHurt` for a player or `#always_hurts_ender_dragons` hit.
    pub fn after_really_hurt(&mut self, health_before: f32, health_after: f32) {
        if self.is_sitting() {
            self.sitting_damage_received += health_before - health_after;
            if self.sitting_damage_received > 0.25 * self.max_health {
                self.sitting_damage_received = 0.0;
                self.set_phase(PhaseId::Takeoff);
            }
        }
    }

    /// Vanilla `handleKillingBlow`: `true` when the dragon goes into its dying phase (the
    /// caller sets the health to 1).
    pub fn handle_killing_blow(&mut self) -> bool {
        if self.is_sitting() {
            return false;
        }
        self.health = 1.0;
        self.set_phase(PhaseId::Dying);
        true
    }
}

impl Aabb {
    /// The dragon's own box (16 x 8).
    #[must_use]
    pub fn of_dragon(pos: Vector3<f64>) -> Self {
        Self {
            min: Vector3::new(pos.x - 8.0, pos.y, pos.z - 8.0),
            max: Vector3::new(pos.x + 8.0, pos.y + 8.0, pos.z + 8.0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn core() -> DragonCore {
        let mut core = DragonCore::new(1, Vector3::new(0.0, 128.0, 0.0), 200.0);
        core.set_phase(PhaseId::HoldingPattern);
        core.effects.clear();
        core
    }

    /// Vanilla 26.3 `hurt(part, ...)`: only the head and the neck take the full damage (javap
    /// of the server jar: `part != head && part != neck`).
    #[test]
    fn only_head_and_neck_take_full_damage() {
        let core = core();
        assert_eq!(core.damage_for_part(PART_HEAD, 8.0, false), Some(8.0));
        assert_eq!(core.damage_for_part(PART_NECK, 8.0, false), Some(8.0));
        for part in [
            PART_BODY, PART_TAIL1, PART_TAIL2, PART_TAIL3, PART_WING1, PART_WING2,
        ] {
            assert_eq!(core.damage_for_part(part, 8.0, false), Some(3.0));
            assert_eq!(core.damage_for_part(part, 0.5, false), Some(0.625));
        }
        assert_eq!(core.damage_for_part(PART_BODY, 0.0, false), None);
    }

    fn death_xp(mob_drops: bool) -> (Vec<i32>, bool) {
        let mut core = core();
        core.mob_drops = mob_drops;
        let mut xp = Vec::new();
        let mut died = false;
        for _ in 0..200 {
            core.tick_death();
            for effect in core.effects.drain(..) {
                match effect {
                    DragonEffect::Experience(amount) => xp.push(amount),
                    DragonEffect::Died => died = true,
                    _ => {}
                }
            }
        }
        (xp, died)
    }

    /// Vanilla `tickDeath`: experience only with `doMobLoot`, the dragon dies either way.
    #[test]
    fn death_experience_follows_do_mob_loot() {
        let (xp, died) = death_xp(true);
        assert!(died);
        // Ticks 155..=200 step 5 give 40 each, tick 200 adds 100 (no fight: 500 xp).
        assert_eq!(xp.len(), 11);
        assert_eq!(xp.iter().sum::<i32>(), 10 * 40 + 100);
        let (xp, died) = death_xp(false);
        assert!(died);
        assert!(xp.is_empty());
    }

    /// Vanilla 26.3 ends the death at `>= 200`, so a saved death time above 200 still ends.
    #[test]
    fn a_saved_death_time_above_200_still_ends() {
        let mut core = core();
        core.dragon_death_time = 201;
        core.tick_death();
        assert!(core.effects.contains(&DragonEffect::Died));
    }
}
