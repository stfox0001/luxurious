#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::float_cmp
)]

use std::fmt::Write as _;
use std::fs;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use pumpkin_config::world::RegionMode;
use pumpkin_config::{LoadConfiguration, PlacementProtocol, PumpkinConfig, server_files};
use pumpkin_util::{Difficulty, GameMode, PermissionLvl};

#[derive(Clone, Default)]
struct LogCapture {
    messages: Arc<Mutex<Vec<(tracing::Level, String)>>>,
}

impl LogCapture {
    fn messages(&self) -> Vec<(tracing::Level, String)> {
        self.messages.lock().unwrap().clone()
    }
}

struct MessageVisitor(String);

impl tracing::field::Visit for MessageVisitor {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            let _ = write!(self.0, "{value:?}");
        }
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "message" {
            self.0.push_str(value);
        }
    }
}

impl tracing::Subscriber for LogCapture {
    fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let mut visitor = MessageVisitor(String::new());
        event.record(&mut visitor);
        self.messages
            .lock()
            .unwrap()
            .push((*event.metadata().level(), visitor.0));
    }

    fn enter(&self, _span: &tracing::span::Id) {}

    fn exit(&self, _span: &tracing::span::Id) {}
}

fn with_captured_logs<F, R>(f: F) -> (R, Vec<(tracing::Level, String)>)
where
    F: FnOnce() -> R,
{
    let capture = LogCapture::default();
    let result = tracing::subscriber::with_default(capture.clone(), f);
    (result, capture.messages())
}

#[test]
fn fresh_folder_creates_both_files_with_vanilla_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let (config, logs) = with_captured_logs(|| server_files::load(dir.path()));

    let props_path = dir.path().join("server.properties");
    let yml_path = dir.path().join("luxurious.yml");
    assert!(props_path.exists());
    assert!(yml_path.exists());

    let props_text = fs::read_to_string(&props_path).unwrap();
    let yml_text = fs::read_to_string(&yml_path).unwrap();

    // User-visible text says Luxurious, never Pumpkin.
    assert!(props_text.contains("Luxurious"));
    assert!(yml_text.contains("Luxurious"));
    assert!(!props_text.to_ascii_lowercase().contains("pumpkin"));
    assert!(!yml_text.to_ascii_lowercase().contains("pumpkin"));

    // Keys in server.properties are in alphabetical order.
    let keys: Vec<&str> = props_text
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .map(|l| l.split('=').next().unwrap())
        .collect();
    let mut sorted_keys = keys.clone();
    sorted_keys.sort_unstable();
    assert_eq!(keys, sorted_keys);

    // Every NOT_SUPPORTED key is present in a fresh server.properties.
    for &(key, _, _) in server_files::NOT_SUPPORTED {
        assert!(keys.contains(&key), "missing NOT_SUPPORTED key `{key}`");
    }

    // No warnings on a clean fresh start.
    assert!(
        logs.iter()
            .all(|(lvl, _)| *lvl != tracing::Level::WARN && *lvl != tracing::Level::ERROR),
        "unexpected warnings on fresh start: {logs:?}"
    );

    // Vanilla defaults.
    assert_eq!(config.basic.default_difficulty, Difficulty::Easy);
    assert_eq!(config.basic.default_gamemode, GameMode::Survival);
    assert!(!config.basic.accepts_transfers);
    assert!(!config.basic.scrub_ips);
    assert!(config.basic.allow_chat_reports);
    assert_eq!(config.basic.default_level_name, "world");
    assert_eq!(config.basic.spawn_protection, 16);
    assert_eq!(config.basic.max_chained_neighbor_updates, 1_000_000);
    assert_eq!(config.basic.initial_enabled_packs, vec!["vanilla"]);
    assert!(config.basic.initial_disabled_packs.is_empty());
    assert_eq!(
        config.advanced.networking.java.address,
        "0.0.0.0:25565".parse::<SocketAddr>().unwrap()
    );
    assert_eq!(config.advanced.networking.java.max_players, 20);
    assert_eq!(config.advanced.networking.java.view_distance.get(), 10);
    assert_eq!(
        config.advanced.networking.java.simulation_distance.get(),
        10
    );
    assert_eq!(config.advanced.networking.java.motd, "A Minecraft Server");
    assert!(config.advanced.networking.java.building_tools.pca_sync);
    assert!(config.advanced.networking.java.building_tools.servux);
    assert!(yml_text.contains("pca-sync: true"));
    assert!(yml_text.contains("servux: true"));
    assert!(config.advanced.networking.java.compression.enabled);
    assert_eq!(
        config.advanced.networking.java.compression.info.threshold,
        256
    );
    assert_eq!(config.advanced.world.regions.mode, RegionMode::Regions);
    assert_eq!(config.advanced.world.regions.driver_threads, 0);
    assert_eq!(config.advanced.world.autosave_ticks, 6000);
    assert!(!config.advanced.networking.bedrock.enabled);
    assert_eq!(
        config.advanced.networking.bedrock.nethernet.address.port(),
        19132
    );
}

