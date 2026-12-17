//! Tick statistics of the loops in `regions` mode (FINAL §3.14, step S11).
//!
//! The loops are the server tick (G) and every region. The numbers serve `/tick query`,
//! `/tps`, `/regions` and what plugins see (Paper `getTPS()`, `getAverageTickTime()`,
//! `getTickTimes()`, Wasm `get-tps`, `get-mspt`, `get-tick-info`; FINAL §3.13 last row).
//!
//! Every loop keeps its tick durations and tick ends in a [`TickStats`]: G in
//! `Server::tick_stats`, each region in `Region::stats`. In `global` mode nothing here is used:
//! the `Server::plugin_*` functions return exactly what `get_tps`, `get_mspt` and
//! `get_tick_times_nanos_copy` returned before.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use pumpkin_config::world::PluginTpsSource;
use pumpkin_util::math::vector3::Vector3;
use rustc_hash::FxHashMap;

use super::region::{
    self, Region, STATE_DEAD, STATE_FREE, STATE_MERGE_WAIT, STATE_MERGING, STATE_TICKING,
};
use super::regionizer::RegionId;
use super::scheduler::mono_nanos;
use crate::entity::EntityBase;
use crate::server::Server;
use crate::server::tick_stats::{TICK_SAMPLES, TickStats};
use crate::world::World;

const NANOS_PER_MILLI: f64 = 1_000_000.0;

/// The numbers of one tick loop.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LoopNumbers {
    /// Measured ticks per second; the tick rate until two ticks ended.
    pub tps: f64,
    /// Average tick duration over the last ticks, in milliseconds.
    pub mspt: f64,
    /// Median and 95th percentile of the stored tick durations, in milliseconds.
    pub p50_ms: f64,
    pub p95_ms: f64,
    /// Ticks run.
    pub ticks: u64,
}

impl LoopNumbers {
    /// `ticks` is the loop's tick count; `samples` how many durations its stats hold (S11 FIX:
    /// for a region the stats' own count, [`TickStats::recorded`], since a split child or a
    /// merged region has a tick count its stats did not see).
    fn of(
        stats: &TickStats,
        ticks: u64,
        samples: u64,
        now: i64,
        nanos_per_tick: i64,
        rate: f32,
    ) -> Self {
        let done = i32::try_from(samples).unwrap_or(i32::MAX);
        Self {
            tps: stats
                .tps_at(now, nanos_per_tick)
                .unwrap_or_else(|| f64::from(rate)),
            mspt: stats.average_nanos(done) as f64 / NANOS_PER_MILLI,
            p50_ms: stats.percentile_nanos(samples, 50) as f64 / NANOS_PER_MILLI,
            p95_ms: stats.percentile_nanos(samples, 95) as f64 / NANOS_PER_MILLI,
            ticks,
        }
    }
}

/// One region in `/regions` (FINAL §3.14).
#[derive(Clone, Debug)]
pub struct RegionReport {
    pub id: RegionId,
    /// The world's name (`minecraft:overworld`).
    pub world: &'static str,
    /// `free`, `ticking`, `merging`, `merge-wait` or `dead`.
    pub state: &'static str,
    /// Grid sections the regionizer gives the region.
    pub sections: usize,
    /// Active chunks it ticks (its chunk set).
    pub chunks: usize,
    /// Players and other entities that stand in its chunks.
    pub players: usize,
    pub entities: usize,
    /// The names of those players.
    pub names: Vec<String>,
    /// Block x and z of its first player, else the middle of its chunks; `None` without chunks.
    pub at: Option<(i32, i32)>,
    /// The region's game time and how far its clock is behind the world clock.
    pub rt: i64,
    pub lag: i64,
    pub numbers: LoopNumbers,
    /// Time chains had the region lent, and how many lends ended (gate statistics).
    pub lent_ms: f64,
    pub lends: u64,
    /// Time its ticks waited for the main token, a plugin or a borrowed region.
    pub wait_ms: f64,
    /// Summed lateness of its tick starts behind their deadlines (EDF queue delay).
    pub queue_delay_ms: f64,
    /// Debug sleep per tick (`/regions debug sleep`), in milliseconds.
    pub debug_sleep_ms: u64,
}

