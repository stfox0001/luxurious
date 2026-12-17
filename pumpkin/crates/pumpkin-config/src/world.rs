use serde::{Deserialize, Deserializer, Serialize};

use crate::{chunk::ChunkConfig, lighting::LightingEngineConfig};

/// Configuration for world and level-specific settings.
///
/// Currently, it includes chunk-related options; more settings may be added later.
#[derive(Deserialize, Serialize, Clone, toml_spanner::Toml)]
#[toml(ignore_unknown_fields, recoverable)]
pub struct LevelConfig {
    /// Configuration for chunk behaviour and management.
    #[toml(default = Self::default().chunk)]
    pub chunk: ChunkConfig,
    /// Configuration for lighting engine propagation mode.
    #[serde(default)]
    #[toml(default = Self::default().lighting)]
    pub lighting: LightingEngineConfig,
    /// Number of ticks between autosave checks. If 0, autosave is disabled.
    #[serde(default = "default_autosave_ticks")]
    #[toml(default = Self::default().autosave_ticks)]
    pub autosave_ticks: u64,
    /// Start although the world or some of its chunks are from an older Minecraft version. Such
    /// chunks stay untouched on disk and temporary terrain is shown in their place.
    #[serde(default)]
    #[toml(default = Self::default().allow_outdated_chunks)]
    pub allow_outdated_chunks: bool,
    /// Margins for ticking entities in parallel islands.
    #[serde(default)]
    #[toml(default = Self::default().entity_islands)]
    pub entity_islands: EntityIslandsConfig,
    /// Independent region tick loops (`[world.regions]`). `mode = "regions"` is the default;
    /// `mode = "global"` is the one-tick-per-world mode and must be set in the config file.
    #[serde(default)]
    #[toml(default = Self::default().regions)]
    pub regions: RegionsConfig,
    // TODO: More options
}

/// Which tick the worlds run.
#[derive(
    Deserialize, Serialize, Clone, Copy, PartialEq, Eq, Debug, Default, toml_spanner::Toml,
)]
#[serde(rename_all = "lowercase")]
#[toml(rename_all = "lowercase")]
pub enum RegionMode {
    /// One tick per world, as before the region work. Only runs when the config file says
    /// `mode = "global"`.
    Global,
    /// The map is cut into regions, each with its own tick loop (the default).
    #[default]
    Regions,
}

/// How much of the machine one region's parallel phases may use (`[world.regions]
/// inner_parallelism`).
#[derive(
    Deserialize, Serialize, Clone, Copy, PartialEq, Eq, Debug, Default, toml_spanner::Toml,
)]
#[serde(rename_all = "lowercase")]
#[toml(rename_all = "lowercase")]
pub enum InnerParallelism {
    /// The cores divided by the regions that tick at the same moment (the default): one busy
    /// region gets the whole machine.
    #[default]
    Budget,
    /// Every region may use every core.
    Full,
    /// Each region ticks on one thread.
    Serial,
}

/// Which tick loop's numbers Paper's `getTPS()` and the plugin `get-tps` report in `regions` mode
/// (`[world.regions] plugin_tps_source`, FINAL §3.13). `global` mode always reports the server
/// tick, as before.
#[derive(
    Deserialize, Serialize, Clone, Copy, PartialEq, Eq, Debug, Default, toml_spanner::Toml,
)]
#[serde(rename_all = "snake_case")]
#[toml(rename_all = "snake_case")]
pub enum PluginTpsSource {
    /// The lowest TPS of the server tick and of every region with players (the default): a
    /// plugin that reacts to lag sees the worst place a player is in.
    #[default]
    MinWithPlayers,
    /// The server tick only (world time, weather, the Bukkit scheduler).
    Global,
    /// Folia style: the region the calling code runs in (an event of that region, a command of
    /// a player in it); the server tick outside region code.
    Region,
}

/// How a broken ownership or protocol rule of the region runtime is reported.
#[derive(
    Deserialize, Serialize, Clone, Copy, PartialEq, Eq, Debug, Default, toml_spanner::Toml,
)]
#[serde(rename_all = "lowercase")]
#[toml(rename_all = "lowercase")]
pub enum OwnershipChecksConfig {
    /// What the build does when nothing is set (the default): `panic` in debug builds, `off`
    /// in release builds.
    #[default]
    Build,
    /// No checks.
    Off,
    /// Log every broken rule.
    Log,
    /// Stop the server at the first broken rule (debugging).
    Panic,
}

