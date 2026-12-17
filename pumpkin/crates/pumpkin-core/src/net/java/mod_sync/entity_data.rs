//! Servux entity and block entity data protocol (`servux:entity_data`, versions 1 and 2).

use std::sync::Arc;

use pumpkin_nbt::compound::NbtCompound;
use pumpkin_protocol::codec::var_int::VarInt;
use pumpkin_protocol::java::client::play::CCustomPayload;
use pumpkin_protocol::ser::{NetworkReadExt, NetworkWriteExt};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::permission::PermissionLvl;

use super::{
    SERVUX_BRAND, SERVUX_V3_PROTOCOL, decode_nbt, encode_nbt, encode_servux_compressed_nbt,
    old_items, owns_chunk, pack_block_pos, unpack_block_pos, within_range,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::net::java::JavaClient;
use crate::server::Server;
use crate::world::World;

pub const CHANNEL: &str = "servux:entity_data";

pub const PACKET_S2C_METADATA: i32 = 1;
pub const PACKET_C2S_METADATA_REQUEST: i32 = 2;
pub const PACKET_C2S_BLOCK_ENTITY_REQUEST: i32 = 3;
pub const PACKET_C2S_ENTITY_REQUEST: i32 = 4;
pub const PACKET_S2C_BLOCK_NBT_RESPONSE_SIMPLE: i32 = 5;
pub const PACKET_S2C_ENTITY_NBT_RESPONSE_SIMPLE: i32 = 6;
pub const PACKET_C2S_UNREGISTER_REPLY: i32 = 7;

#[derive(Default)]
pub struct EntityDataState {
    pub subscribed_version: Option<i32>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ClientPacket {
    MetadataRequest { version: Option<i32> },
    BlockEntityRequest(BlockPos),
    EntityRequest(i32),
    Unregister,
    Ignored,
}

/// Returns the Servux `entity_data` protocol version for a client's Minecraft protocol number.
#[must_use]
pub const fn version_for_protocol(protocol: i32) -> i32 {
    if protocol < SERVUX_V3_PROTOCOL { 1 } else { 2 }
}

/// Encodes `PACKET_S2C_METADATA` for `servux:entity_data`.
#[must_use]
pub fn encode_metadata(servux_version: i32, protocol: i32) -> Option<Vec<u8>> {
    let mut nbt = NbtCompound::new();
    nbt.put_string("name", "entity_data".to_string());
    nbt.put_string("id", CHANNEL.to_string());
    nbt.put_int("version", servux_version);
    nbt.put_string("servux", SERVUX_BRAND.to_string());

    let mut out = Vec::new();
    out.write_var_int(&VarInt(PACKET_S2C_METADATA)).ok()?;
    out.extend_from_slice(&encode_nbt(&nbt, protocol));
    Some(out)
}

/// Encodes `PACKET_S2C_BLOCK_NBT_RESPONSE_SIMPLE`.
#[must_use]
pub fn encode_block_response(
    pos: BlockPos,
    nbt: &NbtCompound,
    servux_version: i32,
    protocol: i32,
) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    out.write_var_int(&VarInt(PACKET_S2C_BLOCK_NBT_RESPONSE_SIMPLE))
        .ok()?;
    out.write_i64_be(pack_block_pos(pos)).ok()?;
    if servux_version >= 2 {
        out.extend_from_slice(&encode_servux_compressed_nbt(nbt)?);
    } else {
        out.extend_from_slice(&encode_nbt(nbt, protocol));
    }
    Some(out)
}

/// Encodes `PACKET_S2C_ENTITY_NBT_RESPONSE_SIMPLE`.
#[must_use]
pub fn encode_entity_response(
    entity_id: i32,
    nbt: &NbtCompound,
    servux_version: i32,
    protocol: i32,
) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    out.write_var_int(&VarInt(PACKET_S2C_ENTITY_NBT_RESPONSE_SIMPLE))
        .ok()?;
    out.write_var_int(&VarInt(entity_id)).ok()?;
    if servux_version >= 2 {
        out.extend_from_slice(&encode_servux_compressed_nbt(nbt)?);
    } else {
        out.extend_from_slice(&encode_nbt(nbt, protocol));
    }
    Some(out)
}