impl RegionReport {
    /// Lent time as a share of the scheduled time of the region's ticks (its ticks at the
    /// tick rate): how much of its time chains held it.
    #[must_use]
    pub fn lent_percent(&self, nanos_per_tick: i64) -> f64 {
        percent_of_ticks(self.lent_ms, self.numbers.ticks, nanos_per_tick)
    }

    /// Time spent waiting, as a share of the scheduled time of its ticks.
    #[must_use]
    pub fn wait_percent(&self, nanos_per_tick: i64) -> f64 {
        percent_of_ticks(self.wait_ms, self.numbers.ticks, nanos_per_tick)
    }
}

fn percent_of_ticks(ms: f64, ticks: u64, nanos_per_tick: i64) -> f64 {
    let scheduled_ms = ticks as f64 * nanos_per_tick as f64 / NANOS_PER_MILLI;
    if scheduled_ms <= 0.0 {
        0.0
    } else {
        (ms / scheduled_ms * 100.0).min(100.0)
    }
}

const fn state_name(state: u8) -> &'static str {
    match state {
        STATE_FREE => "free",
        STATE_TICKING => "ticking",
        STATE_MERGING => "merging",
        STATE_MERGE_WAIT => "merge-wait",
        STATE_DEAD => "dead",
        _ => "?",
    }
}

/// The numbers of the server tick (G).
#[must_use]
pub fn g_numbers(server: &Server) -> LoopNumbers {
    let manager = &server.tick_rate_manager;
    let ticks = u64::try_from(server.tick_count.load(Ordering::Relaxed)).unwrap_or(0);
    LoopNumbers::of(
        &server.tick_stats,
        ticks,
        ticks,
        mono_nanos(),
        manager.nanoseconds_per_tick(),
        manager.tickrate(),
    )
}

/// The numbers of one region.
#[must_use]
pub fn region_numbers(server: &Server, region: &Region) -> LoopNumbers {
    let manager = &server.tick_rate_manager;
    LoopNumbers::of(
        &region.stats,
        region.region_tick.load(Ordering::Acquire),
        region.stats.recorded(),
        mono_nanos(),
        manager.nanoseconds_per_tick(),
        manager.tickrate(),
    )
}

/// The players (name, block x and z) that stand in each region of `world`.
fn players_per_region(world: &World) -> FxHashMap<RegionId, Vec<(String, (i32, i32))>> {
    let mut counts: FxHashMap<RegionId, Vec<(String, (i32, i32))>> = FxHashMap::default();
    let Some(regions) = world.regions() else {
        return counts;
    };
    for player in world.players.load().iter() {
        let base = player.get_entity();
        if base.is_removed() {
            continue;
        }
        if let Some(owner) = regions.owner_id(base.chunk_pos.load()) {
            let at = base.pos.load();
            counts.entry(owner).or_default().push((
                player.gameprofile.name.clone(),
                (at.x.floor() as i32, at.z.floor() as i32),
            ));
        }
    }
    counts
}

/// The block in the middle of these chunks.
fn middle(chunks: impl Iterator<Item = (i32, i32)>) -> Option<(i32, i32)> {
    let (mut x, mut z, mut count) = (0i64, 0i64, 0i64);
    for chunk in chunks {
        x += i64::from(chunk.0);
        z += i64::from(chunk.1);
        count += 1;
    }
    (count > 0).then(|| ((x * 16 / count) as i32 + 8, (z * 16 / count) as i32 + 8))
}

