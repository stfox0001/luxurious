use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::{
    java::native_callbacks::{
        CALLBACK_CONTEXT,
        utils::{NativeBridgeWriteGuard, with_player_uuid},
        world::ensure_chunk_loaded,
    },
    wit::{
        WitBlockFlags, WitBlockPos, WitEvent, WitWorld, from_wit_uuid, to_wit_uuid, wit_event,
    },
};

/// Whether any virtual Netty channel on the Java side has custom pipeline handlers
/// (e.g. PacketEvents / ProtocolLib) that require forwarding inbound/outbound packets.
pub static PACKET_INTERCEPTION_ENABLED: AtomicBool = AtomicBool::new(false);

/// Panama FFM upcall stub address for `VirtualChannelManager.handlePacketUpcall`.
static PACKET_UPCALL_ADDR: AtomicUsize = AtomicUsize::new(0);

/// Panama FFM upcall stub address for `SchedulerBridge.onServerTick`.
static HEARTBEAT_UPCALL_ADDR: AtomicUsize = AtomicUsize::new(0);

/// Panama FFM upcall stub address for `WireTranslator.translate`.
static WIRE_TRANSLATE_UPCALL_ADDR: AtomicUsize = AtomicUsize::new(0);

type PacketUpcallFn = unsafe extern "C" fn(
    uuid_msb: i64,
    uuid_lsb: i64,
    packet_id: i32,
    payload_ptr: i64,
    payload_len: i32,
    is_outbound: i32,
) -> i32;

type HeartbeatUpcallFn = unsafe extern "C" fn();

type WireTranslateUpcallFn = unsafe extern "C" fn(
    conn_id: i64,
    protocol: i32,
    state: i32,
    to_client: i32,
    data_ptr: i64,
    data_len: i32,
) -> i32;

fn find_world_by_pair(world_msb: i64, world_lsb: i64) -> Option<WitWorld> {
    let ctx = CALLBACK_CONTEXT.get()?;
    let target = uuid::Uuid::from_u64_pair(world_msb as u64, world_lsb as u64);
    ctx.server
        .get_world_by_uuid(to_wit_uuid(target))
        .or_else(|| ctx.server.get_all_worlds().into_iter().next())
}

/// Whether `PacketReceivedEvent` and `PacketSentEvent` have been registered with Pumpkin.
static PACKET_EVENTS_REGISTERED: AtomicBool = AtomicBool::new(false);

/// Fast-path FFI entrypoint to toggle Rust-side packet event dispatch (`PacketReceivedEvent` / `PacketSentEvent`).
#[unsafe(no_mangle)]
pub extern "C" fn ffi_fast_set_packet_interception(enabled: i32) {
    let enabled = enabled != 0;
    PACKET_INTERCEPTION_ENABLED.store(enabled, Ordering::Relaxed);
    if enabled
        && let Some(ctx) = CALLBACK_CONTEXT.get()
        && !PACKET_EVENTS_REGISTERED.swap(true, Ordering::AcqRel)
    {
        use crate::java::native_callbacks::events::register_wit_event;
        use crate::wit::{WitEventPriority, WitEventType};
        register_wit_event(
            &ctx.plugin_context,
            WitEventType::PacketReceived,
            WitEventPriority::Normal,
            false,
        );
        register_wit_event(
            &ctx.plugin_context,
            WitEventType::PacketSent,
            WitEventPriority::Normal,
            true,
        );
    }
}

/// Fast-path FFI entrypoint called by `NativeFastPathFfi.init` to register Panama FFM upcall stubs.
#[unsafe(no_mangle)]
pub extern "C" fn ffi_fast_register_upcalls(
    packet_upcall_addr: i64,
    heartbeat_upcall_addr: i64,
    wire_translate_upcall_addr: i64,
) {
    PACKET_UPCALL_ADDR.store(packet_upcall_addr as usize, Ordering::Release);
    HEARTBEAT_UPCALL_ADDR.store(heartbeat_upcall_addr as usize, Ordering::Release);
    WIRE_TRANSLATE_UPCALL_ADDR.store(wire_translate_upcall_addr as usize, Ordering::Release);
}

