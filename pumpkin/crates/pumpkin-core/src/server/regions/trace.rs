//! What the threads inside region elements are doing, for the lend watchdog (B1 diagnostics).
//!
//! A thread's elements live in a thread-local stack ([`super::gate`]), which a borrower waiting
//! for them cannot read. This module mirrors the few facts the watchdog needs into a per-thread
//! record that other threads can read: for each element the region, whether it is counted at the
//! gate, where it entered (the caller of the element, via `#[track_caller]`), when, and an
//! optional id (the player or entity of the turn); and for the thread the wait it is parked in
//! (a region gate, a drain, the main token, a `block_on`, a suspended wait), with its start.
//!
//! Writes are relaxed stores of the owning thread (a handful per element); reads are racy
//! snapshots, good enough for a dump. [`dump`] runs only when the watchdog fires.

use std::{
    cell::Cell,
    fmt::Write as _,
    marker::PhantomData,
    panic::Location,
    sync::{
        Arc, LazyLock, Mutex, PoisonError, Weak,
        atomic::{AtomicI64, AtomicPtr, AtomicU8, AtomicU64, AtomicUsize, Ordering},
    },
    time::Instant,
};

use super::regionizer::RegionId;

/// Elements per thread that are recorded; deeper nesting is counted but not described.
const DEPTH: usize = 8;

/// "No id noted for this element".
pub const NO_ID: i64 = i64::MIN;

/// What a thread waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Wait {
    None = 0,
    /// An element waits for a region gate to open (arg: region).
    GateOpen = 1,
    /// A borrower waits for a region's in-flight elements (arg: region).
    Drain = 2,
    /// A region driver waits for something else (the main token, a plugin, a borrowed region).
    DriverBlocked = 3,
    /// `PluginManager::block_on` (a future on this thread).
    BlockOn = 4,
    /// Inside [`super::gate::suspended`] (elements left).
    Suspended = 5,
    /// Waiting for the main token (a core root's admission).
    MainToken = 6,
}

impl Wait {
    /// What the thread waits for (a gate, a drain, the main token), as opposed to how it waits
    /// (a driver's blocked wait, a `block_on`, a suspended wait).
    const fn is_reason(self) -> bool {
        matches!(self, Self::GateOpen | Self::Drain | Self::MainToken)
    }

    const fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::GateOpen,
            2 => Self::Drain,
            3 => Self::DriverBlocked,
            4 => Self::BlockOn,
            5 => Self::Suspended,
            6 => Self::MainToken,
            _ => Self::None,
        }
    }
}

static EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);

fn now_nanos() -> u64 {
    u64::try_from(EPOCH.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

/// Whether an element is counted at its gate, as the trace shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Counted {
    /// Left (by `suspended` or an admission wait): the gate does not wait for it.
    Left = 0,
    /// Counted: a drain of its region waits for it.
    Yes = 1,
    /// Handed to a chain by an admission; counted again when that chain ends, possibly by
    /// another thread (so this record may lag behind).
    Admitted = 2,
}

impl Counted {
    const fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Yes,
            2 => Self::Admitted,
            _ => Self::Left,
        }
    }
}

#[derive(Default)]
struct Slot {
    /// Region + 1; 0 = empty.
    region: AtomicU64,
    /// A [`Counted`].
    counted: AtomicU8,
    location: AtomicPtr<Location<'static>>,
    since: AtomicU64,
    id: AtomicI64,
}

struct Record {
    number: usize,
    name: String,
    depth: AtomicUsize,
    slots: [Slot; DEPTH],
    wait: AtomicU8,
    wait_arg: AtomicU64,
    wait_since: AtomicU64,
    /// The wait the current one is nested in: the innermost enclosing reason
    /// ([`Wait::is_reason`]) if there is one, else the immediately enclosing wait (a driver's
    /// blocked wait for a gate shows as `DriverBlocked` inside `GateOpen`; a `block_on` inside a
    /// main-token wait keeps `MainToken`).
    outer: AtomicU8,
    outer_arg: AtomicU64,
}