/// The report of every live region of `world`, by id.
#[must_use]
pub fn world_report(server: &Server, world: &World) -> Vec<RegionReport> {
    let Some(regions) = world.regions() else {
        return Vec::new();
    };
    let players = players_per_region(world);
    let mut entities: FxHashMap<RegionId, usize> = FxHashMap::default();
    for entity in world.entities.load().iter() {
        let base = entity.get_entity();
        if base.is_removed() {
            continue;
        }
        if let Some(owner) = regions.owner_id(base.chunk_pos.load()) {
            *entities.entry(owner).or_insert(0) += 1;
        }
    }
    let mut live = regions.regions();
    live.sort_by_key(|region| region.id);
    live.iter()
        .map(|region| {
            let stats = region.gate.stats();
            let here = players.get(&region.id).map_or(&[][..], Vec::as_slice);
            let chunks = region.chunk_set.load();
            RegionReport {
                id: region.id,
                world: world.dimension.minecraft_name,
                state: state_name(region.state.load(Ordering::Acquire)),
                sections: regions.with_regionizer(|regionizer| regionizer.section_count(region.id)),
                chunks: chunks.len(),
                players: here.len(),
                names: here.iter().map(|(name, _)| name.clone()).collect(),
                at: here
                    .first()
                    .map(|(_, at)| *at)
                    .or_else(|| middle(chunks.iter().map(|chunk| (chunk.x, chunk.y)))),
                entities: entities.get(&region.id).copied().unwrap_or(0),
                rt: region.game_time(),
                lag: region.lag(),
                numbers: region_numbers(server, region),
                lent_ms: stats.lent_nanos.load(Ordering::Relaxed) as f64 / NANOS_PER_MILLI,
                lends: stats.lends.load(Ordering::Relaxed),
                wait_ms: region.stats.wait_nanos.load(Ordering::Relaxed) as f64 / NANOS_PER_MILLI,
                queue_delay_ms: region.stats.queue_delay_nanos.load(Ordering::Relaxed) as f64
                    / NANOS_PER_MILLI,
                debug_sleep_ms: region.debug_sleep_ms.load(Ordering::Relaxed),
            }
        })
        .collect()
}

/// The report of every region of every world.
#[must_use]
pub fn server_report(server: &Server) -> Vec<RegionReport> {
    server
        .worlds
        .load()
        .iter()
        .flat_map(|world| world_report(server, world))
        .collect()
}

/// The live region that owns the block at `position` in `world`.
#[must_use]
pub fn region_at(world: &World, position: Vector3<f64>) -> Option<Arc<Region>> {
    let chunk = pumpkin_util::math::vector2::Vector2::new(
        (position.x.floor() as i32) >> 4,
        (position.z.floor() as i32) >> 4,
    );
    world
        .regions()?
        .region_of_chunk(chunk)
        .filter(|region| !region.is_dead())
}

/// The region whose code calls a plugin-visible getter.
///
/// That is the innermost region that runs on this thread (an event its tick fired, a command of
/// one of its players), else the region that dispatched the calling chain (its code took the
/// main token for it; a handler on another thread, S11 FIX), else the region the calling chain
/// works in (its time context), else none (G).
#[must_use]
pub fn calling_region() -> Option<Arc<Region>> {
    region::current_innermost()
        .or_else(region::dispatch_region)
        .or_else(region::chain_time_region)
        .filter(|region| !region.is_dead())
}

/// Whether a region of `world` owns the chunk `player` stands in, so a free region ticks it
/// (`TickScope::players`) and sends its debug samples (FINAL §3.14).
#[must_use]
pub fn ticked_by_a_region(world: &World, player: &crate::entity::player::Player) -> bool {
    world.regions().is_some_and(|regions| {
        regions
            .owner_id(player.get_entity().chunk_pos.load())
            .is_some()
    })
}

/// Sends one tick's `CDebugSample` (the F3 tick graph) to the subscribed operators.
///
/// The recipients are taken from `players`; it is the same packet `Server::update_tick_times` sends for the server tick: a free
/// region sends its own ticks to the players it ticks (FINAL §3.14).
pub fn send_debug_sample(
    players: &[Arc<crate::entity::player::Player>],
    tick_duration_nanos: i64,
    target_tick_nanos: i64,
) {
    let mut recipients = players
        .iter()
        .filter(|player| {
            player.subscribed_debug_sample.load(Ordering::Relaxed)
                && player.permission_lvl.load() >= pumpkin_util::PermissionLvl::Two
        })
        .filter_map(|player| player.client.java())
        .peekable();
    if recipients.peek().is_none() {
        return;
    }
    let sample_slice = [
        tick_duration_nanos.max(target_tick_nanos),
        tick_duration_nanos,
        0,
        target_tick_nanos.saturating_sub(tick_duration_nanos),
    ];
    let packet = pumpkin_protocol::java::client::play::CDebugSample::new(
        &sample_slice,
        pumpkin_protocol::codec::var_int::VarInt(0),
    );
    World::broadcast_java_clients(&packet, recipients);
}

