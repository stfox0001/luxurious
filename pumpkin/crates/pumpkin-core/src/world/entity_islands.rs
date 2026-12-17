//! Splits a tick's entities into islands that touch disjoint state. Each island ticks in list
//! order on its own thread, which gives the same result as ticking the whole list in order.

use crate::plugin::api::events::entity::enderman_attack_player::EndermanAttackPlayerEvent;
use std::cell::{Cell as StdCell, RefCell};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, Weak};

use pumpkin_data::{Block, attributes::Attributes, entity::EntityType, tag, tag::Taggable};
use pumpkin_util::math::{
    boundingbox::BoundingBox, get_section_cord, position::BlockPos, vector2::Vector2,
    vector3::Vector3,
};
use rustc_hash::FxHashMap;

use pumpkin_config::world::EntityIslandsConfig;
use pumpkin_util::lith;
use pumpkin_world::chunk::CHUNK_WIDTH;

use crate::block::blocks::redstone::SIGNAL_MAX;
use crate::entity::vehicle::minecart::AbstractMinecart;
use crate::entity::velocity_transfer::PUSH_STRENGTH;
use crate::entity::{DelayedLeash, EntityBase, tnt::TNTEntity};
use crate::plugin::api::events::block::entity_block_form::EntityBlockFormEvent;
use crate::plugin::api::events::entity::{
    bat_toggle_sleep::BatToggleSleepEvent, entity_break_door::EntityBreakDoorEvent,
    entity_breed::EntityBreedEvent, entity_mount::EntityMountEvent,
    entity_target::EntityTargetEvent, entity_toggle_sit::EntityToggleSitEvent,
    pig_zombie_anger::PigZombieAngerEvent, sheep_regrow_wool::SheepRegrowWoolEvent,
    strider_temperature_change::StriderTemperatureChangeEvent,
};
use crate::plugin::api::events::vehicle::{
    vehicle_block_collision::VehicleBlockCollisionEvent, vehicle_enter::VehicleEnterEvent,
    vehicle_entity_collision::VehicleEntityCollisionEvent, vehicle_move::VehicleMoveEvent,
    vehicle_update::VehicleUpdateEvent,
};
use crate::plugin::server::packet::PacketSentEvent;
use crate::server::Server;
use crate::server::regions::region::WorldRegions;
use crate::server::regions::regionizer::RegionId;
use crate::world::World;
use crate::world::tick_scope::RegionTick;

/// Reach of same-tick neighbour updates: a full wire line, the powered block and one component.
const BLOCK_UPDATE_REACH: f64 = SIGNAL_MAX as f64 + 2.0;

/// Grid cell size for large boxes.
const CELL_SIZE: f64 = 16.0;
const SMALL_CELL_SIZE: f64 = 4.0;
const MIN_COLUMN_DENSITY: usize = 32;

/// Largest speed one `Entity.push` adds.
const PUSH_SPEED: f64 = PUSH_STRENGTH * std::f64::consts::SQRT_2;

/// Extra motion covered by the contact block scan.
const SCAN_SLACK: f64 = 0.5;

/// Minimum probe margin for conservative neighbour effects.
const PUSH_SLACK: f64 = 3.0 * PUSH_SPEED;

// Larger regions retain the conservative contact-write fallback.
const MAX_CONTACT_SECTIONS: i64 = 64;
const MAX_CONTACT_BLOCKS: usize = 4096;

// Cell operations and candidate visits allowed in each planning phase.
const MAX_PLANNING_WORK: usize = 262_144;

struct PlanningBudget {
    remaining: usize,
}

impl Default for PlanningBudget {
    fn default() -> Self {
        Self {
            remaining: MAX_PLANNING_WORK,
        }
    }
}

impl PlanningBudget {
    fn spend(&mut self, work: usize) -> Option<()> {
        self.remaining = self.remaining.checked_sub(work)?;
        Some(())
    }

    fn cells(
        &mut self,
        area: &BoundingBox,
        size: f64,
    ) -> Option<[std::ops::RangeInclusive<i32>; 2]> {
        // Block reads intentionally span all Y levels.
        if area.min.y.is_nan() || area.max.y.is_nan() || area.min.y > area.max.y {
            return None;
        }
        let x = cells_of(area.min.x, area.max.x, size)?;
        let z = cells_of(area.min.z, area.max.z, size)?;
        self.spend(cell_count(&x)?.checked_mul(cell_count(&z)?)?)?;
        Some([x, z])
    }
}

const MIN_PARALLEL_ENTITIES: usize = 16;
const SERIAL_PROBE_INTERVAL: u8 = 20;
const PARALLEL_SHARE_DIVISOR: usize = 4;

#[derive(Default)]
pub(super) struct Schedule {
    entity_count: usize,
    ticks_until_probe: u8,
}

impl Schedule {
    pub(super) const fn should_plan(&mut self, entity_count: usize) -> bool {
        if self.entity_count != entity_count {
            self.entity_count = entity_count;
            self.ticks_until_probe = 0;
        }
        if entity_count < MIN_PARALLEL_ENTITIES {
            return false;
        }
        if self.ticks_until_probe > 0 {
            self.ticks_until_probe -= 1;
            return false;
        }
        true
    }

    pub(super) const fn record_plan(&mut self, largest_island: usize) -> bool {
        // A dominant island leaves too little parallel work to pay for planning.
        let parallel =
            largest_island < self.entity_count - self.entity_count / PARALLEL_SHARE_DIVISOR;
        // Only the serial preference is cached; parallel ticks always use a fresh plan.
        self.ticks_until_probe = if parallel {
            0
        } else {
            SERIAL_PROBE_INTERVAL - 1
        };
        parallel
    }
}

/// A plugin listens to an event an entity tick can fire. Its handler may touch anything,
/// so the tick runs in list order.
// TODO: more events fire during entity ticks, e.g. `GenericGameEvent` from movement emission
// and the damage and explosion events.
#[must_use]
pub fn plugins_observe_entity_ticks(server: &Server) -> bool {
    let plugins = &server.plugin_manager;
    plugins.has_handlers::<EntityTargetEvent>()
        || plugins.has_handlers::<EntityBreedEvent>()
        || plugins.has_handlers::<PigZombieAngerEvent>()
        || plugins.has_handlers::<EntityToggleSitEvent>()
        || plugins.has_handlers::<EntityBlockFormEvent>()
        || plugins.has_handlers::<StriderTemperatureChangeEvent>()
        || plugins.has_handlers::<BatToggleSleepEvent>()
        || plugins.has_handlers::<EndermanAttackPlayerEvent>()
        || plugins.has_handlers::<EntityBreakDoorEvent>()
        || plugins.has_handlers::<SheepRegrowWoolEvent>()
        || plugins.has_handlers::<VehicleMoveEvent>()
        || plugins.has_handlers::<VehicleBlockCollisionEvent>()
        || plugins.has_handlers::<VehicleEntityCollisionEvent>()
        // Every vehicle tick, and a minecart picking up a mob.
        || plugins.has_handlers::<VehicleUpdateEvent>()
        || plugins.has_handlers::<EntityMountEvent>()
        || plugins.has_handlers::<VehicleEnterEvent>()
}

/// What one entity can read or change next tick.
#[derive(Clone, Debug)]
pub struct TickReach {
    /// Space it can occupy during the tick.
    pub body: BoundingBox,
    /// Touches entities whose body overlaps this.
    pub entities: BoundingBox,
    /// Touches players whose body overlaps this.
    pub players: BoundingBox,
    pub block_reads: BoundingBox,
    pub block_writes: Option<BoundingBox>,
    /// Can act anywhere in the world.
    pub global: bool,
    /// Entities and players touched at any distance.
    pub links: Vec<i32>,
}

impl TickReach {
    /// Anything within `radius` of the box.
    #[must_use]
    pub fn conservative(bounding_box: &BoundingBox, radius: f64, links: Vec<i32>) -> Self {
        let body = bounding_box.expand(radius, radius, radius);
        let block_writes = body.expand(BLOCK_UPDATE_REACH, BLOCK_UPDATE_REACH, BLOCK_UPDATE_REACH);
        Self {
            body,
            entities: body,
            players: body,
            block_reads: block_writes,
            block_writes: Some(block_writes),
            global: false,
            links,
        }
    }
}

/// Reach of an audited entity, as distances from its body.
#[derive(Clone, Debug)]
pub struct AuditedReach {
    pub bounding_box: BoundingBox,
    /// Horizontal and vertical distance it can move by itself.
    pub motion: (f64, f64),
    pub entities: f64,
    pub players: f64,
    pub block_reads: f64,
    /// Area where block changes make it recompute its path.
    pub route: Option<BoundingBox>,
    pub changes_blocks: bool,
    /// Audited mob whose only possible writes come from contact, before scan slack is added.
    pub tight_mob_contact: bool,
    pub global: bool,
    pub links: Vec<i32>,
}

