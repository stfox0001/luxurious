//! The region side of the world tick (FINAL §3.6, step S6).
//!
//! A world runs in region scope once [`World::enable_regions`] built its
//! [`WorldRegions`] (`[world.regions] mode = "regions"`, [`World::enable_regions_from_config`]).
//! Its tick is then the lockstep pass of [`World::tick_regions_lockstep`]: a short G phase for the
//! world (footprint feed, pending merges and splits applied, the world step when the world has
//! several regions), then every region's `tick_in(TickScope::Region)`. With one region
//! (lockstep-single) the pass runs exactly the phases of a `global` world tick, in the same order,
//! on the same pool. With several (lockstep-all, S7) the regions tick in parallel on that pool and
//! the pass waits for all of them; S9 gives each its own loop.
//!
//! Without a [`WorldRegions`] none of this runs: every helper here returns at its first
//! `self.regions.get()` check, so `global` keeps today's code path.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::atomic::Ordering::Relaxed;

use pumpkin_util::math::vector2::Vector2;
use pumpkin_world::level::LoadedChunkChange;
use rayon::prelude::*;
use rustc_hash::FxHashSet;

use super::active_chunks::ActivePlayerArea;
use super::natural_spawner::SpawnState;
use super::tick_scope::{RegionTick, TickScope, TurnPhase};
use super::{World, raid};
use crate::block::blocks::redstone::redstone_torch;
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::server::Server;
use crate::server::regions::gate::{self, protocol_violation};
use crate::server::regions::region::HotParts;
use crate::server::regions::region::{self, Region, STATE_FREE, STATE_TICKING, WorldRegions};
use crate::server::regions::regionizer::{ConfigError, RegionizerConfig};
use crate::server::regions::regionizer::{RegionId, SectionPos};
use crate::server::regions::scheduler::FreeTick;

/// `assert_owned` reports by world instance (tests only).
#[cfg(test)]
static OWNERSHIP_VIOLATIONS: std::sync::LazyLock<dashmap::DashMap<u64, u64>> =
    std::sync::LazyLock::new(dashmap::DashMap::new);

/// Held while a region takes its block-entity migrations from its world's queue.
static BLOCK_ENTITY_MIGRATION_DRAIN: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The flush hold of the players one free tick (or G's strays) ticks (vanilla
/// `suspendFlushing` / `resumeFlushing`), released when it drops, also on unwind.
///
/// The hold is one flag per connection, so a player that moved into another region during the
/// tick is left to that region (which holds and releases it around its own ticks): this hold
/// releases only the players that are still this region's (`me`) or nobody's.
struct FlushHold<'a> {
    players: &'a [Arc<Player>],
    me: Option<(&'a WorldRegions, RegionId)>,
}

impl<'a> FlushHold<'a> {
    fn new(players: &'a [Arc<Player>], me: Option<(&'a WorldRegions, RegionId)>) -> Self {
        for player in players {
            if let Some(java) = player.client.java() {
                java.suspend_flushing();
            }
        }
        Self { players, me }
    }

    fn still_mine(&self, player: &Player) -> bool {
        let chunk = player.get_entity().chunk_pos.load();
        let world = player.world();
        let owner = world.regions().and_then(|regions| regions.owner_id(chunk));
        match (owner, self.me) {
            (None, _) => true,
            (Some(owner), Some((regions, me))) => {
                owner == me && world.instance_id == regions.world_instance()
            }
            (Some(_), None) => false,
        }
    }
}

impl Drop for FlushHold<'_> {
    fn drop(&mut self) {
        for player in self.players {
            if self.still_mine(player)
                && let Some(java) = player.client.java()
            {
                java.resume_flushing();
            }
        }
    }
}

thread_local! {
    /// Sides of a [`World::clock_epoch`] this thread holds.
    static CLOCK_EPOCH_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

enum ClockEpochGuard<'a> {
    Read(#[expect(dead_code, reason = "held for its drop")] std::sync::RwLockReadGuard<'a, ()>),
    Write(#[expect(dead_code, reason = "held for its drop")] std::sync::RwLockWriteGuard<'a, ()>),
}

/// A held side of [`World::clock_epoch`] (or nothing).
pub struct ClockEpoch<'a>(Option<ClockEpochGuard<'a>>);

impl Drop for ClockEpoch<'_> {
    fn drop(&mut self) {
        if self.0.take().is_some() {
            CLOCK_EPOCH_DEPTH.set(CLOCK_EPOCH_DEPTH.get() - 1);
        }
    }
}

impl World {
    /// This world's region side, if it runs in region scope.
    #[inline]
    #[must_use]
    pub fn regions(&self) -> Option<&Arc<WorldRegions>> {
        self.regions.get()
    }

    /// Switches this world to region scope (between ticks). The footprint is seeded from the
    /// loaded and forced chunks, so the first pass already has its regions. The active-chunk
    /// tracker entries of the `global` path are dropped; the regions add their own at their
    /// first `update_active_chunks`.
    pub fn enable_regions(
        self: &Arc<Self>,
        config: RegionizerConfig,
    ) -> Result<Arc<WorldRegions>, ConfigError> {
        if let Some(regions) = self.regions.get() {
            return Ok(regions.clone());
        }
        let regions = Arc::new(WorldRegions::new(self, config)?);
        let mut tracker = self
            .active_chunk_tracker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut active = self
            .active_chunks
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let ids: Vec<_> = tracker.players.keys().copied().collect();
        for id in ids {
            tracker.remove_player(id, Arc::make_mut(&mut active));
        }
        tracker.sync_forced_chunks(
            &FxHashSet::default(),
            Arc::make_mut(&mut active),
            &mut Vec::new(),
        );
        drop(active);
        drop(tracker);
        // Another caller may have won the race; use whichever was stored.
        let regions = self.regions.get_or_init(|| regions).clone();
        // S8 glue: the access rules of region mode apply to this world from now on.
        crate::server::regions::access::register_world(self);
        // Keys first: a DashMap shard guard is never held under the regionizer lock (the chunk
        // system publishes under the shard lock, and S7 feeds the regionizer from there).
        let loaded: Vec<_> = self
            .level
            .loaded_chunks
            .iter()
            .map(|entry| *entry.key())
            .collect();
        regions.loaded(loaded);
        regions.set_now(self.region_now());
        regions.sync_forced(&self.forced_chunk_set(), self.region_now());
        // S7: ticket intent from the chunk system, seeded with every ticket placed so far.
        self.level.set_footprint_listener(regions.ticket_listener());
        self.pin_dragon_arena(&regions);
        // What waits in the world's queues moves to the owning regions, in its order.
        let mut waiting = Vec::new();
        {
            let mut queue = self
                .synced_block_event_queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            while let Some(event) = queue.pop() {
                waiting.push(event);
            }
        }
        for event in waiting {
            match regions.region_of_chunk(event.pos.chunk_position()) {
                Some(region) => region
                    .hot
                    .block_events
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(regions.next_block_event_seq(), event),
                None => self
                    .synced_block_event_queue
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(event),
            }
        }
        let unsent = std::mem::take(
            &mut *self
                .unsent_block_changes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        for (pos, state) in unsent {
            self.register_block_change(pos, state);
        }
        self.migrate_torch_toggles(&regions);
        Ok(regions)
    }

    /// Switches this world to region scope when `[world.regions] mode = "regions"` (S7). The
    /// config is validated first (FINAL §3.1); a bad config keeps the world in `global` and logs
    /// why. Returns the region side when the world runs in region scope.
    pub fn enable_regions_from_config(
        self: &Arc<Self>,
        config: &pumpkin_config::world::RegionsConfig,
    ) -> Option<Arc<WorldRegions>> {
        use pumpkin_config::world::{OwnershipChecksConfig, RegionMode};
        static APPLIED: std::sync::Once = std::sync::Once::new();
        if config.mode != RegionMode::Regions {
            return None;
        }
        if let Err(problem) = config.validate() {
            tracing::debug!(
                "[world.regions] mode = \"regions\" refused ({problem}); the world runs in global mode. Fix the section or set mode = \"global\" to silence this."
            );
            return None;
        }
        APPLIED.call_once(|| {
            // `build` keeps what the build starts with (panic in debug builds, off in release).
            let checks = match config.debug_ownership_checks {
                OwnershipChecksConfig::Build => None,
                OwnershipChecksConfig::Off => Some(gate::OwnershipChecks::Off),
                OwnershipChecksConfig::Log => Some(gate::OwnershipChecks::Log),
                OwnershipChecksConfig::Panic => Some(gate::OwnershipChecks::Panic),
            };
            if let Some(checks) = checks {
                gate::set_ownership_checks(checks);
            }
            gate::set_lend_watchdog(std::time::Duration::from_millis(config.lend_watchdog_ms));
            gate::set_mid_element_safe_points(config.mid_element_safe_points);
        });
        if config.merge_link_sections.saturating_sub(1) << config.section_shift < 8 {
            tracing::warn!(
                "[world.regions]: merges are detected less than 8 chunks apart; far natural \
                 effects are no longer region-local"
            );
        }
        let regionizer = RegionizerConfig {
            section_shift: config.section_shift,
            merge_link_sections: config.merge_link_sections,
            split_link_sections: config.split_link_sections,
            ..RegionizerConfig::default()
        };
        match self.enable_regions(regionizer) {
            Ok(regions) => {
                regions.set_hard_gap_chunks(config.hard_gap_chunks);
                Some(regions)
            }
            Err(problem) => {
                tracing::error!(
                    "[world.regions] refused, the world runs in global mode: {problem}"
                );
                None
            }
        }
    }

    /// FINAL §3.2 "Dragon arena": the End sections within 13 chunks of (0, 0) are pinned as one
    /// unit, so the arena and its crystals always tick in one region.
    fn pin_dragon_arena(&self, regions: &WorldRegions) {
        if self.dragon_fight.is_none() {
            return;
        }
        let shift = regions.owner_map().section_shift();
        let (low, high) = (-13 >> shift, 13 >> shift);
        let sections: Vec<_> = (low..=high)
            .flat_map(|x| (low..=high).map(move |z| SectionPos::new(x, z)))
            .collect();
        regions.with_regionizer(|regionizer| {
            if let Err(problem) = regionizer.pin_unit(&sections) {
                tracing::warn!("dragon arena not pinned: {problem:?}");
            }
        });
    }

    /// The natural-spawn state the chunk spawner of `scope` uses: its region's while the world
    /// has several regions, otherwise the world's (FINAL §3.3, S7).
    pub(super) fn scope_spawn_state(&self, scope: &TickScope<'_>) -> Arc<SpawnState> {
        if let TickScope::Region(tick) = scope
            && let Some(state) = tick.region.spawn_state.load_full()
        {
            return state;
        }
        self.spawn_state.load_full()
    }

    /// Runs `f` with the spawn state that counts an entity in `chunk`: the owner region's while
    /// the world has several regions, otherwise the world's.
    #[inline]
    pub(super) fn with_spawn_state_at<R>(
        &self,
        chunk: Vector2<i32>,
        f: impl FnOnce(&SpawnState) -> R,
    ) -> R {
        if let Some(regions) = self.regions.get()
            && let Some(region) = regions.region_of_chunk(chunk)
            && let Some(state) = region.spawn_state.load_full()
        {
            return f(&state);
        }
        f(&self.spawn_state.load())
    }

    /// How far the client of `player` must be set back from the world clock: the lag of the
    /// region that owns the player's chunk (FINAL §3.8, S10 "per-region client time"; the
    /// client predicts piston and honey movement with the game time, which is the region's).
    /// 0 outside region scope and on the world clock, so `global` sends the same numbers.
    pub(crate) fn client_clock_lag(&self, player: &Player) -> i64 {
        let Some(regions) = self.regions.get() else {
            return 0;
        };
        regions
            .region_of_chunk(player.get_entity().chunk_pos.load())
            .map_or(0, |region| region.lag())
    }

    /// Moves the stamps of the block entities of `chunk` by `delta` ticks (S10 BE shift list:
    /// a merge moved their region's time).
    pub(crate) fn shift_chunk_block_entity_stamps(&self, chunk: Vector2<i32>, delta: i64) {
        if delta == 0 {
            return;
        }
        let entities: Vec<_> = self
            .block_entities
            .get(&chunk)
            .map(|entities| entities.values().cloned().collect())
            .unwrap_or_default();
        for entity in entities {
            entity.shift_stamps(delta);
        }
    }

    /// The lag of the region that owns `chunk` (0 outside region scope or without an owner).
    fn chunk_clock_lag(&self, chunk: Vector2<i32>) -> i64 {
        self.region_of_chunk(chunk).map_or(0, |region| region.lag())
    }

    /// A block entity was just read from its chunk's save: its stamps are world-clock values;
    /// they move onto the clock of the region that owns the chunk (S10). `global`: nothing.
    pub(crate) fn block_entity_stamps_from_world(
        &self,
        entity: &dyn crate::block::entities::BlockEntity,
        chunk: Vector2<i32>,
    ) {
        let lag = self.chunk_clock_lag(chunk);
        if lag != 0 {
            entity.shift_stamps(-lag);
        }
    }

    /// The save NBT of a block entity gets world-clock stamps (S10). `global`: nothing.
    pub(crate) fn block_entity_stamps_to_world(
        &self,
        entity: &dyn crate::block::entities::BlockEntity,
        nbt: &mut pumpkin_nbt::compound::NbtCompound,
    ) {
        let lag = self.chunk_clock_lag(entity.get_position().chunk_position());
        if lag != 0 {
            entity.stamps_to_world(nbt, lag);
        }
    }

    /// The read side of [`World::clock_epoch`] for a block-entity stamp conversion; nothing
    /// in `global` or when this thread already holds a side (the lock is not reentrant).
    pub(crate) fn clock_epoch_read(&self) -> ClockEpoch<'_> {
        if self.regions.get().is_none() || CLOCK_EPOCH_DEPTH.get() > 0 {
            return ClockEpoch(None);
        }
        CLOCK_EPOCH_DEPTH.set(CLOCK_EPOCH_DEPTH.get() + 1);
        ClockEpoch(Some(ClockEpochGuard::Read(
            self.clock_epoch
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )))
    }

