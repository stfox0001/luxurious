//! The region gate: elements and lending (FINAL §3.9.1, §3.9.5).
//!
//! Region code runs in **elements**: one entity turn, one block tick item, one player's packet
//! batch, one block event, or a stretch of serial driver code between [`safe_point`]s. A thread
//! inside an element holds a cheap shared guard on its region's [`RegionGate`]: one per-thread
//! slot counter, no lock.
//!
//! Only the holder of the main token (MT, the plugin root admission) may **borrow** a region
//! ([`super::borrow::MainToken`]): it sets the gate to `Draining`, waits until no element of the
//! region is in flight, and holds the gate `Lent` until its chain ends. Elements that try to start
//! meanwhile wait for the gate to open again.
//!
//! Deadlock freedom rests on rule R2: a thread never waits for MT, a borrow, a rayon join, IO or
//! a chunk while it is inside an element. [`suspended`] (and its names for the call sites,
//! [`parallel`] and [`lendable_wait`]) leaves the thread's elements around such a wait and enters
//! them again afterwards. Counting is per element, not per job: a thread that waits in a join or
//! for MT holds no element, so a borrower never waits for it.
//!
//! In `global` mode none of this is constructed or called.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    fmt,
    sync::{
        Arc, Condvar, LazyLock, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use crossbeam::utils::CachePadded;

use super::regionizer::RegionId;

/// A main-token chain, as the core sees it. 0 means "no chain".
pub type ChainId = u64;

/// Ids with this bit set are **takers**, not chains: a driver applying a merge at its tick end or
/// the save cut ([`super::borrow::MainToken::try_take`], rule R7). No chain key has it.
pub const TAKER_BIT: ChainId = 1 << 63;

/// The id of taker `n`.
#[must_use]
pub const fn taker_id(n: u64) -> ChainId {
    TAKER_BIT | n
}

/// Whether `id` names a taker.
#[must_use]
pub const fn is_taker(id: ChainId) -> bool {
    id & TAKER_BIT != 0
}

const OPEN: u8 = 0;
const DRAINING: u8 = 1;
const LENT: u8 = 2;

/// What a gate admits right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GateState {
    /// Elements may start.
    Open,
    /// A borrower waits for the elements in flight; new elements wait.
    Draining,
    /// The region is lent to a chain; elements wait until the chain ends.
    Lent,
}

/// How a broken protocol rule (FINAL §6) is reported.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnershipChecks {
    Off,
    Log,
    Panic,
}

static OWNERSHIP_CHECKS: AtomicU8 = AtomicU8::new(if cfg!(debug_assertions) { 2 } else { 0 });
static LEND_WATCHDOG_MS: AtomicU64 = AtomicU64::new(2000);

thread_local! {
    static CHECKS_OVERRIDE: Cell<Option<OwnershipChecks>> = const { Cell::new(None) };
}

/// Sets `debug_ownership_checks` (FINAL §3.1). Debug builds start with `Panic`, release builds
/// with `Off`.
pub fn set_ownership_checks(checks: OwnershipChecks) {
    OWNERSHIP_CHECKS.store(
        match checks {
            OwnershipChecks::Off => 0,
            OwnershipChecks::Log => 1,
            OwnershipChecks::Panic => 2,
        },
        Ordering::Relaxed,
    );
}

/// Runs `f` with `checks` on this thread only (tests of the release-mode fallbacks).
pub fn with_ownership_checks<R>(checks: OwnershipChecks, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<OwnershipChecks>);
    impl Drop for Restore {
        fn drop(&mut self) {
            CHECKS_OVERRIDE.set(self.0);
        }
    }
    let _restore = Restore(CHECKS_OVERRIDE.replace(Some(checks)));
    f()
}

fn ownership_checks() -> OwnershipChecks {
    CHECKS_OVERRIDE
        .get()
        .unwrap_or_else(|| match OWNERSHIP_CHECKS.load(Ordering::Relaxed) {
            0 => OwnershipChecks::Off,
            1 => OwnershipChecks::Log,
            _ => OwnershipChecks::Panic,
        })
}

/// Whether the ownership and protocol checks (FINAL §6) run at all on this thread.
#[must_use]
pub fn checks_enabled() -> bool {
    ownership_checks() != OwnershipChecks::Off
}

/// Reports a broken rule of the access protocol (FINAL §6) by its catalogue name.
pub(crate) fn protocol_violation(rule: &'static str, detail: fmt::Arguments<'_>) {
    match ownership_checks() {
        OwnershipChecks::Off => {}
        // The thread name lets a log reader tell a known offender (s12t: chunk generation's
        // Spawn stage on `ChunkGen-*`) from a new one.
        OwnershipChecks::Log => tracing::error!(
            "region protocol rule {rule} broken: {detail} (thread {})",
            std::thread::current().name().unwrap_or("unnamed")
        ),
        #[expect(clippy::panic, reason = "debug_ownership_checks = \"panic\"")]
        OwnershipChecks::Panic => panic!("{PROTOCOL_VIOLATION_PANIC}{rule} broken: {detail}"),
    }
}

