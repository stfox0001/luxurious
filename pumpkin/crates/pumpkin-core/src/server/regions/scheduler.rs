//! Independent region loops (FINAL §3.5, step S9): driver threads that tick regions on their
//! own deadlines, earliest deadline first.
//!
//! - **Drivers** (`Region-Driver-i`, `driver_threads` of them) take the region with the earliest
//!   deadline, wait until it is due and tick it inside a rayon pool that only this tick holds
//!   ([`CachedPool`], shared by the drivers through a free list): a pool worker only ever runs
//!   jobs of the region that holds its pool, so rayon's work stealing cannot run one region's
//!   job inside another region's join (the S7 "no region barrier" item). Compensation drivers
//!   end after [`IDLE_RETIRE`] without work.
//! - **Core budget**: with `inner_parallelism = "budget"` a region's pool is as wide as the cores
//!   divided by the regions ticking at that moment (rounded down to a power of two), so one
//!   busy region gets the whole machine and many regions share it.
//! - **Catch-up**: each region has its own [`TickSchedule`] and runs today's
//!   [`apply_overload_skip`]: behind, it ticks back to back; more than 1 s + 20 ticks behind, it
//!   skips, as vanilla does.
//! - **Compensation (AR X2)**: a region thread that waits for the main token or for a plugin
//!   (`PluginManager::block_on`), or for a region a chain borrowed, marks its driver blocked
//!   ([`blocking`]). While a driver is blocked another driver may tick: an idle one is woken, or
//!   a new one is started (at most `max_compensation_drivers` extra). So a region whose plugin
//!   hangs never stops the regions that fire no events.
//! - **Modes**: the `Server-Ticker` decides each G tick whether the regions run here (free) or
//!   inside its own tick (lockstep, [`TickMode`]). A switch happens at a G tick boundary: to
//!   lockstep the loops are paused and G waits until no region is inside a tick ([`pause`]);
//!   back to free every schedule restarts at now ([`resume`]).
//! - **Stop**: [`stop`] lets every driver finish its current tick and joins it, waiting at most
//!   `shutdown_join_timeout_ms`; a driver that is still running then is reported with its
//!   region.
//!
//! [`pause`]: RegionLoops::pause
//! [`resume`]: RegionLoops::resume
//! [`stop`]: RegionLoops::stop

use std::cell::{Cell, RefCell};
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use pumpkin_config::world::{InnerParallelism, PluginTpsSource, RegionsConfig};
use rustc_hash::FxHashMap;

use super::region::Region;
use super::regionizer::RegionId;
use crate::server::Server;
use crate::server::ticker::{TickSchedule, apply_overload_skip};
use crate::world::World;

/// How long a region that could not start its tick (held by a merge, waiting for a merge, or
/// for the world's step) waits before the next try.
const RETRY_NANOS: i64 = 1_000_000;

/// A compensation driver (one beyond `driver_threads`) that found no work for this long ends.
const IDLE_RETIRE: Duration = Duration::from_secs(10);

/// Test record of the client time syncs free regions sent: `(region, game time sent, region
/// time then, region ticks done then)`.
#[cfg(test)]
pub(crate) static REGION_TIME_SYNCS: Mutex<Vec<(RegionId, i64, i64, u64)>> = Mutex::new(Vec::new());

/// Whether the loops of some server are in their shutdown bypass
/// ([`RegionLoops::set_shutdown`]): the common case is one load.
static ANY_REGION_SHUTDOWN: AtomicBool = AtomicBool::new(false);

/// Whether events fired on this thread skip their handlers (FINAL §3.12 step 2).
///
/// True on a region driver (or one of its pool threads) of loops in their shutdown bypass
/// ([`RegionLoops::set_shutdown`]). The region whose code runs here is recorded ([`RegionLoops::shutdown_bypassed`]): its tick ends
/// without the handlers' answers, so it is left out of the save. One load when no loops shut
/// down.
#[inline]
#[must_use]
pub fn region_shutdown_here() -> bool {
    ANY_REGION_SHUTDOWN.load(Ordering::Acquire) && region_shutdown_bypass()
}

#[cold]
fn region_shutdown_bypass() -> bool {
    let Some(shared) =
        DRIVER.with_borrow(|driver| driver.as_ref().and_then(|slot| slot.loops.upgrade()))
    else {
        return false;
    };
    if !shared.shutdown.load(Ordering::Acquire) {
        return false;
    }
    let mut bypassed = shared
        .bypassed
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    match super::region::current_region_id() {
        Some(id) if !bypassed.0.contains(&id) => bypassed.0.push(id),
        Some(_) => {}
        None => bypassed.1 = true,
    }
    true
}

/// Nanoseconds on one process-wide monotonic clock (for [`Region::last_free_tick_nanos`]).
#[must_use]
pub fn mono_nanos() -> i64 {
    static BASE: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    i64::try_from(BASE.get_or_init(Instant::now).elapsed().as_nanos()).unwrap_or(i64::MAX)
}

/// How the regions of the server tick in this G tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TickMode {
    /// Inside the `Server-Ticker`'s tick, one after another (lockstep-single and lockstep-all,
    /// FINAL §3.1).
    Lockstep,
    /// On the drivers, each on its own deadline (free).
    Free,
}

/// What one try to tick a region did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FreeTick {
    /// The region ran one tick.
    Ticked,
    /// The region could not start now (taken by a merge or split, waiting for a merge, or for
    /// its world's step); try again soon.
    Later,
    /// The region is dead or its world is gone.
    Gone,
}

/// The loop settings of `[world.regions]`.
#[derive(Clone, Copy, Debug)]
pub struct LoopConfig {
    /// Driver threads.
    pub drivers: usize,
    /// Extra drivers for blocked regions, at most.
    pub max_compensation: usize,
    /// Width of a region's parallel phases.
    pub inner: InnerParallelism,
    /// Lockstep while the server has exactly one region.
    pub single_region_lockstep: bool,
    /// Always lockstep.
    pub force_lockstep: bool,
    /// How long [`RegionLoops::stop`] waits for the drivers.
    pub join_timeout: Duration,
    /// Which loop's TPS plugins see (S11, `plugin_tps_source`).
    pub tps_source: PluginTpsSource,
}

impl LoopConfig {
    /// The settings of `config`; `driver_threads = 0` becomes half the cores, at least 2 and at
    /// most 16.
    #[must_use]
    pub fn from_config(config: &RegionsConfig) -> Self {
        let drivers = match config.driver_threads {
            0 => (cores() / 2).clamp(2, 16),
            n => n as usize,
        };
        Self {
            drivers,
            max_compensation: config.max_compensation_drivers as usize,
            inner: config.inner_parallelism,
            single_region_lockstep: config.single_region_lockstep,
            force_lockstep: config.force_lockstep,
            join_timeout: Duration::from_millis(config.shutdown_join_timeout_ms),
            tps_source: config.plugin_tps_source,
        }
    }
}

fn cores() -> usize {
    std::thread::available_parallelism().map_or(1, std::num::NonZero::get)
}

/// Counters of the loops (FINAL §3.14, for `/regions` in S11 and the tests).
#[derive(Debug, Default)]
pub struct LoopStats {
    /// Region ticks run on the drivers.
    pub ticks: AtomicU64,
    /// Times a blocked region let another driver tick (a waking or a new driver).
    pub compensations: AtomicU64,
    /// Drivers started beyond `driver_threads`.
    pub extra_drivers: AtomicU32,
    /// Tries that had to wait (merge, step claim, taken).
    pub retries: AtomicU64,
    /// Switches to lockstep and back.
    pub pauses: AtomicU64,
    pub resumes: AtomicU64,
}

/// One region the loops know.
struct Entry {
    region: Arc<Region>,
    world: Weak<World>,
    sched: TickSchedule,
    /// In the heap (exactly one heap item) or being ticked.
    queued: bool,
    running: bool,
}

