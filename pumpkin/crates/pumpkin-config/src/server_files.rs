//! Loading configuration from `server.properties` and `luxurious.yml`, with automatic
//! migration from legacy `luxurious.toml`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use tracing::{debug, error, info, warn};

use crate::{LoadConfiguration as _, PumpkinConfig, load_toml_source, parse_configuration};

const PROPERTIES_FILE: &str = "server.properties";
const YML_FILE: &str = "luxurious.yml";
const LEGACY_TOML_FILE: &str = "luxurious.toml";
const MIGRATED_TOML_FILE: &str = "luxurious.toml.old";

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Vanilla 26.3 `server.properties` keys that have no counterpart in Luxurious.
///
/// Each entry is `(key, vanilla_default, reason)`.
pub const NOT_SUPPORTED: &[(&str, &str, &str)] = &[
    ("broadcast-rcon-to-ops", "true", "RCON is not implemented"),
    (
        "debug",
        "false",
        "use logging.level under advanced: in luxurious.yml instead",
    ),
    (
        "enable-code-of-conduct",
        "false",
        "code of conduct screen is not supported",
    ),
    (
        "enable-command-block",
        "false",
        "command block toggle is not configurable in server.properties",
    ),
    (
        "enable-jmx-monitoring",
        "false",
        "JMX monitoring is JVM-specific",
    ),
    ("enable-rcon", "false", "RCON is not implemented"),
    (
        "enable-status",
        "true",
        "disabling server list status responses is not supported",
    ),
    (
        "entity-broadcast-range-percentage",
        "100",
        "entity tracking range percentage is not configurable",
    ),
    (
        "function-permission-level",
        "2",
        "datapack function permission level is not configurable",
    ),
    (
        "generate-structures",
        "true",
        "structure generation toggle is not configurable",
    ),
    (
        "generator-settings",
        "{}",
        "custom world generator settings are not supported",
    ),
    (
        "hide-online-players",
        "false",
        "hiding online players in status pings is not supported",
    ),
    (
        "level-type",
        "minecraft:normal",
        "world generator type selection is not configurable",
    ),
    (
        "management-server-tls-enabled",
        "true",
        "TLS for the management server is not supported",
    ),
    (
        "management-server-tls-keystore",
        "",
        "TLS for the management server is not supported",
    ),
    (
        "management-server-tls-keystore-password",
        "",
        "TLS for the management server is not supported",
    ),
    (
        "max-tick-time",
        "60000",
        "vanilla single-thread tick watchdog is not used",
    ),
    (
        "max-world-size",
        "29999984",
        "world border maximum size is not configurable",
    ),
    (
        "pause-when-empty-seconds",
        "60",
        "pausing the server when empty is not supported",
    ),
    (
        "player-idle-timeout",
        "0",
        "idle player kick timeout is not supported",
    ),
    (
        "rate-limit",
        "0",
        "use limits.packets-per-second in luxurious.yml instead",
    ),
    ("rcon.password", "", "RCON is not implemented"),
    ("rcon.port", "25575", "RCON is not implemented"),
    (
        "region-file-compression",
        "deflate",
        "configure world.chunk.compression under advanced: in luxurious.yml instead",
    ),
    (
        "resource-pack-id",
        "",
        "custom resource pack UUID is not supported",
    ),
    (
        "spawn-monsters",
        "true",
        "monster spawning toggle is not configurable in server.properties",
    ),
    (
        "sync-chunk-writes",
        "true",
        "synchronous chunk write toggle is not configurable",
    ),
    (
        "text-filtering-config",
        "",
        "external text filtering service is not supported",
    ),
    (
        "text-filtering-version",
        "0",
        "external text filtering service is not supported",
    ),
    (
        "use-native-transport",
        "true",
        "Netty native transport is JVM-specific",
    ),
];

/// Supported vanilla 26.3 `server.properties` keys and their vanilla defaults.
const SUPPORTED_PROPERTIES: &[(&str, &str)] = &[
    ("accepts-transfers", "false"),
    ("allow-flight", "false"),
    ("allow-nether", "true"),
    ("broadcast-console-to-ops", "true"),
    ("bug-report-link", ""),
    ("difficulty", "easy"),
    ("enable-query", "false"),
    ("enforce-secure-profile", "true"),
    ("enforce-whitelist", "false"),
    ("force-gamemode", "false"),
    ("gamemode", "survival"),
    ("hardcore", "false"),
    ("initial-disabled-packs", ""),
    ("initial-enabled-packs", "vanilla"),
    ("level-name", "world"),
    ("level-seed", ""),
    ("log-ips", "true"),
    ("management-server-allowed-origins", ""),
    ("management-server-enabled", "false"),
    ("management-server-host", "localhost"),
    ("management-server-port", "0"),
    ("management-server-secret", ""),
    ("max-chained-neighbor-updates", "1000000"),
    ("max-players", "20"),
    ("motd", "A Minecraft Server"),
    ("network-compression-threshold", "256"),
    ("online-mode", "true"),
    ("op-permission-level", "4"),
    ("prevent-proxy-connections", "false"),
    ("pvp", "true"),
    ("query.port", "25565"),
    ("require-resource-pack", "false"),
    ("resource-pack", ""),
    ("resource-pack-prompt", ""),
    ("resource-pack-sha1", ""),
    ("server-ip", ""),
    ("server-port", "25565"),
    ("simulation-distance", "10"),
    ("spawn-protection", "16"),
    ("status-heartbeat-interval", "0"),
    ("view-distance", "10"),
    ("white-list", "false"),
];

/// Additional valid `advanced:` paths that are omitted from `PumpkinConfig::default()`'s
/// serialized TOML (for example `Option<T>` fields that default to `None` or skipped defaults).
const EXTRA_KNOWN_ADVANCED_PATHS: &[&str] = &[
    "tps",
    "favicon_path",
    "networking.lan_broadcast.motd",
    "networking.lan_broadcast.port",
    "networking.java.authentication.url",
    "networking.java.authentication.profile_by_name_url",
    "networking.java.authentication.profile_by_uuid_url",
    "networking.java.authentication.prevent_proxy_connection_auth_url",
    "networking.java.authentication.services_url",
    "networking.bedrock.authentication.url",
    "chat.anti_spam.chat_spam_threshold_seconds",
    "chat.anti_spam.command_spam_threshold_seconds",
    "plugins.max_memory_mb",
    "world.chunk.compression.algorithm",
    "world.chunk.compression.level",
];

/// Dynamic map prefixes that are valid under `advanced:`.
const KNOWN_DYNAMIC_PREFIXES: &[&str] = &[
    "commands.overrides.",
    "plugins.overrides.",
    "server_links.custom.",
];

/// Loads Luxurious server configuration from `server.properties` and `luxurious.yml` in `dir`.
///
/// - If neither `server.properties` nor `luxurious.yml` exists and `luxurious.toml` does,
///   migrates `luxurious.toml` into both new files, verifies the resulting [`PumpkinConfig`]
///   is identical, and renames `luxurious.toml` to `luxurious.toml.old`.
/// - If both new files (or either) and `luxurious.toml` exist, logs a warning and uses the
///   new files.
/// - Creates any missing new file with defaults, and appends missing keys to existing files
///   without altering existing lines, comments, unknown keys, or line endings.
#[must_use]
pub fn load(dir: &Path) -> PumpkinConfig {
    if !dir.exists() {
        debug!("creating new Luxurious config folder at {}", dir.display());
        if let Err(err) = fs::create_dir_all(dir) {
            warn!("could not create config directory {}: {err}", dir.display());
        }
    }

    let props_path = dir.join(PROPERTIES_FILE);
    let yml_path = dir.join(YML_FILE);
    let legacy_toml_path = dir.join(LEGACY_TOML_FILE);

    let props_exists = props_path.exists();
    let yml_exists = yml_path.exists();
    let legacy_exists = legacy_toml_path.exists();

    if !props_exists && !yml_exists && legacy_exists {
        return migrate_from_toml(dir, &legacy_toml_path, &props_path, &yml_path);
    }

    if (props_exists || yml_exists) && legacy_exists {
        warn!(
            "Both {LEGACY_TOML_FILE} and {PROPERTIES_FILE}/{YML_FILE} exist in {}; using {PROPERTIES_FILE} and {YML_FILE} and ignoring {LEGACY_TOML_FILE}",
            dir.display()
        );
    }

    load_new_files(&props_path, &yml_path, true)
}

fn load_new_files(props_path: &Path, yml_path: &Path, update_files: bool) -> PumpkinConfig {
    let props_map = load_or_create_properties(props_path, update_files);
    let yml_doc = load_or_create_yml(yml_path, update_files);
    build_config_from_docs(&props_map, &yml_doc, props_path)
}

fn load_or_create_properties(props_path: &Path, update_file: bool) -> BTreeMap<String, String> {
    let all_defaults = all_vanilla_property_defaults();

    if props_path.exists() {
        match fs::read_to_string(props_path) {
            Ok(content) => {
                let parsed = parse_properties(&content);
                if update_file
                    && let Some(updated) =
                        append_missing_properties(&content, &parsed, &all_defaults)
                    && let Err(err) = write_atomic(props_path, &updated)
                {
                    warn!(
                        "Could not append missing keys to {}: {err}",
                        props_path.display()
                    );
                }
                parsed
            }
            Err(err) => {
                warn!(
                    "Could not read {}: {err}; using defaults without modifying the file",
                    props_path.display()
                );
                BTreeMap::new()
            }
        }
    } else {
        if update_file {
            let fresh = render_properties_file(&all_defaults);
            if let Err(err) = write_atomic(props_path, &fresh) {
                warn!("Could not write {}: {err}", props_path.display());
            }
        }
        all_defaults
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect()
    }
}

fn load_or_create_yml(yml_path: &Path, update_file: bool) -> YmlDocument {
    if yml_path.exists() {
        match fs::read_to_string(yml_path) {
            Ok(content) => {
                let doc = parse_yml(&content);
                if update_file
                    && let Some(updated) = append_missing_yml_options(&content, &doc)
                    && let Err(err) = write_atomic(yml_path, &updated)
                {
                    warn!(
                        "Could not append missing options to {}: {err}",
                        yml_path.display()
                    );
                }
                doc
            }
            Err(err) => {
                warn!(
                    "Could not read {}: {err}; using defaults without modifying the file",
                    yml_path.display()
                );
                YmlDocument::default()
            }
        }
    } else {
        let default_values = default_yml_values();
        if update_file {
            let fresh = render_yml_file(&default_values, &BTreeMap::new());
            if let Err(err) = write_atomic(yml_path, &fresh) {
                warn!("Could not write {}: {err}", yml_path.display());
            }
        }
        YmlDocument::from_defaults(&default_values)
    }
}