/// How the panic of a broken protocol rule starts: such panics are never suppressed
/// (`world::update_suppression`).
pub(crate) const PROTOCOL_VIOLATION_PANIC: &str = "region protocol rule ";

/// A panic raised in the region machinery, for `update_suppression`'s tests.
#[cfg(test)]
pub(crate) mod tests_support {
    #[expect(clippy::panic, reason = "a region-machinery panic for a test")]
    pub fn panic_in_regions() {
        panic!("region bookkeeping broken (test)");
    }
}

/// Sets `lend_watchdog_ms` (FINAL §3.1): a borrower that waits longer logs the in-flight elements.
pub fn set_lend_watchdog(timeout: Duration) {
    LEND_WATCHDOG_MS.store(
        u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
        Ordering::Relaxed,
    );
}

fn lend_watchdog() -> Duration {
    Duration::from_millis(LEND_WATCHDOG_MS.load(Ordering::Relaxed))
}

/// Slots per gate: one per hardware thread plus a spill slot, so threads rarely share a line.
static DEFAULT_SLOTS: LazyLock<usize> =
    LazyLock::new(|| std::thread::available_parallelism().map_or(8, std::num::NonZero::get) + 1);
static NEXT_THREAD_SLOT: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static THREAD_SLOT: usize = NEXT_THREAD_SLOT.fetch_add(1, Ordering::Relaxed);
}

/// Lend statistics of one gate (FINAL §3.14).
#[derive(Debug, Default)]
pub struct GateStats {
    /// Completed borrows.
    pub lends: AtomicU64,
    /// Time borrowers waited for in-flight elements, summed.
    pub drain_nanos: AtomicU64,
    /// Longest single wait for in-flight elements.
    pub max_drain_nanos: AtomicU64,
    /// Time the gate was lent, summed over finished lends.
    pub lent_nanos: AtomicU64,
}

/// The shared guard of one region (FINAL §3.9.1).
pub struct RegionGate {
    region: RegionId,
    slots: Box<[CachePadded<AtomicU32>]>,
    state: AtomicU8,
    /// Chain or taker that drains or holds the gate, 0 = none. This is the lock word of the lend
    /// transitions: whoever moves it `0 -> id` (CAS) owns the gate until it stores 0 again, and
    /// `state` is `Open` whenever it is 0 (an owner stores `Open` before it stores 0).
    lend: AtomicU64,
    park: Mutex<Option<Instant>>,
    open_cv: Condvar,
    drained_cv: Condvar,
    stats: GateStats,
}

impl fmt::Debug for RegionGate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RegionGate")
            .field("region", &self.region)
            .field("state", &self.state())
            .field("lend", &self.lend.load(Ordering::Relaxed))
            .field("in_flight", &self.in_flight())
            .finish_non_exhaustive()
    }
}

impl RegionGate {
    /// An open gate for `region`.
    #[must_use]
    pub fn new(region: RegionId) -> Self {
        Self::with_slots(region, *DEFAULT_SLOTS)
    }

    /// An open gate with `slots` counters (at least 1).
    #[must_use]
    pub fn with_slots(region: RegionId, slots: usize) -> Self {
        Self {
            region,
            slots: (0..slots.max(1))
                .map(|_| CachePadded::new(AtomicU32::new(0)))
                .collect(),
            state: AtomicU8::new(OPEN),
            lend: AtomicU64::new(0),
            park: Mutex::new(None),
            open_cv: Condvar::new(),
            drained_cv: Condvar::new(),
            stats: GateStats::default(),
        }
    }

    /// A gate born lent to `chain` (a region created while that chain holds MT, FINAL §3.2).
    pub(crate) fn new_lent(region: RegionId, chain: ChainId) -> Self {
        let gate = Self::new(region);
        gate.state.store(LENT, Ordering::SeqCst);
        gate.lend.store(chain, Ordering::SeqCst);
        *gate.lock_park() = Some(Instant::now());
        gate
    }

    #[must_use]
    pub const fn region(&self) -> RegionId {
        self.region
    }

    #[must_use]
    pub fn state(&self) -> GateState {
        match self.state.load(Ordering::SeqCst) {
            OPEN => GateState::Open,
            DRAINING => GateState::Draining,
            _ => GateState::Lent,
        }
    }

