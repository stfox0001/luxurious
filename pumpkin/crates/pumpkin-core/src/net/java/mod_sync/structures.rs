//! Servux structures protocol (`servux:structures`, versions 1, 2 and 3).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};

use pumpkin_data::structures::StructureKeys;
use pumpkin_nbt::{compound::NbtCompound, tag::NbtTag};
use pumpkin_protocol::codec::var_int::VarInt;
use pumpkin_protocol::java::client::play::CCustomPayload;
use pumpkin_protocol::ser::{NetworkReadExt, NetworkWriteExt};
use pumpkin_util::math::block_box::BlockBox;
use pumpkin_util::math::vector2::Vector2;
use pumpkin_world::level::ChunkStructureInfo;

use super::{
    SERVUX_BRAND, SERVUX_V3_PROTOCOL, decode_nbt, encode_nbt, encode_servux_compressed_nbt, hud,
    split_packet,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::net::ClientPlatform;
use crate::net::java::JavaClient;
use crate::server::Server;

pub const CHANNEL: &str = "servux:structures";

pub const PACKET_S2C_METADATA: i32 = 1;
pub const PACKET_S2C_STRUCTURE_DATA: i32 = 2;
pub const PACKET_C2S_STRUCTURES_REGISTER: i32 = 3;
pub const PACKET_C2S_STRUCTURES_UNREGISTER: i32 = 4;
pub const PACKET_C2S_REQUEST_SPAWN_METADATA: i32 = 11;

/// Client-side expiry timeout advertised in metadata (ticks).
pub const STRUCTURE_TIMEOUT_TICKS: i32 = 600;
/// Resend in-range structures at least this often so clients do not drop them.
const RESEND_INTERVAL_TICKS: u64 = 300;
/// Poll for newly entered or expired chunks at least every 40 ticks.
const POLL_INTERVAL_TICKS: u64 = 40;
/// Maximum chunks computed per background blocking step.
const MAX_CHUNKS_PER_STEP: usize = 64;
/// Maximum unsplit v1 payload size before splitting into multiple packets.
const MAX_V1_PAYLOAD_BYTES: usize = 900_000;
/// Last Minecraft protocol using Servux structures v1 (1.20.4).
const STRUCTURES_V1_MAX_PROTOCOL: i32 = 765;

#[derive(Default)]
pub struct StructuresState {
    pub subscribed_version: Option<i32>,
    pub dimension: Option<&'static str>,
    pub cached_chunks: HashMap<Vector2<i32>, CachedChunk>,
    pub worker_running: bool,
    pub last_poll_tick: u64,
}

pub struct CachedChunk {
    pub structures: Vec<ChunkStructureInfo>,
    pub last_sent_tick: u64,
}

impl StructuresState {
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.subscribed_version.is_some()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ClientPacket {
    Register { version: Option<i32> },
    Unregister,
    RequestSpawnMetadata,
    Ignored,
}

/// Returns the Servux `structures` protocol version for a client's Minecraft protocol number.
#[must_use]
pub const fn version_for_protocol(protocol: i32) -> i32 {
    if protocol <= STRUCTURES_V1_MAX_PROTOCOL {
        1
    } else if protocol < SERVUX_V3_PROTOCOL {
        2
    } else {
        3
    }
}

/// Encodes `PACKET_S2C_METADATA` for `servux:structures`.
#[must_use]
pub fn encode_metadata(servux_version: i32, protocol: i32) -> Option<Vec<u8>> {
    let mut nbt = NbtCompound::new();
    nbt.put_string("id", CHANNEL.to_string());
    nbt.put_int("version", servux_version);
    nbt.put_int("timeout", STRUCTURE_TIMEOUT_TICKS);
    if servux_version >= 2 {
        nbt.put_string("name", "structure_bounding_boxes".to_string());
        nbt.put_string("servux", SERVUX_BRAND.to_string());
    }

    let mut out = Vec::new();
    out.write_var_int(&VarInt(PACKET_S2C_METADATA)).ok()?;
    out.extend_from_slice(&encode_nbt(&nbt, protocol));
    Some(out)
}

/// Decodes a C2S `servux:structures` payload.
#[must_use]
pub fn decode_c2s(mut data: &[u8], protocol: i32) -> Option<ClientPacket> {
    let packet_type = data.get_var_int().ok()?.0;
    match packet_type {
        PACKET_C2S_STRUCTURES_REGISTER => {
            let nbt = decode_nbt(&mut data, protocol)?;
            Some(ClientPacket::Register {
                version: nbt.get_int("version"),
            })
        }
        PACKET_C2S_STRUCTURES_UNREGISTER => Some(ClientPacket::Unregister),
        PACKET_C2S_REQUEST_SPAWN_METADATA => Some(ClientPacket::RequestSpawnMetadata),
        _ => Some(ClientPacket::Ignored),
    }
}

/// Converts a `StructureKeys` variant's `Debug` `PascalCase` name to `minecraft:<snake_case>`.
#[must_use]
pub fn structure_key_id(key: StructureKeys) -> String {
    let debug = format!("{key:?}");
    let mut out = String::with_capacity("minecraft:".len() + debug.len() + 4);
    out.push_str("minecraft:");
    for (idx, ch) in debug.chars().enumerate() {
        if ch.is_ascii_uppercase() {
            if idx > 0 {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

/// Removes duplicate structures that share both key and overall bounding box.
#[must_use]
pub fn deduplicate_structures<'a>(
    items: impl IntoIterator<Item = &'a ChunkStructureInfo>,
) -> Vec<&'a ChunkStructureInfo> {
    let mut seen: HashSet<(StructureKeys, [i32; 6])> = HashSet::new();
    let mut out = Vec::new();
    for info in items {
        let key = (info.structure, box_array(&info.bounding_box));
        if seen.insert(key) {
            out.push(info);
        }
    }
    out
}

const fn box_array(bb: &BlockBox) -> [i32; 6] {
    [bb.min.x, bb.min.y, bb.min.z, bb.max.x, bb.max.y, bb.max.z]
}

fn structure_to_nbt(info: &ChunkStructureInfo) -> NbtCompound {
    let id = structure_key_id(info.structure);
    let chunk = info.start_chunk.unwrap_or_else(|| {
        Vector2::new(info.bounding_box.min.x >> 4, info.bounding_box.min.z >> 4)
    });

    let children: Vec<NbtTag> = info
        .pieces
        .iter()
        .map(|piece_bb| {
            let mut child = NbtCompound::new();
            child.put_string("id", id.clone());
            child.put("BB", NbtTag::IntArray(box_array(piece_bb).to_vec()));
            NbtTag::Compound(child)
        })
        .collect();

    let mut tag = NbtCompound::new();
    tag.put_string("id", id);
    tag.put_int("ChunkX", chunk.x);
    tag.put_int("ChunkZ", chunk.y);
    tag.put_int("references", 0);
    tag.put_list("Children", children);
    tag
}

/// Encodes deduplicated structures into one or more S2C `servux:structures` payloads.
#[must_use]
pub fn encode_structure_packets(
    structures: &[&ChunkStructureInfo],
    servux_version: i32,
    protocol: i32,
) -> Vec<Vec<u8>> {
    if structures.is_empty() {
        return Vec::new();
    }

    if servux_version <= 1 {
        return encode_v1_packets(structures, protocol, MAX_V1_PAYLOAD_BYTES);
    }

    let list: Vec<NbtTag> = structures
        .iter()
        .map(|info| NbtTag::Compound(structure_to_nbt(info)))
        .collect();
    let mut root = NbtCompound::new();
    root.put_list("Structures", list);

    let raw_payload = if servux_version >= 3 {
        let Some(bytes) = encode_servux_compressed_nbt(&root) else {
            return Vec::new();
        };
        bytes
    } else {
        encode_nbt(&root, protocol)
    };

    let slices = split_packet(&raw_payload);
    let mut packets = Vec::with_capacity(slices.len());
    for slice in slices {
        let mut out = Vec::with_capacity(5 + slice.len());
        if out
            .write_var_int(&VarInt(PACKET_S2C_STRUCTURE_DATA))
            .is_ok()
        {
            out.extend_from_slice(&slice);
            packets.push(out);
        }
    }
    packets
}

/// Splits v1 structure lists into unsplit packets each kept under `max_bytes`.
fn encode_v1_packets(
    structures: &[&ChunkStructureInfo],
    protocol: i32,
    max_bytes: usize,
) -> Vec<Vec<u8>> {
    let mut packets = Vec::new();
    let mut batch: Vec<NbtTag> = Vec::new();

    for info in structures {
        let tag = NbtTag::Compound(structure_to_nbt(info));
        batch.push(tag.clone());
        if let Some(encoded) = encode_v1_single(&batch, protocol)
            && encoded.len() > max_bytes
            && batch.len() > 1
        {
            batch.pop();
            if let Some(prev) = encode_v1_single(&batch, protocol) {
                packets.push(prev);
            }
            batch.clear();
            batch.push(tag);
        }
    }

    if !batch.is_empty()
        && let Some(encoded) = encode_v1_single(&batch, protocol)
    {
        packets.push(encoded);
    }
    packets
}

fn encode_v1_single(list: &[NbtTag], protocol: i32) -> Option<Vec<u8>> {
    let mut root = NbtCompound::new();
    root.put_list("Structures", list.to_vec());
    let mut out = Vec::new();
    out.write_var_int(&VarInt(PACKET_S2C_STRUCTURE_DATA)).ok()?;
    out.extend_from_slice(&encode_nbt(&root, protocol));
    Some(out)
}

/// Called when the client registers `servux:structures` through `minecraft:register`.
pub fn on_register_channel(client: &JavaClient, server: &Server, player: &Player) {
    if !server.advanced_config.networking.java.building_tools.servux {
        return;
    }
    let protocol = client.client_protocol();
    let version = version_for_protocol(protocol);
    if let Some(bytes) = encode_metadata(version, protocol) {
        client.try_send_packet(&CCustomPayload::new(CHANNEL, &bytes));
    }
    // v1 clients never send a register packet; registering the channel subscribes them.
    if version == 1 {
        subscribe(client, server, player, 1);
    }
}

/// Handles an incoming `servux:structures` payload on the player's tick thread.
pub fn handle_payload(client: &JavaClient, server: &Server, player: &Arc<Player>, data: &[u8]) {
    if !server.advanced_config.networking.java.building_tools.servux {
        return;
    }
    let protocol = client.client_protocol();
    let Some(packet) = decode_c2s(data, protocol) else {
        return;
    };

    match packet {
        ClientPacket::Register { version } => {
            let negotiated = match version {
                Some(1) => 1,
                Some(2) => 2,
                Some(v) if v >= 3 => 3,
                _ => version_for_protocol(protocol),
            };
            if let Some(bytes) = encode_metadata(negotiated, protocol) {
                client.try_send_packet(&CCustomPayload::new(CHANNEL, &bytes));
            }
            subscribe(client, server, player, negotiated);
        }
        ClientPacket::Unregister => {
            let mut guard = client.lock_mod_sync();
            guard.structures = StructuresState::default();
            client.refresh_mod_sync_active(&guard);
        }
        ClientPacket::RequestSpawnMetadata => {
            hud::send_spawn_data_for_player(client, server, player);
        }
        ClientPacket::Ignored => {}
    }
}

fn subscribe(client: &JavaClient, server: &Server, player: &Player, version: i32) {
    let world = player.world();
    let dimension = world.dimension.minecraft_name;
    let tick = current_tick(player);
    {
        let mut guard = client.lock_mod_sync();
        guard.structures.subscribed_version = Some(version);
        guard.structures.dimension = Some(dimension);
        guard.structures.cached_chunks.clear();
        guard.structures.last_poll_tick = 0;
        client.refresh_mod_sync_active(&guard)
    };
    drive_sync(client, server, player, tick);
}

/// Periodic structure sync tick (runs every 40 ticks, or immediately on dimension change).
pub fn tick(client: &JavaClient, server: &Server, player: &Player, tick: u64) {
    if !server.advanced_config.networking.java.building_tools.servux {
        return;
    }
    let world = player.world();
    let current_dim = world.dimension.minecraft_name;
    let should_run = {
        let mut guard = client.lock_mod_sync();
        if guard.structures.subscribed_version.is_none() {
            return;
        }
        let dim_changed = guard.structures.dimension != Some(current_dim);
        if dim_changed {
            guard.structures.dimension = Some(current_dim);
            guard.structures.cached_chunks.clear();
            guard.structures.last_poll_tick = tick;
            true
        } else if tick.saturating_sub(guard.structures.last_poll_tick) >= POLL_INTERVAL_TICKS {
            guard.structures.last_poll_tick = tick;
            true
        } else {
            false
        }
    };
    if should_run {
        drive_sync(client, server, player, tick);
    }
}

fn current_tick(player: &Player) -> u64 {
    u64::try_from(
        player
            .tick_counter
            .load(std::sync::atomic::Ordering::Relaxed),
    )
    .unwrap_or(0)
}

fn sync_radius(server: &Server) -> i32 {
    i32::from(server.advanced_config.networking.java.view_distance.get()).clamp(2, 32) + 2
}

fn drive_sync(client: &JavaClient, server: &Server, player: &Player, tick: u64) {
    let world = player.world();
    let dimension = world.dimension.minecraft_name;
    let center = player.get_entity().chunk_pos.load();
    let radius = sync_radius(server);
    let protocol = client.client_protocol();

    let (version, resend_items, missing_chunks, spawn_worker) = {
        let mut guard = client.lock_mod_sync();
        let Some(version) = guard.structures.subscribed_version else {
            return;
        };

        // Forget chunks outside the player's range.
        guard.structures.cached_chunks.retain(|chunk, _| {
            (chunk.x - center.x).abs() <= radius && (chunk.y - center.y).abs() <= radius
        });

        let mut resend = Vec::new();
        for cached in guard.structures.cached_chunks.values_mut() {
            if tick.saturating_sub(cached.last_sent_tick) >= RESEND_INTERVAL_TICKS {
                cached.last_sent_tick = tick;
                resend.extend(cached.structures.iter().cloned());
            }
        }

        let mut missing = Vec::new();
        if !guard.structures.worker_running {
            for dx in -radius..=radius {
                for dz in -radius..=radius {
                    let pos = Vector2::new(center.x + dx, center.y + dz);
                    if !guard.structures.cached_chunks.contains_key(&pos)
                        && world.level.is_chunk_loaded(&pos)
                    {
                        missing.push(pos);
                    }
                }
            }
            if !missing.is_empty() {
                missing.sort_unstable_by_key(|pos| {
                    let rx = i64::from(pos.x - center.x);
                    let rz = i64::from(pos.y - center.y);
                    rx * rx + rz * rz
                });
                missing.truncate(MAX_CHUNKS_PER_STEP);
                guard.structures.worker_running = true;
            }
        }

        let spawn = !missing.is_empty();
        (version, resend, missing, spawn)
    };

    if !resend_items.is_empty() {
        let deduped = deduplicate_structures(&resend_items);
        for packet in encode_structure_packets(&deduped, version, protocol) {
            client.try_send_packet(&CCustomPayload::new(CHANNEL, &packet));
        }
    }

    if !spawn_worker {
        return;
    }

    let weak_player = Weak::clone(&client.player.load());
    let level = Arc::clone(&world.level);

    server.spawn_task(async move {
        let weak_for_blocking = Weak::clone(&weak_player);
        let computed = tokio::task::spawn_blocking(move || {
            let mut results = Vec::with_capacity(missing_chunks.len());
            for chunk_pos in missing_chunks {
                let Some(player) = weak_for_blocking.upgrade() else {
                    break;
                };
                if player.client.closed() {
                    break;
                }
                if let Some(structures) = level.structures_in_chunk(chunk_pos) {
                    results.push((chunk_pos, structures));
                }
            }
            results
        })
        .await
        .unwrap_or_default();

        let Some(player) = weak_player.upgrade() else {
            return;
        };
        let ClientPlatform::Java(client) = player.client.as_ref() else {
            return;
        };
        if client.close_token.is_cancelled() {
            return;
        }

        let to_send = {
            let mut guard = client.lock_mod_sync();
            guard.structures.worker_running = false;
            if guard.structures.subscribed_version != Some(version)
                || guard.structures.dimension != Some(dimension)
            {
                return;
            }
            let mut newly_found = Vec::new();
            for (chunk_pos, structures) in computed {
                newly_found.extend(structures.iter().cloned());
                guard.structures.cached_chunks.insert(
                    chunk_pos,
                    CachedChunk {
                        structures,
                        last_sent_tick: tick,
                    },
                );
            }
            newly_found
        };

        if !to_send.is_empty() {
            let deduped = deduplicate_structures(&to_send);
            for packet in encode_structure_packets(&deduped, version, protocol) {
                client.try_send_packet(&CCustomPayload::new(CHANNEL, &packet));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::java::mod_sync::{
        PacketReassembler, SplitStatus, decode_servux_compressed_nbt,
    };
    use pumpkin_util::math::vector3::Vector3;

    fn sample_structure(key: StructureKeys, x: i32) -> ChunkStructureInfo {
        let bb = BlockBox {
            min: Vector3::new(x, 40, 0),
            max: Vector3::new(x + 20, 60, 20),
        };
        let inner = BlockBox {
            min: Vector3::new(x + 2, 42, 2),
            max: Vector3::new(x + 10, 50, 10),
        };
        ChunkStructureInfo {
            structure: key,
            start_chunk: Some(Vector2::new(x >> 4, 0)),
            bounding_box: bb,
            pieces: vec![bb, inner],
        }
    }

    #[test]
    fn metadata_versions_match_client_generations() {
        assert_eq!(version_for_protocol(763), 1);
        assert_eq!(version_for_protocol(765), 1);
        assert_eq!(version_for_protocol(766), 2);
        assert_eq!(version_for_protocol(773), 2);
        assert_eq!(version_for_protocol(774), 3);

        for (protocol, expected_ver) in [(763, 1), (772, 2), (774, 3)] {
            let bytes = encode_metadata(expected_ver, protocol).unwrap();
            let mut slice = bytes.as_slice();
            assert_eq!(slice.get_var_int().unwrap().0, PACKET_S2C_METADATA);
            let nbt = decode_nbt(&mut slice, protocol).unwrap();
            assert_eq!(nbt.get_int("version"), Some(expected_ver));
            assert_eq!(nbt.get_int("timeout"), Some(STRUCTURE_TIMEOUT_TICKS));
            assert_eq!(nbt.get_string("id"), Some(CHANNEL));
        }
    }

    #[test]
    fn deduplication_keeps_unique_key_and_box() {
        let a1 = sample_structure(StructureKeys::Fortress, 0);
        let a2 = sample_structure(StructureKeys::Fortress, 0);
        let b = sample_structure(StructureKeys::Fortress, 64);
        let c = sample_structure(StructureKeys::SwampHut, 0);

        let all = [a1, a2, b, c];
        let deduped = deduplicate_structures(&all);
        assert_eq!(deduped.len(), 3);
    }

    #[test]
    fn encode_v1_v2_v3_structure_payloads() {
        let s1 = sample_structure(StructureKeys::Fortress, 16);
        let refs = [&s1];

        // v1 (protocol 763, named NBT, unsplit)
        let v1 = encode_structure_packets(&refs, 1, 763);
        assert_eq!(v1.len(), 1);
        let mut slice = v1[0].as_slice();
        assert_eq!(slice.get_var_int().unwrap().0, PACKET_S2C_STRUCTURE_DATA);
        let nbt = decode_nbt(&mut slice, 763).unwrap();
        let list = nbt.get_list("Structures").unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(
            list[0].extract_compound().unwrap().get_string("id"),
            Some("minecraft:fortress")
        );

        // v2 (protocol 772, PacketSplitter + plain unnamed NBT)
        let v2 = encode_structure_packets(&refs, 2, 772);
        let mut reassembler = PacketReassembler::default();
        let mut joined = None;
        for pkt in &v2 {
            let mut s = pkt.as_slice();
            assert_eq!(s.get_var_int().unwrap().0, PACKET_S2C_STRUCTURE_DATA);
            if let SplitStatus::Complete(full) = reassembler.receive(s, 4 * 1024 * 1024) {
                joined = Some(full);
            }
        }
        let full = joined.unwrap();
        let mut full_slice = full.as_slice();
        let nbt = decode_nbt(&mut full_slice, 772).unwrap();
        assert_eq!(nbt.get_list("Structures").unwrap().len(), 1);

        // v3 (protocol 774, PacketSplitter + compressed ServuxDataByteBuf)
        let v3 = encode_structure_packets(&refs, 3, 774);
        let mut reassembler = PacketReassembler::default();
        let mut joined = None;
        for pkt in &v3 {
            let mut s = pkt.as_slice();
            assert_eq!(s.get_var_int().unwrap().0, PACKET_S2C_STRUCTURE_DATA);
            if let SplitStatus::Complete(full) = reassembler.receive(s, 4 * 1024 * 1024) {
                joined = Some(full);
            }
        }
        let full = joined.unwrap();
        let mut full_slice = full.as_slice();
        let nbt = decode_servux_compressed_nbt(&mut full_slice, 4 * 1024 * 1024).unwrap();
        assert_eq!(nbt.get_list("Structures").unwrap().len(), 1);
    }

    #[test]
    fn v1_splits_into_multiple_packets_when_over_limit() {
        let s1 = sample_structure(StructureKeys::Fortress, 0);
        let s2 = sample_structure(StructureKeys::Fortress, 32);
        let s3 = sample_structure(StructureKeys::Fortress, 64);
        let refs = [&s1, &s2, &s3];

        let packets = encode_v1_packets(&refs, 763, 200);
        assert!(packets.len() >= 2);
    }

    #[test]
    fn decode_c2s_register_unregister_and_truncated() {
        let mut reg_nbt = NbtCompound::new();
        reg_nbt.put_int("version", 3);
        let mut buf = Vec::new();
        buf.write_var_int(&VarInt(PACKET_C2S_STRUCTURES_REGISTER))
            .unwrap();
        buf.extend_from_slice(&encode_nbt(&reg_nbt, 774));
        assert_eq!(
            decode_c2s(&buf, 774),
            Some(ClientPacket::Register { version: Some(3) })
        );
        assert_ne!(
            decode_c2s(&buf[..2], 774),
            Some(ClientPacket::Register { version: Some(3) })
        );
        assert_eq!(decode_c2s(&[], 774), None);

        let mut unreg = Vec::new();
        unreg
            .write_var_int(&VarInt(PACKET_C2S_STRUCTURES_UNREGISTER))
            .unwrap();
        assert_eq!(decode_c2s(&unreg, 774), Some(ClientPacket::Unregister));
    }

    #[test]
    fn structure_key_to_minecraft_id() {
        assert_eq!(
            structure_key_id(StructureKeys::Fortress),
            "minecraft:fortress"
        );
        assert_eq!(
            structure_key_id(StructureKeys::SwampHut),
            "minecraft:swamp_hut"
        );
    }
}