fn build_config_from_docs(
    props: &BTreeMap<String, String>,
    yml: &YmlDocument,
    source_path: &Path,
) -> PumpkinConfig {
    let default_toml = toml::Value::try_from(PumpkinConfig::default()).ok();
    let table = build_toml_table(props, yml, default_toml.as_ref());
    let toml_text = match toml::to_string(&table) {
        Ok(text) => text,
        Err(err) => {
            error!("Could not serialize Luxurious configuration table to TOML: {err}");
            return PumpkinConfig::default();
        }
    };

    let (config, _changed, diagnostics) =
        load_toml_source::<PumpkinConfig>(&toml_text, source_path);
    for diagnostic in &diagnostics {
        warn!("{diagnostic}");
    }
    config
}

// ---------------------------------------------------------------------------
// Migration from luxurious.toml
// ---------------------------------------------------------------------------

fn migrate_from_toml(
    dir: &Path,
    legacy_path: &Path,
    props_path: &Path,
    yml_path: &Path,
) -> PumpkinConfig {
    let source = match fs::read_to_string(legacy_path) {
        Ok(content) => content,
        Err(err) => {
            error!(
                "Could not read {} for migration: {err}; leaving it untouched and using defaults",
                legacy_path.display()
            );
            return PumpkinConfig::default();
        }
    };

    let (old_config, _changed, diagnostics) =
        parse_configuration::<PumpkinConfig>(&source, legacy_path);
    if !diagnostics.is_empty() {
        for diagnostic in &diagnostics {
            warn!("{diagnostic}");
        }
        warn!(
            "Skipping migration of {} because it contains errors; keeping the existing file untouched",
            legacy_path.display()
        );
        old_config.validate();
        return old_config;
    }
    old_config.validate();

    let Ok(old_toml_val) = toml::Value::try_from(&old_config) else {
        error!("Could not serialize existing Luxurious configuration for migration verification");
        return old_config;
    };

    let Some((props_content, yml_content)) =
        render_migrated_files(&old_config, &old_toml_val, props_path)
    else {
        return old_config;
    };

    if let Err(err) = write_atomic(props_path, &props_content) {
        error!(
            "Could not write {} during migration: {err}; keeping {}",
            props_path.display(),
            legacy_path.display()
        );
        return old_config;
    }
    if let Err(err) = write_atomic(yml_path, &yml_content) {
        error!(
            "Could not write {} during migration: {err}; cleaning up and keeping {}",
            yml_path.display(),
            legacy_path.display()
        );
        let _ = fs::remove_file(props_path);
        return old_config;
    }

    let new_config = load_new_files(props_path, yml_path, false);
    let Ok(new_toml_val) = toml::Value::try_from(&new_config) else {
        error!("Could not serialize migrated Luxurious configuration for verification");
        let _ = fs::remove_file(props_path);
        let _ = fs::remove_file(yml_path);
        return old_config;
    };

    let mut diff_paths = Vec::new();
    collect_diff_paths("", &old_toml_val, &new_toml_val, &mut diff_paths);

    if !diff_paths.is_empty() {
        error!(
            "Migration of {} failed because the resulting Luxurious configuration differed at: {}; removing generated files and keeping {}",
            legacy_path.display(),
            diff_paths.join(", "),
            legacy_path.display()
        );
        let _ = fs::remove_file(props_path);
        let _ = fs::remove_file(yml_path);
        return old_config;
    }

    // Without a seed in the old file the parsed one is random; the new file keeps it empty.
    let no_seed = toml::from_str::<toml::Value>(&source).is_ok_and(|old| {
        old.get("seed")
            .is_none_or(|seed| seed.as_str().is_some_and(|seed| seed.trim().is_empty()))
    });
    if no_seed {
        let mut content: String = props_content
            .lines()
            .map(|line| {
                if line.starts_with("level-seed=") {
                    "level-seed="
                } else {
                    line
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        content.push('\n');
        if let Err(err) = write_atomic(props_path, &content) {
            warn!(
                "Could not empty level-seed in {}: {err}",
                props_path.display()
            );
        }
    }

    let renamed_path = dir.join(MIGRATED_TOML_FILE);
    if let Err(err) = fs::rename(legacy_path, &renamed_path) {
        error!(
            "Migrated {} successfully, but could not rename it to {}: {err}",
            legacy_path.display(),
            renamed_path.display()
        );
        let _ = fs::remove_file(props_path);
        let _ = fs::remove_file(yml_path);
        return old_config;
    }

    info!(
        "Migrated {} to {PROPERTIES_FILE} and {YML_FILE}; old file renamed to {MIGRATED_TOML_FILE}",
        legacy_path.display()
    );
    new_config
}

fn render_migrated_files(
    old_config: &PumpkinConfig,
    old_toml_val: &toml::Value,
    props_path: &Path,
) -> Option<(String, String)> {
    let props_values = extract_properties_from_config(old_config, old_toml_val);
    let yml_values = extract_yml_from_config(old_config);

    // Compute what the two new files produce with an empty `advanced:` section.
    let props_map: BTreeMap<String, String> = props_values
        .iter()
        .map(|(k, v)| ((*k).to_string(), v.clone()))
        .collect();
    let base_yml_doc = YmlDocument::from_defaults(&yml_values);
    let base_table = build_toml_table(&props_map, &base_yml_doc, None);
    let base_toml_str = match toml::to_string(&base_table) {
        Ok(s) => s,
        Err(err) => {
            error!("Could not serialize baseline migration table: {err}");
            return None;
        }
    };
    let (base_config, _, base_diags) =
        parse_configuration::<PumpkinConfig>(&base_toml_str, props_path);
    for diag in &base_diags {
        warn!("{diag}");
    }
    let Ok(base_toml_val) = toml::Value::try_from(&base_config) else {
        error!("Could not serialize baseline Luxurious configuration for migration");
        return None;
    };

    let mut advanced_entries = BTreeMap::new();
    collect_advanced_overrides(
        "",
        old_toml_val,
        Some(&base_toml_val),
        &mut advanced_entries,
    );

    Some((
        render_properties_file(&props_values),
        render_yml_file(&yml_values, &advanced_entries),
    ))
}

fn collect_advanced_overrides(
    prefix: &str,
    old: &toml::Value,
    base: Option<&toml::Value>,
    out: &mut BTreeMap<String, toml::Value>,
) {
    if let toml::Value::Table(old_table) = old {
        let base_table = base.and_then(toml::Value::as_table);
        for (key, old_child) in old_table {
            let path = if prefix.is_empty() {
                key.clone()
            } else {
                format!("{prefix}.{key}")
            };
            let base_child = base_table.and_then(|t| t.get(key));
            collect_advanced_overrides(&path, old_child, base_child, out);
        }
        return;
    }

    if base != Some(old) && !prefix.is_empty() {
        out.insert(prefix.to_string(), old.clone());
    }
}

fn collect_diff_paths(
    prefix: &str,
    left: &toml::Value,
    right: &toml::Value,
    out: &mut Vec<String>,
) {
    if let (toml::Value::Table(lt), toml::Value::Table(rt)) = (left, right) {
        let mut keys: Vec<&String> = lt.keys().chain(rt.keys()).collect();
        keys.sort();
        keys.dedup();
        for key in keys {
            let path = if prefix.is_empty() {
                key.clone()
            } else {
                format!("{prefix}.{key}")
            };
            match (lt.get(key), rt.get(key)) {
                (Some(lv), Some(rv)) => collect_diff_paths(&path, lv, rv, out),
                (Some(_), None) | (None, Some(_)) => out.push(path),
                (None, None) => {}
            }
        }
        return;
    }

    if left != right {
        out.push(if prefix.is_empty() {
            "<root>".to_string()
        } else {
            prefix.to_string()
        });
    }
}

// ---------------------------------------------------------------------------
// Mapping: server.properties + luxurious.yml -> toml::Table
// ---------------------------------------------------------------------------

fn build_toml_table(
    props: &BTreeMap<String, String>,
    yml: &YmlDocument,
    default_toml: Option<&toml::Value>,
) -> toml::Table {
    let mut table = toml::Table::new();

    warn_unsupported_properties(props);
    apply_properties_to_table(props, &mut table);
    apply_yml_to_table(yml, &mut table);
    apply_advanced_to_table(&yml.advanced, &mut table, default_toml);

    table
}

fn warn_unsupported_properties(props: &BTreeMap<String, String>) {
    for &(key, vanilla_default, reason) in NOT_SUPPORTED {
        if let Some(value) = props.get(key)
            && value != vanilla_default
        {
            warn!("server.properties: `{key}` is not supported ({reason}); ignoring it");
        }
    }
}

fn prop_str<'a>(props: &'a BTreeMap<String, String>, key: &str, default: &'a str) -> &'a str {
    props.get(key).map_or(default, String::as_str)
}

#[expect(
    clippy::too_many_lines,
    reason = "maps all vanilla server.properties keys in one clear sequence"
)]
fn apply_properties_to_table(props: &BTreeMap<String, String>, table: &mut toml::Table) {
    // Core booleans
    let accepts_transfers = parse_prop_bool(props, "accepts-transfers", false);
    set_toml_path(
        table,
        "accepts_transfers",
        toml::Value::Boolean(accepts_transfers),
    );

    let allow_flight = parse_prop_bool(props, "allow-flight", false);
    set_toml_path(table, "allow_flight", toml::Value::Boolean(allow_flight));

    let allow_nether = parse_prop_bool(props, "allow-nether", true);
    set_toml_path(table, "allow_nether", toml::Value::Boolean(allow_nether));

    let broadcast_console = parse_prop_bool(props, "broadcast-console-to-ops", true);
    set_toml_path(
        table,
        "commands.broadcast_console_to_ops",
        toml::Value::Boolean(broadcast_console),
    );

    let enforce_whitelist = parse_prop_bool(props, "enforce-whitelist", false);
    set_toml_path(
        table,
        "enforce_whitelist",
        toml::Value::Boolean(enforce_whitelist),
    );

    let force_gamemode = parse_prop_bool(props, "force-gamemode", false);
    set_toml_path(
        table,
        "force_gamemode",
        toml::Value::Boolean(force_gamemode),
    );

    let hardcore = parse_prop_bool(props, "hardcore", false);
    set_toml_path(table, "hardcore", toml::Value::Boolean(hardcore));

    let log_ips = parse_prop_bool(props, "log-ips", true);
    set_toml_path(table, "scrub_ips", toml::Value::Boolean(!log_ips));

    let pvp = parse_prop_bool(props, "pvp", true);
    set_toml_path(table, "pvp.enabled", toml::Value::Boolean(pvp));

    let white_list = parse_prop_bool(props, "white-list", false);
    set_toml_path(table, "white_list", toml::Value::Boolean(white_list));

    // Online mode & secure profile
    let online_mode = parse_prop_bool(props, "online-mode", true);
    set_toml_path(
        table,
        "networking.java.online_mode",
        toml::Value::Boolean(online_mode),
    );

    let mut enforce_secure = parse_prop_bool(props, "enforce-secure-profile", true);
    if enforce_secure && !online_mode {
        warn!(
            "server.properties: `enforce-secure-profile=true` requires `online-mode=true`; disabling signed chat enforcement"
        );
        enforce_secure = false;
    }
    set_toml_path(
        table,
        "allow_chat_reports",
        toml::Value::Boolean(enforce_secure),
    );

    // Enums and integers
    let difficulty = parse_prop_difficulty(prop_str(props, "difficulty", "easy"));
    set_toml_path(
        table,
        "default_difficulty",
        toml::Value::String(difficulty.to_string()),
    );

    let gamemode = parse_prop_gamemode(prop_str(props, "gamemode", "survival"));
    set_toml_path(
        table,
        "default_gamemode",
        toml::Value::String(gamemode.to_string()),
    );

    let op_level = parse_prop_u8_range(props, "op-permission-level", 4, 0, 4);
    set_toml_path(
        table,
        "op_permission_level",
        toml::Value::Integer(i64::from(op_level)),
    );

    let spawn_protection = parse_prop_u32(props, "spawn-protection", 16);
    set_toml_path(
        table,
        "spawn_protection",
        toml::Value::Integer(i64::from(spawn_protection)),
    );

    let max_chained = parse_prop_i32(props, "max-chained-neighbor-updates", 1_000_000);
    set_toml_path(
        table,
        "max_chained_neighbor_updates",
        toml::Value::Integer(i64::from(max_chained)),
    );

    let max_players = parse_prop_u32(props, "max-players", 20);
    set_toml_path(
        table,
        "networking.java.max_players",
        toml::Value::Integer(i64::from(max_players)),
    );

    let view_distance = parse_prop_u8_range(props, "view-distance", 10, 2, 64);
    set_toml_path(
        table,
        "networking.java.view_distance",
        toml::Value::Integer(i64::from(view_distance)),
    );

    let simulation_distance = parse_prop_u8_range(props, "simulation-distance", 10, 1, 64);
    set_toml_path(
        table,
        "networking.java.simulation_distance",
        toml::Value::Integer(i64::from(simulation_distance)),
    );

    // Strings and lists
    set_toml_path(
        table,
        "default_level_name",
        toml::Value::String(prop_str(props, "level-name", "world").to_string()),
    );
    set_toml_path(
        table,
        "seed",
        toml::Value::String(prop_str(props, "level-seed", "").to_string()),
    );
    set_toml_path(
        table,
        "networking.java.motd",
        toml::Value::String(prop_str(props, "motd", "A Minecraft Server").to_string()),
    );
    set_toml_path(
        table,
        "server_links.bug_report",
        toml::Value::String(prop_str(props, "bug-report-link", "").to_string()),
    );

    let enabled_packs = parse_csv_list(prop_str(props, "initial-enabled-packs", "vanilla"));
    set_toml_path(
        table,
        "initial_enabled_packs",
        string_vec_to_toml(&enabled_packs),
    );

    let disabled_packs = parse_csv_list(prop_str(props, "initial-disabled-packs", ""));
    set_toml_path(
        table,
        "initial_disabled_packs",
        string_vec_to_toml(&disabled_packs),
    );

    // Networking addresses: Java & Query
    let server_ip = parse_prop_ip(props, "server-ip", IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    let server_port = parse_prop_u16(props, "server-port", 25565);
    let java_addr = SocketAddr::new(server_ip, server_port);
    set_toml_path(
        table,
        "networking.java.address",
        toml::Value::String(java_addr.to_string()),
    );

    let enable_query = parse_prop_bool(props, "enable-query", false);
    set_toml_path(
        table,
        "networking.query.enabled",
        toml::Value::Boolean(enable_query),
    );
    let query_port = parse_prop_u16(props, "query.port", 25565);
    let query_addr = SocketAddr::new(server_ip, query_port);
    set_toml_path(
        table,
        "networking.query.address",
        toml::Value::String(query_addr.to_string()),
    );

    // Compression
    let compression_threshold = parse_prop_i32(props, "network-compression-threshold", 256);
    if compression_threshold < 0 {
        set_toml_path(
            table,
            "networking.java.compression.enabled",
            toml::Value::Boolean(false),
        );
    } else {
        set_toml_path(
            table,
            "networking.java.compression.enabled",
            toml::Value::Boolean(true),
        );
        set_toml_path(
            table,
            "networking.java.compression.threshold",
            toml::Value::Integer(i64::from(compression_threshold)),
        );
    }

    // Authentication
    let prevent_proxy = parse_prop_bool(props, "prevent-proxy-connections", false);
    set_toml_path(
        table,
        "networking.java.authentication.prevent_proxy_connections",
        toml::Value::Boolean(prevent_proxy),
    );

    // Resource pack
    let rp_url = prop_str(props, "resource-pack", "");
    set_toml_path(
        table,
        "resource_pack.java.enabled",
        toml::Value::Boolean(!rp_url.is_empty()),
    );
    set_toml_path(
        table,
        "resource_pack.java.url",
        toml::Value::String(rp_url.to_string()),
    );
    set_toml_path(
        table,
        "resource_pack.java.sha1",
        toml::Value::String(prop_str(props, "resource-pack-sha1", "").to_string()),
    );
    set_toml_path(
        table,
        "resource_pack.java.prompt_message",
        toml::Value::String(prop_str(props, "resource-pack-prompt", "").to_string()),
    );
    let require_rp = parse_prop_bool(props, "require-resource-pack", false);
    set_toml_path(
        table,
        "resource_pack.java.force",
        toml::Value::Boolean(require_rp),
    );

    // Management server (MSMP)
    let mgmt_enabled = parse_prop_bool(props, "management-server-enabled", false);
    set_toml_path(
        table,
        "networking.management.enabled",
        toml::Value::Boolean(mgmt_enabled),
    );
    let mgmt_ip = parse_prop_ip(
        props,
        "management-server-host",
        IpAddr::V4(Ipv4Addr::LOCALHOST),
    );
    let mgmt_port = parse_prop_u16(props, "management-server-port", 0);
    let mgmt_addr = SocketAddr::new(mgmt_ip, mgmt_port);
    set_toml_path(
        table,
        "networking.management.address",
        toml::Value::String(mgmt_addr.to_string()),
    );
    set_toml_path(
        table,
        "networking.management.secret",
        toml::Value::String(prop_str(props, "management-server-secret", "").to_string()),
    );
    let mgmt_origins = parse_csv_list(prop_str(props, "management-server-allowed-origins", ""));
    set_toml_path(
        table,
        "networking.management.allowed_origins",
        string_vec_to_toml(&mgmt_origins),
    );
    let heartbeat = parse_prop_u32(props, "status-heartbeat-interval", 0);
    set_toml_path(
        table,
        "networking.management.status_heartbeat_interval",
        toml::Value::Integer(i64::from(heartbeat)),
    );
}

#[expect(
    clippy::too_many_lines,
    reason = "maps all luxurious.yml options in one clear sequence"
)]
fn apply_yml_to_table(yml: &YmlDocument, table: &mut toml::Table) {
    // regions.mode
    let region_mode = yml.get_str("regions.mode", "regions");
    let region_mode_val = match region_mode.as_str() {
        "regions" | "global" => region_mode,
        _ => {
            if let Some(entry) = yml.entries.get("regions.mode") {
                warn!(
                    "{YML_FILE}:{}: invalid value for `regions.mode` (expected `regions` or `global`); using default",
                    entry.line
                );
            }
            "regions".to_string()
        }
    };
    set_toml_path(
        table,
        "world.regions.mode",
        toml::Value::String(region_mode_val),
    );

    // regions.threads
    let threads = yml.get_u32("regions.threads", 0);
    set_toml_path(
        table,
        "world.regions.driver_threads",
        toml::Value::Integer(i64::from(threads)),
    );

    // performance.*
    let optimized_ai = yml.get_bool("performance.optimized-ai", true);
    set_toml_path(
        table,
        "optimizations.crowd_ai",
        toml::Value::Boolean(optimized_ai),
    );

    // building-tools.*
    let accurate_placement = yml.get_bool("building-tools.accurate-placement", true);
    set_toml_path(
        table,
        "networking.java.building_tools.accurate_placement",
        toml::Value::Boolean(accurate_placement),
    );

    let paste_without_updates = yml.get_bool("building-tools.paste-without-updates", true);
    set_toml_path(
        table,
        "networking.java.building_tools.paste_without_updates",
        toml::Value::Boolean(paste_without_updates),
    );

    let pca_sync = yml.get_bool("building-tools.pca-sync", true);
    set_toml_path(
        table,
        "networking.java.building_tools.pca_sync",
        toml::Value::Boolean(pca_sync),
    );

    let servux = yml.get_bool("building-tools.servux", true);
    set_toml_path(
        table,
        "networking.java.building_tools.servux",
        toml::Value::Boolean(servux),
    );

    let protocol = yml.get_str("building-tools.protocol", "v2");
    let protocol_val = match protocol.as_str() {
        "v2" | "v3" => protocol,
        _ => {
            if let Some(entry) = yml.entries.get("building-tools.protocol") {
                warn!(
                    "{YML_FILE}:{}: invalid value for `building-tools.protocol` (expected `v2` or `v3`); using default",
                    entry.line
                );
            }
            "v2".to_string()
        }
    };
    set_toml_path(
        table,
        "networking.java.building_tools.protocol",
        toml::Value::String(protocol_val),
    );

    // limits.packets-per-second
    let pps = yml.get_f64("limits.packets-per-second", 2000.0);
    if pps <= 0.0 {
        set_toml_path(
            table,
            "networking.java.packet_limiter.enabled",
            toml::Value::Boolean(false),
        );
    } else {
        set_toml_path(
            table,
            "networking.java.packet_limiter.enabled",
            toml::Value::Boolean(true),
        );
        set_toml_path(
            table,
            "networking.java.packet_limiter.max_packet_rate",
            toml::Value::Float(pps),
        );
    }

    // proxy.*
    let velocity_enabled = yml.get_bool("proxy.velocity.enabled", false);
    let velocity_secret = yml.get_str("proxy.velocity.secret", "");
    let bungeecord = yml.get_bool("proxy.bungeecord", false);
    set_toml_path(
        table,
        "networking.proxy.enabled",
        toml::Value::Boolean(velocity_enabled || bungeecord),
    );
    set_toml_path(
        table,
        "networking.proxy.velocity.enabled",
        toml::Value::Boolean(velocity_enabled),
    );
    set_toml_path(
        table,
        "networking.proxy.velocity.secret",
        toml::Value::String(velocity_secret),
    );
    set_toml_path(
        table,
        "networking.proxy.bungeecord.enabled",
        toml::Value::Boolean(bungeecord),
    );

    // bedrock.*
    let bedrock_enabled = yml.get_bool("bedrock.enabled", false);
    set_toml_path(
        table,
        "networking.bedrock.enabled",
        toml::Value::Boolean(bedrock_enabled),
    );
    let bedrock_port = yml.get_u16("bedrock.port", 19132);
    let bedrock_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), bedrock_port);
    set_toml_path(
        table,
        "networking.bedrock.nethernet.address",
        toml::Value::String(bedrock_addr.to_string()),
    );

    // world.autosave-ticks
    let autosave_ticks = yml.get_u64("world.autosave-ticks", 6000);
    let autosave_i64 = i64::try_from(autosave_ticks).unwrap_or(i64::MAX);
    set_toml_path(
        table,
        "world.autosave_ticks",
        toml::Value::Integer(autosave_i64),
    );

    // chat.anti-spam
    let anti_spam = yml.get_bool("chat.anti-spam", true);
    set_toml_path(
        table,
        "chat.anti_spam.enabled",
        toml::Value::Boolean(anti_spam),
    );

    // plugins.enabled
    let plugins_enabled = yml.get_bool("plugins.enabled", true);
    set_toml_path(
        table,
        "plugins.enabled",
        toml::Value::Boolean(plugins_enabled),
    );

    // update-checker
    let update_checker = yml.get_bool("update-checker", false);
    set_toml_path(
        table,
        "update_checker.enabled",
        toml::Value::Boolean(update_checker),
    );

    // console.log-commands
    let log_commands = yml.get_bool("console.log-commands", true);
    set_toml_path(
        table,
        "commands.log_console",
        toml::Value::Boolean(log_commands),
    );
}