/// Invokes the Java `VirtualChannelManager.handlePacketUpcall` stub directly via Panama FFM
/// without JNI method lookup, `JByteArray` allocation, or Protobuf serialization.
/// Returns `true` if the upcall stub was registered and invoked.
pub fn try_dispatch_packet_upcall(
    player_uuid: uuid::Uuid,
    packet_id: i32,
    payload: &[u8],
    is_outbound: bool,
) -> bool {
    try_dispatch_packet_upcall_result(player_uuid, packet_id, payload, is_outbound).is_some()
}

/// Like [`try_dispatch_packet_upcall`] but returns the Java result: for outbound packets `1`
/// means the Java pipeline took ownership and will write the packet out itself, in order.
/// `None` if the upcall stub is not registered.
pub fn try_dispatch_packet_upcall_result(
    player_uuid: uuid::Uuid,
    packet_id: i32,
    payload: &[u8],
    is_outbound: bool,
) -> Option<i32> {
    let addr = PACKET_UPCALL_ADDR.load(Ordering::Acquire);
    if addr == 0 {
        return None;
    }
    let (msb, lsb) = player_uuid.as_u64_pair();
    let func: PacketUpcallFn = unsafe { std::mem::transmute(addr) };
    Some(unsafe {
        func(
            msb as i64,
            lsb as i64,
            packet_id,
            payload.as_ptr() as i64,
            payload.len() as i32,
            i32::from(is_outbound),
        )
    })
}

/// Invokes `SchedulerBridge.asyncHeartbeat` directly via a Panama FFM upcall stub if registered.
pub fn try_dispatch_heartbeat_upcall() -> bool {
    let addr = HEARTBEAT_UPCALL_ADDR.load(Ordering::Acquire);
    if addr == 0 {
        return false;
    }
    let func: HeartbeatUpcallFn = unsafe { std::mem::transmute(addr) };
    unsafe {
        func();
    }
    true
}

/// Invokes `WireTranslator.translate` directly via Panama FFM if registered.
pub fn try_dispatch_wire_translate_upcall(
    conn_id: u64,
    protocol: i32,
    state: i32,
    to_client: bool,
    packet: &[u8],
) -> Option<i32> {
    let addr = WIRE_TRANSLATE_UPCALL_ADDR.load(Ordering::Acquire);
    if addr == 0 {
        return None;
    }
    let Ok(len) = i32::try_from(packet.len()) else {
        return Some(0);
    };
    let func: WireTranslateUpcallFn = unsafe { std::mem::transmute(addr) };
    Some(unsafe {
        func(
            conn_id.cast_signed(),
            protocol,
            state,
            i32::from(to_client),
            packet.as_ptr() as i64,
            len,
        )
    })
}

struct WireCapture {
    conn_id: u64,
    to_client: Vec<(i32, Vec<u8>)>,
    to_server: Vec<(i32, Vec<u8>)>,
}

thread_local! {
    static WIRE_CAPTURE: RefCell<Option<WireCapture>> = const { RefCell::new(None) };
}

struct WireCaptureGuard {
    prev: Option<WireCapture>,
}

impl WireCaptureGuard {
    fn enter(conn_id: u64) -> Self {
        let prev = WIRE_CAPTURE.with(|slot| {
            slot.borrow_mut().replace(WireCapture {
                conn_id,
                to_client: Vec::new(),
                to_server: Vec::new(),
            })
        });
        Self { prev }
    }

    fn finish(mut self) -> (Vec<(i32, Vec<u8>)>, Vec<(i32, Vec<u8>)>) {
        let current = WIRE_CAPTURE.with(|slot| {
            let cur = slot.borrow_mut().take();
            *slot.borrow_mut() = self.prev.take();
            cur
        });
        match current {
            Some(cap) => (cap.to_client, cap.to_server),
            None => (Vec::new(), Vec::new()),
        }
    }
}

impl Drop for WireCaptureGuard {
    fn drop(&mut self) {
        if self.prev.is_some() {
            WIRE_CAPTURE.with(|slot| {
                *slot.borrow_mut() = self.prev.take();
            });
        } else {
            WIRE_CAPTURE.with(|slot| {
                let _ = slot.borrow_mut().take();
            });
        }
    }
}

