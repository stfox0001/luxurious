use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use pumpkin_config::{AdvancedConfiguration, BasicConfiguration};
use pumpkin_data::{dimension::Dimension, packet::CURRENT_MC_VERSION, translation};
use pumpkin_protocol::packet::MultiVersionJavaPacket;
use pumpkin_protocol::ser::NetworkReadExt;
use pumpkin_protocol::{ConnectionState, RawPacket, java::packet_decoder::TCPNetworkDecoder};
use pumpkin_util::GameMode;
use pumpkin_util::math::vector3::Vector3;
use rustc_hash::FxHashSet;
use tokio::io::DuplexStream;
use uuid::Uuid;

use super::*;
use crate::command::CommandSender;
use crate::command::errors::command_syntax_error::CommandSyntaxError;
use crate::data::VanillaData;
use crate::net::java::JavaClient;
use crate::net::java::pending::PendingConnection;
use crate::net::{ClientPlatform, GameProfile, PacketRateLimiter, PlayerConfig};
use crate::server::Server;

pub type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Ends a read of everything queued so far. No real packet has this id.
const MARKER: i32 = i32::MAX;

/// A server with an overworld and a nether.
pub async fn server(folder: &tempfile::TempDir) -> Result<Arc<Server>, Box<dyn std::error::Error>> {
    let basic = BasicConfiguration {
        default_level_name: folder.path().to_string_lossy().into_owned(),
        allow_end: false,
        ..Default::default()
    };
    let mut advanced = AdvancedConfiguration::default();
    // Pinned: this test means the global tick, not the default regions mode.
    advanced.world.regions.mode = pumpkin_config::world::RegionMode::Global;
    advanced.networking.bedrock.online_mode = false;
    Ok(Server::new(basic, advanced, VanillaData::default(), Vec::new()).await?)
}

pub async fn shutdown(server: &Server) {
    for world in server.worlds.load().iter() {
        world.level.shutdown().await;
    }
}

fn scoreboard(world: &World) -> pumpkin_inventory::packet_lock::PacketGuard<'_, Scoreboard> {
    world
        .scoreboard
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Runs a command as the console from `world`, like `/execute in` does.
pub fn run(
    server: &Arc<Server>,
    world: &Arc<World>,
    input: &str,
) -> Result<i32, CommandSyntaxError> {
    let source = CommandSender::Console
        .into_source(server)
        .with_world(world.clone());
    server
        .command_dispatcher
        .load()
        .execute_input(input, &source)
}

fn objective(name: &str) -> ScoreboardObjective {
    ScoreboardObjective::new(
        name,
        TextComponent::text(name.to_string()),
        RenderType::Integer,
        None,
        "dummy",
    )
}

fn team(name: &str, players: &[&str]) -> Team {
    Team {
        options: 0,
        players: players.iter().map(ToString::to_string).collect(),
        ..Team::new(name.to_string())
    }
}

/// A Java player `player<id>` that joined a world, and what its client receives.
struct Client {
    player: Arc<Player>,
    packets: TCPNetworkDecoder<DuplexStream>,
}

impl Client {
    fn join(server: &Arc<Server>, world: &Arc<World>, id: u8) -> Result<Self, String> {
        let client = Self::admit(server, world, id)?;
        client.player.send_initial_scoreboard();
        Ok(client)
    }

    /// The player is in the world, but its client was told nothing yet.
    fn admit(server: &Arc<Server>, world: &Arc<World>, id: u8) -> Result<Self, String> {
        let (transport, peer) = tokio::io::duplex(1 << 16);
        let (read, write) = tokio::io::split(transport);
        let pending = PendingConnection::from_transport(
            Box::new(read),
            Box::new(write),
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            id.into(),
            PacketRateLimiter::new(false, 0.0, 0.0),
            Arc::downgrade(server),
        );
        let profile = GameProfile {
            id: Uuid::from_u128(id.into()),
            name: format!("player{id}"),
            properties: arc_swap::ArcSwap::default(),
            profile_actions: None,
        };
        let mut client =
            JavaClient::from_pending(pending, profile.clone(), PlayerConfig::default());
        client.connection_state.store(ConnectionState::Play);
        client.start_outgoing_packet_task();
        let player = Arc::new(Player::new(
            Arc::new(ClientPlatform::Java(client)),
            profile,
            PlayerConfig::default(),
            world,
            GameMode::Survival,
        ));
        if !server.admit_player(world, &player) {
            return Err("the server did not admit the player".to_string());
        }
        Ok(Self {
            player,
            packets: TCPNetworkDecoder::new(peer),
        })
    }

