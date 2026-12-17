use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{
    Arc, Mutex, PoisonError, RwLock, Weak,
    atomic::{AtomicI32, AtomicUsize, Ordering},
};

use bytes::Bytes;
use pumpkin_data::packet::CURRENT_MC_VERSION;
use pumpkin_protocol::{RawPacket, codec::var_int::VarInt, ser::NetworkWriteExt};
use pumpkin_util::version::JavaMinecraftVersion;
use tokio::sync::mpsc::{self, UnboundedSender, error::TrySendError};
use tokio_util::sync::CancellationToken;

use super::outgoing::{InflightGuard, OutgoingPacket};

/// Bounded capacity of each per-connection push queue.
pub const PUSH_QUEUE_CAPACITY: usize = 4096;

#[derive(Debug, Default)]
struct VersionRegistryState {
    versions: BTreeMap<String, BTreeSet<JavaMinecraftVersion>>,
    /// Protocol numbers, so a translator can also serve versions this server does not know.
    wire_translated: BTreeMap<String, BTreeSet<i32>>,
}

enum ToClientSink {
    Pending(mpsc::Sender<Bytes>),
    Play {
        tx: UnboundedSender<OutgoingPacket>,
        inflight: Arc<AtomicUsize>,
    },
}

struct JavaConnectionHandle {
    close_token: CancellationToken,
    /// The protocol number of the handshake; 0 before it.
    protocol: AtomicI32,
    to_client: Mutex<ToClientSink>,
    to_server: mpsc::Sender<RawPacket>,
}

/// Active connection entry in [`JavaVersions`]. Dropping it removes the connection.
pub struct JavaConnectionRegistration {
    id: u64,
    handle: Arc<JavaConnectionHandle>,
    connections: Weak<RwLock<HashMap<u64, Arc<JavaConnectionHandle>>>>,
}

impl JavaConnectionRegistration {
    pub(crate) fn set_protocol(&self, protocol: i32) {
        self.handle.protocol.store(protocol, Ordering::Release);
    }

    /// Moves the `to_client` sink from `PendingConnection` to `JavaClient` without a gap
    /// and drains any queued pending packets into the play queue first.
    pub(crate) fn switch_to_play(
        &self,
        play_tx: UnboundedSender<OutgoingPacket>,
        mut pending_to_client_rx: mpsc::Receiver<Bytes>,
    ) {
        let inflight = Arc::new(AtomicUsize::new(0));
        let mut sink = self
            .handle
            .to_client
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // Replace the pending sender first so no concurrent push can enter the old queue.
        *sink = ToClientSink::Play {
            tx: play_tx.clone(),
            inflight: Arc::clone(&inflight),
        };
        while let Ok(framed) = pending_to_client_rx.try_recv() {
            let prev = inflight.fetch_add(1, Ordering::AcqRel);
            if prev >= PUSH_QUEUE_CAPACITY {
                inflight.fetch_sub(1, Ordering::AcqRel);
                self.handle.close_token.cancel();
                break;
            }
            let guard = InflightGuard::new(Arc::clone(&inflight));
            if play_tx
                .send(OutgoingPacket::pushed_raw(framed, guard))
                .is_err()
            {
                break;
            }
        }
    }
}

impl Drop for JavaConnectionRegistration {
    fn drop(&mut self) {
        if let Some(connections) = self.connections.upgrade() {
            connections
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&self.id);
        }
    }
}

fn frame_raw_packet(packet_id: i32, payload: &[u8]) -> Option<Bytes> {
    let mut framed = Vec::with_capacity(5 + payload.len());
    framed.write_var_int(&VarInt(packet_id)).ok()?;
    framed.extend_from_slice(payload);
    Some(framed.into())
}

/// Thread-safe registry for Java Minecraft client versions supported by plugins
/// and active Java connections for out-of-band packet pushing.
#[derive(Default)]
pub struct JavaVersions {
    state: RwLock<VersionRegistryState>,
    connections: Arc<RwLock<HashMap<u64, Arc<JavaConnectionHandle>>>>,
}

