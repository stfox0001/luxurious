//! Switches of the Lithium-style optimisations (see the Lithium part of `NOTICE.md`).
//!
//! The switches let tests compare paths, and operators choose them in `[optimizations]`.
//! Opt-in paths start disabled; switches marked non-vanilla can change gameplay.

use std::sync::atomic::{AtomicBool, Ordering};

/// One optimisation that can be turned off.
pub struct Switch {
    name: &'static str,
    on: AtomicBool,
}

impl Switch {
    #[must_use]
    pub const fn new(name: &'static str) -> Self {
        Self {
            name,
            on: AtomicBool::new(true),
        }
    }

    /// Whether the optimised path runs.
    #[inline]
    #[must_use]
    pub fn on(&self) -> bool {
        self.on.load(Ordering::Relaxed)
    }

    pub fn set(&self, on: bool) {
        self.on.store(on, Ordering::Relaxed);
    }

    #[must_use]
    pub const fn name(&self) -> &'static str {
        self.name
    }
}

/// Memoised distances from a chunk section to the nearest village section (POI storage).
pub static VILLAGE_DISTANCE_CACHE: Switch = Switch::new("village_distance_cache");

/// Path type caches of finished searches are cleared in O(1) and reused (pathfinder).
pub static PATH_TYPE_CACHE_POOL: Switch = Switch::new("path_type_cache_pool");

/// A block change reaches a mob's free navigator without the update queue (queued changes first).
pub static NAVIGATION_FAST_PATH: Switch = Switch::new("navigation_fast_path");

/// The secondary job site sensor skips its scan for professions that have no such sites.
pub static SECONDARY_POI_SKIP: Switch = Switch::new("secondary_poi_skip");

/// Brain sensors sort by distance with each distance computed once.
pub static SENSOR_SORT_KEYS: Switch = Switch::new("sensor_sort_keys");

/// Entity island planning remembers contact blocks and listeners for one planning pass.
///
/// Which chunk sections hold blocks that change on contact and which mobs listen to game events
/// are looked up once per pass instead of once per entity.
pub static ISLAND_REPORT_MEMO: Switch = Switch::new("island_report_memo");

/// Entity island planning skips bookkeeping it does not need and reuses its buffers.
///
/// No id map without links, no idle entity set when every entity ticks, and grid buffers kept
/// between passes.
pub static ISLAND_PLAN_LEAN: Switch = Switch::new("island_plan_lean");

/// An item that did not move and found no fluid skips its second fluid scan.
///
/// The `needsSync` scan of such an item would find no fluid either.
pub static ITEM_FLUID_RECHECK_SKIP: Switch = Switch::new("item_fluid_recheck_skip");

/// The entity tick checks each entity chunk once.
///
/// Whether a chunk is active and loaded is asked once per chunk in a serial pass, instead of
/// once per entity in a parallel one.
pub static TICK_FILTER_CHUNK_MEMO: Switch = Switch::new("tick_filter_chunk_memo");
/// A hopper whose tick did nothing skips its ticks until something it looks at changes
/// (Lithium `block.hopper` and `world.block_entity_ticking.sleeping.hopper`), see [`stamps`].
pub static HOPPER_SLEEPING: Switch = Switch::new("hopper_sleeping");

/// An idle furnace, blast furnace or smoker skips its ticks until its block, its contents or its
/// chunk changes (Lithium `world.block_entity_ticking.sleeping.furnace`), see [`stamps`].
pub static BLOCK_ENTITY_SLEEPING: Switch = Switch::new("block_entity_sleeping");
/// Movement and block collision scans read the blocks of their box once per chunk.
pub static BLOCK_BOX_READS: Switch = Switch::new("block_box_reads");

/// Movement collision scans reuse per-thread buffers instead of allocating new lists.
pub static COLLISION_SCAN_BUFFERS: Switch = Switch::new("collision_scan_buffers");
/// Box queries of the entity index test the exact bounds before sorting, without a dedup pass.
pub static ENTITY_BOX_QUERY: Switch = Switch::new("entity_box_query");

/// The pushing and cramming check skips kinds of entities that can never be pushed (Lithium
/// `entity.collisions.unpushable_cramming`).
pub static UNPUSHABLE_SKIP: Switch = Switch::new("unpushable_skip");

/// One pushing pass looks up each entity's climbing state and the teams once, not per pair.
pub static PUSH_CHECK_REUSE: Switch = Switch::new("push_check_reuse");

