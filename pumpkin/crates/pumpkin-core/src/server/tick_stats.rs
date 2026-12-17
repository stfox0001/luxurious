//! Rolling tick durations of one tick loop.

use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

/// How many recent ticks the average covers.
pub const TICK_SAMPLES: usize = 100;

/// The durations of the last [`TICK_SAMPLES`] ticks and their sum.
///
/// In `regions` mode (S11, FINAL §3.14) every loop (G and each region) also keeps when its last
/// ticks ended ([`Self::mark_end`]), for its measured tick rate ([`Self::tps_at`]), and how long
/// its ticks waited for others. `global` never calls those, so its numbers are today's.
pub struct TickStats {
    /// Durations in nanoseconds, slot `tick % TICK_SAMPLES`.
    times_nanos: Mutex<[i64; TICK_SAMPLES]>,
    /// Sum of `times_nanos`, for a cheap average.
    aggregated_nanos: AtomicI64,
    /// Durations recorded so far (S11 FIX): a region's own count, which a split child (fresh
    /// stats, the parent's tick count) and a merged region (its own stats, the highest tick
    /// count of the merged ones) do not share with their tick count.
    recorded: AtomicU64,
    /// The ends of the last ticks (`regions` mode).
    ends: Mutex<EndRing>,
    /// Time the loop's ticks waited for the main token, a plugin or a region a chain borrowed
    /// (`scheduler::blocking` on a region driver), summed.
    pub wait_nanos: AtomicU64,
    /// How late the loop's ticks started behind their deadline (the EDF queue delay), summed.
    pub queue_delay_nanos: AtomicU64,
}

/// The ends of the last [`TICK_SAMPLES`] ticks, on one monotonic clock.
struct EndRing {
    ends: [i64; TICK_SAMPLES],
    /// Ends stored, at most [`TICK_SAMPLES`].
    len: usize,
    /// Slot of the next end.
    next: usize,
}