fn apply_advanced_to_table(
    advanced: &BTreeMap<String, YmlEntry>,
    table: &mut toml::Table,
    default_toml: Option<&toml::Value>,
) {
    for (path, entry) in advanced {
        if let Some(defaults) = default_toml
            && !is_known_advanced_path(path, defaults)
        {
            warn!("{YML_FILE}:{}: unknown advanced path `{path}`", entry.line);
        }

        let mut toml_val = entry.value.to_toml();
        // Coerce YAML integer to TOML float when the target field expects a float.
        if let toml::Value::Integer(n) = toml_val
            && expects_float(path, default_toml)
            && let Ok(f) = n.to_string().parse::<f64>()
        {
            toml_val = toml::Value::Float(f);
        }

        if !set_toml_path(table, path, toml_val) {
            warn!(
                "{YML_FILE}:{}: could not apply advanced path `{path}` (conflicts with a non-table value)",
                entry.line
            );
        }
    }
}

fn expects_float(path: &str, default_toml: Option<&toml::Value>) -> bool {
    if path == "tps" {
        return true;
    }
    default_toml
        .and_then(|root| lookup_toml_path(root, path))
        .is_some_and(toml::Value::is_float)
}

fn is_known_advanced_path(path: &str, defaults: &toml::Value) -> bool {
    if lookup_toml_path(defaults, path).is_some() {
        return true;
    }
    if EXTRA_KNOWN_ADVANCED_PATHS.contains(&path) {
        return true;
    }
    KNOWN_DYNAMIC_PREFIXES
        .iter()
        .any(|prefix| path.starts_with(prefix) && path.len() > prefix.len())
}