impl AuditedReach {
    /// Flags blocks it can touch that change or teleport on contact.
    pub fn scan_contact_blocks(&mut self, world: &World) {
        let area = self
            .bounding_box
            .expand(
                self.motion.0 + SCAN_SLACK,
                self.motion.1 + SCAN_SLACK,
                self.motion.0 + SCAN_SLACK,
            )
            // Blocks stepped and landed on.
            .expand_towards(0.0, -1.0, 0.0);
        let blocks = (|| {
            let x = cells_of(area.min.x, area.max.x, 1.0)?;
            let y = cells_of(area.min.y, area.max.y, 1.0)?;
            let z = cells_of(area.min.z, area.max.z, 1.0)?;
            cell_count(&x)?
                .checked_mul(cell_count(&y)?)?
                .checked_mul(cell_count(&z)?)
        })();
        if blocks.is_none_or(|blocks| blocks > MAX_CONTACT_BLOCKS) {
            self.global = true;
            return;
        }
        let (min, max) = (area.min_block_pos().0, area.max_block_pos().0);
        for x in get_section_cord(min.x)..=get_section_cord(max.x) {
            for z in get_section_cord(min.z)..=get_section_cord(max.z) {
                for y in get_section_cord(min.y.max(world.get_bottom_y()))
                    ..=get_section_cord(max.y.min(world.get_top_y()))
                {
                    if !memo_section_may_change_blocks(world, x, y, z) {
                        continue;
                    }
                    let start = Vector3::new(x, y, z) * CHUNK_WIDTH as i32;
                    let end = start.add_raw(
                        CHUNK_WIDTH as i32 - 1,
                        CHUNK_WIDTH as i32 - 1,
                        CHUNK_WIDTH as i32 - 1,
                    );
                    for x in min.x.max(start.x)..=max.x.min(end.x) {
                        for y in min.y.max(start.y)..=max.y.min(end.y) {
                            for z in min.z.max(start.z)..=max.z.min(end.z) {
                                let block = world.get_block(&BlockPos::new(x, y, z));
                                if block.id == Block::END_GATEWAY.id {
                                    self.global = true;
                                } else if changes_on_contact(block) {
                                    self.changes_blocks = true;
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Blocks whose contact, step or landing callbacks change blocks or change dimension.
// TODO: a touched tripwire updates hooks about 40 blocks along the wire, past the
// `BLOCK_UPDATE_REACH` that the writer's reach adds.
fn changes_on_contact(block: &Block) -> bool {
    block.has_tag(&tag::Block::MINECRAFT_PRESSURE_PLATES)
        || [
            &Block::DETECTOR_RAIL,
            &Block::TRIPWIRE,
            &Block::REDSTONE_ORE,
            &Block::DEEPSLATE_REDSTONE_ORE,
            &Block::BIG_DRIPLEAF,
            &Block::TURTLE_EGG,
            &Block::POWDER_SNOW,
            &Block::SCULK_SHRIEKER,
            &Block::SCULK_SENSOR,
            &Block::CALIBRATED_SCULK_SENSOR,
            &Block::LILY_PAD,
            &Block::FARMLAND,
            &Block::NETHER_PORTAL,
            &Block::END_PORTAL,
        ]
        .iter()
        .any(|candidate| candidate.id == block.id)
}

/// How one island plan runs: its `island_*` optimisations, read once per plan and handed down,
/// so a test can plan again with them flipped without touching the process-wide switches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PlanOptions {
    /// `island_report_memo`.
    pub memo: bool,
    /// `island_plan_lean`.
    pub lean: bool,
}

impl PlanOptions {
    /// The options as the switches are set now.
    #[must_use]
    pub(crate) fn current() -> Self {
        Self {
            memo: lith::ISLAND_REPORT_MEMO.on(),
            lean: lith::ISLAND_PLAN_LEAN.on(),
        }
    }

    /// Both optimisations the other way round (plan comparisons in tests).
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn flipped(self) -> Self {
        Self {
            memo: !self.memo,
            lean: !self.lean,
        }
    }
}

/// Facts every report of one planning pass shares (`island_report_memo`, Lithium-style): which
/// chunk sections hold blocks that change on contact, and the mobs with game event listeners.
///
/// The reports of a pass read the world at one moment: nothing changes this region's blocks or
/// moves its entities while they run, except a chain that borrows the region between two
/// reports. A report that sees a new lend count starts its thread's memo over, and the listener
/// snapshot serves only reports that saw the lend count it was taken at.
///
/// Other regions tick at the same time, so in region scope only what this region owns is
/// remembered: sections of chunks it owns, and listener queries whose whole area it owns (a
/// mob of another region never overlaps it: regions keep chunks apart, and anything that
/// crosses goes through the cross-region path, which lends this region). Everything else is
/// asked live, as without the memo.
pub(crate) struct PlanningPass(Arc<PassShared>);

struct PassShared {
    id: u64,
    world: usize,
    /// Region scope: the world's owner map and the planning region.
    owner: Option<(Arc<WorldRegions>, RegionId)>,
    /// The mobs with game event listeners, taken by the first report that asks for them,
    /// with the lend count that report saw.
    listeners: OnceLock<(u64, Vec<(i32, BoundingBox)>)>,
}

static NEXT_PASS: AtomicU64 = AtomicU64::new(1);

#[derive(Default)]
struct PassMemo {
    /// The pass this memo belongs to (weak: the memo outlives the pass on its thread).
    pass: Weak<PassShared>,
    lends: u64,
    sections: FxHashMap<(i32, i32, i32), bool>,
    /// Region scope: whether the planning region owns a chunk.
    owned: FxHashMap<(i32, i32), bool>,
}

thread_local! {
    static PASS_MEMO: RefCell<PassMemo> = RefCell::new(PassMemo::default());
    /// Pass of the report running on this thread, 0 outside reports.
    static ACTIVE_PASS: StdCell<u64> = const { StdCell::new(0) };
}

// Memo answers on this thread, for tests that check the memo is really used.
#[cfg(test)]
thread_local! {
    pub(crate) static MEMO_SECTION_HITS: StdCell<usize> = const { StdCell::new(0) };
    pub(crate) static MEMO_LISTENER_HITS: StdCell<usize> = const { StdCell::new(0) };
}

impl PlanningPass {
    /// A new pass of `world`, ticked in `region` (`None`: the whole world). `None` without the
    /// memo.
    pub(crate) fn new(world: &World, region: Option<&RegionTick>, memo: bool) -> Option<Self> {
        if !memo {
            return None;
        }
        Some(Self(Arc::new(PassShared {
            id: NEXT_PASS.fetch_add(1, Ordering::Relaxed),
            world: std::ptr::from_ref(world) as usize,
            owner: region.map(|region| (Arc::clone(&region.regions), region.region.id)),
            listeners: OnceLock::new(),
        })))
    }

    /// Runs one report of `pass` on this thread; `lends` is read inside the report's element.
    pub(crate) fn report<R>(pass: Option<&Self>, lends: u64, report: impl FnOnce() -> R) -> R {
        let Some(pass) = pass else {
            return report();
        };
        PASS_MEMO.with_borrow_mut(|memo| {
            if !std::ptr::eq(memo.pass.as_ptr(), Arc::as_ptr(&pass.0)) || memo.lends != lends {
                memo.pass = Arc::downgrade(&pass.0);
                memo.lends = lends;
                memo.sections.clear();
                memo.owned.clear();
            }
        });
        let _leave = LeavePass(ACTIVE_PASS.replace(pass.0.id));
        report()
    }
}

/// Restores the outer pass when a report ends, also when a nested job of another pass ran on
/// this thread.
struct LeavePass(u64);

impl Drop for LeavePass {
    fn drop(&mut self) {
        ACTIVE_PASS.set(self.0);
    }
}

/// The memo of the report running on this thread for `world`, if any.
fn with_memo<R>(world: &World, f: impl FnOnce(&mut PassMemo, &PassShared) -> R) -> Option<R> {
    let active = ACTIVE_PASS.get();
    if active == 0 {
        return None;
    }
    PASS_MEMO.with_borrow_mut(|memo| {
        let pass = memo.pass.upgrade()?;
        (pass.id == active && pass.world == std::ptr::from_ref(world) as usize)
            .then(|| f(memo, &pass))
    })
}

/// Whether the planning region owns chunk `x, z` (always in whole-world scope).
fn memo_owns(memo: &mut PassMemo, pass: &PassShared, x: i32, z: i32) -> bool {
    let Some((regions, id)) = &pass.owner else {
        return true;
    };
    *memo
        .owned
        .entry((x, z))
        .or_insert_with(|| regions.owner_id(Vector2::new(x, z)) == Some(*id))
}

/// [`contact_section_may_change_blocks`], remembered for the planning pass where the planning
/// region owns the chunk and the chunk could be read.
fn memo_section_may_change_blocks(world: &World, x: i32, y: i32, z: i32) -> bool {
    let known = with_memo(world, |memo, pass| {
        memo_owns(memo, pass, x, z).then(|| memo.sections.get(&(x, y, z)).copied())
    })
    .flatten();
    match known {
        None => contact_section_may_change_blocks(world, x, y, z).unwrap_or(true),
        Some(Some(known)) => {
            #[cfg(test)]
            MEMO_SECTION_HITS.set(MEMO_SECTION_HITS.get() + 1);
            known
        }
        Some(None) => {
            // A chunk that cannot be read now counts as changing, and is asked again next time.
            let Some(found) = contact_section_may_change_blocks(world, x, y, z) else {
                return true;
            };
            with_memo(world, |memo, _| memo.sections.insert((x, y, z), found));
            found
        }
    }
}

/// Adds the game event listeners whose body overlaps `area`, in list order, from the planning
/// pass's snapshot; `false` when no valid snapshot is at hand and the caller must ask the index.
pub(crate) fn memo_listener_links(world: &World, area: &BoundingBox, links: &mut Vec<i32>) -> bool {
    with_memo(world, |memo, pass| {
        if pass.owner.is_some() {
            let chunk = |coordinate: f64| (coordinate.floor() as i32) >> 4;
            for x in chunk(area.min.x)..=chunk(area.max.x) {
                for z in chunk(area.min.z)..=chunk(area.max.z) {
                    if !memo_owns(memo, pass, x, z) {
                        return false;
                    }
                }
            }
        }
        let (lends, listeners) = pass.listeners.get_or_init(|| {
            (
                memo.lends,
                world
                    .entity_index
                    .listener_bounds(&world.entities.load_full()),
            )
        });
        if *lends != memo.lends {
            return false;
        }
        links.extend(
            listeners
                .iter()
                .filter(|(_, bounds)| area.intersects(bounds))
                .map(|(id, _)| *id),
        );
        #[cfg(test)]
        MEMO_LISTENER_HITS.set(MEMO_LISTENER_HITS.get() + 1);
        true
    })
    .unwrap_or(false)
}

/// Sections remembered on this thread now (tests of the memo resets).
#[cfg(test)]
pub(crate) fn memo_sections_len() -> usize {
    PASS_MEMO.with_borrow(|memo| memo.sections.len())
}

/// [`memo_section_may_change_blocks`] for tests of the memo resets.
#[cfg(test)]
pub(crate) fn memo_section_for_test(world: &World, x: i32, y: i32, z: i32) -> bool {
    memo_section_may_change_blocks(world, x, y, z)
}

pub enum EntityReach {
    Audited(AuditedReach),
    Conservative(TickReach),
}

#[derive(Clone, Copy)]
pub(crate) enum BlockWriteCheck {
    Unconditional,
    MobContact,
    /// Contact callbacks anywhere in the reach body.
    Contact,
}

impl EntityReach {
    #[must_use]
    pub(crate) fn block_write_check(&self, entity: &dyn EntityBase) -> BlockWriteCheck {
        match self {
            Self::Audited(audited) if audited.tight_mob_contact => BlockWriteCheck::MobContact,
            Self::Audited(audited) if !audited.changes_blocks => BlockWriteCheck::Contact,
            // Chest carts change blocks only through contact callbacks along their move. Knockback
            // before their turn isn't clamped vertically, so the whole body counts.
            Self::Conservative(reach)
                if entity.get_entity().entity_type == &EntityType::CHEST_MINECART
                    && entity.cast_any().is::<AbstractMinecart>()
                    && reach.links.is_empty() =>
            {
                let world = entity.get_entity().world.load();
                if world
                    .server
                    .upgrade()
                    .is_some_and(|server| server.plugin_manager.has_handlers::<PacketSentEvent>())
                {
                    return BlockWriteCheck::Unconditional;
                }
                BlockWriteCheck::Contact
            }
            _ => BlockWriteCheck::Unconditional,
        }
    }

    #[must_use]
    pub fn of(entity: &dyn EntityBase, config: &EntityIslandsConfig) -> Self {
        if let Some(reach) = entity.audited_reach() {
            return Self::Audited(reach);
        }
        let base = entity.get_entity();
        let minecart = entity.cast_any().downcast_ref::<AbstractMinecart>();
        // A cart clamps its own track and horizontal speed, so pushes before its turn can't
        // carry it sideways past this.
        let movement = base
            .velocity
            .load()
            .length()
            .max(minecart.map_or(0.0, AbstractMinecart::max_tick_travel))
            + entity
                .get_mob()
                .map_or(0.0, crate::entity::mob::Mob::additional_tick_movement);
        // A TNT cart set off by a push or a hit still keeps its blast inside the island.
        let margin = config.unaudited_reach.max(
            minecart
                .and_then(AbstractMinecart::explosion_reach)
                .unwrap_or(0.0),
        );
        let radius = movement
            + margin
            + entity.get_living_entity().map_or(0.0, |living| {
                living
                    .get_attribute_value(&Attributes::FOLLOW_RANGE)
                    .max(0.0)
            });
        let mut reach =
            TickReach::conservative(&base.bounding_box.load(), radius, links_of(entity));
        if let Some(mob) = entity.get_mob() {
            let player_radius = radius.max(mob.player_tick_range() + movement);
            reach.players =
                base.bounding_box
                    .load()
                    .expand(player_radius, player_radius, player_radius);
            let block_radius = mob.conservative_block_read_radius() + movement;
            if block_radius > radius + BLOCK_UPDATE_REACH {
                reach.block_reads =
                    base.bounding_box
                        .load()
                        .expand(block_radius, block_radius, block_radius);
            }
        }
        // Blast power and chained block effects can exceed the configured margins.
        reach.global = entity
            .get_mob()
            .is_some_and(crate::entity::mob::Mob::has_global_tick_reach)
            || entity
                .cast_any()
                .downcast_ref::<TNTEntity>()
                .is_some_and(TNTEntity::is_about_to_explode)
            || minecart.is_some_and(AbstractMinecart::may_explode_next_tick);
        Self::Conservative(reach)
    }
}

/// Vehicle, passengers, leash holder, owner, target and recent attackers.
#[must_use]
pub fn links_of(entity: &dyn EntityBase) -> Vec<i32> {
    let base = entity.get_entity();
    let mut links: Vec<i32> = base
        .passengers
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .map(|passenger| passenger.get_entity().entity_id)
        .collect();
    for other in [base.get_vehicle(), base.get_leash_holder()]
        .into_iter()
        .flatten()
    {
        links.push(other.get_entity().entity_id);
    }
    if let Some(DelayedLeash::Entity(uuid)) = *base
        .delayed_leash
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
    {
        let world = base.world.load();
        links.extend(
            world
                .get_entity_by_uuid(uuid)
                .map(|holder| holder.get_entity().entity_id)
                .or_else(|| {
                    world
                        .get_player_by_uuid(uuid)
                        .map(|player| player.entity_id())
                }),
        );
    }
    if let Some(owner) = entity.get_owner_entity() {
        links.push(owner.get_entity().entity_id);
    }
    if let Some(fish) = entity.get_mob().and_then(|mob| mob.as_schooling_fish())
        && let Some(leader) = fish.leader()
    {
        links.push(leader.get_entity().entity_id);
    }
    if let Some(mob) = entity.get_mob() {
        links.extend(mob.tick_links());
        if let Some(target) = mob.get_mob_entity().get_target() {
            links.push(target.get_entity().entity_id);
        }
    }
    if let Some(living) = entity.get_living_entity() {
        // Kill credit on death.
        links.extend(
            living
                .get_last_hurt_by_player()
                .map(|player| player.entity_id()),
        );
        links.extend(living.get_last_hurt_by_mob_id().filter(|id| *id != 0));
    }
    links
}

/// Turns reports into reaches.
///
/// Audited bodies grow by the pushes they can receive, and by
/// `knockback_reach` within reach of an unaudited entity.
/// Returns `None` when the tick needs serial execution or planning exceeds its budget.
#[must_use]
pub fn resolve(reports: Vec<EntityReach>, config: &EntityIslandsConfig) -> Option<Vec<TickReach>> {
    resolve_with(reports, config, lith::ISLAND_PLAN_LEAN.on())
}

/// [`resolve`] with `island_plan_lean` given (`lean`).
#[must_use]
pub fn resolve_with(
    reports: Vec<EntityReach>,
    config: &EntityIslandsConfig,
    lean: bool,
) -> Option<Vec<TickReach>> {
    if reports.iter().any(|report| match report {
        EntityReach::Audited(reach) => reach.global,
        EntityReach::Conservative(reach) => reach.global,
    }) {
        return None;
    }
    let mut budget = PlanningBudget::default();
    budget.spend(reports.len())?;
    let mut pushers = Grid::new(lean);
    let mut threats = Grid::new(lean);
    for report in &reports {
        if let EntityReach::Conservative(reach) = report {
            pushers.insert(pushers.boxes.len(), reach.body, &mut budget)?;
            threats.insert(threats.boxes.len(), reach.entities, &mut budget)?;
        }
    }
    let mut query = Query::new(reports.len());
    let mut reaches = Vec::with_capacity(reports.len());
    for report in reports {
        match report {
            EntityReach::Conservative(reach) => reaches.push(reach),
            EntityReach::Audited(audited) => {
                let mut count = 0;
                pushers.for_each_overlapping(
                    &mut query,
                    &audited.bounding_box,
                    &mut budget,
                    |_| count += 1,
                )?;
                let pushes = PUSH_SPEED * count as f64;
                let margin = pushes + config.knockback_reach.max(PUSH_SLACK);
                let probe = grown_body(&audited, (margin, margin));
                let mut threatened = false;
                threats
                    .for_each_overlapping(&mut query, &probe, &mut budget, |_| threatened = true)?;
                let extra = if threatened {
                    let distance = pushes + config.knockback_reach;
                    (distance, distance)
                } else if audited.tight_mob_contact {
                    // entity_push caps each horizontal component and never pushes upwards.
                    (PUSH_STRENGTH * count as f64, 0.0)
                } else {
                    (pushes, pushes)
                };
                let reach = finish(audited, extra);
                // Travel precedes pushing. Later audited turns can only change this body's
                // velocity for the next tick, so they do not grow its current movement bound.
                pushers.insert(pushers.boxes.len(), reach.body, &mut budget)?;
                reaches.push(reach);
            }
        }
    }
    Some(reaches)
}

/// Removes contact-write fallbacks that no writer can make necessary.
#[cfg(test)]
pub(crate) fn prune_block_writes(
    world: &World,
    reaches: &mut [TickReach],
    checks: &[BlockWriteCheck],
) -> Option<()> {
    prune_block_writes_with(world, reaches, checks, lith::ISLAND_PLAN_LEAN.on())
}

/// Removes contact-write fallbacks that no writer can make necessary, with `island_plan_lean`
/// given (`lean`).
pub(crate) fn prune_block_writes_with(
    world: &World,
    reaches: &mut [TickReach],
    checks: &[BlockWriteCheck],
    lean: bool,
) -> Option<()> {
    if reaches.iter().any(|reach| reach.global) {
        return Some(());
    }
    let mut budget = PlanningBudget::default();
    budget.spend(reaches.len())?;
    let mut candidates = Vec::new();
    let mut contacts = Grid::new(lean);
    let mut sections = FxHashMap::default();
    let mut active: Vec<bool> = reaches
        .iter()
        .map(|reach| reach.block_writes.is_some())
        .collect();
    for (slot, reach) in reaches.iter().enumerate() {
        if !active[slot] {
            continue;
        }
        let contact = match checks[slot] {
            BlockWriteCheck::Unconditional => continue,
            BlockWriteCheck::Contact | BlockWriteCheck::MobContact => reach.body,
        };
        let area = contact.expand_towards(0.0, -1.0, 0.0);
        let contact = BoundingBox::new(
            area.min_block_pos().0.to_f64(),
            area.max_block_pos().0.to_f64() + Vector3::new(1.0, 1.0, 1.0),
        );
        if contact_may_change_blocks(world, &contact, &mut sections)
            && (!matches!(checks[slot], BlockWriteCheck::MobContact)
                || mob_contact_changes_blocks(world, &contact, &mut budget)?)
        {
            continue;
        }
        active[slot] = false;
        contacts.insert(candidates.len(), contact, &mut budget)?;
        candidates.push(slot);
    }
    if candidates.is_empty() {
        return Some(());
    }
    let mut pending: VecDeque<_> = active
        .iter()
        .enumerate()
        .filter_map(|(slot, active)| active.then_some(slot))
        .collect();
    let mut query = Query::new(candidates.len());
    while let Some(slot) = pending.pop_front() {
        let Some(writes) = reaches[slot].block_writes else {
            continue;
        };
        contacts.for_each_overlapping(&mut query, &writes, &mut budget, |candidate| {
            let slot = candidates[candidate];
            if !active[slot] {
                active[slot] = true;
                pending.push_back(slot);
            }
        })?;
    }
    for slot in candidates {
        if !active[slot] {
            reaches[slot].block_writes = None;
        }
    }
    Some(())
}

fn contact_may_change_blocks(
    world: &World,
    contact: &BoundingBox,
    sections: &mut FxHashMap<(i32, i32, i32), bool>,
) -> bool {
    if [
        contact.min.x,
        contact.min.y,
        contact.min.z,
        contact.max.x,
        contact.max.y,
        contact.max.z,
    ]
    .iter()
    .any(|value| !value.is_finite())
    {
        return true;
    }
    let bottom = world.dimension.min_y;
    let top = bottom + world.dimension.height;
    let min_y = (contact.min.y as i32).max(bottom);
    let max_y = ((contact.max.y - 1.0) as i32).min(top - 1);
    if min_y > max_y {
        return false;
    }
    let min = [
        get_section_cord(contact.min.x as i32),
        get_section_cord(min_y),
        get_section_cord(contact.min.z as i32),
    ];
    let max = [
        get_section_cord((contact.max.x - 1.0) as i32),
        get_section_cord(max_y),
        get_section_cord((contact.max.z - 1.0) as i32),
    ];
    let volume = (0..3).fold(1i64, |volume, axis| {
        volume.saturating_mul(i64::from(max[axis]) - i64::from(min[axis]) + 1)
    });
    if volume > MAX_CONTACT_SECTIONS {
        return true;
    }
    for x in min[0]..=max[0] {
        for z in min[2]..=max[2] {
            for y in min[1]..=max[1] {
                if *sections.entry((x, y, z)).or_insert_with(|| {
                    contact_section_may_change_blocks(world, x, y, z).unwrap_or(true)
                }) {
                    return true;
                }
            }
        }
    }
    false
}

/// `None` when the chunk cannot be read now (callers count that as changing).
fn contact_section_may_change_blocks(world: &World, x: i32, y: i32, z: i32) -> Option<bool> {
    world.level.read_chunk_sync(&Vector2::new(x, z), |chunk| {
        let blocks = chunk
            .section
            .block_sections
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let index = y - get_section_cord(chunk.section.min_y);
        usize::try_from(index)
            .ok()
            .and_then(|index| blocks.get(index))
            .is_none_or(|palette| {
                palette.contains_matching(|state| {
                    let block = Block::from_state_id(state);
                    block.id == Block::END_GATEWAY.id || changes_on_contact(block)
                })
            })
    })
}

/// The section palette and the initial scan both cover more than the final swept box.
/// Missing data, portals and long tripwire updates need list order.
fn mob_contact_changes_blocks(
    world: &World,
    contact: &BoundingBox,
    budget: &mut PlanningBudget,
) -> Option<bool> {
    // The caller has already rounded out to whole blocks with an exclusive upper bound.
    let min = contact.min_block_pos().0;
    let max = contact.max.to_block_pos().0.add_raw(-1, -1, -1);
    let volume = cell_count(&(min.x..=max.x))?
        .checked_mul(cell_count(&(min.y..=max.y))?)?
        .checked_mul(cell_count(&(min.z..=max.z))?)?;
    if volume > MAX_CONTACT_BLOCKS {
        return None;
    }
    budget.spend(volume)?;
    let local = |lo: i32, hi: i32, section: i32| {
        let start = section * CHUNK_WIDTH as i32;
        (
            (lo.max(start) - start) as usize,
            ((hi - start) as usize).min(CHUNK_WIDTH - 1),
        )
    };
    let mut writes = false;
    for x in get_section_cord(min.x)..=get_section_cord(max.x) {
        for z in get_section_cord(min.z)..=get_section_cord(max.z) {
            let (changed, global) = world.level.read_chunk_sync(&Vector2::new(x, z), |chunk| {
                let mut changed = false;
                let mut global = false;
                chunk.section.visit_blocks_absolute_y(
                    local(min.x, max.x, x),
                    (min.y, max.y),
                    local(min.z, max.z, z),
                    |_, _, _, state| {
                        let Some(state) = state else {
                            global = true;
                            return;
                        };
                        let block = Block::from_state_id(state);
                        global |= block.id == Block::END_GATEWAY.id
                            || block.id == Block::END_PORTAL.id
                            || block.id == Block::NETHER_PORTAL.id
                            || block.id == Block::TRIPWIRE.id;
                        changed |= changes_on_contact(block);
                    },
                );
                (changed, global)
            })?;
            if global {
                return None;
            }
            writes |= changed;
        }
    }
    Some(writes)
}

fn grown_body(audited: &AuditedReach, extra: (f64, f64)) -> BoundingBox {
    let (horizontal, vertical) = audited.motion;
    audited.bounding_box.expand(
        horizontal + extra.0,
        vertical + extra.1,
        horizontal + extra.0,
    )
}

fn finish(audited: AuditedReach, extra: (f64, f64)) -> TickReach {
    let body = grown_body(&audited, extra);
    let around = |distance: f64| body.expand(distance, distance, distance);
    // Player pickup range in `World::tick`.
    let players = body.expand(
        audited.players.max(1.0),
        audited.players.max(0.5),
        audited.players.max(1.0),
    );
    let changes_blocks = audited.changes_blocks || extra.0.max(extra.1) > SCAN_SLACK;
    let block_writes = changes_blocks.then(|| around(BLOCK_UPDATE_REACH));
    let mut block_reads = around(if changes_blocks {
        audited.block_reads.max(BLOCK_UPDATE_REACH)
    } else {
        audited.block_reads
    });
    if let Some(route) = audited.route {
        block_reads = union(&block_reads, &route);
    }
    // Searches follow water columns down to the bottom of the world.
    block_reads.min.y = f64::NEG_INFINITY;
    block_reads.max.y = f64::INFINITY;
    TickReach {
        body,
        entities: around(audited.entities),
        players,
        block_reads,
        block_writes,
        global: audited.global,
        links: audited.links,
    }
}

const fn union(a: &BoundingBox, b: &BoundingBox) -> BoundingBox {
    BoundingBox::new(
        pumpkin_util::math::vector3::Vector3::new(
            a.min.x.min(b.min.x),
            a.min.y.min(b.min.y),
            a.min.z.min(b.min.z),
        ),
        pumpkin_util::math::vector3::Vector3::new(
            a.max.x.max(b.max.x),
            a.max.y.max(b.max.y),
            a.max.z.max(b.max.z),
        ),
    )
}

pub struct Islands {
    /// Node indices in list order.
    pub islands: Vec<Vec<usize>>,
    #[cfg(debug_assertions)]
    pub island_of: Arc<IslandMap>,
}

/// Island of each entity and player.
pub type IslandMap = FxHashMap<i32, usize>;

/// Splits `nodes` (ticking entities in list order) into islands. Idle entities and players only
/// connect islands.
/// Returns `None` when the tick needs serial execution or planning exceeds its budget.
#[must_use]
pub fn partition(
    nodes: &[(i32, TickReach)],
    idle_entities: &[(i32, BoundingBox)],
    players: &[(i32, BoundingBox)],
) -> Option<Islands> {
    partition_with(nodes, idle_entities, players, lith::ISLAND_PLAN_LEAN.on())
}

/// [`partition`] with `island_plan_lean` given (`lean`).
#[must_use]
pub fn partition_with(
    nodes: &[(i32, TickReach)],
    idle_entities: &[(i32, BoundingBox)],
    players: &[(i32, BoundingBox)],
    lean: bool,
) -> Option<Islands> {
    if nodes.iter().any(|(_, reach)| reach.global) {
        return None;
    }
    let mut budget = PlanningBudget::default();
    budget.spend(nodes.len())?;
    budget.spend(idle_entities.len())?;
    budget.spend(players.len())?;

    #[cfg(test)]
    let probe = crate::world::probe::span("part.grid");
    let mut sets = DisjointSets::new(nodes.len() + idle_entities.len() + players.len());
    let first_player = nodes.len() + idle_entities.len();
    // Every entity and player by id, in slot order (a later slot wins, as with inserts).
    let all_slots = || {
        let mut slots: FxHashMap<i32, usize> = FxHashMap::default();
        let ids = nodes
            .iter()
            .map(|(id, _)| *id)
            .chain(idle_entities.iter().map(|(id, _)| *id))
            .chain(players.iter().map(|(id, _)| *id));
        for (slot, id) in ids.enumerate() {
            slots.insert(id, slot);
        }
        slots
    };
    // Only links need the ids: the lean path builds the map at the first link.
    let mut slots: Option<FxHashMap<i32, usize>> = (!lean).then(all_slots);
    let bodies = nodes
        .iter()
        .map(|(_, reach)| reach.body)
        .chain(idle_entities.iter().map(|(_, body)| *body));
    let mut entity_grid = Grid::new(lean);
    for (slot, body) in bodies.enumerate() {
        entity_grid.insert(slot, body, &mut budget)?;
    }

    #[cfg(test)]
    drop(probe);
    #[cfg(test)]
    let probe = crate::world::probe::span("part.union");
    let mut query = Query::new(sets.len());
    for (slot, (_, reach)) in nodes.iter().enumerate() {
        entity_grid.union_overlapping(&mut sets, &mut query, slot, &reach.entities, &mut budget)?;
        budget.spend(players.len())?;
        for (offset, (_, body)) in players.iter().enumerate() {
            if overlaps(&reach.players, body) {
                sets.union(slot, first_player + offset);
            }
        }
        budget.spend(reach.links.len())?;
        if !reach.links.is_empty() {
            let slots = slots.get_or_insert_with(all_slots);
            for link in &reach.links {
                let other = *slots.entry(*link).or_insert_with(|| sets.push());
                sets.union(slot, other);
            }
        }
    }

    let writers: Vec<_> = nodes
        .iter()
        .enumerate()
        .filter_map(|(slot, (_, reach))| reach.block_writes.map(|writes| (slot, writes)))
        .collect();
    if !writers.is_empty() {
        let mut block_grid = Grid::new(lean);
        for (slot, (_, reach)) in nodes.iter().enumerate() {
            block_grid.insert(slot, reach.block_reads, &mut budget)?;
        }
        let mut query = Query::new(sets.len());
        for (slot, writes) in writers {
            block_grid.union_overlapping(&mut sets, &mut query, slot, &writes, &mut budget)?;
        }
    }

    #[cfg(test)]
    drop(probe);
    #[cfg(test)]
    let _probe = crate::world::probe::span("part.collect");
    let (islands, island_of_root) = group_islands(&mut sets, nodes.len(), lean);
    #[cfg(debug_assertions)]
    let island_of = slots
        .unwrap_or_else(all_slots)
        .into_iter()
        .filter_map(|(id, slot)| {
            island_of_root
                .get(sets.find(slot))
                .map(|island| (id, island))
        })
        .collect();
    #[cfg(not(debug_assertions))]
    let _ = island_of_root;
    Some(Islands {
        islands,
        #[cfg(debug_assertions)]
        island_of: Arc::new(island_of),
    })
}

/// The island of each root slot.
enum RootIslands {
    Map(FxHashMap<usize, usize>),
    /// Roots are slots, so the lean path indexes a vector (`usize::MAX`: none).
    Slots(Vec<usize>),
}

impl RootIslands {
    #[cfg_attr(
        not(debug_assertions),
        expect(dead_code, reason = "debug island map only")
    )]
    fn get(&self, root: usize) -> Option<usize> {
        match self {
            Self::Map(map) => map.get(&root).copied(),
            Self::Slots(slots) => slots
                .get(root)
                .copied()
                .filter(|island| *island != usize::MAX),
        }
    }
}

/// The first `count` slots grouped by their set, in slot order, islands in order of their
/// first slot.
fn group_islands(
    sets: &mut DisjointSets,
    count: usize,
    lean: bool,
) -> (Vec<Vec<usize>>, RootIslands) {
    let mut islands: Vec<Vec<usize>> = Vec::new();
    if lean {
        let mut by_root = vec![usize::MAX; sets.len()];
        for slot in 0..count {
            let root = sets.find(slot);
            if by_root[root] == usize::MAX {
                by_root[root] = islands.len();
                islands.push(Vec::new());
            }
            islands[by_root[root]].push(slot);
        }
        return (islands, RootIslands::Slots(by_root));
    }
    let mut island_of_root: FxHashMap<usize, usize> = FxHashMap::default();
    for slot in 0..count {
        let root = sets.find(slot);
        let island = *island_of_root.entry(root).or_insert_with(|| {
            islands.push(Vec::new());
            islands.len() - 1
        });
        islands[island].push(slot);
    }
    (islands, RootIslands::Map(island_of_root))
}

#[cfg(debug_assertions)]
thread_local! {
    static TICKING: std::cell::RefCell<Option<(i32, Arc<IslandMap>)>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(debug_assertions)]
static REPORTED_ESCAPES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Marks `entity_id` as ticking on this thread until [`leave`].
#[cfg(debug_assertions)]
pub fn enter(islands: &Islands, entity_id: i32) {
    TICKING.set(Some((entity_id, islands.island_of.clone())));
}

#[cfg(debug_assertions)]
pub fn leave() {
    TICKING.set(None);
}

/// Warns in debug builds when the ticking entity reaches `entity_id` in another island.
#[cfg_attr(
    not(debug_assertions),
    expect(
        clippy::missing_const_for_fn,
        reason = "The debug implementation accesses thread-local state"
    )
)]
pub fn check_reached(entity_id: i32) {
    #[cfg(debug_assertions)]
    {
        let escaped = TICKING.with_borrow(|ticking| {
            ticking.as_ref().and_then(|(ticking, island_of)| {
                let own = island_of.get(ticking)?;
                let other = island_of.get(&entity_id)?;
                (own != other).then_some(*ticking)
            })
        });
        if let Some(ticking) = escaped
            && REPORTED_ESCAPES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 20
        {
            tracing::warn!(
                "Entity {ticking} reached entity {entity_id} outside its tick island; its tick reach is too small"
            );
        }
    }
    #[cfg(not(debug_assertions))]
    let _ = entity_id;
}

/// Touching faces count as overlapping.
fn overlaps(a: &BoundingBox, b: &BoundingBox) -> bool {
    a.min.x <= b.max.x
        && a.max.x >= b.min.x
        && a.min.y <= b.max.y
        && a.max.y >= b.min.y
        && a.min.z <= b.max.z
        && a.max.z >= b.min.z
}

fn cells_of(min: f64, max: f64, size: f64) -> Option<std::ops::RangeInclusive<i32>> {
    if !min.is_finite() || !max.is_finite() || min > max {
        return None;
    }
    Some(((min / size).floor() as i32)..=((max / size).floor() as i32))
}

fn cell_count(range: &std::ops::RangeInclusive<i32>) -> Option<usize> {
    usize::try_from(i64::from(*range.end()) - i64::from(*range.start()) + 1).ok()
}

struct Cell {
    members: Vec<usize>,
    lowest_top: f64,
    highest_bottom: f64,
    /// Every member is already in one set.
    merged: bool,
}

/// Boxes bucketed by column. Slots are inserted in order from zero.
#[derive(Default)]
struct Grid {
    refined: bool,
    small_cells: FxHashMap<(i32, i32), Cell>,
    cells: FxHashMap<(i32, i32), Cell>,
    boxes: Vec<BoundingBox>,
    /// Lean planning: the buffers come from and go back to this thread's pool, and emptied
    /// member lists are kept for new cells.
    lean: bool,
    spare: Vec<Vec<usize>>,
}

/// Grids kept per thread by lean planning; a few per pass, so a few are enough.
const GRID_POOL_SIZE: usize = 8;
/// Larger buffers are freed instead of kept.
const GRID_POOL_MAX_BOXES: usize = 1 << 16;
/// A grid whose cell maps grew past this many cells is freed instead of kept (one very dense
/// or spread pass must not pin its maps on a worker for good).
const GRID_POOL_MAX_CELLS: usize = 8192;
/// Spare member lists a pooled grid keeps at most; their capacity counts too.
const GRID_POOL_MAX_SPARE: usize = 4096;
const GRID_POOL_MAX_SPARE_SLOTS: usize = 1 << 16;

thread_local! {
    static GRID_POOL: RefCell<Vec<Grid>> = const { RefCell::new(Vec::new()) };
}

impl Drop for Grid {
    fn drop(&mut self) {
        if !self.lean
            || self.boxes.capacity() > GRID_POOL_MAX_BOXES
            || self.cells.capacity() + self.small_cells.capacity() > GRID_POOL_MAX_CELLS
        {
            return;
        }
        let mut grid = Self {
            refined: false,
            small_cells: std::mem::take(&mut self.small_cells),
            cells: std::mem::take(&mut self.cells),
            boxes: std::mem::take(&mut self.boxes),
            lean: false,
            spare: std::mem::take(&mut self.spare),
        };
        grid.recycle_cells();
        grid.boxes.clear();
        // A bounded set of spares, by count and by their summed capacity.
        grid.spare.truncate(GRID_POOL_MAX_SPARE);
        let mut kept = 0usize;
        grid.spare.retain(|members| {
            kept += members.capacity();
            kept <= GRID_POOL_MAX_SPARE_SLOTS
        });
        // `try_with`: a thread that is ending drops its grids without a pool.
        let _ = GRID_POOL.try_with(|pool| {
            let mut pool = pool.borrow_mut();
            if pool.len() < GRID_POOL_SIZE {
                pool.push(grid);
            }
        });
    }
}

impl Grid {
    /// An empty grid; a lean one reuses buffers of an earlier pass on this thread.
    fn new(lean: bool) -> Self {
        if !lean {
            return Self::default();
        }
        let mut grid = GRID_POOL
            .try_with(|pool| pool.borrow_mut().pop())
            .ok()
            .flatten()
            .unwrap_or_default();
        grid.lean = true;
        grid
    }

    /// Empties both cell maps and keeps their member lists as spares.
    fn recycle_cells(&mut self) {
        for (_, cell) in self.small_cells.drain().chain(self.cells.drain()) {
            let mut members = cell.members;
            members.clear();
            self.spare.push(members);
        }
    }

    fn insert(
        &mut self,
        slot: usize,
        area: BoundingBox,
        budget: &mut PlanningBudget,
    ) -> Option<()> {
        debug_assert_eq!(slot, self.boxes.len());
        self.insert_cells(slot, area, budget)?;
        self.boxes.push(area);
        if !self.refined
            && !self.cells.is_empty()
            && self.boxes.len() / MIN_COLUMN_DENSITY >= self.cells.len()
        {
            // Sparse grids retain the cheaper coarse-only query path.
            self.refined = true;
            if self.lean {
                for (_, cell) in self.cells.drain() {
                    let mut members = cell.members;
                    members.clear();
                    self.spare.push(members);
                }
            } else {
                self.cells.clear();
            }
            for slot in 0..self.boxes.len() {
                self.insert_cells(slot, self.boxes[slot], budget)?;
            }
        }
        Some(())
    }

    fn insert_cells(
        &mut self,
        slot: usize,
        area: BoundingBox,
        budget: &mut PlanningBudget,
    ) -> Option<()> {
        let (cells, size) = if self.refined
            && area.max.x - area.min.x <= SMALL_CELL_SIZE
            && area.max.z - area.min.z <= SMALL_CELL_SIZE
        {
            (&mut self.small_cells, SMALL_CELL_SIZE)
        } else {
            (&mut self.cells, CELL_SIZE)
        };
        let spare = &mut self.spare;
        let [xs, zs] = budget.cells(&area, size)?;
        for x in xs {
            for z in zs.clone() {
                let cell = cells.entry((x, z)).or_insert_with(|| Cell {
                    members: spare.pop().unwrap_or_default(),
                    lowest_top: f64::INFINITY,
                    highest_bottom: f64::NEG_INFINITY,
                    merged: false,
                });
                cell.members.push(slot);
                cell.lowest_top = cell.lowest_top.min(area.max.y);
                cell.highest_bottom = cell.highest_bottom.max(area.min.y);
            }
        }
        Some(())
    }

    fn for_each_overlapping(
        &self,
        query: &mut Query,
        area: &BoundingBox,
        budget: &mut PlanningBudget,
        mut visit: impl FnMut(usize),
    ) -> Option<()> {
        query.next();
        for (cells, size) in [
            (&self.small_cells, SMALL_CELL_SIZE),
            (&self.cells, CELL_SIZE),
        ] {
            if cells.is_empty() {
                continue;
            }
            let [xs, zs] = budget.cells(area, size)?;
            for x in xs {
                for z in zs.clone() {
                    if let Some(cell) = cells.get(&(x, z)) {
                        budget.spend(cell.members.len())?;
                        for &member in &cell.members {
                            if query.visit(member) && overlaps(area, &self.boxes[member]) {
                                visit(member);
                            }
                        }
                    }
                }
            }
        }
        Some(())
    }

    fn union_overlapping(
        &mut self,
        sets: &mut DisjointSets,
        query: &mut Query,
        slot: usize,
        area: &BoundingBox,
        budget: &mut PlanningBudget,
    ) -> Option<()> {
        query.next();
        for (cells, size) in [
            (&mut self.small_cells, SMALL_CELL_SIZE),
            (&mut self.cells, CELL_SIZE),
        ] {
            if cells.is_empty() {
                continue;
            }
            let [xs, zs] = budget.cells(area, size)?;
            for x in xs {
                for z in zs.clone() {
                    let Some(cell) = cells.get_mut(&(x, z)) else {
                        continue;
                    };
                    let (min_x, min_z) = (f64::from(x) * size, f64::from(z) * size);
                    // `area` spans the column and every member's height, so all members overlap it.
                    let covered = area.min.x <= min_x
                        && area.max.x >= min_x + size
                        && area.min.z <= min_z
                        && area.max.z >= min_z + size
                        && area.min.y <= cell.lowest_top
                        && area.max.y >= cell.highest_bottom;
                    if covered {
                        if cell.merged {
                            budget.spend(1)?;
                            sets.union(slot, cell.members[0]);
                        } else {
                            budget.spend(cell.members.len())?;
                            for &member in &cell.members {
                                sets.union(slot, member);
                            }
                            cell.merged = true;
                        }
                        continue;
                    }
                    budget.spend(cell.members.len())?;
                    for &member in &cell.members {
                        if query.visit(member) && overlaps(area, &self.boxes[member]) {
                            sets.union(slot, member);
                        }
                    }
                }
            }
        }
        Some(())
    }
}

/// Visits each member once per query.
struct Query {
    stamps: Vec<u32>,
    current: u32,
}

impl Query {
    fn new(len: usize) -> Self {
        Self {
            stamps: vec![0; len],
            current: 0,
        }
    }

    const fn next(&mut self) {
        self.current += 1;
    }

    fn visit(&mut self, member: usize) -> bool {
        let stamp = &mut self.stamps[member];
        let first = *stamp != self.current;
        *stamp = self.current;
        first
    }
}

struct DisjointSets {
    parent: Vec<usize>,
}

impl DisjointSets {
    fn new(len: usize) -> Self {
        Self {
            parent: (0..len).collect(),
        }
    }

    const fn len(&self) -> usize {
        self.parent.len()
    }

    fn push(&mut self) -> usize {
        self.parent.push(self.parent.len());
        self.parent.len() - 1
    }

    fn find(&mut self, mut index: usize) -> usize {
        while self.parent[index] != index {
            self.parent[index] = self.parent[self.parent[index]];
            index = self.parent[index];
        }
        index
    }

    fn union(&mut self, a: usize, b: usize) {
        let a = self.find(a);
        let b = self.find(b);
        if a != b {
            // Keep the lower index as root so it does not depend on union order.
            self.parent[a.max(b)] = a.min(b);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pumpkin_util::math::vector3::Vector3;

    #[test]
    fn serial_schedule_retries_after_twenty_ticks_or_a_count_change() {
        let mut schedule = Schedule::default();
        assert!(!schedule.should_plan(1));
        assert!(schedule.should_plan(64));
        assert!(!schedule.record_plan(64));
        for _ in 0..19 {
            assert!(!schedule.should_plan(64));
        }
        assert!(schedule.should_plan(64));
        assert!(!schedule.record_plan(48));
        assert!(!schedule.should_plan(64));
        assert!(schedule.should_plan(65));
        assert!(!schedule.record_plan(49));
        assert!(!schedule.should_plan(65));
        assert!(schedule.should_plan(66));
        assert!(schedule.record_plan(32));
        assert!(schedule.should_plan(66));
        assert!(schedule.should_plan(66));
        assert!(!schedule.should_plan(1));
        assert!(!schedule.should_plan(1));
        assert!(schedule.should_plan(65));
        assert!(schedule.record_plan(48));
        assert!(schedule.should_plan(65));
    }

    #[expect(
        clippy::expect_used,
        reason = "Ordinary fixtures must fit the planning budget."
    )]
    fn islands(
        nodes: &[(i32, TickReach)],
        idle_entities: &[(i32, BoundingBox)],
        players: &[(i32, BoundingBox)],
    ) -> Vec<Vec<usize>> {
        partition(nodes, idle_entities, players)
            .expect("ordinary fixture exceeded the planning budget")
            .islands
    }

    /// Every field of a resolved reach, for comparing reaches.
    type ReachFacts = ([[f64; 6]; 4], Option<[f64; 6]>, bool, Vec<i32>);

    fn reach_facts(reach: &TickReach) -> ReachFacts {
        let corners = |b: &BoundingBox| [b.min.x, b.min.y, b.min.z, b.max.x, b.max.y, b.max.z];
        (
            [
                corners(&reach.body),
                corners(&reach.entities),
                corners(&reach.players),
                corners(&reach.block_reads),
            ],
            reach.block_writes.as_ref().map(corners),
            reach.global,
            reach.links.clone(),
        )
    }

    /// `island_plan_lean` gives the same reaches and islands, in the same order, as the plain
    /// planning: random crowds of audited and unaudited entities with links, idle entities and
    /// players, dense enough to refine the grids, planned several times on one thread so the
    /// lean path reuses pooled buffers.
    #[test]
    #[expect(
        clippy::expect_used,
        reason = "ordinary fixtures fit the resolve budget"
    )]
    fn lean_planning_matches_the_plain_planning() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move |bound: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % bound
        };
        let config = EntityIslandsConfig::default();
        let mut compared = 0;
        for round in 0..40 {
            let count = 20 + next(400) as usize;
            let spread = 4.0 + next(60) as f64;
            let mut reports = Vec::new();
            let mut ids = Vec::new();
            for slot in 0..count {
                let x = next(10_000) as f64 / 10_000.0 * spread;
                let z = next(10_000) as f64 / 10_000.0 * spread;
                let body = BoundingBox::new(
                    Vector3::new(x, 64.0, z),
                    Vector3::new(x + 0.25, 64.25, z + 0.25),
                );
                let id = slot as i32 * 3 + 7;
                let links = if next(8) == 0 {
                    vec![
                        (next(count as u64) as i32) * 3 + 7,
                        100_000 + next(5) as i32,
                    ]
                } else {
                    Vec::new()
                };
                ids.push(id);
                reports.push(if next(5) == 0 {
                    (false, body, links, next(20) as f64 / 4.0)
                } else {
                    (true, body, links, next(10) as f64 / 10.0)
                });
            }
            let idle: Vec<_> = (0..next(30))
                .map(|n| {
                    let x = next(1000) as f64 / 1000.0 * spread;
                    (1_000_000 + n as i32, cube(x, 0.6))
                })
                .collect();
            let players: Vec<_> = (0..next(3))
                .map(|n| {
                    (
                        2_000_000 + n as i32,
                        cube(next(1000) as f64 / 1000.0 * spread, 0.6),
                    )
                })
                .collect();
            let plan = |lean: bool| {
                let made: Vec<EntityReach> = reports
                    .iter()
                    .map(|(audited, body, links, motion)| {
                        if *audited {
                            EntityReach::Audited(AuditedReach {
                                bounding_box: *body,
                                motion: (*motion, *motion),
                                entities: 0.5,
                                players: 0.0,
                                block_reads: 1.0,
                                route: None,
                                changes_blocks: *motion > 0.7,
                                tight_mob_contact: false,
                                global: false,
                                links: links.clone(),
                            })
                        } else {
                            EntityReach::Conservative(TickReach::conservative(
                                body,
                                *motion,
                                links.clone(),
                            ))
                        }
                    })
                    .collect();
                let reaches = resolve_with(made, &config, lean).expect("fits the budget");
                let nodes: Vec<_> = ids.iter().copied().zip(reaches).collect();
                let facts: Vec<_> = nodes.iter().map(|(_, reach)| reach_facts(reach)).collect();
                // The densest rounds exceed the partition budget: both paths must fall back
                // alike, and enough rounds must give islands to compare (counted below).
                let islands =
                    partition_with(&nodes, &idle, &players, lean).map(|islands| islands.islands);
                (facts, islands)
            };
            let plain = plan(false);
            compared += usize::from(plain.1.is_some());
            for _ in 0..2 {
                let lean = plan(true);
                assert_eq!(plain.0, lean.0, "round {round}: reaches differ");
                assert_eq!(plain.1, lean.1, "round {round}: islands differ");
            }
        }
        assert!(
            compared >= 10,
            "only {compared} of 40 rounds fit the partition budget"
        );
    }

