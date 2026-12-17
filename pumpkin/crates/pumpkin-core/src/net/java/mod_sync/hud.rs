//! Servux HUD metadata protocol (`servux:hud_metadata`, versions 2 and 3).

use std::sync::Arc;

use pumpkin_data::dimension::Dimension;
use pumpkin_data::entity::MobCategory;
use pumpkin_nbt::{COMPOUND_ID, END_ID, compound::NbtCompound, tag::NbtTag};
use pumpkin_protocol::codec::var_int::VarInt;
use pumpkin_protocol::java::client::play::CCustomPayload;
use pumpkin_protocol::ser::{NetworkReadExt, NetworkWriteExt};
use pumpkin_util::permission::PermissionLvl;

use super::{
    SERVUX_BRAND, SERVUX_V3_PROTOCOL, decode_nbt, decode_servux_compressed_nbt, encode_nbt,
    encode_servux_compressed_nbt,
};
use crate::entity::player::Player;
use crate::net::java::JavaClient;
use crate::server::Server;
use crate::server::regions::stats;
use crate::world::World;

pub const CHANNEL: &str = "servux:hud_metadata";

pub const PACKET_S2C_METADATA: i32 = 1;
pub const PACKET_C2S_METADATA_REQUEST: i32 = 2;
pub const PACKET_S2C_SPAWN_DATA: i32 = 3;
pub const PACKET_C2S_SPAWN_DATA_REQUEST: i32 = 4;
pub const PACKET_S2C_WEATHER_TICK: i32 = 5;
pub const PACKET_C2S_RECIPE_MANAGER_REQUEST: i32 = 6;
pub const PACKET_S2C_DATA_LOGGER_TICK: i32 = 7;
pub const PACKET_C2S_DATA_LOGGER_REQUEST: i32 = 8;
pub const PACKET_C2S_UNREGISTER_REPLY: i32 = 9;

const HUD_INTERVAL_TICKS: u64 = 20;
const MOB_CAP_CHUNK_AREA: i32 = 17 * 17;
const MAX_C2S_NBT_BYTES: usize = 64 * 1024;

#[derive(Default)]
pub struct HudState {
    pub subscribed_version: Option<i32>,
    pub log_tps: bool,
    pub log_mob_caps: bool,
    pub last_tick: u64,
    pub last_weather: Option<(bool, bool)>,
}

impl HudState {
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.subscribed_version.is_some()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ClientPacket {
    MetadataRequest { version: Option<i32> },
    SpawnDataRequest,
    DataLoggerRequest { tps: bool, mob_caps: bool },
    Unregister,
    Ignored,
}

/// Returns the Servux `hud_metadata` version for a client's Minecraft protocol number.
#[must_use]
pub const fn version_for_protocol(protocol: i32) -> i32 {
    if protocol < SERVUX_V3_PROTOCOL { 2 } else { 3 }
}

/// Encodes a Servux HUD packet: metadata is always vanilla network NBT, while other packets use
/// vanilla NBT in v2 and compressed `ServuxDataByteBuf` in v3.
#[must_use]
pub fn encode_hud_packet(
    packet_type: i32,
    nbt: &NbtCompound,
    servux_version: i32,
    protocol: i32,
) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    out.write_var_int(&VarInt(packet_type)).ok()?;
    if packet_type == PACKET_S2C_METADATA || servux_version < 3 {
        out.extend_from_slice(&encode_nbt(nbt, protocol));
    } else {
        out.extend_from_slice(&encode_servux_compressed_nbt(nbt)?);
    }
    Some(out)
}

/// Decodes a C2S `servux:hud_metadata` payload.
#[must_use]
pub fn decode_c2s(mut data: &[u8], protocol: i32) -> Option<ClientPacket> {
    let packet_type = data.get_var_int().ok()?.0;
    match packet_type {
        PACKET_C2S_METADATA_REQUEST => {
            let nbt = decode_nbt(&mut data, protocol)?;
            Some(ClientPacket::MetadataRequest {
                version: nbt.get_int("version"),
            })
        }
        PACKET_C2S_SPAWN_DATA_REQUEST => Some(ClientPacket::SpawnDataRequest),
        PACKET_C2S_DATA_LOGGER_REQUEST => {
            let nbt = decode_v2_or_v3_nbt(&mut data, protocol)?;
            let tps = nbt.get_bool("tps").unwrap_or(false);
            let mob_caps = nbt.get_bool("mob_caps").unwrap_or(false);
            Some(ClientPacket::DataLoggerRequest { tps, mob_caps })
        }
        PACKET_C2S_UNREGISTER_REPLY => Some(ClientPacket::Unregister),
        PACKET_C2S_RECIPE_MANAGER_REQUEST => Some(ClientPacket::Ignored),
        _ => Some(ClientPacket::Ignored),
    }
}