#[test]
fn vanilla_file_with_changed_values() {
    let dir = tempfile::tempdir().unwrap();
    let props = "\
server-ip=127.0.0.1
server-port=25570
enable-query=true
query.port=25571
online-mode=false
max-players=50
view-distance=12
simulation-distance=6
motd=Custom Vanilla Server
difficulty=hard
gamemode=creative
force-gamemode=true
hardcore=true
level-name=my_world
level-seed=-123456
white-list=true
enforce-whitelist=true
spawn-protection=0
allow-flight=true
op-permission-level=2
network-compression-threshold=-1
resource-pack=https\\://example.com/pack.zip
resource-pack-sha1=0123456789abcdef0123456789abcdef01234567
resource-pack-prompt=Please accept
require-resource-pack=true
max-chained-neighbor-updates=-1
accepts-transfers=true
prevent-proxy-connections=true
log-ips=false
initial-enabled-packs=vanilla, minecart_improvements
initial-disabled-packs=trade_rebalance
broadcast-console-to-ops=false
management-server-enabled=true
management-server-host=127.0.0.1
management-server-port=25590
management-server-secret=secret_management_value_1234567890123456
management-server-allowed-origins=https\\://a.example, https\\://b.example
status-heartbeat-interval=30
pvp=false
allow-nether=false
bug-report-link=https\\://bugs.example.com
enable-rcon=true
rcon.password=super_secret_rcon_pass
";
    fs::write(dir.path().join("server.properties"), props).unwrap();

    let (config, logs) = with_captured_logs(|| server_files::load(dir.path()));

    assert_eq!(
        config.advanced.networking.java.address,
        "127.0.0.1:25570".parse::<SocketAddr>().unwrap()
    );
    assert!(config.advanced.networking.query.enabled);
    assert_eq!(
        config.advanced.networking.query.address,
        "127.0.0.1:25571".parse::<SocketAddr>().unwrap()
    );
    assert!(!config.advanced.networking.java.online_mode);
    // enforce-secure-profile defaults to true, but online-mode=false disables allow_chat_reports safely.
    assert!(!config.basic.allow_chat_reports);
    assert_eq!(config.advanced.networking.java.max_players, 50);
    assert_eq!(config.advanced.networking.java.view_distance.get(), 12);
    assert_eq!(config.advanced.networking.java.simulation_distance.get(), 6);
    assert_eq!(
        config.advanced.networking.java.motd,
        "Custom Vanilla Server"
    );
    assert_eq!(config.basic.default_difficulty, Difficulty::Hard);
    assert_eq!(config.basic.default_gamemode, GameMode::Creative);
    assert!(config.basic.force_gamemode);
    assert!(config.basic.hardcore);
    assert_eq!(config.basic.default_level_name, "my_world");
    assert!(config.basic.white_list);
    assert!(config.basic.enforce_whitelist);
    assert_eq!(config.basic.spawn_protection, 0);
    assert!(config.basic.allow_flight);
    assert_eq!(config.basic.op_permission_level, PermissionLvl::Two);
    assert!(!config.advanced.networking.java.compression.enabled);
    assert!(config.advanced.resource_pack.java.enabled);
    assert_eq!(
        config.advanced.resource_pack.java.url,
        "https://example.com/pack.zip"
    );
    assert_eq!(
        config.advanced.resource_pack.java.sha1,
        "0123456789abcdef0123456789abcdef01234567"
    );
    assert_eq!(
        config.advanced.resource_pack.java.prompt_message,
        "Please accept"
    );
    assert!(config.advanced.resource_pack.java.force);
    assert_eq!(config.basic.max_chained_neighbor_updates, -1);
    assert!(config.basic.accepts_transfers);
    assert!(
        config
            .advanced
            .networking
            .java
            .authentication
            .prevent_proxy_connections
    );
    assert!(config.basic.scrub_ips);
    assert_eq!(
        config.basic.initial_enabled_packs,
        vec!["vanilla", "minecart_improvements"]
    );
    assert_eq!(config.basic.initial_disabled_packs, vec!["trade_rebalance"]);
    assert!(!config.advanced.commands.broadcast_console_to_ops);
    assert!(config.advanced.networking.management.enabled);
    assert_eq!(
        config.advanced.networking.management.address,
        "127.0.0.1:25590".parse::<SocketAddr>().unwrap()
    );
    assert_eq!(
        config.advanced.networking.management.secret,
        "secret_management_value_1234567890123456"
    );
    assert_eq!(
        config.advanced.networking.management.allowed_origins,
        vec!["https://a.example", "https://b.example"]
    );
    assert_eq!(
        config
            .advanced
            .networking
            .management
            .status_heartbeat_interval,
        30
    );
    assert!(!config.advanced.pvp.enabled);
    assert!(!config.basic.allow_nether);
    assert_eq!(
        config.advanced.server_links.bug_report,
        "https://bugs.example.com"
    );

    // Unsupported keys that differ from vanilla defaults log a warn, and secrets are never logged.
    assert!(
        logs.iter()
            .any(|(lvl, msg)| { *lvl == tracing::Level::WARN && msg.contains("enable-rcon") })
    );
    assert!(
        logs.iter()
            .any(|(lvl, msg)| { *lvl == tracing::Level::WARN && msg.contains("rcon.password") })
    );
    for (_, msg) in &logs {
        assert!(!msg.contains("super_secret_rcon_pass"));
        assert!(!msg.contains("secret_management_value_1234567890123456"));
    }
}

