//! Client mod sync protocols: PCA (`pca:*`) and Servux (`servux:*`).

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use pumpkin_nbt::{Nbt, compound::NbtCompound, tag::NbtTag};
use pumpkin_protocol::codec::var_int::VarInt;
use pumpkin_protocol::java::client::play::CCustomPayload;
use pumpkin_protocol::ser::{NetworkReadExt, NetworkWriteExt, gzip_compress, gzip_decompress};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector2::Vector2;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::version::JavaMinecraftVersion;

use super::JavaClient;
use crate::entity::player::Player;
use crate::server::Server;
use crate::server::regions::stats;
use crate::world::World;

pub mod entity_data;
pub mod hud;
pub mod old_items;
pub mod pca;
pub mod structures;

/// Server identifier string reported in Servux metadata packets.
pub const SERVUX_BRAND: &str = "luxurious-servux";
/// First Minecraft protocol where Servux clients speak v3 (structures/hud) and v2 (`entity_data`).
pub const SERVUX_V3_PROTOCOL: i32 = 774;
/// First Minecraft protocol with unnamed root NBT compounds on the wire (1.20.2).
pub const UNNAMED_NBT_PROTOCOL: i32 = 764;

/// A client drops the connection at a payload over 1 MiB.
pub(super) const MAX_PAYLOAD: usize = 1_000_000;

const MAX_REQUESTS_PER_SEC: u32 = 20;
const REQUEST_WINDOW: Duration = Duration::from_secs(1);
const MAX_RANGE_SQ: f64 = 64.0 * 64.0;
const SPLITTER_MAX_SLICE: usize = 1_048_576;
const SPLITTER_FIRST_PAYLOAD: usize = SPLITTER_MAX_SLICE - 5;

/// Per-client state for PCA and Servux subscriptions.
#[derive(Default)]
pub struct ModSync {
    pub pca: pca::PcaState,
    pub structures: structures::StructuresState,
    pub hud: hud::HudState,
    pub entity_data: entity_data::EntityDataState,
    limiter: RequestLimiter,
}

impl ModSync {
    #[must_use]
    pub fn is_tick_active(&self) -> bool {
        self.pca.is_active() || self.structures.is_active() || self.hud.is_active()
    }
}

/// Simple per-client 1-second window limiter (at most 20 requests per second).
#[derive(Default)]
pub struct RequestLimiter {
    window_start: Option<Instant>,
    count: u32,
}

impl RequestLimiter {
    pub fn allow(&mut self, now: Instant) -> bool {
        match self.window_start {
            Some(start) if now.duration_since(start) < REQUEST_WINDOW => {
                if self.count >= MAX_REQUESTS_PER_SEC {
                    return false;
                }
                self.count += 1;
                true
            }
            _ => {
                self.window_start = Some(now);
                self.count = 1;
                true
            }
        }
    }
}

/// Returns whether the current tick thread owns `chunk` in `world`.
#[must_use]
pub fn owns_chunk(world: &World, chunk: Vector2<i32>) -> bool {
    let Some(regions) = world.regions() else {
        return true;
    };
    stats::calling_region().is_some_and(|region| regions.owner_id(chunk) == Some(region.id))
}

/// Returns whether `target` is within 64 blocks of `player_pos`.
#[must_use]
pub fn within_range(player_pos: Vector3<f64>, target: Vector3<f64>) -> bool {
    let dx = player_pos.x - target.x;
    let dy = player_pos.y - target.y;
    let dz = player_pos.z - target.z;
    dx * dx + dy * dy + dz * dz <= MAX_RANGE_SQ
}

/// Packs a `BlockPos` into the 1.14+ 64-bit network representation.
#[must_use]
pub fn pack_block_pos(pos: BlockPos) -> i64 {
    let x = i64::from(pos.0.x) & 0x3FF_FFFF;
    let z = i64::from(pos.0.z) & 0x3FF_FFFF;
    let y = i64::from(pos.0.y) & 0xFFF;
    (x << 38) | (z << 12) | y
}