#[derive(Default)]
struct State {
    /// `(deadline, id)` of every queued entry; the smallest first.
    heap: BinaryHeap<Reverse<(i64, RegionId)>>,
    entries: FxHashMap<RegionId, Entry>,
    /// Lockstep: no driver starts a tick.
    paused: bool,
    stopping: bool,
    /// Drivers inside a region tick, and how many of those are blocked.
    executing: u32,
    blocked: u32,
    /// Drivers waiting for work.
    idle: u32,
    /// Drivers alive.
    drivers: u32,
    /// Drivers started so far (for names and pools).
    spawned: u32,
    /// Regions ticking right now on the drivers.
    ticking: Vec<RegionId>,
    /// Instance ids of unloaded worlds (S12): [`RegionLoops::sync`] never adds their regions
    /// again.
    gone_worlds: rustc_hash::FxHashSet<u64>,
}

/// A rayon pool for one region tick at a time, with the slot its threads count their waits in.
/// Pools are shared by all drivers through a free list by width ([`Shared::checkout`]): a
/// driver takes one for one region tick and gives it back after it, so a pool worker only ever
/// runs jobs of the region that holds the pool (no stealing across regions), and the number of
/// pools is bounded by the region ticks that run at the same time.
struct CachedPool {
    pool: rayon::ThreadPool,
    slot: Arc<DriverSlot>,
}

/// A driver (or a pool) and its threads: which loops they belong to, and how many of them
/// wait.
struct DriverSlot {
    loops: Weak<Shared>,
    waiting: AtomicU32,
    /// The region a pool ticks now (S11: its waits count in the region's statistics).
    region: Mutex<Option<Arc<Region>>>,
    /// When the first of its threads started to wait ([`mono_nanos`]).
    blocked_since: AtomicI64,
}

impl DriverSlot {
    const fn new(loops: Weak<Shared>) -> Self {
        Self {
            loops,
            waiting: AtomicU32::new(0),
            region: Mutex::new(None),
            blocked_since: AtomicI64::new(0),
        }
    }

    fn set_region(&self, region: Option<Arc<Region>>) {
        *self.region.lock().unwrap_or_else(PoisonError::into_inner) = region;
    }

    /// The last waiting thread stopped: the wait counts for the region the pool ticks.
    fn add_wait(&self) {
        let waited = mono_nanos() - self.blocked_since.load(Ordering::Acquire);
        if waited > 0
            && let Some(region) = &*self.region.lock().unwrap_or_else(PoisonError::into_inner)
        {
            region
                .stats
                .wait_nanos
                .fetch_add(waited.unsigned_abs(), Ordering::Relaxed);
        }
    }
}

thread_local! {
    /// The driver this thread belongs to (the driver thread and its pool workers).
    static DRIVER: RefCell<Option<Arc<DriverSlot>>> = const { RefCell::new(None) };
    /// Nesting of [`blocking`] on this thread.
    static BLOCKING_DEPTH: Cell<u32> = const { Cell::new(0) };
}

struct Shared {
    config: LoopConfig,
    server: Weak<Server>,
    base: Instant,
    state: Mutex<State>,
    cv: Condvar,
    handles: Mutex<Vec<JoinHandle<()>>>,
    /// Free pools by width (index = log2 of the width).
    pools: Mutex<Vec<Vec<Arc<CachedPool>>>>,
    /// Pools built so far (for thread names).
    pools_built: AtomicU32,
    stats: LoopStats,
    /// Runtime switches (tests, S11 commands): `single_region_lockstep`, `force_lockstep`.
    single_region_lockstep: AtomicBool,
    force_lockstep: AtomicBool,
    started: AtomicBool,
    /// The drivers run regions right now (not paused, not stopped).
    free: AtomicBool,
    /// FINAL §3.12 step 2 (S12): set at shutdown once a driver did not end within
    /// `shutdown_join_timeout_ms`; from then on `fire_blocking` on this loops' threads returns
    /// its event uncancelled without admission, so a driver that waits for a handler can finish
    /// its tick. The main token is not closed: plugins still need it for `onDisable`. Per loops
    /// (S12 fix: a process-wide flag reached other servers' drivers in tests).
    shutdown: AtomicBool,
    /// The regions that skipped handlers in the bypass, and whether code outside any region did.
    bypassed: Mutex<(Vec<RegionId>, bool)>,
}

/// The region loops of one server (`Server::region_loops`, only in `regions` mode).
pub struct RegionLoops {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for RegionLoops {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegionLoops")
            .field("config", &self.shared.config)
            .field("free", &self.is_free())
            .finish_non_exhaustive()
    }
}

impl RegionLoops {
    /// The loops of `server` (no thread starts before the first [`Self::resume`]).
    #[must_use]
    pub fn new(server: Weak<Server>, config: LoopConfig) -> Self {
        Self {
            shared: Arc::new(Shared {
                single_region_lockstep: AtomicBool::new(config.single_region_lockstep),
                force_lockstep: AtomicBool::new(config.force_lockstep),
                config,
                server,
                base: Instant::now(),
                state: Mutex::new(State {
                    paused: true,
                    ..State::default()
                }),
                cv: Condvar::new(),
                handles: Mutex::new(Vec::new()),
                pools: Mutex::new(Vec::new()),
                pools_built: AtomicU32::new(0),
                stats: LoopStats::default(),
                started: AtomicBool::new(false),
                free: AtomicBool::new(false),
                shutdown: AtomicBool::new(false),
                bypassed: Mutex::new((Vec::new(), false)),
            }),
        }
    }

    /// The settings.
    #[must_use]
    pub fn config(&self) -> LoopConfig {
        self.shared.config
    }

    /// The counters.
    #[must_use]
    pub fn stats(&self) -> &LoopStats {
        &self.shared.stats
    }

    /// Lockstep while the server has one region (`single_region_lockstep`), switchable at run
    /// time.
    pub fn set_single_region_lockstep(&self, on: bool) {
        self.shared
            .single_region_lockstep
            .store(on, Ordering::Relaxed);
    }

    /// Always lockstep (`force_lockstep`), switchable at run time.
    pub fn set_force_lockstep(&self, on: bool) {
        self.shared.force_lockstep.store(on, Ordering::Relaxed);
    }

    /// Whether the drivers tick regions right now.
    #[must_use]
    pub fn is_free(&self) -> bool {
        self.shared.free.load(Ordering::Acquire)
    }

    /// The mode of the next G tick (FINAL §3.1): lockstep when forced, while sprinting
    /// (lockstep-all: every region runs exactly the sprint's ticks), while frozen (also while
    /// stepping, which needs frozen: the server's one step state then counts for every region,
    /// as each region ticks inside each step tick; S11 decision), while game tests run, before
    /// the plugin host installed the main token (nothing could borrow), and while the server
    /// has no region or (with `single_region_lockstep`) exactly one. Free otherwise.
    #[must_use]
    pub fn mode(&self, server: &Server, game_tests: bool) -> TickMode {
        let manager = &server.tick_rate_manager;
        if self.shared.force_lockstep.load(Ordering::Relaxed)
            || game_tests
            || manager.is_sprinting()
            || manager.is_frozen()
            || server.plugin_manager.core_roots().is_none()
        {
            return TickMode::Lockstep;
        }
        let mut count = 0usize;
        for world in server.worlds.load().iter() {
            if let Some(regions) = world.regions() {
                count += regions.region_count();
            }
        }
        if count == 0 || (count == 1 && self.shared.single_region_lockstep.load(Ordering::Relaxed))
        {
            TickMode::Lockstep
        } else {
            TickMode::Free
        }
    }