static RECORDS: Mutex<Vec<Weak<Record>>> = Mutex::new(Vec::new());
static NEXT_RECORD: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static RECORD: Arc<Record> = register();
    /// Set while a mirror write is under way, so a nested call (none today) cannot see half a
    /// record; also keeps the thread-local cheap to reach.
    static BUSY: Cell<bool> = const { Cell::new(false) };
}

fn register() -> Arc<Record> {
    let record = Arc::new(Record {
        number: NEXT_RECORD.fetch_add(1, Ordering::Relaxed),
        name: std::thread::current().name().map_or_else(
            || format!("{:?}", std::thread::current().id()),
            str::to_owned,
        ),
        depth: AtomicUsize::new(0),
        slots: Default::default(),
        wait: AtomicU8::new(0),
        wait_arg: AtomicU64::new(0),
        wait_since: AtomicU64::new(0),
        outer: AtomicU8::new(0),
        outer_arg: AtomicU64::new(0),
    });
    let mut records = RECORDS.lock().unwrap_or_else(PoisonError::into_inner);
    records.retain(|known| known.strong_count() > 0);
    records.push(Arc::downgrade(&record));
    record
}

fn with_record(f: impl FnOnce(&Record)) {
    // `try_with`: a thread-local destructor (thread exit) may still run elements.
    let _ = RECORD.try_with(|record| {
        if !BUSY.replace(true) {
            f(record);
            BUSY.set(false);
        }
    });
}

/// An element of `region` was entered (counted) at `location`.
pub(super) fn push(region: RegionId, location: &'static Location<'static>) {
    with_record(|record| {
        let depth = record.depth.load(Ordering::Relaxed);
        if let Some(slot) = record.slots.get(depth) {
            slot.region.store(region.wrapping_add(1), Ordering::Relaxed);
            slot.counted.store(Counted::Yes as u8, Ordering::Relaxed);
            slot.location
                .store(std::ptr::from_ref(location).cast_mut(), Ordering::Relaxed);
            slot.since.store(now_nanos(), Ordering::Relaxed);
            slot.id.store(NO_ID, Ordering::Relaxed);
        }
        record.depth.store(depth + 1, Ordering::Relaxed);
    });
}

/// The innermost element ended.
pub(super) fn pop() {
    with_record(|record| {
        let depth = record.depth.load(Ordering::Relaxed).saturating_sub(1);
        if let Some(slot) = record.slots.get(depth) {
            slot.region.store(0, Ordering::Relaxed);
        }
        record.depth.store(depth, Ordering::Relaxed);
    });
}

/// Mirrors whether each element of the thread (outermost first) is counted at its gate.
pub(super) fn set_counted(counted: impl Iterator<Item = Counted>) {
    with_record(|record| {
        for (slot, counted) in record.slots.iter().zip(counted) {
            slot.counted.store(counted as u8, Ordering::Relaxed);
        }
    });
}

/// Notes the id (player or entity) the innermost element runs for.
pub fn note_id(id: i64) {
    with_record(|record| {
        let depth = record.depth.load(Ordering::Relaxed);
        if let Some(slot) = depth.checked_sub(1).and_then(|top| record.slots.get(top)) {
            slot.id.store(id, Ordering::Relaxed);
        }
    });
}

/// Marks this thread as waiting for `wait` (with `arg`) until the guard drops; the previous
/// wait is restored then (waits nest: a suspended wait that blocks on a gate).
#[must_use]
pub fn waiting(wait: Wait, arg: u64) -> WaitGuard {
    let mut previous = Saved::default();
    with_record(|record| {
        previous = Saved {
            wait: record.wait.swap(wait as u8, Ordering::Relaxed),
            arg: record.wait_arg.swap(arg, Ordering::Relaxed),
            since: record.wait_since.swap(now_nanos(), Ordering::Relaxed),
            outer: record.outer.load(Ordering::Relaxed),
            outer_arg: record.outer_arg.load(Ordering::Relaxed),
        };
        // The innermost enclosing reason, else the innermost enclosing wait; a wait outside
        // any other keeps the empty outer.
        let enclosing = Wait::from_u8(previous.wait);
        let outer = Wait::from_u8(previous.outer);
        if enclosing != Wait::None && (enclosing.is_reason() || !outer.is_reason()) {
            record.outer.store(previous.wait, Ordering::Relaxed);
            record.outer_arg.store(previous.arg, Ordering::Relaxed);
        }
    });
    WaitGuard(previous, PhantomData)
}