    /// The packets queued for the client since the last call.
    async fn received(&mut self) -> Result<Vec<RawPacket>, Box<dyn std::error::Error>> {
        let java = self.player.client.java().ok_or("a Java client")?;
        java.try_enqueue_raw_packet_direct(MARKER, &[]);
        let mut packets = Vec::new();
        loop {
            let next = self.packets.get_raw_packet();
            let packet = tokio::time::timeout(Duration::from_secs(10), next).await??;
            if packet.id == MARKER {
                return Ok(packets);
            }
            packets.push(packet);
        }
    }

    /// The teams the client was told about since the last call: the name and the method.
    async fn team_changes(&mut self) -> Result<Vec<(String, u8)>, Box<dyn std::error::Error>> {
        let mut changes = Vec::new();
        for packet in self.received().await? {
            if packet.id == CSetPlayerTeam::to_id(CURRENT_MC_VERSION) {
                let mut payload = &packet.payload[..];
                changes.push((payload.get_str()?.into(), payload.get_u8()?));
            }
        }
        Ok(changes)
    }
}

/// The objectives and teams a vanilla client holds, from the packets it got. A second
/// objective of a name makes the client throw and disconnect, and it drops a change to an
/// objective or a team it does not know.
#[derive(Default)]
struct ClientScoreboard {
    objectives: FxHashSet<String>,
    teams: FxHashSet<String>,
}

impl ClientScoreboard {
    fn apply(&mut self, packets: &[RawPacket]) -> TestResult {
        const ADD_OBJECTIVE: u8 = Mode::Add as u8;
        const REMOVE_OBJECTIVE: u8 = Mode::Remove as u8;
        const CREATE_TEAM: u8 = TeamMethod::Create as u8;
        const REMOVE_TEAM: u8 = TeamMethod::Remove as u8;
        for packet in packets {
            let mut payload = &packet.payload[..];
            let conflict = if packet.id == CUpdateObjectives::to_id(CURRENT_MC_VERSION) {
                let name = payload.get_str()?.into_string();
                match payload.get_u8()? {
                    ADD_OBJECTIVE => !self.objectives.insert(name.clone()),
                    REMOVE_OBJECTIVE => !self.objectives.remove(&name),
                    _ => !self.objectives.contains(&name),
                }
                .then(|| format!("objective {name}"))
            } else if packet.id == CSetPlayerTeam::to_id(CURRENT_MC_VERSION) {
                let name = payload.get_str()?.into_string();
                match payload.get_u8()? {
                    CREATE_TEAM => !self.teams.insert(name.clone()),
                    REMOVE_TEAM => !self.teams.remove(&name),
                    _ => !self.teams.contains(&name),
                }
                .then(|| format!("team {name}"))
            } else if packet.id == CUpdateScore::to_id(CURRENT_MC_VERSION) {
                payload.get_str()?;
                let name = payload.get_str()?.into_string();
                (!self.objectives.contains(&name)).then(|| format!("score of objective {name}"))
            } else {
                None
            };
            if let Some(conflict) = conflict {
                return Err(format!("the client does not fit a packet for {conflict}").into());
            }
        }
        Ok(())
    }
}

#[tokio::test]
async fn a_team_made_in_the_overworld_holds_its_player_in_the_nether() -> TestResult {
    let folder = tempfile::tempdir()?;
    let server = server(&folder).await?;
    let worlds = server.worlds.load();
    let [overworld, nether] = &worlds[..] else {
        return Err("an overworld and a nether".into());
    };
    let traveller = Client::join(&server, overworld, 1)?;
    let mut watcher = Client::join(&server, nether, 2)?;
    watcher.team_changes().await?;

    for input in [
        "team add red",
        "team modify red color red",
        "team join red player1",
    ] {
        run(&server, overworld, input).map_err(|error| error.message.get_text())?;
    }
    // A player in the nether learns the team too, so it shows player1 in red.
    let red = |method: TeamMethod| ("red".to_string(), method as u8);
    assert_eq!(
        watcher.team_changes().await?,
        [
            red(TeamMethod::Create),
            red(TeamMethod::Update),
            red(TeamMethod::AddPlayers),
        ]
    );

    let position = Vector3::new(0.5, 100.0, 0.5);
    let player = &traveller.player;
    player
        .teleport_world(nether.clone(), position, None, None)
        .await;
    let team = player
        .get_team()
        .ok_or("player1 has no team in the nether")?;
    assert_eq!(
        (team.name.as_str(), team.color),
        ("red", Some(NamedColor::Red))
    );
    shutdown(&server).await;
    Ok(())
}