/// After a successful cramming roll, stop counting at the damage threshold.
pub static CRAMMING_SHORT_COUNT: Switch = Switch {
    name: "cramming_short_count",
    on: AtomicBool::new(false),
};

/// Dispatch the base cramming event without a payload clone or duplicate handler lookup.
pub static CRAMMING_OWNED_EVENT: Switch = Switch {
    name: "cramming_owned_event",
    on: AtomicBool::new(false),
};

/// Cap ordinary villager pushes in a dense crowd. Not vanilla.
pub static DENSE_VILLAGER_PUSH: Switch = Switch {
    name: "dense_villager_push",
    on: AtomicBool::new(false),
};

// Krypton-style network optimisations (see the Krypton part of `NOTICE.md`). Each keeps the
// bytes the client gets, their order and the end-of-tick flush they go out with; only
// `LARGE_WRITE_BUFFER` changes when, inside a tick, bytes reach the socket (see there).

/// Faster AES/CFB8 of the connection.
///
/// The shift register is one 128-bit value; decryption computes the key stream of many bytes in
/// parallel (the ciphertext it depends on is already known).
pub static CFB8_FAST: Switch = Switch::new("cfb8_fast");

/// The connection writer reuses its frame buffer.
///
/// Each batch of packets is framed into the buffer of the last batch instead of a new one (no
/// allocation and regrowth per batch).
pub static FRAME_BUFFER_REUSE: Switch = Switch::new("frame_buffer_reuse");

/// A 64 KiB socket write buffer per logged-in connection instead of 8 KiB.
///
/// A tick's packets reach the socket in fewer writes. The bytes, their order and the end-of-tick
/// flush they go out with do not change. What changes is when, inside a tick, bytes are handed
/// to the socket before that flush: with 8 KiB a busy tick's first bytes go as soon as 8 KiB are
/// buffered; with 64 KiB they wait for the flush (as vanilla's `suspendFlushing` holds them)
/// unless the tick has more than 64 KiB. A packet leaves the pending-bytes limit once it is in
/// the buffer, as before, so for a stalled client up to 64 KiB of wire bytes instead of 8 KiB
/// count as sent (small against the 64 MiB limit). When a write to a stalled socket ends after
/// the tick, the 8 KiB buffer can also flush the part written while suspended on its own before
/// the tick barrier flushes the rest; the 64 KiB buffer then flushes both together. Handshake,
/// status and login keep 8 KiB. Read when a connection finishes login, so a change only affects
/// connections that log in afterwards.
pub static LARGE_WRITE_BUFFER: Switch = Switch::new("large_write_buffer");

/// The light of changed blocks is worked out on a thread of the level, in batches.
///
/// As in vanilla the light a tick reads can be a moment old. Off: every change is lit at once, in
/// the tick that makes it.
pub static LIGHT_THREAD: Switch = Switch::new("light_thread");

/// Cheaper AI for mobs in a crowd of their own kind. Not vanilla.
///
/// Every other kind of entity is still known in full, but of its own kind a mob remembers no
/// more than the 32 nearest. In a dense crowd, and while it attacks nobody and was not just
/// hurt, it goes on with what it does every tick but starts something new less often.
pub static CROWD_AI: Switch = Switch::new("crowd_ai");

/// Storage blocks of a loaded chunk stay saved data until something looks into them, and are
/// saved as they were when nothing did. Same items either way.
pub static LAZY_CONTAINERS: Switch = Switch::new("lazy_containers");

/// Use per-axis push bounds and check the final contact area of audited mobs.
pub static ISLAND_TIGHT_REACH: Switch = Switch::new("island_tight_reach");

/// Skip brain behaviours that cannot start or are not running.
pub static BRAIN_INDEX: Switch = Switch::new("brain_index");

/// Villagers standing together share one search for what is near them.
pub static SHARED_SENSORS: Switch = Switch::new("shared_sensors");

/// Precompute eligible villager sensor inputs without changing the serial commit order.
pub static PARALLEL_SENSORS: Switch = Switch::new("parallel_sensors");

/// Precompute crowd collision candidates; keep push effects in tick order.
pub static PARALLEL_CROWD_PUSH: Switch = Switch::new("parallel_crowd_push");

/// Skip redundant work when a living entity is supported and at rest.
pub static LIVING_REST_FAST_PATH: Switch = Switch::new("living_rest_fast_path");

/// Reuse unchanged state within the serial crowd-mob tick.
pub static COMPACT_MOB_TICK: Switch = Switch {
    name: "compact_mob_tick",
    on: AtomicBool::new(false),
};