/// The loop with the lowest TPS among G and the regions with players (FINAL §3.13
/// `min_with_players`).
fn min_with_players(server: &Server) -> f64 {
    let mut tps = g_numbers(server).tps;
    for world in server.worlds.load().iter() {
        let Some(regions) = world.regions() else {
            continue;
        };
        let players = players_per_region(world);
        for (id, _) in players {
            if let Some(region) = regions.record(id).filter(|region| !region.is_dead()) {
                tps = tps.min(region_numbers(server, &region).tps);
            }
        }
    }
    tps
}

impl Server {
    /// Whether the server runs `[world.regions] mode = "regions"` (it has region loops).
    #[must_use]
    pub fn regions_mode(&self) -> bool {
        self.region_loops().is_some()
    }

    /// The TPS plugins see (Paper `getTPS()`, Wasm `get-tps`).
    ///
    /// `global`: [`Self::get_tps`], unchanged. `regions`: by `plugin_tps_source`: the lowest of
    /// G and the regions with players (default), G's, or the calling region's (Folia style);
    /// measured tick rates, at most the tick rate.
    #[must_use]
    pub fn plugin_tps(&self) -> f64 {
        let Some(loops) = self.region_loops() else {
            return self.get_tps();
        };
        self.plugin_tps_from(loops.config().tps_source)
    }

    /// [`Self::plugin_tps`] in `regions` mode with `source` as `plugin_tps_source`.
    #[must_use]
    pub fn plugin_tps_from(&self, source: PluginTpsSource) -> f64 {
        let tps = match source {
            PluginTpsSource::MinWithPlayers => min_with_players(self),
            PluginTpsSource::Global => g_numbers(self).tps,
            PluginTpsSource::Region => calling_region().map_or_else(
                || g_numbers(self).tps,
                |region| region_numbers(self, &region).tps,
            ),
        };
        tps.min(f64::from(self.tick_rate_manager.tickrate()))
    }

    /// The average tick time plugins see in milliseconds (Paper `getAverageTickTime()`, Wasm
    /// `get-mspt`): `global` as before; `regions`: the calling region's loop, else G's.
    #[must_use]
    pub fn plugin_mspt(&self) -> f64 {
        if !self.regions_mode() {
            return self.get_mspt();
        }
        calling_region().map_or_else(
            || self.get_mspt(),
            |region| region_numbers(self, &region).mspt,
        )
    }

    /// The last tick durations plugins see (Paper `getTickTimes()`, the Wasm tick info): the
    /// same loop as [`Self::plugin_mspt`].
    #[must_use]
    pub fn plugin_tick_times_nanos(&self) -> [i64; TICK_SAMPLES] {
        if !self.regions_mode() {
            return self.get_tick_times_nanos_copy();
        }
        calling_region().map_or_else(
            || self.get_tick_times_nanos_copy(),
            |region| region.stats.times_nanos(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shares_are_of_the_scheduled_tick_time() {
        // 100 ticks at 50 ms = 5 s; 500 ms is 10 %.
        assert!((percent_of_ticks(500.0, 100, 50_000_000) - 10.0).abs() < 1e-9);
        assert!(percent_of_ticks(500.0, 0, 50_000_000).abs() < 1e-9);
        assert!((percent_of_ticks(1e9, 1, 50_000_000) - 100.0).abs() < 1e-9);
    }

    #[test]
    fn a_split_childs_numbers_are_its_own_samples() {
        // A child with its parent's tick count (500) and fresh stats: 3 ticks of 10 ms.
        let stats = TickStats::new();
        for _ in 0..3 {
            stats.record_next(10_000_000);
        }
        let numbers = LoopNumbers::of(&stats, 500, stats.recorded(), 0, 50_000_000, 20.0);
        assert!((numbers.mspt - 10.0).abs() < 1e-9, "{numbers:?}");
        assert!((numbers.p50_ms - 10.0).abs() < 1e-9, "{numbers:?}");
        assert!((numbers.p95_ms - 10.0).abs() < 1e-9, "{numbers:?}");
        assert_eq!(numbers.ticks, 500);
    }

    #[test]
    fn numbers_of_an_idle_loop_are_the_tick_rate() {
        let stats = TickStats::new();
        let numbers = LoopNumbers::of(&stats, 0, 0, 0, 50_000_000, 20.0);
        assert!((numbers.tps - 20.0).abs() < 1e-9);
        assert!(numbers.mspt.abs() < 1e-9);
        assert_eq!(numbers.ticks, 0);
    }
}