    /// The chain that drains or holds this gate.
    #[must_use]
    pub fn lent_to(&self) -> Option<ChainId> {
        match self.lend.load(Ordering::SeqCst) {
            0 => None,
            chain => Some(chain),
        }
    }

    /// Whether `chain` holds this gate (borrow finished).
    #[must_use]
    pub fn is_lent_to(&self, chain: ChainId) -> bool {
        self.state.load(Ordering::SeqCst) == LENT && self.lend.load(Ordering::SeqCst) == chain
    }

    /// Elements in flight (sum of the slots).
    #[must_use]
    pub fn in_flight(&self) -> u32 {
        self.slots
            .iter()
            .map(|slot| slot.load(Ordering::SeqCst))
            .sum()
    }

    #[must_use]
    pub const fn stats(&self) -> &GateStats {
        &self.stats
    }

    fn lock_park(&self) -> MutexGuard<'_, Option<Instant>> {
        self.park.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn my_slot(&self) -> usize {
        THREAD_SLOT.with(|slot| *slot) % self.slots.len()
    }

    // The protocol below (enter/exit, start_drain/finish_drain, try_lend, release) is mirrored
    // by the explicit-state model `exhaustive_gate_model` in `gate_tests.rs`: change both.

    /// One attempt to count an element at `slot`. `nested`: the thread already holds a counted
    /// element of this gate, so it must not wait (the borrower waits for that element). False:
    /// the gate is not open, nothing was counted.
    fn try_enter_at(&self, slot: usize, nested: bool) -> bool {
        self.slots[slot].fetch_add(1, Ordering::SeqCst);
        if nested || self.state.load(Ordering::SeqCst) == OPEN {
            return true;
        }
        self.slots[slot].fetch_sub(1, Ordering::SeqCst);
        self.wake_drainer();
        false
    }

    /// Counts one element at `slot`, waiting while the gate is not open.
    fn enter_at(&self, slot: usize, nested: bool) {
        while !self.try_enter_at(slot, nested) {
            self.wait_open();
        }
    }

    fn exit(&self, slot: usize) {
        self.slots[slot].fetch_sub(1, Ordering::SeqCst);
        if self.state.load(Ordering::SeqCst) != OPEN {
            self.wake_drainer();
        }
    }

    fn wake_drainer(&self) {
        let _park = self.lock_park();
        self.drained_cv.notify_all();
    }