/// `[world.regions]`: independent region tick loops. Only read when `mode = "regions"`.
///
/// A section is `2^section_shift` × `2^section_shift` chunks. Regions closer than
/// `merge_link_sections` sections merge, and only components `split_link_sections` apart split.
#[derive(Deserialize, Serialize, Clone, Copy, PartialEq, Eq, Debug, toml_spanner::Toml)]
#[serde(default)]
#[toml(ignore_unknown_fields, recoverable)]
pub struct RegionsConfig {
    /// `"regions"` (the default) or `"global"` (one tick per world, set it here to turn the
    /// regions off).
    #[toml(default = Self::default().mode)]
    pub mode: RegionMode,
    /// While the whole server has exactly one region, tick it in lockstep with the server tick
    /// (the default; it costs what the `global` tick costs). `false`: the region runs on its
    /// own loop as soon as it exists.
    #[toml(default = Self::default().single_region_lockstep)]
    pub single_region_lockstep: bool,
    /// Always tick every region in lockstep with the server tick (debugging, comparison): the
    /// regions tick one after another inside the server tick instead of on their own loops.
    #[toml(default = Self::default().force_lockstep)]
    pub force_lockstep: bool,
    /// Section size: `2^section_shift` chunks (default 3: 8×8 chunks; at most 6).
    #[toml(default = Self::default().section_shift)]
    pub section_shift: u32,
    /// Regions whose sections come this close merge (default 2).
    #[toml(default = Self::default().merge_link_sections)]
    pub merge_link_sections: u32,
    /// A region splits only into parts this many sections apart (default 4).
    #[toml(default = Self::default().split_link_sections)]
    pub split_link_sections: u32,
    /// Two regions are never ticked apart while closer than this many chunks (default 3).
    #[toml(default = Self::default().hard_gap_chunks)]
    pub hard_gap_chunks: u32,
    /// Ownership and protocol checks: `"build"` (the default: `panic` in debug builds, `off` in
    /// release builds), `"off"`, `"log"` or `"panic"`.
    #[toml(default = Self::default().debug_ownership_checks)]
    pub debug_ownership_checks: OwnershipChecksConfig,
    /// A plugin chain that waits this long for a region is reported (milliseconds).
    #[toml(default = Self::default().lend_watchdog_ms)]
    pub lend_watchdog_ms: u64,
    /// Region driver threads; 0 (the default) means half the cores, at least 2 and at most 16.
    #[toml(default = Self::default().driver_threads)]
    pub driver_threads: u32,
    /// Extra drivers started while regions wait for plugins (the main token) or for a plugin
    /// that uses them, so the other regions keep ticking (default 64). An extra driver ends
    /// after 10 s without work.
    #[toml(default = Self::default().max_compensation_drivers)]
    pub max_compensation_drivers: u32,
    /// `"budget"` (the default), `"full"` or `"serial"`: see [`InnerParallelism`].
    #[toml(default = Self::default().inner_parallelism)]
    pub inner_parallelism: InnerParallelism,
    /// Long neighbour-update cascades and explosions may pause in the middle for a plugin or
    /// command that waits for their region (default true; `false` is exact but a lag machine
    /// then delays every plugin that touches its region).
    #[toml(default = Self::default().mid_element_safe_points)]
    pub mid_element_safe_points: bool,
    /// How long a stop waits for the region loops to finish their tick (milliseconds). If a
    /// region is still inside its tick then (a hung plugin, a lag machine), the stop saves
    /// nothing and disables no plugin, as vanilla's watchdog does: the last autosave stands.
    #[toml(default = Self::default().shutdown_join_timeout_ms)]
    pub shutdown_join_timeout_ms: u64,
    /// Which loop's TPS plugins see (`getTPS()`, `get-tps`): `"min_with_players"` (the
    /// default), `"global"` or `"region"` (Folia style). See [`PluginTpsSource`].
    #[toml(default = Self::default().plugin_tps_source)]
    pub plugin_tps_source: PluginTpsSource,
}

impl Default for RegionsConfig {
    fn default() -> Self {
        Self {
            mode: RegionMode::Regions,
            single_region_lockstep: true,
            force_lockstep: false,
            section_shift: 3,
            merge_link_sections: 2,
            split_link_sections: 4,
            hard_gap_chunks: 3,
            debug_ownership_checks: OwnershipChecksConfig::Build,
            lend_watchdog_ms: 2000,
            driver_threads: 0,
            max_compensation_drivers: 64,
            inner_parallelism: InnerParallelism::Budget,
            mid_element_safe_points: true,
            shutdown_join_timeout_ms: 30_000,
            plugin_tps_source: PluginTpsSource::MinWithPlayers,
        }
    }
}