fn lookup_toml_path<'a>(root: &'a toml::Value, path: &str) -> Option<&'a toml::Value> {
    let mut current = root;
    for segment in path.split('.') {
        current = current.as_table()?.get(segment)?;
    }
    Some(current)
}

fn set_toml_path(table: &mut toml::Table, path: &str, value: toml::Value) -> bool {
    let segments: Vec<&str> = path.split('.').collect();
    if segments.is_empty() || segments.iter().any(|s| s.is_empty()) {
        return false;
    }
    let mut current = table;
    for &segment in &segments[..segments.len() - 1] {
        let entry = current
            .entry(segment.to_string())
            .or_insert_with(|| toml::Value::Table(toml::Table::new()));
        let Some(sub_table) = entry.as_table_mut() else {
            return false;
        };
        current = sub_table;
    }
    current.insert(segments[segments.len() - 1].to_string(), value);
    true
}

fn string_vec_to_toml(items: &[String]) -> toml::Value {
    toml::Value::Array(
        items
            .iter()
            .map(|s| toml::Value::String(s.clone()))
            .collect(),
    )
}

// ---------------------------------------------------------------------------
// Extracting values from PumpkinConfig (for migration)
// ---------------------------------------------------------------------------

#[expect(
    clippy::too_many_lines,
    reason = "extracts all vanilla server.properties values from PumpkinConfig"
)]
fn extract_properties_from_config(
    config: &PumpkinConfig,
    toml_val: &toml::Value,
) -> BTreeMap<&'static str, String> {
    let mut values = all_vanilla_property_defaults();

    values.insert(
        "accepts-transfers",
        config.basic.accepts_transfers.to_string(),
    );
    values.insert("allow-flight", config.basic.allow_flight.to_string());
    values.insert("allow-nether", config.basic.allow_nether.to_string());
    values.insert(
        "broadcast-console-to-ops",
        config
            .advanced
            .commands
            .broadcast_console_to_ops
            .to_string(),
    );
    values.insert(
        "bug-report-link",
        config.advanced.server_links.bug_report.clone(),
    );

    let difficulty_str = toml_val
        .get("default_difficulty")
        .and_then(toml::Value::as_str)
        .map_or_else(|| "normal".to_string(), str::to_ascii_lowercase);
    values.insert("difficulty", difficulty_str);

    values.insert(
        "enable-query",
        config.advanced.networking.query.enabled.to_string(),
    );
    values.insert(
        "enforce-secure-profile",
        config.basic.allow_chat_reports.to_string(),
    );
    values.insert(
        "enforce-whitelist",
        config.basic.enforce_whitelist.to_string(),
    );
    values.insert("force-gamemode", config.basic.force_gamemode.to_string());

    let gamemode_str = toml_val
        .get("default_gamemode")
        .and_then(toml::Value::as_str)
        .map_or_else(|| "survival".to_string(), str::to_ascii_lowercase);
    values.insert("gamemode", gamemode_str);

    values.insert("hardcore", config.basic.hardcore.to_string());
    values.insert(
        "initial-disabled-packs",
        config.basic.initial_disabled_packs.join(","),
    );
    values.insert(
        "initial-enabled-packs",
        config.basic.initial_enabled_packs.join(","),
    );
    values.insert("level-name", config.basic.default_level_name.clone());

    let seed_str = toml_val
        .get("seed")
        .and_then(toml::Value::as_str)
        .unwrap_or("")
        .to_string();
    values.insert("level-seed", seed_str);

    values.insert("log-ips", (!config.basic.scrub_ips).to_string());
    values.insert(
        "management-server-allowed-origins",
        config
            .advanced
            .networking
            .management
            .allowed_origins
            .join(","),
    );
    values.insert(
        "management-server-enabled",
        config.advanced.networking.management.enabled.to_string(),
    );
    let mgmt_ip = config.advanced.networking.management.address.ip();
    let mgmt_host = if mgmt_ip == IpAddr::V4(Ipv4Addr::LOCALHOST) {
        "localhost".to_string()
    } else {
        mgmt_ip.to_string()
    };
    values.insert("management-server-host", mgmt_host);
    values.insert(
        "management-server-port",
        config
            .advanced
            .networking
            .management
            .address
            .port()
            .to_string(),
    );
    values.insert(
        "management-server-secret",
        config.advanced.networking.management.secret.clone(),
    );
    values.insert(
        "max-chained-neighbor-updates",
        config.basic.max_chained_neighbor_updates.to_string(),
    );
    values.insert(
        "max-players",
        config.advanced.networking.java.max_players.to_string(),
    );
    values.insert("motd", config.advanced.networking.java.motd.clone());

    let compression_str = if config.advanced.networking.java.compression.enabled {
        config
            .advanced
            .networking
            .java
            .compression
            .info
            .threshold
            .to_string()
    } else {
        "-1".to_string()
    };
    values.insert("network-compression-threshold", compression_str);

    values.insert(
        "online-mode",
        config.advanced.networking.java.online_mode.to_string(),
    );

    let op_lvl = toml_val
        .get("op_permission_level")
        .and_then(toml::Value::as_integer)
        .unwrap_or(4);
    values.insert("op-permission-level", op_lvl.to_string());

    values.insert(
        "prevent-proxy-connections",
        config
            .advanced
            .networking
            .java
            .authentication
            .prevent_proxy_connections
            .to_string(),
    );
    values.insert("pvp", config.advanced.pvp.enabled.to_string());
    values.insert(
        "query.port",
        config.advanced.networking.query.address.port().to_string(),
    );
    values.insert(
        "require-resource-pack",
        config.advanced.resource_pack.java.force.to_string(),
    );
    values.insert(
        "resource-pack",
        config.advanced.resource_pack.java.url.clone(),
    );
    values.insert(
        "resource-pack-prompt",
        config.advanced.resource_pack.java.prompt_message.clone(),
    );
    values.insert(
        "resource-pack-sha1",
        config.advanced.resource_pack.java.sha1.clone(),
    );

    let java_ip = config.advanced.networking.java.address.ip();
    let server_ip = if java_ip == IpAddr::V4(Ipv4Addr::UNSPECIFIED) {
        String::new()
    } else {
        java_ip.to_string()
    };
    values.insert("server-ip", server_ip);
    values.insert(
        "server-port",
        config.advanced.networking.java.address.port().to_string(),
    );
    values.insert(
        "simulation-distance",
        config
            .advanced
            .networking
            .java
            .simulation_distance
            .get()
            .to_string(),
    );
    values.insert(
        "spawn-protection",
        config.basic.spawn_protection.to_string(),
    );
    values.insert(
        "status-heartbeat-interval",
        config
            .advanced
            .networking
            .management
            .status_heartbeat_interval
            .to_string(),
    );
    values.insert(
        "view-distance",
        config
            .advanced
            .networking
            .java
            .view_distance
            .get()
            .to_string(),
    );
    values.insert("white-list", config.basic.white_list.to_string());

    values
}