    fn wait_open(&self) {
        let _trace = super::trace::waiting(super::trace::Wait::GateOpen, self.region);
        // A region loop that waits for a chain to give its region back lets another driver
        // tick meanwhile (S9 compensation).
        super::scheduler::blocking(|| {
            let mut park = self.lock_park();
            while self.state.load(Ordering::SeqCst) != OPEN {
                park = self
                    .open_cv
                    .wait(park)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        });
    }

    /// `Open -> Draining` for `chain`. Already draining or lent to `chain`: nothing to do. Held
    /// by a taker (a merge or the save cut, which never wait): waits until it gives the gate
    /// back.
    pub(crate) fn start_drain(&self, chain: ChainId) -> Result<(), BorrowError> {
        loop {
            match self
                .lend
                .compare_exchange(0, chain, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => {
                    // `lend` was 0, so the gate was open; only the owner of `lend` moves `state`.
                    self.state.store(DRAINING, Ordering::SeqCst);
                    return Ok(());
                }
                Err(lend) if lend == chain => return Ok(()),
                Err(_) => {
                    // Under the park mutex the owner's last two stores (`Open`, then 0) are seen
                    // together.
                    let mut park = self.lock_park();
                    match self.lend.load(Ordering::SeqCst) {
                        0 => {}
                        lend if lend == chain => return Ok(()),
                        lend if is_taker(lend) => {
                            while self.lend.load(Ordering::SeqCst) == lend {
                                park = self
                                    .open_cv
                                    .wait(park)
                                    .unwrap_or_else(PoisonError::into_inner);
                            }
                        }
                        lend => {
                            return Err(BorrowError::LentElsewhere {
                                region: self.region,
                                chain: lend,
                            });
                        }
                    }
                }
            }
        }
    }

    /// Waits until no element of this gate is in flight, then holds it `Lent`.
    pub(crate) fn finish_drain(&self, chain: ChainId) {
        if self.state.load(Ordering::SeqCst) == LENT {
            return;
        }
        let started = Instant::now();
        let watchdog = lend_watchdog();
        let _trace = super::trace::waiting(super::trace::Wait::Drain, self.region);
        let mut warned = false;
        let mut next_dump = None;
        let mut park = self.lock_park();
        while self.in_flight() != 0 {
            let waited = started.elapsed();
            let wait = if warned {
                Duration::from_millis(100)
            } else {
                watchdog
                    .saturating_sub(waited)
                    .max(Duration::from_millis(1))
            };
            park = self
                .drained_cv
                .wait_timeout(park, wait)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
            if self.in_flight() == 0 {
                break;
            }
            let waited = started.elapsed();
            let first = !warned && waited >= watchdog;
            let again = !first && next_dump.is_some_and(|at| waited >= at);
            if first || again {
                // The dump and the (synchronous) log write run without the park lock: elements
                // that end meanwhile take it in `wake_drainer`, and must not wait for the log.
                // The loop checks `in_flight` again under the lock before it waits again.
                drop(park);
                let in_flight = self.in_flight();
                if first {
                    warned = true;
                    next_dump = Some(waited + Duration::from_secs(10));
                    tracing::warn!(
                        region = self.region,
                        chain,
                        in_flight,
                        waited_ms = waited.as_millis(),
                        "Region lend watchdog: a main-token chain waits for in-flight elements"
                    );
                    // B1 diagnostics: who is in flight, where it entered, what it waits for.
                    tracing::warn!(
                        "Region lend watchdog dump (region {}, chain {chain}):\n{}",
                        self.region,
                        super::trace::dump(self.region)
                    );
                } else {
                    next_dump = None;
                    tracing::warn!(
                        "Region lend watchdog dump after {} ms (region {}, chain {chain}, in flight {in_flight}):\n{}",
                        waited.as_millis(),
                        self.region,
                        super::trace::dump(self.region)
                    );
                }
                park = self.lock_park();
            }
        }
        self.state.store(LENT, Ordering::SeqCst);
        *park = Some(Instant::now());
        drop(park);
        let drained = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
        self.stats.lends.fetch_add(1, Ordering::Relaxed);
        self.stats.drain_nanos.fetch_add(drained, Ordering::Relaxed);
        self.stats
            .max_drain_nanos
            .fetch_max(drained, Ordering::Relaxed);
    }

    /// Takes the gate for `id` (a chain or a taker) without waiting (merges, the save cut: rule
    /// R7). Fails, leaving the gate as it was, when an element is in flight or someone else
    /// drains or holds it.
    pub(crate) fn try_lend(&self, id: ChainId) -> bool {
        if self.is_lent_to(id) {
            return true;
        }
        if self
            .lend
            .compare_exchange(0, id, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return false;
        }
        // `lend` was 0, so the gate was open and is ours to move.
        self.state.store(DRAINING, Ordering::SeqCst);
        if self.in_flight() == 0 {
            self.state.store(LENT, Ordering::SeqCst);
            *self.lock_park() = Some(Instant::now());
            return true;
        }
        let _park = self.lock_park();
        self.state.store(OPEN, Ordering::SeqCst);
        self.lend.store(0, Ordering::SeqCst);
        self.open_cv.notify_all();
        false
    }

    /// Opens the gate if `id` drains or holds it.
    pub(crate) fn release(&self, id: ChainId) {
        let mut park = self.lock_park();
        if self.lend.load(Ordering::SeqCst) != id || self.state.load(Ordering::SeqCst) == OPEN {
            return;
        }
        if let Some(since) = park.take() {
            let lent = u64::try_from(since.elapsed().as_nanos()).unwrap_or(u64::MAX);
            self.stats.lent_nanos.fetch_add(lent, Ordering::Relaxed);
        }
        // `Open` before 0: whoever takes `lend` next finds the gate open.
        self.state.store(OPEN, Ordering::SeqCst);
        self.lend.store(0, Ordering::SeqCst);
        self.open_cv.notify_all();
    }
}

/// Why a borrow failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BorrowError {
    /// The caller's chain does not hold the main token (rule R1).
    NotHolder { chain: ChainId, holder: ChainId },
    /// The gate is lent to another chain: only possible when the protocol is broken.
    LentElsewhere { region: RegionId, chain: ChainId },
}

impl fmt::Display for BorrowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotHolder { chain, holder } => write!(
                f,
                "chain {chain} tried to borrow a region while chain {holder} holds the main token"
            ),
            Self::LentElsewhere { region, chain } => {
                write!(f, "region {region} is lent to chain {chain}")
            }
        }
    }
}

impl std::error::Error for BorrowError {}

/// States of an [`AdmittedCount`].
const PENDING: u8 = 0;
const RECOUNTED: u8 = 1;
const CANCELLED: u8 = 2;
const PAUSED: u8 = 3;
const DUE: u8 = 4;