impl RegionsConfig {
    /// FINAL §3.1 startup validation: the gap at merge detection,
    /// `(merge_link_sections - 1) << section_shift` chunks, must be at least `hard_gap_chunks`.
    pub fn validate(&self) -> Result<(), String> {
        if self.section_shift > 6 {
            return Err(format!("section_shift {} is above 6", self.section_shift));
        }
        if self.merge_link_sections == 0 || self.merge_link_sections > 16 {
            return Err(format!(
                "merge_link_sections {} must be in 1..=16",
                self.merge_link_sections
            ));
        }
        let detection = (self.merge_link_sections - 1) << self.section_shift;
        if detection < self.hard_gap_chunks {
            return Err(format!(
                "(merge_link_sections - 1) << section_shift = {detection} chunks is below \
                 hard_gap_chunks = {}",
                self.hard_gap_chunks
            ));
        }
        Ok(())
    }
}

/// Safety margins for ticking entities in parallel islands. Lower values tick more entities in
/// parallel but can let interactions run out of tick order.
#[derive(Deserialize, Serialize, Clone, Copy, toml_spanner::Toml)]
#[serde(default)]
#[toml(ignore_unknown_fields, recoverable)]
pub struct EntityIslandsConfig {
    /// Blocks an entity whose tick is not audited can reach beyond its follow range.
    #[serde(deserialize_with = "EntityIslandsConfig::deserialize_unaudited_reach")]
    #[toml(default = Self::default().unaudited_reach, with = unaudited_reach)]
    pub unaudited_reach: f64,
    /// Blocks a hit from such an entity can throw an audited one in a tick. Raise it for TNT
    /// cannons.
    #[serde(deserialize_with = "EntityIslandsConfig::deserialize_knockback_reach")]
    #[toml(default = Self::default().knockback_reach, with = knockback_reach)]
    pub knockback_reach: f64,
}

impl EntityIslandsConfig {
    fn deserialize_unaudited_reach<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<f64, D::Error> {
        deserialize_margin(deserializer, Self::default().unaudited_reach)
    }

    fn deserialize_knockback_reach<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<f64, D::Error> {
        deserialize_margin(deserializer, Self::default().knockback_reach)
    }
}

fn deserialize_margin<'de, D: Deserializer<'de>>(
    deserializer: D,
    fallback: f64,
) -> Result<f64, D::Error> {
    let value = f64::deserialize(deserializer)?;
    Ok(if value.is_finite() {
        value.max(0.0)
    } else {
        fallback
    })
}

impl Default for EntityIslandsConfig {
    fn default() -> Self {
        Self {
            unaudited_reach: 16.0,
            knockback_reach: 4.0,
        }
    }
}

const fn default_autosave_ticks() -> u64 {
    6000 // Default to 5 minutes at 20 TPS
}