    /// Makes the loops know every live region of `worlds` and forget the dead ones. A split
    /// child takes its parent's schedule (same deadline and warning clock, so the area keeps its
    /// phase); a region with no parent is due now. G calls it at the start and, while free, at
    /// the end of every tick, so a child of a split in G's tick misses no slot of its parent.
    pub fn sync(&self, worlds: &[Arc<World>]) {
        let now = self.shared.now();
        let gone = {
            let state = self.shared.lock();
            state.gone_worlds.clone()
        };
        let mut live = Vec::new();
        for world in worlds {
            if gone.contains(&world.instance_id) {
                continue;
            }
            if let Some(regions) = world.regions() {
                for region in regions.regions() {
                    live.push((Arc::downgrade(world), region));
                }
            }
        }
        let mut state = self.shared.lock();
        let mut added = false;
        let ids: rustc_hash::FxHashSet<RegionId> = live.iter().map(|(_, r)| r.id).collect();
        for (world, region) in live {
            if state.entries.contains_key(&region.id) {
                continue;
            }
            let id = region.id;
            let parent = region.parent.load(Ordering::Relaxed);
            let sched = (parent != 0)
                .then(|| state.entries.get(&parent).map(|entry| entry.sched))
                .flatten()
                .unwrap_or(TickSchedule {
                    next_tick_nanos: now,
                    ..TickSchedule::new()
                });
            state.entries.insert(
                id,
                Entry {
                    region,
                    world,
                    sched,
                    queued: true,
                    running: false,
                },
            );
            state.heap.push(Reverse((sched.next_tick_nanos, id)));
            added = true;
        }
        // After the new entries: a parent that a split removed still lends its schedule above.
        state
            .entries
            .retain(|id, entry| entry.running || ids.contains(id));
        drop(state);
        if added {
            self.shared.cv.notify_all();
        }
    }

    /// Switches to lockstep: no driver starts a tick from now on, and this returns once no
    /// region runs inside a tick on a driver (or `stop` says to give up).
    ///
    /// A region tick that waits (for the main token, a plugin, a region a chain borrowed:
    /// [`blocking`]) is not waited for: the region is suspended and stays `Ticking`, so the
    /// lockstep pass skips it (its claim fails) and its tick ends under the access protocol, as
    /// in a parallel lockstep-all pass (FINAL §3.1, §3.9). So a hung handler never stops G or
    /// the other regions at a mode switch. The caller holds no main token and no element.
    pub fn pause(&self, stop: impl Fn() -> bool) {
        let mut state = self.shared.lock();
        if !state.paused {
            state.paused = true;
            self.shared.stats.pauses.fetch_add(1, Ordering::Relaxed);
            self.shared.set_free(false);
        }
        while state.executing.saturating_sub(state.blocked) > 0 && !stop() {
            state = self
                .shared
                .cv
                .wait_timeout(state, Duration::from_millis(20))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Switches to free: every region's schedule restarts at now (as after a sprint, FINAL
    /// §3.13), and the drivers start if this is the first time.
    pub fn resume(&self) {
        self.ensure_started();
        let now = self.shared.now();
        let mut state = self.shared.lock();
        if !state.paused || state.stopping {
            return;
        }
        state.paused = false;
        state.heap.clear();
        let mut queued = Vec::new();
        for (id, entry) in &mut state.entries {
            entry.sched = TickSchedule {
                next_tick_nanos: now,
                last_overload_warning_nanos: now,
            };
            if !entry.running {
                entry.queued = true;
                queued.push(*id);
            }
        }
        for id in queued {
            state.heap.push(Reverse((now, id)));
        }
        self.shared.stats.resumes.fetch_add(1, Ordering::Relaxed);
        self.shared.set_free(true);
        drop(state);
        self.shared.cv.notify_all();
    }

    fn ensure_started(&self) {
        if self.shared.started.swap(true, Ordering::AcqRel) {
            return;
        }
        for _ in 0..self.shared.config.drivers {
            Shared::spawn_driver(&self.shared);
        }
    }

    /// Forgets the regions of `world`, which is being unloaded (S12): `sync` never adds them
    /// again, no driver starts another tick of them, and this returns once no driver ticks one
    /// of them any more (at most `shutdown_join_timeout_ms`). Holds no main token and no element.
    /// A tick of a region in `lent` (lent to the caller's chain, S12 fix) is not waited for: it
    /// waits for that chain. Its entry goes when that tick ends.
    pub fn forget_world(&self, world: &World, lent: &[RegionId]) {
        let instance = world.instance_id;
        let mut state = self.shared.lock();
        state.gone_worlds.insert(instance);
        state
            .entries
            .retain(|_, entry| entry.running || entry.region.world_instance != instance);
        let deadline = Instant::now() + self.shared.config.join_timeout;
        loop {
            let mine: Vec<RegionId> = state
                .entries
                .iter()
                .filter(|(_, entry)| entry.region.world_instance == instance)
                .map(|(id, _)| *id)
                .collect();
            let running = mine
                .iter()
                .any(|id| state.ticking.contains(id) && !lent.contains(id));
            for id in &mine {
                if !state.ticking.contains(id) {
                    state.entries.remove(id);
                }
            }
            if !running || Instant::now() >= deadline {
                if running {
                    tracing::error!(
                        "a region of an unloaded world is still inside its tick after {} ms",
                        self.shared.config.join_timeout.as_millis()
                    );
                }
                return;
            }
            state = self
                .shared
                .cv
                .wait_timeout(state, Duration::from_millis(20))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Stops the loops: drivers finish the tick they are in and end; waits for them at most
    /// `shutdown_join_timeout_ms`. Returns the regions whose driver did not end in time (a hung
    /// plugin or lag machine, FINAL §3.12 step 2); they are reported and left running, and they
    /// keep their `Ticking` state, so a later save cut (S12) can leave them out. A driver that
    /// did not end stays known, so a second call (after [`set_region_shutdown`]) waits for it
    /// again.
    pub fn stop(&self) -> Vec<RegionId> {
        let mut state = self.shared.lock();
        state.stopping = true;
        state.paused = true;
        drop(state);
        self.shared.set_free(false);
        self.shared.cv.notify_all();
        let deadline = Instant::now() + self.shared.config.join_timeout;
        let mut hung = Vec::new();
        // A driver is pushed under the state lock in which it saw `stopping` false, so after
        // the store above no new handle appears; the loop still takes the list again until it
        // is empty.
        loop {
            let handles = std::mem::take(
                &mut *self
                    .shared
                    .handles
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner),
            );
            if handles.is_empty() {
                break;
            }
            for handle in handles {
                while !handle.is_finished() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(5));
                }
                if handle.is_finished() {
                    if handle.join().is_err() {
                        tracing::error!("a region driver ended with a panic");
                    }
                } else {
                    hung.push(handle);
                }
            }
        }
        if hung.is_empty() {
            self.shared
                .pools
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clear();
            return Vec::new();
        }
        let ticking = self.shared.lock().ticking.clone();
        for handle in &hung {
            tracing::error!(
                driver = handle.thread().name().unwrap_or("?"),
                regions = ?ticking,
                "a region driver did not finish its tick within {} ms; its region is left as it \
                 is (a plugin or a lag machine hangs it)",
                self.shared.config.join_timeout.as_millis()
            );
        }
        self.shared
            .handles
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(hung);
        ticking
    }

    /// `shutdown_join_timeout_ms` (S12: also how long the final save cut waits for the main
    /// token before it takes the regions without it).
    #[must_use]
    pub fn join_timeout(&self) -> Duration {
        self.shared.config.join_timeout
    }

    /// Starts the shutdown bypass of these loops (FINAL §3.12 step 2, [`region_shutdown_here`]).
    /// Never ended (the process stops).
    pub fn set_shutdown(&self) {
        self.shared.shutdown.store(true, Ordering::Release);
        ANY_REGION_SHUTDOWN.store(true, Ordering::Release);
    }

    /// The regions whose events skipped their handlers in the shutdown bypass, and whether
    /// events outside any region's code did (then the caller cannot tell which region).
    #[must_use]
    pub fn shutdown_bypassed(&self) -> (Vec<RegionId>, bool) {
        self.shared
            .bypassed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Drivers alive right now.
    #[must_use]
    pub fn drivers(&self) -> u32 {
        self.shared.lock().drivers
    }

    /// Regions on a driver right now.
    #[must_use]
    pub fn ticking(&self) -> Vec<RegionId> {
        self.shared.lock().ticking.clone()
    }

    /// The next deadline the loops hold for region `id` (tests).
    #[cfg(test)]
    pub(crate) fn deadline(&self, id: RegionId) -> Option<i64> {
        self.shared
            .lock()
            .entries
            .get(&id)
            .map(|entry| entry.sched.next_tick_nanos)
    }

    /// Sets the deadline of a known region (tests).
    #[cfg(test)]
    pub(crate) fn set_deadline(&self, id: RegionId, at: i64) {
        if let Some(entry) = self.shared.lock().entries.get_mut(&id) {
            entry.sched.next_tick_nanos = at;
        }
    }

    /// Forgets a region, as if the loops had never seen it (tests).
    #[cfg(test)]
    pub(crate) fn forget(&self, id: RegionId) {
        self.shared.lock().entries.remove(&id);
    }
}

impl Drop for RegionLoops {
    fn drop(&mut self) {
        let mut state = self.shared.lock();
        state.stopping = true;
        drop(state);
        self.shared.set_free(false);
        self.shared.cv.notify_all();
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn now(&self) -> i64 {
        i64::try_from(self.base.elapsed().as_nanos()).unwrap_or(i64::MAX)
    }

    fn set_free(&self, free: bool) {
        self.free.store(free, Ordering::Release);
    }

    fn spawn_driver(shared: &Arc<Self>) -> bool {
        // The whole start runs under the state lock in which `stopping` was checked, so `stop`
        // (which sets `stopping` under that lock first) always finds the handle.
        let mut state = shared.lock();
        if state.stopping {
            return false;
        }
        let index = state.spawned;
        let slot = Arc::new(DriverSlot::new(Arc::downgrade(shared)));
        let loops = Arc::clone(shared);
        let spawned = std::thread::Builder::new()
            .name(format!("Region-Driver-{index}"))
            .stack_size(crate::plugin::NATIVE_PLUGIN_STACK_SIZE)
            .spawn(move || {
                crate::plugin::run_native_plugins_on_this_thread();
                crate::block::entities::output_signal::drain_marks_on_this_thread();
                DRIVER.with_borrow_mut(|driver| *driver = Some(Arc::clone(&slot)));
                loops.driver_main();
            });
        match spawned {
            Ok(handle) => {
                state.drivers += 1;
                state.spawned += 1;
                let mut handles = shared
                    .handles
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                // Retired compensation drivers have ended: their handles go, so the list stays
                // short.
                handles.retain(|handle| !handle.is_finished());
                handles.push(handle);
                true
            }
            Err(error) => {
                tracing::error!("could not start a region driver: {error}");
                false
            }
        }
    }

    /// The loop of one driver.
    fn driver_main(self: &Arc<Self>) {
        loop {
            let Some((id, region, world, sched)) = self.next_job() else {
                break;
            };
            // A panic in a region tick ends that tick, not the driver: the claim guards restore
            // the region on unwind, and the counters below stay right (else `pause` would wait
            // for this driver forever). Logged; the region is retried at the next G tick.
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.run(&region, &world, sched)
            }))
            .unwrap_or_else(|_| {
                tracing::error!(
                    "region {id} panicked in its tick; it ticks again from the next G tick"
                );
                None
            });
            let mut state = self.lock();
            state.executing -= 1;
            state.ticking.retain(|ticking| *ticking != id);
            let now = self.now();
            let paused = state.paused;
            match outcome {
                Some(Ok(sched)) => {
                    if let Some(entry) = state.entries.get_mut(&id) {
                        entry.running = false;
                        entry.sched = sched;
                        if !paused {
                            entry.queued = true;
                            state.heap.push(Reverse((sched.next_tick_nanos, id)));
                        }
                    }
                }
                Some(Err(())) => {
                    if let Some(entry) = state.entries.get_mut(&id) {
                        entry.running = false;
                        if !paused {
                            entry.queued = true;
                            let at = entry.sched.next_tick_nanos.max(now + self.retry_nanos());
                            state.heap.push(Reverse((at, id)));
                        }
                    }
                }
                None => {
                    state.entries.remove(&id);
                }
            }
            if state.gone_worlds.contains(&region.world_instance) {
                // S12: its world was unloaded while this tick ran.
                state.entries.remove(&id);
            }
            drop(state);
            self.cv.notify_all();
        }
        // `next_job` counted this driver out under the lock in which it decided to end.
        self.cv.notify_all();
    }

