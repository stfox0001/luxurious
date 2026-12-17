//! Clock domains (FINAL §3.8, step S10).
//!
//! Every region runs on its own game time `rt`. Tick stamps (a mob's anger end, a hopper's last
//! tick, a pathfinder's last recompute, ...) are game times, so they only mean something on the
//! clock they were taken on. The [`ClockTable`] gives every region clock an id and a **lag**: how
//! many ticks the clock is behind the world clock (`lag = world time − rt`). Clock 0 is the world
//! clock itself (lag 0, forever).
//!
//! - An entity carries the id of the clock its stamps count in (`Entity::clock`). At its first
//!   turn in a region on another clock, its stamps are moved by
//!   [`ClockTable::rebase_delta`] (from the entity's clock to the region's) ([`TickStamps::rebase`]) and it
//!   takes the region's id (lazy rebase, INC §8.3).
//! - A merge freezes the absorbed regions' clocks (and the target's, if its time jumped) onto
//!   the merged region's clock with the offset they had: a frozen clock's lag is its
//!   successor's lag plus that offset, so an entity that only turns much later, after the merged
//!   region lagged further, still rebases by exactly the merge's time jump. A split gives each
//!   child a fresh clock with the parent's lag; the parent keeps its clock if it lives on.
//! - G also moves the entities and players of a merged region or of split children onto
//!   their new owner's clock at once, while it holds those regions
//!   (`crate::entity::stamps::adopt_clock_eagerly`); the lazy rebase then covers the
//!   rest (an entity that changed regions by teleport or portal, a new rider). A stamp
//!   written into an entity outside its own turn uses the entity's clock time
//!   (`Entity::clock_now`), so it is right before the rebase as well.
//! - Block entity stamps do not carry a clock: they are shifted eagerly when a merge moves their
//!   region's time (the BE shift list, `BlockEntity::shift_stamps`).
//! - Saved stamps are world-clock values: `stamp + lag(clock)` on save, `− lag` on read into an
//!   entity that already runs on a clock. A freshly loaded entity is on clock 0.
//!
//! In `global` mode nothing here is consulted: every entity stays on clock 0 and every lag read
//! is 0, so all stamp arithmetic is the identity. In lockstep every region's lag is 0, so a
//! rebase only renames the clock.
//!
//! The debug detector [`check_past_stamp`] reports (once per kind) a stamp that should lie in
//! the past but reads as later than now: the sign of a missed rebase or BE shift.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, PoisonError, RwLock};

use crossbeam::atomic::AtomicCell;
use rustc_hash::FxHashSet;

/// The id of a clock in the [`ClockTable`]. Stored raw in `Entity::clock` and `Region::clock`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ClockId(pub u32);

impl ClockId {
    /// The world clock: lag 0, never frozen.
    pub const WORLD: Self = Self(0);
}

/// One clock's record.
#[derive(Debug)]
struct ClockEntry {
    /// Live: ticks behind the world clock (`world time − rt`). Frozen: ticks behind `redirect`.
    lag: AtomicI64,
    /// A frozen clock no longer moves on its own: its region merged or was removed.
    frozen: AtomicBool,
    /// With `frozen`: the clock that took over its stamps (0: none; then `lag` is absolute).
    redirect: AtomicU32,
}

/// All clocks of the server. Ids are unique server-wide, so an entity that changes worlds keeps
/// a meaningful clock id (every world clock runs the same game time, as in vanilla).
#[derive(Debug)]
pub struct ClockTable {
    entries: RwLock<Vec<ClockEntry>>,
}

impl Default for ClockTable {
    fn default() -> Self {
        Self::new()
    }
}

impl ClockTable {
    /// A table with only the world clock.
    #[must_use]
    pub fn new() -> Self {
        Self {
            entries: RwLock::new(vec![ClockEntry {
                lag: AtomicI64::new(0),
                frozen: AtomicBool::new(false),
                redirect: AtomicU32::new(0),
            }]),
        }
    }

    /// A new live clock that is `lag` ticks behind the world clock.
    pub fn create(&self, lag: i64) -> ClockId {
        let mut entries = self.entries.write().unwrap_or_else(PoisonError::into_inner);
        let id = u32::try_from(entries.len()).unwrap_or(u32::MAX);
        entries.push(ClockEntry {
            lag: AtomicI64::new(lag),
            frozen: AtomicBool::new(false),
            redirect: AtomicU32::new(0),
        });
        ClockId(id)
    }