fn extract_yml_from_config(config: &PumpkinConfig) -> BTreeMap<&'static str, YamlValue> {
    let mut values = default_yml_values();

    let mode = match config.advanced.world.regions.mode {
        crate::world::RegionMode::Regions => "regions",
        crate::world::RegionMode::Global => "global",
    };
    values.insert("regions.mode", YamlValue::Str(mode.to_string()));
    values.insert(
        "regions.threads",
        YamlValue::Int(i64::from(config.advanced.world.regions.driver_threads)),
    );

    values.insert(
        "performance.optimized-ai",
        YamlValue::Bool(config.advanced.optimizations.crowd_ai),
    );

    let bt = &config.advanced.networking.java.building_tools;
    values.insert(
        "building-tools.accurate-placement",
        YamlValue::Bool(bt.accurate_placement),
    );
    values.insert(
        "building-tools.paste-without-updates",
        YamlValue::Bool(bt.paste_without_updates),
    );
    values.insert("building-tools.pca-sync", YamlValue::Bool(bt.pca_sync));
    values.insert("building-tools.servux", YamlValue::Bool(bt.servux));
    let protocol = match bt.protocol {
        crate::PlacementProtocol::V2 => "v2",
        crate::PlacementProtocol::V3 => "v3",
    };
    values.insert(
        "building-tools.protocol",
        YamlValue::Str(protocol.to_string()),
    );

    let limiter = &config.advanced.networking.java.packet_limiter;
    let pps_val = if limiter.enabled && limiter.max_packet_rate > 0.0 {
        YamlValue::Float(limiter.max_packet_rate)
    } else {
        YamlValue::Int(0)
    };
    values.insert("limits.packets-per-second", pps_val);

    let proxy = &config.advanced.networking.proxy;
    values.insert(
        "proxy.velocity.enabled",
        YamlValue::Bool(proxy.velocity.enabled),
    );
    values.insert(
        "proxy.velocity.secret",
        YamlValue::Str(proxy.velocity.secret.clone()),
    );
    values.insert(
        "proxy.bungeecord",
        YamlValue::Bool(proxy.bungeecord.enabled),
    );

    values.insert(
        "bedrock.enabled",
        YamlValue::Bool(config.advanced.networking.bedrock.enabled),
    );
    values.insert(
        "bedrock.port",
        YamlValue::Int(i64::from(
            config.advanced.networking.bedrock.nethernet.address.port(),
        )),
    );

    let autosave = i64::try_from(config.advanced.world.autosave_ticks).unwrap_or(i64::MAX);
    values.insert("world.autosave-ticks", YamlValue::Int(autosave));
    values.insert(
        "chat.anti-spam",
        YamlValue::Bool(config.advanced.chat.anti_spam.enabled),
    );
    values.insert(
        "plugins.enabled",
        YamlValue::Bool(config.advanced.plugins.enabled),
    );
    values.insert(
        "update-checker",
        YamlValue::Bool(config.advanced.update_checker.enabled),
    );
    values.insert(
        "console.log-commands",
        YamlValue::Bool(config.advanced.commands.log_console),
    );

    values
}

// ---------------------------------------------------------------------------
// Property scalar parsers
// ---------------------------------------------------------------------------

fn parse_prop_bool(props: &BTreeMap<String, String>, key: &str, default: bool) -> bool {
    let Some(raw) = props.get(key) else {
        return default;
    };
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" => true,
        "false" => false,
        _ => {
            warn!("server.properties: invalid boolean for `{key}`; using default `{default}`");
            default
        }
    }
}

fn parse_prop_u16(props: &BTreeMap<String, String>, key: &str, default: u16) -> u16 {
    let Some(raw) = props.get(key) else {
        return default;
    };
    raw.trim().parse::<u16>().unwrap_or_else(|_| {
        warn!("server.properties: invalid port/integer for `{key}`; using default `{default}`");
        default
    })
}

fn parse_prop_u32(props: &BTreeMap<String, String>, key: &str, default: u32) -> u32 {
    let Some(raw) = props.get(key) else {
        return default;
    };
    raw.trim().parse::<u32>().unwrap_or_else(|_| {
        warn!("server.properties: invalid integer for `{key}`; using default `{default}`");
        default
    })
}

fn parse_prop_i32(props: &BTreeMap<String, String>, key: &str, default: i32) -> i32 {
    let Some(raw) = props.get(key) else {
        return default;
    };
    raw.trim().parse::<i32>().unwrap_or_else(|_| {
        warn!("server.properties: invalid integer for `{key}`; using default `{default}`");
        default
    })
}

fn parse_prop_u8_range(
    props: &BTreeMap<String, String>,
    key: &str,
    default: u8,
    min: u8,
    max: u8,
) -> u8 {
    let Some(raw) = props.get(key) else {
        return default;
    };
    match raw.trim().parse::<u8>() {
        Ok(val) if (min..=max).contains(&val) => val,
        _ => {
            warn!(
                "server.properties: invalid value for `{key}` (expected {min}..={max}); using default `{default}`"
            );
            default
        }
    }
}

fn parse_prop_ip(props: &BTreeMap<String, String>, key: &str, default: IpAddr) -> IpAddr {
    let Some(raw) = props.get(key) else {
        return default;
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return default;
    }
    if trimmed.eq_ignore_ascii_case("localhost") {
        return IpAddr::V4(Ipv4Addr::LOCALHOST);
    }
    trimmed.parse::<IpAddr>().unwrap_or_else(|_| {
        warn!("server.properties: invalid IP address for `{key}`; using default `{default}`");
        default
    })
}

fn parse_prop_difficulty(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "peaceful" | "0" => "Peaceful",
        "easy" | "1" => "Easy",
        "normal" | "2" => "Normal",
        "hard" | "3" => "Hard",
        _ => {
            warn!("server.properties: invalid `difficulty`; using default `Easy`");
            "Easy"
        }
    }
}

fn parse_prop_gamemode(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "survival" | "0" => "Survival",
        "creative" | "1" => "Creative",
        "adventure" | "2" => "Adventure",
        "spectator" | "3" => "Spectator",
        _ => {
            warn!("server.properties: invalid `gamemode`; using default `Survival`");
            "Survival"
        }
    }
}

fn parse_csv_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect()
}

// ---------------------------------------------------------------------------
// Java .properties reader & writer
// ---------------------------------------------------------------------------

fn all_vanilla_property_defaults() -> BTreeMap<&'static str, String> {
    let mut map = BTreeMap::new();
    for &(key, default) in SUPPORTED_PROPERTIES {
        map.insert(key, default.to_string());
    }
    for &(key, default, _) in NOT_SUPPORTED {
        map.insert(key, default.to_string());
    }
    map
}

fn render_properties_file(values: &BTreeMap<&'static str, String>) -> String {
    let mut out = String::from("# Luxurious server properties\n");
    for (key, value) in values {
        let escaped = escape_property_value(value);
        let _ = writeln!(out, "{key}={escaped}");
    }
    out
}

fn append_missing_properties(
    original: &str,
    present: &BTreeMap<String, String>,
    all_defaults: &BTreeMap<&'static str, String>,
) -> Option<String> {
    let missing: Vec<(&str, &str)> = all_defaults
        .iter()
        .filter(|(key, _)| !present.contains_key(**key))
        .map(|(key, val)| (*key, val.as_str()))
        .collect();

    if missing.is_empty() {
        return None;
    }

    let eol = detect_line_ending(original);
    let mut out = String::with_capacity(original.len() + missing.len() * 32);
    out.push_str(original);
    if !original.is_empty() && !original.ends_with('\n') && !original.ends_with('\r') {
        out.push_str(eol);
    }
    for (key, value) in missing {
        out.push_str(key);
        out.push('=');
        out.push_str(&escape_property_value(value));
        out.push_str(eol);
    }
    Some(out)
}

fn escape_property_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut leading = true;
    for ch in value.chars() {
        if leading && ch == ' ' {
            out.push_str("\\ ");
            continue;
        }
        leading = false;
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x0C' => out.push_str("\\f"),
            '=' => out.push_str("\\="),
            ':' => out.push_str("\\:"),
            '#' => out.push_str("\\#"),
            '!' => out.push_str("\\!"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{:04X}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out
}

fn parse_properties(input: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let lines = split_raw_lines(input);
    let mut i = 0;

    while i < lines.len() {
        let trimmed_start = trim_prop_leading_ws(lines[i]);
        if trimmed_start.is_empty()
            || trimmed_start.starts_with('#')
            || trimmed_start.starts_with('!')
        {
            i += 1;
            continue;
        }

        // Join logical lines with trailing odd backslash continuations.
        let mut logical = String::new();
        let mut current = trimmed_start;
        loop {
            let trailing_bs = count_trailing_backslashes(current);
            if trailing_bs % 2 == 1 {
                logical.push_str(&current[..current.len() - 1]);
                i += 1;
                if i < lines.len() {
                    current = trim_prop_leading_ws(lines[i]);
                } else {
                    break;
                }
            } else {
                logical.push_str(current);
                i += 1;
                break;
            }
        }

        if let Some((key, value)) = split_and_unescape_property(&logical)
            && !key.is_empty()
        {
            map.insert(key, value);
        }
    }

    map
}

fn split_raw_lines(input: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let bytes = input.as_bytes();
    let mut start = 0;
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] == b'\r' {
            lines.push(&input[start..idx]);
            if idx + 1 < bytes.len() && bytes[idx + 1] == b'\n' {
                idx += 2;
            } else {
                idx += 1;
            }
            start = idx;
        } else if bytes[idx] == b'\n' {
            lines.push(&input[start..idx]);
            idx += 1;
            start = idx;
        } else {
            idx += 1;
        }
    }
    if start < bytes.len() {
        lines.push(&input[start..]);
    }
    lines
}

fn trim_prop_leading_ws(s: &str) -> &str {
    s.trim_start_matches([' ', '\t', '\x0C'])
}

fn count_trailing_backslashes(s: &str) -> usize {
    s.bytes().rev().take_while(|&b| b == b'\\').count()
}