/// Auto-detects v2 vanilla NBT vs v3 length-prefixed compressed NBT.
fn decode_v2_or_v3_nbt(data: &mut &[u8], protocol: i32) -> Option<NbtCompound> {
    let first = *data.first()?;
    if first == COMPOUND_ID || (data.len() == 1 && first == END_ID) {
        decode_nbt(data, protocol)
    } else {
        decode_servux_compressed_nbt(data, MAX_C2S_NBT_BYTES)
    }
}

/// Sends HUD metadata when the client registers `servux:hud_metadata`.
pub fn on_register_channel(client: &JavaClient, server: &Server, player: &Player) {
    if !server.advanced_config.networking.java.building_tools.servux {
        return;
    }
    let protocol = client.client_protocol();
    let version = version_for_protocol(protocol);
    send_metadata(client, server, player, version, protocol);
}

/// Handles an incoming `servux:hud_metadata` payload on the player's tick thread.
pub fn handle_payload(client: &JavaClient, server: &Server, player: &Arc<Player>, data: &[u8]) {
    if !server.advanced_config.networking.java.building_tools.servux {
        return;
    }
    let protocol = client.client_protocol();
    let Some(packet) = decode_c2s(data, protocol) else {
        return;
    };

    match packet {
        ClientPacket::MetadataRequest { version } => {
            let negotiated = match version {
                Some(2) => 2,
                Some(v) if v >= 3 => 3,
                _ => version_for_protocol(protocol),
            };
            {
                let mut guard = client.lock_mod_sync();
                guard.hud.subscribed_version = Some(negotiated);
                guard.hud.last_weather = None;
                client.refresh_mod_sync_active(&guard)
            };
            send_metadata(client, server, player, negotiated, protocol);
            send_weather(client, server, player, negotiated, protocol, true);
        }
        ClientPacket::SpawnDataRequest => {
            let Some(version) = client.lock_mod_sync().hud.subscribed_version else {
                return;
            };
            if !client.allow_mod_sync_request() {
                return;
            }
            send_spawn_data(client, server, player, version, protocol);
        }
        ClientPacket::DataLoggerRequest { tps, mob_caps } => {
            let mut guard = client.lock_mod_sync();
            if guard.hud.subscribed_version.is_none() {
                return;
            }
            guard.hud.log_tps = tps;
            guard.hud.log_mob_caps = mob_caps;
        }
        ClientPacket::Unregister => {
            let mut guard = client.lock_mod_sync();
            guard.hud = HudState::default();
            client.refresh_mod_sync_active(&guard);
        }
        ClientPacket::Ignored => {}
    }
}

/// Periodic 20-tick HUD update for changing weather and subscribed data loggers.
pub fn tick(client: &JavaClient, server: &Server, player: &Player, tick: u64) {
    if !server.advanced_config.networking.java.building_tools.servux {
        return;
    }
    let (version, log_tps, log_mob_caps) = {
        let mut guard = client.lock_mod_sync();
        let Some(version) = guard.hud.subscribed_version else {
            return;
        };
        if tick.saturating_sub(guard.hud.last_tick) < HUD_INTERVAL_TICKS {
            return;
        }
        guard.hud.last_tick = tick;
        (version, guard.hud.log_tps, guard.hud.log_mob_caps)
    };

    let protocol = client.client_protocol();
    send_weather(client, server, player, version, protocol, false);

    if log_tps || log_mob_caps {
        let mut payload_nbt = NbtCompound::new();
        if log_tps {
            payload_nbt.put_compound("tps", build_tps_tag(server));
        }
        if log_mob_caps {
            let world = player.world();
            payload_nbt.put_compound("mob_caps", build_mob_caps_tag(&world));
        }
        if !payload_nbt.is_empty()
            && let Some(bytes) =
                encode_hud_packet(PACKET_S2C_DATA_LOGGER_TICK, &payload_nbt, version, protocol)
        {
            client.try_send_packet(&CCustomPayload::new(CHANNEL, &bytes));
        }
    }
}

/// Also used when a v2 `servux:structures` client sends `PACKET_C2S_REQUEST_SPAWN_METADATA`.
pub fn send_spawn_data_for_player(client: &JavaClient, server: &Server, player: &Player) {
    let protocol = client.client_protocol();
    let version = client
        .lock_mod_sync()
        .hud
        .subscribed_version
        .unwrap_or_else(|| version_for_protocol(protocol));
    send_spawn_data(client, server, player, version, protocol);
}