#[test]
fn comments_unknown_keys_and_crlf_kept_and_missing_keys_appended() {
    let dir = tempfile::tempdir().unwrap();
    let original_props = "# Keep this hash comment\r\n! Keep this bang comment\r\ncustom-unknown-key=preserve_me\r\nserver-port=25580\r\n";
    let original_yml = "# Owner note\r\nregions:\r\n  mode: global\r\n";

    let props_path = dir.path().join("server.properties");
    let yml_path = dir.path().join("luxurious.yml");
    fs::write(&props_path, original_props).unwrap();
    fs::write(&yml_path, original_yml).unwrap();

    let config = server_files::load(dir.path());
    assert_eq!(config.advanced.networking.java.address.port(), 25580);
    assert_eq!(config.advanced.world.regions.mode, RegionMode::Global);

    let updated_props = fs::read_to_string(&props_path).unwrap();
    assert!(updated_props.starts_with(original_props));
    assert!(updated_props.contains("view-distance=10\r\n"));
    assert!(updated_props.contains("motd=A Minecraft Server\r\n"));
    assert!(!updated_props.contains("server-port=25565"));

    let updated_yml = fs::read_to_string(&yml_path).unwrap();
    assert!(updated_yml.contains("# Owner note\r\n"));
    assert!(updated_yml.contains("  mode: global\r\n"));
    assert!(updated_yml.contains("  threads: 0\r\n"));
    assert!(updated_yml.contains("bedrock:\r\n"));
    assert!(updated_yml.contains("advanced:\r\n"));
}