/// Every switch, for the config and for tests that turn them all off or on.
pub static ALL: &[&Switch] = &[
    &VILLAGE_DISTANCE_CACHE,
    &PATH_TYPE_CACHE_POOL,
    &NAVIGATION_FAST_PATH,
    &SECONDARY_POI_SKIP,
    &SENSOR_SORT_KEYS,
    &ISLAND_REPORT_MEMO,
    &ISLAND_PLAN_LEAN,
    &ITEM_FLUID_RECHECK_SKIP,
    &TICK_FILTER_CHUNK_MEMO,
    &HOPPER_SLEEPING,
    &BLOCK_ENTITY_SLEEPING,
    &BLOCK_BOX_READS,
    &COLLISION_SCAN_BUFFERS,
    &ENTITY_BOX_QUERY,
    &UNPUSHABLE_SKIP,
    &PUSH_CHECK_REUSE,
    &CRAMMING_SHORT_COUNT,
    &CRAMMING_OWNED_EVENT,
    &DENSE_VILLAGER_PUSH,
    &CFB8_FAST,
    &FRAME_BUFFER_REUSE,
    &LARGE_WRITE_BUFFER,
    &LIGHT_THREAD,
    &CROWD_AI,
    &LAZY_CONTAINERS,
    &ISLAND_TIGHT_REACH,
    &BRAIN_INDEX,
    &SHARED_SENSORS,
    &PARALLEL_SENSORS,
    &PARALLEL_CROWD_PUSH,
    &LIVING_REST_FAST_PATH,
    &COMPACT_MOB_TICK,
];

/// Turns every optimisation on or off.
pub fn set_all(on: bool) {
    for switch in ALL {
        switch.set(on);
    }
}

/// Sets the switch called `name`; `false` when there is none.
pub fn set(name: &str, on: bool) -> bool {
    ALL.iter()
        .find(|switch| switch.name == name)
        .map(|switch| switch.set(on))
        .is_some()
}

/// Change stamps: counters that move forward on every change at their place.
///
/// Every change of a block, a container, an entity box or a loaded chunk at some place moves its
/// counter, so a sleeping block entity can tell with a few loads whether anything it looks at
/// changed since it fell asleep.
///
/// The tables are shared by all worlds and regions and map many places onto one counter (a block
/// position wraps every 128 blocks along x and z and every 64 along y). That only ever wakes a
/// sleeper for nothing, which costs it one ordinary tick; it can never keep one asleep through a
/// change, because every change moves the counter of its own place forward (a counter would have
/// to move by exactly 2^32 between two ticks of a sleeper to hide one). Nothing here caches world
/// data: a region's sleeping block entities keep their snapshots themselves, and a stamp is bumped
/// only after the change it announces is visible.
pub mod stamps {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    const BLOCK_SLOTS: usize = 1 << 20;
    const CHUNK_SLOTS: usize = 1 << 12;

    static BLOCKS: [AtomicU32; BLOCK_SLOTS] = [const { AtomicU32::new(0) }; BLOCK_SLOTS];
    static CHUNKS: [AtomicU32; CHUNK_SLOTS] = [const { AtomicU32::new(0) }; CHUNK_SLOTS];
    static EPOCH: AtomicU32 = AtomicU32::new(0);
    /// Set once a block entity may sleep ([`enable`]); before that, nothing is stamped at all, so
    /// with the sleeping switches off from the start the change paths cost one load each.
    static ENABLED: AtomicBool = AtomicBool::new(false);

    /// Neighbouring x share a cache line, so a sleeper's own block, the one above and the one it
    /// faces cost few cache misses.
    #[inline]
    const fn block_slot(x: i32, y: i32, z: i32) -> usize {
        ((x.cast_unsigned() & 127)
            | ((z.cast_unsigned() & 127) << 7)
            | ((y.cast_unsigned() & 63) << 14)) as usize
    }

    #[inline]
    const fn chunk_slot(x: i32, z: i32) -> usize {
        ((x.cast_unsigned() & 63) | ((z.cast_unsigned() & 63) << 6)) as usize
    }

    /// Something changed at the block `x`, `y`, `z`: its state, its block entity, the contents of
    /// its container or an entity box reaching into it.
    #[inline]
    pub fn bump_block(x: i32, y: i32, z: i32) {
        if enabled() {
            BLOCKS[block_slot(x, y, z)].fetch_add(1, Ordering::AcqRel);
        }
    }