#[tokio::test]
async fn changes_while_a_player_joins_reach_the_client_once() -> TestResult {
    let folder = tempfile::tempdir()?;
    let server = server(&folder).await?;
    let worlds = server.worlds.load();
    let world = worlds.first().ok_or("an overworld")?;
    let mut joining = Client::admit(&server, world, 1)?;
    let player = joining.player.clone();

    scoreboard(world).add_team(world, team("red", &[]));
    let mut own = Scoreboard::default();
    own.add_team(&player, team("blue", &[]));
    own.add_objective(&player, objective("kills"));
    own.add_objective(&player, objective("deaths"));
    own.set_display_objective(&player, ScoreboardDisplaySlot::Sidebar, Some("kills"));
    let java = player.as_java().ok_or("a Java client")?;
    java.set_scoreboard(Some(own.clone()));
    assert!(joining.received().await?.is_empty());

    player.send_initial_scoreboard();
    let mut client = ClientScoreboard::default();
    client.apply(&joining.received().await?)?;
    assert!(client.teams.contains("blue") && client.objectives.contains("kills"));
    // A later change goes out on its own.
    own.set_display_objective(&player, ScoreboardDisplaySlot::List, Some("deaths"));
    client.apply(&joining.received().await?)?;
    assert!(client.objectives.contains("deaths"));
    scoreboard(world).add_team(world, team("green", &[]));
    let green = ("green".to_string(), TeamMethod::Create as u8);
    assert_eq!(joining.team_changes().await?, [green]);
    shutdown(&server).await;
    Ok(())
}

#[tokio::test]
async fn packets_after_a_change_of_world_fit_what_the_client_holds() -> TestResult {
    let folder = tempfile::tempdir()?;
    let server = server(&folder).await?;
    let worlds = server.worlds.load();
    let [overworld, nether] = &worlds[..] else {
        return Err("an overworld and a nether".into());
    };
    let mut traveller = Client::join(&server, overworld, 1)?;
    scoreboard(overworld).add_objective(overworld, objective("kills"));
    scoreboard(overworld).add_team(overworld, team("red", &["player1"]));
    scoreboard(nether).add_team(nether, team("blue", &[]));
    let mut client = ClientScoreboard::default();
    client.apply(&traveller.received().await?)?;

    let position = Vector3::new(0.5, 100.0, 0.5);
    let player = &traveller.player;
    player
        .teleport_world(nether.clone(), position, None, None)
        .await;
    // As in vanilla, a change of world sends no scoreboard packet.
    let ids = [
        CUpdateObjectives::to_id(CURRENT_MC_VERSION),
        CDisplayObjective::to_id(CURRENT_MC_VERSION),
        CUpdateScore::to_id(CURRENT_MC_VERSION),
        CResetScore::to_id(CURRENT_MC_VERSION),
        CSetPlayerTeam::to_id(CURRENT_MC_VERSION),
    ];
    let on_change = traveller.received().await?;
    assert!(!on_change.iter().any(|packet| ids.contains(&packet.id)));

    scoreboard(nether).add_objective(nether, objective("kills"));
    scoreboard(nether).add_player_to_team(nether, "blue", "player1".to_string());
    scoreboard(nether).set_score_value(nether, "player1", "kills", 3);
    client.apply(&traveller.received().await?)?;
    shutdown(&server).await;
    Ok(())
}