#[test]
fn escapes_and_motd_with_section_signs() {
    let dir = tempfile::tempdir().unwrap();
    let props = concat!(
        "  motd : \\u00A7aLuxurious \\u00A7lServer\\n§bLine\\: 2\\=\\#\\\\ \\\n",
        "    continued\n",
        "level-name : my\\=world\\:1\n",
        "resource-pack=https\\://example.com/a\\:b.zip\n",
    );
    fs::write(dir.path().join("server.properties"), props).unwrap();

    let config = server_files::load(dir.path());
    assert_eq!(
        config.advanced.networking.java.motd,
        "§aLuxurious §lServer\n§bLine: 2=#\\ continued"
    );
    assert_eq!(config.basic.default_level_name, "my=world:1");
    assert_eq!(
        config.advanced.resource_pack.java.url,
        "https://example.com/a:b.zip"
    );
}

#[test]
fn yml_errors_warn_with_line_numbers_and_keep_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let yml = "\
regions:
  mode: invalid_mode
  threads: not_a_number
this line has no colon
building-tools:
  protocol: \"unclosed quote
bedrock:
  enabled: true
  port: 19133
advanced:
  unknown.made.up.path: 42
";
    fs::write(dir.path().join("luxurious.yml"), yml).unwrap();

    let (config, logs) = with_captured_logs(|| server_files::load(dir.path()));

    // Broken options keep defaults; valid options are applied.
    assert_eq!(config.advanced.world.regions.mode, RegionMode::Regions);
    assert_eq!(config.advanced.world.regions.driver_threads, 0);
    assert_eq!(
        config.advanced.networking.java.building_tools.protocol,
        PlacementProtocol::V2
    );
    assert!(config.advanced.networking.bedrock.enabled);
    assert_eq!(
        config.advanced.networking.bedrock.nethernet.address.port(),
        19133
    );

    let warns: Vec<&str> = logs
        .iter()
        .filter(|(lvl, _)| *lvl == tracing::Level::WARN)
        .map(|(_, msg)| msg.as_str())
        .collect();
    assert!(
        warns.iter().any(|m| m.contains("luxurious.yml:2:")),
        "expected line 2 warning in {warns:?}"
    );
    assert!(
        warns.iter().any(|m| m.contains("luxurious.yml:3:")),
        "expected line 3 warning in {warns:?}"
    );
    assert!(
        warns.iter().any(|m| m.contains("luxurious.yml:4:")),
        "expected line 4 warning in {warns:?}"
    );
    assert!(
        warns.iter().any(|m| m.contains("luxurious.yml:6:")),
        "expected line 6 warning in {warns:?}"
    );
    assert!(
        warns
            .iter()
            .any(|m| m.contains("luxurious.yml:11:") && m.contains("unknown.made.up.path")),
        "expected line 11 unknown advanced path warning in {warns:?}"
    );
}

#[test]
fn advanced_wins_over_server_properties_and_yml() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("server.properties"),
        "view-distance=8\nmotd=From Properties\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("luxurious.yml"),
        "\
regions:
  threads: 2
limits:
  packets-per-second: 500
advanced:
  networking.java.view_distance: 14
  networking.java.motd: \"From Advanced\"
  networking.java.compression.level: 6
  world.regions.driver_threads: 7
  networking.java.packet_limiter.max_packet_rate: 900
",
    )
    .unwrap();

    let config = server_files::load(dir.path());
    assert_eq!(config.advanced.networking.java.view_distance.get(), 14);
    assert_eq!(config.advanced.networking.java.motd, "From Advanced");
    assert_eq!(config.advanced.networking.java.compression.info.level, 6);
    assert_eq!(config.advanced.world.regions.driver_threads, 7);
    assert_eq!(
        config
            .advanced
            .networking
            .java
            .packet_limiter
            .max_packet_rate,
        900.0
    );
}