/// Unpacks a 1.14+ 64-bit network `BlockPos`.
#[must_use]
pub const fn unpack_block_pos(packed: i64) -> BlockPos {
    #[expect(clippy::cast_possible_truncation)]
    let x = (packed >> 38) as i32;
    #[expect(clippy::cast_possible_truncation)]
    let y = ((packed << 52) >> 52) as i32;
    #[expect(clippy::cast_possible_truncation)]
    let z = ((packed << 26) >> 38) as i32;
    BlockPos::new(x, y, z)
}

/// Encodes an NBT compound using named root framing for protocol < 764 and unnamed for >= 764.
#[must_use]
pub fn encode_nbt(nbt: &NbtCompound, protocol: i32) -> Vec<u8> {
    let doc = Nbt::new(String::new(), nbt.clone());
    if protocol < UNNAMED_NBT_PROTOCOL {
        doc.write().to_vec()
    } else {
        doc.write_unnamed().to_vec()
    }
}

/// Decodes an NBT compound from `data` using named framing for protocol < 764 and unnamed for >= 764.
#[must_use]
pub fn decode_nbt(data: &mut &[u8], protocol: i32) -> Option<NbtCompound> {
    let version = if protocol < UNNAMED_NBT_PROTOCOL {
        JavaMinecraftVersion::V_1_8
    } else {
        JavaMinecraftVersion::V_1_20_2
    };
    match data.get_nbt_with_version(&version).ok()? {
        Some(NbtTag::Compound(compound)) => Some(compound),
        None => Some(NbtCompound::new()),
        _ => None,
    }
}

/// Encodes `ServuxDataByteBuf`: big-endian `i32` length + gzip-compressed named NBT.
#[must_use]
pub fn encode_servux_compressed_nbt(nbt: &NbtCompound) -> Option<Vec<u8>> {
    let named = Nbt::new(String::new(), nbt.clone()).write();
    let compressed = gzip_compress(&named).ok()?;
    let len = i32::try_from(compressed.len()).ok()?;
    let mut out = Vec::with_capacity(4 + compressed.len());
    out.write_i32_be(len).ok()?;
    out.extend_from_slice(&compressed);
    Some(out)
}

/// Decodes `ServuxDataByteBuf` with a strict upper bound on compressed and decompressed bytes.
#[must_use]
pub fn decode_servux_compressed_nbt(data: &mut &[u8], max_bytes: usize) -> Option<NbtCompound> {
    let len = data.get_i32_be().ok()?;
    if len <= 0 {
        return None;
    }
    let len = usize::try_from(len).ok()?;
    if len > max_bytes || data.len() < len {
        return None;
    }
    let (compressed, rest) = data.split_at(len);
    *data = rest;
    let decompressed = gzip_decompress(compressed, max_bytes).ok()?;
    let mut cursor = decompressed.as_slice();
    decode_nbt(&mut cursor, UNNAMED_NBT_PROTOCOL - 1)
}

/// Splits `data` using the Servux `PacketSplitter` framing: the first slice begins with
/// `VarInt(total_len)` followed by up to `1_048_571` bytes; subsequent slices carry raw bytes.
#[must_use]
pub fn split_packet(data: &[u8]) -> Vec<Vec<u8>> {
    let Ok(total_len) = i32::try_from(data.len()) else {
        return Vec::new();
    };
    let mut slices = Vec::new();
    let mut offset = 0usize;

    loop {
        let mut slice = Vec::new();
        let take = if offset == 0 {
            if slice.write_var_int(&VarInt(total_len)).is_err() {
                return Vec::new();
            }
            SPLITTER_FIRST_PAYLOAD.min(data.len())
        } else {
            SPLITTER_MAX_SLICE.min(data.len().saturating_sub(offset))
        };
        slice.extend_from_slice(&data[offset..offset + take]);
        slices.push(slice);
        offset += take;
        if offset >= data.len() {
            break;
        }
    }

    slices
}

/// Outcome of feeding one slice to [`PacketReassembler`].
#[derive(Debug, PartialEq, Eq)]
pub enum SplitStatus {
    Incomplete,
    Complete(Vec<u8>),
    Invalid,
}

/// Reassembles slices produced by [`split_packet`], bounded by `max_bytes`.
#[derive(Default)]
pub struct PacketReassembler {
    expected_len: Option<usize>,
    buffer: Vec<u8>,
}

