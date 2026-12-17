use std::{net::SocketAddr, sync::Arc, time::Duration};

use pumpkin_core::server::Server;
use pumpkin_data::{
    dimension::Dimension,
    game_rules::{GameRule, GameRuleValue},
    packet::CURRENT_MC_VERSION,
};
use pumpkin_protocol::{
    RawPacket,
    codec::var_int::VarInt,
    java::{
        client::play::{CAwardStats, CCombatDeath, CGameEvent, CRespawn, GameEvent},
        server::play::SClientCommand,
    },
    packet::MultiVersionJavaPacket,
    ser::NetworkReadExt,
};

use crate::bot::HeadlessBot;

const RULE_EVENT_TIMEOUT: Duration = Duration::from_secs(10);

/// The client only skips the death screen when the server tells it about the rule: in the login
/// packet and in a game event whenever the rule changes.
pub async fn run_immediate_respawn_test(
    server: &Arc<Server>,
    addr: SocketAddr,
    summary_lines: &mut Vec<String>,
) -> Result<(), String> {
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    if !world.set_game_rule(&GameRule::ImmediateRespawn, GameRuleValue::Bool(true)) {
        return Err("Could not set immediate_respawn".to_string());
    }
    let mut bot = HeadlessBot::connect_and_join(addr, "RespawnBot").await?;
    if bot.enabled_respawn_screen {
        return Err("The login packet enables the respawn screen despite immediate_respawn".into());
    }

    let player = server
        .get_player_by_name(&bot.name)
        .ok_or("Missing respawn test player")?;
    player.set_permission_lvl(
        server,
        pumpkin_util::PermissionLvl::Four,
        &server.command_dispatcher.load(),
    );
    for enabled in [false, true] {
        server
            .command_dispatcher
            .load()
            .execute_input(
                &format!("gamerule immediate_respawn {enabled}"),
                &player.get_command_source(server),
            )
            .map_err(|err| err.message.get_text())?;
        expect_rule_event(server, &mut bot, enabled).await?;
    }
    world.set_game_rule(&GameRule::ImmediateRespawn, GameRuleValue::Bool(false));
    expect_rule_event(server, &mut bot, false).await?;
    summary_lines.push("[PASS] bot:immediate_respawn_reaches_the_client".to_string());

    // Without the death screen, the client asks to respawn on every tick it is dead.
    let combat_death = CCombatDeath::to_id(CURRENT_MC_VERSION);
    let respawn = CRespawn::to_id(CURRENT_MC_VERSION);
    let stats = CAwardStats::to_id(CURRENT_MC_VERSION);
    // The second death shows that a finished respawn allows the next one.
    for _ in 0..2 {
        player.kill();
        while next_packet(server, &mut bot).await?.id != combat_death {}
        for _ in 0..3 {
            bot.send_packet(&SClientCommand::new(VarInt(
                SClientCommand::PERFORM_RESPAWN,
            )))
            .await?;
        }
        while next_packet(server, &mut bot).await?.id != respawn {}
        for _ in 0..100 {
            server.tick();
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // The answer to this request marks the end of everything the respawn sent.
        bot.send_packet(&SClientCommand::new(VarInt(SClientCommand::REQUEST_STATS)))
            .await?;
        let mut respawns = 1;
        loop {
            let id = next_packet(server, &mut bot).await?.id;
            if id == stats {
                break;
            }
            respawns += u32::from(id == respawn);
        }
        if respawns != 1 || player.living_entity.health.load() <= 0.0 {
            return Err(format!(
                "One death gave {respawns} respawns and {} health",
                player.living_entity.health.load()
            ));
        }
    }
    summary_lines.push("[PASS] bot:repeated_respawn_requests_respawn_once".to_string());
    Ok(())
}

/// Keeps the server ticking until the next packet arrives.
async fn next_packet(server: &Arc<Server>, bot: &mut HeadlessBot) -> Result<RawPacket, String> {
    let packet = bot.next_packet();
    tokio::pin!(packet);
    loop {
        tokio::select! {
            result = &mut packet => return result,
            () = tokio::time::sleep(Duration::from_millis(5)) => server.tick(),
        }
    }
}

/// Waits for the game event that carries the rule.
async fn expect_rule_event(
    server: &Arc<Server>,
    bot: &mut HeadlessBot,
    enabled: bool,
) -> Result<(), String> {
    let game_event = CGameEvent::to_id(CURRENT_MC_VERSION);
    let value = tokio::time::timeout(RULE_EVENT_TIMEOUT, async {
        loop {
            let packet = next_packet(server, bot).await?;
            let mut payload = &packet.payload[..];
            if packet.id == game_event
                && payload.get_u8().map_err(|err| err.to_string())?
                    == GameEvent::EnabledRespawnScreen as u8
            {
                return payload.get_f32_be().map_err(|err| err.to_string());
            }
        }
    })
    .await
    .map_err(|_| format!("immediate_respawn {enabled} was not sent to the client"))??;
    if (value == 1.0) == enabled {
        Ok(())
    } else {
        Err(format!("immediate_respawn {enabled} was sent as {value}"))
    }
}