    fn cube(x: f64, size: f64) -> BoundingBox {
        BoundingBox::new(
            Vector3::new(x, 64.0, 0.0),
            Vector3::new(x + size, 64.0 + size, size),
        )
    }

    fn node(id: i32, x: f64, range: f64) -> (i32, TickReach) {
        let body = cube(x, 1.0);
        let area = body.expand(range, range, range);
        (
            id,
            TickReach {
                body,
                entities: area,
                players: area,
                block_reads: body,
                block_writes: None,
                global: false,
                links: Vec::new(),
            },
        )
    }

    #[test]
    fn incremental_grid_queries_match_all_inserted_boxes() -> Result<(), &'static str> {
        let mut grid = Grid::default();
        let mut query = Query::new(128);
        let mut budget = PlanningBudget::default();
        for slot in 0..128 {
            let min = if slot < 32 {
                Vector3::new(
                    f64::from(slot % 8) * 0.5 - 8.0,
                    f64::from(slot % 3) * 16.0,
                    f64::from(slot / 8) * 0.5 - 8.0,
                )
            } else {
                Vector3::new(
                    f64::from(slot % 19) * 4.0 - 36.0,
                    f64::from(slot % 5) * 16.0,
                    f64::from(slot / 19) * 4.0 - 16.0,
                )
            };
            let size = if slot == 0 {
                4.25
            } else if slot < 32 {
                0.25
            } else {
                [0.0, 0.25, 4.0, 4.25, 17.0][slot as usize % 5]
            };
            let mut body = BoundingBox::new(min, min + Vector3::new(size, 2.0, size));
            if slot % 9 == 0 {
                body.min.y = f64::NEG_INFINITY;
                body.max.y = f64::INFINITY;
            }
            grid.insert(slot as usize, body, &mut budget)
                .ok_or("grid budget exhausted")?;
            for area in [body, body.expand(16.0, 0.0, 16.0)] {
                let expected: Vec<_> = grid
                    .boxes
                    .iter()
                    .enumerate()
                    .filter_map(|(slot, body)| overlaps(&area, body).then_some(slot))
                    .collect();
                let mut found = Vec::new();
                grid.for_each_overlapping(&mut query, &area, &mut budget, |slot| found.push(slot))
                    .ok_or("query budget exhausted")?;
                found.sort_unstable();
                assert_eq!(found, expected);
            }
        }
        Ok(())
    }

    #[test]
    fn partition_matches_pairwise_connected_components() {
        use rand::{RngExt, SeedableRng, rngs::StdRng};

        fn bounds(random: &mut StdRng) -> BoundingBox {
            let min = Vector3::new(
                f64::from(random.random_range(-16..16)) * 4.0,
                f64::from(random.random_range(-4..4)) * 16.0,
                f64::from(random.random_range(-16..16)) * 4.0,
            );
            let size = [0.25, 4.0, 4.25, 16.0, 32.0][random.random_range(0..5)];
            BoundingBox::new(min, min + Vector3::new(size, 2.0, size))
        }

        let mut random = StdRng::seed_from_u64(42);
        for _ in 0..32 {
            let nodes: Vec<_> = (0..64)
                .map(|id| {
                    let body = if id < 48 {
                        let min = Vector3::new(
                            f64::from(id % 6) * 0.5,
                            f64::from(id / 24) * 16.0,
                            f64::from(id / 6) * 0.5,
                        );
                        BoundingBox::new(min, min + Vector3::new(0.25, 2.0, 0.25))
                    } else {
                        bounds(&mut random)
                    };
                    let mut reads = bounds(&mut random);
                    reads.min.y = f64::NEG_INFINITY;
                    reads.max.y = f64::INFINITY;
                    (
                        id,
                        TickReach {
                            body,
                            entities: body.expand(0.5, 0.5, 0.5),
                            players: body.expand(4.0, 4.0, 4.0),
                            block_reads: reads,
                            block_writes: (id % 4 == 0).then(|| bounds(&mut random)),
                            global: false,
                            links: if id % 7 == 0 { vec![1000] } else { Vec::new() },
                        },
                    )
                })
                .collect();
            let idle: Vec<_> = (100..104).map(|id| (id, bounds(&mut random))).collect();
            let players: Vec<_> = (200..203).map(|id| (id, bounds(&mut random))).collect();
            let bodies: Vec<_> = nodes
                .iter()
                .map(|(id, reach)| (*id, reach.body))
                .chain(idle.iter().copied())
                .chain(players.iter().copied())
                .collect();
            // The extra vertex represents an external link shared by several nodes.
            let mut edges = vec![vec![false; bodies.len() + 1]; bodies.len() + 1];
            for (slot, (_, reach)) in nodes.iter().enumerate() {
                for (other, (_, body)) in bodies.iter().enumerate() {
                    let area = if other < nodes.len() + idle.len() {
                        &reach.entities
                    } else {
                        &reach.players
                    };
                    if overlaps(area, body) {
                        edges[slot][other] = true;
                        edges[other][slot] = true;
                    }
                }
                if !reach.links.is_empty() {
                    edges[slot][bodies.len()] = true;
                    edges[bodies.len()][slot] = true;
                }
                if let Some(writes) = reach.block_writes {
                    for (other, (_, reader)) in nodes.iter().enumerate() {
                        if overlaps(&writes, &reader.block_reads) {
                            edges[slot][other] = true;
                            edges[other][slot] = true;
                        }
                    }
                }
            }
            let mut visited = vec![false; edges.len()];
            let mut expected = Vec::new();
            for start in 0..nodes.len() {
                if visited[start] {
                    continue;
                }
                let mut pending = VecDeque::from([start]);
                let mut component = Vec::new();
                visited[start] = true;
                while let Some(slot) = pending.pop_front() {
                    if slot < nodes.len() {
                        component.push(slot);
                    }
                    for (other, connected) in edges[slot].iter().enumerate() {
                        if *connected && !visited[other] {
                            visited[other] = true;
                            pending.push_back(other);
                        }
                    }
                }
                component.sort_unstable();
                expected.push(component);
            }
            assert_eq!(islands(&nodes, &idle, &players), expected);
        }
    }

    #[test]
    fn entities_out_of_reach_tick_apart_in_original_order() {
        let nodes = [
            node(10, 0.0, 0.5),
            node(11, 100.0, 0.5),
            node(12, 1.5, 0.5),
            node(13, 200.0, 0.5),
        ];
        assert_eq!(islands(&nodes, &[], &[]), [vec![0, 2], vec![1], vec![3]]);
    }

    #[test]
    fn one_sided_reach_joins_both_entities() {
        let nodes = [node(10, 0.0, 30.0), node(11, 25.0, 0.0)];
        assert_eq!(islands(&nodes, &[], &[]), [vec![0, 1]]);
    }

    #[tokio::test]
    async fn detonating_tnt_preserves_world_tick_order() -> Result<(), Box<dyn std::error::Error>> {
        use crate::entity::{Entity, tnt::TNTEntity};
        use pumpkin_nbt::compound::NbtCompound;

        let folder = tempfile::tempdir()?;
        let world = crate::entity::ai::test_support::world(&folder);
        let tnt = TNTEntity::new(
            Entity::new(
                world.clone(),
                Vector3::new(0.0, 64.0, 0.0),
                &EntityType::TNT,
            ),
            TNTEntity::DEFAULT_POWER,
            TNTEntity::DEFAULT_FUSE,
        );
        let config = EntityIslandsConfig::default();
        for fuse in [2, 1, 0] {
            let mut nbt = NbtCompound::new();
            nbt.put_short("fuse", fuse);
            nbt.put_float("explosion_power", 128.0);
            tnt.read_custom_nbt(&nbt);
            let reaches = resolve(vec![EntityReach::of(&tnt, &config)], &config);
            if fuse <= 1 {
                assert!(reaches.is_none());
                continue;
            }
            let reaches = reaches.ok_or("unexpected serial fallback")?;
            let nodes = [
                (tnt.get_entity().entity_id, reaches[0].clone()),
                node(-1, 150.0, 0.0),
                node(-2, 400.0, 0.0),
            ];
            assert_eq!(islands(&nodes, &[], &[]), [vec![0], vec![1], vec![2]]);
        }
        world.level.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn unaudited_living_motion_joins_entities_at_the_destination()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::entity::{Entity, mob::zombie::zombie::ZombieEntity};

        let folder = tempfile::tempdir()?;
        let world = crate::entity::ai::test_support::world(&folder);
        let zombie = ZombieEntity::new(Entity::new(
            world.clone(),
            Vector3::new(0.0, 64.0, 0.0),
            &EntityType::ZOMBIE,
        ));
        assert!(zombie.audited_reach().is_none());
        let config = EntityIslandsConfig::default();
        for speed in [0.0, -96.0, 96.0] {
            zombie
                .get_entity()
                .velocity
                .store(Vector3::new(speed, 0.0, 0.0));
            let reaches = resolve(vec![EntityReach::of(zombie.as_ref(), &config)], &config)
                .ok_or("unexpected serial fallback")?;
            let nodes = [
                (zombie.get_entity().entity_id, reaches[0].clone()),
                node(-1, 96.0, 0.0),
                node(-2, -96.0, 0.0),
            ];
            if speed == 0.0 {
                assert_eq!(islands(&nodes, &[], &[]), [vec![0], vec![1], vec![2]]);
            } else {
                let destination = if speed > 0.0 { 1 } else { 2 };
                assert!(islands(&nodes, &[], &[])[0].contains(&destination));
            }
        }
        world.level.shutdown().await;
        Ok(())
    }

    #[test]
    fn cells_covered_by_a_large_reach_still_respect_height() {
        let mut low = node(10, 0.0, 0.0);
        low.1.body = BoundingBox::new(Vector3::new(1.0, 0.0, 1.0), Vector3::new(2.0, 1.0, 2.0));
        let mut wide = node(11, 40.0, 0.0);
        wide.1.entities = BoundingBox::new(
            Vector3::new(-64.0, 60.0, -64.0),
            Vector3::new(64.0, 70.0, 64.0),
        );
        assert_eq!(islands(&[low, wide], &[], &[]), [vec![0], vec![1]]);
    }

    #[test]
    fn idle_entities_players_and_links_bridge_islands() {
        let nodes = [node(10, 0.0, 1.0), node(11, 4.0, 1.0)];
        assert_eq!(islands(&nodes, &[], &[]), [vec![0], vec![1]]);
        assert_eq!(islands(&nodes, &[(20, cube(2.0, 1.0))], &[]), [vec![0, 1]]);
        assert_eq!(islands(&nodes, &[], &[(30, cube(2.0, 1.0))]), [vec![0, 1]]);
        let mut linked = nodes;
        linked[0].1.links.push(40);
        linked[1].1.links.push(40);
        assert_eq!(islands(&linked, &[], &[]), [vec![0, 1]]);
    }

    #[test]
    fn block_changes_join_entities_reading_those_blocks() {
        let mut nodes = [node(10, 0.0, 0.0), node(11, 30.0, 0.0)];
        assert_eq!(islands(&nodes, &[], &[]), [vec![0], vec![1]]);
        nodes[0].1.block_writes = Some(nodes[0].1.body.expand(17.0, 17.0, 17.0));
        nodes[1].1.block_reads = nodes[1].1.body.expand(10.0, 10.0, 10.0);
        assert_eq!(islands(&nodes, &[], &[]), [vec![0], vec![1]]);
        nodes[1].1.block_reads = nodes[1].1.body.expand(15.0, 15.0, 15.0);
        assert_eq!(islands(&nodes, &[], &[]), [vec![0, 1]]);
    }

    #[test]
    fn a_global_entity_serializes_the_tick() {
        let mut nodes = [node(10, 0.0, 0.0), node(11, 300.0, 0.0)];
        nodes[1].1.global = true;
        assert!(partition(&nodes, &[], &[]).is_none());
    }

    fn assert_box(actual: &BoundingBox, expected: &BoundingBox) {
        assert_eq!((actual.min, actual.max), (expected.min, expected.max));
    }

    fn audited(x: f64) -> EntityReach {
        EntityReach::Audited(AuditedReach {
            bounding_box: cube(x, 1.0),
            motion: (0.25, 0.5),
            entities: 0.0,
            players: 0.0,
            block_reads: 0.0,
            route: None,
            changes_blocks: false,
            tight_mob_contact: false,
            global: false,
            links: Vec::new(),
        })
    }

    #[tokio::test]
    async fn crowded_pens_with_a_four_block_gap_tick_apart()
    -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let world = crate::entity::ai::test_support::world(&folder);
        for x in -1..=2 {
            for z in -1..=0 {
                world.level.loaded_chunks.insert(
                    Vector2::new(x, z),
                    pumpkin_world::chunk::ChunkData::empty_sync(x, z),
                );
            }
        }
        let plan = |tight| {
            let mut reports = Vec::new();
            for pen in 0..8 {
                for _ in 0..32 {
                    let mut report = audited(f64::from(pen * 5));
                    if let EntityReach::Audited(mob) = &mut report {
                        mob.tight_mob_contact = tight;
                    }
                    reports.push(report);
                }
            }
            let mut reaches = resolve(reports, &EntityIslandsConfig::default())?;
            let check = if tight {
                BlockWriteCheck::MobContact
            } else {
                BlockWriteCheck::Contact
            };
            prune_block_writes(&world, &mut reaches, &[check; 256])?;
            let nodes: Vec<_> = (0..).zip(reaches).collect();
            Some(islands(&nodes, &[], &[]))
        };
        assert_eq!(plan(false).ok_or("plain plan failed")?.len(), 1);
        let groups = plan(true).ok_or("tight plan failed")?;
        assert_eq!(groups.len(), 8);
        assert!(groups.iter().all(|group| group.len() == 32));
        world.level.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn moving_cows_join_at_contact_and_at_a_reachable_plate()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::entity::{Entity, passive::cow::CowEntity};

        let folder = tempfile::tempdir()?;
        let world = crate::entity::ai::test_support::world(&folder);
        for x in 0..=1 {
            world.level.loaded_chunks.insert(
                Vector2::new(x, 0),
                pumpkin_world::chunk::ChunkData::empty_sync(x, 0),
            );
        }
        let cow = |x| {
            CowEntity::new(Entity::new(
                world.clone(),
                Vector3::new(x, 64.0, 8.5),
                &EntityType::COW,
            ))
        };
        let first = cow(14.0);
        let config = EntityIslandsConfig::default();
        let plan = |x, speed| {
            first
                .get_entity()
                .velocity
                .store(Vector3::new(speed, 0.0, 0.0));
            let cows = [first.clone(), cow(x)];
            let reports: Vec<_> = cows
                .iter()
                .map(|cow| EntityReach::of(cow.as_ref(), &config))
                .collect();
            let checks: Vec<_> = reports
                .iter()
                .zip(&cows)
                .map(|(report, cow)| report.block_write_check(cow.as_ref()))
                .collect();
            let mut reaches = resolve(reports, &config)?;
            prune_block_writes(&world, &mut reaches, &checks)?;
            let nodes: Vec<_> = (0..).zip(reaches).collect();
            Some(islands(&nodes, &[], &[]))
        };
        assert_eq!(plan(17.0, 0.0), Some(vec![vec![0], vec![1]]));
        assert_eq!(plan(17.0, 2.5), Some(vec![vec![0, 1]]));
        let chunk = world
            .level
            .read_chunk_sync(&Vector2::new(1, 0), Clone::clone)
            .ok_or("missing chunk")?;
        chunk.set_block_absolute_y(0, 63, 8, Block::STONE_PRESSURE_PLATE.default_state.id);
        assert_eq!(plan(22.0, 1.0), Some(vec![vec![0], vec![1]]));
        assert_eq!(plan(22.0, 2.0), Some(vec![vec![0, 1]]));
        chunk.set_block_absolute_y(0, 63, 8, Block::TRIPWIRE.default_state.id);
        assert!(plan(22.0, 2.0).is_none());
        world.level.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn launched_tnt_joins_the_whole_flight_path() -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let world = crate::entity::ai::test_support::world(&folder);
        let tnt = TNTEntity::new(
            crate::entity::Entity::new(
                world.clone(),
                Vector3::new(0.0, 64.0, 0.0),
                &EntityType::TNT,
            ),
            TNTEntity::DEFAULT_POWER,
            TNTEntity::DEFAULT_FUSE,
        );
        tnt.get_entity()
            .velocity
            .store(Vector3::new(96.0, 0.0, 0.0));
        let config = EntityIslandsConfig::default();
        let reports = vec![
            EntityReach::of(&tnt, &config),
            audited(32.0),
            audited(64.0),
            audited(96.0),
            audited(200.0),
        ];
        let nodes: Vec<_> = (0..)
            .zip(resolve(reports, &config).ok_or("unexpected serial fallback")?)
            .collect();
        assert_eq!(islands(&nodes, &[], &[]), [vec![0, 1, 2, 3], vec![4]]);
        world.level.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn large_contact_scans_request_serial_ticking() -> Result<(), Box<dyn std::error::Error>>
    {
        let folder = tempfile::tempdir()?;
        let world = crate::entity::ai::test_support::world(&folder);
        let EntityReach::Audited(mut reach) = audited(0.0) else {
            return Err("expected audited reach".into());
        };
        for motion in [8.0, f64::INFINITY, f64::NAN] {
            reach.motion = (motion, motion);
            reach.global = false;
            reach.scan_contact_blocks(&world);
            assert!(reach.global);
            assert!(
                resolve(
                    vec![EntityReach::Audited(reach.clone())],
                    &EntityIslandsConfig::default()
                )
                .is_none()
            );
        }
        world.level.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn large_follow_ranges_exhaust_planning_without_changing_attributes()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::entity::{
            Entity,
            mob::{Mob, zombie::zombie::ZombieEntity},
        };

        let folder = tempfile::tempdir()?;
        let world = crate::entity::ai::test_support::world(&folder);
        let zombie = ZombieEntity::new(Entity::new(
            world.clone(),
            Vector3::new(0.0, 64.0, 0.0),
            &EntityType::ZOMBIE,
        ));
        zombie
            .get_mob_entity()
            .living_entity
            .set_attribute_base(&Attributes::FOLLOW_RANGE, 1000.0);
        let config = EntityIslandsConfig::default();
        let reports = (0..16)
            .map(|_| EntityReach::of(zombie.as_ref(), &config))
            .collect();
        assert!(resolve(reports, &config).is_none());
        assert_eq!(
            zombie
                .get_mob_entity()
                .living_entity
                .get_attribute_value(&Attributes::FOLLOW_RANGE),
            1000.0
        );
        world.level.shutdown().await;
        Ok(())
    }

    #[test]
    fn broad_queries_exhaust_the_budget_without_clipping_the_query() -> Result<(), &'static str> {
        let mut grid = Grid::default();
        let mut budget = PlanningBudget::default();
        for slot in 0..64 {
            grid.insert(slot, cube((slot % 8) as f64 * 0.5, 0.25), &mut budget)
                .ok_or("insertion refused")?;
        }
        grid.insert(64, cube(900.0, 1.0), &mut budget)
            .ok_or("distant insertion refused")?;
        assert!(grid.refined);
        let mut query = Query::new(65);
        let area = cube(0.0, 1.0).expand(1000.0, 0.0, 1000.0);
        let mut found = Vec::new();
        grid.for_each_overlapping(&mut query, &area, &mut budget, |slot| found.push(slot))
            .ok_or("first query refused")?;
        found.sort_unstable();
        assert_eq!(found, (0..65).collect::<Vec<_>>());
        assert!(
            grid.for_each_overlapping(&mut query, &area, &mut budget, |_| {})
                .is_none()
        );
        Ok(())
    }

    #[test]
    fn oversized_and_nonfinite_partition_bounds_request_serial_ticking() {
        for bound in [1.0e20, f64::INFINITY, f64::NAN] {
            let mut nodes = [node(0, 0.0, 0.0), node(1, 20.0, 0.0)];
            nodes[0].1.entities = nodes[0].1.entities.expand(bound, 0.0, bound);
            assert!(partition(&nodes, &[], &[]).is_none());
            nodes[0].1.entities = nodes[0].1.body;
            nodes[0].1.block_reads = nodes[0].1.body.expand(bound, 0.0, bound);
            nodes[1].1.block_writes = Some(nodes[1].1.body);
            assert!(partition(&nodes, &[], &[]).is_none());
        }
        let nodes: Vec<_> = (0..2000)
            .map(|id| node(id, f64::from(id) * 4.0, 0.5))
            .collect();
        assert!(partition(&nodes, &[], &[]).is_some());
    }

    #[tokio::test]
    async fn oversized_write_queries_leave_pruning_results_unused()
    -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let world = crate::entity::ai::test_support::world(&folder);
        world.level.loaded_chunks.insert(
            Vector2::new(0, 0),
            pumpkin_world::chunk::ChunkData::empty_sync(0, 0),
        );
        let mut reaches = vec![node(0, 1.0, 0.0).1, node(1, 32.0, 0.0).1];
        reaches[0].block_writes = Some(reaches[0].body);
        reaches[1].block_writes = Some(reaches[1].body.expand(10_000.0, 0.0, 10_000.0));
        assert!(
            prune_block_writes(
                &world,
                &mut reaches,
                &[BlockWriteCheck::Contact, BlockWriteCheck::Unconditional]
            )
            .is_none()
        );
        assert!(reaches.iter().all(|reach| reach.block_writes.is_some()));
        world.level.shutdown().await;
        Ok(())
    }

    #[test]
    fn only_earlier_pushers_grow_current_turn() -> Result<(), &'static str> {
        let alone = resolve(vec![audited(0.0)], &EntityIslandsConfig::default())
            .ok_or("unexpected serial fallback")?;
        assert_box(&alone[0].body, &cube(0.0, 1.0).expand(0.25, 0.5, 0.25));
        let crowded = resolve(
            vec![audited(0.0), audited(0.0), audited(0.0)],
            &EntityIslandsConfig::default(),
        )
        .ok_or("unexpected serial fallback")?;
        assert_box(&crowded[0].body, &alone[0].body);
        assert!(crowded[1].body.min.x < crowded[0].body.min.x);
        assert!(crowded[2].body.min.x < crowded[1].body.min.x);
        assert!(crowded[2].body.max.x > crowded[1].body.max.x);
        Ok(())
    }

    #[test]
    fn unaudited_neighbours_can_throw_audited_entities_around() -> Result<(), &'static str> {
        let zombie =
            EntityReach::Conservative(TickReach::conservative(&cube(10.0, 1.0), 10.0, Vec::new()));
        let reaches = resolve(
            vec![audited(0.0), zombie, audited(40.0)],
            &EntityIslandsConfig::default(),
        )
        .ok_or("unexpected serial fallback")?;
        // The zombie can both hit and push it.
        let thrown = EntityIslandsConfig::default().knockback_reach + PUSH_SPEED;
        assert_box(
            &reaches[0].body,
            &cube(0.0, 1.0).expand(0.25 + thrown, 0.5 + thrown, 0.25 + thrown),
        );
        assert!(reaches[0].block_writes.is_some());
        assert_box(&reaches[2].body, &cube(40.0, 1.0).expand(0.25, 0.5, 0.25));
        Ok(())
    }

    #[tokio::test]
    async fn contact_writers_propagate_through_a_reverse_ordered_chain()
    -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let world = crate::entity::ai::test_support::world(&folder);
        for x in 0..=4 {
            world.level.loaded_chunks.insert(
                Vector2::new(x, 0),
                pumpkin_world::chunk::ChunkData::empty_sync(x, 0),
            );
        }
        let mut reaches: Vec<_> = [30.0, 20.0, 10.0, 60.0]
            .into_iter()
            .map(|x| node(0, x, 0.0).1)
            .collect();
        // The seed reaches the second candidate, whose writes reach the first.
        reaches[0].block_writes = Some(cube(30.0, 1.0));
        reaches[1].block_writes = Some(cube(30.0, 1.0));
        reaches[2].block_writes = Some(cube(20.0, 1.0));
        reaches[3].block_writes = Some(cube(60.0, 1.0));
        let body = reaches[3].body;
        let reads = reaches[3].block_reads;
        prune_block_writes(
            &world,
            &mut reaches,
            &[
                BlockWriteCheck::Contact,
                BlockWriteCheck::Contact,
                BlockWriteCheck::Unconditional,
                BlockWriteCheck::Contact,
            ],
        )
        .ok_or("unexpected pruning budget exhaustion")?;
        assert!(
            reaches[..3]
                .iter()
                .all(|reach| reach.block_writes.is_some())
        );
        assert!(reaches[3].block_writes.is_none());
        assert_box(&reaches[3].body, &body);
        assert_box(&reaches[3].block_reads, &reads);
        world.level.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn final_contact_region_keeps_hazards_and_missing_chunks_conservative()
    -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let world = crate::entity::ai::test_support::world(&folder);
        let chunk = pumpkin_world::chunk::ChunkData::empty_sync(0, 0);
        world
            .level
            .loaded_chunks
            .insert(Vector2::new(0, 0), chunk.clone());
        let mut reach = node(0, 10.0, 0.0).1;
        reach.body = BoundingBox::new(Vector3::new(10.0, 64.0, 1.0), Vector3::new(18.0, 65.0, 2.0));
        reach.block_writes = Some(reach.body.expand(
            BLOCK_UPDATE_REACH,
            BLOCK_UPDATE_REACH,
            BLOCK_UPDATE_REACH,
        ));
        let original = reach.clone();
        prune_block_writes(
            &world,
            std::slice::from_mut(&mut reach),
            &[BlockWriteCheck::Contact],
        )
        .ok_or("unexpected pruning budget exhaustion")?;
        assert!(reach.block_writes.is_some());
        let neighbor = pumpkin_world::chunk::ChunkData::empty_sync(1, 0);
        world
            .level
            .loaded_chunks
            .insert(Vector2::new(1, 0), neighbor.clone());
        neighbor.set_block_absolute_y(1, 63, 1, Block::STONE_PRESSURE_PLATE.default_state.id);
        prune_block_writes(
            &world,
            std::slice::from_mut(&mut reach),
            &[BlockWriteCheck::Contact],
        )
        .ok_or("unexpected pruning budget exhaustion")?;
        assert!(reach.block_writes.is_some());
        neighbor.set_block_absolute_y(1, 63, 1, Block::AIR.default_state.id);
        prune_block_writes(
            &world,
            std::slice::from_mut(&mut reach),
            &[BlockWriteCheck::Contact],
        )
        .ok_or("unexpected pruning budget exhaustion")?;
        assert!(reach.block_writes.is_none());
        assert_box(&reach.body, &original.body);
        world.level.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn chest_cart_writes_only_bridge_elevated_readers_when_a_contact_block_is_near()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::entity::Entity;
        use crate::entity::vehicle::minecart::{AbstractMinecart, MinecartType};

        let folder = tempfile::tempdir()?;
        let world = crate::entity::ai::test_support::world(&folder);
        let chunk = pumpkin_world::chunk::ChunkData::empty_sync(0, 0);
        // The cart's contact area is its whole body, which spans the neighbouring chunks.
        for x in -1..=1 {
            for z in -1..=1 {
                let neighbour = if x == 0 && z == 0 {
                    chunk.clone()
                } else {
                    pumpkin_world::chunk::ChunkData::empty_sync(x, z)
                };
                world
                    .level
                    .loaded_chunks
                    .insert(Vector2::new(x, z), neighbour);
            }
        }
        let pos = BlockPos::new(8, 40, 8);
        let cart = AbstractMinecart::new(
            world.clone(),
            Vector3::new(8.5, 40.0, 8.5),
            MinecartType::Chest,
        );
        let config = EntityIslandsConfig::default();
        let custom = Entity::new(
            world.clone(),
            cart.get_entity().pos.load(),
            &EntityType::CHEST_MINECART,
        );
        assert!(matches!(
            EntityReach::of(&custom, &config).block_write_check(&custom),
            BlockWriteCheck::Unconditional
        ));
        let report = EntityReach::of(&cart, &config);
        assert!(matches!(report, EntityReach::Conservative(_)));
        let check = report.block_write_check(&cart);
        let mut reader = node(1, 8.0, 0.0).1;
        reader.body =
            BoundingBox::new(Vector3::new(8.0, 200.0, 8.0), Vector3::new(9.0, 201.0, 9.0));
        reader.entities = reader.body;
        reader.players = reader.body;
        reader.block_reads = reader.body;
        reader.block_reads.min.y = f64::NEG_INFINITY;
        reader.block_reads.max.y = f64::INFINITY;
        let mut original = resolve(vec![report], &config).ok_or("unexpected serial fallback")?;
        original.push(reader);
        let partitioned = |reaches: &[TickReach]| {
            let nodes: Vec<_> = reaches
                .iter()
                .cloned()
                .enumerate()
                .map(|(id, reach)| (id as i32, reach))
                .collect();
            islands(&nodes, &[], &[])
        };
        assert_eq!(partitioned(&original), [vec![0, 1]]);
        let prune = |reaches: &mut [TickReach]| {
            prune_block_writes(&world, reaches, &[check, BlockWriteCheck::Unconditional])
                .ok_or("unexpected pruning budget exhaustion")
        };
        let mut reaches = original.clone();
        prune(&mut reaches)?;
        assert_eq!(partitioned(&reaches), [vec![0], vec![1]]);
        assert_box(&reaches[0].body, &original[0].body);
        assert_box(&reaches[0].entities, &original[0].entities);
        assert_box(&reaches[0].block_reads, &original[0].block_reads);

        chunk.set_block_absolute_y(8, 39, 8, Block::DETECTOR_RAIL.default_state.id);
        let mut reaches = original.clone();
        prune(&mut reaches)?;
        assert_eq!(partitioned(&reaches), [vec![0, 1]]);

        chunk.set_block_absolute_y(8, 39, 8, Block::AIR.default_state.id);
        let mut reaches = original.clone();
        let mut writer = node(2, 100.0, 0.0).1;
        writer.block_writes = Some(BoundingBox::from_block(&pos.down()));
        reaches.push(writer);
        prune_block_writes(
            &world,
            &mut reaches,
            &[
                check,
                BlockWriteCheck::Unconditional,
                BlockWriteCheck::Unconditional,
            ],
        )
        .ok_or("unexpected pruning budget exhaustion")?;
        assert!(reaches[0].block_writes.is_some());

        world.level.loaded_chunks.remove(&Vector2::new(0, 0));
        let mut reaches = original;
        prune(&mut reaches)?;
        assert!(reaches[0].block_writes.is_some());
        world.level.shutdown().await;
        Ok(())
    }
}