/// An element its thread gave up for an MT wait whose root was then admitted (the safety net of
/// [`admission_before_wait`]). While the chain runs the element is not counted, so the chain can
/// borrow its region; [`admission_release`] counts it again when the chain ends, on whatever
/// thread drops the root, before the next chain can borrow.
///
/// `PENDING` (chain runs) → `RECOUNTED` (chain ended, counted at `slot`) or `CANCELLED` (the
/// element ended first). While the thread waits in a [`suspended`] the state is `PAUSED`; a chain
/// ending meanwhile makes it `DUE`, and the end of the suspension counts it normally.
struct AdmittedCount {
    gate: Arc<RegionGate>,
    slot: usize,
    state: AtomicU8,
}

enum Count {
    /// Counted at the entry's slot.
    Counted,
    /// Not counted: left by [`suspended`] or an admission wait.
    Left,
    /// Handed to a chain, see [`AdmittedCount`].
    Admitted(Arc<AdmittedCount>),
}

struct Entry {
    gate: Arc<RegionGate>,
    slot: usize,
    id: u64,
    count: Count,
}

impl Entry {
    fn counted(&self) -> bool {
        match &self.count {
            Count::Counted => true,
            Count::Left => false,
            Count::Admitted(admitted) => admitted.state.load(Ordering::SeqCst) == RECOUNTED,
        }
    }

    /// The entry's count as the trace shows it. A handed (admitted) entry may be counted again
    /// later by another thread ([`admission_release`]), which does not update this thread's
    /// record, so the trace keeps it as "admitted" rather than "left".
    const fn trace_count(&self) -> super::trace::Counted {
        match &self.count {
            Count::Counted => super::trace::Counted::Yes,
            Count::Left => super::trace::Counted::Left,
            Count::Admitted(_) => super::trace::Counted::Admitted,
        }
    }
}

/// Elements a thread gave up around a wait, by entry id.
#[derive(Default)]
struct Suspension {
    /// Were counted: count them again afterwards.
    left: Vec<u64>,
    /// Belong to a running chain (`PAUSED`): back to that chain, or counted if it ended.
    paused: Vec<u64>,
}

impl Suspension {
    const fn is_empty(&self) -> bool {
        self.left.is_empty() && self.paused.is_empty()
    }
}

thread_local! {
    static CTX: RefCell<Vec<Entry>> = const { RefCell::new(Vec::new()) };
    static NEXT_ENTRY: Cell<u64> = const { Cell::new(0) };
    /// Elements given up by [`admission_before_wait`], per waiting root.
    static ADMISSION_SUSPENDS: RefCell<Vec<(ChainId, Suspension)>> =
        const { RefCell::new(Vec::new()) };
}

/// Elements handed to each running chain by the admission safety net.
static ADMITTED: LazyLock<Mutex<HashMap<ChainId, Vec<Arc<AdmittedCount>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn holds_counted(gate: &Arc<RegionGate>) -> bool {
    CTX.with_borrow(|ctx| {
        ctx.iter()
            .any(|entry| entry.counted() && Arc::ptr_eq(&entry.gate, gate))
    })
}

/// Counts one element in each of `gates` (a gate listed twice is nested). Never waits while
/// holding one of them: if a gate is not open, every count taken so far is given back, the
/// thread waits for that gate, and tries again (rule R2).
fn enter_together(gates: &[Arc<RegionGate>]) -> Vec<usize> {
    loop {
        let mut slots = Vec::with_capacity(gates.len());
        let mut blocked = None;
        for (index, gate) in gates.iter().enumerate() {
            let nested =
                holds_counted(gate) || gates[..index].iter().any(|held| Arc::ptr_eq(held, gate));
            let slot = gate.my_slot();
            if gate.try_enter_at(slot, nested) {
                slots.push(slot);
            } else {
                blocked = Some(index);
                break;
            }
        }
        let Some(blocked) = blocked else {
            return slots;
        };
        for (gate, slot) in gates.iter().zip(&slots) {
            gate.exit(*slot);
        }
        gates[blocked].wait_open();
    }
}