impl std::fmt::Debug for JavaVersions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = self.state.read().unwrap_or_else(PoisonError::into_inner);
        let conn_count = self
            .connections
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .len();
        f.debug_struct("JavaVersions")
            .field("versions", &state.versions)
            .field("wire_translated", &state.wire_translated)
            .field("active_connections", &conn_count)
            .finish()
    }
}

impl JavaVersions {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers the supported versions for a plugin.
    ///
    /// Any previous version registration for this plugin name is replaced.
    pub fn register(
        &self,
        plugin_name: &str,
        versions: impl IntoIterator<Item = JavaMinecraftVersion>,
    ) {
        self.register_if(plugin_name, versions, || true);
    }

    /// `register`, skipped once `open` returns false.
    pub(crate) fn register_if(
        &self,
        plugin_name: &str,
        versions: impl IntoIterator<Item = JavaMinecraftVersion>,
        open: impl FnOnce() -> bool,
    ) {
        let mut guard = self.state.write().unwrap_or_else(PoisonError::into_inner);
        // Checked under the lock, so an unload sweep can't miss the insert
        if !open() {
            return;
        }
        let set = guard.versions.entry(plugin_name.to_string()).or_default();
        set.clear();
        for version in versions {
            if version != JavaMinecraftVersion::Unknown {
                set.insert(version);
            }
        }
    }

    /// Registers versions as wire-translated in every state (including play) for a plugin.
    ///
    /// Any previous wire-translator registration for this plugin name is replaced.
    pub fn register_wire_translator(
        &self,
        plugin_name: &str,
        protocols: impl IntoIterator<Item = i32>,
    ) {
        self.register_wire_translator_if(plugin_name, protocols, || true);
    }

    /// `register_wire_translator`, skipped once `open` returns false.
    pub(crate) fn register_wire_translator_if(
        &self,
        plugin_name: &str,
        protocols: impl IntoIterator<Item = i32>,
        open: impl FnOnce() -> bool,
    ) {
        let mut guard = self.state.write().unwrap_or_else(PoisonError::into_inner);
        if !open() {
            return;
        }
        let set = guard
            .wire_translated
            .entry(plugin_name.to_string())
            .or_default();
        set.clear();
        let current = CURRENT_MC_VERSION.protocol_version();
        set.extend(
            protocols
                .into_iter()
                .filter(|&protocol| protocol > 0 && protocol != current),
        );
    }

    /// Unregisters all versions (both regular and wire-translated) for a plugin.
    pub fn unregister(&self, plugin_name: &str) {
        let mut guard = self.state.write().unwrap_or_else(PoisonError::into_inner);
        guard.versions.remove(plugin_name);
        guard.wire_translated.remove(plugin_name);
    }

    /// Returns whether any plugin has explicitly registered this version.
    #[must_use]
    pub fn is_registered(&self, version: JavaMinecraftVersion) -> bool {
        if version == JavaMinecraftVersion::Unknown {
            return false;
        }
        let guard = self.state.read().unwrap_or_else(PoisonError::into_inner);
        guard.versions.values().any(|set| set.contains(&version))
            || guard
                .wire_translated
                .values()
                .any(|set| set.contains(&version.protocol_version()))
    }

    /// Returns whether any plugin has registered this protocol as wire-translated.
    #[must_use]
    pub fn is_wire_translated(&self, protocol: i32) -> bool {
        let guard = self.state.read().unwrap_or_else(PoisonError::into_inner);
        guard
            .wire_translated
            .values()
            .any(|set| set.contains(&protocol))
    }

    /// Checks if a client version is admitted by either the server's current version
    /// or any loaded translation plugin.
    #[must_use]
    pub fn admits(&self, version: JavaMinecraftVersion) -> bool {
        if version == JavaMinecraftVersion::Unknown {
            return false;
        }
        if version == CURRENT_MC_VERSION {
            return true;
        }
        self.is_registered(version)
    }