#[tokio::test]
async fn a_player_between_two_worlds_gets_the_scoreboard_packets() -> TestResult {
    let folder = tempfile::tempdir()?;
    let server = server(&folder).await?;
    let worlds = server.worlds.load();
    let [overworld, nether] = &worlds[..] else {
        return Err("an overworld and a nether".into());
    };
    let mut traveller = Client::join(&server, overworld, 1)?;
    // A change of world takes the player out of the old world's list first. A respawn in
    // another dimension unloads the old chunks before the new world's list has the player.
    let player = &traveller.player;
    overworld
        .remove_player(player, false)
        .await
        .ok_or("player1 is not in the overworld")?;
    scoreboard(nether).add_team(nether, team("red", &[]));
    let created = ("red".to_string(), TeamMethod::Create as u8);
    assert_eq!(traveller.team_changes().await?, [created]);
    shutdown(&server).await;
    Ok(())
}

#[tokio::test]
async fn an_objective_of_another_world_cannot_be_added_again() -> TestResult {
    let folder = tempfile::tempdir()?;
    let server = server(&folder).await?;
    let worlds = server.worlds.load();
    let [overworld, nether] = &worlds[..] else {
        return Err("an overworld and a nether".into());
    };
    let add = "scoreboard objectives add kills dummy";
    run(&server, overworld, add).map_err(|error| error.message.get_text())?;
    let Err(error) = run(&server, nether, add) else {
        return Err("the nether added a second objective kills".into());
    };
    assert_eq!(
        serde_json::to_value(error.message)?["translate"],
        translation::java::COMMANDS_SCOREBOARD_OBJECTIVES_ADD_DUPLICATE
    );
    shutdown(&server).await;
    Ok(())
}

/// Issue 4973: plugins look players up while they change worlds.
#[tokio::test]
async fn a_player_between_two_worlds_is_found() -> TestResult {
    let folder = tempfile::tempdir()?;
    let server = server(&folder).await?;
    let worlds = server.worlds.load();
    let overworld = worlds.first().ok_or("an overworld")?;
    let traveller = Client::join(&server, overworld, 1)?;
    let player = &traveller.player;
    let id = player.gameprofile.id;
    assert_eq!(server.get_player_count(), 1);
    overworld
        .remove_player(player, false)
        .await
        .ok_or("player1 is not in the overworld")?;
    assert!(server.get_player_by_uuid(id).is_some());
    assert!(server.get_player_by_name("Player1").is_some());
    assert_eq!(server.get_player_count(), 1);

    // One that quits is gone: what it got now would not be saved.
    let leave = server.player_data_storage.begin_leave(id);
    assert!(server.get_player_by_uuid(id).is_none());
    assert!(server.get_player_by_name("player1").is_none());
    assert_eq!(server.get_player_count(), 0);
    drop(leave);
    shutdown(&server).await;
    Ok(())
}

/// Issue 4701: a player that quit in a world a plugin made joins there again.
#[tokio::test]
async fn players_return_to_the_world_of_a_plugin() -> TestResult {
    let folder = tempfile::tempdir()?;
    let server = server(&folder).await?;
    let overworld = server.worlds.load().first().cloned().ok_or("no world")?;
    let sky = Dimension {
        minecraft_name: "test:sky",
        ..Dimension::OVERWORLD
    };
    let twin = server.create_world("twin".to_owned(), Dimension::OVERWORLD);
    let sky = server.create_world("sky".to_owned(), sky);
    for (number, world) in [(1, &overworld), (2, &twin), (3, &sky)] {
        let client = Client::join(&server, world, number)?;
        let player = &client.player;
        *player
            .respawn_point
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(crate::entity::player::RespawnPoint {
                dimension: sky.dimension.clone(),
                position: pumpkin_util::math::position::BlockPos::new(1, 2, 3),
                yaw: 0.0,
                pitch: 0.0,
                force: true,
            });
        server
            .player_data_storage
            .extract_data_and_save_player(player)?;
        let (found, data) = server
            .load_player_world(&player.gameprofile.id)
            .ok_or("no world")?;
        assert_eq!(found.get_world_name(), world.get_world_name());
        let data = data.ok_or("no player data")?;
        player.respawn_point.lock().map_err(|_| "poisoned")?.take();
        crate::entity::NBTStorage::read_nbt_non_mut(player.as_ref(), &data);
        let respawn = player
            .respawn_point
            .lock()
            .map_err(|_| "poisoned")?
            .as_ref()
            .map(|point| point.dimension.minecraft_name);
        assert_eq!(respawn, Some("test:sky"));
    }
    shutdown(&server).await;
    Ok(())
}