fn split_and_unescape_property(line: &str) -> Option<(String, String)> {
    let chars: Vec<char> = line.chars().collect();
    let mut idx = 0;

    // Parse key until unescaped '=', ':', or property whitespace.
    let mut key = String::new();
    while idx < chars.len() {
        let ch = chars[idx];
        if ch == '\\' {
            idx = decode_prop_escape(&chars, idx + 1, &mut key);
        } else if matches!(ch, '=' | ':' | ' ' | '\t' | '\x0C') {
            break;
        } else {
            key.push(ch);
            idx += 1;
        }
    }

    // Skip whitespace after key, then optional '=' or ':', then whitespace.
    while idx < chars.len() && matches!(chars[idx], ' ' | '\t' | '\x0C') {
        idx += 1;
    }
    if idx < chars.len() && matches!(chars[idx], '=' | ':') {
        idx += 1;
        while idx < chars.len() && matches!(chars[idx], ' ' | '\t' | '\x0C') {
            idx += 1;
        }
    }

    // Parse value with escapes.
    let mut value = String::new();
    while idx < chars.len() {
        let ch = chars[idx];
        if ch == '\\' {
            idx = decode_prop_escape(&chars, idx + 1, &mut value);
        } else {
            value.push(ch);
            idx += 1;
        }
    }

    let trimmed_key = key.trim().to_string();
    if trimmed_key.is_empty() {
        None
    } else {
        Some((trimmed_key, value))
    }
}

fn decode_prop_escape(chars: &[char], idx: usize, out: &mut String) -> usize {
    let Some(&next) = chars.get(idx) else {
        out.push('\\');
        return idx;
    };
    match next {
        't' => {
            out.push('\t');
            idx + 1
        }
        'n' => {
            out.push('\n');
            idx + 1
        }
        'r' => {
            out.push('\r');
            idx + 1
        }
        'f' => {
            out.push('\x0C');
            idx + 1
        }
        'u' => {
            if let Some(code) = parse_hex4(chars, idx + 1) {
                let mut next_idx = idx + 5;
                // Handle UTF-16 surrogate pairs (\uD800..\uDBFF followed by \uDC00..\uDFFF).
                if (0xD800..=0xDBFF).contains(&code)
                    && chars.get(next_idx) == Some(&'\\')
                    && chars.get(next_idx + 1) == Some(&'u')
                    && let Some(low) = parse_hex4(chars, next_idx + 2)
                    && (0xDC00..=0xDFFF).contains(&low)
                {
                    let combined = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
                    if let Some(ch) = char::from_u32(combined) {
                        out.push(ch);
                        next_idx += 6;
                        return next_idx;
                    }
                }
                if let Some(ch) = char::from_u32(code) {
                    out.push(ch);
                } else {
                    warn!("server.properties: invalid \\u{code:04X} escape");
                    out.push(char::REPLACEMENT_CHARACTER);
                }
                next_idx
            } else {
                warn!("server.properties: malformed \\uXXXX escape");
                out.push('u');
                idx + 1
            }
        }
        other => {
            out.push(other);
            idx + 1
        }
    }
}

fn parse_hex4(chars: &[char], start: usize) -> Option<u32> {
    if start + 4 > chars.len() {
        return None;
    }
    let mut val = 0u32;
    for &c in &chars[start..start + 4] {
        val = (val << 4) | c.to_digit(16)?;
    }
    Some(val)
}

// ---------------------------------------------------------------------------
// Small YAML subset reader & writer for luxurious.yml
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum YamlValue {
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    List(Vec<Self>),
    Map(BTreeMap<String, Self>),
}

impl YamlValue {
    fn to_toml(&self) -> toml::Value {
        match self {
            Self::Bool(b) => toml::Value::Boolean(*b),
            Self::Int(n) => toml::Value::Integer(*n),
            Self::Float(f) => toml::Value::Float(*f),
            Self::Str(s) => toml::Value::String(s.clone()),
            Self::List(items) => toml::Value::Array(items.iter().map(Self::to_toml).collect()),
            Self::Map(map) => {
                let mut t = toml::Table::new();
                for (k, v) in map {
                    t.insert(k.clone(), v.to_toml());
                }
                toml::Value::Table(t)
            }
        }
    }

    fn from_toml(value: &toml::Value) -> Self {
        match value {
            toml::Value::Boolean(b) => Self::Bool(*b),
            toml::Value::Integer(n) => Self::Int(*n),
            toml::Value::Float(f) => Self::Float(*f),
            toml::Value::String(s) => Self::Str(s.clone()),
            toml::Value::Array(items) => Self::List(items.iter().map(Self::from_toml).collect()),
            toml::Value::Table(t) => Self::Map(
                t.iter()
                    .map(|(k, v)| (k.clone(), Self::from_toml(v)))
                    .collect(),
            ),
            toml::Value::Datetime(dt) => Self::Str(dt.to_string()),
        }
    }

    fn format_yaml(&self) -> String {
        match self {
            Self::Bool(b) => b.to_string(),
            Self::Int(n) => n.to_string(),
            Self::Float(f) => format!("{f:?}"),
            Self::Str(s) => format_yaml_string(s),
            Self::List(items) => {
                let parts: Vec<String> = items.iter().map(Self::format_yaml).collect();
                format!("[{}]", parts.join(", "))
            }
            Self::Map(map) => {
                let parts: Vec<String> = map
                    .iter()
                    .map(|(k, v)| format!("{}: {}", format_yaml_key(k), v.format_yaml()))
                    .collect();
                format!("{{{}}}", parts.join(", "))
            }
        }
    }
}

#[derive(Clone, Debug)]
struct YmlEntry {
    value: YamlValue,
    line: usize,
}

#[derive(Default, Debug)]
struct YmlDocument {
    entries: HashMap<String, YmlEntry>,
    /// All option paths seen in the file (even if their value failed to parse or was empty).
    present_keys: HashSet<String>,
    advanced: BTreeMap<String, YmlEntry>,
    /// Tracks `(last_line_index, child_indent)` for each map section present in the file.
    sections: HashMap<String, (usize, usize)>,
    has_advanced_section: bool,
}

impl YmlDocument {
    fn from_defaults(values: &BTreeMap<&'static str, YamlValue>) -> Self {
        let mut doc = Self::default();
        for (&path, value) in values {
            doc.present_keys.insert(path.to_string());
            doc.entries.insert(
                path.to_string(),
                YmlEntry {
                    value: value.clone(),
                    line: 0,
                },
            );
        }
        doc
    }

    fn get_bool(&self, path: &str, default: bool) -> bool {
        let Some(entry) = self.entries.get(path) else {
            return default;
        };
        if let YamlValue::Bool(b) = entry.value {
            b
        } else {
            warn!(
                "{YML_FILE}:{}: invalid boolean for `{path}`; using default `{default}`",
                entry.line
            );
            default
        }
    }

    fn get_u16(&self, path: &str, default: u16) -> u16 {
        let Some(entry) = self.entries.get(path) else {
            return default;
        };
        if let YamlValue::Int(n) = entry.value
            && let Ok(v) = u16::try_from(n)
        {
            return v;
        }
        warn!(
            "{YML_FILE}:{}: invalid integer for `{path}`; using default `{default}`",
            entry.line
        );
        default
    }

    fn get_u32(&self, path: &str, default: u32) -> u32 {
        let Some(entry) = self.entries.get(path) else {
            return default;
        };
        if let YamlValue::Int(n) = entry.value
            && let Ok(v) = u32::try_from(n)
        {
            return v;
        }
        warn!(
            "{YML_FILE}:{}: invalid integer for `{path}`; using default `{default}`",
            entry.line
        );
        default
    }

    fn get_u64(&self, path: &str, default: u64) -> u64 {
        let Some(entry) = self.entries.get(path) else {
            return default;
        };
        if let YamlValue::Int(n) = entry.value
            && let Ok(v) = u64::try_from(n)
        {
            return v;
        }
        warn!(
            "{YML_FILE}:{}: invalid integer for `{path}`; using default `{default}`",
            entry.line
        );
        default
    }

    fn get_f64(&self, path: &str, default: f64) -> f64 {
        let Some(entry) = self.entries.get(path) else {
            return default;
        };
        match entry.value {
            YamlValue::Float(f) if f.is_finite() => f,
            YamlValue::Int(n) => n.to_string().parse::<f64>().unwrap_or(default),
            _ => {
                warn!(
                    "{YML_FILE}:{}: invalid number for `{path}`; using default `{default}`",
                    entry.line
                );
                default
            }
        }
    }

    fn get_str(&self, path: &str, default: &str) -> String {
        let Some(entry) = self.entries.get(path) else {
            return default.to_string();
        };
        match &entry.value {
            YamlValue::Str(s) => s.clone(),
            YamlValue::Int(n) => n.to_string(),
            YamlValue::Float(f) => f.to_string(),
            YamlValue::Bool(b) => b.to_string(),
            YamlValue::List(_) | YamlValue::Map(_) => {
                warn!(
                    "{YML_FILE}:{}: expected a string for `{path}`; using default",
                    entry.line
                );
                default.to_string()
            }
        }
    }
}

struct YmlOptionSpec {
    path: &'static str,
    comment: &'static str,
    default_fn: fn() -> YamlValue,
}