#[test]
fn migration_of_example_luxurious_toml_gives_equal_config_and_renames() {
    let example_toml = include_str!("fixtures/luxurious_1_0.toml");

    let old_dir = tempfile::tempdir().unwrap();
    fs::write(old_dir.path().join("luxurious.toml"), example_toml).unwrap();
    let expected = PumpkinConfig::load(old_dir.path());

    let new_dir = tempfile::tempdir().unwrap();
    fs::write(new_dir.path().join("luxurious.toml"), example_toml).unwrap();
    let migrated = server_files::load(new_dir.path());

    assert!(!new_dir.path().join("luxurious.toml").exists());
    assert!(new_dir.path().join("luxurious.toml.old").exists());
    assert!(new_dir.path().join("server.properties").exists());
    assert!(new_dir.path().join("luxurious.yml").exists());

    let mut expected_val = toml::Value::try_from(&expected).unwrap();
    let mut migrated_val = toml::Value::try_from(&migrated).unwrap();
    if expected_val.get("seed").and_then(toml::Value::as_str) != Some("") {
        expected_val.as_table_mut().unwrap().remove("seed");
        migrated_val.as_table_mut().unwrap().remove("seed");
    }
    assert_eq!(migrated_val, expected_val);

    // Second start changes neither generated file.
    let props_before = fs::read_to_string(new_dir.path().join("server.properties")).unwrap();
    let yml_before = fs::read_to_string(new_dir.path().join("luxurious.yml")).unwrap();
    let second = server_files::load(new_dir.path());
    assert_eq!(
        fs::read_to_string(new_dir.path().join("server.properties")).unwrap(),
        props_before
    );
    assert_eq!(
        fs::read_to_string(new_dir.path().join("luxurious.yml")).unwrap(),
        yml_before
    );
    // The old file has no seed, so level-seed stays empty (a random one per start).
    assert!(props_before.lines().any(|line| line == "level-seed="));
    let mut second_val = toml::Value::try_from(&second).unwrap();
    second_val.as_table_mut().unwrap().remove("seed");
    migrated_val.as_table_mut().unwrap().remove("seed");
    assert_eq!(second_val, migrated_val);
}

#[test]
fn migration_with_many_changed_values() {
    let toml_source = r#"
seed = "-42"
default_difficulty = "Hard"
op_permission_level = 3
allow_nether = false
allow_end = false
hardcore = true
tps = 15.0
default_gamemode = "Adventure"
force_gamemode = true
scrub_ips = false
favicon_path = "custom-icon.png"
default_level_name = "survival_realm"
allow_chat_reports = false
white_list = true
enforce_whitelist = true
accepts_transfers = false
allow_flight = true
spawn_protection = 4
max_chained_neighbor_updates = 50000
initial_enabled_packs = ["vanilla", "minecart_improvements"]
initial_disabled_packs = ["trade_rebalance"]

[logging]
level = "debug"
file = "custom.log"

[resource_pack.java]
enabled = true
url = "https://example.com/rp.zip"
sha1 = "abcdef0123456789abcdef0123456789abcdef01"
prompt_message = "Required pack"
force = true

[world]
autosave_ticks = 1200
allow_outdated_chunks = true

[world.chunk]
type = "anvil"

[world.chunk.compression]
algorithm = "ZLib"
level = 3

[world.regions]
mode = "global"
driver_threads = 4
section_shift = 4

[networking.query]
enabled = true
address = "127.0.0.1:25568"

[networking.management]
enabled = true
address = "127.0.0.1:25589"
secret = "0123456789abcdef0123456789abcdef01234567"
allowed_origins = ["https://admin.example.com"]
status_heartbeat_interval = 15

[networking.proxy]
enabled = true

[networking.proxy.velocity]
enabled = true
secret = "velocity_shared_secret"

[networking.java]
address = "127.0.0.1:25566"
online_mode = false
encryption = false
max_players = 75
view_distance = 14
simulation_distance = 9
motd = "§aMigrated Server"

[networking.java.compression]
enabled = false
threshold = 512
level = 7

[networking.java.packet_limiter]
enabled = true
max_packet_rate = 1250.0
burst_capacity = 2500.0

[networking.java.building_tools]
accurate_placement = false
paste_without_updates = false
pca_sync = false
servux = false
protocol = "v3"

[networking.bedrock]
enabled = true
max_players = 100

[networking.bedrock.nethernet]
address = "127.0.0.1:19135"

[commands]
log_console = false
broadcast_console_to_ops = false

[commands.overrides.tp]
enabled = false

[chat.anti_spam]
enabled = false

[pvp]
enabled = false

[plugins]
enabled = false
allowed_permissions = ["fs:read"]

[update_checker]
enabled = true
url = "https://updates.example.com/latest.json"

[optimizations]
hopper_sleeping = false
"#;

    let old_dir = tempfile::tempdir().unwrap();
    fs::write(old_dir.path().join("luxurious.toml"), toml_source).unwrap();
    let expected = PumpkinConfig::load(old_dir.path());

    let new_dir = tempfile::tempdir().unwrap();
    fs::write(new_dir.path().join("luxurious.toml"), toml_source).unwrap();
    let migrated = server_files::load(new_dir.path());

    assert!(!new_dir.path().join("luxurious.toml").exists());
    assert!(new_dir.path().join("luxurious.toml.old").exists());
    assert!(new_dir.path().join("server.properties").exists());
    assert!(new_dir.path().join("luxurious.yml").exists());

    assert_eq!(
        toml::Value::try_from(&migrated).unwrap(),
        toml::Value::try_from(&expected).unwrap()
    );
}