impl PacketReassembler {
    /// Feeds one slice and returns whether the full payload has arrived.
    pub fn receive(&mut self, mut slice: &[u8], max_bytes: usize) -> SplitStatus {
        let expected = if let Some(len) = self.expected_len {
            len
        } else {
            let Ok(total) = slice.get_var_int() else {
                self.reset();
                return SplitStatus::Invalid;
            };
            let Ok(total) = usize::try_from(total.0) else {
                self.reset();
                return SplitStatus::Invalid;
            };
            if total > max_bytes {
                self.reset();
                return SplitStatus::Invalid;
            }
            self.expected_len = Some(total);
            self.buffer.reserve(total.min(64 * 1024));
            total
        };

        if self.buffer.len().saturating_add(slice.len()) > expected {
            self.reset();
            return SplitStatus::Invalid;
        }
        self.buffer.extend_from_slice(slice);

        if self.buffer.len() == expected {
            self.expected_len = None;
            SplitStatus::Complete(std::mem::take(&mut self.buffer))
        } else {
            SplitStatus::Incomplete
        }
    }

    pub fn reset(&mut self) {
        self.expected_len = None;
        self.buffer.clear();
    }
}

fn is_modded_brand(brand: Option<&str>) -> bool {
    brand.is_some_and(|brand| !brand.is_empty() && brand != "vanilla")
}

impl JavaClient {
    /// Returns the client's real Minecraft protocol number, cached on first lookup.
    #[must_use]
    pub fn client_protocol(&self) -> i32 {
        let cached = self.client_protocol_cache.load(Ordering::Relaxed);
        if cached > 0 {
            return cached;
        }
        let protocol = self
            .server
            .upgrade()
            .map(|server| {
                server
                    .plugin_manager
                    .java_versions
                    .connection_protocol(self.id)
            })
            .filter(|&p| p > 0)
            .unwrap_or_else(|| self.version.load().protocol_version());
        if protocol > 0 {
            self.client_protocol_cache
                .store(protocol, Ordering::Relaxed);
        }
        protocol
    }

    pub(crate) fn lock_mod_sync(&self) -> std::sync::MutexGuard<'_, ModSync> {
        self.mod_sync
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn refresh_mod_sync_active(&self, guard: &ModSync) {
        self.mod_sync_active
            .store(guard.is_tick_active(), Ordering::Relaxed);
    }

    pub(crate) fn allow_mod_sync_request(&self) -> bool {
        self.lock_mod_sync().limiter.allow(Instant::now())
    }

    /// Announces `pca:enable_pca_sync_protocol` once to modded clients when enabled.
    pub fn announce_pca(&self, server: &Server, has_channels: bool) {
        if !server
            .advanced_config
            .networking
            .java
            .building_tools
            .pca_sync
        {
            return;
        }
        let modded = has_channels || is_modded_brand((**self.brand.load()).as_deref());
        if modded && !self.pca_announced.swap(true, Ordering::Relaxed) {
            self.try_send_packet(&CCustomPayload::new(pca::CHANNEL_ENABLE, &[]));
        }
    }

    /// Handles `minecraft:register` for Servux channels.
    pub fn on_mod_sync_register(&self, server: &Server, player: &Player, channel: &str) {
        if !server.advanced_config.networking.java.building_tools.servux {
            return;
        }
        match channel {
            structures::CHANNEL => structures::on_register_channel(self, server, player),
            hud::CHANNEL => hud::on_register_channel(self, server, player),
            entity_data::CHANNEL => entity_data::on_register_channel(self, server),
            _ => {}
        }
    }

    /// Handles `minecraft:unregister` for Servux channels.
    pub fn on_mod_sync_unregister(&self, channel: &str) {
        let mut guard = self.lock_mod_sync();
        match channel {
            structures::CHANNEL => guard.structures = structures::StructuresState::default(),
            hud::CHANNEL => guard.hud = hud::HudState::default(),
            entity_data::CHANNEL => guard.entity_data = entity_data::EntityDataState::default(),
            _ => return,
        }
        self.refresh_mod_sync_active(&guard);
    }