const YML_OPTIONS: &[YmlOptionSpec] = &[
    YmlOptionSpec {
        path: "regions.mode",
        comment: "Tick scheduler mode: \"regions\" (independent regional ticks) or \"global\" (one tick per world).",
        default_fn: || YamlValue::Str("regions".to_string()),
    },
    YmlOptionSpec {
        path: "regions.threads",
        comment: "Worker threads for region ticking; 0 chooses automatically from available CPU cores.",
        default_fn: || YamlValue::Int(0),
    },
    YmlOptionSpec {
        path: "performance.optimized-ai",
        comment: "Cheaper AI for mobs in crowds: they track fewer of their own kind and think less often. false = vanilla AI.",
        default_fn: || YamlValue::Bool(true),
    },
    YmlOptionSpec {
        path: "building-tools.accurate-placement",
        comment: "Honour exact block placement from schematic mods such as Litematica and Tweakeroo.",
        default_fn: || YamlValue::Bool(true),
    },
    YmlOptionSpec {
        path: "building-tools.paste-without-updates",
        comment: "Suppress neighbour updates while schematic mods paste builds with commands.",
        default_fn: || YamlValue::Bool(true),
    },
    YmlOptionSpec {
        path: "building-tools.pca-sync",
        comment: "Answer PCA sync requests from client mods for nearby containers and entities.",
        default_fn: || YamlValue::Bool(true),
    },
    YmlOptionSpec {
        path: "building-tools.servux",
        comment: "Answer Servux protocol requests from client mods such as MiniHUD.",
        default_fn: || YamlValue::Bool(true),
    },
    YmlOptionSpec {
        path: "building-tools.protocol",
        comment: "Placement protocol expected from schematic mods: \"v2\" or \"v3\".",
        default_fn: || YamlValue::Str("v2".to_string()),
    },
    YmlOptionSpec {
        path: "limits.packets-per-second",
        comment: "Maximum incoming packets per second per Java player; 0 disables the packet limiter.",
        default_fn: || YamlValue::Int(2000),
    },
    YmlOptionSpec {
        path: "proxy.velocity.enabled",
        comment: "Accept forwarded player connections from a Velocity proxy.",
        default_fn: || YamlValue::Bool(false),
    },
    YmlOptionSpec {
        path: "proxy.velocity.secret",
        comment: "Shared forwarding secret configured in Velocity.",
        default_fn: || YamlValue::Str(String::new()),
    },
    YmlOptionSpec {
        path: "proxy.bungeecord",
        comment: "Accept forwarded player connections from a BungeeCord proxy.",
        default_fn: || YamlValue::Bool(false),
    },
    YmlOptionSpec {
        path: "bedrock.enabled",
        comment: "Accept Bedrock Edition clients via NetherNet.",
        default_fn: || YamlValue::Bool(false),
    },
    YmlOptionSpec {
        path: "bedrock.port",
        comment: "Port for Bedrock Edition NetherNet connections.",
        default_fn: || YamlValue::Int(19132),
    },
    YmlOptionSpec {
        path: "world.autosave-ticks",
        comment: "Ticks between automatic world saves (6000 = 5 minutes at 20 TPS; 0 disables autosave).",
        default_fn: || YamlValue::Int(6000),
    },
    YmlOptionSpec {
        path: "chat.anti-spam",
        comment: "Enable chat and command anti-spam protection.",
        default_fn: || YamlValue::Bool(true),
    },
    YmlOptionSpec {
        path: "plugins.enabled",
        comment: "Enable loading Luxurious plugins.",
        default_fn: || YamlValue::Bool(true),
    },
    YmlOptionSpec {
        path: "update-checker",
        comment: "Check for new Luxurious releases on startup (requires update_checker.url under advanced:).",
        default_fn: || YamlValue::Bool(false),
    },
    YmlOptionSpec {
        path: "console.log-commands",
        comment: "Log player commands to the server console.",
        default_fn: || YamlValue::Bool(true),
    },
];

fn default_yml_values() -> BTreeMap<&'static str, YamlValue> {
    let mut map = BTreeMap::new();
    for spec in YML_OPTIONS {
        map.insert(spec.path, (spec.default_fn)());
    }
    map
}

fn render_yml_file(
    values: &BTreeMap<&'static str, YamlValue>,
    advanced: &BTreeMap<String, toml::Value>,
) -> String {
    let mut out = String::from(
        "# Luxurious server configuration.\n# Standard Minecraft settings live in server.properties.\n",
    );
    let mut open_sections: Vec<&str> = Vec::new();

    for spec in YML_OPTIONS {
        let parts: Vec<&str> = spec.path.split('.').collect();
        let parents = &parts[..parts.len() - 1];
        let leaf = parts[parts.len() - 1];

        let common = open_sections
            .iter()
            .zip(parents.iter())
            .take_while(|(a, b)| a == b)
            .count();

        if common == 0 {
            out.push('\n');
        }
        open_sections.truncate(common);

        for (depth, &section) in parents.iter().enumerate().skip(common) {
            let indent = "  ".repeat(depth);
            let _ = writeln!(out, "{indent}{section}:");
            open_sections.push(section);
        }

        let indent = "  ".repeat(parents.len());
        let _ = writeln!(out, "{indent}# {}", spec.comment);
        let formatted = values
            .get(spec.path)
            .map_or_else(|| (spec.default_fn)().format_yaml(), YamlValue::format_yaml);
        let _ = writeln!(out, "{indent}{leaf}: {formatted}");
    }

    out.push_str(
        "\n# Advanced overrides using dotted paths from the internal configuration,\n\
         # e.g. `networking.java.compression.level: 6`. Values here win over everything else.\n\
         advanced:\n",
    );
    for (path, toml_val) in advanced {
        let yaml_val = YamlValue::from_toml(toml_val);
        let _ = writeln!(
            out,
            "  {}: {}",
            format_yaml_key(path),
            yaml_val.format_yaml()
        );
    }

    out
}

fn append_missing_yml_options(original: &str, doc: &YmlDocument) -> Option<String> {
    let missing: Vec<&YmlOptionSpec> = YML_OPTIONS
        .iter()
        .filter(|spec| !doc.present_keys.contains(spec.path))
        .collect();

    if missing.is_empty() && doc.has_advanced_section {
        return None;
    }

    let eol = detect_line_ending(original);
    let raw_lines = split_raw_lines(original);

    // Group insertions after existing section lines, and collect completely new blocks to append.
    let mut insertions_after: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    let mut tail_specs: Vec<&YmlOptionSpec> = Vec::new();

    for spec in missing {
        if let Some((parent, leaf)) = spec.path.rsplit_once('.') {
            if let Some(&(last_line, child_indent)) = doc.sections.get(parent) {
                let indent = " ".repeat(child_indent);
                let mut block = Vec::new();
                block.push(format!("{indent}# {}", spec.comment));
                block.push(format!(
                    "{indent}{leaf}: {}",
                    (spec.default_fn)().format_yaml()
                ));
                insertions_after.entry(last_line).or_default().extend(block);
            } else if let Some((grandparent, mid)) = parent.rsplit_once('.')
                && let Some(&(last_line, child_indent)) = doc.sections.get(grandparent)
            {
                let indent = " ".repeat(child_indent);
                let inner_indent = " ".repeat(child_indent + 2);
                let mut block = Vec::new();
                // Check if we already emitted the `mid:` header in this insertion slot.
                let header = format!("{indent}{mid}:");
                let slot = insertions_after.entry(last_line).or_default();
                if !slot.contains(&header) {
                    block.push(header);
                }
                block.push(format!("{inner_indent}# {}", spec.comment));
                block.push(format!(
                    "{inner_indent}{leaf}: {}",
                    (spec.default_fn)().format_yaml()
                ));
                slot.extend(block);
            } else {
                tail_specs.push(spec);
            }
        } else {
            tail_specs.push(spec);
        }
    }

    let mut out = String::with_capacity(original.len() + 256);
    for (idx, line) in raw_lines.iter().enumerate() {
        out.push_str(line);
        out.push_str(eol);
        if let Some(inserted) = insertions_after.get(&idx) {
            for new_line in inserted {
                out.push_str(new_line);
                out.push_str(eol);
            }
        }
    }

    append_tail_yml_specs(&mut out, &tail_specs, doc.has_advanced_section, eol);

    Some(out)
}

fn append_tail_yml_specs(
    out: &mut String,
    tail_specs: &[&YmlOptionSpec],
    has_advanced_section: bool,
    eol: &str,
) {
    let mut open_sections: Vec<&str> = Vec::new();
    for spec in tail_specs {
        let parts: Vec<&str> = spec.path.split('.').collect();
        let parents = &parts[..parts.len() - 1];
        let leaf = parts[parts.len() - 1];

        let common = open_sections
            .iter()
            .zip(parents.iter())
            .take_while(|(a, b)| a == b)
            .count();
        if common == 0 && !out.is_empty() && !ends_with_double_eol(out, eol) {
            out.push_str(eol);
        }
        open_sections.truncate(common);
        for (depth, &section) in parents.iter().enumerate().skip(common) {
            let indent = "  ".repeat(depth);
            let _ = write!(out, "{indent}{section}:{eol}");
            open_sections.push(section);
        }
        let indent = "  ".repeat(parents.len());
        let _ = write!(out, "{indent}# {}{eol}", spec.comment);
        let _ = write!(
            out,
            "{indent}{leaf}: {}{eol}",
            (spec.default_fn)().format_yaml()
        );
    }

    if !has_advanced_section {
        if !out.is_empty() && !ends_with_double_eol(out, eol) {
            out.push_str(eol);
        }
        let _ = write!(
            out,
            "# Advanced overrides using dotted paths from the internal configuration,{eol}\
             # e.g. `networking.java.compression.level: 6`. Values here win over everything else.{eol}\
             advanced:{eol}"
        );
    }
}

fn ends_with_double_eol(s: &str, eol: &str) -> bool {
    s.strip_suffix(eol).is_some_and(|rest| rest.ends_with(eol))
}

fn parse_yml(input: &str) -> YmlDocument {
    let mut doc = YmlDocument::default();
    let lines = split_raw_lines(input);
    let mut stack: Vec<(usize, String)> = Vec::new();

    for (line_idx, raw_line) in lines.iter().enumerate() {
        let line_num = line_idx + 1;

        if raw_line.trim().is_empty() || raw_line.trim_start().starts_with('#') {
            continue;
        }

        let indent = raw_line.bytes().take_while(|&b| b == b' ').count();
        if raw_line.as_bytes().get(indent) == Some(&b'\t') {
            warn!("{YML_FILE}:{line_num}: tab indentation is not supported in YAML; ignoring line");
            continue;
        }

        let content = &raw_line[indent..];
        let Some((key, rest)) = split_yaml_key_value(content) else {
            warn!("{YML_FILE}:{line_num}: expected `key: value`; ignoring line");
            continue;
        };

        while let Some(&(top_indent, _)) = stack.last() {
            if top_indent >= indent {
                stack.pop();
            } else {
                break;
            }
        }

        // Update section bounds for all currently open ancestors.
        for depth in 0..stack.len() {
            let sec_path = join_stack(&stack[..=depth]);
            let child_indent = if depth + 1 == stack.len() {
                indent
            } else {
                stack[depth + 1].0
            };
            doc.sections
                .entry(sec_path)
                .and_modify(|(last, _)| *last = line_idx)
                .or_insert((line_idx, child_indent));
        }

        let value_part = strip_yaml_comment(rest).trim();
        let in_advanced = stack.first().is_some_and(|(_, k)| k == "advanced");

        if stack.is_empty() && key == "advanced" {
            handle_advanced_root_line(&mut doc, &mut stack, indent, key, value_part, line_idx);
            continue;
        }

        if value_part.is_empty() {
            if !in_advanced {
                let full_path = if stack.is_empty() {
                    key.clone()
                } else {
                    format!("{}.{key}", join_stack(&stack))
                };
                doc.present_keys.insert(full_path);
            }
            stack.push((indent, key));
            let sec_path = join_stack(&stack);
            doc.sections
                .entry(sec_path)
                .and_modify(|(last, _)| *last = line_idx)
                .or_insert((line_idx, indent + 2));
            continue;
        }

        if !in_advanced {
            let full_path = if stack.is_empty() {
                key.clone()
            } else {
                format!("{}.{key}", join_stack(&stack))
            };
            doc.present_keys.insert(full_path);
        }

        match parse_yaml_value(value_part) {
            Ok(val) => {
                if in_advanced {
                    let adv_path = if stack.len() > 1 {
                        format!("{}.{key}", join_stack(&stack[1..]))
                    } else {
                        key
                    };
                    doc.advanced.insert(
                        adv_path,
                        YmlEntry {
                            value: val,
                            line: line_num,
                        },
                    );
                } else {
                    let full_path = if stack.is_empty() {
                        key
                    } else {
                        format!("{}.{key}", join_stack(&stack))
                    };
                    doc.entries.insert(
                        full_path,
                        YmlEntry {
                            value: val,
                            line: line_num,
                        },
                    );
                }
            }
            Err(reason) => {
                warn!("{YML_FILE}:{line_num}: {reason}; ignoring line and keeping default");
            }
        }
    }

    doc
}

