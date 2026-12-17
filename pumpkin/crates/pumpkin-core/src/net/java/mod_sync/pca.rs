//! PCA sync protocol (`pca:*` channels) for `MasaGadget` and Tweakeroo.

use std::sync::Arc;

use pumpkin_data::Block;
use pumpkin_data::block_properties::{ChestLikeProperties, ChestType};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_protocol::java::client::play::CCustomPayload;
use pumpkin_protocol::ser::{NetworkReadExt, NetworkWriteExt};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::permission::PermissionLvl;

use super::{
    MAX_PAYLOAD, ModSync, encode_nbt, old_items, owns_chunk, pack_block_pos, unpack_block_pos,
    within_range,
};
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::net::java::JavaClient;
use crate::server::Server;
use crate::world::World;

pub const CHANNEL_ENABLE: &str = "pca:enable_pca_sync_protocol";
pub const CHANNEL_DISABLE: &str = "pca:disable_pca_sync_protocol";
pub const CHANNEL_SYNC_BLOCK_ENTITY: &str = "pca:sync_block_entity";
pub const CHANNEL_SYNC_ENTITY: &str = "pca:sync_entity";
pub const CHANNEL_CANCEL_BLOCK_ENTITY: &str = "pca:cancel_sync_block_entity";
pub const CHANNEL_CANCEL_ENTITY: &str = "pca:cancel_sync_entity";
pub const CHANNEL_UPDATE_BLOCK_ENTITY: &str = "pca:update_block_entity";
pub const CHANNEL_UPDATE_ENTITY: &str = "pca:update_entity";

/// How often watched PCA targets are re-checked and re-sent if changed.
const POLL_INTERVAL_TICKS: u64 = 4;

#[derive(Default)]
pub struct PcaState {
    pub watched_blocks: Vec<WatchedBlock>,
    pub watched_entity: Option<WatchedEntity>,
    pub last_poll_tick: u64,
}

pub struct WatchedBlock {
    pub pos: BlockPos,
    /// Not the bytes: their field order differs every time.
    pub last_sent: Option<NbtCompound>,
}

pub struct WatchedEntity {
    pub entity_id: i32,
    pub last_sent: Option<NbtCompound>,
}

impl PcaState {
    #[must_use]
    pub const fn is_active(&self) -> bool {
        !self.watched_blocks.is_empty() || self.watched_entity.is_some()
    }
}

/// Decodes a `pca:sync_block_entity` C2S payload.
#[must_use]
pub fn decode_sync_block_entity(mut data: &[u8]) -> Option<BlockPos> {
    let packed = data.get_i64_be().ok()?;
    Some(unpack_block_pos(packed))
}

/// Decodes a `pca:sync_entity` C2S payload.
#[must_use]
pub fn decode_sync_entity(mut data: &[u8]) -> Option<i32> {
    data.get_i32_be().ok()
}

/// Encodes a `pca:update_block_entity` S2C payload.
#[must_use]
pub fn encode_update_block_entity(
    dimension: &str,
    pos: BlockPos,
    nbt: &NbtCompound,
    protocol: i32,
) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    out.write_string(dimension).ok()?;
    out.write_i64_be(pack_block_pos(pos)).ok()?;
    out.extend_from_slice(&encode_nbt(nbt, protocol));
    (out.len() <= MAX_PAYLOAD).then_some(out)
}

/// Encodes a `pca:update_entity` S2C payload.
#[must_use]
pub fn encode_update_entity(
    dimension: &str,
    entity_id: i32,
    nbt: &NbtCompound,
    protocol: i32,
) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    out.write_string(dimension).ok()?;
    out.write_i32_be(entity_id).ok()?;
    out.extend_from_slice(&encode_nbt(nbt, protocol));
    (out.len() <= MAX_PAYLOAD).then_some(out)
}