    /// Waits for the next due region this driver may tick. `None` when the loops stop.
    fn next_job(&self) -> Option<(RegionId, Arc<Region>, Weak<World>, TickSchedule)> {
        let mut state = self.lock();
        loop {
            if state.stopping {
                state.drivers -= 1;
                return None;
            }
            let runnable = state.executing.saturating_sub(state.blocked);
            let may_take = !state.paused && (runnable as usize) < self.config.drivers;
            let next = state.heap.peek().map(|Reverse(item)| *item);
            let wait = match (may_take, next) {
                (true, Some((deadline, id))) => {
                    let now = self.now();
                    if deadline <= now {
                        state.heap.pop();
                        let Some(entry) = state.entries.get_mut(&id) else {
                            continue;
                        };
                        if !entry.queued || entry.running {
                            continue;
                        }
                        entry.queued = false;
                        entry.running = true;
                        let job = (
                            id,
                            Arc::clone(&entry.region),
                            entry.world.clone(),
                            entry.sched,
                        );
                        state.executing += 1;
                        state.ticking.push(id);
                        return Some(job);
                    }
                    Some(Duration::from_nanos(
                        u64::try_from(deadline - now).unwrap_or(0),
                    ))
                }
                _ => None,
            };
            let extra = state.drivers as usize > self.config.drivers;
            state.idle += 1;
            let mut retire = false;
            state = match wait {
                Some(wait) => {
                    self.cv
                        .wait_timeout(state, wait)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0
                }
                None if extra => {
                    let (state, waited) = self
                        .cv
                        .wait_timeout(state, IDLE_RETIRE)
                        .unwrap_or_else(PoisonError::into_inner);
                    retire = waited.timed_out();
                    state
                }
                None => self.cv.wait(state).unwrap_or_else(PoisonError::into_inner),
            };
            state.idle -= 1;
            // A compensation driver that found no work for `IDLE_RETIRE` ends (`driver_main`
            // counts it out), down to `driver_threads`.
            if retire
                && state.drivers as usize > self.config.drivers
                && (state.paused || state.heap.is_empty())
            {
                state.drivers -= 1;
                return None;
            }
        }
    }

