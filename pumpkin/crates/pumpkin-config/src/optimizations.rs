//! `[optimizations]`: the Lithium-style optimisations of the game logic and the Krypton-style
//! optimisations of the network code.

use serde::{Deserialize, Serialize};

/// Switches of the Lithium-style optimisations.
///
/// Switches marked non-vanilla can change gameplay; opt-in switches start disabled.
///
/// The switches are process-wide (`pumpkin_util::lith`) and are applied once, when the server
/// starts: a change needs a restart, and with several servers in one process the last one
/// started wins.
#[derive(Deserialize, Serialize, toml_spanner::Toml)]
#[serde(default)]
#[toml(ignore_unknown_fields, recoverable)]
#[expect(clippy::struct_excessive_bools, reason = "one switch per optimisation")]
pub struct OptimizationsConfig {
    /// Remember how far chunk sections are from a village (POI storage).
    #[toml(default = Self::default().village_distance_cache)]
    pub village_distance_cache: bool,
    /// Reuse the path type caches of finished pathfinding searches.
    #[toml(default = Self::default().path_type_cache_pool)]
    pub path_type_cache_pool: bool,
    /// Let a block change reach a mob's free navigator without the update queue.
    #[toml(default = Self::default().navigation_fast_path)]
    pub navigation_fast_path: bool,
    /// Skip the secondary job site scan of villager professions that have none.
    #[toml(default = Self::default().secondary_poi_skip)]
    pub secondary_poi_skip: bool,
    /// Compute each distance once when brain sensors sort entities.
    #[toml(default = Self::default().sensor_sort_keys)]
    pub sensor_sort_keys: bool,
    /// Remember contact blocks and game event listeners for one entity island planning pass.
    #[toml(default = Self::default().island_report_memo)]
    pub island_report_memo: bool,
    /// Skip unneeded bookkeeping in entity island planning and reuse its buffers.
    #[toml(default = Self::default().island_plan_lean)]
    pub island_plan_lean: bool,
    /// Skip an item's second fluid scan when it did not move and found no fluid.
    #[toml(default = Self::default().item_fluid_recheck_skip)]
    pub item_fluid_recheck_skip: bool,
    /// Check each chunk once when the entity tick picks the entities in active chunks.
    #[toml(default = Self::default().tick_filter_chunk_memo)]
    pub tick_filter_chunk_memo: bool,
    /// Let a hopper whose tick changed nothing skip its ticks until something it looks at
    /// changes (Lithium's hopper sleeping; plugins listening to hopper events keep them awake).
    #[toml(default = Self::default().hopper_sleeping)]
    pub hopper_sleeping: bool,
    /// Let an idle furnace, blast furnace or smoker skip its ticks until it changes (Lithium's
    /// block entity sleeping).
    #[toml(default = Self::default().block_entity_sleeping)]
    pub block_entity_sleeping: bool,
    /// Read the blocks of a movement or collision scan once per chunk.
    #[toml(default = Self::default().block_box_reads)]
    pub block_box_reads: bool,
    /// Reuse per-thread buffers in movement collision scans.
    #[toml(default = Self::default().collision_scan_buffers)]
    pub collision_scan_buffers: bool,
    /// Test exact bounds first in entity box queries.
    #[toml(default = Self::default().entity_box_query)]
    pub entity_box_query: bool,
    /// Skip entities that can never be pushed in the pushing and cramming check.
    #[toml(default = Self::default().unpushable_skip)]
    pub unpushable_skip: bool,
    /// Look up climbing state and teams once per pushing pass.
    #[toml(default = Self::default().push_check_reuse)]
    pub push_check_reuse: bool,
    /// Stop counting non-passengers as soon as cramming has enough of them.
    #[toml(default = Self::default().cramming_short_count)]
    pub cramming_short_count: bool,
    /// Dispatch the owned base cramming event with the same synchronous handler contract.
    #[toml(default = Self::default().cramming_owned_event)]
    pub cramming_owned_event: bool,
    /// Sample ordinary villager pushes in a dense crowd. Not vanilla.
    #[toml(default = Self::default().dense_villager_push)]
    pub dense_villager_push: bool,
    /// Faster AES/CFB8 encryption and decryption of the connection (Krypton-style).
    #[toml(default = Self::default().cfb8_fast)]
    pub cfb8_fast: bool,
    /// Reuse the frame buffer of the connection writer between batches (Krypton-style).
    #[toml(default = Self::default().frame_buffer_reuse)]
    pub frame_buffer_reuse: bool,
    /// A 64 KiB socket write buffer per logged-in connection instead of 8 KiB (Krypton-style).
    /// Read when a connection finishes login: a change applies to later logins only.
    #[toml(default = Self::default().large_write_buffer)]
    pub large_write_buffer: bool,
    /// Work out the light of changed blocks on a thread of the world, in batches, not in the tick.
    #[toml(default = Self::default().light_thread)]
    pub light_thread: bool,
    /// Cheaper AI for mobs in a crowd of their own kind. Not vanilla.
    #[toml(default = Self::default().crowd_ai)]
    pub crowd_ai: bool,
    /// Storage blocks keep their saved data until something looks into them.
    #[toml(default = Self::default().lazy_containers)]
    pub lazy_containers: bool,
    /// Use per-axis push bounds and check the final contact area of audited mobs.
    #[toml(default = Self::default().island_tight_reach)]
    pub island_tight_reach: bool,
    /// Skip brain behaviours that cannot start or are not running.
    #[toml(default = Self::default().brain_index)]
    pub brain_index: bool,
    /// Villagers standing together share one search for what is near them.
    #[toml(default = Self::default().shared_sensors)]
    pub shared_sensors: bool,
    /// Precompute eligible villager sensor inputs without changing the serial commit order.
    #[toml(default = Self::default().parallel_sensors)]
    pub parallel_sensors: bool,
    /// Precompute crowd collision candidates; keep push effects in tick order.
    #[toml(default = Self::default().parallel_crowd_push)]
    pub parallel_crowd_push: bool,
    /// Skip redundant work when a living entity is supported and at rest.
    #[toml(default = Self::default().living_rest_fast_path)]
    pub living_rest_fast_path: bool,
    /// Avoid repeated lookups within an eligible mob turn.
    #[toml(default = Self::default().compact_mob_tick)]
    pub compact_mob_tick: bool,
}