fn write_varint(value: i32, out: &mut Vec<u8>) {
    let mut v = value.cast_unsigned();
    loop {
        if (v & !0x7F) == 0 {
            out.push((v & 0x7F) as u8);
            break;
        }
        out.push(((v & 0x7F) as u8) | 0x80);
        v >>= 7;
    }
}

fn read_varint(bytes: &[u8]) -> Option<(i32, &[u8])> {
    let mut num_read = 0usize;
    let mut result = 0u32;
    for &byte in bytes {
        let value = u32::from(byte & 0x7F);
        result |= value << (7 * num_read);
        num_read += 1;
        if num_read > 5 {
            return None;
        }
        if (byte & 0x80) == 0 {
            return Some((result.cast_signed(), &bytes[num_read..]));
        }
    }
    None
}

const fn wire_state_to_i32(state: wit_event::JavaConnectionState) -> i32 {
    match state {
        wit_event::JavaConnectionState::Handshake => 0,
        wit_event::JavaConnectionState::Status => 1,
        wit_event::JavaConnectionState::Login => 2,
        wit_event::JavaConnectionState::Config => 3,
        wit_event::JavaConnectionState::Play => 4,
    }
}

/// Native callback invoked by Java `WireTranslator` for every captured packet.
///
/// # Safety
/// `data_ptr` must be valid for reads of `data_len` bytes when `data_len > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ffi_wire_emit(
    conn_id: i64,
    to_client: i32,
    data_ptr: *const u8,
    data_len: i32,
) {
    if data_ptr.is_null() || data_len <= 0 {
        return;
    }
    let Ok(len) = usize::try_from(data_len) else {
        return;
    };
    let slice = unsafe { std::slice::from_raw_parts(data_ptr, len) };
    let Some((packet_id, payload)) = read_varint(slice) else {
        return;
    };

    let conn_id = conn_id.cast_unsigned();
    let to_client = to_client != 0;

    // Collect in the thread-local buffer while this thread is translating this connection's event.
    let captured = WIRE_CAPTURE.with(|slot| {
        let mut borrow = slot.borrow_mut();
        if let Some(cap) = borrow.as_mut()
            && cap.conn_id == conn_id
        {
            if to_client {
                cap.to_client.push((packet_id, payload.to_vec()));
            } else {
                cap.to_server.push((packet_id, payload.to_vec()));
            }
            return true;
        }
        false
    });

    if !captured && let Some(ctx) = CALLBACK_CONTEXT.get() {
        let _ = ctx
            .plugin_context
            .push_java_connection_packet(conn_id, to_client, packet_id, payload);
    }
}

/// Native callback invoked by Java `WireTranslator.pruneClosedChannels`.
#[unsafe(no_mangle)]
pub extern "C" fn ffi_wire_is_open(conn_id: i64) -> i32 {
    let Some(ctx) = CALLBACK_CONTEXT.get() else {
        return 0;
    };
    i32::from(
        ctx.plugin_context
            .java_connection_open(conn_id.cast_unsigned()),
    )
}