/// Runs `f` as one element of `gate`'s region: waits while the region is lent, then holds the
/// shared guard until `f` returns (or unwinds). Elements nest; the previous context is restored.
#[track_caller]
pub fn element<R>(gate: &Arc<RegionGate>, f: impl FnOnce() -> R) -> R {
    struct Exit;
    impl Drop for Exit {
        fn drop(&mut self) {
            let Some(entry) = CTX.with_borrow_mut(Vec::pop) else {
                return;
            };
            super::trace::pop();
            match entry.count {
                Count::Counted => entry.gate.exit(entry.slot),
                Count::Left => {}
                Count::Admitted(admitted) => loop {
                    match admitted.state.load(Ordering::SeqCst) {
                        RECOUNTED => {
                            admitted.gate.exit(admitted.slot);
                            break;
                        }
                        CANCELLED => break,
                        state => {
                            if admitted
                                .state
                                .compare_exchange(
                                    state,
                                    CANCELLED,
                                    Ordering::SeqCst,
                                    Ordering::SeqCst,
                                )
                                .is_ok()
                            {
                                break;
                            }
                        }
                    }
                },
            }
        }
    }

    let location = std::panic::Location::caller();
    super::borrow::check_no_mt_in_element();
    if pumpkin_inventory::packet_lock::leaf_locks_held() != 0 {
        protocol_violation(
            "no_leaf_lock",
            format_args!(
                "element of region {} entered with a leaf lock held",
                gate.region
            ),
        );
    }
    let nested = holds_counted(gate);
    let mut slot = gate.my_slot();
    if !gate.try_enter_at(slot, nested) {
        // The region is lent or draining: this thread waits for it.
        if in_element() {
            protocol_violation(
                "no_element_while_waiting",
                format_args!(
                    "element of region {} waits for a borrow inside another element",
                    gate.region
                ),
            );
        }
        let suspension = suspend_all();
        slot = if suspension.is_empty() {
            gate.enter_at(slot, false);
            slot
        } else {
            // Release fallback: wait outside the other elements, then enter all of them.
            resume(suspension, Some(gate)).unwrap_or(slot)
        };
    }
    let id = NEXT_ENTRY.replace(NEXT_ENTRY.get().wrapping_add(1));
    CTX.with_borrow_mut(|ctx| {
        ctx.push(Entry {
            gate: Arc::clone(gate),
            slot,
            id,
            count: Count::Counted,
        });
    });
    super::trace::push(gate.region, location);
    let _exit = Exit;
    f()
}

/// Mirrors which of this thread's elements are counted into its trace record. A thread without
/// elements has nothing to mirror (and gets no record from this call).
fn trace_counted() {
    CTX.with_borrow(|ctx| {
        if !ctx.is_empty() {
            super::trace::set_counted(ctx.iter().map(Entry::trace_count));
        }
    });
}

/// Leaves every counted element of this thread and pauses those handed to a running chain.
fn suspend_all() -> Suspension {
    let suspension = CTX.with_borrow_mut(|ctx| {
        let mut suspension = Suspension::default();
        for entry in ctx.iter_mut() {
            let leave = match &entry.count {
                Count::Counted => {
                    entry.gate.exit(entry.slot);
                    true
                }
                Count::Left => false,
                Count::Admitted(admitted) => {
                    if admitted
                        .state
                        .compare_exchange(PENDING, PAUSED, Ordering::SeqCst, Ordering::SeqCst)
                        .is_ok()
                    {
                        suspension.paused.push(entry.id);
                        false
                    } else if admitted.state.load(Ordering::SeqCst) == RECOUNTED {
                        admitted.gate.exit(admitted.slot);
                        true
                    } else {
                        // Paused by an outer suspension, which resumes it.
                        false
                    }
                }
            };
            if leave {
                entry.count = Count::Left;
                suspension.left.push(entry.id);
            }
        }
        suspension
    });
    trace_counted();
    suspension
}

/// Enters the entries `ids` again (and `extra`, whose slot is returned), all together.
fn rejoin(ids: &[u64], extra: Option<&Arc<RegionGate>>) -> Option<usize> {
    let targets: Vec<(u64, Arc<RegionGate>)> = CTX.with_borrow(|ctx| {
        ctx.iter()
            .filter(|entry| ids.contains(&entry.id))
            .map(|entry| (entry.id, Arc::clone(&entry.gate)))
            .collect()
    });
    let mut gates: Vec<Arc<RegionGate>> =
        targets.iter().map(|(_, gate)| Arc::clone(gate)).collect();
    gates.extend(extra.cloned());
    let slots = enter_together(&gates);
    CTX.with_borrow_mut(|ctx| {
        for ((id, _), slot) in targets.iter().zip(&slots) {
            if let Some(entry) = ctx.iter_mut().find(|entry| entry.id == *id) {
                entry.slot = *slot;
                entry.count = Count::Counted;
            }
        }
    });
    trace_counted();
    extra.and(slots.last().copied())
}

/// The [`AdmittedCount`] of entry `id`, if it has one.
fn admitted_of(id: u64) -> Option<Arc<AdmittedCount>> {
    CTX.with_borrow(|ctx| {
        ctx.iter()
            .find(|entry| entry.id == id)
            .and_then(|entry| match &entry.count {
                Count::Admitted(admitted) => Some(Arc::clone(admitted)),
                _ => None,
            })
    })
}

fn set_left(id: u64) {
    CTX.with_borrow_mut(|ctx| {
        if let Some(entry) = ctx.iter_mut().find(|entry| entry.id == id) {
            entry.count = Count::Left;
        }
    });
}