/// A thread's wait as [`waiting`] found it.
#[derive(Default)]
struct Saved {
    wait: u8,
    arg: u64,
    since: u64,
    outer: u8,
    outer_arg: u64,
}

/// Restores the previous wait of the thread. Not `Send`: it restores this thread's record.
pub struct WaitGuard(Saved, PhantomData<*const ()>);

impl Drop for WaitGuard {
    fn drop(&mut self) {
        let saved = &self.0;
        with_record(|record| {
            record.wait.store(saved.wait, Ordering::Relaxed);
            record.wait_arg.store(saved.arg, Ordering::Relaxed);
            record.wait_since.store(saved.since, Ordering::Relaxed);
            record.outer.store(saved.outer, Ordering::Relaxed);
            record.outer_arg.store(saved.outer_arg, Ordering::Relaxed);
        });
    }
}

const fn millis_since(since: u64, now: u64) -> u64 {
    now.saturating_sub(since) / 1_000_000
}

/// One line per thread that is inside an element or waits, threads with a counted element of
/// `region` first (they are what the borrower waits for).
#[must_use]
pub fn dump(region: RegionId) -> String {
    let records: Vec<Arc<Record>> = RECORDS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .filter_map(Weak::upgrade)
        .collect();
    let now = now_nanos();
    let mut in_flight = Vec::new();
    let mut others = Vec::new();
    for record in &records {
        let depth = record.depth.load(Ordering::Relaxed);
        let wait = Wait::from_u8(record.wait.load(Ordering::Relaxed));
        if depth == 0 && wait == Wait::None {
            continue;
        }
        let mut line = format!("  #{} '{}' depth {depth}", record.number, record.name);
        let mut holds = false;
        for slot in record.slots.iter().take(depth) {
            let Some(slot_region) = slot.region.load(Ordering::Relaxed).checked_sub(1) else {
                continue;
            };
            let counted = Counted::from_u8(slot.counted.load(Ordering::Relaxed));
            // An admitted element may be counted again by now: list it with the holders.
            holds |= counted != Counted::Left && slot_region == region;
            let location = slot.location.load(Ordering::Relaxed);
            // SAFETY: the pointer is null or a `&'static Location` stored by `push`.
            let location = unsafe { location.as_ref() };
            let _ = write!(
                line,
                " | element region {slot_region}{} at {} for {} ms",
                match counted {
                    Counted::Yes => " (counted)",
                    Counted::Left => " (left)",
                    Counted::Admitted => " (admitted: counted again when its chain ends)",
                },
                location.map_or_else(|| "?".to_owned(), ToString::to_string),
                millis_since(slot.since.load(Ordering::Relaxed), now),
            );
            let id = slot.id.load(Ordering::Relaxed);
            if id != NO_ID {
                let _ = write!(line, " id {id}");
            }
        }
        if wait == Wait::None {
            line.push_str(" | running, or blocked outside a recorded wait (a lock, a rayon join)");
        } else {
            let _ = write!(
                line,
                " | waits {wait:?} ({}) for {} ms",
                record.wait_arg.load(Ordering::Relaxed),
                millis_since(record.wait_since.load(Ordering::Relaxed), now),
            );
            let outer = Wait::from_u8(record.outer.load(Ordering::Relaxed));
            if outer != Wait::None {
                let _ = write!(
                    line,
                    " inside {outer:?} ({})",
                    record.outer_arg.load(Ordering::Relaxed)
                );
            }
        }
        if holds {
            in_flight.push(line);
        } else {
            others.push(line);
        }
    }
    let mut out = format!(
        "threads with a counted element of region {region} ({}):",
        in_flight.len()
    );
    for line in in_flight {
        out.push('\n');
        out.push_str(&line);
    }
    out.push_str("\nother threads in elements or waits:");
    for line in others {
        out.push('\n');
        out.push_str(&line);
    }
    out
}