/// Decodes a C2S `servux:entity_data` payload for the given Servux version and client protocol.
#[must_use]
pub fn decode_c2s(mut data: &[u8], servux_version: i32, protocol: i32) -> Option<ClientPacket> {
    let packet_type = data.get_var_int().ok()?.0;
    match packet_type {
        PACKET_C2S_METADATA_REQUEST => {
            let nbt = decode_nbt(&mut data, protocol)?;
            Some(ClientPacket::MetadataRequest {
                version: nbt.get_int("version"),
            })
        }
        PACKET_C2S_BLOCK_ENTITY_REQUEST => {
            if servux_version < 2 {
                let _transaction_id = data.get_var_int().ok()?;
            }
            let packed = data.get_i64_be().ok()?;
            Some(ClientPacket::BlockEntityRequest(unpack_block_pos(packed)))
        }
        PACKET_C2S_ENTITY_REQUEST => {
            if servux_version < 2 {
                let _transaction_id = data.get_var_int().ok()?;
            }
            let entity_id = data.get_var_int().ok()?.0;
            Some(ClientPacket::EntityRequest(entity_id))
        }
        PACKET_C2S_UNREGISTER_REPLY => Some(ClientPacket::Unregister),
        _ => Some(ClientPacket::Ignored),
    }
}

/// Sends `servux:entity_data` metadata when the client registers the channel.
pub fn on_register_channel(client: &JavaClient, server: &Server) {
    if !server.advanced_config.networking.java.building_tools.servux {
        return;
    }
    let protocol = client.client_protocol();
    let version = version_for_protocol(protocol);
    if let Some(bytes) = encode_metadata(version, protocol) {
        client.try_send_packet(&CCustomPayload::new(CHANNEL, &bytes));
    }
}

/// Handles an incoming `servux:entity_data` payload on the player's tick thread.
pub fn handle_payload(client: &JavaClient, server: &Server, player: &Arc<Player>, data: &[u8]) {
    if !server.advanced_config.networking.java.building_tools.servux {
        return;
    }
    let protocol = client.client_protocol();
    let active_version = {
        let guard = client.lock_mod_sync();
        guard
            .entity_data
            .subscribed_version
            .unwrap_or_else(|| version_for_protocol(protocol))
    };

    let Some(packet) = decode_c2s(data, active_version, protocol) else {
        return;
    };

    match packet {
        ClientPacket::MetadataRequest { version } => {
            let negotiated = match version {
                Some(1) => 1,
                Some(v) if v >= 2 => 2,
                _ => version_for_protocol(protocol),
            };
            {
                let mut guard = client.lock_mod_sync();
                guard.entity_data.subscribed_version = Some(negotiated)
            };
            if let Some(bytes) = encode_metadata(negotiated, protocol) {
                client.try_send_packet(&CCustomPayload::new(CHANNEL, &bytes));
            }
        }
        ClientPacket::Unregister => {
            let mut guard = client.lock_mod_sync();
            guard.entity_data.subscribed_version = None;
        }
        ClientPacket::BlockEntityRequest(pos) => {
            let Some(version) = client.lock_mod_sync().entity_data.subscribed_version else {
                return;
            };
            if !client.allow_mod_sync_request() {
                return;
            }
            let world = player.world();
            send_block_entity(client, player, &world, pos, version, protocol);
        }
        ClientPacket::EntityRequest(entity_id) => {
            let Some(version) = client.lock_mod_sync().entity_data.subscribed_version else {
                return;
            };
            if !client.allow_mod_sync_request() {
                return;
            }
            let world = player.world();
            send_entity(client, player, &world, entity_id, version, protocol);
        }
        ClientPacket::Ignored => {}
    }
}