/// Ids of `paused` whose chain ended meanwhile (now `Left`); the others go back to their chain.
fn unpause(paused: &[u64]) -> Vec<u64> {
    let mut due = Vec::new();
    for &id in paused {
        let Some(admitted) = admitted_of(id) else {
            continue;
        };
        if admitted
            .state
            .compare_exchange(PAUSED, PENDING, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            set_left(id);
            due.push(id);
        }
    }
    due
}

/// Ends a suspension: counts the left elements again (waiting while a region is lent, never
/// while holding one of them) and hands paused ones back to their chain.
fn resume(suspension: Suspension, extra: Option<&Arc<RegionGate>>) -> Option<usize> {
    let mut again = suspension.left;
    again.extend(unpause(&suspension.paused));
    rejoin(&again, extra)
}

/// Runs `f` outside this thread's elements (rule R2), then enters them again.
///
/// Entering again waits while a chain holds their region. Use it around every wait for MT,
/// `PRIMARY_LOCK`, a borrow, IO or a chunk that region code can reach.
pub fn suspended<R>(f: impl FnOnce() -> R) -> R {
    struct Resume(Option<Suspension>);
    impl Drop for Resume {
        fn drop(&mut self) {
            if let Some(suspension) = self.0.take() {
                resume(suspension, None);
            }
        }
    }
    let suspension = suspend_all();
    if suspension.is_empty() {
        return f();
    }
    let _resume = Resume(Some(suspension));
    let _trace = super::trace::waiting(super::trace::Wait::Suspended, 0);
    f()
}

/// [`suspended`] for a parallel phase: the driver leaves its serial element while pool workers
/// run their own elements and it waits in the join.
pub fn parallel<R>(f: impl FnOnce() -> R) -> R {
    suspended(f)
}

/// [`suspended`] for a blocking wait reachable from tick code (`block_on`, OWN L4).
pub fn lendable_wait<R>(f: impl FnOnce() -> R) -> R {
    suspended(f)
}

/// Lends this thread's region mid-element if a chain is draining it (FINAL §3.9.5). One relaxed
/// load per element when nobody borrows.
pub fn safe_point() {
    let wanted = CTX.with_borrow(|ctx| {
        ctx.iter()
            .any(|entry| entry.counted() && entry.gate.state.load(Ordering::Relaxed) != OPEN)
    });
    if wanted {
        suspended(|| ());
    }
}

/// `mid_element_safe_points` (FINAL §3.1, §3.9.5), on by default.
static MID_ELEMENT_SAFE_POINTS: AtomicBool = AtomicBool::new(true);

/// How long a chain must wait at one element's safe points before the element lends mid-way.
///
/// S8 review fix: ordinary cascades (piston doors, flying
/// machines, dupers) end long before, so they keep vanilla order exactly; only a lag machine
/// lends, which bounds the wait of every chain that touches its region.
pub const MID_ELEMENT_LEND_AFTER: std::time::Duration = std::time::Duration::from_millis(50);

thread_local! {
    /// When this thread's element first saw a waiting chain at a mid-element safe point.
    static WANTED_SINCE: std::cell::Cell<Option<std::time::Instant>> =
        const { std::cell::Cell::new(None) };
}

/// Sets `mid_element_safe_points`.
///
/// Whether long neighbour-update cascades and explosions lend
/// their region to a borrowing chain mid-element (true, the default) or run to their end
/// (false: exact, but a lag machine delays every chain that touches its region).
pub fn set_mid_element_safe_points(enabled: bool) {
    MID_ELEMENT_SAFE_POINTS.store(enabled, Ordering::Relaxed);
}

/// A [`safe_point`] inside an element's long loop.
///
/// Every 4096 neighbour updates, every 256 exploded blocks, unless `mid_element_safe_points` is
/// off. It lends only once a chain has
/// been waiting for [`MID_ELEMENT_LEND_AFTER`] (checked at these calls). Outside elements
/// (`global`, a chain's own cascade) one relaxed load and a thread-local check.
#[inline]
pub fn mid_element_safe_point() {
    if MID_ELEMENT_SAFE_POINTS.load(Ordering::Relaxed) {
        mid_element_safe_point_slow();
    }
}

#[cold]
fn mid_element_safe_point_slow() {
    let wanted = CTX.with_borrow(|ctx| {
        ctx.iter()
            .any(|entry| entry.counted() && entry.gate.state.load(Ordering::Relaxed) != OPEN)
    });
    if !wanted {
        WANTED_SINCE.with(|since| since.set(None));
        return;
    }
    let now = std::time::Instant::now();
    let since = WANTED_SINCE.with(|cell| {
        let since = cell.get().unwrap_or(now);
        cell.set(Some(since));
        since
    });
    if now.duration_since(since) >= MID_ELEMENT_LEND_AFTER {
        WANTED_SINCE.with(|since| since.set(None));
        suspended(|| ());
    }
}