    /// Dispatches incoming `pca:*` and `servux:*` custom payloads on the player's tick thread.
    pub fn handle_mod_sync(
        &self,
        server: &Server,
        player: &Arc<Player>,
        channel: &str,
        data: &[u8],
    ) {
        if channel.starts_with("pca:") {
            pca::handle_payload(self, server, player, channel, data);
        } else {
            match channel {
                structures::CHANNEL => structures::handle_payload(self, server, player, data),
                hud::CHANNEL => hud::handle_payload(self, server, player, data),
                entity_data::CHANNEL => entity_data::handle_payload(self, server, player, data),
                _ => {}
            }
        }
    }

    /// Runs per-tick PCA, Servux structures, and Servux HUD updates.
    /// Returns immediately with one relaxed atomic load when nothing is subscribed.
    pub fn tick_mod_sync(&self, server: &Server, player: &Player) {
        if !self.mod_sync_active.load(Ordering::Relaxed) {
            return;
        }
        let bt = &server.advanced_config.networking.java.building_tools;
        if !bt.pca_sync && !bt.servux {
            return;
        }
        let tick = u64::try_from(player.tick_counter.load(Ordering::Relaxed)).unwrap_or(0);
        if bt.pca_sync {
            pca::tick(self, server, player, tick);
        }
        if bt.servux {
            structures::tick(self, server, player, tick);
            hud::tick(self, server, player, tick);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_pos_pack_unpack_roundtrip() {
        for pos in [
            BlockPos::new(0, 0, 0),
            BlockPos::new(-30_000_000, -64, 30_000_000),
            BlockPos::new(12345, 319, -54321),
            BlockPos::new(-1, -1, -1),
        ] {
            assert_eq!(unpack_block_pos(pack_block_pos(pos)), pos);
        }
    }

    #[test]
    fn nbt_framing_named_vs_unnamed() {
        let mut compound = NbtCompound::new();
        compound.put_int("x", 7);

        let named = encode_nbt(&compound, 763);
        assert_eq!(&named[..3], &[0x0A, 0x00, 0x00]);
        let mut s = named.as_slice();
        assert_eq!(decode_nbt(&mut s, 763).unwrap().get_int("x"), Some(7));

        let unnamed = encode_nbt(&compound, 764);
        assert_eq!(unnamed[0], 0x0A);
        assert_ne!(&unnamed[..3], &[0x0A, 0x00, 0x00]);
        let mut s = unnamed.as_slice();
        assert_eq!(decode_nbt(&mut s, 764).unwrap().get_int("x"), Some(7));
    }

    #[test]
    fn splitter_roundtrip_single_and_multi_slice() {
        for size in [
            0usize,
            17,
            SPLITTER_FIRST_PAYLOAD,
            SPLITTER_FIRST_PAYLOAD + 1,
            SPLITTER_FIRST_PAYLOAD + SPLITTER_MAX_SLICE + 42,
        ] {
            let original: Vec<u8> = (0..size).map(|i| u8::try_from(i % 251).unwrap()).collect();
            let slices = split_packet(&original);
            assert!(!slices.is_empty());
            for slice in &slices {
                assert!(slice.len() <= SPLITTER_MAX_SLICE);
            }

            let mut reassembler = PacketReassembler::default();
            let mut result = None;
            for (idx, slice) in slices.iter().enumerate() {
                let out = reassembler.receive(slice, size + 1024);
                if idx + 1 < slices.len() {
                    assert_eq!(out, SplitStatus::Incomplete);
                } else if let SplitStatus::Complete(full) = out {
                    result = Some(full);
                } else {
                    panic!("expected Complete on final slice");
                }
            }
            assert_eq!(result.unwrap(), original);
        }
    }

    #[test]
    fn request_limiter_caps_at_twenty_per_second() {
        let mut limiter = RequestLimiter::default();
        let t0 = Instant::now();
        for _ in 0..MAX_REQUESTS_PER_SEC {
            assert!(limiter.allow(t0));
        }
        assert!(!limiter.allow(t0 + Duration::from_millis(500)));
        assert!(limiter.allow(t0 + Duration::from_secs(1)));
    }
}