fn overworld_or_player_world(server: &Server, player: &Player) -> Arc<World> {
    server
        .worlds
        .load()
        .iter()
        .find(|w| w.dimension == Dimension::OVERWORLD)
        .cloned()
        .unwrap_or_else(|| player.world())
}

fn build_world_spawn_tags(target: &mut NbtCompound, server: &Server, player: &Player) {
    let world = overworld_or_player_world(server, player);
    let (spawn_pos, _, _) = world.get_spawn_location();
    target.put_string("spawnDimension", world.dimension.minecraft_name.to_string());
    target.put_int("spawnPosX", spawn_pos.0.x);
    target.put_int("spawnPosY", spawn_pos.0.y);
    target.put_int("spawnPosZ", spawn_pos.0.z);
    target.put_int("spawnChunkRadius", 0);
    if player.permission_lvl.load() >= PermissionLvl::Two {
        let seed = i64::from_ne_bytes(world.level.seed.0.to_ne_bytes());
        target.put_long("worldSeed", seed);
    }
}

fn send_metadata(
    client: &JavaClient,
    server: &Server,
    player: &Player,
    servux_version: i32,
    protocol: i32,
) {
    let mut nbt = NbtCompound::new();
    nbt.put_string("name", "hud_data".to_string());
    nbt.put_string("id", CHANNEL.to_string());
    nbt.put_int("version", servux_version);
    nbt.put_string("servux", SERVUX_BRAND.to_string());

    let mut loggers = NbtCompound::new();
    loggers.put_bool("tps", true);
    loggers.put_bool("mob_caps", true);
    nbt.put_compound("Loggers", loggers);

    build_world_spawn_tags(&mut nbt, server, player);

    if let Some(bytes) = encode_hud_packet(PACKET_S2C_METADATA, &nbt, servux_version, protocol) {
        client.try_send_packet(&CCustomPayload::new(CHANNEL, &bytes));
    }
}

fn send_spawn_data(
    client: &JavaClient,
    server: &Server,
    player: &Player,
    servux_version: i32,
    protocol: i32,
) {
    let mut nbt = NbtCompound::new();
    nbt.put_string("id", CHANNEL.to_string());
    nbt.put_string("servux", SERVUX_BRAND.to_string());
    build_world_spawn_tags(&mut nbt, server, player);

    if let Some(bytes) = encode_hud_packet(PACKET_S2C_SPAWN_DATA, &nbt, servux_version, protocol) {
        client.try_send_packet(&CCustomPayload::new(CHANNEL, &bytes));
    }
}

fn send_weather(
    client: &JavaClient,
    server: &Server,
    player: &Player,
    servux_version: i32,
    protocol: i32,
    force: bool,
) {
    let world = overworld_or_player_world(server, player);
    let (raining, thundering, rain_time, thunder_time, clear_time) = {
        let weather = world
            .weather
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (
            weather.raining,
            weather.thundering,
            weather.rain_time,
            weather.thunder_time,
            weather.clear_weather_time,
        )
    };
    if force {
        let mut guard = client.lock_mod_sync();
        guard.hud.last_weather = Some((raining, thundering));
    } else {
        let mut guard = client.lock_mod_sync();
        if guard.hud.last_weather == Some((raining, thundering)) {
            return;
        }
        guard.hud.last_weather = Some((raining, thundering));
    }

    let mut nbt = NbtCompound::new();
    nbt.put_string("id", CHANNEL.to_string());
    nbt.put_string("servux", SERVUX_BRAND.to_string());
    nbt.put_bool("isRaining", raining);
    nbt.put_bool("isThundering", thundering);
    if raining && rain_time > -1 {
        nbt.put_int("SetRaining", rain_time);
    }
    if thundering && thunder_time > -1 {
        nbt.put_int("SetThundering", thunder_time);
    }
    if clear_time > -1 {
        nbt.put_int("SetClear", clear_time);
    }

    if let Some(bytes) = encode_hud_packet(PACKET_S2C_WEATHER_TICK, &nbt, servux_version, protocol)
    {
        client.try_send_packet(&CCustomPayload::new(CHANNEL, &bytes));
    }
}

fn build_tps_tag(server: &Server) -> NbtCompound {
    let numbers = stats::calling_region().map_or_else(
        || stats::g_numbers(server),
        |region| stats::region_numbers(server, &region),
    );
    let frozen = !server.tick_rate_manager.runs_normally();
    let mut tag = NbtCompound::new();
    tag.put_double("mspt", numbers.mspt);
    tag.put_double("tps", numbers.tps);
    tag.put_long("sprintTicks", 0);
    tag.put_bool("frozen", frozen);
    tag.put_bool("sprinting", false);
    tag.put_bool("stepping", false);
    tag
}