/// Whether this thread is inside a (counted) element.
#[must_use]
pub fn in_element() -> bool {
    CTX.with_borrow(|ctx| ctx.iter().any(Entry::counted))
}

/// The gate of the innermost element of this thread.
#[must_use]
pub fn current_gate() -> Option<Arc<RegionGate>> {
    CTX.with_borrow(|ctx| ctx.last().map(|entry| Arc::clone(&entry.gate)))
}

/// Root admission hook, before a possible wait for MT by root `chain` (FINAL §3.9.2 safety net).
///
/// The waiting thread must not hold an element (rule R2: the hook is a safety net behind
/// [`suspended`] in `block_on_dispatch`), so this is a `no_element_while_waiting` violation. To
/// stay deadlock free anyway the thread leaves its elements here. If the wait is cancelled they
/// are entered again. If the root is admitted they are handed to its chain: uncounted while the
/// chain runs (it may borrow their region), counted again by [`admission_release`] when it ends.
pub fn admission_before_wait(chain: ChainId) {
    let leaf_locks = pumpkin_inventory::packet_lock::leaf_locks_held();
    if leaf_locks != 0 {
        protocol_violation(
            "no_leaf_lock",
            format_args!("root {chain} waits for the main token with {leaf_locks} leaf locks held"),
        );
    }
    let any = CTX.with_borrow(|ctx| ctx.iter().any(|entry| !matches!(entry.count, Count::Left)));
    if !any {
        return;
    }
    if in_element() {
        protocol_violation(
            "no_element_while_waiting",
            format_args!("root {chain} waits for the main token inside an element"),
        );
    }
    let suspension = suspend_all();
    ADMISSION_SUSPENDS.with_borrow_mut(|suspends| suspends.push((chain, suspension)));
}

/// Root admission hook, after the wait of root `chain` ended.
pub fn admission_after_wait(chain: ChainId, admitted: bool) {
    let suspension = ADMISSION_SUSPENDS.with_borrow_mut(|suspends| {
        suspends
            .iter()
            .rposition(|(waiting, _)| *waiting == chain)
            .map(|index| suspends.remove(index).1)
    });
    let Some(suspension) = suspension else {
        return;
    };
    if !admitted {
        resume(suspension, None);
        return;
    }
    let mut handed = suspension.left;
    handed.extend(unpause(&suspension.paused));
    let counts: Vec<Arc<AdmittedCount>> = CTX.with_borrow_mut(|ctx| {
        ctx.iter_mut()
            .filter(|entry| handed.contains(&entry.id))
            .map(|entry| {
                let count = Arc::new(AdmittedCount {
                    gate: Arc::clone(&entry.gate),
                    slot: entry.gate.my_slot(),
                    state: AtomicU8::new(PENDING),
                });
                entry.count = Count::Admitted(Arc::clone(&count));
                count
            })
            .collect()
    });
    trace_counted();
    if !counts.is_empty() {
        ADMITTED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(chain)
            .or_default()
            .extend(counts);
    }
}

/// Root admission hook, when `chain` ends: counts the elements it was handed again.
///
/// Elements are handed to a chain by [`admission_after_wait`]. Call this **before** the chain's
/// borrows reopen (and so before MT is handed on): a region lent to the chain is counted without
/// waiting, so no later chain or taker can find it drained while those elements still run.
pub fn admission_release(chain: ChainId) {
    let Some(counts) = ADMITTED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&chain)
    else {
        return;
    };
    for count in counts {
        loop {
            match count.state.load(Ordering::SeqCst) {
                PENDING => {
                    // Lent to the ending chain: count it inside the lend. Otherwise it may be
                    // held by a taker for a moment (takers never wait).
                    let inside_lend = count.gate.lend.load(Ordering::SeqCst) == chain;
                    count.gate.enter_at(count.slot, inside_lend);
                    if count
                        .state
                        .compare_exchange(PENDING, RECOUNTED, Ordering::SeqCst, Ordering::SeqCst)
                        .is_ok()
                    {
                        break;
                    }
                    // Ended or paused meanwhile.
                    count.gate.exit(count.slot);
                }
                PAUSED => {
                    if count
                        .state
                        .compare_exchange(PAUSED, DUE, Ordering::SeqCst, Ordering::SeqCst)
                        .is_ok()
                    {
                        break;
                    }
                }
                _ => break,
            }
        }
    }
}