impl Default for OptimizationsConfig {
    fn default() -> Self {
        Self {
            village_distance_cache: true,
            path_type_cache_pool: true,
            navigation_fast_path: true,
            secondary_poi_skip: true,
            sensor_sort_keys: true,
            island_report_memo: true,
            island_plan_lean: true,
            item_fluid_recheck_skip: true,
            tick_filter_chunk_memo: true,
            hopper_sleeping: true,
            block_entity_sleeping: true,
            block_box_reads: true,
            collision_scan_buffers: true,
            entity_box_query: true,
            unpushable_skip: true,
            push_check_reuse: true,
            cramming_short_count: true,
            cramming_owned_event: true,
            dense_villager_push: false,
            cfb8_fast: true,
            frame_buffer_reuse: true,
            large_write_buffer: true,
            light_thread: true,
            crowd_ai: true,
            lazy_containers: true,
            island_tight_reach: true,
            brain_index: true,
            shared_sensors: true,
            parallel_sensors: true,
            parallel_crowd_push: true,
            living_rest_fast_path: true,
            compact_mob_tick: false,
        }
    }
}

impl OptimizationsConfig {
    /// Each switch by its name in `pumpkin_util::lith`, with its setting.
    #[must_use]
    pub const fn switches(&self) -> [(&'static str, bool); 32] {
        [
            ("village_distance_cache", self.village_distance_cache),
            ("path_type_cache_pool", self.path_type_cache_pool),
            ("navigation_fast_path", self.navigation_fast_path),
            ("secondary_poi_skip", self.secondary_poi_skip),
            ("sensor_sort_keys", self.sensor_sort_keys),
            ("island_report_memo", self.island_report_memo),
            ("island_plan_lean", self.island_plan_lean),
            ("item_fluid_recheck_skip", self.item_fluid_recheck_skip),
            ("tick_filter_chunk_memo", self.tick_filter_chunk_memo),
            ("hopper_sleeping", self.hopper_sleeping),
            ("block_entity_sleeping", self.block_entity_sleeping),
            ("block_box_reads", self.block_box_reads),
            ("collision_scan_buffers", self.collision_scan_buffers),
            ("entity_box_query", self.entity_box_query),
            ("unpushable_skip", self.unpushable_skip),
            ("push_check_reuse", self.push_check_reuse),
            ("cramming_short_count", self.cramming_short_count),
            ("cramming_owned_event", self.cramming_owned_event),
            ("dense_villager_push", self.dense_villager_push),
            ("cfb8_fast", self.cfb8_fast),
            ("frame_buffer_reuse", self.frame_buffer_reuse),
            ("large_write_buffer", self.large_write_buffer),
            ("light_thread", self.light_thread),
            ("crowd_ai", self.crowd_ai),
            ("lazy_containers", self.lazy_containers),
            ("island_tight_reach", self.island_tight_reach),
            ("brain_index", self.brain_index),
            ("shared_sensors", self.shared_sensors),
            ("parallel_sensors", self.parallel_sensors),
            ("parallel_crowd_push", self.parallel_crowd_push),
            ("living_rest_fast_path", self.living_rest_fast_path),
            ("compact_mob_tick", self.compact_mob_tick),
        ]
    }
}