fn handle_advanced_root_line(
    doc: &mut YmlDocument,
    stack: &mut Vec<(usize, String)>,
    indent: usize,
    key: String,
    value_part: &str,
    line_idx: usize,
) {
    let line_num = line_idx + 1;
    doc.has_advanced_section = true;
    if value_part.is_empty() {
        stack.push((indent, key));
        let sec_path = join_stack(stack);
        doc.sections
            .entry(sec_path)
            .and_modify(|(last, _)| *last = line_idx)
            .or_insert((line_idx, indent + 2));
        return;
    }
    match parse_yaml_value(value_part) {
        Ok(YamlValue::Map(map)) => {
            for (k, v) in map {
                doc.advanced.insert(
                    k,
                    YmlEntry {
                        value: v,
                        line: line_num,
                    },
                );
            }
        }
        Ok(_) => {
            warn!("{YML_FILE}:{line_num}: expected a mapping for `advanced:`; ignoring line");
        }
        Err(reason) => {
            warn!("{YML_FILE}:{line_num}: {reason}; ignoring line");
        }
    }
}

fn join_stack(stack: &[(usize, String)]) -> String {
    let mut out = String::new();
    for (idx, (_, segment)) in stack.iter().enumerate() {
        if idx > 0 {
            out.push('.');
        }
        out.push_str(segment);
    }
    out
}

fn split_yaml_key_value(line: &str) -> Option<(String, &str)> {
    if line.starts_with(['"', '\'']) {
        let quote = line.as_bytes()[0] as char;
        let end = find_closing_quote(line, quote)?;
        let key = parse_quoted_yaml_string(&line[..=end]).ok()?;
        let after = line[end + 1..].trim_start();
        let rest = after.strip_prefix(':')?;
        if !rest.is_empty() && !rest.starts_with([' ', '\t']) {
            return None;
        }
        return Some((key, rest));
    }

    let bytes = line.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b':' {
            let next = bytes.get(idx + 1).copied();
            if next.is_none() || matches!(next, Some(b' ' | b'\t')) {
                let key = line[..idx].trim();
                if key.is_empty() {
                    return None;
                }
                return Some((key.to_string(), &line[idx + 1..]));
            }
        }
    }
    None
}

fn strip_yaml_comment(s: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut prev_ws = true;

    for (idx, ch) in s.char_indices() {
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
        } else if in_single {
            if ch == '\'' {
                in_single = false;
            }
        } else {
            match ch {
                '"' => in_double = true,
                '\'' => in_single = true,
                '#' if prev_ws => return &s[..idx],
                _ => {}
            }
        }
        prev_ws = ch == ' ' || ch == '\t';
    }
    s
}

fn parse_yaml_value(raw: &str) -> Result<YamlValue, &'static str> {
    let s = raw.trim();
    if s.is_empty() {
        return Ok(YamlValue::Str(String::new()));
    }
    if s.starts_with('"') || s.starts_with('\'') {
        return parse_quoted_yaml_string(s).map(YamlValue::Str);
    }
    if s.starts_with('[') {
        return parse_yaml_inline_list(s);
    }
    if s.starts_with('{') {
        return parse_yaml_inline_map(s);
    }
    if s == "true" {
        return Ok(YamlValue::Bool(true));
    }
    if s == "false" {
        return Ok(YamlValue::Bool(false));
    }
    if let Ok(n) = s.parse::<i64>() {
        return Ok(YamlValue::Int(n));
    }
    if let Ok(f) = s.parse::<f64>()
        && f.is_finite()
    {
        return Ok(YamlValue::Float(f));
    }
    Ok(YamlValue::Str(s.to_string()))
}

fn parse_yaml_inline_list(s: &str) -> Result<YamlValue, &'static str> {
    let inner = s
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .ok_or("unclosed inline list `[`")?
        .trim();
    if inner.is_empty() {
        return Ok(YamlValue::List(Vec::new()));
    }
    let parts = split_yaml_collection(inner)?;
    let mut items = Vec::with_capacity(parts.len());
    for part in parts {
        items.push(parse_yaml_value(part)?);
    }
    Ok(YamlValue::List(items))
}

fn parse_yaml_inline_map(s: &str) -> Result<YamlValue, &'static str> {
    let inner = s
        .strip_prefix('{')
        .and_then(|rest| rest.strip_suffix('}'))
        .ok_or("unclosed inline map `{`")?
        .trim();
    if inner.is_empty() {
        return Ok(YamlValue::Map(BTreeMap::new()));
    }
    let parts = split_yaml_collection(inner)?;
    let mut map = BTreeMap::new();
    for part in parts {
        let (key, rest) =
            split_yaml_key_value(part.trim()).ok_or("expected `key: value` inside inline map")?;
        let val = parse_yaml_value(rest)?;
        map.insert(key, val);
    }
    Ok(YamlValue::Map(map))
}

fn split_yaml_collection(inner: &str) -> Result<Vec<&str>, &'static str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut bracket_depth = 0usize;
    let mut brace_depth = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let chars: Vec<(usize, char)> = inner.char_indices().collect();
    let mut i = 0;

    while i < chars.len() {
        let (byte_idx, ch) = chars[i];
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
        } else if in_single {
            if ch == '\'' {
                if chars.get(i + 1).is_some_and(|&(_, next)| next == '\'') {
                    i += 1;
                } else {
                    in_single = false;
                }
            }
        } else {
            match ch {
                '"' => in_double = true,
                '\'' => in_single = true,
                '[' => bracket_depth += 1,
                ']' => bracket_depth = bracket_depth.saturating_sub(1),
                '{' => brace_depth += 1,
                '}' => brace_depth = brace_depth.saturating_sub(1),
                ',' if bracket_depth == 0 && brace_depth == 0 => {
                    parts.push(&inner[start..byte_idx]);
                    start = byte_idx + 1;
                }
                _ => {}
            }
        }
        i += 1;
    }

    if in_single || in_double || bracket_depth != 0 || brace_depth != 0 {
        return Err("unclosed quote or bracket in inline collection");
    }
    parts.push(&inner[start..]);
    Ok(parts)
}

fn find_closing_quote(s: &str, quote: char) -> Option<usize> {
    let chars: Vec<(usize, char)> = s.char_indices().collect();
    let mut i = 1;
    let mut escaped = false;
    while i < chars.len() {
        let (byte_idx, ch) = chars[i];
        if quote == '"' {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                return Some(byte_idx);
            }
        } else if ch == '\'' {
            if chars.get(i + 1).is_some_and(|&(_, next)| next == '\'') {
                i += 1;
            } else {
                return Some(byte_idx);
            }
        }
        i += 1;
    }
    None
}

fn parse_quoted_yaml_string(s: &str) -> Result<String, &'static str> {
    if let Some(inner) = s.strip_prefix('\'') {
        let Some(body) = inner.strip_suffix('\'') else {
            return Err("unclosed single-quoted string");
        };
        let mut out = String::with_capacity(body.len());
        let mut chars = body.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\'' {
                if chars.peek() == Some(&'\'') {
                    let _ = chars.next();
                    out.push('\'');
                } else {
                    return Err("unescaped single quote inside single-quoted string");
                }
            } else {
                out.push(ch);
            }
        }
        return Ok(out);
    }

    if let Some(inner) = s.strip_prefix('"') {
        let Some(body) = inner.strip_suffix('"') else {
            return Err("unclosed double-quoted string");
        };
        let chars: Vec<char> = body.chars().collect();
        let mut out = String::with_capacity(body.len());
        let mut idx = 0;
        while idx < chars.len() {
            if chars[idx] == '\\' {
                idx += 1;
                let Some(&esc) = chars.get(idx) else {
                    return Err("trailing backslash in double-quoted string");
                };
                match esc {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    '/' => out.push('/'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    'b' => out.push('\x08'),
                    'f' => out.push('\x0C'),
                    'u' => {
                        let code =
                            parse_hex4(&chars, idx + 1).ok_or("invalid \\uXXXX escape in YAML")?;
                        let ch = char::from_u32(code).ok_or("invalid Unicode scalar in YAML")?;
                        out.push(ch);
                        idx += 4;
                    }
                    _ => return Err("unknown escape sequence in double-quoted string"),
                }
                idx += 1;
            } else if chars[idx] == '"' {
                return Err("unescaped double quote inside double-quoted string");
            } else {
                out.push(chars[idx]);
                idx += 1;
            }
        }
        return Ok(out);
    }

    Err("expected quoted string")
}

fn format_yaml_key(key: &str) -> String {
    if !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
    {
        key.to_string()
    } else {
        format_yaml_double_quoted(key)
    }
}

fn format_yaml_string(s: &str) -> String {
    let needs_quotes = s.is_empty()
        || s.starts_with([
            ' ', '\t', '-', '?', ':', '#', '&', '*', '!', '|', '>', '\'', '"', '%', '@', '`',
        ])
        || s.ends_with([' ', '\t'])
        || matches!(s, "true" | "false" | "null" | "~")
        || s.parse::<i64>().is_ok()
        || s.parse::<f64>().is_ok()
        || s.chars().any(|c| {
            c.is_control()
                || matches!(
                    c,
                    ':' | '#' | '[' | ']' | '{' | '}' | ',' | '"' | '\'' | '\\'
                )
        });

    if needs_quotes {
        format_yaml_double_quoted(s)
    } else {
        s.to_string()
    }
}

fn format_yaml_double_quoted(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{:04X}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

// ---------------------------------------------------------------------------
// File utilities
// ---------------------------------------------------------------------------

fn detect_line_ending(text: &str) -> &'static str {
    if text.contains("\r\n") { "\r\n" } else { "\n" }
}

fn write_atomic(path: &Path, content: &str) -> io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config");
    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(".{file_name}.tmp.{}.{seq}", std::process::id());
    let tmp_path = parent.join(tmp_name);

    fs::write(&tmp_path, content)?;
    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(())
}