fn build_mob_caps_tag(world: &World) -> NbtCompound {
    let spawn_state = world.spawn_state.load();
    let chunks = spawn_state.spawnable_chunk_count();
    let world_age = world
        .level_time
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .world_age;

    let mut caps = Vec::with_capacity(MobCategory::SPAWNING_CATEGORIES.len() + 1);
    for category in MobCategory::SPAWNING_CATEGORIES
        .iter()
        .copied()
        .chain(std::iter::once(&MobCategory::MISC))
    {
        let current = spawn_state.mob_category_counts.count(category);
        let cap = category.max.saturating_mul(chunks) / MOB_CAP_CHUNK_AREA;
        let mut entry = NbtCompound::new();
        entry.put_int("current", current);
        entry.put_int("cap", cap);
        caps.push(NbtTag::Compound(entry));
    }

    let cap_count = i32::try_from(caps.len()).unwrap_or(0);
    let mut dim_data = NbtCompound::new();
    dim_data.put_int("cap_count", cap_count);
    dim_data.put_list("cap_data", caps);
    dim_data.put_long("WorldTick", world_age);

    let mut outer = NbtCompound::new();
    outer.put_compound(world.dimension.minecraft_name, dim_data);
    outer
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_v2_and_v3_hud_packets() {
        let mut nbt = NbtCompound::new();
        nbt.put_string("id", CHANNEL.to_string());
        nbt.put_bool("isRaining", true);
        nbt.put_bool("isThundering", false);

        // v2 uses plain NBT
        let v2 = encode_hud_packet(PACKET_S2C_WEATHER_TICK, &nbt, 2, 772).unwrap();
        let mut slice = v2.as_slice();
        assert_eq!(slice.get_var_int().unwrap().0, PACKET_S2C_WEATHER_TICK);
        let decoded = decode_nbt(&mut slice, 772).unwrap();
        assert_eq!(decoded.get_bool("isRaining"), Some(true));

        // v3 uses compressed ServuxDataByteBuf
        let v3 = encode_hud_packet(PACKET_S2C_WEATHER_TICK, &nbt, 3, 774).unwrap();
        let mut slice = v3.as_slice();
        assert_eq!(slice.get_var_int().unwrap().0, PACKET_S2C_WEATHER_TICK);
        let decoded = decode_servux_compressed_nbt(&mut slice, MAX_C2S_NBT_BYTES).unwrap();
        assert_eq!(decoded.get_bool("isRaining"), Some(true));

        // Metadata is always plain NBT even in v3
        let mut meta = NbtCompound::new();
        meta.put_int("version", 3);
        let meta_bytes = encode_hud_packet(PACKET_S2C_METADATA, &meta, 3, 774).unwrap();
        let mut slice = meta_bytes.as_slice();
        assert_eq!(slice.get_var_int().unwrap().0, PACKET_S2C_METADATA);
        let decoded = decode_nbt(&mut slice, 774).unwrap();
        assert_eq!(decoded.get_int("version"), Some(3));
    }

    #[test]
    fn decode_c2s_v2_v3_and_truncated() {
        // Metadata request
        let mut req_nbt = NbtCompound::new();
        req_nbt.put_int("version", 3);
        let mut req = Vec::new();
        req.write_var_int(&VarInt(PACKET_C2S_METADATA_REQUEST))
            .unwrap();
        req.extend_from_slice(&encode_nbt(&req_nbt, 774));
        assert_eq!(
            decode_c2s(&req, 774),
            Some(ClientPacket::MetadataRequest { version: Some(3) })
        );

        // Data logger request in v2 (plain NBT) and v3 (compressed NBT)
        let mut log_nbt = NbtCompound::new();
        log_nbt.put_bool("tps", true);
        log_nbt.put_bool("mob_caps", false);

        let v2_log = encode_hud_packet(PACKET_C2S_DATA_LOGGER_REQUEST, &log_nbt, 2, 772).unwrap();
        assert_eq!(
            decode_c2s(&v2_log, 772),
            Some(ClientPacket::DataLoggerRequest {
                tps: true,
                mob_caps: false,
            })
        );

        let v3_log = encode_hud_packet(PACKET_C2S_DATA_LOGGER_REQUEST, &log_nbt, 3, 774).unwrap();
        assert_eq!(
            decode_c2s(&v3_log, 774),
            Some(ClientPacket::DataLoggerRequest {
                tps: true,
                mob_caps: false,
            })
        );

        // Truncated / empty
        assert_eq!(decode_c2s(&[], 774), None);
        assert_eq!(decode_c2s(&v3_log[..3], 774), None);
    }
}