    /// The lag of `id` behind the world clock: its own if live; for a frozen clock its
    /// successor's lag plus the offset it froze with. An unknown id reads 0 (the world clock).
    #[must_use]
    pub fn lag(&self, id: ClockId) -> i64 {
        if id == ClockId::WORLD {
            return 0;
        }
        let entries = self.entries.read().unwrap_or_else(PoisonError::into_inner);
        Self::chain_lag(&entries, id)
    }

    /// [`Self::lag`] on entries the caller already locked (read or write: the lock is not
    /// reentrant, so [`Self::freeze`] walks the chain under its write lock with this).
    fn chain_lag(entries: &[ClockEntry], id: ClockId) -> i64 {
        let mut current = id;
        let mut total = 0i64;
        // A chain is at most as long as the table; the bound guards a broken record.
        for _ in 0..=entries.len() {
            if current == ClockId::WORLD {
                return total;
            }
            let Some(entry) = entries.get(current.0 as usize) else {
                return total;
            };
            total = total.saturating_add(entry.lag.load(Ordering::Acquire));
            if !entry.frozen.load(Ordering::Acquire) {
                return total;
            }
            current = ClockId(entry.redirect.load(Ordering::Acquire));
        }
        total
    }

    /// Sets the lag of a live clock (its region measured `world time − rt`). The world clock
    /// and frozen clocks keep theirs.
    pub fn set_lag(&self, id: ClockId, lag: i64) {
        if id == ClockId::WORLD {
            return;
        }
        let entries = self.entries.read().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = entries.get(id.0 as usize)
            && !entry.frozen.load(Ordering::Acquire)
        {
            entry.lag.store(lag, Ordering::Release);
        }
    }

    /// Freezes `id` onto `into` (the clock that took over its stamps; the world clock when
    /// none did): from now on `lag(id) = lag(into) + (lag(id) − lag(into))` as of this call,
    /// so stamps on `id` keep their distance to `into`'s time. The world clock is never frozen;
    /// a clock is never frozen onto itself.
    pub fn freeze(&self, id: ClockId, into: ClockId) {
        if id == ClockId::WORLD || id == into {
            return;
        }
        // Offset and freeze under one write lock: no `set_lag` or `lag` runs in between.
        let entries = self.entries.write().unwrap_or_else(PoisonError::into_inner);
        let offset = Self::chain_lag(&entries, id) - Self::chain_lag(&entries, into);
        Self::freeze_locked(&entries, id, into, offset);
    }

    /// Freezes `id` onto `into` with an exact `offset`: `into`'s time minus `id`'s time when
    /// their regions merged (so `lag(id) = lag(into) + offset` from now on). A merge knows both
    /// times exactly; a measured lag can be a pass old.
    pub fn freeze_with_offset(&self, id: ClockId, into: ClockId, offset: i64) {
        if id == ClockId::WORLD || id == into {
            return;
        }
        // The write lock publishes offset, redirect and the frozen flag as one change: a
        // reader (`lag`, under the read lock) sees either the live clock or the frozen one,
        // never the offset read as an absolute lag, and `set_lag` cannot overwrite the offset.
        let entries = self.entries.write().unwrap_or_else(PoisonError::into_inner);
        Self::freeze_locked(&entries, id, into, offset);
    }

    fn freeze_locked(entries: &[ClockEntry], id: ClockId, into: ClockId, offset: i64) {
        if let Some(entry) = entries.get(id.0 as usize) {
            entry.lag.store(offset, Ordering::Release);
            entry.redirect.store(into.0, Ordering::Release);
            entry.frozen.store(true, Ordering::Release);
        }
    }

    /// Whether `id` is frozen.
    #[must_use]
    pub fn is_frozen(&self, id: ClockId) -> bool {
        let entries = self.entries.read().unwrap_or_else(PoisonError::into_inner);
        entries
            .get(id.0 as usize)
            .is_some_and(|entry| entry.frozen.load(Ordering::Acquire))
    }

    /// The live clock that `id` ended up in, following the redirects of merges and splits
    /// (`id` itself while it is live). `None` for a clock frozen without a successor.
    #[must_use]
    pub fn resolve(&self, id: ClockId) -> Option<ClockId> {
        let entries = self.entries.read().unwrap_or_else(PoisonError::into_inner);
        let mut current = id;
        // A chain is at most as long as the table; the bound guards a broken record.
        for _ in 0..=entries.len() {
            let entry = entries.get(current.0 as usize)?;
            if !entry.frozen.load(Ordering::Acquire) {
                return Some(current);
            }
            let next = entry.redirect.load(Ordering::Acquire);
            if next == 0 {
                return None;
            }
            current = ClockId(next);
        }
        None
    }