/// Handles `JavaConnectionPacketReceivedEvent` and `JavaConnectionPacketSentEvent` via `WireTranslator`.
pub fn handle_wire_packet_event(event_id: u32, event: &WitEvent) {
    let Some(ctx) = CALLBACK_CONTEXT.get() else {
        return;
    };

    if event_id == crate::WIRE_PACKET_SENT_HANDLER_ID {
        let Ok(mut data) = event.get_java_connection_packet_sent() else {
            return;
        };
        let protocol = ctx.plugin_context.java_connection_protocol(data.connection_id);
        if protocol <= 0 {
            return;
        }
        let mut buf = Vec::with_capacity(5 + data.raw_payload.len());
        write_varint(data.packet_id, &mut buf);
        buf.extend_from_slice(&data.raw_payload);

        let guard = WireCaptureGuard::enter(data.connection_id);
        let ok = crate::java::jvm::worker::dispatch_wire_translate_direct(
            data.connection_id,
            protocol,
            wire_state_to_i32(data.state),
            true,
            &buf,
        );
        let (to_client, to_server) = guard.finish();

        // Packets in the other direction are pushed to the server queue in order.
        for (packet_id, payload) in to_server {
            let _ = ctx.plugin_context.push_java_connection_packet(
                data.connection_id,
                false,
                packet_id,
                &payload,
            );
        }

        if !ok || to_client.is_empty() {
            data.cancelled = true;
            data.extra_packets.clear();
        } else {
            let mut iter = to_client.into_iter();
            if let Some((packet_id, payload)) = iter.next() {
                data.packet_id = packet_id;
                data.raw_payload = payload;
                data.cancelled = false;
                data.extra_packets = iter
                    .map(|(packet_id, payload)| wit_event::RawPacket { packet_id, payload })
                    .collect();
            }
        }
        let _ = event.set_java_connection_packet_sent(&data);
    } else if event_id == crate::WIRE_PACKET_RECEIVED_HANDLER_ID {
        let Ok(mut data) = event.get_java_connection_packet_received() else {
            return;
        };
        let protocol = ctx.plugin_context.java_connection_protocol(data.connection_id);
        if protocol <= 0 {
            return;
        }
        let mut buf = Vec::with_capacity(5 + data.raw_payload.len());
        write_varint(data.packet_id, &mut buf);
        buf.extend_from_slice(&data.raw_payload);

        let guard = WireCaptureGuard::enter(data.connection_id);
        let ok = crate::java::jvm::worker::dispatch_wire_translate_direct(
            data.connection_id,
            protocol,
            wire_state_to_i32(data.state),
            false,
            &buf,
        );
        let (to_client, to_server) = guard.finish();

        // Packets in the other direction are pushed to the client queue in order.
        for (packet_id, payload) in to_client {
            let _ = ctx.plugin_context.push_java_connection_packet(
                data.connection_id,
                true,
                packet_id,
                &payload,
            );
        }

        if !ok || to_server.is_empty() {
            data.cancelled = true;
        } else {
            let mut iter = to_server.into_iter();
            if let Some((packet_id, payload)) = iter.next() {
                data.packet_id = packet_id;
                data.raw_payload = payload;
                data.cancelled = false;
            }
            for (packet_id, payload) in iter {
                let _ = ctx.plugin_context.push_java_connection_packet(
                    data.connection_id,
                    false,
                    packet_id,
                    &payload,
                );
            }
        }
        let _ = event.set_java_connection_packet_received(&data);
    }
}

/// Fast-path FFI entrypoint to read a block state ID (`u16` as `i32`, or `-1` on error)
/// without Protobuf serialization or String formatting. As on Paper this loads the chunk.
#[unsafe(no_mangle)]
pub extern "C" fn ffi_fast_get_block_state_id(
    world_msb: i64,
    world_lsb: i64,
    x: i32,
    y: i32,
    z: i32,
) -> i32 {
    // Only reads: a host call that fails gives no value.
    let _scope = crate::host_scope::HostScope::enter();
    let Some(ctx) = CALLBACK_CONTEXT.get() else {
        return -1;
    };
    let world_id = uuid::Uuid::from_u64_pair(world_msb as u64, world_lsb as u64);
    let pos = WitBlockPos { x, y, z };
    ctx.server
        .get_block_state_id(to_wit_uuid(world_id), pos)
        .or_else(|| {
            let world = find_world_by_pair(world_msb, world_lsb)?;
            ensure_chunk_loaded(&world, x, z);
            Some(world.get_block_state_id(pos))
        })
        .map_or(-1, i32::from)
}