impl Default for LevelConfig {
    fn default() -> Self {
        Self {
            chunk: ChunkConfig::default(),
            lighting: LightingEngineConfig::default(),
            autosave_ticks: default_autosave_ticks(),
            allow_outdated_chunks: false,
            entity_islands: EntityIslandsConfig::default(),
            regions: RegionsConfig::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_config_is_regions_and_global_needs_the_file() {
        // An empty `[world.regions]` and an empty `[world]` both give regions.
        let empty: RegionsConfig = toml::from_str("").unwrap();
        assert_eq!(empty.mode, RegionMode::Regions);
        // A whole world config without a `[regions]` table gets regions too.
        let generated = toml::to_string(&LevelConfig::default()).unwrap();
        let at = generated.find("[regions]").unwrap();
        let no_table: LevelConfig = toml::from_str(&generated[..at]).unwrap();
        assert_eq!(no_table.regions.mode, RegionMode::Regions);
        assert!(generated[at..].contains("mode = \"regions\""));
        // Global runs only when the file says so.
        let global: RegionsConfig = toml::from_str("mode = \"global\"\n").unwrap();
        assert_eq!(global.mode, RegionMode::Global);
        let edited = format!(
            "{}{}",
            &generated[..at],
            generated[at..].replacen("mode = \"regions\"", "mode = \"global\"", 1)
        );
        let world: LevelConfig = toml::from_str(&edited).unwrap();
        assert_eq!(world.regions.mode, RegionMode::Global);
        assert_eq!(RegionMode::default(), RegionMode::Regions);
    }

    #[test]
    fn region_config_defaults_to_regions_and_reads_its_section() {
        let config = LevelConfig::default();
        assert_eq!(config.regions.mode, RegionMode::Regions);
        assert!(config.regions.validate().is_ok());
        // The body of `[world.regions]`: missing keys take their defaults.
        let source = "mode = \"regions\"
section_shift = 4
debug_ownership_checks = \"log\"
";
        let reloaded: RegionsConfig = toml::from_str(source).unwrap();
        assert_eq!(reloaded.mode, RegionMode::Regions);
        assert_eq!(reloaded.section_shift, 4);
        assert_eq!(reloaded.merge_link_sections, 2);
        assert_eq!(reloaded.debug_ownership_checks, OwnershipChecksConfig::Log);
        assert_eq!(reloaded.driver_threads, 0);
        assert_eq!(reloaded.inner_parallelism, InnerParallelism::Budget);
        assert!(reloaded.mid_element_safe_points);
        assert_eq!(reloaded.plugin_tps_source, PluginTpsSource::MinWithPlayers);
        let loops: RegionsConfig = toml::from_str(
            "driver_threads = 3
inner_parallelism = \"serial\"
mid_element_safe_points = false
plugin_tps_source = \"region\"
",
        )
        .unwrap();
        assert_eq!(loops.driver_threads, 3);
        assert_eq!(loops.inner_parallelism, InnerParallelism::Serial);
        assert!(!loops.mid_element_safe_points);
        assert_eq!(loops.plugin_tps_source, PluginTpsSource::Region);
        let generated = toml::to_string(&LevelConfig::default()).unwrap();
        assert!(generated.contains("[regions]"));
        let round: LevelConfig = toml::from_str(&generated).unwrap();
        assert_eq!(round.regions, RegionsConfig::default());
        // A config written before S7 has no `[regions]` table and gets the default (regions).
        let old = generated[..generated.find("[regions]").unwrap()].to_string();
        let old: LevelConfig = toml::from_str(&old).unwrap();
        assert_eq!(old.regions, RegionsConfig::default());
        let too_close = RegionsConfig {
            merge_link_sections: 1,
            ..RegionsConfig::default()
        };
        assert!(too_close.validate().is_err());
    }

    #[test]
    fn default_level_config_enables_autosave() {
        assert_eq!(LevelConfig::default().autosave_ticks, 6000);
    }

    #[test]
    fn generated_config_round_trip_keeps_autosave_enabled() {
        let generated = toml::to_string(&LevelConfig::default()).unwrap();
        let reloaded: LevelConfig = toml::from_str(&generated).unwrap();
        assert_eq!(reloaded.autosave_ticks, 6000);
    }

    #[test]
    fn an_explicit_zero_still_disables_autosave() {
        let disabled = LevelConfig {
            autosave_ticks: 0,
            ..LevelConfig::default()
        };
        let generated = toml::to_string(&disabled).unwrap();
        let reloaded: LevelConfig = toml::from_str(&generated).unwrap();
        assert_eq!(reloaded.autosave_ticks, 0);
    }
}

mod unaudited_reach {
    pub fn from_toml<'de>(
        ctx: &mut toml_spanner::Context<'de>,
        item: &toml_spanner::Item<'de>,
    ) -> Result<f64, toml_spanner::Failed> {
        super::toml_margin(
            ctx,
            item,
            super::EntityIslandsConfig::default().unaudited_reach,
        )
    }
}

mod knockback_reach {
    pub fn from_toml<'de>(
        ctx: &mut toml_spanner::Context<'de>,
        item: &toml_spanner::Item<'de>,
    ) -> Result<f64, toml_spanner::Failed> {
        super::toml_margin(
            ctx,
            item,
            super::EntityIslandsConfig::default().knockback_reach,
        )
    }
}

fn toml_margin<'de>(
    ctx: &mut toml_spanner::Context<'de>,
    item: &toml_spanner::Item<'de>,
    fallback: f64,
) -> Result<f64, toml_spanner::Failed> {
    let value = <f64 as toml_spanner::FromToml>::from_toml(ctx, item)?;
    Ok(if value.is_finite() {
        value.max(0.0)
    } else {
        fallback
    })
}