    /// How far stamps taken on `from` must move to count on `to`: a stamp `s` on `from` is the
    /// world time `s + lag(from)`, which is `s + lag(from) − lag(to)` on `to`.
    #[must_use]
    pub fn rebase_delta(&self, from: ClockId, to: ClockId) -> i64 {
        if from == to {
            return 0;
        }
        self.lag(from) - self.lag(to)
    }

    /// Number of clocks ever created (with the world clock).
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    /// Always false: the world clock is always there.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        false
    }
}

static CLOCKS: LazyLock<ClockTable> = LazyLock::new(ClockTable::new);

/// The server's clock table.
#[must_use]
pub fn clocks() -> &'static ClockTable {
    &CLOCKS
}

/// The lag of the raw clock id `id` (as stored in `Entity::clock`). 0 for the world clock
/// without touching the table, so `global` mode never takes its lock.
#[inline]
#[must_use]
pub fn lag_of(id: u32) -> i64 {
    if id == 0 {
        0
    } else {
        clocks().lag(ClockId(id))
    }
}

/// A stamp on clock `id` as a world-clock value (for saving).
#[inline]
#[must_use]
pub fn to_world(id: u32, stamp: i64) -> i64 {
    shifted(stamp, lag_of(id))
}

/// A world-clock value (from a save) as a stamp on clock `id`.
#[inline]
#[must_use]
pub fn from_world(id: u32, stamp: i64) -> i64 {
    shifted(stamp, -lag_of(id))
}

/// Something that holds game-time stamps it can move by `delta` ticks (FINAL §3.8 rebase).
///
/// Every stamp field in the audit list
/// (`stamp_audit.txt`) is moved by exactly one implementation.
pub trait TickStamps {
    /// Adds `delta` to every stored game-time stamp. `delta == 0` must change nothing.
    fn rebase(&self, delta: i64);
}

/// `stamp + delta`, saturating; the sentinels `i64::MIN` and `i64::MAX` ("never") stay.
#[inline]
#[must_use]
pub const fn shifted(stamp: i64, delta: i64) -> i64 {
    if delta == 0 || stamp == i64::MIN || stamp == i64::MAX {
        stamp
    } else {
        stamp.saturating_add(delta)
    }
}

/// [`shifted`] for a `u64` stamp (pathfinder stamps): clamped at 0; `u64::MAX` stays.
#[inline]
#[must_use]
pub const fn shifted_u64(stamp: u64, delta: i64) -> u64 {
    if delta == 0 || stamp == u64::MAX {
        stamp
    } else {
        stamp.saturating_add_signed(delta)
    }
}

/// Shifts a stamp in place.
#[inline]
pub const fn shift_stamp(stamp: &mut i64, delta: i64) {
    *stamp = shifted(*stamp, delta);
}

/// Shifts an `Option` stamp in place.
#[inline]
pub const fn shift_stamp_opt(stamp: &mut Option<i64>, delta: i64) {
    if let Some(value) = stamp {
        *value = shifted(*value, delta);
    }
}

/// Shifts an atomic stamp.
#[inline]
pub fn shift_stamp_atomic(stamp: &AtomicI64, delta: i64) {
    if delta != 0 {
        let _ = stamp.fetch_update(Ordering::AcqRel, Ordering::Acquire, |v| {
            Some(shifted(v, delta))
        });
    }
}

/// [`shift_stamp_atomic`] for a stamp whose 0 means "never" (a hopper that never ticked, a
/// villager that never shared gossip): 0 stays.
#[inline]
pub fn shift_stamp_atomic_keep_zero(stamp: &AtomicI64, delta: i64) {
    if delta != 0 {
        let _ = stamp.fetch_update(Ordering::AcqRel, Ordering::Acquire, |v| {
            Some(if v == 0 { 0 } else { shifted(v, delta) })
        });
    }
}

/// Shifts an atomic `u64` stamp.
#[inline]
pub fn shift_stamp_atomic_u64(stamp: &AtomicU64, delta: i64) {
    if delta != 0 {
        let _ = stamp.fetch_update(Ordering::AcqRel, Ordering::Acquire, |v| {
            Some(shifted_u64(v, delta))
        });
    }
}

/// Shifts an `AtomicCell<i64>` stamp.
#[inline]
pub fn shift_stamp_cell(stamp: &AtomicCell<i64>, delta: i64) {
    if delta != 0 {
        let _ = stamp.fetch_update(|v| Some(shifted(v, delta)));
    }
}