    /// One try to tick `region`: `Some(Ok(next schedule))` after a tick, `Some(Err(()))` when it
    /// could not start now, `None` when it is gone.
    fn run(
        self: &Arc<Self>,
        region: &Arc<Region>,
        world: &Weak<World>,
        sched: TickSchedule,
    ) -> Option<Result<TickSchedule, ()>> {
        /// Gives the pool back after the tick, also when the tick unwinds.
        struct GiveBack<'a>(&'a Shared, Option<Arc<CachedPool>>);
        impl Drop for GiveBack<'_> {
            fn drop(&mut self) {
                if let Some(pool) = self.1.take() {
                    pool.slot.set_region(None);
                    self.0.give_back(pool);
                }
            }
        }
        let server = self.server.upgrade()?;
        let world = world.upgrade()?;
        let regions = world.regions()?.clone();
        if region.is_dead() {
            return None;
        }
        let manager = &server.tick_rate_manager;
        // S11 FIX: frozen or sprinting, no free tick starts (`tick_region_free` would say
        // `Later`); G pauses the loops at its next tick start. Answered before a pool is taken,
        // and retried a tick later, not every millisecond (`retry_nanos`).
        if manager.is_frozen() || manager.is_sprinting() {
            self.stats.retries.fetch_add(1, Ordering::Relaxed);
            return Some(Err(()));
        }
        let now = self.now();
        let tick_nanos = manager.nanoseconds_per_tick();
        let (mut next, skipped) = apply_overload_skip(sched, now, tick_nanos);
        // sandfix: the deadline of this tick, for the portal copy hand-off.
        region
            .tick_deadline_nanos
            .store(next.next_tick_nanos, Ordering::Release);
        let width = self.width();
        let cached = self.checkout(width)?;
        cached.slot.set_region(Some(Arc::clone(region)));
        let give_back = GiveBack(self, Some(Arc::clone(&cached)));
        let started = mono_nanos();
        let outcome = cached
            .pool
            .install(|| world.tick_region_free(&server, &regions, region));
        drop(give_back);
        match outcome {
            FreeTick::Ticked => {
                // S11: the EDF queue delay, how late the tick started behind its deadline.
                if let Ok(late) = u64::try_from(now - sched.next_tick_nanos) {
                    region
                        .stats
                        .queue_delay_nanos
                        .fetch_add(late, Ordering::Relaxed);
                }
                // Read by the lockstep pass right after a switch (`Region::last_free_tick_nanos`);
                // stored before `driver_main` counts the tick out, so `pause` sees it.
                region
                    .last_free_tick_nanos
                    .store(started, Ordering::Release);
                if let Some((behind_ms, ticks)) = skipped {
                    tracing::warn!(
                        "Can't keep up! Region {} is overloaded. Running {behind_ms}ms or {ticks} \
                         ticks behind",
                        region.id
                    );
                }
                self.stats.ticks.fetch_add(1, Ordering::Relaxed);
                next.next_tick_nanos += tick_nanos;
                Some(Ok(next))
            }
            FreeTick::Later => {
                self.stats.retries.fetch_add(1, Ordering::Relaxed);
                Some(Err(()))
            }
            FreeTick::Gone => None,
        }
    }

    /// How long a region that could not start waits before its next try: [`RETRY_NANOS`], or
    /// one tick while the server is frozen or sprinting (S11 FIX): then no free tick can start
    /// until G pauses the loops, whose `resume` queues every region again.
    fn retry_nanos(&self) -> i64 {
        self.server.upgrade().map_or(RETRY_NANOS, |server| {
            let manager = &server.tick_rate_manager;
            if manager.is_frozen() || manager.is_sprinting() {
                manager.nanoseconds_per_tick().max(RETRY_NANOS)
            } else {
                RETRY_NANOS
            }
        })
    }

    /// The width of the next region tick's parallel phases (FINAL §3.5 "core budget").
    fn width(&self) -> usize {
        let cores = cores();
        let width = match self.config.inner {
            InnerParallelism::Serial => 1,
            InnerParallelism::Full => cores,
            InnerParallelism::Budget => {
                let busy = self.lock().executing.max(1) as usize;
                (cores / busy).max(1)
            }
        };
        // Down to a power of two, so few pool sizes exist.
        1 << (usize::BITS - 1 - width.leading_zeros())
    }

    /// A free pool of `width` threads (built when none is free), for one region tick.
    fn checkout(self: &Arc<Self>, width: usize) -> Option<Arc<CachedPool>> {
        let bucket = width.trailing_zeros() as usize;
        {
            let mut pools = self.pools.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(pool) = pools.get_mut(bucket).and_then(Vec::pop) {
                return Some(pool);
            }
        }
        let index = self.pools_built.fetch_add(1, Ordering::Relaxed);
        let slot = Arc::new(DriverSlot::new(Arc::downgrade(self)));
        let workers = Arc::clone(&slot);
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(width)
            .thread_name(move |i| format!("Region-Pool-{index}-{width}-{i}"))
            .stack_size(crate::plugin::NATIVE_PLUGIN_STACK_SIZE)
            .start_handler(move |_| {
                crate::plugin::run_native_plugins_on_this_thread();
                crate::block::entities::output_signal::drain_marks_on_this_thread();
                DRIVER.with_borrow_mut(|driver| *driver = Some(Arc::clone(&workers)));
            })
            .build();
        match pool {
            Ok(pool) => Some(Arc::new(CachedPool { pool, slot })),
            Err(error) => {
                tracing::error!("could not build a region pool: {error}");
                None
            }
        }
    }

    /// Puts a pool back on the free list after its region tick.
    fn give_back(&self, pool: Arc<CachedPool>) {
        debug_assert_eq!(pool.slot.waiting.load(Ordering::Acquire), 0);
        let bucket = pool.pool.current_num_threads().trailing_zeros() as usize;
        let mut pools = self.pools.lock().unwrap_or_else(PoisonError::into_inner);
        if pools.len() <= bucket {
            pools.resize_with(bucket + 1, Vec::new);
        }
        pools[bucket].push(pool);
    }

    /// A thread of a driver started to wait (the first of its driver's threads).
    fn driver_blocked(self: &Arc<Self>) {
        let spawn = {
            let mut state = self.lock();
            state.blocked += 1;
            let waiting = !state.heap.is_empty() && !state.paused && !state.stopping;
            if waiting {
                self.stats.compensations.fetch_add(1, Ordering::Relaxed);
            }
            let extra = (state.drivers as usize).saturating_sub(self.config.drivers);
            waiting && state.idle == 0 && extra < self.config.max_compensation
        };
        if spawn && Self::spawn_driver(self) {
            self.stats.extra_drivers.fetch_add(1, Ordering::Relaxed);
        }
        self.cv.notify_all();
    }

    /// The last waiting thread of a driver stopped waiting.
    fn driver_unblocked(&self) {
        let mut state = self.lock();
        state.blocked = state.blocked.saturating_sub(1);
        drop(state);
        self.cv.notify_all();
    }
}

/// Runs `f`, a wait of region code, with the thread's driver counted as blocked.
///
/// The wait is for something else: the main token, a plugin handler, a region a chain
/// borrowed (FINAL §3.5 "compensation"). Meanwhile another driver may tick the next due
/// region. Outside the region loops (G, the network, `global`) this is one thread-local read.
pub fn blocking<R>(f: impl FnOnce() -> R) -> R {
    struct Unblock(Arc<DriverSlot>);
    impl Drop for Unblock {
        fn drop(&mut self) {
            BLOCKING_DEPTH.set(BLOCKING_DEPTH.get() - 1);
            if self.0.waiting.fetch_sub(1, Ordering::AcqRel) == 1 {
                self.0.add_wait();
                if let Some(loops) = self.0.loops.upgrade() {
                    loops.driver_unblocked();
                }
            }
        }
    }
    if BLOCKING_DEPTH.get() > 0 {
        return f();
    }
    let Some(slot) = DRIVER.with_borrow(Clone::clone) else {
        return f();
    };
    let _trace = super::trace::waiting(super::trace::Wait::DriverBlocked, 0);
    BLOCKING_DEPTH.set(BLOCKING_DEPTH.get() + 1);
    if slot.waiting.fetch_add(1, Ordering::AcqRel) == 0 {
        slot.blocked_since.store(mono_nanos(), Ordering::Release);
        if let Some(loops) = slot.loops.upgrade() {
            loops.driver_blocked();
        }
    }
    let _unblock = Unblock(slot);
    f()
}