fn send_block_entity(
    client: &JavaClient,
    player: &Player,
    world: &World,
    pos: BlockPos,
    servux_version: i32,
    protocol: i32,
) {
    if !within_range(player.position(), pos.to_centered_f64()) {
        return;
    }
    let chunk = pos.chunk_position();
    if !world.level.is_chunk_loaded(&chunk) || !owns_chunk(world, chunk) {
        return;
    }
    let Some(block_entity) = world.get_block_entity(&pos) else {
        return;
    };
    let mut compound = NbtCompound::new();
    block_entity.write_internal(&mut compound);
    old_items::convert_nbt_for_protocol(&mut compound, protocol);

    if let Some(bytes) = encode_block_response(pos, &compound, servux_version, protocol) {
        client.try_send_packet(&CCustomPayload::new(CHANNEL, &bytes));
    }
}

fn send_entity(
    client: &JavaClient,
    player: &Player,
    world: &World,
    entity_id: i32,
    servux_version: i32,
    protocol: i32,
) {
    let mut compound = NbtCompound::new();
    let target_player = world
        .players
        .load()
        .iter()
        .find(|p| p.entity_id() == entity_id)
        .cloned();
    if let Some(target_player) = target_player {
        if entity_id != player.entity_id() && player.permission_lvl.load() < PermissionLvl::Two {
            return;
        }
        let base = target_player.get_entity();
        if !within_range(player.position(), base.pos.load()) {
            return;
        }
        if !owns_chunk(world, base.chunk_pos.load()) {
            return;
        }
        target_player.write_nbt(&mut compound);
    } else if let Some(entity) = world.get_entity_by_id(entity_id) {
        let base = entity.get_entity();
        if !within_range(player.position(), base.pos.load()) {
            return;
        }
        if !owns_chunk(world, base.chunk_pos.load()) {
            return;
        }
        entity.write_nbt(&mut compound);
    } else {
        return;
    }

    old_items::convert_nbt_for_protocol(&mut compound, protocol);
    if let Some(bytes) = encode_entity_response(entity_id, &compound, servux_version, protocol) {
        client.try_send_packet(&CCustomPayload::new(CHANNEL, &bytes));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::java::mod_sync::decode_servux_compressed_nbt;

    #[test]
    fn encode_and_decode_v1_and_v2_packets() {
        // Metadata v1 (1.21.8) vs v2 (26.3)
        let meta_v1 = encode_metadata(1, 772).unwrap();
        let mut s = meta_v1.as_slice();
        assert_eq!(s.get_var_int().unwrap().0, PACKET_S2C_METADATA);
        let nbt = decode_nbt(&mut s, 772).unwrap();
        assert_eq!(nbt.get_int("version"), Some(1));
        assert_eq!(nbt.get_string("id"), Some(CHANNEL));

        let meta_v2 = encode_metadata(2, 774).unwrap();
        let mut s = meta_v2.as_slice();
        assert_eq!(s.get_var_int().unwrap().0, PACKET_S2C_METADATA);
        let nbt = decode_nbt(&mut s, 774).unwrap();
        assert_eq!(nbt.get_int("version"), Some(2));

        // Block entity response v1 (plain NBT) vs v2 (compressed ServuxDataByteBuf)
        let pos = BlockPos::new(1, 64, -5);
        let mut be = NbtCompound::new();
        be.put_string("id", "minecraft:barrel".to_string());

        let resp_v1 = encode_block_response(pos, &be, 1, 772).unwrap();
        let mut s = resp_v1.as_slice();
        assert_eq!(
            s.get_var_int().unwrap().0,
            PACKET_S2C_BLOCK_NBT_RESPONSE_SIMPLE
        );
        assert_eq!(unpack_block_pos(s.get_i64_be().unwrap()), pos);
        assert_eq!(
            decode_nbt(&mut s, 772).unwrap().get_string("id"),
            Some("minecraft:barrel")
        );

        let resp_v2 = encode_block_response(pos, &be, 2, 774).unwrap();
        let mut s = resp_v2.as_slice();
        assert_eq!(
            s.get_var_int().unwrap().0,
            PACKET_S2C_BLOCK_NBT_RESPONSE_SIMPLE
        );
        assert_eq!(unpack_block_pos(s.get_i64_be().unwrap()), pos);
        assert_eq!(
            decode_servux_compressed_nbt(&mut s, 1024 * 1024)
                .unwrap()
                .get_string("id"),
            Some("minecraft:barrel")
        );

        // Entity response v1 vs v2
        let ent_v1 = encode_entity_response(77, &be, 1, 772).unwrap();
        let mut s = ent_v1.as_slice();
        assert_eq!(
            s.get_var_int().unwrap().0,
            PACKET_S2C_ENTITY_NBT_RESPONSE_SIMPLE
        );
        assert_eq!(s.get_var_int().unwrap().0, 77);
        assert_eq!(
            decode_nbt(&mut s, 772).unwrap().get_string("id"),
            Some("minecraft:barrel")
        );

        let ent_v2 = encode_entity_response(77, &be, 2, 774).unwrap();
        let mut s = ent_v2.as_slice();
        assert_eq!(
            s.get_var_int().unwrap().0,
            PACKET_S2C_ENTITY_NBT_RESPONSE_SIMPLE
        );
        assert_eq!(s.get_var_int().unwrap().0, 77);
        assert_eq!(
            decode_servux_compressed_nbt(&mut s, 1024 * 1024)
                .unwrap()
                .get_string("id"),
            Some("minecraft:barrel")
        );
    }

    #[test]
    fn decode_c2s_v1_v2_and_truncated() {
        let pos = BlockPos::new(5, 70, 9);

        // v1 includes transaction_id before pos / entity_id
        let mut v1_be = Vec::new();
        v1_be
            .write_var_int(&VarInt(PACKET_C2S_BLOCK_ENTITY_REQUEST))
            .unwrap();
        v1_be.write_var_int(&VarInt(12)).unwrap();
        v1_be.write_i64_be(pack_block_pos(pos)).unwrap();
        assert_eq!(
            decode_c2s(&v1_be, 1, 772),
            Some(ClientPacket::BlockEntityRequest(pos))
        );
        assert_eq!(decode_c2s(&v1_be[..v1_be.len() - 1], 1, 772), None);

        // v2 omits transaction_id
        let mut v2_be = Vec::new();
        v2_be
            .write_var_int(&VarInt(PACKET_C2S_BLOCK_ENTITY_REQUEST))
            .unwrap();
        v2_be.write_i64_be(pack_block_pos(pos)).unwrap();
        assert_eq!(
            decode_c2s(&v2_be, 2, 774),
            Some(ClientPacket::BlockEntityRequest(pos))
        );
        assert_eq!(decode_c2s(&v2_be[..3], 2, 774), None);

        // Entity request v1 vs v2
        let mut v1_ent = Vec::new();
        v1_ent
            .write_var_int(&VarInt(PACKET_C2S_ENTITY_REQUEST))
            .unwrap();
        v1_ent.write_var_int(&VarInt(3)).unwrap();
        v1_ent.write_var_int(&VarInt(55)).unwrap();
        assert_eq!(
            decode_c2s(&v1_ent, 1, 772),
            Some(ClientPacket::EntityRequest(55))
        );

        let mut v2_ent = Vec::new();
        v2_ent
            .write_var_int(&VarInt(PACKET_C2S_ENTITY_REQUEST))
            .unwrap();
        v2_ent.write_var_int(&VarInt(55)).unwrap();
        assert_eq!(
            decode_c2s(&v2_ent, 2, 774),
            Some(ClientPacket::EntityRequest(55))
        );

        // Empty / truncated
        assert_eq!(decode_c2s(&[], 2, 774), None);
    }
}
