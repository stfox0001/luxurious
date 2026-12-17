use std::{
    sync::{Arc, Weak},
    time::{Duration, Instant},
};

use pumpkin_config::world::RegionMode;
use pumpkin_core::{
    PumpkinServer, data::VanillaData, entity::player::Player, net::ClientPlatform, server::Server,
};
use tokio::time::{sleep, timeout};

use crate::{bot::HeadlessBot, harness};

const TIMEOUT: Duration = Duration::from_secs(30);

/// What a connection leaves behind when it is not released: the player and its client.
type Session = (Weak<Player>, Weak<ClientPlatform>);

/// A player that left must be freed with its client (the connection, its buffers, the encoded
/// inventory...). The player owns the client and the inventory sync handler, and both used to
/// hold the player, so no player was ever freed: about 2 MB stayed for each join.
pub async fn run_left_players_freed_test(summary_lines: &mut Vec<String>) -> Result<(), String> {
    for mode in [RegionMode::Global, RegionMode::Regions] {
        let start = Instant::now();
        run(mode).await?;
        summary_lines.push(format!(
            "[PASS] bot:left_players_freed {mode:?} ({}ms)",
            start.elapsed().as_millis()
        ));
    }
    Ok(())
}

async fn run(mode: RegionMode) -> Result<(), String> {
    let temp_dir = tempfile::tempdir()
        .map_err(|err| format!("Failed to create embedded world directory: {err}"))?;
    let (basic_config, mut advanced_config) = harness::test_configs(&temp_dir);
    advanced_config.world.regions.mode = mode;
    advanced_config.networking.java.enabled = false;
    advanced_config.player_data.save_player_data = true;
    let pumpkin_server = PumpkinServer::new(
        basic_config,
        advanced_config,
        VanillaData::default(),
        Vec::new(),
        false,
    )
    .await
    .map_err(|err| format!("Failed to initialize embedded server: {err}"))?;
    let server = pumpkin_server.server.clone();
    harness::prepare_spawn_chunk(&server).await;

    let sessions = async {
        let result = sessions(&server).await;
        server.stop();
        result
    };
    let ((), result) = timeout(TIMEOUT * 4, async {
        tokio::join!(pumpkin_server.start(), sessions)
    })
    .await
    .map_err(|_| format!("The {mode:?} server did not finish"))?;
    result.map_err(|err| format!("{mode:?}: {err}"))
}

async fn sessions(server: &Arc<Server>) -> Result<(), String> {
    let mut left: Vec<Session> = Vec::new();
    // Two at a time, so that each one also sees and forgets another player.
    for round in 0..2u64 {
        let (first, first_task) = harness::connect_embedded(server, round * 2 + 1);
        let (second, second_task) = harness::connect_embedded(server, round * 2 + 2);
        let first = HeadlessBot::join(first.0, first.1, 0, "LeavesFirst").await?;
        let second = HeadlessBot::join(second.0, second.1, 0, "LeavesSecond").await?;
        let players = server.get_all_players();
        if players.len() != 2 {
            return Err(format!("{} players are online, not 2", players.len()));
        }
        left.extend(
            players
                .iter()
                .map(|player| (Arc::downgrade(player), Arc::downgrade(&player.client))),
        );
        drop(players);
        sleep(Duration::from_millis(500)).await;
        drop(first);
        drop(second);
        for task in [first_task, second_task] {
            timeout(TIMEOUT, task)
                .await
                .map_err(|_| "a connection did not end after the disconnect".to_string())?
                .map_err(|err| format!("a connection task failed: {err}"))?;
        }
    }

    // Tasks that ran while the players left may hold one for a moment longer.
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let players = left.iter().filter(|(p, _)| p.strong_count() > 0).count();
        let clients = left.iter().filter(|(_, c)| c.strong_count() > 0).count();
        if players == 0 && clients == 0 {
            return Ok(());
        }
        if Instant::now() > deadline {
            let holders: Vec<_> = left
                .iter()
                .map(|(player, client)| (player.strong_count(), client.strong_count()))
                .collect();
            return Err(format!(
                "{players} players and {clients} clients of {} that left are still held \
                 (strong references: {holders:?})",
                left.len()
            ));
        }
        sleep(Duration::from_millis(20)).await;
    }
}