    /// The write side of [`World::clock_epoch`]: a merge holds it from the owner change to the
    /// last block-entity shift.
    pub(crate) fn clock_epoch_write(&self) -> ClockEpoch<'_> {
        if CLOCK_EPOCH_DEPTH.get() > 0 {
            return ClockEpoch(None);
        }
        CLOCK_EPOCH_DEPTH.set(CLOCK_EPOCH_DEPTH.get() + 1);
        ClockEpoch(Some(ClockEpochGuard::Write(
            self.clock_epoch
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )))
    }

    /// The world clock's age, never a region's time (FINAL §3.8 "world time").
    pub fn world_clock_age(&self) -> i64 {
        self.level_time
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .world_age
    }

    /// The world-wide G tick that regionizer operations of this world are stamped with.
    pub(crate) fn region_now(&self) -> u64 {
        self.server
            .upgrade()
            .map_or(0, |server| server.tick_count.load(Relaxed).max(0) as u64)
    }

    /// The region whose code runs on this thread, if it is one of this world's.
    #[inline]
    pub(crate) fn current_region(&self) -> Option<Arc<Region>> {
        self.regions.get()?;
        region::current_in(self.instance_id)
    }

    /// The region that owns `chunk`, when the world runs in region scope.
    #[inline]
    pub(crate) fn region_of_chunk(&self, chunk: Vector2<i32>) -> Option<Arc<Region>> {
        self.regions.get()?.region_of_chunk(chunk)
    }

    /// The write entry check of region scope, at every core write site (block states, entity
    /// adds and removals, scheduled ticks, block events). `global` returns at the first check.
    ///
    /// S8: the chain that holds the main token borrows the chunk's owner here on its first write
    /// to it (the lazy borrow at core entry points, FINAL §3.9.3), so commands, datapack
    /// functions and plugin code that writes through the core are exclusive with the owner's
    /// elements. Then the debug check `assert_owned` (FINAL §6, `debug_ownership_checks`): a
    /// write to `chunk` while a region of this world ticks comes from code of the chunk's owner
    /// (its element or its serial tick code), or from the main-token chain that borrowed the
    /// owner. In the lockstep G phase no region ticks, so every thread may write.
    ///
    /// Also accepted: region code writing to a chunk that has no owner (an arrow flying into an
    /// unloaded chunk, a discard in an unowned chunk), and the chunk system's entity
    /// unload ([`region::chunk_system_write`], until S12 moves it to the owner). Reported: a
    /// write into a chunk of another live region, and a write from a thread outside the regions
    /// into an owned chunk without the main token.
    #[inline]
    pub(crate) fn assert_owned(&self, chunk: Vector2<i32>, what: &'static str) {
        let Some(regions) = self.regions.get() else {
            return;
        };
        if crate::server::regions::access::borrow_chunk_for_current_chain(self, chunk) {
            return;
        }
        if !gate::checks_enabled() || !regions.any_ticking() {
            return;
        }
        self.assert_owned_slow(regions, chunk, what);
    }

    #[cold]
    fn assert_owned_slow(&self, regions: &WorldRegions, chunk: Vector2<i32>, what: &'static str) {
        if region::in_chunk_system_write() {
            return;
        }
        let owner = regions.owner_id(chunk);
        // The main-token chain that borrowed the owner, on any thread (S6 deviation 11: the
        // chain is the one of the running code, through the chain probe), checked first.
        if let Some(owner) = owner
            && let Some(chain) = crate::server::regions::borrow::current_chain()
            && crate::server::regions::borrow::main_token().holds(chain, owner)
        {
            return;
        }
        let here = region::with_current_in(self.instance_id, |region| region.map(|r| r.id));
        if here.is_some() && (here == owner || owner.is_none()) {
            return;
        }
        #[cfg(test)]
        OWNERSHIP_VIOLATIONS
            .entry(self.instance_id)
            .and_modify(|count| *count += 1)
            .or_insert(1);
        protocol_violation(
            "assert_owned",
            format_args!(
                "{what} at chunk {chunk:?} (owner {owner:?}) from {} while regions tick",
                here.map_or_else(
                    || "a thread outside the regions".to_string(),
                    |id| format!("region {id}")
                )
            ),
        );
    }

    /// The `assert_owned` reports for this world so far (tests that cannot catch the panic of
    /// another thread, e.g. a generation thread).
    #[cfg(test)]
    pub(crate) fn ownership_violations(&self) -> u64 {
        OWNERSHIP_VIOLATIONS
            .get(&self.instance_id)
            .map_or(0, |count| *count)
    }

    /// Debug check for `Entity::set_pos` leaving `old_chunk` for another chunk (FINAL §3.11,
    /// §6): the mover must own the entity, i.e. the chunk it stood in. Moving into another
    /// region's chunk during the entity's own turn is allowed ("owner flips with the chunk":
    /// chorus fruit, end gateway, ender pearl, enderman, `/tp` of yourself, walking across a
    /// border while a merge is pending). An entity that is not in the world yet (being built
    /// by a spawn, a structure or a chunk load) is not checked. Cross-region teleports of
    /// someone else's entity become an S8 main-token/borrow operation.
    pub(crate) fn assert_entity_move(
        &self,
        entity: &crate::entity::Entity,
        old_chunk: Vector2<i32>,
    ) {
        let Some(regions) = self.regions.get() else {
            return;
        };
        if crate::server::regions::access::borrow_chunk_for_current_chain(self, old_chunk) {
            // Late (after the store) but before anything else of the move: the lazy borrow of a
            // chain that moves an entity it did not resolve through `ensure`.
            crate::server::regions::access::borrow_chunk_for_current_chain(
                self,
                entity.chunk_pos.load(),
            );
        }
        if !gate::checks_enabled() || !regions.any_ticking() {
            return;
        }
        self.assert_entity_move_slow(regions, entity, old_chunk);
    }

    #[cold]
    fn assert_entity_move_slow(
        &self,
        regions: &WorldRegions,
        entity: &crate::entity::Entity,
        old_chunk: Vector2<i32>,
    ) {
        if region::in_chunk_system_write() || !self.entity_tracker.is_tracked(entity.entity_id) {
            return;
        }
        let here = region::with_current_in(self.instance_id, |region| region.map(|r| r.id));
        if let Some(here) = here
            && entity.region_busy.load(Ordering::Acquire) == here
        {
            return;
        }
        self.assert_owned_slow(regions, old_chunk, "Entity::set_pos");
    }

    /// The forced, game-test and dragon-fight chunks: the chunks a ticket keeps ticking.
    fn forced_chunk_set(&self) -> FxHashSet<Vector2<i32>> {
        let mut forced = self
            .forced_chunks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        forced.extend(
            self.game_test_forced_chunks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .keys()
                .copied(),
        );
        if let Some(fight) = &self.dragon_fight {
            let fight = fight
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            forced.extend(fight.ticket_chunks());
        }
        forced.extend(self.portal_tickets.simulated_chunks());
        forced
    }

    /// The G phase of a lockstep pass (FINAL §3.6, §3.7), on the calling thread while no region
    /// of this world ticks: the footprint first (loaded-chunk changes, orphan player pins,
    /// forced chunks), so loaded chunks, forced chunks and players that stand in no region get
    /// one before the regions tick; then what waits in the world's structures moves to the
    /// owners. Returns the players that still stand in no region, for the G thread to tick.
    ///
    /// `free`: the regions run on their own loops (S9), so they may tick right now; then the
    /// queued work of unowned chunks waits (for an owner, or for a G tick that runs the world
    /// whole), since running it here would write beside a ticking region.
    fn region_g_phase(
        self: &Arc<Self>,
        regions: &Arc<WorldRegions>,
        free: bool,
    ) -> Vec<Arc<Player>> {
        let now = self.region_now();
        regions.set_now(now);
        regions.begin_pass();
        // Chunks held back from their owners while two merge partners were busy go to their
        // owners once the two are not busy at the same time (in lockstep: all of them).
        regions.release_holds();
        if gate::checks_enabled() {
            regions.clear_steps();
            regions.check_regionizer_every(20);
            // No two regions admitted to tick at the same time own chunks closer than the hard
            // gap, and no merge waits below it for ever.
            regions.check_pending_merge_gaps(now);
        }
        regions.route_loaded_changes(self.level.loaded_chunk_changes(), now);
        self.run_unowned_chunk_changes(regions);
        // S8 glue: queued chunk work whose chunk has no owner runs as world code here, while
        // no region of the world ticks (K3: with free loops it waits, see `free`).
        if !free {
            self.run_unowned_work(regions);
        }
        // Folia API phase 2: entity schedulers whose entity went where no region owns.
        if let Some(server) = self.server.upgrade() {
            crate::server::regions::plugin_tasks::run_unowned(&server, self.instance_id, regions);
        }
        let orphans: Vec<_> = self
            .players
            .load()
            .iter()
            .map(|player| player.get_entity().chunk_pos.load())
            .filter(|chunk| regions.owner_id(*chunk).is_none())
            .collect();
        regions.pin_orphans(orphans, now);
        // Folia API phase 2: sections with plugin location tasks hold a footprint ticket.
        let forced = self.forced_chunk_set();
        regions.sync_forced(
            &crate::server::regions::plugin_tasks::with_held(self.instance_id, &forced),
            now,
        );
        // Every region reads the world's age here (the last pass advanced both), so a merge
        // shifts nothing. A region born during the last pass may be a tick off. After free loops
        // ran this does nothing: each region keeps its own time.
        regions.sync_lockstep_clocks(self.world_clock_age());
        // A footprint batch (a `forceload` area, a burst of loaded chunks) can bear a region
        // right next to another at once; its merge is applied here, and while a member is busy
        // (lent to a chain, inside a free tick) `must_wait_for_merge` holds both, and the
        // chunks that came too close to a busy partner stay held (`release_holds`).
        self.apply_region_changes(regions, now);
        self.route_waiting_block_events(regions);
        self.migrate_torch_toggles(regions);
        self.players
            .load()
            .iter()
            .filter(|player| {
                let base = player.get_entity();
                !base.is_removed() && regions.owner_id(base.chunk_pos.load()).is_none()
            })
            .cloned()
            .collect()
    }

    /// Applies the regionizer's pending merges and due splits (S7), in the G phase while no
    /// region of this world ticks: hot structures move with the regions ([`WorldRegions`]), the
    /// tracker's region tags follow, and entries left without an owner go back to the world's
    /// own structures. Entities, players, block entities and scheduled ticks stay where they are.
    fn apply_region_changes(self: &Arc<Self>, regions: &Arc<WorldRegions>, now: u64) {
        let merges = regions.apply_pending_merges();
        let mut splits = Vec::new();
        for region in regions.regions() {
            if let Some(split) = regions.try_split(&region, now) {
                splits.push(split);
            }
        }
        let late = regions.sweep_retired();
        if merges.is_empty() && splits.is_empty() && late.is_empty() {
            return;
        }
        for merge in &merges {
            tracing::debug!(
                "region {} absorbed {:?}",
                merge.into.id,
                merge.absorbed.iter().map(|r| r.id).collect::<Vec<_>>()
            );
        }
        for split in &splits {
            tracing::debug!(
                "region {} split into {:?} (removed: {})",
                split.parent.id,
                split.children.iter().map(|r| r.id).collect::<Vec<_>>(),
                split.removed
            );
        }
        if !merges.is_empty() || !splits.is_empty() {
            let mut tracker = self
                .active_chunk_tracker
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut active = self
                .active_chunks
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            tracker.removed_log = Some(Vec::new());
            for merge in &merges {
                for dead in &merge.absorbed {
                    tracker.retag_region(dead.id, merge.into.id, Arc::make_mut(&mut active));
                }
            }
            for split in &splits {
                tracker.split_region(
                    split.parent.id,
                    |chunk| regions.owner_id(chunk),
                    split.removed,
                    Arc::make_mut(&mut active),
                );
            }
            let removed = tracker.removed_log.take().unwrap_or_default();
            drop(active);
            drop(tracker);
            regions.active_edges(&[], &removed, now);
        }
        // A parent that lives on keeps only the chunks it still owns until its next
        // `update_active_chunks`, so its set never overlaps a child's (children start empty).
        for split in &splits {
            if split.removed {
                continue;
            }
            let id = split.parent.id;
            let kept: FxHashSet<_> = split
                .parent
                .chunk_set
                .load()
                .iter()
                .filter(|chunk| regions.owner_id(**chunk) == Some(id))
                .copied()
                .collect();
            split.parent.chunk_set.store(Arc::new(kept));
        }
        for split in splits {
            self.take_unowned_hot(regions, split.orphaned);
        }
        self.take_unowned_hot(regions, late);
    }

    /// Hot entries whose chunk has no owner go to the world's structures, where the G phase
    /// hands them to a later owner (block events, torch toggles, loaded-chunk changes) or sends
    /// them (unsent changes).
    fn take_unowned_hot(&self, regions: &WorldRegions, parts: HotParts) {
        if parts.is_empty() {
            return;
        }
        region::report_tick_spawns(&parts.tick_spawns);
        // Block events keep their sequence numbers until a region owns their chunk again.
        regions.put_orphan_block_events(parts.block_events);
        if !parts.unsent.is_empty() {
            let mut unsent = self
                .unsent_block_changes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (pos, state) in parts.unsent {
                unsent.entry(pos).or_insert(state);
            }
        }
        redstone_torch::put_world_toggles(self.instance_id, parts.torch_toggles);
        regions.defer_orphan_changes(parts.chunk_changes);
    }

    /// The queued work of chunks without an owner (S8 tasks, K3 generated entities), as world
    /// code, if no region of the world ticks.
    fn run_unowned_work(&self, regions: &WorldRegions) {
        if regions.any_ticking() {
            return;
        }
        crate::server::regions::tasks::run_unowned(self.instance_id, regions);
        self.add_unowned_generated(regions);
    }

    /// Loaded-chunk changes whose chunk has no owner, run as world code in the G phase (what
    /// `update_world_active_chunks` does with them). A later owner sees the chunk through the
    /// tracker's newly active edge, so nothing has to wait.
    fn run_unowned_chunk_changes(self: &Arc<Self>, regions: &WorldRegions) {
        let changes = regions.take_orphan_changes();
        if changes.is_empty() {
            return;
        }
        let mut migrations = Vec::new();
        let mut unreadable = FxHashSet::default();
        let mut announce = false;
        {
            let mut tracker = self
                .active_chunk_tracker
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let active = self
                .active_chunks
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for change in changes {
                match change {
                    LoadedChunkChange::Loaded(pos) => {
                        self.level.resume_scheduled_ticks(pos);
                        self.loaded_chunks_to_announce.push(pos);
                        announce = true;
                        self.index_test_instance_pois(pos);
                        if self.level.is_chunk_unreadable(&pos) {
                            unreadable.insert(pos);
                        }
                        if active.contains(&pos)
                            && self.level.is_chunk_loaded(&pos)
                            && tracker.loaded_active_chunks.insert(pos)
                        {
                            migrations.push(pos);
                        }
                    }
                    LoadedChunkChange::Unloaded(pos) => {
                        if !self.level.is_chunk_loaded(&pos) {
                            tracker.loaded_active_chunks.remove(&pos);
                        }
                    }
                }
            }
        }
        for pos in migrations {
            self.migrate_pending_block_entities(pos);
            if !self.post_process_generation(pos) {
                self.pending_block_entity_migrations.push(pos);
            }
        }
        if announce {
            self.announce_loaded_chunks();
        }
        if !unreadable.is_empty() {
            let world = self.clone();
            self.level
                .spawn_task(async move { world.unload_entities_in_chunks(&unreadable).await });
        }
    }

    /// Block events that wait in the world's queue (added for a chunk that had no owner yet)
    /// move to the region that owns their chunk now, in their order, with a fresh sequence
    /// number. The rest keep waiting. The region queue drops an event that already waits there.
    fn route_waiting_block_events(&self, regions: &WorldRegions) {
        regions.route_orphan_block_events(false);
        let mut queue = self
            .synced_block_event_queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if queue.is_empty() {
            return;
        }
        let mut waiting = Vec::new();
        while let Some(event) = queue.pop() {
            waiting.push(event);
        }
        for event in waiting {
            match regions.region_of_chunk(event.pos.chunk_position()) {
                Some(region) => region
                    .hot
                    .block_events
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(regions.next_block_event_seq(), event),
                None => queue.push(event),
            }
        }
    }

    /// A world that has no region left ticks as a whole: the orphan block events go back to the
    /// world's queue, in sequence order, behind what waits there.
    fn return_orphan_block_events(&self, regions: &WorldRegions) {
        let events = regions.route_orphan_block_events(true);
        if events.is_empty() {
            return;
        }
        let mut queue = self
            .synced_block_event_queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for event in events {
            queue.push(event);
        }
    }

    /// Torch toggles kept in the static table (written while the torch's chunk had no owner, or
    /// before `enable_regions`) move to the owner's table, so a burnt-out torch keeps its
    /// history (FINAL §3.3).
    fn migrate_torch_toggles(&self, regions: &WorldRegions) {
        crate::block::blocks::redstone::redstone_torch::take_world_toggles(
            self.instance_id,
            |pos| regions.region_of_chunk(pos.chunk_position()),
        );
    }

    /// One lockstep pass of a world in region scope (FINAL §3.1 lockstep-single, and S6's serial
    /// stand-in for lockstep-all).
    pub(super) fn tick_regions_lockstep(
        self: &Arc<Self>,
        server: &Arc<Server>,
        regions: &Arc<WorldRegions>,
    ) {
        let strays = self.region_g_phase(regions, false);
        let live = regions.regions();
        if live.is_empty() {
            // A world with no footprint at all is ticked as a whole, as today.
            self.return_orphan_block_events(regions);
            self.tick_in(server, &TickScope::World);
            return;
        }
        // The only region of a world runs the world's own step inline; with several, G runs it
        // here, with the world-wide work vanilla does once per level tick: the special spawners
        // (FINAL §3.7 step 5), the raids no region owns (and the raid tick counter), the border.
        let world_steps = live.len() == 1;
        // After a switch to lockstep (or a split) the world's former only region can still be
        // inside a free tick that runs the world's step (`pause` does not wait for a region that
        // waits for a plugin, and a stop cuts it short): that tick does the step of this period.
        let step_in_flight = regions.world_step_in_free_tick();
        if !world_steps && !step_in_flight {
            self.worldborder
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .tick();
            self.advance_world_step();
            // Vanilla `TicketType.PORTAL` timeouts, once per level tick (the only region of a
            // world counts them in its `tick_in`). With free loops G counts them once per G tick
            // ([`Self::tick_world_g`]): the tickets belong to the world, not to a region.
            self.portal_tickets.tick(&self.level);
            raid::Raids::tick_where(&self.raids, self, true, |center| {
                regions.owner_id(center.chunk_position()).is_none()
            });
            self.tick_special_spawners_now();
        }
        // A region born in this G phase (a special spawner's ticket) reads the world's age after
        // the step; it starts with the others, a tick before (FINAL §3.8).
        let pass_ref = self.world_clock_age() - i64::from(!world_steps && !step_in_flight);
        regions.sync_lockstep_clocks(pass_ref);
        if world_steps {
            self.tick_region(server, regions, &live[0], true, pass_ref);
        } else if regions.parallel_lockstep() {
            // Lockstep-all in parallel (FINAL §3.1; S8 turns it on with the access protocol):
            // the regions tick on this pool and the pass waits for all of them. A region whose
            // pending merge could not be applied and whose partner came too close waits for the
            // merge (FINAL §3.2 "MergeWait"). The others are admitted together before any of
            // them starts, and each of them ticks: a footprint batch of one that would bring two
            // of them within the hard gap is held back instead (`WorldRegions::holds`).
            let admitted = regions.admit_pass(&live);
            admitted.par_iter().for_each(|admitted| {
                self.tick_region(server, regions, admitted.region(), false, pass_ref);
            });
            drop(admitted);
        } else {
            // Lockstep-all until S8 (FINAL §3.1): one region after another, by id, each with its
            // whole tick. No region runs while another ticks, so code of one region that reaches
            // into another (a teleport, a long-range entity, a plugin handler, a command) finds
            // it between ticks, as in `global`; and no region sits out a pass (but one whose merge
            // partner is still inside a free tick that the switch to lockstep did not wait for,
            // `WorldRegions::admit_serial`).
            for region in &live {
                let Some(_admitted) = regions.admit_serial(region) else {
                    continue;
                };
                self.tick_region(server, regions, region, false, pass_ref);
            }
        }
        self.tick_stray_players(server, regions, &strays, true);
        if !world_steps && !step_in_flight {
            self.waypoints.tick(self);
        }
        // FINAL §3.3: cleared by G once per G tick, not by each region.
        self.encoded_chunk_cache.clear();
    }

    /// The block changes of the world's own map (unowned chunks), not those of its regions:
    /// G's last flush while the regions run on their own loops.
    pub(crate) fn flush_world_block_updates(&self) {
        self.flush_block_updates_world_only();
    }

    /// The world's part of a G tick while its regions run on their own loops (S9, FINAL §3.7):
    /// the G phase (footprint, merges and splits of regions that are not inside a tick, routing),
    /// then the world's step by [`WorldRegions::claim_world_step`]: a world with no region ticks
    /// whole here; with one region that region runs the step inline in its own tick; with
    /// several G runs it (border, world time, portal tickets, raids no region owns, the special
    /// spawners as a core root, waypoints). Then the players that stand in no region.
    pub fn tick_world_g(self: &Arc<Self>, server: &Arc<Server>) {
        let Some(regions) = self.regions.get().cloned() else {
            self.tick_in(server, &TickScope::World);
            return;
        };
        regions.mark_clocks_free();
        let strays = self.region_g_phase(&regions, true);
        let live = regions.regions();
        match regions.claim_world_step(&live) {
            region::WorldStep::WorldScope => {
                // No region ticks while G ticks the world whole: unowned work runs now.
                self.run_unowned_work(&regions);
                self.return_orphan_block_events(&regions);
                self.tick_in(server, &TickScope::World);
                regions.end_world_scope();
                return;
            }
            region::WorldStep::G => {
                self.worldborder
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .tick();
                self.advance_world_step();
                self.portal_tickets.tick(&self.level);
                raid::Raids::tick_where(&self.raids, self, true, |center| {
                    regions.owner_id(center.chunk_position()).is_none()
                });
                self.tick_special_spawners_now();
                self.waypoints.tick(self);
            }
            region::WorldStep::Solo | region::WorldStep::Skip => {}
        }
        // The server tick holds no flushes in free mode: the players G ticks itself flush once,
        // after their tick, as a region's players do.
        let held = FlushHold::new(&strays, None);
        self.tick_stray_players(server, &regions, &strays, true);
        drop(held);
        // FINAL §3.3: cleared by G once per G tick, not by each region.
        self.encoded_chunk_cache.clear();
    }

    /// One tick of `region` on its own loop (S9), on a driver thread inside its rayon pool:
    /// [`FreeTick::Later`] when it cannot start now (a merge or split holds it, it waits for a
    /// merge, or its world's step runs in another tick), [`FreeTick::Gone`] when it is dead.
    /// The tick itself is [`Self::tick_region`]'s, with a turn pass of its own; the region's
    /// players' connections hold their flushes until the tick ends (vanilla flushes once per
    /// tick).
    pub fn tick_region_free(
        self: &Arc<Self>,
        server: &Arc<Server>,
        regions: &Arc<WorldRegions>,
        region: &Arc<Region>,
    ) -> FreeTick {
        if region.is_dead() {
            return FreeTick::Gone;
        }
        // S11: `/tick freeze` (and so `/tick step`) and `/tick sprint` run the regions in
        // lockstep; G switches at its next tick start. A freeze or sprint that came in meanwhile
        // (a command of another region, or the console) stops the region's free ticks now, as
        // vanilla's next tick would be frozen or a sprint tick: it waits for the switch, whose
        // passes tick it (a frozen pass its players, a sprint pass all of it).
        let manager = &server.tick_rate_manager;
        if manager.is_frozen() || manager.is_sprinting() {
            return FreeTick::Later;
        }
        if regions.must_wait_for_merge(region.id) {
            return FreeTick::Later;
        }
        let Some((world_steps, step_guard)) = regions.enter_free_tick(region.id) else {
            return FreeTick::Later;
        };
        let start = std::time::Instant::now();
        let Some(claim) = Self::claim_region(region) else {
            drop(step_guard);
            return if region.is_dead() {
                FreeTick::Gone
            } else {
                FreeTick::Later
            };
        };
        // `must_wait_for_merge` again, now that the region is claimed: a footprint batch of
        // another thread may have brought its merge partner within the limit since. From here
        // on footprint changes see the region as busy (`WorldRegions::holds`).
        let Some(admitted) = regions.begin_concurrent_tick(region) else {
            drop(claim);
            drop(step_guard);
            return FreeTick::Later;
        };
        regions.mark_clocks_free();
        let tick = RegionTick {
            region: region.clone(),
            regions: regions.clone(),
            world_steps,
            pass: WorldRegions::fresh_pass(),
        };
        // S10 glue: the clock's lag against the world time, measured at each region tick
        // start inside the step claim (the same target as `tick_region`), before the time
        // sync below reads it.
        region.refresh_lag(self.world_clock_age() - i64::from(!world_steps));
        let players = tick.players(self);
        // Vanilla `timeSync` at the region's own pace (FINAL §3.6 end): every 20 region ticks,
        // before its time advances, with the region's time.
        if (region.region_tick.load(Ordering::Acquire) + 1).is_multiple_of(20) {
            self.send_region_time_sync(server, region, &players);
        }
        // Released when the tick ends, also when it unwinds (a panic the driver catches).
        let held = FlushHold::new(&players, Some((&**regions, region.id)));
        gate::element(&region.gate, || {
            region::with_region(region, || {
                #[cfg(test)]
                let hook = regions.tick_hook();
                #[cfg(test)]
                if let Some(hook) = &hook {
                    hook(self, region, true);
                }
                // sandfix: portal copies due by this tick's deadline enter first, as vanilla's
                // `addDuringTeleport` before the level's entity tick.
                let deadline = region.tick_deadline_nanos.load(Ordering::Acquire);
                crate::entity::region_portal::land_owned(
                    server,
                    self.instance_id,
                    regions,
                    region,
                    if deadline == i64::MIN {
                        i64::MAX
                    } else {
                        deadline
                    },
                );
                crate::server::regions::tasks::run_owned(regions, region);
                // Folia API phase 2: the plugins' drain (`execute`, off-region schedules).
                crate::server::regions::plugin_tasks::run_execute(regions, region);
                // K3: entities chunk generation made for this region's chunks.
                self.add_owned_generated(regions, region);
                self.tick_in(server, &TickScope::Region(&tick));
                // What changed after the tick's own flushes (the entities' writes) reaches the
                // clients at the end of the tick, as the server tick's last flush does.
                self.flush_block_updates_in(&TickScope::Region(&tick));
                #[cfg(test)]
                if let Some(hook) = &hook {
                    hook(self, region, false);
                }
            });
        });
        drop(held);
        // sandfix: the portal copies this tick sent may land now, all together.
        crate::entity::region_portal::publish(region.id);
        region.region_tick.fetch_add(1, Ordering::AcqRel);
        if gate::checks_enabled() {
            regions.check_after_tick(region, &self.entities.load());
        }
        drop(admitted);
        drop(claim);
        drop(step_guard);
        let sleep = region.debug_sleep_ms.load(Ordering::Relaxed);
        if sleep > 0 {
            std::thread::sleep(std::time::Duration::from_millis(sleep));
        }
        let duration = i64::try_from(start.elapsed().as_nanos()).unwrap_or(i64::MAX);
        region.stats.record_next(duration);
        region
            .stats
            .mark_end(crate::server::regions::scheduler::mono_nanos());
        // S11: the F3 tick graph of the players it ticks shows this region's ticks.
        crate::server::regions::stats::send_debug_sample(
            &players,
            duration,
            server.tick_rate_manager.nanoseconds_per_tick(),
        );
        FreeTick::Ticked
    }

    /// The client time sync of one free region (FINAL §3.6 end, vanilla `timeSync` every 20
    /// ticks before the time advances), sent to the players it ticks: the game time is the
    /// overworld's clock minus the region's clock lag behind its own world (measured at this
    /// tick's start; `rt` itself in the overworld), so the client predicts piston and honey
    /// moves on the time the region runs them on.
    fn send_region_time_sync(&self, server: &Server, region: &Region, players: &[Arc<Player>]) {
        use pumpkin_protocol::{
            bedrock::client::set_time::CSetTime, java::client::play::CUpdateTime,
        };
        let rt = region.game_time();
        let overworld_age = server
            .worlds
            .load()
            .iter()
            .find(|world| world.dimension == pumpkin_data::dimension::Dimension::OVERWORLD)
            .map_or_else(|| self.world_clock_age(), |world| world.world_clock_age());
        let game_time = if self.dimension == pumpkin_data::dimension::Dimension::OVERWORLD {
            rt
        } else {
            overworld_age - region.lag()
        };
        #[cfg(test)]
        crate::server::regions::scheduler::REGION_TIME_SYNCS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((
                region.id,
                game_time,
                rt,
                region.region_tick.load(Ordering::Acquire),
            ));
        let java = CUpdateTime {
            game_time,
            clock_updates: Vec::new(),
        };
        let time_of_day = self.get_time_of_day();
        for player in players {
            let bedrock = CSetTime::new(player.client_time_of_day(time_of_day) as _);
            player.client.try_enqueue_packet_editioned(&java, &bedrock);
        }
    }

    /// `Server::sync_game_time` while the regions run free: the overworld's clock to the
    /// players no region ticks (strays, worlds without regions, `global` worlds); a region's
    /// players get theirs from [`Self::send_region_time_sync`].
    pub(crate) fn send_game_time_sync_unowned(&self, server: &Server) {
        use pumpkin_protocol::{
            bedrock::client::set_time::CSetTime, java::client::play::CUpdateTime,
        };
        let java = CUpdateTime {
            game_time: self.world_clock_age(),
            clock_updates: Vec::new(),
        };
        for world in server.worlds.load().iter() {
            let time_of_day = world.get_time_of_day();
            let regions = world.regions();
            for player in world.players.load().iter() {
                if regions.is_some_and(|regions| {
                    regions
                        .owner_id(player.get_entity().chunk_pos.load())
                        .is_some()
                }) {
                    continue;
                }
                let bedrock = CSetTime::new(player.client_time_of_day(time_of_day) as _);
                player.client.try_enqueue_packet_editioned(&java, &bedrock);
            }
        }
    }

    /// Players that stood in no region after the G phase pinned their chunks (a pin can lose a
    /// race with a teleport): their packets and player tick run on the G thread as world code,
    /// as long as their chunk still has no owner, so they are never left out of a pass.
    fn tick_stray_players(
        self: &Arc<Self>,
        server: &Arc<Server>,
        regions: &WorldRegions,
        strays: &[Arc<Player>],
        normally: bool,
    ) {
        let packet_budget = crate::net::InboundBudget::default();
        for player in strays {
            let base = player.get_entity();
            if base.is_removed() || regions.owner_id(base.chunk_pos.load()).is_some() {
                continue;
            }
            player.process_inbound_packets(&packet_budget);
            // As in the world tick: containers a player changed reach their comparators now.
            self.flush_output_signal_queue();
            player.tick(server);
            if !normally {
                // As in the frozen world path.
                self.flush_output_signal_queue();
            }
            if normally && server.tick_rate_manager.runs_normally() {
                player.push_entities();
            }
        }
    }

    /// Takes a free region for one pass: `STATE_FREE` → `STATE_TICKING`, restored when the guard
    /// drops (also on unwind). A region that the regionizer marked dead (or a merge holds) after
    /// the `live` snapshot is skipped and stays as it is.
    fn claim_region(region: &Region) -> Option<impl Drop + '_> {
        struct Free<'a>(&'a Region);
        impl Drop for Free<'_> {
            fn drop(&mut self) {
                let _ = self.0.state.compare_exchange(
                    STATE_TICKING,
                    STATE_FREE,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
            }
        }
        region
            .state
            .compare_exchange(
                STATE_FREE,
                STATE_TICKING,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .ok()
            .map(|_| Free(region))
    }

    /// One tick of one region, on this thread, as the region's serial code.
    fn tick_region(
        self: &Arc<Self>,
        server: &Arc<Server>,
        regions: &Arc<WorldRegions>,
        region: &Arc<Region>,
        world_steps: bool,
        pass_ref: i64,
    ) {
        let start = std::time::Instant::now();
        // The first lockstep pass after the region's last free tick (S9 switch, S11 FIX): a
        // region whose time is already ahead of the world time this pass compares with
        // (`pass_ref`, the target of `sync_lockstep_clocks`) ticked this period on its driver
        // (early in the period, before the switch), so it sits this pass out and its time and
        // the world's agree again. This is exact for every pass kind: a normal one, a
        // `/tick step` tick and a `/tick sprint` tick (G's first step or sprint tick is the
        // period the early free tick belonged to). A region that is on time or behind ticks.
        // S9 decided this by the time since the free tick (under half a tick), which missed an
        // early tick more than half a tick before the switch and was off for step and sprint.
        let last_free = region.last_free_tick_nanos.swap(i64::MIN, Ordering::AcqRel);
        if last_free != i64::MIN && region.game_time() > pass_ref {
            return;
        }
        let Some(_claim) = Self::claim_region(region) else {
            return;
        };
        let tick = RegionTick {
            region: region.clone(),
            regions: regions.clone(),
            world_steps,
            pass: 0,
        };
        // S10: the clock's lag against the world time this pass compares with (the same target
        // as `sync_lockstep_clocks`; S9's drivers measure it here too).
        region.refresh_lag(self.world_clock_age() - i64::from(!world_steps));
        let ticking = regions.ticking_guard();
        gate::element(&region.gate, || {
            region::with_region(region, || {
                // sandfix: portal copies still queued from free ticks enter first.
                crate::entity::region_portal::land_owned(
                    server,
                    self.instance_id,
                    regions,
                    region,
                    i64::MAX,
                );
                // S8 glue: work queued for this region's chunks (FINAL §3.11), as its serial code.
                crate::server::regions::tasks::run_owned(regions, region);
                // Folia API phase 2: the plugins' drain (`execute`, off-region schedules).
                crate::server::regions::plugin_tasks::run_execute(regions, region);
                // K3: entities chunk generation made for this region's chunks.
                self.add_owned_generated(regions, region);
                self.tick_in(server, &TickScope::Region(&tick));
            });
        });
        drop(ticking);
        region.region_tick.fetch_add(1, Ordering::AcqRel);
        if gate::checks_enabled() {
            regions.check_after_tick(region, &self.entities.load());
        }
        region
            .stats
            .record_next(i64::try_from(start.elapsed().as_nanos()).unwrap_or(i64::MAX));
        region
            .stats
            .mark_end(crate::server::regions::scheduler::mono_nanos());
    }

    /// The frozen path of a world in region scope (`server/mod.rs` `tick_players_and_network`,
    /// FINAL §3.6): the G phase as in a normal pass (so a player who joins or teleports while
    /// frozen gets a region), then per region its players' packets and player tick, then the
    /// players that still stand in no region. A world with no region runs today's frozen body.
    /// The client time sync is `Server::sync_game_time`, as in `global`.
    pub(crate) fn tick_regions_frozen(
        self: &Arc<Self>,
        server: &Arc<Server>,
        regions: &Arc<WorldRegions>,
    ) {
        let strays = self.region_g_phase(regions, false);
        let live = regions.regions();
        if live.is_empty() {
            self.return_orphan_block_events(regions);
            self.flush_block_updates();
            pumpkin_inventory::packet_lock::debug_assert_no_leaf_locks();
            let players = self.players.load();
            let packet_budget = crate::net::InboundBudget::default();
            self.par_player_turns(&players, |player| {
                player.process_inbound_packets(&packet_budget);
                // As in the frozen world path (`server/mod.rs`).
                self.flush_output_signal_queue();
            });
            self.par_player_turns(&players, |player| {
                player.tick(server);
                self.flush_output_signal_queue();
            });
            self.waypoints.tick(self);
            return;
        }
        self.flush_block_updates_world_only();
        for region in &live {
            let Some(_admitted) = regions.admit_serial(region) else {
                continue;
            };
            let Some(_claim) = Self::claim_region(region) else {
                continue;
            };
            let start = std::time::Instant::now();
            let tick = RegionTick {
                region: region.clone(),
                regions: regions.clone(),
                world_steps: live.len() == 1,
                pass: 0,
            };
            let scope = TickScope::Region(&tick);
            let ticking = regions.ticking_guard();
            gate::element(&region.gate, || {
                region::with_region(region, || {
                    // K3: as vanilla's frozen server still promotes generated chunks on the
                    // main thread, the owner adds what chunk generation made for it.
                    self.add_owned_generated(regions, region);
                    self.flush_block_updates_in(&scope);
                    pumpkin_inventory::packet_lock::debug_assert_no_leaf_locks();
                    let players = scope.players(self);
                    let packet_budget = crate::net::InboundBudget::default();
                    scope.parallel(|| {
                        self.par_player_turns(&players, |player| {
                            scope.player_element(player, TurnPhase::Packets, || {
                                player.process_inbound_packets(&packet_budget);
                                self.flush_output_signal_queue();
                            });
                        });
                        self.par_player_turns(&players, |player| {
                            scope.player_element(player, TurnPhase::PlayerTick, || {
                                player.tick(server);
                                self.flush_output_signal_queue();
                            });
                        });
                    });
                });
            });
            drop(ticking);
            // S11: a frozen tick is a tick of the region's loop too (vanilla records the tick
            // times while frozen), so its TPS stays the tick rate.
            region.region_tick.fetch_add(1, Ordering::AcqRel);
            region
                .stats
                .record_next(i64::try_from(start.elapsed().as_nanos()).unwrap_or(i64::MAX));
            region
                .stats
                .mark_end(crate::server::regions::scheduler::mono_nanos());
        }
        self.tick_stray_players(server, regions, &strays, false);
        self.waypoints.tick(self);
    }

    /// The environment step of a region (FINAL §3.6, §3.8): the region's time advances here; the
    /// only region of a world also runs the world's step.
    pub(super) fn tick_region_environment(self: &Arc<Self>, tick: &RegionTick) {
        tick.region.rt.fetch_add(1, Ordering::AcqRel);
        if tick.world_steps {
            self.advance_world_step();
        }
    }

    /// The raids of one region: those whose centre it owns, ticked in place (FINAL §3.3). The
    /// only region of a world also ticks the raids whose centre has no owner and counts the
    /// raid tick, as the world tick does; with several regions G does both.
    pub(super) fn tick_region_raids(self: &Arc<Self>, tick: &RegionTick) {
        let regions = &tick.regions;
        let me = tick.region.id;
        let world_steps = tick.world_steps;
        raid::Raids::tick_where(&self.raids, self, world_steps, |center| {
            regions
                .owner_id(center.chunk_position())
                .map_or(world_steps, |owner| owner == me)
        });
    }

    /// `update_active_chunks` of one region (FINAL §3.6): tracker entries tagged with this
    /// region for its players and its forced chunks, its own loaded-chunk changes and block
    /// entity migrations, and the region's chunk set (active ∩ owned). Footprint deltas go to the
    /// regionizer.
    #[expect(
        clippy::too_many_lines,
        reason = "the region twin of update_world_active_chunks"
    )]
    pub(super) fn update_region_active_chunks(self: &Arc<Self>, tick: &RegionTick) {
        let regions = &tick.regions;
        let region = &tick.region;
        let now = self.region_now();
        // The one router: changes may have arrived since the G phase.
        regions.route_loaded_changes(self.level.loaded_chunk_changes(), now);
        let sim_dist = self.server.upgrade().map_or(16, |s| {
            s.advanced_config.networking.java.simulation_distance.get()
        }) as i32;
        let players = tick.players(self);
        let all_forced = self.forced_chunk_set();
        regions.sync_forced(
            &crate::server::regions::plugin_tasks::with_held(self.instance_id, &all_forced),
            now,
        );
        let forced_chunks: FxHashSet<_> = all_forced
            .into_iter()
            .filter(|chunk| tick.owns(*chunk))
            .collect();
        // Players that walked into another live region keep their entry until that region
        // takes it over (`update_region_player` retags), so this pass does not deactivate the
        // chunks around them for one tick (a merge may be pending between the two).
        let spectators_generate_chunks =
            self.level_info.load().game_rules.spectators_generate_chunks;
        let mut keep_players: FxHashSet<_> = self
            .players
            .load()
            .iter()
            .filter(|player| {
                let base = player.get_entity();
                !base.is_removed()
                    && (spectators_generate_chunks || !player.is_spectator())
                    && regions
                        .owner_id(base.chunk_pos.load())
                        .is_some_and(|owner| owner != region.id)
            })
            .map(|player| player.gameprofile.id)
            .collect();
        // The region keeps no second reference to the world's set while it is rebuilt, so
        // `Arc::make_mut` below does not copy the whole set.
        if Arc::ptr_eq(
            &region.chunk_set.load(),
            &*self
                .active_chunks
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        ) {
            region.chunk_set.store(Arc::default());
        }
        let mut tracker = self
            .active_chunk_tracker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut active_chunks = self
            .active_chunks
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut newly_active = Vec::new();
        let mut migrations = Vec::new();
        let mut loaded_for_poi = FxHashSet::default();
        let mut unreadable = FxHashSet::default();
        let mut current_players = FxHashSet::default();
        tracker.removed_log = Some(Vec::new());

        for player in &players {
            if player.is_spectator() && !spectators_generate_chunks {
                continue;
            }
            let id = player.gameprofile.id;
            current_players.insert(id);
            tracker.update_region_player(
                region.id,
                id,
                ActivePlayerArea {
                    center: player.get_entity().chunk_pos.load(),
                    simulation_distance: sim_dist,
                },
                Arc::make_mut(&mut active_chunks),
                &mut newly_active,
            );
        }
        keep_players.extend(current_players.iter().copied());
        tracker.remove_region_players_except(
            region.id,
            &keep_players,
            Arc::make_mut(&mut active_chunks),
        );
        tracker.sync_region_forced(
            region.id,
            &forced_chunks,
            Arc::make_mut(&mut active_chunks),
            &mut newly_active,
        );

        for pos in &newly_active {
            loaded_for_poi.insert(*pos);
            if self.level.is_chunk_loaded(pos) && tracker.loaded_active_chunks.insert(*pos) {
                migrations.push(*pos);
            }
        }
        while let Some(change) = region.hot.pending_chunk_changes.pop() {
            match change {
                LoadedChunkChange::Loaded(pos) => {
                    self.level.resume_scheduled_ticks(pos);
                    self.loaded_chunks_to_announce.push(pos);
                    loaded_for_poi.insert(pos);
                    if self.level.is_chunk_unreadable(&pos) {
                        unreadable.insert(pos);
                    }
                    if active_chunks.contains(&pos)
                        && self.level.is_chunk_loaded(&pos)
                        && tracker.loaded_active_chunks.insert(pos)
                    {
                        migrations.push(pos);
                    }
                }
                LoadedChunkChange::Unloaded(pos) => {
                    if !self.level.is_chunk_loaded(&pos) {
                        tracker.loaded_active_chunks.remove(&pos);
                    }
                }
            }
        }
        let mut pending_migrations = FxHashSet::default();
        {
            // The world's queue is shared by its regions, which tick at the same time on their
            // own loops (S9): each takes its own positions and puts the others back in one
            // step, so no region sees the queue while another holds its entries (a region
            // would miss them for a tick). Keyed by chunk, owner looked up now: the per-region
            // queue of FINAL §3.3 without a hand-over at merges and splits.
            let _drain = BLOCK_ENTITY_MIGRATION_DRAIN
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut foreign_migrations = Vec::new();
            while let Some(pos) = self.pending_block_entity_migrations.pop() {
                if tick.owns(pos) {
                    pending_migrations.insert(pos);
                } else {
                    foreign_migrations.push(pos);
                }
            }
            for pos in foreign_migrations {
                self.pending_block_entity_migrations.push(pos);
            }
        }
        for pos in pending_migrations {
            if active_chunks.contains(&pos) && self.level.is_chunk_loaded(&pos) {
                migrations.push(pos);
            }
        }
        let removed = tracker.removed_log.take().unwrap_or_default();
        drop(active_chunks);
        drop(tracker);
        regions.active_edges(&newly_active, &removed, now);
        let spawnable_chunks = self.count_natural_spawn_chunks(
            players
                .iter()
                .filter(|player| spectators_generate_chunks || !player.is_spectator())
                .map(|player| player.get_entity().chunk_pos.load()),
        );
        for pos in loaded_for_poi {
            self.index_test_instance_pois(pos);
        }
        for pos in migrations {
            self.migrate_pending_block_entities(pos);
            if !self.post_process_generation(pos) {
                self.pending_block_entity_migrations.push(pos);
            }
        }
        self.announce_loaded_chunks();
        if !unreadable.is_empty() {
            let world = self.clone();
            self.level
                .spawn_task(async move { world.unload_entities_in_chunks(&unreadable).await });
        }
        for pos in forced_chunks {
            self.activate_forced_entity_chunk(pos);
        }

        // The only region of a world counts every mob, as `global` does; with several regions
        // each region has its own mob caps over its own chunks (FINAL §3.3, Folia).
        if tick.world_steps {
            region.spawn_state.store(None);
            self.spawn_state.store(Arc::new(SpawnState::new(
                spawnable_chunks,
                &self.entities,
                self,
            )));
        } else {
            let entities = self.entities.load();
            let own = entities
                .iter()
                .filter(|entity| tick.owns(entity.get_entity().chunk_pos.load()));
            region
                .spawn_state
                .store(Some(Arc::new(SpawnState::from_entities(
                    spawnable_chunks,
                    own,
                    self,
                ))));
        }

        // The region's chunk set: active ∩ owned. The only region of a world that owns every
        // active chunk shares the world's set, so it iterates exactly what `global` iterates.
        let active = self
            .active_chunks
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let owned: FxHashSet<_> = active
            .iter()
            .filter(|chunk| tick.owns(**chunk))
            .copied()
            .collect();
        if owned.len() == active.len() {
            region.chunk_set.store(active);
        } else {
            region.chunk_set.store(Arc::new(owned));
        }
    }

    /// Loads the entities of a forced chunk once, as `update_world_active_chunks` does.
    fn activate_forced_entity_chunk(self: &Arc<Self>, pos: Vector2<i32>) {
        if !self.level.is_chunk_loaded(&pos)
            || self.level.is_chunk_unreadable(&pos)
            || self
                .level
                .read_entity_chunk_sync(&pos, |chunk| chunk.live.load(Ordering::Acquire))
                .unwrap_or(false)
        {
            return;
        }
        let mut pending = self
            .pending_forced_entity_chunks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !pending.insert(pos) {
            return;
        }
        drop(pending);
        let world = self.clone();
        if self
            .level
            .spawn_task(async move {
                // Removed from the pending set also when the task unwinds, or the chunk's
                // entities would never load again; kept until a queued activation ran (S8).
                let pending = super::region_access::PendingForcedChunk(world.clone(), pos);
                let chunk = world.level.get_entity_chunk(pos).await;
                if world.is_forced_or_watched(pos) {
                    // S8 glue: as the chunk's owner (FINAL §3.11 "chunk-load entities").
                    world.activate_forced_entity_chunk_as_owner(chunk, pending);
                }
            })
            .is_none()
        {
            self.pending_forced_entity_chunks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&pos);
        }
    }

    /// The block events waiting in this world, world queue first, then each region's in
    /// sequence order (golden hashes, debugging).
    pub fn waiting_block_events(&self) -> Vec<crate::block::BlockEvent> {
        let mut events = Vec::new();
        {
            let mut queue = self
                .synced_block_event_queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut popped = Vec::new();
            while let Some(event) = queue.pop() {
                popped.push(event);
            }
            for event in popped {
                events.push(event);
                queue.push(event);
            }
        }
        if let Some(regions) = self.regions.get() {
            events.extend(regions.orphan_block_events());
            for region in regions.regions() {
                let queue = region
                    .hot
                    .block_events
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                events.extend(queue.iter().map(|(_, event)| *event));
            }
        }
        events
    }
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    use pumpkin_data::dimension::Dimension;
    use pumpkin_util::math::position::BlockPos;
    use pumpkin_util::math::vector2::Vector2;

    use crate::server::Server;
    use crate::server::regions::gate::{OwnershipChecks, with_ownership_checks};
    use crate::server::regions::region::with_region;
    use crate::server::regions::regionizer::RegionizerConfig;
    use crate::world::World;

    fn load(world: &World, chunks: impl IntoIterator<Item = (i32, i32)>) {
        for (x, z) in chunks {
            world.level.loaded_chunks.insert(
                Vector2::new(x, z),
                pumpkin_world::chunk::ChunkData::empty_sync(x, z),
            );
        }
    }

    fn step(server: &Arc<Server>) {
        server.tick_rate_manager.tick();
        server.tick();
        server.update_tick_times(50_000_000);
    }

    /// Writes go to the hot structures of the region that owns the position, and code of a
    /// region reads the region's time and `handling_tick`.
    #[tokio::test(flavor = "multi_thread")]
    async fn writes_follow_the_owner_and_regions_tick_in_lockstep()
    -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let server = crate::entity::ai::test_support::server(&folder).await?;
        let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
        load(&world, (-1..=1).flat_map(|x| (-1..=1).map(move |z| (x, z))));
        let regions = world.enable_regions(RegionizerConfig::default())?;
        assert_eq!(regions.region_count(), 1);
        let near = regions.regions()[0].clone();

        let pos = BlockPos::new(3, 64, 3);
        world.add_synced_block_event(pos, 1, 2);
        world.register_block_change(pos, pumpkin_data::Block::STONE.default_state.id);
        assert_eq!(
            near.hot
                .block_events
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len(),
            1
        );
        assert_eq!(world.waiting_block_events().len(), 1);
        assert_eq!(
            near.hot
                .unsent
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len(),
            1
        );
        world.flush_block_updates();
        assert!(
            near.hot
                .unsent
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_empty()
        );

        // Region code reads the region's clock and flag; other code the world's.
        let age = world.get_world_age();
        near.rt.store(age + 40, Ordering::Relaxed);
        near.hot.handling_tick.store(true, Ordering::Relaxed);
        with_region(&near, || {
            assert_eq!(world.get_world_age(), age + 40);
            assert!(world.is_handling_tick());
        });
        assert_eq!(world.get_world_age(), age);
        assert!(!world.is_handling_tick());
        near.rt.store(age, Ordering::Relaxed);
        near.hot.handling_tick.store(false, Ordering::Relaxed);

        // A far loaded chunk is a second region; G then runs the world step and both regions
        // tick once per server tick.
        load(&world, [(1000, 1000)]);
        regions.loaded([Vector2::new(1000, 1000)]);
        assert_eq!(regions.region_count(), 2);
        let far = regions
            .region_of_chunk(Vector2::new(1000, 1000))
            .ok_or("far region")?;
        assert_ne!(far.id, near.id);
        let raid_ticks = raid_tick_counter(&world);
        let cat_before = world.cat_spawner.next_tick();
        for _ in 0..3 {
            step(&server);
        }
        assert_eq!(world.world_clock_age(), age + 3);
        // G runs what vanilla runs once per level tick: the raid tick and the special spawners.
        assert_eq!(raid_tick_counter(&world), raid_ticks + 3);
        let cat_after = world.cat_spawner.next_tick();
        assert!(
            cat_after == cat_before - 3 || cat_after == 1200 - 2,
            "the special spawners advance once per world tick ({cat_before} -> {cat_after})"
        );
        for region in [&near, &far] {
            assert_eq!(region.region_tick.load(Ordering::Relaxed), 3);
            assert_eq!(region.game_time(), age + 3);
        }
        // The block event waited for an active chunk: nothing forces these chunks active.
        assert_eq!(world.waiting_block_events().len(), 1);
        server.shutdown().await;
        Ok(())
    }

    fn raid_tick_counter(world: &World) -> u64 {
        world
            .raids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .tick_counter
    }

    /// A block event queued for a chunk without an owner waits in the world queue; the G phase
    /// moves it to the region that owns the chunk later, once, and runs it when the chunk ticks.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_waiting_world_block_event_moves_to_the_later_owner()
    -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let world = crate::entity::ai::test_support::world(&folder);
        load(&world, [(0, 0)]);
        let regions = world.enable_regions(RegionizerConfig::default())?;
        let far = BlockPos::new(1000 * 16 + 1, 64, 1);
        world.add_synced_block_event(far, 1, 2);
        assert_eq!(world.waiting_block_events().len(), 1);
        world.route_waiting_block_events(&regions);
        assert!(regions.region_of_chunk(far.chunk_position()).is_none());
        assert_eq!(
            world.waiting_block_events().len(),
            1,
            "still waits, unowned"
        );

        load(&world, [(1000, 0)]);
        regions.loaded([Vector2::new(1000, 0)]);
        let owner = regions
            .region_of_chunk(far.chunk_position())
            .ok_or("an owner")?;
        // The same event also queued in the owner's queue meanwhile: it runs once.
        world.add_synced_block_event(far, 1, 2);
        world.route_waiting_block_events(&regions);
        let queued = owner
            .hot
            .block_events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        assert_eq!(queued, 1);
        assert_eq!(world.waiting_block_events().len(), 1);
        Ok(())
    }

    /// FINAL §3.11/§6: an entity moved during its owner's code may enter another region's or an
    /// unowned chunk; another region moving it is reported; an entity not in the world yet is
    /// not checked; a reported move leaves `pos` and `chunk_pos` together. The chunk system's
    /// entity load from a task (no region context) is accepted while regions tick.
    #[tokio::test(flavor = "multi_thread")]
    async fn entity_moves_follow_the_mover_and_chunk_loads_are_accepted()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::entity::{Entity, EntityBase};
        use pumpkin_data::entity::EntityType;
        use pumpkin_util::math::vector3::Vector3;

        let folder = tempfile::tempdir()?;
        let world = crate::entity::ai::test_support::world(&folder);
        load(&world, [(0, 0), (1000, 0)]);
        let regions = world.enable_regions(RegionizerConfig::default())?;
        let mine = regions.region_of_chunk(Vector2::new(0, 0)).ok_or("mine")?;
        let theirs = regions
            .region_of_chunk(Vector2::new(1000, 0))
            .ok_or("theirs")?;
        let make = |x: f64| -> Arc<dyn EntityBase> {
            Arc::new(
                crate::entity::decoration::end_crystal::EndCrystalEntity::new(Entity::new(
                    world.clone(),
                    Vector3::new(x, 64.0, 0.5),
                    &EntityType::END_CRYSTAL,
                )),
            )
        };
        with_ownership_checks(OwnershipChecks::Panic, || {
            let _ticking = regions.ticking_guard();
            // Not in the world yet: positioned freely, from anywhere.
            let loose = make(0.5);
            loose
                .get_entity()
                .set_pos(Vector3::new(1000.0 * 16.0 + 0.5, 64.0, 0.5));
            // A chunk load from a task adds entities into an owned chunk.
            let loaded = make(0.5);
            assert!(crate::server::regions::region::chunk_system_write(|| {
                world.add_entity_silent(loaded.clone())
            }));
            let outside = catch_unwind(AssertUnwindSafe(|| {
                world.add_entity_silent(make(1.5));
            }));
            assert!(
                outside.is_err(),
                "an add from outside the regions is reported"
            );
            // Its owner moves it across the border and into an unloaded chunk.
            with_region(&mine, || {
                loaded
                    .get_entity()
                    .set_pos(Vector3::new(1000.0 * 16.0 + 1.5, 64.0, 0.5));
            });
            assert_eq!(loaded.get_entity().chunk_pos.load(), Vector2::new(1000, 0));
            with_region(&theirs, || {
                loaded
                    .get_entity()
                    .set_pos(Vector3::new(-5000.0 * 16.0, 64.0, 0.5));
            });
            // Moved by a region that does not own it: reported, position still consistent.
            with_region(&theirs, || {
                loaded.get_entity().set_pos(Vector3::new(0.5, 64.0, 0.5));
            });
            let wrong = catch_unwind(AssertUnwindSafe(|| {
                with_region(&theirs, || {
                    loaded
                        .get_entity()
                        .set_pos(Vector3::new(1000.0 * 16.0 + 2.5, 64.0, 0.5));
                });
            }));
            assert!(wrong.is_err(), "a move by a non-owner is reported");
            assert_eq!(loaded.get_entity().chunk_pos.load(), Vector2::new(1000, 0));
        });
        Ok(())
    }

    /// A region the regionizer marked dead after the pass took its snapshot is skipped and
    /// stays dead.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_dead_region_is_not_revived_by_its_pass() -> Result<(), Box<dyn std::error::Error>> {
        use crate::server::regions::region::{STATE_DEAD, STATE_FREE};
        let folder = tempfile::tempdir()?;
        let world = crate::entity::ai::test_support::world(&folder);
        load(&world, [(0, 0)]);
        let regions = world.enable_regions(RegionizerConfig::default())?;
        let region = regions.regions()[0].clone();
        region.state.store(STATE_DEAD, Ordering::Release);
        assert!(World::claim_region(&region).is_none());
        assert_eq!(region.state.load(Ordering::Acquire), STATE_DEAD);
        region.state.store(STATE_FREE, Ordering::Release);
        let claim = World::claim_region(&region).ok_or("free region")?;
        assert!(World::claim_region(&region).is_none(), "claimed once");
        drop(claim);
        assert_eq!(region.state.load(Ordering::Acquire), STATE_FREE);
        Ok(())
    }

    /// One region with a player: the active chunks equal `global`'s, the player's packets and
    /// tick run once per pass, also while frozen, and a player who stands in no region while
    /// frozen gets one and keeps being ticked.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_player_ticks_once_per_pass_in_region_scope_and_while_frozen()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::entity::EntityBase;
        use pumpkin_util::GameMode;
        use pumpkin_util::math::vector3::Vector3;

        let folder = tempfile::tempdir()?;
        let server = crate::entity::ai::test_support::server(&folder).await?;
        let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
        let simulated = server
            .spawn_simulated_player(
                &world,
                "Regional",
                Vector3::new(0.5, 64.0, 0.5),
                GameMode::Creative,
            )
            .await?;
        let player = simulated.player().clone();
        step(&server);
        step(&server);
        let global_active = world
            .active_chunks
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert!(!global_active.is_empty());

        let regions = world.enable_regions(RegionizerConfig::default())?;
        with_ownership_checks(OwnershipChecks::Panic, || {
            let ticks = player.tick_counter.load(Ordering::Relaxed);
            step(&server);
            assert_eq!(player.tick_counter.load(Ordering::Relaxed), ticks + 1);
            assert_eq!(regions.region_count(), 1);
            let region_active = world
                .active_chunks
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            assert_eq!(*region_active, *global_active);

            server.tick_rate_manager.set_frozen(&server, true);
            let ticks = player.tick_counter.load(Ordering::Relaxed);
            step(&server);
            assert_eq!(player.tick_counter.load(Ordering::Relaxed), ticks + 1);
            // Teleported far away while frozen: no region there yet.
            player
                .get_entity()
                .set_pos(Vector3::new(4000.0 * 16.0 + 0.5, 64.0, 0.5));
            let ticks = player.tick_counter.load(Ordering::Relaxed);
            step(&server);
            assert_eq!(player.tick_counter.load(Ordering::Relaxed), ticks + 1);
            assert!(
                regions.region_of_chunk(Vector2::new(4000, 0)).is_some(),
                "the frozen G phase pins the player's chunk"
            );
            server.tick_rate_manager.set_frozen(&server, false);
        });
        server.shutdown().await;
        Ok(())
    }

    /// FINAL §6 `assert_owned`: while regions tick, a write to another region's chunk is
    /// reported; the owner's own writes and writes in the G phase are not.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_write_into_another_region_is_reported() -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let world = crate::entity::ai::test_support::world(&folder);
        load(&world, [(0, 0), (1000, 0)]);
        let regions = world.enable_regions(RegionizerConfig::default())?;
        assert_eq!(regions.region_count(), 2);
        let mine = regions.region_of_chunk(Vector2::new(0, 0)).ok_or("mine")?;
        let theirs = Vector2::new(1000, 0);
        with_ownership_checks(OwnershipChecks::Panic, || {
            // G phase: nobody ticks.
            world.assert_owned(theirs, "test");
            let _ticking = regions.ticking_guard();
            with_region(&mine, || world.assert_owned(Vector2::new(0, 0), "test"));
            let crossed = catch_unwind(AssertUnwindSafe(|| {
                with_region(&mine, || world.assert_owned(theirs, "test"));
            }));
            assert!(crossed.is_err(), "a cross-region write must be reported");
            let outside = catch_unwind(AssertUnwindSafe(|| world.assert_owned(theirs, "test")));
            assert!(
                outside.is_err(),
                "a write from outside the regions must be reported"
            );
        });
        with_ownership_checks(OwnershipChecks::Off, || {
            let _ticking = regions.ticking_guard();
            world.assert_owned(theirs, "test");
        });
        Ok(())
    }

    /// S7: a ticket bridge between two regions merges them in the next G phase (hot structures
    /// move into the survivor in sequence order, tracker tags follow, the absorbed record is a
    /// tombstone that forwards); once the bridge's sections expired, a split separates them
    /// again and every entry goes back to the region owning its chunk.
    #[tokio::test(flavor = "multi_thread")]
    #[expect(clippy::too_many_lines, reason = "one merge and split story")]
    async fn a_bridge_merges_two_regions_and_its_expiry_splits_them()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::server::regions::region::STATE_DEAD;
        let folder = tempfile::tempdir()?;
        let world = crate::entity::ai::test_support::world(&folder);
        load(&world, [(0, 0), (40, 0)]);
        let regions = world.enable_regions(RegionizerConfig::default())?;
        assert_eq!(regions.region_count(), 2);
        let west = regions.region_of_chunk(Vector2::new(0, 0)).ok_or("west")?;
        let east = regions.region_of_chunk(Vector2::new(40, 0)).ok_or("east")?;
        // Interleaved block events in both regions, unsent changes and a torch toggle.
        for i in 0..4 {
            world.add_synced_block_event(BlockPos::new(i, 64, 0), 1, 0);
            world.add_synced_block_event(BlockPos::new(40 * 16 + i, 64, 0), 1, 0);
        }
        world.register_block_change(
            BlockPos::new(1, 64, 1),
            pumpkin_data::Block::STONE.default_state.id,
        );
        world.register_block_change(
            BlockPos::new(40 * 16 + 1, 64, 1),
            pumpkin_data::Block::STONE.default_state.id,
        );
        east.hot
            .torch_toggles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(BlockPos::new(40 * 16, 64, 0), vec![5]);
        east.rt.store(east.game_time() - 3, Ordering::Release);
        let expected_rt = west.game_time().max(east.game_time());

        // A ticket bridge from the east region towards the west one: sections 4, 3, 2.
        let bridge: Vec<_> = (16..40).map(|x| Vector2::new(x, 0)).collect();
        regions.active_edges(&bridge, &[], 10);
        assert!(regions.with_regionizer(|r| r.is_pending_merge(west.id)));
        // Clocks that differ do not happen in lockstep (the stamp shift of S10 covers them); the
        // shift is tested here for the independent loops (S9).
        with_ownership_checks(OwnershipChecks::Off, || {
            world.apply_region_changes(&regions, 10);
        });
        assert_eq!(regions.region_count(), 1);
        let (into, dead) = if west.is_dead() {
            (&east, &west)
        } else {
            (&west, &east)
        };
        assert_eq!(dead.state.load(Ordering::Acquire), STATE_DEAD);
        assert_eq!(regions.owner_id(Vector2::new(0, 0)), Some(into.id));
        assert_eq!(regions.owner_id(Vector2::new(40, 0)), Some(into.id));
        let seqs: Vec<u64> = into
            .hot
            .block_events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .map(|(seq, _)| *seq)
            .collect();
        assert_eq!(seqs.len(), 8);
        assert!(
            seqs.windows(2).all(|w| w[0] < w[1]),
            "merged by seq: {seqs:?}"
        );
        assert_eq!(
            into.hot
                .unsent
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len(),
            2
        );
        assert!(dead.hot.take_all().is_empty());
        // The clock is the later one, and the east torch time moved with it.
        assert_eq!(into.game_time(), expected_rt);
        let torch = into
            .hot
            .torch_toggles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&BlockPos::new(40 * 16, 64, 0))
            .cloned();
        assert_eq!(torch, Some(vec![8]), "the east clock was 3 behind");

        // The bridge goes away; once its sections are older than the dead-section TTL, the
        // next split check separates the two areas again.
        regions.active_edges(&[], &bridge, 20);
        world.apply_region_changes(&regions, 30);
        assert_eq!(
            regions.region_count(),
            1,
            "the dead sections still link them"
        );
        world.apply_region_changes(&regions, 200);
        assert_eq!(regions.region_count(), 2);
        let west_now = regions.region_of_chunk(Vector2::new(0, 0)).ok_or("west")?;
        let east_now = regions.region_of_chunk(Vector2::new(40, 0)).ok_or("east")?;
        assert_ne!(west_now.id, east_now.id);
        for (region, x0) in [(&west_now, 0), (&east_now, 40 * 16)] {
            let events = region
                .hot
                .block_events
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert_eq!(events.len(), 4);
            assert!(events.is_sorted_by_seq());
            assert!(
                events
                    .iter()
                    .all(|(_, e)| (e.pos.0.x - x0) < 16 && e.pos.0.x >= x0)
            );
        }
        assert_eq!(west_now.game_time(), east_now.game_time());
        assert_eq!(world.waiting_block_events().len(), 8);
        Ok(())
    }

    /// The chunk system's ticket intent is footprint (S7): a forced ticket far away creates a
    /// region before its chunk loads, and its removal leaves a dead section.
    #[tokio::test(flavor = "multi_thread")]
    async fn chunk_system_tickets_feed_the_regionizer() -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let world = crate::entity::ai::test_support::world(&folder);
        load(&world, [(0, 0)]);
        let regions = world.enable_regions(RegionizerConfig::default())?;
        let far = Vector2::new(3000, 0);
        assert!(regions.region_of_chunk(far).is_none());
        let mut loading = world
            .level
            .chunk_loading
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loading.add_ticket(
            far,
            pumpkin_world::chunk_system::ChunkLoading::FULL_CHUNK_LEVEL,
        );
        loading.send_change();
        drop(loading);
        assert!(
            regions.region_of_chunk(far).is_some(),
            "ticket intent owns the chunk"
        );
        assert!(!world.level.is_chunk_loaded(&far));
        let mut loading = world
            .level
            .chunk_loading
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loading.remove_ticket(
            far,
            pumpkin_world::chunk_system::ChunkLoading::FULL_CHUNK_LEVEL,
        );
        loading.send_change();
        drop(loading);
        let section = regions.with_regionizer(|r| r.section_of(far));
        assert!(regions.with_regionizer(|r| r.dead_since(section).is_some()));
        Ok(())
    }

    /// `[world.regions]`: `global` builds nothing, `regions` switches the world to region scope,
    /// and a config that breaks the hard gap keeps the world global.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_region_config_switches_a_world() {
        use pumpkin_config::world::{RegionMode, RegionsConfig};
        let folder = tempfile::tempdir().expect("a temporary folder");
        let world = crate::entity::ai::test_support::world(&folder);
        assert!(
            world
                .enable_regions_from_config(&RegionsConfig {
                    mode: RegionMode::Global,
                    ..RegionsConfig::default()
                })
                .is_none()
        );
        assert!(world.regions().is_none());
        let bad = RegionsConfig {
            mode: RegionMode::Regions,
            merge_link_sections: 1,
            ..RegionsConfig::default()
        };
        assert!(world.enable_regions_from_config(&bad).is_none());
        assert!(world.regions().is_none());
        let good = RegionsConfig {
            mode: RegionMode::Regions,
            hard_gap_chunks: 5,
            ..RegionsConfig::default()
        };
        let regions = world
            .enable_regions_from_config(&good)
            .expect("region scope");
        assert_eq!(regions.hard_gap_chunks(), 5);
        assert!(world.regions().is_some());
    }

    /// `global` worlds never build a region side.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_global_world_has_no_regions() {
        let folder = tempfile::tempdir().expect("a temporary folder");
        let world = crate::entity::ai::test_support::world(&folder);
        assert!(world.regions().is_none());
        assert!(world.current_region().is_none());
        world.assert_owned(Vector2::new(0, 0), "test");
    }

    /// A player or entity that moves into a region during its turn, a region that ticks later
    /// in the same pass, gets each kind of turn once per pass (vanilla ticks every entity once
    /// per level tick): the later region skips the kinds the first one ran and runs the others.
    /// The next pass runs them all again.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_mover_gets_each_turn_once_per_pass() -> Result<(), Box<dyn std::error::Error>> {
        use crate::entity::EntityBase;
        use crate::world::tick_scope::{RegionTick, TickScope, TurnPhase};
        use pumpkin_util::GameMode;
        use pumpkin_util::math::vector3::Vector3;
        use std::sync::atomic::AtomicU32;

        let folder = tempfile::tempdir()?;
        let server = crate::entity::ai::test_support::server(&folder).await?;
        let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
        load(&world, [(0, 0), (1000, 0)]);
        let simulated = server
            .spawn_simulated_player(
                &world,
                "Crosser",
                Vector3::new(0.5, 64.0, 0.5),
                GameMode::Creative,
            )
            .await?;
        let player = simulated.player().clone();
        let regions = world.enable_regions(RegionizerConfig::default())?;
        let a = regions.region_of_chunk(Vector2::new(0, 0)).ok_or("a")?;
        let b = regions.region_of_chunk(Vector2::new(1000, 0)).ok_or("b")?;
        assert_ne!(a.id, b.id);
        let tick_a = RegionTick {
            region: a,
            regions: regions.clone(),
            world_steps: false,
            pass: 0,
        };
        let tick_b = RegionTick {
            region: b,
            regions: regions.clone(),
            world_steps: false,
            pass: 0,
        };
        let (scope_a, scope_b) = (TickScope::Region(&tick_a), TickScope::Region(&tick_b));
        let runs = AtomicU32::new(0);
        let count = || {
            runs.fetch_add(1, Ordering::Relaxed);
        };
        regions.begin_pass();
        // Region A's turn moves the player into B (an end gateway, a teleport).
        scope_a.player_element(&player, TurnPhase::PlayerTick, || {
            player
                .get_entity()
                .set_pos(Vector3::new(1000.0 * 16.0 + 0.5, 64.0, 0.5));
            count();
        });
        assert_eq!(player.get_entity().chunk_pos.load(), Vector2::new(1000, 0));
        scope_b.player_element(&player, TurnPhase::PlayerTick, count);
        assert_eq!(runs.load(Ordering::Relaxed), 1, "no second player tick");
        scope_b.player_element(&player, TurnPhase::Push, count);
        assert_eq!(runs.load(Ordering::Relaxed), 2, "a kind A did not run");
        let entity: &dyn EntityBase = player.as_ref();
        scope_b.entity_element(entity, count);
        scope_b.entity_element(entity, count);
        assert_eq!(runs.load(Ordering::Relaxed), 3, "one entity turn per pass");
        regions.begin_pass();
        scope_b.player_element(&player, TurnPhase::PlayerTick, count);
        scope_b.entity_element(entity, count);
        assert_eq!(
            runs.load(Ordering::Relaxed),
            5,
            "the next pass runs them again"
        );
        server.shutdown().await;
        Ok(())
    }

    /// FINAL §5 S10: region A runs 2000 ticks behind the world clock (the test lag stands in
    /// for S9's lagging loop), region B on it. A zombified piglin made angry for 400 ticks and
    /// hit (the living damage stamp) in A moves into B: at its first turn there the lazy rebase
    /// moves its stamps by A's lag, so it stays angry for the same 400 ticks (±1) on B's clock,
    /// the damage stamp is as old as it was, and no stamp is in B's future. Back in A they move
    /// back. Saving writes world-clock values in both regions.
    #[tokio::test(flavor = "multi_thread")]
    #[expect(clippy::too_many_lines, reason = "one migration story, there and back")]
    async fn a_mob_moved_out_of_a_lagging_region_keeps_its_cooldowns()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::entity::EntityBase;
        use crate::world::tick_scope::{RegionTick, TickScope};
        use pumpkin_data::entity::EntityType;
        use pumpkin_util::math::vector3::Vector3;
        const LAG: i64 = 2000;
        const ANGER: i64 = 400;
        const HIT_AGO: i64 = 7;

        let folder = tempfile::tempdir()?;
        let server = crate::entity::ai::test_support::server(&folder).await?;
        let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
        load(&world, [(0, 0), (1000, 0)]);
        let regions = world.enable_regions(RegionizerConfig::default())?;
        let a = regions.region_of_chunk(Vector2::new(0, 0)).ok_or("a")?;
        let b = regions.region_of_chunk(Vector2::new(1000, 0)).ok_or("b")?;
        assert_ne!(a.id, b.id);
        // A world older than the lag (region times stay positive, as a real lag implies).
        world
            .level_time
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .world_age = 3 * LAG;
        a.test_lag.store(LAG, Ordering::Relaxed);
        regions.sync_lockstep_clocks(world.world_clock_age());
        assert_eq!(a.lag(), LAG);
        assert_eq!(b.lag(), 0);
        assert_eq!(b.game_time() - a.game_time(), LAG);

        let mob = crate::entity::r#type::from_type(
            &EntityType::ZOMBIFIED_PIGLIN,
            Vector3::new(0.5, 64.0, 0.5),
            &world,
            uuid::Uuid::new_v4(),
        );
        let entity: &dyn EntityBase = mob.as_ref();
        let neutral = || {
            entity
                .get_mob()
                .and_then(|m| m.as_neutral())
                .expect("a neutral mob")
        };
        let living = entity.get_living_entity().ok_or("living")?;
        let tick_a = RegionTick {
            region: a.clone(),
            regions: regions.clone(),
            world_steps: false,
            pass: 0,
        };
        let tick_b = RegionTick {
            region: b.clone(),
            regions: regions.clone(),
            world_steps: false,
            pass: 0,
        };
        let (scope_a, scope_b) = (TickScope::Region(&tick_a), TickScope::Region(&tick_b));

        regions.begin_pass();
        scope_a.entity_element(entity, || {
            let now = world.get_world_age();
            assert_eq!(now, a.game_time(), "the region's time inside its turn");
            neutral().set_time_to_remain_angry(ANGER as i32);
            living.set_last_damage_stamp_for_test(now - HIT_AGO);
        });
        assert_eq!(
            entity.get_entity().clock.load(Ordering::Relaxed),
            a.clock_id().0
        );
        let saved_in_a = entity
            .get_entity()
            .stamp_to_world(neutral().get_anger_end_time());

        // A teleport into B; B's turn adopts B's clock first.
        entity
            .get_entity()
            .set_pos(Vector3::new(1000.0 * 16.0 + 0.5, 64.0, 0.5));
        regions.begin_pass();
        let mut seen = None;
        scope_b.entity_element(entity, || {
            let now = world.get_world_age();
            seen = Some((
                neutral().get_anger_end_time() - now,
                now - living.last_damage_stamp_for_test(),
            ));
        });
        let (anger_left, hit_ago) = seen.ok_or("B gave the mob its turn")?;
        assert!(
            (anger_left - ANGER).abs() <= 1,
            "anger left in B: {anger_left}, expected {ANGER}"
        );
        assert!(
            (hit_ago - HIT_AGO).abs() <= 1,
            "damage stamp age in B: {hit_ago}"
        );
        assert!(
            neutral().get_anger_end_time() > b.game_time(),
            "still angry"
        );
        assert_eq!(
            entity
                .get_entity()
                .stamp_to_world(neutral().get_anger_end_time()),
            saved_in_a,
            "the same world-clock value saved in A and B"
        );

        // And back into A.
        entity.get_entity().set_pos(Vector3::new(0.5, 64.0, 0.5));
        regions.begin_pass();
        scope_a.entity_element(entity, || {
            let left = neutral().get_anger_end_time() - world.get_world_age();
            assert!((left - ANGER).abs() <= 1, "anger left back in A: {left}");
        });
        server.shutdown().await;
        Ok(())
    }

    /// S10 review fixes: a stamp written into an entity before its first turn on a clock
    /// counts on the entity's clock, whoever writes it. Region A lags 2000 ticks, B none.
    /// - A mob spawned inside A's code starts on A's clock; anger and a hit set in that code
    ///   are intact at its first turn.
    /// - A write from outside every region (a command, a plugin) uses the mob's clock time.
    /// - A write from B's code into a mob that moved into B but has not turned there yet (a
    ///   teleport, an attacker in B) is moved with the mob's other stamps at its turn.
    /// - A rider on A's clock mounted on a vehicle already on B's clock takes B's clock at the
    ///   vehicle's turn.
    #[tokio::test(flavor = "multi_thread")]
    #[expect(clippy::too_many_lines, reason = "four writers, one mob")]
    async fn stamps_written_before_a_first_turn_count_on_the_entitys_clock()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::entity::EntityBase;
        use crate::world::tick_scope::{RegionTick, TickScope};
        use pumpkin_data::entity::EntityType;
        use pumpkin_util::math::vector3::Vector3;
        const LAG: i64 = 2000;

        let folder = tempfile::tempdir()?;
        let server = crate::entity::ai::test_support::server(&folder).await?;
        let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
        load(&world, [(0, 0), (1000, 0)]);
        let regions = world.enable_regions(RegionizerConfig::default())?;
        let a = regions.region_of_chunk(Vector2::new(0, 0)).ok_or("a")?;
        let b = regions.region_of_chunk(Vector2::new(1000, 0)).ok_or("b")?;
        world
            .level_time
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .world_age = 3 * LAG;
        a.test_lag.store(LAG, Ordering::Relaxed);
        regions.sync_lockstep_clocks(world.world_clock_age());
        assert_eq!(a.lag(), LAG);
        let tick_a = RegionTick {
            region: a.clone(),
            regions: regions.clone(),
            world_steps: false,
            pass: 0,
        };
        let tick_b = RegionTick {
            region: b.clone(),
            regions: regions.clone(),
            world_steps: false,
            pass: 0,
        };
        let (scope_a, scope_b) = (TickScope::Region(&tick_a), TickScope::Region(&tick_b));
        let neutral_of = |entity: &dyn EntityBase| {
            entity
                .get_mob()
                .and_then(|m| m.as_neutral())
                .map(crate::entity::mob::neutral::NeutralMob::get_anger_end_time)
                .expect("a neutral mob")
        };
        let anger_left_in = |scope: &TickScope<'_>, entity: &dyn EntityBase| {
            let mut left = None;
            scope.entity_element(entity, || {
                left = Some(neutral_of(entity) - world.get_world_age());
            });
            left.expect("the mob got its turn")
        };

        // Spawned and angered inside A's code (breeding, a spawn egg, an attacker in A).
        let mob = scope_a.element(|| {
            let mob = crate::entity::r#type::from_type(
                &EntityType::ZOMBIFIED_PIGLIN,
                Vector3::new(0.5, 64.0, 0.5),
                &world,
                uuid::Uuid::new_v4(),
            );
            let living = mob.get_living_entity().expect("living");
            living.set_last_damage_stamp_for_test(world.get_world_age() - 7);
            mob.get_mob()
                .and_then(|m| m.as_neutral())
                .expect("neutral")
                .set_time_to_remain_angry(400);
            mob
        });
        let entity: &dyn EntityBase = mob.as_ref();
        let living = entity.get_living_entity().ok_or("living")?;
        assert_eq!(
            entity.get_entity().clock.load(Ordering::Relaxed),
            a.clock_id().0,
            "born on its region's clock"
        );
        regions.begin_pass();
        let mut seen = None;
        scope_a.entity_element(entity, || {
            let now = world.get_world_age();
            seen = Some((
                neutral_of(entity) - now,
                now - living.last_damage_stamp_for_test(),
            ));
        });
        let (left, hit_ago) = seen.ok_or("A gave the mob its turn")?;
        assert!(
            (left - 400).abs() <= 1,
            "anger left at the first turn: {left}"
        );
        assert!(
            (hit_ago - 7).abs() <= 1,
            "damage age at the first turn: {hit_ago}"
        );

        // A command or a plugin outside every region angers it.
        entity
            .get_mob()
            .and_then(|m| m.as_neutral())
            .ok_or("neutral")?
            .set_time_to_remain_angry(300);
        regions.begin_pass();
        let left = anger_left_in(&scope_a, entity);
        assert!((left - 300).abs() <= 1, "anger set off-region: {left}");

        // It moves into B; B's code angers it before its first turn there.
        entity
            .get_entity()
            .set_pos(Vector3::new(1000.0 * 16.0 + 0.5, 64.0, 0.5));
        scope_b.element(|| {
            entity
                .get_mob()
                .and_then(|m| m.as_neutral())
                .expect("neutral")
                .set_time_to_remain_angry(200);
        });
        regions.begin_pass();
        let left = anger_left_in(&scope_b, entity);
        assert!(
            (left - 200).abs() <= 1,
            "anger set by B before the turn: {left}"
        );
        assert_eq!(
            entity.get_entity().clock.load(Ordering::Relaxed),
            b.clock_id().0
        );

        // A rider from A on the vehicle that is on B's clock already.
        let rider = crate::entity::r#type::from_type(
            &EntityType::ZOMBIFIED_PIGLIN,
            Vector3::new(0.5, 64.0, 0.5),
            &world,
            uuid::Uuid::new_v4(),
        );
        regions.begin_pass();
        scope_a.entity_element(rider.as_ref(), || {
            rider
                .get_mob()
                .and_then(|m| m.as_neutral())
                .expect("neutral")
                .set_time_to_remain_angry(150);
        });
        assert_eq!(
            rider.get_entity().clock.load(Ordering::Relaxed),
            a.clock_id().0
        );
        rider
            .get_entity()
            .set_pos(Vector3::new(1000.0 * 16.0 + 0.5, 64.0, 0.5));
        entity
            .get_entity()
            .passengers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(rider.clone());
        regions.begin_pass();
        scope_b.entity_element(entity, || {});
        assert_eq!(
            rider.get_entity().clock.load(Ordering::Relaxed),
            b.clock_id().0,
            "the rider adopted the vehicle's region clock"
        );
        let left = neutral_of(rider.as_ref()) - b.game_time();
        assert!((left - 150).abs() <= 1, "rider anger left on B: {left}");
        entity
            .get_entity()
            .passengers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        server.shutdown().await;
        Ok(())
    }

    /// S10 review fixes: a merge and a split move the entities onto their new owner's clock at
    /// once, while G holds the regions. West lags 2000 ticks; after the merge both mobs are on
    /// the merged clock with their anger and damage age intact, before any turn. After the
    /// split each is on its own child's clock, so when the children drift apart (west stalls
    /// 500 ticks, east runs them) each mob's anger follows its own region exactly.
    #[tokio::test(flavor = "multi_thread")]
    #[expect(clippy::too_many_lines, reason = "one merge and split story")]
    async fn merges_and_splits_put_entities_on_their_owners_clock()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::entity::EntityBase;
        use crate::world::tick_scope::{RegionTick, TickScope};
        use pumpkin_data::entity::EntityType;
        use pumpkin_util::math::vector3::Vector3;
        const LAG: i64 = 2000;
        const DRIFT: i64 = 500;

        let folder = tempfile::tempdir()?;
        let server = crate::entity::ai::test_support::server(&folder).await?;
        let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
        load(&world, [(0, 0), (40, 0)]);
        world
            .level_time
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .world_age = 3 * LAG;
        let spawn = |x: f64| {
            let mob = crate::entity::r#type::from_type(
                &EntityType::ZOMBIFIED_PIGLIN,
                Vector3::new(x, 64.0, 0.5),
                &world,
                uuid::Uuid::new_v4(),
            );
            assert!(world.add_entity_silent(mob.clone()));
            mob
        };
        let west_mob = spawn(0.5);
        let east_mob = spawn(40.0 * 16.0 + 0.5);
        let regions = world.enable_regions(RegionizerConfig::default())?;
        let west = regions.region_of_chunk(Vector2::new(0, 0)).ok_or("west")?;
        let east = regions.region_of_chunk(Vector2::new(40, 0)).ok_or("east")?;
        assert_ne!(west.id, east.id);
        west.test_lag.store(LAG, Ordering::Relaxed);
        regions.sync_lockstep_clocks(world.world_clock_age());
        let anger = |mob: &Arc<dyn EntityBase>| {
            mob.get_mob()
                .and_then(|m| m.as_neutral())
                .map(crate::entity::mob::neutral::NeutralMob::get_anger_end_time)
                .expect("neutral")
        };
        let turn = |region: &Arc<crate::server::regions::region::Region>,
                    mob: &Arc<dyn EntityBase>,
                    f: &mut dyn FnMut()| {
            let tick = RegionTick {
                region: region.clone(),
                regions: regions.clone(),
                world_steps: false,
                pass: 0,
            };
            regions.begin_pass();
            TickScope::Region(&tick).entity_element(mob.as_ref(), f);
        };
        for (region, mob) in [(&west, &west_mob), (&east, &east_mob)] {
            turn(region, mob, &mut || {
                let now = world.get_world_age();
                mob.get_mob()
                    .and_then(|m| m.as_neutral())
                    .expect("neutral")
                    .set_time_to_remain_angry(400);
                mob.get_living_entity()
                    .expect("living")
                    .set_last_damage_stamp_for_test(now - 7);
            });
        }

        let bridge: Vec<_> = (16..40).map(|x| Vector2::new(x, 0)).collect();
        regions.active_edges(&bridge, &[], 10);
        with_ownership_checks(OwnershipChecks::Off, || {
            world.apply_region_changes(&regions, 10);
        });
        assert_eq!(regions.region_count(), 1);
        let into = regions.region_of_chunk(Vector2::new(0, 0)).ok_or("into")?;
        for mob in [&west_mob, &east_mob] {
            assert_eq!(
                mob.get_entity().clock.load(Ordering::Relaxed),
                into.clock_id().0,
                "on the merged clock before any turn"
            );
            let left = anger(mob) - into.game_time();
            assert!(
                (left - 400).abs() <= 1,
                "anger left after the merge: {left}"
            );
            let hit_ago = into.game_time()
                - mob
                    .get_living_entity()
                    .expect("living")
                    .last_damage_stamp_for_test();
            assert!(
                (hit_ago - 7).abs() <= 1,
                "damage age after the merge: {hit_ago}"
            );
        }

        regions.active_edges(&[], &bridge, 20);
        world.apply_region_changes(&regions, 30);
        world.apply_region_changes(&regions, 200);
        assert_eq!(regions.region_count(), 2);
        let west_now = regions.region_of_chunk(Vector2::new(0, 0)).ok_or("west")?;
        let east_now = regions.region_of_chunk(Vector2::new(40, 0)).ok_or("east")?;
        assert_ne!(west_now.id, east_now.id);
        for (region, mob) in [(&west_now, &west_mob), (&east_now, &east_mob)] {
            assert_eq!(
                mob.get_entity().clock.load(Ordering::Relaxed),
                region.clock_id().0,
                "on its child's clock right after the split"
            );
        }
        // West stalls while east and the world run DRIFT ticks.
        let split_rt = west_now.game_time();
        world
            .level_time
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .world_age += DRIFT;
        west_now.test_lag.store(DRIFT, Ordering::Relaxed);
        east_now.test_lag.store(0, Ordering::Relaxed);
        with_ownership_checks(OwnershipChecks::Off, || {
            regions.sync_lockstep_clocks(world.world_clock_age());
        });
        assert_eq!(west_now.game_time(), split_rt);
        assert_eq!(east_now.game_time(), split_rt + DRIFT);
        for (region, mob, expected) in [
            (&west_now, &west_mob, 400),
            (&east_now, &east_mob, 400 - DRIFT),
        ] {
            let mut left = None;
            turn(region, mob, &mut || {
                left = Some(anger(mob) - world.get_world_age());
            });
            let left = left.ok_or("the mob got its turn")?;
            assert!(
                (left - expected).abs() <= 1,
                "anger left after the drift: {left}, expected {expected}"
            );
        }
        server.shutdown().await;
        Ok(())
    }

    /// FINAL §3.8 in lockstep: every region reads the world's age at the G phase. A region born
    /// during a pass a tick off (its birth's world age) is set silently and ticks with the
    /// others from then on; a region that ticked and is off is reported.
    #[tokio::test(flavor = "multi_thread")]
    async fn lockstep_regions_keep_the_world_clock() -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let server = crate::entity::ai::test_support::server(&folder).await?;
        let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
        load(&world, [(0, 0)]);
        let regions = world.enable_regions(RegionizerConfig::default())?;
        let near = regions.regions()[0].clone();
        with_ownership_checks(OwnershipChecks::Panic, || {
            step(&server);
            // Born in the packet phase of the only region, before its environment step: one
            // tick behind once that step ran.
            load(&world, [(1000, 0)]);
            regions.loaded([Vector2::new(1000, 0)]);
            let born = regions
                .region_of_chunk(Vector2::new(1000, 0))
                .expect("born region");
            born.rt
                .store(world.world_clock_age() - 1, Ordering::Relaxed);
            for _ in 0..3 {
                step(&server);
                for region in [&near, &born] {
                    assert_eq!(region.game_time(), world.world_clock_age());
                }
            }
        });
        // A region that ticked and fell behind breaks the rule.
        near.rt
            .store(world.world_clock_age() - 1, Ordering::Relaxed);
        let reported = catch_unwind(AssertUnwindSafe(|| {
            with_ownership_checks(OwnershipChecks::Panic, || {
                regions.sync_lockstep_clocks(world.world_clock_age());
            });
        }));
        assert!(
            reported.is_err(),
            "a ticked region off the clock is reported"
        );
        assert_eq!(near.game_time(), world.world_clock_age());
        server.shutdown().await;
        Ok(())
    }

    /// M2 of the early final checks: a `forceload` area fed in one batch bridges two regions
    /// at once (gap 0, below the hard gap). G applies the merge in the same phase, so the next
    /// G phase finds nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_forceload_batch_fed_by_g_merges_in_the_same_phase()
    -> Result<(), Box<dyn std::error::Error>> {
        let bar: rustc_hash::FxHashSet<_> = (1..40).map(|x| Vector2::new(x, 0)).collect();
        let folder = tempfile::tempdir()?;
        let world = crate::entity::ai::test_support::world(&folder);
        load(&world, [(0, 0), (40, 0)]);
        let regions = world.enable_regions(RegionizerConfig::default())?;
        assert_eq!(regions.region_count(), 2);
        with_ownership_checks(OwnershipChecks::Panic, || {
            world
                .forced_chunks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .extend(bar.iter().copied());
            world.region_g_phase(&regions, false);
            assert_eq!(
                regions.region_count(),
                1,
                "merged in the G phase that fed it"
            );
            assert!(regions.held_chunks().is_empty(), "nobody was busy");
            world.region_g_phase(&regions, false);
        });
        Ok(())
    }

    /// M2 review: a footprint batch that bridges two regions while both are busy (admitted to
    /// ticks that run side by side) holds the chunks that came within the hard gap of the
    /// other region: they have no owner, so neither region ticks them, and the gap between what
    /// the two own stays legal. Once one of them is no longer busy, G gives the chunks to their
    /// owners; the merge then holds the idle one back, and G applies it when both are free.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_bridge_fed_while_both_partners_tick_is_held_until_one_is_free()
    -> Result<(), Box<dyn std::error::Error>> {
        let bar: rustc_hash::FxHashSet<_> = (1..40).map(|x| Vector2::new(x, 0)).collect();
        let folder = tempfile::tempdir()?;
        let world = crate::entity::ai::test_support::world(&folder);
        load(&world, [(0, 0), (40, 0)]);
        let regions = world.enable_regions(RegionizerConfig::default())?;
        let west = regions.region_of_chunk(Vector2::new(0, 0)).ok_or("west")?;
        let east = regions.region_of_chunk(Vector2::new(40, 0)).ok_or("east")?;
        let west_claim = World::claim_region(&west).ok_or("west claim")?;
        let west_tick = regions
            .begin_concurrent_tick(&west)
            .ok_or("west admitted")?;
        let east_claim = World::claim_region(&east).ok_or("east claim")?;
        let east_tick = regions
            .begin_concurrent_tick(&east)
            .ok_or("east admitted")?;
        // The world's forced chunks, so the G phases below keep the bridge.
        world
            .forced_chunks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend(bar.iter().copied());
        with_ownership_checks(OwnershipChecks::Panic, || {
            regions.sync_forced(&world.forced_chunk_set(), 1);
            let held = regions.held_chunks();
            assert!(!held.is_empty(), "the bridge came within the hard gap");
            for chunk in &held {
                assert!(regions.region_of_chunk(*chunk).is_none(), "{chunk:?} held");
            }
            // The chunks next to the regions' own chunks are not held.
            assert_eq!(regions.owner_id(Vector2::new(1, 0)), Some(west.id));
            assert_eq!(regions.owner_id(Vector2::new(39, 0)), Some(east.id));
            assert_eq!(
                regions.with_regionizer(|r| r.pending_merge_gap(west.id)),
                Some(0)
            );
            assert!(regions.must_wait_for_merge(west.id));
            assert!(regions.must_wait_for_merge(east.id));
            // What the two admitted regions own is not below the hard gap.
            regions.check_pending_merge_gaps(1);
        });
        // East's tick ends: G gives the held chunks to their owners; west still ticks, so the
        // merge waits, and east may not start a tick beside it.
        drop(east_tick);
        drop(east_claim);
        with_ownership_checks(OwnershipChecks::Panic, || {
            world.region_g_phase(&regions, false);
            assert!(regions.held_chunks().is_empty(), "released");
            assert_eq!(regions.region_count(), 2, "west is still inside its tick");
            assert!(regions.begin_concurrent_tick(&east).is_none());
            assert!(
                regions.admit_serial(&east).is_none(),
                "west's free tick runs"
            );
        });
        drop(west_tick);
        drop(west_claim);
        with_ownership_checks(OwnershipChecks::Panic, || {
            world.region_g_phase(&regions, false);
            assert_eq!(regions.region_count(), 1, "applied once both are free");
            world.region_g_phase(&regions, false);
        });
        Ok(())
    }

    /// M2 review: a parallel lockstep pass admits its regions together before any starts, so a
    /// bridge fed during the pass is held and no admitted region sits the pass out; a region
    /// whose partner is already within the limit is not admitted (`MergeWait`). The checker
    /// reports two admitted regions that own chunks below the hard gap.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_parallel_pass_admits_its_regions_before_they_feed()
    -> Result<(), Box<dyn std::error::Error>> {
        let bar: rustc_hash::FxHashSet<_> = (1..40).map(|x| Vector2::new(x, 0)).collect();
        let folder = tempfile::tempdir()?;
        let world = crate::entity::ai::test_support::world(&folder);
        load(&world, [(0, 0), (40, 0)]);
        let regions = world.enable_regions(RegionizerConfig::default())?;
        let live = regions.regions();
        let admitted = regions.admit_pass(&live);
        assert_eq!(admitted.len(), 2, "both tick in the pass");
        with_ownership_checks(OwnershipChecks::Panic, || {
            regions.sync_forced(&bar, 1);
            assert!(!regions.held_chunks().is_empty());
            regions.check_pending_merge_gaps(1);
        });
        drop(admitted);
        regions.release_holds();
        assert!(regions.held_chunks().is_empty());
        assert!(
            regions.admit_pass(&regions.regions()).is_empty(),
            "both wait for their merge"
        );
        assert!(
            regions.admit_serial(&live[0]).is_some(),
            "a serial pass ticks it: nobody ticks beside it"
        );

        // A bridge fed while only west was busy is not held; east admitted anyway (a broken
        // admission) is reported.
        let folder = tempfile::tempdir()?;
        let world = crate::entity::ai::test_support::world(&folder);
        load(&world, [(0, 0), (40, 0)]);
        let regions = world.enable_regions(RegionizerConfig::default())?;
        let west = regions.region_of_chunk(Vector2::new(0, 0)).ok_or("west")?;
        let east = regions.region_of_chunk(Vector2::new(40, 0)).ok_or("east")?;
        let west_tick = regions
            .begin_concurrent_tick(&west)
            .ok_or("west admitted")?;
        regions.sync_forced(&bar, 1);
        assert!(regions.held_chunks().is_empty(), "east was idle");
        assert!(regions.begin_concurrent_tick(&east).is_none());
        east.admitted.store(true, Ordering::Release);
        let reported = catch_unwind(AssertUnwindSafe(|| {
            with_ownership_checks(OwnershipChecks::Panic, || {
                regions.check_pending_merge_gaps(1);
            });
        }));
        east.admitted.store(false, Ordering::Release);
        assert!(reported.is_err(), "two admitted regions below the hard gap");
        drop(west_tick);
        Ok(())
    }

    /// M2 review: the bridge fed from inside a real free tick of west while east is inside its
    /// own free tick. The chunks that came within the hard gap of east are held during west's
    /// tick (west's chunk set leaves them out), and G merges the two once both ticks ended.
    #[tokio::test(flavor = "multi_thread")]
    #[expect(
        clippy::too_many_lines,
        reason = "two real free ticks and their hand-shake"
    )]
    async fn a_bridge_fed_inside_a_free_tick_is_held_while_the_partner_ticks()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::sync::atomic::AtomicBool;
        use std::time::{Duration, Instant};

        use crate::server::regions::region::{Region, TickHook};
        use crate::server::regions::scheduler::FreeTick;

        let folder = tempfile::tempdir()?;
        let server = crate::entity::ai::test_support::server(&folder).await?;
        let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
        let (west_at, east_at) = (Vector2::new(0, 0), Vector2::new(40, 0));
        {
            let mut forced = world
                .forced_chunks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for chunk in [west_at, east_at] {
                world.level.loaded_chunks.insert(
                    chunk,
                    pumpkin_world::chunk::ChunkData::empty_sync(chunk.x, chunk.y),
                );
                forced.insert(chunk);
            }
        }
        world
            .level
            .mark_chunks_as_newly_watched(&[west_at, east_at]);
        let regions = world.enable_regions(RegionizerConfig::default())?;
        let west = regions.region_of_chunk(west_at).ok_or("west")?;
        let east = regions.region_of_chunk(east_at).ok_or("east")?;
        let east_inside = Arc::new(AtomicBool::new(false));
        let west_done = Arc::new(AtomicBool::new(false));
        let seen: Arc<std::sync::Mutex<Option<(usize, bool, bool)>>> = Arc::default();
        let wait = |flag: &AtomicBool| {
            let start = Instant::now();
            while !flag.load(Ordering::Acquire) && start.elapsed() < Duration::from_secs(20) {
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        let hook: TickHook = {
            let (east_inside, west_done, seen) =
                (east_inside.clone(), west_done.clone(), seen.clone());
            let (west_id, east_id) = (west.id, east.id);
            Arc::new(
                move |world: &Arc<World>, region: &Arc<Region>, before: bool| {
                    if region.id == east_id && before {
                        east_inside.store(true, Ordering::Release);
                        wait(&west_done);
                    }
                    if region.id == west_id && !before {
                        let Some(regions) = world.regions() else {
                            return;
                        };
                        let held = regions.held_chunks();
                        let unowned = held.iter().all(|c| regions.region_of_chunk(*c).is_none());
                        let set = region.chunk_set.load();
                        let not_ticked = held.iter().all(|c| !set.contains(c));
                        *seen.lock().expect("seen") = Some((held.len(), unowned, not_ticked));
                        west_done.store(true, Ordering::Release);
                    }
                },
            )
        };
        regions.set_tick_hook(Some(hook));
        let east_driver = {
            let (server, world, regions, east) =
                (server.clone(), world.clone(), regions.clone(), east.clone());
            std::thread::spawn(move || {
                matches!(
                    world.tick_region_free(&server, &regions, &east),
                    FreeTick::Ticked
                )
            })
        };
        wait(&east_inside);
        assert!(
            east_inside.load(Ordering::Acquire),
            "east is inside its tick"
        );
        world
            .forced_chunks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend((1..40).map(|x| Vector2::new(x, 0)));
        let west_ticked = {
            let (server, world, regions, west) =
                (server.clone(), world.clone(), regions.clone(), west.clone());
            tokio::task::spawn_blocking(move || {
                matches!(
                    world.tick_region_free(&server, &regions, &west),
                    FreeTick::Ticked
                )
            })
            .await?
        };
        west_done.store(true, Ordering::Release);
        let east_ticked = east_driver.join().map_err(|_| "east's tick panicked")?;
        regions.set_tick_hook(None);
        assert!(west_ticked && east_ticked, "both ticked");
        let (held, unowned, not_ticked) = seen.lock().expect("seen").ok_or("west's hook")?;
        assert!(held > 0, "the bridge was held while east ticked");
        assert!(unowned && not_ticked, "held chunks are nobody's");
        with_ownership_checks(OwnershipChecks::Panic, || {
            world.region_g_phase(&regions, false);
            assert!(regions.held_chunks().is_empty());
            assert_eq!(regions.region_count(), 1, "merged once both ticks ended");
        });
        server.shutdown().await;
        Ok(())
    }
}