    #[inline]
    #[must_use]
    pub fn block(x: i32, y: i32, z: i32) -> u32 {
        BLOCKS[block_slot(x, y, z)].load(Ordering::Acquire)
    }

    /// The chunk at `x`, `z` was loaded, replaced or unloaded.
    pub fn bump_chunk(x: i32, z: i32) {
        if enabled() {
            CHUNKS[chunk_slot(x, z)].fetch_add(1, Ordering::AcqRel);
        }
    }

    #[inline]
    #[must_use]
    pub fn chunk(x: i32, z: i32) -> u32 {
        CHUNKS[chunk_slot(x, z)].load(Ordering::Acquire)
    }

    /// Wakes every sleeper of every world (a change without a place, such as an entity box that
    /// is too big; a region merge or split wakes only its own world, `World::wake_sleepers`).
    pub fn bump_all() {
        EPOCH.fetch_add(1, Ordering::AcqRel);
    }

    #[inline]
    #[must_use]
    pub fn epoch() -> u32 {
        EPOCH.load(Ordering::Acquire)
    }

    /// Turns stamping on; returns whether it was on before.
    ///
    /// Called before a block entity takes a snapshot to sleep on: from then on every change is
    /// stamped. When stamping was off, the caller must not fall asleep in this tick: a change
    /// made while stamping turned on may have gone unstamped.
    #[must_use]
    pub fn enable() -> bool {
        ENABLED.load(Ordering::SeqCst) || {
            ENABLED.store(true, Ordering::SeqCst);
            false
        }
    }

    /// Whether changes are stamped, see [`enable`].
    #[inline]
    #[must_use]
    pub fn enabled() -> bool {
        ENABLED.load(Ordering::SeqCst)
    }

    /// Margin around an entity box: a box that only touches a block's face still counts as in it.
    const MARGIN: f64 = 1.0e-4;

    /// An entity box (`min`, `max`) now reaches the blocks it overlaps. Boxes of more than 64
    /// blocks (or not finite) wake every sleeper instead.
    #[expect(
        clippy::cast_possible_truncation,
        reason = "finite block coordinates; a saturated one only stamps other places too"
    )]
    pub fn bump_box(min: [f64; 3], max: [f64; 3]) {
        if !enabled() {
            return;
        }
        if min.iter().chain(&max).any(|v| !v.is_finite()) {
            bump_all();
            return;
        }
        let lo = min.map(|v| (v - MARGIN).floor() as i32);
        let hi = max.map(|v| (v + MARGIN).floor() as i32);
        let count = (0..3).fold(1i64, |n, axis| {
            n.saturating_mul(i64::from(hi[axis]) - i64::from(lo[axis]) + 1)
        });
        if !(1..=64).contains(&count) {
            bump_all();
            return;
        }
        for x in lo[0]..=hi[0] {
            for y in lo[1]..=hi[1] {
                for z in lo[2]..=hi[2] {
                    bump_block(x, y, z);
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_change_moves_the_stamp_of_its_block_and_no_neighbour_shares_it() {
            let _ = enable();
            let (x, y, z) = (1000, 70, -1000);
            let before = block(x, y, z);
            bump_block(x, y, z);
            assert_ne!(before, block(x, y, z));
            // The slots, not the shared counters: other tests bump in parallel, and a far block
            // may share a slot with one of theirs.
            for (dx, dy, dz) in [
                (1, 0, 0),
                (-1, 0, 0),
                (0, 1, 0),
                (0, -1, 0),
                (0, 0, 1),
                (0, 0, -1),
            ] {
                assert_ne!(block_slot(x, y, z), block_slot(x + dx, y + dy, z + dz));
            }
        }

        #[test]
        fn a_box_stamps_every_block_it_touches() {
            let _ = enable();
            let touched = [(-2000, 80, 3000), (-1999, 80, 3000), (-2000, 81, 3000)];
            let before = touched.map(|(x, y, z)| block(x, y, z));
            // Ends exactly on the faces of the next blocks in x and y.
            bump_box([-2000.5, 80.5, 3000.2], [-1999.0, 81.0, 3000.8]);
            let after = touched.map(|(x, y, z)| block(x, y, z));
            for (b, a) in before.iter().zip(&after) {
                assert_ne!(b, a);
            }
        }

        #[test]
        fn a_huge_box_wakes_everything() {
            let _ = enable();
            let before = epoch();
            bump_box([0.0; 3], [100.0, 100.0, 100.0]);
            assert_ne!(before, epoch());
        }
    }
}