#[test]
fn broken_toml_is_never_renamed_or_overwritten() {
    for broken in [
        "default_level_name = \"kids\"\ntps = \"sixty\"\n",
        "default_level_name = \"kids\"\ndefault_gamemode = Creative\n",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let toml_path = dir.path().join("luxurious.toml");
        fs::write(&toml_path, broken).unwrap();

        let config = server_files::load(dir.path());

        assert_eq!(config.basic.default_level_name, "kids");
        assert!(toml_path.exists());
        assert_eq!(fs::read_to_string(&toml_path).unwrap(), broken);
        assert!(!dir.path().join("luxurious.toml.old").exists());
        assert!(!dir.path().join("server.properties").exists());
        assert!(!dir.path().join("luxurious.yml").exists());
    }
}

#[test]
fn second_start_changes_no_file() {
    let dir = tempfile::tempdir().unwrap();
    let first = server_files::load(dir.path());

    let props_before = fs::read(dir.path().join("server.properties")).unwrap();
    let yml_before = fs::read(dir.path().join("luxurious.yml")).unwrap();

    let second = server_files::load(dir.path());

    assert_eq!(
        fs::read(dir.path().join("server.properties")).unwrap(),
        props_before
    );
    assert_eq!(
        fs::read(dir.path().join("luxurious.yml")).unwrap(),
        yml_before
    );
    let mut first_val = toml::Value::try_from(&first).unwrap();
    let mut second_val = toml::Value::try_from(&second).unwrap();
    if first_val.get("seed").and_then(toml::Value::as_str) != Some("") {
        first_val.as_table_mut().unwrap().remove("seed");
        second_val.as_table_mut().unwrap().remove("seed");
    }
    assert_eq!(first_val, second_val);
}

#[test]
fn new_files_win_when_legacy_toml_also_exists() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("luxurious.toml"),
        "[networking.java]\nmotd = \"From Legacy Toml\"\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("server.properties"),
        "motd=From New Files\n",
    )
    .unwrap();

    let (config, logs) = with_captured_logs(|| server_files::load(dir.path()));

    assert_eq!(config.advanced.networking.java.motd, "From New Files");
    assert!(dir.path().join("luxurious.toml").exists());
    assert!(!dir.path().join("luxurious.toml.old").exists());
    assert_eq!(
        logs.iter()
            .filter(|(lvl, msg)| *lvl == tracing::Level::WARN && msg.contains("luxurious.toml"))
            .count(),
        1,
        "expected exactly one warning about luxurious.toml: {logs:?}"
    );
}