/// Shifts a saved `long` stamp at `path` / `key` of `nbt` by `delta` (a block entity's
/// world-clock save or load, S10). Values for which `is_stamp` is false (sentinels such as
/// "unset") and missing tags stay.
pub fn shift_saved_long(
    nbt: &mut pumpkin_nbt::compound::NbtCompound,
    path: &[&str],
    key: &str,
    delta: i64,
    is_stamp: impl Fn(i64) -> bool,
) {
    if delta == 0 {
        return;
    }
    let Some((first, rest)) = path.split_first() else {
        if let Some(value) = nbt.get_long(key)
            && is_stamp(value)
        {
            nbt.put_long(key, shifted(value, delta));
        }
        return;
    };
    if let Some(child) = nbt.get_compound(first) {
        let mut child = child.clone();
        shift_saved_long(&mut child, rest, key, delta, is_stamp);
        nbt.put_compound(first, child);
    }
}

/// Kinds the detector already reported.
static REPORTED: LazyLock<Mutex<FxHashSet<&'static str>>> =
    LazyLock::new(|| Mutex::new(FxHashSet::default()));
/// Every future stamp seen (also the repeats), for tests.
static FUTURE_STAMPS: AtomicU64 = AtomicU64::new(0);

/// Debug detector (FINAL §5 S10) for a past stamp that reads as future.
///
/// A stamp that records something that already happened (a last tick, a last hit) read with
/// `stamp > now` means its clock was not rebased or shifted. Logs
/// once per `kind`. Only active with the ownership checks on (`debug_ownership_checks`, on in
/// debug builds); a no-op otherwise. It never changes game state.
#[inline]
pub fn check_past_stamp(kind: &'static str, stamp: i64, now: i64) {
    if stamp > now && stamp != i64::MAX && super::gate::checks_enabled() {
        report_future_stamp(kind, stamp, now);
    }
}

#[cold]
fn report_future_stamp(kind: &'static str, stamp: i64, now: i64) {
    FUTURE_STAMPS.fetch_add(1, Ordering::Relaxed);
    if REPORTED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(kind)
    {
        tracing::warn!(
            "future tick stamp: {kind} reads {stamp} at time {now} (a missed clock rebase or \
             block entity shift)"
        );
    }
}

/// Future stamps seen by [`check_past_stamp`] so far (tests).
#[must_use]
pub fn future_stamps_seen() -> u64 {
    FUTURE_STAMPS.load(Ordering::Relaxed)
}