/// Fast-path FFI entrypoint to write a block state ID (`u16`) directly
/// without Protobuf serialization or String parsing.
#[unsafe(no_mangle)]
pub extern "C" fn ffi_fast_set_block_state_id(
    world_msb: i64,
    world_lsb: i64,
    x: i32,
    y: i32,
    z: i32,
    state_id: i32,
    apply_physics: i32,
) -> i32 {
    refusable(|| {
        if !(0..=65535).contains(&state_id) {
            return 0;
        }
        let Some(world) = find_world_by_pair(world_msb, world_lsb) else {
            return 0;
        };

        let chunk_x = x.div_euclid(16);
        let chunk_z = z.div_euclid(16);
        if !world.is_chunk_loaded(chunk_x, chunk_z) {
            let _ = world.get_chunk_at_async(chunk_x, chunk_z);
        }

        let flags = if apply_physics != 0 {
            WitBlockFlags::NOTIFY_NEIGHBORS | WitBlockFlags::NOTIFY_LISTENERS
        } else {
            WitBlockFlags::NOTIFY_LISTENERS
        };
        // No `NativeBridgeWriteGuard`: on Paper `Level.setBlock` fires `BlockPhysicsEvent` for the
        // block and its neighbours, so the events of this write must reach plugins.
        world.set_block_state(WitBlockPos { x, y, z }, state_id as u16, flags);
        1
    })
}

/// Fast-path FFI entrypoint to teleport an entity or player by UUID (`msb`, `lsb`).
#[unsafe(no_mangle)]
pub extern "C" fn ffi_fast_teleport_entity(
    entity_msb: i64,
    entity_lsb: i64,
    world_msb: i64,
    world_lsb: i64,
    x: f64,
    y: f64,
    z: f64,
    yaw: f32,
    pitch: f32,
) -> i32 {
    refusable(|| {
        let Some(ctx) = CALLBACK_CONTEXT.get() else {
            return 0;
        };
        let entity_uuid = uuid::Uuid::from_u64_pair(entity_msb as u64, entity_lsb as u64);
        let position = (x, y, z);
        let _guard = NativeBridgeWriteGuard::enter();

        if let Some(moved) = with_player_uuid(entity_uuid, |player| {
            let target_world = if world_msb != 0 || world_lsb != 0 {
                let world_uuid = uuid::Uuid::from_u64_pair(world_msb as u64, world_lsb as u64);
                ctx.server
                    .get_all_worlds()
                    .into_iter()
                    .find(|w| from_wit_uuid(w.get_uuid()) == world_uuid)
                    .unwrap_or_else(|| player.get_world())
            } else {
                player.get_world()
            };
            if player.is_sleeping() {
                // Paper moves a player out of bed before the bridge reports the waking.
                player.wake_up();
            }
            player.teleport(position, Some(yaw), Some(pitch), target_world)
        }) {
            return i32::from(moved);
        }

        let wit_uuid = to_wit_uuid(entity_uuid);
        for world in ctx.server.get_all_worlds() {
            if let Some(entity) = world.get_entity_by_uuid(wit_uuid) {
                let target_world = if world_msb != 0 || world_lsb != 0 {
                    let world_uuid = uuid::Uuid::from_u64_pair(world_msb as u64, world_lsb as u64);
                    ctx.server
                        .get_all_worlds()
                        .into_iter()
                        .find(|w| from_wit_uuid(w.get_uuid()) == world_uuid)
                        .unwrap_or(world)
                } else {
                    world
                };
                return i32::from(entity.teleport_with_rotation(
                    position,
                    yaw,
                    pitch,
                    target_world,
                ));
            }
        }

        0
    })
}

/// Fast-path FFI entrypoint to update an entity's or player's velocity by UUID (`msb`, `lsb`).
#[unsafe(no_mangle)]
pub extern "C" fn ffi_fast_set_entity_velocity(
    entity_msb: i64,
    entity_lsb: i64,
    vx: f64,
    vy: f64,
    vz: f64,
) -> i32 {
    refusable(|| {
        let velocity = (vx, vy, vz);
        let entity_uuid = uuid::Uuid::from_u64_pair(entity_msb as u64, entity_lsb as u64);

        if let Some(()) = with_player_uuid(entity_uuid, |player| {
            player.set_velocity(velocity);
        }) {
            return 1;
        }

        let Some(ctx) = CALLBACK_CONTEXT.get() else {
            return 0;
        };
        let Some(entity) = ctx.server.get_entity_by_uuid(to_wit_uuid(entity_uuid)) else {
            return 0;
        };
        entity.set_velocity(velocity);
        1
    })
}