/// Whether this thread is a region driver or one of its pool threads.
#[must_use]
pub fn on_driver_thread() -> bool {
    DRIVER.with_borrow(Option::is_some)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    use pumpkin_config::world::InnerParallelism;
    use pumpkin_data::dimension::Dimension;
    use pumpkin_util::math::vector2::Vector2;

    use super::{LoopConfig, RegionLoops, TickMode};
    use crate::server::Server;
    use crate::server::regions::region::{Region, TickHook};
    use crate::server::regions::regionizer::RegionizerConfig;
    use crate::server::regions::roots::test_roots::{MAIN_TOKEN_TESTS, roots};
    use crate::server::ticker::Ticker;
    use crate::world::World;

    const A: Vector2<i32> = Vector2::new(0, 0);
    const B: Vector2<i32> = Vector2::new(1000, 0);

    fn config(drivers: usize, max_compensation: usize) -> LoopConfig {
        LoopConfig {
            drivers,
            max_compensation,
            inner: InnerParallelism::Budget,
            single_region_lockstep: true,
            force_lockstep: false,
            join_timeout: Duration::from_secs(10),
            tps_source: pumpkin_config::world::PluginTpsSource::MinWithPlayers,
        }
    }

    /// A server whose overworld has two regions (forced chunks at A and B), the test core
    /// roots, and region loops with `loops`.
    async fn two_regions(
        folder: &tempfile::TempDir,
        loops: LoopConfig,
    ) -> Result<(Arc<Server>, Arc<World>, Arc<Region>, Arc<Region>), Box<dyn std::error::Error>>
    {
        let server = crate::entity::ai::test_support::server(folder).await?;
        let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
        {
            let mut forced = world
                .forced_chunks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for chunk in [A, B] {
                world.level.loaded_chunks.insert(
                    chunk,
                    pumpkin_world::chunk::ChunkData::empty_sync(chunk.x, chunk.y),
                );
                forced.insert(chunk);
            }
        }
        world.level.mark_chunks_as_newly_watched(&[A, B]);
        let regions = world.enable_regions(RegionizerConfig::default())?;
        assert_eq!(regions.region_count(), 2);
        let a = regions.region_of_chunk(A).ok_or("a")?;
        let b = regions.region_of_chunk(B).ok_or("b")?;
        assert!(server.plugin_manager.install_core_roots(roots()));
        assert!(server.set_region_loops(loops));
        Ok((server, world, a, b))
    }

    /// Runs the real `Server-Ticker` for `run`, then stops it and joins the loops.
    fn run_ticker(server: &Arc<Server>, run: Duration, during: impl FnOnce()) {
        let ticker = {
            let server = server.clone();
            std::thread::Builder::new()
                .name("Server-Ticker-test".into())
                .spawn(move || Ticker::run(&server))
                .expect("ticker thread")
        };
        let start = Instant::now();
        during();
        if let Some(left) = run.checked_sub(start.elapsed()) {
            std::thread::sleep(left);
        }
        server.stop();
        ticker.join().expect("the ticker ends");
        assert!(
            server.stop_region_loops().is_empty(),
            "every driver ended in time"
        );
        assert_eq!(server.region_loops().map(|loops| loops.drivers()), Some(0));
    }

    fn ticks(region: &Region) -> u64 {
        region.region_tick.load(Ordering::Acquire)
    }

    /// Counters of one moment: G ticks, A's ticks, B's ticks, B's time, the world's time.
    #[derive(Clone, Copy, Debug)]
    struct Sample {
        g: u64,
        a: u64,
        b: u64,
        b_time: i64,
        world_time: i64,
    }

    fn sample(server: &Server, world: &World, a: &Region, b: &Region) -> Sample {
        Sample {
            g: u64::from(server.tick_count.load(Ordering::Relaxed).unsigned_abs()),
            a: ticks(a),
            b: ticks(b),
            b_time: b.game_time(),
            world_time: world.world_clock_age(),
        }
    }

    /// Per second between two samples `seconds` apart: (G, A, B, B's time, world time).
    fn rates(from: Sample, to: Sample, seconds: f64) -> (f64, f64, f64, f64, f64) {
        (
            (to.g - from.g) as f64 / seconds,
            (to.a - from.a) as f64 / seconds,
            (to.b - from.b) as f64 / seconds,
            (to.b_time - from.b_time) as f64 / seconds,
            (to.world_time - from.world_time) as f64 / seconds,
        )
    }

    /// FINAL §5 S9 independence: region A sleeps 200 ms in every tick (about 5 TPS); region B
    /// and G stay at 20 TPS, and B's time and the world's time advance 20 per second. Measured
    /// over 5 s after a 1 s warm-up. The bound is ±0.5 TPS, not the gate's ±0.1: the unit test
    /// shares the machine with the rest of the suite; S13 measures the gate.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_slow_region_does_not_slow_the_others() -> Result<(), Box<dyn std::error::Error>> {
        let _serial = MAIN_TOKEN_TESTS.lock().await;
        let folder = tempfile::tempdir()?;
        let (server, world, a, b) = two_regions(&folder, config(2, 4)).await?;
        a.debug_sleep_ms.store(200, Ordering::Relaxed);
        let window = 5.0;
        let server2 = server.clone();
        let (world2, a2, b2) = (world.clone(), a.clone(), b.clone());
        let (from, to) = tokio::task::spawn_blocking(move || {
            let mut samples = None;
            run_ticker(&server2, Duration::from_secs_f64(window + 1.5), || {
                std::thread::sleep(Duration::from_secs(1));
                let from = sample(&server2, &world2, &a2, &b2);
                std::thread::sleep(Duration::from_secs_f64(window));
                samples = Some((from, sample(&server2, &world2, &a2, &b2)));
            });
            samples.expect("sampled")
        })
        .await?;
        let (g, a_tps, b_tps, b_time, world_time) = rates(from, to, window);
        let loops = server.region_loops().ok_or("loops")?;
        assert!(
            loops.stats().resumes.load(Ordering::Relaxed) >= 1,
            "ran free"
        );
        assert!((3.5..=5.5).contains(&a_tps), "A at about 5 TPS: {a_tps}");
        for (what, rate) in [
            ("B", b_tps),
            ("B's time", b_time),
            ("G", g),
            ("the world's time", world_time),
        ] {
            assert!((19.5..=20.5).contains(&rate), "{what} at 20/s: {rate}");
        }
        Ok(())
    }

    /// FINAL §5 S9 plugin-blocked region: with one driver, a handler in region A holds the real
    /// main token for 5 s and waits for its plugin (`run_as_core_root` +
    /// `PluginManager::block_on`, as an event dispatch does). A compensation driver keeps
    /// region B at 20 TPS, and G (it takes the main token only when it has something to do)
    /// keeps the world's time and its own ticks at 20 per second meanwhile.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_region_blocked_on_a_plugin_is_compensated() -> Result<(), Box<dyn std::error::Error>>
    {
        let _serial = MAIN_TOKEN_TESTS.lock().await;
        let folder = tempfile::tempdir()?;
        let (server, world, a, b) = two_regions(&folder, config(1, 4)).await?;
        let regions = world.regions().ok_or("regions")?.clone();
        let during: Arc<std::sync::Mutex<Option<(Sample, Sample)>>> = Arc::default();
        let fired = AtomicBool::new(false);
        let hook: TickHook = {
            let (during, a2, b2) = (during.clone(), a.clone(), b.clone());
            Arc::new(
                move |world: &Arc<World>, region: &Arc<Region>, before: bool| {
                    // From A's 10th tick, so G's first ticks (the special spawners' first
                    // timers run out at once) are done.
                    if !before || region.id != a2.id || ticks(region) < 10 {
                        return;
                    }
                    if fired.swap(true, Ordering::AcqRel) {
                        return;
                    }
                    let server = world.server.upgrade().expect("server");
                    server.plugin_manager.run_as_core_root(&server, || {
                        let from = sample(&server, world, &a2, &b2);
                        crate::plugin::PluginManager::block_on(&server, async {
                            tokio::time::sleep(Duration::from_secs(5)).await;
                        });
                        let to = sample(&server, world, &a2, &b2);
                        *during.lock().expect("lock") = Some((from, to));
                    });
                },
            )
        };
        regions.set_tick_hook(Some(hook));
        let server2 = server.clone();
        tokio::task::spawn_blocking(move || {
            run_ticker(&server2, Duration::from_millis(6500), || {});
        })
        .await?;
        regions.set_tick_hook(None);
        let loops = server.region_loops().ok_or("loops")?;
        let compensations = loops.stats().compensations.load(Ordering::Relaxed);
        assert!(compensations > 0, "a blocked driver was compensated");
        assert!(
            loops.stats().extra_drivers.load(Ordering::Relaxed) >= 1,
            "an extra driver started"
        );
        let (from, to) = during.lock().expect("lock").ok_or("A blocked")?;
        let (g, _, b_tps, b_time, world_time) = rates(from, to, 5.0);
        for (what, rate) in [
            ("B", b_tps),
            ("B's time", b_time),
            ("G", g),
            ("the world's time", world_time),
        ] {
            assert!(
                (19.5..=20.5).contains(&rate),
                "{what} at 20/s while A held the main token: {rate}"
            );
        }
        Ok(())
    }

    /// A switch to lockstep does not wait for a region that waits for a plugin (FINAL §3.1,
    /// §3.9): G keeps its 20 TPS while A is blocked for 2 s and the mode goes to lockstep.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_switch_to_lockstep_does_not_wait_for_a_blocked_region()
    -> Result<(), Box<dyn std::error::Error>> {
        let _serial = MAIN_TOKEN_TESTS.lock().await;
        let folder = tempfile::tempdir()?;
        let (server, world, a, _b) = two_regions(&folder, config(2, 4)).await?;
        let regions = world.regions().ok_or("regions")?.clone();
        let blocked = Arc::new(AtomicBool::new(false));
        let fired = AtomicBool::new(false);
        let hook: TickHook = {
            let (blocked, a_id) = (blocked.clone(), a.id);
            Arc::new(
                move |world: &Arc<World>, region: &Arc<Region>, before: bool| {
                    if !before || region.id != a_id || ticks(region) < 10 {
                        return;
                    }
                    if fired.swap(true, Ordering::AcqRel) {
                        return;
                    }
                    blocked.store(true, Ordering::Release);
                    let server = world.server.upgrade().expect("server");
                    crate::plugin::PluginManager::block_on(&server, async {
                        tokio::time::sleep(Duration::from_secs(2)).await;
                    });
                    blocked.store(false, Ordering::Release);
                },
            )
        };
        regions.set_tick_hook(Some(hook));
        let server2 = server.clone();
        let loops = server.region_loops().ok_or("loops")?.clone();
        let g_ticks = tokio::task::spawn_blocking(move || {
            let mut g_ticks = None;
            run_ticker(&server2, Duration::from_secs(4), || {
                let start = Instant::now();
                while !blocked.load(Ordering::Acquire) && start.elapsed() < Duration::from_secs(3) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                loops.set_force_lockstep(true);
                let g0 = server2.tick_count.load(Ordering::Relaxed);
                std::thread::sleep(Duration::from_millis(1500));
                g_ticks = Some(server2.tick_count.load(Ordering::Relaxed) - g0);
                loops.set_force_lockstep(false);
            });
            g_ticks.expect("measured")
        })
        .await?;
        regions.set_tick_hook(None);
        assert!(
            g_ticks >= 27,
            "G kept ticking through the switch while A was blocked: {g_ticks} in 1.5 s"
        );
        Ok(())
    }

    /// FINAL §5 S9: a stop while the regions tick with random pauses and the mode switches
    /// between lockstep and free joins every driver.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_stop_during_churn_joins_cleanly() -> Result<(), Box<dyn std::error::Error>> {
        let _serial = MAIN_TOKEN_TESTS.lock().await;
        let folder = tempfile::tempdir()?;
        let (server, world, a, b) = two_regions(&folder, config(3, 8)).await?;
        let regions = world.regions().ok_or("regions")?.clone();
        let seed = AtomicU64::new(0x9e37_79b9_7f4a_7c15);
        regions.set_tick_hook(Some(Arc::new(move |_: &Arc<World>, _, before| {
            if before {
                let x = seed.fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed);
                std::thread::sleep(Duration::from_micros(x % 4000));
            }
        })));
        let server2 = server.clone();
        let loops = server.region_loops().ok_or("loops")?.clone();
        tokio::task::spawn_blocking(move || {
            run_ticker(&server2, Duration::from_millis(1500), || {
                for round in 0..10 {
                    loops.set_force_lockstep(round % 2 == 1);
                    std::thread::sleep(Duration::from_millis(100));
                }
                loops.set_force_lockstep(false);
            });
        })
        .await?;
        regions.set_tick_hook(None);
        let loops = server.region_loops().ok_or("loops")?;
        assert!(
            loops.stats().pauses.load(Ordering::Relaxed) >= 2,
            "lockstep switches"
        );
        assert!(loops.ticking().is_empty());
        assert!(ticks(&a) > 0 && ticks(&b) > 0);
        Ok(())
    }

    /// The mode rule (FINAL §3.1): lockstep without core roots, when forced, and while the
    /// server has one region with `single_region_lockstep`; free with two regions.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_mode_follows_the_rules() -> Result<(), Box<dyn std::error::Error>> {
        let _serial = MAIN_TOKEN_TESTS.lock().await;
        let folder = tempfile::tempdir()?;
        let server = crate::entity::ai::test_support::server(&folder).await?;
        let loops = RegionLoops::new(Arc::downgrade(&server), config(1, 0));
        assert_eq!(
            loops.mode(&server, false),
            TickMode::Lockstep,
            "no core roots"
        );
        let folder = tempfile::tempdir()?;
        let (server, _world, _a, _b) = two_regions(&folder, config(1, 0)).await?;
        let loops = server.region_loops().ok_or("loops")?;
        assert_eq!(loops.mode(&server, false), TickMode::Free);
        assert_eq!(loops.mode(&server, true), TickMode::Lockstep, "game tests");
        loops.set_force_lockstep(true);
        assert_eq!(loops.mode(&server, false), TickMode::Lockstep, "forced");
        loops.set_force_lockstep(false);
        server.tick_rate_manager.set_frozen(&server, true);
        assert_eq!(loops.mode(&server, false), TickMode::Lockstep, "frozen");
        Ok(())
    }

    /// The first lockstep pass after a free tick skips a region whose time is already ahead of
    /// the world's (it ticked this period on its driver before the switch), so the switch never
    /// ticks it twice in one period; a region that ticked free but is on time is ticked. The
    /// next pass ticks both, and their times equal the world's (S11 FIX: exact, not by how long
    /// ago the free tick started).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_region_that_just_ticked_free_is_not_ticked_again_by_lockstep()
    -> Result<(), Box<dyn std::error::Error>> {
        let _serial = MAIN_TOKEN_TESTS.lock().await;
        let folder = tempfile::tempdir()?;
        let (server, world, a, b) = two_regions(&folder, config(1, 0)).await?;
        let (a2, b2) = (a.clone(), b.clone());
        tokio::task::spawn_blocking(move || {
            server.tick();
            let age = world.world_clock_age();
            assert_eq!((a2.game_time(), b2.game_time()), (age, age));
            let (a0, b0) = (ticks(&a2), ticks(&b2));
            // A did this period's tick early on its driver; B ticked free in the last period.
            world.regions().expect("regions").mark_clocks_free();
            a2.rt.fetch_add(1, Ordering::AcqRel);
            for region in [&a2, &b2] {
                region
                    .last_free_tick_nanos
                    .store(super::mono_nanos(), Ordering::Release);
            }
            server.tick();
            assert_eq!(ticks(&a2), a0, "A just ticked on its driver");
            assert_eq!(ticks(&b2), b0 + 1, "B is on time");
            let age = world.world_clock_age();
            assert_eq!((a2.game_time(), b2.game_time()), (age, age));
            // No free tick since: both tick.
            server.tick();
            assert_eq!(ticks(&a2), a0 + 1, "the next pass ticks A");
            assert_eq!(ticks(&b2), b0 + 2);
            let age = world.world_clock_age();
            assert_eq!((a2.game_time(), b2.game_time()), (age, age));
        })
        .await?;
        Ok(())
    }

    /// S11 FIX: the same holds for the first `/tick step` and `/tick sprint` tick after the
    /// loops ran free. A region that ticked this period early on its driver (ahead of the world
    /// by one) sits that tick out; afterwards every region's time equals the world's, and the
    /// world advanced exactly by the step or sprint.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_step_or_sprint_after_free_ticks_keeps_every_region_at_the_world_time()
    -> Result<(), Box<dyn std::error::Error>> {
        let _serial = MAIN_TOKEN_TESTS.lock().await;
        let folder = tempfile::tempdir()?;
        let (server, world, a, b) = two_regions(&folder, config(1, 0)).await?;
        let (a2, b2) = (a.clone(), b.clone());
        tokio::task::spawn_blocking(move || {
            let manager = &server.tick_rate_manager;
            let pass = || {
                manager.tick();
                server.tick();
            };
            let early_free_tick = || {
                world.regions().expect("regions").mark_clocks_free();
                a2.rt.fetch_add(1, Ordering::AcqRel);
                for region in [&a2, &b2] {
                    region
                        .last_free_tick_nanos
                        .store(super::mono_nanos(), Ordering::Release);
                }
            };
            pass();

            // `/tick freeze` + `/tick step 5`.
            manager.set_frozen(&server, true);
            early_free_tick();
            let (a0, b0, w0) = (ticks(&a2), ticks(&b2), world.world_clock_age());
            assert!(manager.step_game_if_paused(&server, 5));
            for _ in 0..8 {
                pass();
            }
            assert!(!manager.is_stepping_forward());
            let age = world.world_clock_age();
            assert_eq!(age - w0, 5, "the world stepped 5");
            assert_eq!((a2.game_time(), b2.game_time()), (age, age), "step");
            assert_eq!(ticks(&b2) - b0, 5 + 3, "B: 5 step ticks, 3 frozen passes");
            assert_eq!(ticks(&a2) - a0, 4 + 3, "A sat the first step tick out");

            // `/tick sprint 5`, issued while free (not frozen).
            manager.set_frozen(&server, false);
            pass();
            early_free_tick();
            let (a0, b0, w0) = (ticks(&a2), ticks(&b2), world.world_clock_age());
            manager.request_game_to_sprint(&server, 5);
            assert!(manager.is_sprinting());
            for _ in 0..5 {
                manager.start_sprint_tick_work();
                server.tick();
                manager.end_sprint_tick_work();
            }
            let age = world.world_clock_age();
            assert_eq!(age - w0, 5, "the world sprinted 5");
            assert_eq!((a2.game_time(), b2.game_time()), (age, age), "sprint");
            assert_eq!(ticks(&b2) - b0, 5);
            assert_eq!(ticks(&a2) - a0, 4, "A sat the first sprint tick out");
            manager.stop_sprinting(&server);
        })
        .await?;
        Ok(())
    }

    /// A split child takes its parent's schedule (deadline and warning clock) when the loops
    /// first see it; a region with no parent is due now.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_split_child_inherits_its_parents_schedule() -> Result<(), Box<dyn std::error::Error>>
    {
        let _serial = MAIN_TOKEN_TESTS.lock().await;
        let folder = tempfile::tempdir()?;
        let (server, world, a, b) = two_regions(&folder, config(1, 0)).await?;
        let loops = server.region_loops().ok_or("loops")?;
        let worlds = [world.clone()];
        loops.sync(&worlds);
        let later = loops.deadline(a.id).ok_or("a known")? + 7_000_000_000;
        loops.set_deadline(a.id, later);
        loops.forget(b.id);
        b.parent.store(a.id, Ordering::Relaxed);
        loops.sync(&worlds);
        assert_eq!(loops.deadline(b.id), Some(later), "the parent's deadline");
        loops.forget(b.id);
        b.parent.store(0, Ordering::Relaxed);
        loops.sync(&worlds);
        assert!(
            loops.deadline(b.id).is_some_and(|at| at < later),
            "no parent: due now"
        );
        Ok(())
    }

    /// FINAL §3.6 end: the only region of a world on its own loop (here at about 10 TPS) sends
    /// the client time sync every 20 of its ticks, before its time advances, with its own time.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_free_region_syncs_its_clients_at_its_own_pace()
    -> Result<(), Box<dyn std::error::Error>> {
        let _serial = MAIN_TOKEN_TESTS.lock().await;
        let folder = tempfile::tempdir()?;
        let server = crate::entity::ai::test_support::server(&folder).await?;
        let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
        {
            let mut forced = world
                .forced_chunks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            world
                .level
                .loaded_chunks
                .insert(A, pumpkin_world::chunk::ChunkData::empty_sync(A.x, A.y));
            forced.insert(A);
        }
        world.level.mark_chunks_as_newly_watched(&[A]);
        let regions = world.enable_regions(RegionizerConfig::default())?;
        assert_eq!(regions.region_count(), 1);
        let a = regions.region_of_chunk(A).ok_or("a")?;
        assert!(server.plugin_manager.install_core_roots(roots()));
        let mut loops = config(1, 0);
        loops.single_region_lockstep = false;
        assert!(server.set_region_loops(loops));
        a.debug_sleep_ms.store(100, Ordering::Relaxed);
        let start_time = a.game_time();
        assert_eq!(ticks(&a), 0);
        let server2 = server.clone();
        tokio::task::spawn_blocking(move || {
            run_ticker(&server2, Duration::from_millis(3500), || {});
        })
        .await?;
        let syncs: Vec<_> = super::REGION_TIME_SYNCS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|(region, ..)| *region == a.id)
            .copied()
            .collect();
        assert!(!syncs.is_empty(), "the region synced its clients");
        let resumes = server
            .region_loops()
            .ok_or("loops")?
            .stats()
            .resumes
            .load(Ordering::Relaxed);
        assert!(resumes >= 1, "ran free");
        for (_, game_time, rt, done) in syncs {
            assert_eq!((done + 1) % 20, 0, "every 20 region ticks");
            assert_eq!(game_time, rt, "the region's own time");
            assert_eq!(
                rt,
                start_time + i64::try_from(done)?,
                "the time before this tick's increment"
            );
        }
        Ok(())
    }

    /// FINAL §3.7 step 5: with several regions the night-skip wake-up (on G) borrows the regions
    /// of the sleepers first: it waits while region A runs an element, and wakes the sleepers of
    /// both regions once.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_night_skip_wake_up_borrows_the_sleepers_regions()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::entity::EntityBase;
        let _serial = MAIN_TOKEN_TESTS.lock().await;
        let folder = tempfile::tempdir()?;
        let (server, world, a, _b) = two_regions(&folder, config(1, 0)).await?;
        let (in_a, _peer_a) =
            crate::entity::ai::test_support::java_sound_recipient(&server, &world, "SleeperA")?;
        let (in_b, _peer_b) =
            crate::entity::ai::test_support::java_sound_recipient(&server, &world, "SleeperB")?;
        in_a.get_entity()
            .set_pos(pumpkin_util::math::vector3::Vector3::new(8.5, 64.0, 8.5));
        in_b.get_entity()
            .set_pos(pumpkin_util::math::vector3::Vector3::new(
                f64::from(B.x * 16) + 8.5,
                64.0,
                8.5,
            ));
        let regions = world.regions().ok_or("regions")?.clone();
        assert_eq!(
            regions.owner_id(in_a.get_entity().chunk_pos.load()),
            Some(a.id)
        );
        assert!(
            regions
                .owner_id(in_b.get_entity().chunk_pos.load())
                .is_some()
        );
        for player in [&in_a, &in_b] {
            player
                .sleeping_bed_pos
                .store(Some(player.get_entity().block_pos.load()));
            player
                .sleeping_since
                .store(Some(crate::entity::player::Player::FULL_SLEEP_TICKS));
        }
        world.set_time_of_day(18_000);
        assert!(world.should_skip_night());
        let entered = Arc::new(AtomicBool::new(false));
        let element = {
            let (a, in_a, entered) = (a.clone(), in_a.clone(), entered.clone());
            std::thread::spawn(move || {
                crate::server::regions::gate::element(&a.gate, || {
                    entered.store(true, Ordering::Release);
                    std::thread::sleep(Duration::from_millis(400));
                    in_a.is_sleeping()
                })
            })
        };
        while !entered.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(1));
        }
        let world2 = world.clone();
        std::thread::spawn(move || world2.advance_world_step())
            .join()
            .map_err(|_| "the world step panicked")?;
        let slept_through_element = element.join().map_err(|_| "the element panicked")?;
        assert!(
            slept_through_element,
            "the wake-up waited for A's element (it borrowed A)"
        );
        assert!(!in_a.is_sleeping() && !in_b.is_sleeping(), "both woke");
        Ok(())
    }
}