/// Whether [`check_past_stamp`] has reported `kind` (tests).
#[must_use]
pub fn future_stamp_reported(kind: &str) -> bool {
    REPORTED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .contains(kind)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn world_clock_has_no_lag_and_never_freezes() {
        let table = ClockTable::new();
        assert_eq!(table.lag(ClockId::WORLD), 0);
        table.set_lag(ClockId::WORLD, 5);
        table.freeze(ClockId::WORLD, ClockId(3));
        assert_eq!(table.lag(ClockId::WORLD), 0);
        assert!(!table.is_frozen(ClockId::WORLD));
        assert_eq!(table.resolve(ClockId::WORLD), Some(ClockId::WORLD));
        assert_eq!(lag_of(0), 0);
        assert_eq!(to_world(0, 17), 17);
        assert_eq!(from_world(0, 17), 17);
    }

    #[test]
    fn rebase_delta_moves_a_stamp_onto_the_other_clock() {
        let table = ClockTable::new();
        // World time 10_000: region A at 8_000 (lag 2000), B at 10_000 (lag 0).
        let a = table.create(2000);
        let b = table.create(0);
        // A mob angry until 8_600 on A has 600 ticks left; on B that is 10_600.
        let delta = table.rebase_delta(a, b);
        assert_eq!(shifted(8_600, delta), 10_600);
        assert_eq!(table.rebase_delta(b, a), -2000);
        assert_eq!(table.rebase_delta(a, a), 0);
        // From the world clock onto A.
        assert_eq!(
            shifted(10_100, table.rebase_delta(ClockId::WORLD, a)),
            8_100
        );
    }

    #[test]
    fn frozen_clocks_follow_their_successor() {
        let table = ClockTable::new();
        let a = table.create(2000);
        let b = table.create(0);
        let t = table.create(0);
        // A merges into T 2000 ticks later than its own time: A's stamps move by 2000.
        table.freeze(a, t);
        table.freeze(b, t);
        table.set_lag(a, 7);
        assert_eq!(table.lag(a), 2000, "a frozen clock ignores set_lag");
        assert!(table.is_frozen(a));
        assert_eq!(table.resolve(a), Some(t));
        assert_eq!(table.rebase_delta(a, t), 2000);
        assert_eq!(table.rebase_delta(b, t), 0);
        // T lags further before A's entity turns: the delta is still the merge's jump.
        table.set_lag(t, 50);
        assert_eq!(table.lag(a), 2050);
        assert_eq!(table.rebase_delta(a, t), 2000);
        // T merges on into U, 30 ticks behind U.
        let u = table.create(20);
        table.freeze(t, u);
        assert_eq!(table.resolve(a), Some(u));
        assert_eq!(table.rebase_delta(t, u), 30);
        assert_eq!(table.rebase_delta(a, u), 2030);
        // A removed region keeps its absolute lag.
        let gone = table.create(3);
        table.freeze(gone, ClockId::WORLD);
        assert_eq!(table.resolve(gone), None);
        assert_eq!(table.lag(gone), 3);
        table.freeze(u, u);
        assert!(!table.is_frozen(u), "never frozen onto itself");
        assert_eq!(table.len(), 6);
    }

    #[test]
    fn saved_longs_shift_at_their_path() {
        let mut nbt = pumpkin_nbt::compound::NbtCompound::new();
        let mut listener = pumpkin_nbt::compound::NbtCompound::new();
        let mut selector = pumpkin_nbt::compound::NbtCompound::new();
        selector.put_long("tick", 40);
        listener.put_compound("selector", selector);
        nbt.put_compound("listener", listener);
        nbt.put_long("LastExecution", -1);
        shift_saved_long(&mut nbt, &["listener", "selector"], "tick", 7, |t| t >= 0);
        shift_saved_long(&mut nbt, &[], "LastExecution", 7, |t| t >= 0);
        shift_saved_long(&mut nbt, &["missing"], "tick", 7, |_| true);
        let tick = nbt
            .get_compound("listener")
            .and_then(|l| l.get_compound("selector"))
            .and_then(|s| s.get_long("tick"));
        assert_eq!(tick, Some(47));
        assert_eq!(nbt.get_long("LastExecution"), Some(-1));
    }

    #[test]
    fn shifting_keeps_sentinels_and_saturates() {
        assert_eq!(shifted(i64::MIN, 5), i64::MIN);
        assert_eq!(shifted(i64::MAX, -5), i64::MAX);
        assert_eq!(shifted(i64::MAX - 1, 5), i64::MAX);
        assert_eq!(shifted(-1, 0), -1);
        assert_eq!(shifted_u64(3, -10), 0);
        assert_eq!(shifted_u64(u64::MAX, -10), u64::MAX);
        let mut value = Some(4);
        shift_stamp_opt(&mut value, 6);
        assert_eq!(value, Some(10));
        let atomic = AtomicI64::new(1);
        shift_stamp_atomic(&atomic, 2);
        assert_eq!(atomic.load(Ordering::Relaxed), 3);
        let cell = AtomicCell::new(1i64);
        shift_stamp_cell(&cell, -2);
        assert_eq!(cell.load(), -1);
        let never = AtomicI64::new(0);
        shift_stamp_atomic_keep_zero(&never, 2000);
        assert_eq!(never.load(Ordering::Relaxed), 0, "0 means never and stays");
        let set = AtomicI64::new(7);
        shift_stamp_atomic_keep_zero(&set, 2000);
        assert_eq!(set.load(Ordering::Relaxed), 2007);
        let atomic = AtomicU64::new(5);
        shift_stamp_atomic_u64(&atomic, 5);
        assert_eq!(atomic.load(Ordering::Relaxed), 10);
    }

    #[test]
    fn the_detector_reports_a_future_stamp_once_per_kind() {
        check_past_stamp("clock_test.past", 5, 10);
        check_past_stamp("clock_test.never", i64::MAX, 10);
        assert!(!future_stamp_reported("clock_test.past"));
        assert!(!future_stamp_reported("clock_test.never"));
        if super::super::gate::checks_enabled() {
            let before = future_stamps_seen();
            check_past_stamp("clock_test.future", 11, 10);
            check_past_stamp("clock_test.future", 12, 10);
            assert!(future_stamp_reported("clock_test.future"));
            assert!(future_stamps_seen() >= before + 2);
        }
    }
}
