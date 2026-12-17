use std::fs;

use pumpkin_config::{LoadConfiguration, PumpkinConfig};
use pumpkin_util::GameMode;

#[test]
fn missing_values_are_written_without_resetting_explicit_settings()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("pumpkin-config-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&dir)?;
    let path = dir.join("luxurious.toml");
    fs::write(
        &path,
        "default_gamemode = \"Creative\"\nforce_gamemode = true\naccepts-transfers = false\n[telemetry]\nenabled = false\n",
    )?;

    let config = PumpkinConfig::load(&dir);
    let saved = fs::read_to_string(&path)?;
    fs::remove_dir_all(&dir)?;

    assert_eq!(config.basic.default_gamemode, GameMode::Creative);
    assert!(config.basic.force_gamemode);
    assert!(!config.basic.accepts_transfers);
    let reloaded: PumpkinConfig = toml::from_str(&saved)?;
    assert_eq!(reloaded.basic.default_gamemode, GameMode::Creative);
    assert!(reloaded.basic.force_gamemode);
    assert!(!reloaded.basic.accepts_transfers);
    assert!(!saved.contains("telemetry"));
    assert!(saved.contains("default_level_name"));
    Ok(())
}

#[test]
fn invalid_values_do_not_reset_other_fields_in_the_same_table()
-> Result<(), Box<dyn std::error::Error>> {
    let source = r#"
default_gamemode = "Creative"
force_gamemode = true
default_difficulty = "Invalid"
difficulty = peaceful

[networking.java]
max_players = "six"
motd = "Family server"
view_distance = 8

[networking.java.compression]
level = "invalid"
threshold = 512

[logging]
file = latest.log
level = "debug"

[world.chunk]
type = "anvil"

[world.chunk.compression]
algorithm = "ZLib"
level = "six"

[telemetry]
enabled = "yes"
interval_secs = 600
"#;
    let dir = std::env::temp_dir().join(format!("pumpkin-config-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&dir)?;
    let path = dir.join("luxurious.toml");
    fs::write(&path, source)?;
    let config = PumpkinConfig::load(&dir);
    let unchanged = fs::read_to_string(&path)?;
    fs::remove_dir_all(&dir)?;

    assert_eq!(config.basic.default_gamemode, GameMode::Creative);
    assert!(config.basic.force_gamemode);
    assert_eq!(
        config.basic.default_difficulty,
        pumpkin_util::Difficulty::Normal
    );
    assert_eq!(config.advanced.networking.java.motd, "Family server");
    assert_eq!(config.advanced.networking.java.view_distance.get(), 8);
    assert_eq!(config.advanced.networking.java.max_players, 20);
    assert_eq!(config.advanced.networking.java.compression.info.level, 4);
    assert_eq!(
        config.advanced.networking.java.compression.info.threshold,
        512
    );
    assert_eq!(config.advanced.logging.level, "debug");
    let pumpkin_config::chunk::ChunkConfig::Anvil(anvil) = config.advanced.world.chunk else {
        return Err("the valid Anvil storage format should be retained".into());
    };
    assert_eq!(anvil.compression.level, 6);
    assert!(matches!(
        anvil.compression.algorithm,
        pumpkin_config::chunk::Compression::ZLib
    ));
    assert_eq!(unchanged, source);
    Ok(())
}

#[test]
fn old_config_name_is_read_but_not_changed() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("pumpkin-config-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&dir)?;
    let old = dir.join("pumpkin.toml");
    let source = "default_gamemode = \"Creative\"
[telemetry]
enabled = false
";
    fs::write(&old, source)?;

    let config = PumpkinConfig::load(&dir);
    let old_after = fs::read_to_string(&old)?;
    let new_created = dir.join("luxurious.toml").exists();
    fs::remove_dir_all(&dir)?;

    assert_eq!(config.basic.default_gamemode, GameMode::Creative);
    assert_eq!(old_after, source);
    assert!(!new_created);
    Ok(())
}

#[test]
fn new_config_name_wins_over_the_old_one() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("pumpkin-config-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&dir)?;
    fs::write(
        dir.join("pumpkin.toml"),
        "default_gamemode = \"Creative\"
",
    )?;
    fs::write(
        dir.join("luxurious.toml"),
        "default_gamemode = \"Adventure\"
",
    )?;

    let config = PumpkinConfig::load(&dir);
    let old_after = fs::read_to_string(dir.join("pumpkin.toml"))?;
    fs::remove_dir_all(&dir)?;

    assert_eq!(config.basic.default_gamemode, GameMode::Adventure);
    assert_eq!(
        old_after,
        "default_gamemode = \"Creative\"
"
    );
    Ok(())
}

#[test]
fn a_new_install_creates_the_new_config_name() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("pumpkin-config-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&dir)?;

    let _ = PumpkinConfig::load(&dir);
    let new_created = dir.join("luxurious.toml").exists();
    let old_created = dir.join("pumpkin.toml").exists();
    fs::remove_dir_all(&dir)?;

    assert!(new_created);
    assert!(!old_created);
    Ok(())
}

/// Vanilla `server.properties` `max-chained-neighbor-updates`: default 1000000, the vanilla
/// spelling and ours both read, a negative value kept (no limit).
#[test]
fn max_chained_neighbor_updates_reads_the_vanilla_key() -> Result<(), Box<dyn std::error::Error>> {
    for (line, expected) in [
        ("", 1_000_000),
        ("max-chained-neighbor-updates = 64\n", 64),
        ("max_chained_neighbor_updates = -1\n", -1),
    ] {
        let dir = std::env::temp_dir().join(format!("pumpkin-config-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir)?;
        fs::write(dir.join("luxurious.toml"), line)?;
        let config = PumpkinConfig::load(&dir);
        let saved = fs::read_to_string(dir.join("luxurious.toml"))?;
        fs::remove_dir_all(&dir)?;
        assert_eq!(
            config.basic.max_chained_neighbor_updates, expected,
            "{line:?}"
        );
        let reloaded: PumpkinConfig = toml::from_str(&saved)?;
        assert_eq!(reloaded.basic.max_chained_neighbor_updates, expected);
    }
    Ok(())
}

fn load_source(source: &str) -> Result<(PumpkinConfig, String), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("luxurious.toml");
    fs::write(&path, source)?;
    let config = PumpkinConfig::load(dir.path());
    Ok((config, fs::read_to_string(&path)?))
}

/// The keys an older complete file has and this version does not write cause neither an error
/// nor a rewrite, whatever is in them.
#[test]
fn removed_settings_of_an_old_file_are_ignored() -> Result<(), Box<dyn std::error::Error>> {
    let current = toml::to_string(&PumpkinConfig::default())?;
    for telemetry in [
        "enabled = true\nendpoint = \"https://telemetry.pumpkinmc.org/v1/heartbeat\"\ninterval_secs = 300\npublic = false\n",
        "enabled = \"yes\"\ninterval_secs = -1\n",
    ] {
        let old = format!("tps = 20.0\n{current}\n[telemetry]\n{telemetry}");
        let (config, saved) = load_source(&old)?;
        assert_eq!(config.basic.game_speed_warning(), None);
        assert_eq!(saved, old);
    }
    Ok(())
}

#[test]
fn tps_is_not_written_but_still_read() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let config = PumpkinConfig::load(dir.path());
    let generated = fs::read_to_string(dir.path().join("luxurious.toml"))?;
    assert!((config.basic.tps - 20.0).abs() < f32::EPSILON);
    assert!(!generated.lines().any(|line| line.starts_with("tps")));

    // An owner's other value stays in the file and is reported.
    let (config, saved) = load_source("tps = 40.0\n")?;
    assert!((config.basic.tps - 40.0).abs() < f32::EPSILON);
    assert!(saved.contains("tps = 40.0"));
    let warning = config.basic.game_speed_warning().ok_or("no warning")?;
    assert!(warning.contains("40") && warning.contains("/tick rate"));
    Ok(())
}

#[test]
fn only_the_upstream_bug_report_link_is_dropped() -> Result<(), Box<dyn std::error::Error>> {
    for (url, expected) in [
        ("https://github.com/Pumpkin-MC/Pumpkin/issues", ""),
        ("https://example.com/bugs", "https://example.com/bugs"),
        ("", ""),
    ] {
        let (config, _) = load_source(&format!("[server_links]\nbug_report = \"{url}\"\n"))?;
        assert_eq!(config.advanced.server_links.bug_report, expected);
    }
    Ok(())
}

#[test]
fn a_file_with_its_own_values_keeps_them() -> Result<(), Box<dyn std::error::Error>> {
    let (config, saved) = load_source(
        "[networking.java]\nmax_players = 1000\nview_distance = 16\nsimulation_distance = 16\nmotd = \"mine\"\n[networking.bedrock]\nenabled = true\n[update_checker]\nenabled = true\n",
    )?;
    let reloaded: PumpkinConfig = toml::from_str(&saved)?;
    for config in [&config, &reloaded] {
        let networking = &config.advanced.networking;
        assert_eq!(networking.java.max_players, 1000);
        assert_eq!(networking.java.view_distance.get(), 16);
        assert_eq!(networking.java.simulation_distance.get(), 16);
        assert_eq!(networking.java.motd, "mine");
        assert!(networking.bedrock.enabled);
        // Enabled by an upstream file, but without an address there is nothing to ask.
        assert!(config.advanced.update_checker.enabled);
        assert_eq!(config.advanced.update_checker.check_url(), None);
    }
    Ok(())
}