/// Fast-path FFI entrypoint to read an entity's or player's live position, velocity, and rotation
/// directly into an 8-element `f64` buffer (`[x, y, z, vx, vy, vz, yaw, pitch]`).
///
/// # Safety
/// `out_ptr` must be either null or valid for writes of `8 * size_of::<f64>()` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ffi_fast_sync_entity_state(
    entity_msb: i64,
    entity_lsb: i64,
    out_ptr: *mut f64,
) -> i32 {
    // Only reads: a host call that fails gives no value.
    let _scope = crate::host_scope::HostScope::enter();
    if out_ptr.is_null() {
        return 0;
    }
    let entity_uuid = uuid::Uuid::from_u64_pair(entity_msb as u64, entity_lsb as u64);

    if let Some(()) = with_player_uuid(entity_uuid, |player| {
        let base = player.as_entity();
        let (x, y, z) = base.get_position();
        let (vx, vy, vz) = base.get_velocity();
        let yaw = f64::from(base.get_yaw());
        let pitch = f64::from(base.get_pitch());
        unsafe {
            *out_ptr.add(0) = x;
            *out_ptr.add(1) = y;
            *out_ptr.add(2) = z;
            *out_ptr.add(3) = vx;
            *out_ptr.add(4) = vy;
            *out_ptr.add(5) = vz;
            *out_ptr.add(6) = yaw;
            *out_ptr.add(7) = pitch;
        }
    }) {
        return 1;
    }

    let Some(ctx) = CALLBACK_CONTEXT.get() else {
        return 0;
    };
    let Some(entity) = ctx.server.get_entity_by_uuid(to_wit_uuid(entity_uuid)) else {
        return 0;
    };
    let (x, y, z) = entity.get_position();
    let (vx, vy, vz) = entity.get_velocity();
    let yaw = f64::from(entity.get_yaw());
    let pitch = f64::from(entity.get_pitch());
    unsafe {
        *out_ptr.add(0) = x;
        *out_ptr.add(1) = y;
        *out_ptr.add(2) = z;
        *out_ptr.add(3) = vx;
        *out_ptr.add(4) = vy;
        *out_ptr.add(5) = vz;
        *out_ptr.add(6) = yaw;
        *out_ptr.add(7) = pitch;
    }
    1
}

/// Fast-path FFI entrypoint to enqueue a raw outbound packet to a player's network connection
/// without Protobuf `SendRawPacketRequest` / `ByteString` serialization.
///
/// # Safety
/// `data_ptr` must be valid for reads of `data_len` bytes when `data_len > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ffi_fast_send_raw_packet(
    player_msb: i64,
    player_lsb: i64,
    data_ptr: *const u8,
    data_len: i32,
) -> i32 {
    refusable(|| {
        if data_ptr.is_null() || data_len <= 0 {
            return 0;
        }
        let slice = unsafe { std::slice::from_raw_parts(data_ptr, data_len as usize) };
        let player_uuid = uuid::Uuid::from_u64_pair(player_msb as u64, player_lsb as u64);

        if let Some(()) = with_player_uuid(player_uuid, |player| {
            if let Some(java_player) = player.as_java() {
                java_player.send_raw_packet_data_unobserved(slice);
            }
        }) {
            1
        } else {
            0
        }
    })
}

/// Fast-path FFI entrypoint to load (and optionally generate) a chunk in Pumpkin.
#[unsafe(no_mangle)]
pub extern "C" fn ffi_fast_load_chunk(
    world_msb: i64,
    world_lsb: i64,
    chunk_x: i32,
    chunk_z: i32,
    generate: i32,
) -> i32 {
    refusable(|| {
        let Some(world) = find_world_by_pair(world_msb, world_lsb) else {
            return 0;
        };

        if world.is_chunk_loaded(chunk_x, chunk_z) {
            return 1;
        }
        if world.load_chunk(chunk_x, chunk_z, generate != 0).is_some() {
            1
        } else {
            0
        }
    })
}