/// Handles an incoming `pca:*` custom payload on the player's tick thread.
pub fn handle_payload(
    client: &JavaClient,
    server: &Server,
    player: &Arc<Player>,
    channel: &str,
    data: &[u8],
) {
    if !server
        .advanced_config
        .networking
        .java
        .building_tools
        .pca_sync
    {
        return;
    }

    match channel {
        CHANNEL_SYNC_BLOCK_ENTITY => {
            let Some(pos) = decode_sync_block_entity(data) else {
                return;
            };
            if !client.allow_mod_sync_request() {
                return;
            }
            let world = player.world();
            let mut positions = vec![pos];
            if let Some(other) = adjacent_chest_pos(&world, pos) {
                positions.push(other);
            }
            let protocol = client.client_protocol();
            let mut watched = Vec::with_capacity(positions.len());
            for target_pos in positions {
                let sent = send_block_entity_if_changed(
                    client, player, &world, target_pos, protocol, None,
                );
                watched.push(WatchedBlock {
                    pos: target_pos,
                    last_sent: sent,
                });
            }
            let mut guard = client.lock_mod_sync();
            guard.pca.watched_blocks = watched;
            guard.pca.watched_entity = None;
            client.refresh_mod_sync_active(&guard);
        }
        CHANNEL_SYNC_ENTITY => {
            let Some(entity_id) = decode_sync_entity(data) else {
                return;
            };
            if !client.allow_mod_sync_request() {
                return;
            }
            let world = player.world();
            let protocol = client.client_protocol();
            let sent = send_entity_if_changed(client, player, &world, entity_id, protocol, None);
            let mut guard = client.lock_mod_sync();
            guard.pca.watched_blocks.clear();
            guard.pca.watched_entity = Some(WatchedEntity {
                entity_id,
                last_sent: sent,
            });
            client.refresh_mod_sync_active(&guard);
        }
        CHANNEL_CANCEL_BLOCK_ENTITY => {
            let mut guard = client.lock_mod_sync();
            guard.pca.watched_blocks.clear();
            client.refresh_mod_sync_active(&guard);
        }
        CHANNEL_CANCEL_ENTITY => {
            let mut guard = client.lock_mod_sync();
            guard.pca.watched_entity = None;
            client.refresh_mod_sync_active(&guard);
        }
        _ => {}
    }
}

/// Polls watched PCA targets every 4 ticks and sends updates only when the NBT changes.
pub fn tick(client: &JavaClient, server: &Server, player: &Player, tick: u64) {
    if !server
        .advanced_config
        .networking
        .java
        .building_tools
        .pca_sync
    {
        return;
    }

    let (blocks, entity) = {
        let mut guard = client.lock_mod_sync();
        if !guard.pca.is_active() {
            return;
        }
        if tick.saturating_sub(guard.pca.last_poll_tick) < POLL_INTERVAL_TICKS {
            return;
        }
        guard.pca.last_poll_tick = tick;
        let blocks: Vec<(BlockPos, Option<NbtCompound>)> = guard
            .pca
            .watched_blocks
            .iter()
            .map(|b| (b.pos, b.last_sent.clone()))
            .collect();
        let entity = guard
            .pca
            .watched_entity
            .as_ref()
            .map(|e| (e.entity_id, e.last_sent.clone()));
        (blocks, entity)
    };

    let world = player.world();
    let protocol = client.client_protocol();

    let mut updated_blocks = Vec::with_capacity(blocks.len());
    for (pos, previous) in blocks {
        let next =
            send_block_entity_if_changed(client, player, &world, pos, protocol, previous.as_ref());
        updated_blocks.push((pos, next.or(previous)));
    }

    let updated_entity = entity.map(|(entity_id, previous)| {
        let next = send_entity_if_changed(
            client,
            player,
            &world,
            entity_id,
            protocol,
            previous.as_ref(),
        );
        (entity_id, next.or(previous))
    });

    let mut guard = client.lock_mod_sync();
    apply_poll_results(&mut guard, &updated_blocks, updated_entity);
}

fn apply_poll_results(
    guard: &mut ModSync,
    updated_blocks: &[(BlockPos, Option<NbtCompound>)],
    updated_entity: Option<(i32, Option<NbtCompound>)>,
) {
    for (pos, bytes) in updated_blocks {
        if let Some(watched) = guard.pca.watched_blocks.iter_mut().find(|b| b.pos == *pos)
            && let Some(bytes) = bytes
        {
            watched.last_sent = Some(bytes.clone());
        }
    }
    if let Some((entity_id, Some(bytes))) = updated_entity
        && let Some(watched) = guard.pca.watched_entity.as_mut()
        && watched.entity_id == entity_id
    {
        watched.last_sent = Some(bytes);
    }
}

/// Reads and sends a block entity's NBT if it is in range, loaded, owned by this region,
/// and differs from `previous`. Returns the new NBT when sent.
fn send_block_entity_if_changed(
    client: &JavaClient,
    player: &Player,
    world: &World,
    pos: BlockPos,
    protocol: i32,
    previous: Option<&NbtCompound>,
) -> Option<NbtCompound> {
    if !within_range(player.position(), pos.to_centered_f64()) {
        return None;
    }
    let chunk = pos.chunk_position();
    if !world.level.is_chunk_loaded(&chunk) || !owns_chunk(world, chunk) {
        return None;
    }
    let block_entity = world.get_block_entity(&pos)?;
    let mut compound = NbtCompound::new();
    block_entity.write_internal(&mut compound);
    old_items::convert_nbt_for_protocol(&mut compound, protocol);

    if previous == Some(&compound) {
        return None;
    }
    let payload =
        encode_update_block_entity(world.dimension.minecraft_name, pos, &compound, protocol)?;
    client.try_send_packet(&CCustomPayload::new(CHANNEL_UPDATE_BLOCK_ENTITY, &payload));
    Some(compound)
}