    /// Checks if a client protocol number is admitted by either the server's current version
    /// or any loaded translation plugin.
    #[must_use]
    pub fn admits_protocol(&self, protocol: u32) -> bool {
        let version = JavaMinecraftVersion::from_protocol(protocol);
        if version != JavaMinecraftVersion::Unknown && self.admits(version) {
            return true;
        }

        let guard = self.state.read().unwrap_or_else(PoisonError::into_inner);
        let matches_protocol = |set: &BTreeSet<JavaMinecraftVersion>| {
            set.iter()
                .any(|v| u32::try_from(v.protocol_version()).is_ok_and(|p| p == protocol))
        };
        guard.versions.values().any(matches_protocol)
            || i32::try_from(protocol).is_ok_and(|protocol| {
                guard
                    .wire_translated
                    .values()
                    .any(|set| set.contains(&protocol))
            })
    }

    /// Registers an active Java connection so plugins can push translated packets or query it.
    pub(crate) fn register_connection(
        &self,
        id: u64,
        close_token: CancellationToken,
    ) -> (
        JavaConnectionRegistration,
        mpsc::Receiver<Bytes>,
        mpsc::Receiver<RawPacket>,
    ) {
        let (to_client_tx, to_client_rx) = mpsc::channel(PUSH_QUEUE_CAPACITY);
        let (to_server_tx, to_server_rx) = mpsc::channel(PUSH_QUEUE_CAPACITY);
        let handle = Arc::new(JavaConnectionHandle {
            close_token,
            protocol: AtomicI32::new(0),
            to_client: Mutex::new(ToClientSink::Pending(to_client_tx)),
            to_server: to_server_tx,
        });
        self.connections
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id, Arc::clone(&handle));
        let registration = JavaConnectionRegistration {
            id,
            handle,
            connections: Arc::downgrade(&self.connections),
        };
        (registration, to_client_rx, to_server_rx)
    }

    /// Queues an already-translated packet for a Java connection from any thread.
    ///
    /// On queue overflow (> 4096) the connection is closed and `false` is returned.
    #[must_use]
    pub fn push_connection_packet(
        &self,
        connection_id: u64,
        to_client: bool,
        packet_id: i32,
        payload: Bytes,
    ) -> bool {
        let handle = {
            let guard = self
                .connections
                .read()
                .unwrap_or_else(PoisonError::into_inner);
            guard.get(&connection_id).cloned()
        };
        let Some(handle) = handle else {
            return false;
        };
        if handle.close_token.is_cancelled() {
            return false;
        }

        if to_client {
            let Some(framed) = frame_raw_packet(packet_id, &payload) else {
                return false;
            };
            let sink = handle
                .to_client
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if handle.close_token.is_cancelled() {
                return false;
            }
            match &*sink {
                ToClientSink::Pending(tx) => match tx.try_send(framed) {
                    Ok(()) => true,
                    Err(TrySendError::Full(_)) => {
                        handle.close_token.cancel();
                        false
                    }
                    Err(TrySendError::Closed(_)) => false,
                },
                ToClientSink::Play { tx, inflight } => {
                    let prev = inflight.fetch_add(1, Ordering::AcqRel);
                    if prev >= PUSH_QUEUE_CAPACITY {
                        inflight.fetch_sub(1, Ordering::AcqRel);
                        handle.close_token.cancel();
                        return false;
                    }
                    let guard = InflightGuard::new(Arc::clone(inflight));
                    tx.send(OutgoingPacket::pushed_raw(framed, guard)).is_ok()
                }
            }
        } else {
            match handle.to_server.try_send(RawPacket {
                id: packet_id,
                payload,
            }) {
                Ok(()) => true,
                Err(TrySendError::Full(_)) => {
                    handle.close_token.cancel();
                    false
                }
                Err(TrySendError::Closed(_)) => false,
            }
        }
    }

    /// The protocol number the client of this connection speaks: 0 before its handshake, -1 when
    /// the connection is gone.
    #[must_use]
    pub fn connection_protocol(&self, connection_id: u64) -> i32 {
        self.connections
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&connection_id)
            .map_or(-1, |handle| handle.protocol.load(Ordering::Acquire))
    }

    /// Returns whether the Java connection is registered and has not been closed.
    #[must_use]
    pub fn is_connection_open(&self, connection_id: u64) -> bool {
        let guard = self
            .connections
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        guard
            .get(&connection_id)
            .is_some_and(|handle| !handle.close_token.is_cancelled())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admits_current_mc_version() {
        let registry = JavaVersions::new();
        assert!(registry.admits(CURRENT_MC_VERSION));
        assert!(registry.admits_protocol(CURRENT_MC_VERSION.protocol_version() as u32));
    }

    #[test]
    fn admits_registered_version() {
        let registry = JavaVersions::new();
        assert!(!registry.admits(JavaMinecraftVersion::V_1_20_2));
        assert!(
            !registry.admits_protocol(JavaMinecraftVersion::V_1_20_2.protocol_version() as u32)
        );

        registry.register(
            "multiversion",
            vec![JavaMinecraftVersion::V_1_20_2, JavaMinecraftVersion::V_1_8],
        );
        assert!(registry.admits(JavaMinecraftVersion::V_1_20_2));
        assert!(registry.admits(JavaMinecraftVersion::V_1_8));
        assert!(registry.admits_protocol(JavaMinecraftVersion::V_1_20_2.protocol_version() as u32));
        assert!(registry.admits_protocol(JavaMinecraftVersion::V_1_8.protocol_version() as u32));

        // Unknown is never admitted
        assert!(!registry.admits(JavaMinecraftVersion::Unknown));

        // Unregister plugin
        registry.unregister("multiversion");
        assert!(!registry.admits(JavaMinecraftVersion::V_1_20_2));
        assert!(!registry.admits(JavaMinecraftVersion::V_1_8));
        assert!(registry.admits(CURRENT_MC_VERSION));
    }

    #[test]
    fn register_replaces_previous_list() {
        let registry = JavaVersions::new();
        registry.register("test_plugin", vec![JavaMinecraftVersion::V_1_8]);
        assert!(registry.admits(JavaMinecraftVersion::V_1_8));

        registry.register("test_plugin", vec![JavaMinecraftVersion::V_1_20_2]);
        assert!(!registry.admits(JavaMinecraftVersion::V_1_8));
        assert!(registry.admits(JavaMinecraftVersion::V_1_20_2));
    }

    #[test]
    fn wire_translator_registration_and_unload_removes_both() {
        let registry = JavaVersions::new();
        registry.register("bridge", [JavaMinecraftVersion::V_1_8]);
        registry.register_wire_translator(
            "bridge",
            [
                JavaMinecraftVersion::V_1_20_2.protocol_version(),
                CURRENT_MC_VERSION.protocol_version(),
                9999,
            ],
        );
        // Also a version this server does not know.
        assert!(registry.is_wire_translated(9999));
        assert!(registry.admits_protocol(9999));

        assert!(registry.admits(JavaMinecraftVersion::V_1_8));
        assert!(!registry.is_wire_translated(JavaMinecraftVersion::V_1_8.protocol_version()));

        assert!(registry.admits(JavaMinecraftVersion::V_1_20_2));
        assert!(registry.is_wire_translated(JavaMinecraftVersion::V_1_20_2.protocol_version()));
        assert!(registry.admits_protocol(JavaMinecraftVersion::V_1_20_2.protocol_version() as u32));

        // Current MC version (26.3) is never marked wire-translated.
        assert!(!registry.is_wire_translated(CURRENT_MC_VERSION.protocol_version()));

        // Unloading removes both regular and wire-translated registrations.
        registry.unregister("bridge");
        assert!(!registry.admits(JavaMinecraftVersion::V_1_8));
        assert!(!registry.admits(JavaMinecraftVersion::V_1_20_2));
        assert!(!registry.is_wire_translated(JavaMinecraftVersion::V_1_20_2.protocol_version()));
        assert!(registry.admits(CURRENT_MC_VERSION));
    }

    #[test]
    fn push_queue_order_and_overflow_closes_connection() {
        let registry = JavaVersions::new();
        let close_token = CancellationToken::new();
        let (reg, mut to_client_rx, mut to_server_rx) =
            registry.register_connection(42, close_token.clone());

        assert!(registry.is_connection_open(42));
        assert!(!registry.is_connection_open(99));

        // Order check: to_client and to_server.
        assert!(registry.push_connection_packet(42, true, 1, Bytes::from_static(b"a")));
        assert!(registry.push_connection_packet(42, true, 2, Bytes::from_static(b"bb")));
        assert!(registry.push_connection_packet(42, false, 10, Bytes::from_static(b"x")));
        assert!(registry.push_connection_packet(42, false, 11, Bytes::from_static(b"yy")));

        let c1 = to_client_rx.try_recv().expect("first client packet");
        let c2 = to_client_rx.try_recv().expect("second client packet");
        assert_eq!(&c1[..], &[1, b'a']);
        assert_eq!(&c2[..], &[2, b'b', b'b']);

        let s1 = to_server_rx.try_recv().expect("first server packet");
        let s2 = to_server_rx.try_recv().expect("second server packet");
        assert_eq!(s1.id, 10);
        assert_eq!(&s1.payload[..], b"x");
        assert_eq!(s2.id, 11);
        assert_eq!(&s2.payload[..], b"yy");

        // Overflow on to_server closes the connection.
        for i in 0..PUSH_QUEUE_CAPACITY {
            assert!(
                registry.push_connection_packet(42, false, i as i32, Bytes::new()),
                "push {i} should fit"
            );
        }
        assert!(!close_token.is_cancelled());
        assert!(!registry.push_connection_packet(42, false, 9999, Bytes::new()));
        assert!(close_token.is_cancelled());
        assert!(!registry.is_connection_open(42));

        drop(reg);
    }

    #[test]
    fn registration_survives_pending_to_play_without_gap() {
        let registry = JavaVersions::new();
        let close_token = CancellationToken::new();
        let (reg, to_client_rx, mut to_server_rx) =
            registry.register_connection(77, close_token.clone());

        // Queue packets before the Pending -> Play handoff.
        assert!(registry.push_connection_packet(77, true, 0x01, Bytes::from_static(b"pending")));
        assert!(registry.push_connection_packet(77, false, 0x10, Bytes::from_static(b"s1")));

        let (play_tx, mut play_rx) = tokio::sync::mpsc::unbounded_channel();
        reg.switch_to_play(play_tx, to_client_rx);
        assert!(registry.is_connection_open(77));

        // Queue packets after the handoff.
        assert!(registry.push_connection_packet(77, true, 0x02, Bytes::from_static(b"play")));
        assert!(registry.push_connection_packet(77, false, 0x11, Bytes::from_static(b"s2")));

        // Verify play_rx gets pending then play in FIFO order, both marked untranslated.
        let p1 = play_rx.try_recv().expect("drained pending packet");
        let p2 = play_rx.try_recv().expect("play packet");
        match p1 {
            OutgoingPacket::Data {
                data, translate, ..
            } => {
                assert!(!translate);
                assert_eq!(&data[..], &[0x01, b'p', b'e', b'n', b'd', b'i', b'n', b'g']);
            }
            OutgoingPacket::Flush => panic!("expected Data"),
        }
        match p2 {
            OutgoingPacket::Data {
                data, translate, ..
            } => {
                assert!(!translate);
                assert_eq!(&data[..], &[0x02, b'p', b'l', b'a', b'y']);
            }
            OutgoingPacket::Flush => panic!("expected Data"),
        }

        // Verify to_server_rx kept order across the handoff.
        let s1 = to_server_rx.try_recv().expect("s1");
        let s2 = to_server_rx.try_recv().expect("s2");
        assert_eq!((s1.id, &s1.payload[..]), (0x10, &b"s1"[..]));
        assert_eq!((s2.id, &s2.payload[..]), (0x11, &b"s2"[..]));

        // Play to_client overflow closes the connection.
        // `p1` and `p2` still count.
        for i in 0..PUSH_QUEUE_CAPACITY - 2 {
            assert!(registry.push_connection_packet(77, true, i as i32, Bytes::new()));
        }
        assert!(!registry.push_connection_packet(77, true, 5000, Bytes::new()));
        assert!(close_token.is_cancelled());
        assert!(!registry.is_connection_open(77));

        // Dropping registration removes the connection.
        drop(reg);
        assert!(!registry.is_connection_open(77));
        assert!(!registry.push_connection_packet(77, true, 1, Bytes::new()));
    }

    #[test]
    fn fake_translator_rewrites_ids_in_login_config_play_and_26_3_fires_nothing() {
        use crate::plugin::server::packet::{
            JavaConnectionPacketReceivedEvent, JavaConnectionPacketSentEvent,
        };
        use pumpkin_protocol::ConnectionState;

        let registry = JavaVersions::new();
        registry.register_wire_translator(
            "fake-via",
            [JavaMinecraftVersion::V_1_20_3.protocol_version()],
        );

        // Fake translator: client IDs are server 26.3 IDs + 0x10 in every state.
        let translate_in = |ver: JavaMinecraftVersion,
                            state: ConnectionState,
                            client_id: i32,
                            payload: &[u8],
                            events_fired: &mut usize|
         -> Option<(i32, Bytes)> {
            if !registry.is_wire_translated(ver.protocol_version()) {
                return Some((client_id, Bytes::copy_from_slice(payload)));
            }
            *events_fired += 1;
            let mut ev = JavaConnectionPacketReceivedEvent::new(
                1,
                ver,
                state,
                client_id,
                Bytes::copy_from_slice(payload),
            );
            ev.packet_id -= 0x10;
            (!ev.cancelled).then_some((ev.packet_id, ev.payload))
        };

        let translate_out = |ver: JavaMinecraftVersion,
                             state: ConnectionState,
                             server_id: i32,
                             payload: &[u8],
                             events_fired: &mut usize|
         -> Option<(i32, Bytes)> {
            if !registry.is_wire_translated(ver.protocol_version()) {
                return Some((server_id, Bytes::copy_from_slice(payload)));
            }
            *events_fired += 1;
            let mut ev = JavaConnectionPacketSentEvent::new(
                1,
                ver,
                state,
                server_id,
                Bytes::copy_from_slice(payload),
            );
            ev.packet_id += 0x10;
            (!ev.cancelled).then_some((ev.packet_id, ev.payload))
        };

        // Wire-translated client (1.20.3): translated in Login, Config, and Play.
        let mut fired_old = 0usize;
        for state in [
            ConnectionState::Login,
            ConnectionState::Config,
            ConnectionState::Play,
        ] {
            // Inbound: client sends 0x15 -> translator rewrites to 26.3 id 0x05.
            let (server_seen_id, _) = translate_in(
                JavaMinecraftVersion::V_1_20_3,
                state,
                0x15,
                b"in",
                &mut fired_old,
            )
            .expect("not cancelled");
            // Other plugin event (PacketReceivedEvent in play) sees 26.3 id 0x05.
            assert_eq!(server_seen_id, 0x05);

            // Outbound: other plugin event (PacketSentEvent) sees 26.3 id 0x07 first,
            // then writer task translates to client id 0x17.
            let plugin_seen_out_id = 0x07;
            let (wire_out_id, _) = translate_out(
                JavaMinecraftVersion::V_1_20_3,
                state,
                plugin_seen_out_id,
                b"out",
                &mut fired_old,
            )
            .expect("not cancelled");
            assert_eq!(wire_out_id, 0x17);
        }
        assert_eq!(fired_old, 6);

        // 26.3 client: fires nothing in any state.
        let mut fired_current = 0usize;
        for state in [
            ConnectionState::Login,
            ConnectionState::Config,
            ConnectionState::Play,
        ] {
            let (in_id, _) =
                translate_in(CURRENT_MC_VERSION, state, 0x05, b"in", &mut fired_current)
                    .expect("not cancelled");
            let (out_id, _) =
                translate_out(CURRENT_MC_VERSION, state, 0x07, b"out", &mut fired_current)
                    .expect("not cancelled");
            assert_eq!(in_id, 0x05);
            assert_eq!(out_id, 0x07);
        }
        assert_eq!(fired_current, 0);
    }
}
