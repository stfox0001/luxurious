use std::{
    process::exit,
    sync::{Arc, atomic::Ordering},
    time::Instant,
};

use pumpkin::DedicatedServerOptions;
use pumpkin_config::server_files;
use pumpkin_core::{
    PumpkinServer, SERVER_EXIT_CODE, data::VanillaData, plugin::loader::PluginLoader,
};
use pumpkin_data::packet::CURRENT_MC_VERSION;
use pumpkin_util::text::{TextComponent, color::NamedColor};
use pumpkin_wasm_host::WasmPluginLoader;
use pumpkin_world::{CURRENT_BEDROCK_MC_PROTOCOL, CURRENT_BEDROCK_MC_VERSION};
use tracing::{debug, info, warn};

const CARGO_PKG_VERSION: &str = env!("CARGO_PKG_VERSION");

#[allow(clippy::too_many_lines)]
pub async fn run(options: DedicatedServerOptions) {
    let time = Instant::now();

    let exec_dir = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));

    let config = server_files::load(&exec_dir);

    if options.init_settings {
        crate::console::finished();
        exit(0);
    }

    pumpkin_core::init_logger(&config.advanced);

    pumpkin_core::data::migrate_legacy_player_lists(&exec_dir);

    let vanilla_data = VanillaData::load();

    if let Some(target_arg) = options.convert_world {
        let anvil_default = match &config.advanced.world.chunk {
            pumpkin_config::chunk::ChunkConfig::Anvil(cfg) => cfg.clone(),
            _ => pumpkin_config::chunk::AnvilChunkConfig::default(),
        };
        let Some(target_config) =
            pumpkin_world::chunk::io::converter::parse_chunk_config(&target_arg, anvil_default)
        else {
            tracing::error!(
                "Unknown chunk format '{target_arg}'. Expected 'pump', 'anvil', or 'linear'."
            );
            exit(1);
        };
        let target_format =
            pumpkin_world::chunk::io::converter::RegionFormat::from_config(&target_config);
        let world_dir = exec_dir.join(config.basic.get_world_path());
        info!(
            "Converting world at {} to {} format...",
            world_dir.display(),
            target_format.name()
        );
        if !config.advanced.world.allow_outdated_chunks {
            let outdated = pumpkin_world::chunk::io::converter::find_outdated_chunks(
                &world_dir,
                &target_config,
            );
            if !outdated.is_empty() {
                tracing::error!(
                    "The world has chunks of another game version, nothing in it was changed:"
                );
                for region in outdated {
                    tracing::error!("  {region}");
                }
                exit(1);
            }
        }
        match pumpkin_world::chunk::io::converter::convert_world(&world_dir, &target_config, true) {
            Ok(stats) => {
                info!(
                    "Converted {} region(s) ({} chunk(s)) to {} format in {}ms",
                    stats.regions_converted,
                    stats.chunks_converted,
                    target_format.name(),
                    time.elapsed().as_millis()
                );
                if !stats.unconverted.is_empty() {
                    tracing::error!(
                        "{} chunk(s) could not be converted and stay in their old files",
                        stats.unconverted.len()
                    );
                    exit(1);
                }
                crate::console::finished();
                exit(0);
            }
            Err(err) => {
                tracing::error!("World conversion failed: {err}");
                exit(1);
            }
        }
    }

    info!(
        "{}",
        TextComponent::text(format!(
            "Starting {} {} Java Minecraft (Protocol {}) | {} Bedrock (Protocol {})",
            TextComponent::text("Luxurious")
                .color_named(NamedColor::Gold)
                .to_pretty_console(),
            TextComponent::text(CARGO_PKG_VERSION.to_string())
                .color_named(NamedColor::Green)
                .to_pretty_console(),
            TextComponent::text(CURRENT_MC_VERSION.protocol_version().to_string())
                .color_named(NamedColor::DarkBlue)
                .to_pretty_console(),
            TextComponent::text(CURRENT_BEDROCK_MC_VERSION)
                .color_named(NamedColor::Gold)
                .to_pretty_console(),
            TextComponent::text(CURRENT_BEDROCK_MC_PROTOCOL.to_string())
                .color_named(NamedColor::DarkBlue)
                .to_pretty_console()
        ))
        .to_pretty_console(),
    );

    debug!(
        "Build info: FAMILY: \"{}\", OS: \"{}\", ARCH: \"{}\", BUILD: \"{}\"",
        std::env::consts::FAMILY,
        std::env::consts::OS,
        std::env::consts::ARCH,
        if cfg!(debug_assertions) {
            "Debug"
        } else {
            "Release"
        }
    );
    if cfg!(debug_assertions) {
        warn!(
            "Luxurious is running an unoptimized debug build. Do not use this build for performance testing; run `cargo run --release` or use a release binary."
        );
    }
    if let Some(warning) = config.basic.game_speed_warning() {
        warn!("{warning}");
    }

    // `[world.regions] mode = "regions"` (S9): the plugins share the fair admission, which
    // becomes the core's main token below; a refused section keeps `global`.
    let regions_mode = {
        let regions = &config.advanced.world.regions;
        if regions.mode != pumpkin_config::world::RegionMode::Regions {
            info!("[world.regions] mode = \"global\": one tick per world (set by the config file)");
            false
        } else if let Err(problem) = regions.validate() {
            warn!(
                "[world.regions] mode = \"regions\" (the default) is refused: {problem}. Falling back to mode = \"global\" (one tick per world); fix [world.regions] to get regions."
            );
            false
        } else {
            info!(
                "[world.regions] mode = \"regions\": regions mode (independent region tick loops)"
            );
            true
        }
    };
    // Before the plugin scan (and before the world loads, so a refusal stops nothing): the
    // built-in Paper bridge loads like a plugin file if it has work, and a bridge file that is
    // not wanted (idle, or a build without the bridge) is removed
    if config.advanced.plugins.enabled
        && let Err(error) = pumpkin::paper::prepare(&config.advanced.plugins)
    {
        tracing::error!("{error}");
        exit(1);
    }
    let verify_signatures = config.advanced.plugins.verify_signatures;
    let wasm_loader = Arc::new(if regions_mode {
        WasmPluginLoader::for_regions(verify_signatures)
    } else {
        WasmPluginLoader::new(verify_signatures)
    });
    let native_wit_loader = Arc::new(wasm_loader.native_wit_loader());
    let plugin_loaders: Vec<Arc<dyn PluginLoader>> = vec![wasm_loader.clone(), native_wit_loader];

    let pumpkin_server = PumpkinServer::new(
        config.basic,
        config.advanced,
        vanilla_data,
        plugin_loaders,
        true,
    )
    .await
    .unwrap_or_else(|error| {
        tracing::error!("{error}");
        exit(1);
    });
    if regions_mode && !wasm_loader.install_regions(&pumpkin_server.server.plugin_manager) {
        tracing::error!("[world.regions]: the plugin host's region side was not installed");
    }
    let plugin_wait_time = pumpkin_server.init_plugins().await;

    let time_elapsed = time.elapsed().saturating_sub(plugin_wait_time);

    info!(
        "Started server; took {}",
        TextComponent::text(format!("{}ms", time_elapsed.as_millis()))
            .color_named(NamedColor::Gold)
            .to_pretty_console()
    );
    let advanced_config = &pumpkin_server.server.advanced_config;
    info!(
        "Server is now running. Connect using port: {}{}{}",
        if advanced_config.networking.java.enabled {
            format!(
                "{} {}",
                TextComponent::text("Java Edition:")
                    .color_named(NamedColor::Yellow)
                    .to_pretty_console(),
                TextComponent::text(format!("{}", advanced_config.networking.java.address))
                    .color_named(NamedColor::DarkBlue)
                    .to_pretty_console()
            )
        } else {
            TextComponent::text(String::new()).to_pretty_console()
        },
        if advanced_config.networking.java.enabled && advanced_config.networking.bedrock.enabled {
            " | " // Separator if both are enabled
        } else {
            ""
        },
        if advanced_config.networking.bedrock.enabled {
            format!(
                "{} {}",
                TextComponent::text("Bedrock Edition:")
                    .color_named(NamedColor::Gold)
                    .to_pretty_console(),
                TextComponent::text(format!(
                    "{}",
                    advanced_config.networking.bedrock.nethernet.address
                ))
                .color_named(NamedColor::DarkBlue)
                .to_pretty_console()
            )
        } else {
            TextComponent::text(String::new()).to_pretty_console()
        }
    );

    pumpkin_server.start().await;

    info!(
        "{}",
        TextComponent::text("The server has stopped.")
            .color_named(NamedColor::Red)
            .to_pretty_console()
    );

    exit(SERVER_EXIT_CODE.load(Ordering::Acquire));
}