/// Fast-path FFI entrypoint to check if a chunk is loaded in memory or generated on disk.
#[unsafe(no_mangle)]
pub extern "C" fn ffi_fast_is_chunk_generated(
    world_msb: i64,
    world_lsb: i64,
    chunk_x: i32,
    chunk_z: i32,
) -> i32 {
    refusable(|| {
        let Some(world) = find_world_by_pair(world_msb, world_lsb) else {
            return 0;
        };
        i32::from(world.is_chunk_generated(chunk_x, chunk_z))
    })
}

/// What a fast-path function returns when the server refused one of its host calls (an
/// asynchronous world write); Java throws an `IllegalStateException` for it.
const REFUSED: i32 = -2;

/// Runs a fast-path callback that writes, see [`REFUSED`].
fn refusable(body: impl FnOnce() -> i32) -> i32 {
    let scope = crate::host_scope::HostScope::enter();
    let result = body();
    if scope.finish().is_some() {
        REFUSED
    } else {
        result
    }
}

pub fn initialize_fast_path_callbacks(env: &mut jni::Env) -> anyhow::Result<()> {
    let args = [
        jni::objects::JValue::Long(ffi_fast_get_block_state_id as *const () as i64),
        jni::objects::JValue::Long(ffi_fast_set_block_state_id as *const () as i64),
        jni::objects::JValue::Long(ffi_fast_teleport_entity as *const () as i64),
        jni::objects::JValue::Long(ffi_fast_set_entity_velocity as *const () as i64),
        jni::objects::JValue::Long(ffi_fast_set_packet_interception as *const () as i64),
        jni::objects::JValue::Long(ffi_fast_sync_entity_state as *const () as i64),
        jni::objects::JValue::Long(ffi_fast_send_raw_packet as *const () as i64),
        jni::objects::JValue::Long(ffi_fast_register_upcalls as *const () as i64),
        jni::objects::JValue::Long(ffi_fast_load_chunk as *const () as i64),
        jni::objects::JValue::Long(ffi_fast_is_chunk_generated as *const () as i64),
        jni::objects::JValue::Long(ffi_wire_emit as *const () as i64),
        jni::objects::JValue::Long(ffi_wire_is_open as *const () as i64),
    ];
    if let Err(e) = env.call_static_method(
        jni::jni_str!("org/patchbukkit/bridge/NativeFastPathFfi"),
        jni::jni_str!("init"),
        jni::jni_sig!("(JJJJJJJJJJJJ)V"),
        &args,
    ) {
        env.exception_describe();
        env.exception_clear();
        return Err(anyhow::anyhow!(
            "Failed to initialize NativeFastPathFfi: {e:?}"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod wire_tests {
    use super::*;

    #[test]
    fn varint_round_trip() {
        for id in [0, 1, 127, 128, 300, 16_384, 0x001F_FFFF] {
            let mut buf = Vec::new();
            write_varint(id, &mut buf);
            buf.extend_from_slice(&[0xAA, 0xBB]);
            let (decoded, rest) = read_varint(&buf).expect("valid varint");
            assert_eq!(decoded, id);
            assert_eq!(rest, &[0xAA, 0xBB]);
        }
        assert!(read_varint(&[]).is_none());
        assert!(read_varint(&[0x80, 0x80, 0x80, 0x80, 0x80, 0x00]).is_none());
    }

    #[test]
    fn wire_capture_collects_same_connection_and_thread() {
        let guard = WireCaptureGuard::enter(55);
        let mut pkt1 = Vec::new();
        write_varint(0x12, &mut pkt1);
        pkt1.extend_from_slice(b"hello");

        let mut pkt2 = Vec::new();
        write_varint(0x34, &mut pkt2);
        pkt2.extend_from_slice(b"world");

        unsafe {
            ffi_wire_emit(55, 1, pkt1.as_ptr(), pkt1.len() as i32);
            ffi_wire_emit(55, 0, pkt2.as_ptr(), pkt2.len() as i32);
            // Different connection id is not captured in this guard.
            ffi_wire_emit(99, 1, pkt1.as_ptr(), pkt1.len() as i32);
        }

        let (to_client, to_server) = guard.finish();
        assert_eq!(to_client, vec![(0x12, b"hello".to_vec())]);
        assert_eq!(to_server, vec![(0x34, b"world".to_vec())]);
    }
}