impl TickStats {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            times_nanos: Mutex::new([0; TICK_SAMPLES]),
            aggregated_nanos: AtomicI64::new(0),
            recorded: AtomicU64::new(0),
            ends: Mutex::new(EndRing {
                ends: [0; TICK_SAMPLES],
                len: 0,
                next: 0,
            }),
            wait_nanos: AtomicU64::new(0),
            queue_delay_nanos: AtomicU64::new(0),
        }
    }

    /// Stores the duration of tick number `tick` (counted from 0) in its slot.
    pub fn record(&self, tick: i32, duration_nanos: i64) {
        let index = (tick % TICK_SAMPLES as i32) as usize;
        let mut times = self
            .times_nanos
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let old_time = times[index];
        times[index] = duration_nanos;
        drop(times);

        self.aggregated_nanos
            .fetch_add(duration_nanos - old_time, Ordering::Relaxed);
        self.recorded.fetch_add(1, Ordering::Relaxed);
    }

    /// Stores the duration of the next tick, numbered by [`Self::recorded`] (the region loops,
    /// S11 FIX): slot and sample count are the stats' own, so [`Self::average_nanos`] and
    /// [`Self::percentile_nanos`] with `recorded()` cover exactly the written slots. One
    /// thread records at a time (the loop's tick).
    pub fn record_next(&self, duration_nanos: i64) {
        let next = self.recorded.load(Ordering::Relaxed) % TICK_SAMPLES as u64;
        self.record(next as i32, duration_nanos);
    }

    /// How many durations were recorded.
    pub fn recorded(&self) -> u64 {
        self.recorded.load(Ordering::Relaxed)
    }

    /// The average over the last ticks, in nanoseconds, after `ticks_done` ticks in total.
    pub fn average_nanos(&self, ticks_done: i32) -> i64 {
        let sample_size = (ticks_done as usize).min(TICK_SAMPLES);
        if sample_size == 0 {
            return 0;
        }
        self.aggregated_nanos.load(Ordering::Relaxed) / sample_size as i64
    }

    /// A copy of the stored durations, in slot order.
    pub fn times_nanos(&self) -> [i64; TICK_SAMPLES] {
        *self
            .times_nanos
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The duration below which `percent` % of the stored ticks lie (vanilla `/tick query`'s
    /// percentiles: the sorted slots, index `len * percent / 100`), of the last
    /// `min(ticks_done, TICK_SAMPLES)` slots that were written.
    pub fn percentile_nanos(&self, ticks_done: u64, percent: usize) -> i64 {
        let times = self.times_nanos();
        let written = usize::try_from(ticks_done).map_or(TICK_SAMPLES, |n| n.min(TICK_SAMPLES));
        let mut samples = times[..written].to_vec();
        if samples.is_empty() {
            return 0;
        }
        samples.sort_unstable();
        samples[(samples.len() * percent.min(100) / 100).min(samples.len() - 1)]
    }

    /// Marks the end of a tick at `end_nanos` (`regions` mode).
    pub fn mark_end(&self, end_nanos: i64) {
        let mut ring = self
            .ends
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let slot = ring.next;
        ring.ends[slot] = end_nanos;
        ring.next = (slot + 1) % TICK_SAMPLES;
        ring.len = (ring.len + 1).min(TICK_SAMPLES);
    }

    /// The measured tick rate at `now_nanos` (same clock as [`Self::mark_end`]): the ticks
    /// between the oldest and the newest stored end, per second. A loop that has not ticked for
    /// longer than one tick (`nanos_per_tick`) counts the time since as well, so a stalled loop
    /// falls instead of keeping its last rate. `None` before two ticks ended.
    pub fn tps_at(&self, now_nanos: i64, nanos_per_tick: i64) -> Option<f64> {
        let ring = self
            .ends
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if ring.len < 2 {
            return None;
        }
        let newest = ring.ends[(ring.next + TICK_SAMPLES - 1) % TICK_SAMPLES];
        let oldest = ring.ends[(ring.next + TICK_SAMPLES - ring.len) % TICK_SAMPLES];
        let intervals = ring.len - 1;
        drop(ring);
        let span = (newest - oldest).max(now_nanos - oldest - nanos_per_tick.max(0));
        if span <= 0 {
            return None;
        }
        Some(intervals as f64 * 1_000_000_000.0 / span as f64)
    }
}

impl Default for TickStats {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn average_covers_the_last_hundred_ticks() {
        let stats = TickStats::new();
        assert_eq!(stats.average_nanos(0), 0);
        for tick in 0..150 {
            stats.record(tick, i64::from(tick));
        }
        // Ticks 50..150 remain.
        let expected: i64 = (50..150).sum::<i64>() / 100;
        assert_eq!(stats.average_nanos(150), expected);
        assert_eq!(stats.times_nanos()[0], 100);
        assert_eq!(stats.times_nanos()[49], 149);
        assert_eq!(stats.times_nanos()[50], 50);
    }

    #[test]
    fn record_next_counts_its_own_samples() {
        let stats = TickStats::new();
        for _ in 0..3 {
            stats.record_next(10_000_000);
        }
        assert_eq!(stats.recorded(), 3);
        let done = i32::try_from(stats.recorded()).unwrap();
        assert_eq!(stats.average_nanos(done), 10_000_000);
        assert_eq!(stats.percentile_nanos(stats.recorded(), 50), 10_000_000);
        for _ in 0..200 {
            stats.record_next(4);
        }
        assert_eq!(stats.recorded(), 203);
        assert_eq!(stats.average_nanos(203), 4);
    }

    #[test]
    fn percentiles_use_the_written_slots() {
        let stats = TickStats::new();
        assert_eq!(stats.percentile_nanos(0, 50), 0);
        for tick in 0..10 {
            stats.record(tick, i64::from(10 - tick));
        }
        // Slots 0..10 hold 10..=1.
        assert_eq!(stats.percentile_nanos(10, 50), 6);
        assert_eq!(stats.percentile_nanos(10, 95), 10);
        assert_eq!(stats.percentile_nanos(10, 0), 1);
        for tick in 10..250 {
            stats.record(tick, 7);
        }
        assert_eq!(stats.percentile_nanos(250, 99), 7);
    }

    #[test]
    fn the_rate_follows_the_tick_ends() {
        const MS: i64 = 1_000_000;
        let stats = TickStats::new();
        assert_eq!(stats.tps_at(0, 50 * MS), None);
        // 20 per second.
        for tick in 0..300 {
            stats.mark_end(tick * 50 * MS);
        }
        let now = 299 * 50 * MS + 10 * MS;
        let tps = stats.tps_at(now, 50 * MS).unwrap();
        assert!((tps - 20.0).abs() < 1e-9, "{tps}");
        // 5 per second.
        let start = now;
        for tick in 0..100 {
            stats.mark_end(start + tick * 200 * MS);
        }
        let tps = stats.tps_at(start + 99 * 200 * MS, 50 * MS).unwrap();
        assert!((tps - 5.0).abs() < 1e-9, "{tps}");
        // A stall of 10 s pulls it down.
        let tps = stats
            .tps_at(start + 99 * 200 * MS + 10_000 * MS, 50 * MS)
            .unwrap();
        assert!(tps < 3.4, "{tps}");
    }
}