/// Reads and sends an entity's NBT if it is in range, in the same world, owned by this region,
/// allowed for this player, and differs from `previous`. Returns the new NBT when sent.
fn send_entity_if_changed(
    client: &JavaClient,
    player: &Player,
    world: &World,
    entity_id: i32,
    protocol: i32,
    previous: Option<&NbtCompound>,
) -> Option<NbtCompound> {
    let mut compound = NbtCompound::new();
    let target_player = world
        .players
        .load()
        .iter()
        .find(|p| p.entity_id() == entity_id)
        .cloned();
    if let Some(target_player) = target_player {
        if entity_id != player.entity_id() && player.permission_lvl.load() < PermissionLvl::Two {
            return None;
        }
        let base = target_player.get_entity();
        if !within_range(player.position(), base.pos.load()) {
            return None;
        }
        if !owns_chunk(world, base.chunk_pos.load()) {
            return None;
        }
        target_player.write_nbt(&mut compound);
    } else {
        let entity = world.get_entity_by_id(entity_id)?;
        let base = entity.get_entity();
        if !within_range(player.position(), base.pos.load()) {
            return None;
        }
        if !owns_chunk(world, base.chunk_pos.load()) {
            return None;
        }
        entity.write_nbt(&mut compound);
    }

    old_items::convert_nbt_for_protocol(&mut compound, protocol);
    if previous == Some(&compound) {
        return None;
    }
    let payload = encode_update_entity(
        world.dimension.minecraft_name,
        entity_id,
        &compound,
        protocol,
    )?;
    client.try_send_packet(&CCustomPayload::new(CHANNEL_UPDATE_ENTITY, &payload));
    Some(compound)
}

/// If `pos` is one half of a double chest in a loaded, region-owned chunk, returns the other half.
fn adjacent_chest_pos(world: &World, pos: BlockPos) -> Option<BlockPos> {
    let chunk = pos.chunk_position();
    if !world.level.is_chunk_loaded(&chunk) || !owns_chunk(world, chunk) {
        return None;
    }
    let state_id = world.get_block_state_id(&pos);
    let block = Block::from_state_id(state_id);
    if block != &Block::CHEST && block != &Block::TRAPPED_CHEST {
        return None;
    }
    let props = ChestLikeProperties::from_state_id(state_id);
    let toward = match props.r#type {
        ChestType::Single => return None,
        ChestType::Left => props.facing.rotate_clockwise(),
        ChestType::Right => props.facing.rotate_counter_clockwise(),
    };
    Some(pos.offset(toward.to_offset()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::java::mod_sync::decode_nbt;

    #[test]
    fn decode_c2s_valid_and_truncated() {
        let pos = BlockPos::new(-12, 64, 305);
        let bytes = pack_block_pos(pos).to_be_bytes();
        assert_eq!(decode_sync_block_entity(&bytes), Some(pos));
        assert_eq!(decode_sync_block_entity(&bytes[..7]), None);
        assert_eq!(decode_sync_block_entity(&[]), None);

        let id_bytes = 42_i32.to_be_bytes();
        assert_eq!(decode_sync_entity(&id_bytes), Some(42));
        assert_eq!(decode_sync_entity(&id_bytes[..3]), None);
    }

    #[test]
    fn encode_s2c_old_and_new_nbt_framing() {
        let pos = BlockPos::new(10, 20, -30);
        let mut nbt = NbtCompound::new();
        nbt.put_string("id", "minecraft:chest".to_string());

        for protocol in [763, 764, 774] {
            let bytes =
                encode_update_block_entity("minecraft:overworld", pos, &nbt, protocol).unwrap();
            let mut slice = bytes.as_slice();
            assert_eq!(slice.get_str().unwrap().as_ref(), "minecraft:overworld");
            assert_eq!(unpack_block_pos(slice.get_i64_be().unwrap()), pos);
            if protocol < 764 {
                assert_eq!(&slice[..3], &[0x0A, 0x00, 0x00]);
            } else {
                assert_eq!(slice[0], 0x0A);
                assert_ne!(&slice[..3], &[0x0A, 0x00, 0x00]);
            }
            let decoded = decode_nbt(&mut slice, protocol).unwrap();
            assert_eq!(decoded.get_string("id"), Some("minecraft:chest"));
        }

        for protocol in [763, 774] {
            let bytes = encode_update_entity("minecraft:the_nether", 99, &nbt, protocol).unwrap();
            let mut slice = bytes.as_slice();
            assert_eq!(slice.get_str().unwrap().as_ref(), "minecraft:the_nether");
            assert_eq!(slice.get_i32_be().unwrap(), 99);
            let decoded = decode_nbt(&mut slice, protocol).unwrap();
            assert_eq!(decoded.get_string("id"), Some("minecraft:chest"));
        }
    }
}
