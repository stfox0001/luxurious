use std::{
    net::SocketAddr,
    num::NonZero,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
    },
};

use bytes::Bytes;
use crossbeam::atomic::AtomicCell;
use pumpkin_config::networking::compression::CompressionInfo;
use pumpkin_data::packet::CURRENT_MC_VERSION;
use pumpkin_protocol::{
    ClientPacket, ConnectionState, PacketDecodeError, RawPacket, ServerPacket,
    codec::var_int::VarInt,
    java::{
        client::config::CConfigDisconnect,
        client::login::CLoginDisconnect,
        client::play::CPlayDisconnect,
        packet_decoder::TCPNetworkDecoder,
        packet_encoder::TCPNetworkEncoder,
        server::config::{
            SAcceptCodeOfConduct, SAcknowledgeFinishConfig, SClientInformationConfig,
            SConfigCookieResponse, SConfigPong, SConfigResourcePack, SKeepAlive, SKnownPacks,
            SPluginMessage,
        },
    },
    packet::MultiVersionJavaPacket,
    ser::{NetworkReadExt, NetworkReadSliceExt, NetworkWriteExt, ReadingError},
};
use pumpkin_util::{Hand, text::TextComponent, version::JavaMinecraftVersion};
use tokio::{
    io::{AsyncWrite, BufReader, BufWriter},
    net::TcpStream,
    sync::mpsc,
};
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, warn};

use crate::{
    entity::player::ChatMode,
    net::{
        EncryptionError, GameProfile, PacketHandlerResult, PacketRateLimiter, PlayerConfig,
        can_not_join,
    },
    plugin::server::packet::{JavaConnectionPacketReceivedEvent, JavaConnectionPacketSentEvent},
    server::Server,
};

use super::{JavaClient, JavaReadHalf, JavaWriteHalf, versions::JavaConnectionRegistration};

const BRAND_CHANNEL_PREFIX: &str = "minecraft:brand";

/// Receives from an optional channel; only polled while `Some` (guarded in `select!`).
async fn recv_opt<T>(rx: &mut Option<mpsc::Receiver<T>>) -> Option<T> {
    match rx.as_mut() {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

/// How long a connection may stay silent before login finishes.
///
/// Once a player is in game, [`JavaClient::progress_player_packets`] keeps the
/// connection honest with keep-alives. Nothing plays that role beforehand, and
/// accepted sockets have no TCP keep-alive either, so a peer that stops talking
/// without closing would otherwise hold its descriptor for the lifetime of the
/// server. The timer covers silence rather than the whole handshake: it is reset
/// on every packet, so a slow but progressing login is never cut off.
const HANDSHAKE_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Socket write buffer of a logged-in connection. Krypton-style (`lith::LARGE_WRITE_BUFFER`):
/// 64 KiB holds a busy tick's packets until the end-of-tick flush, so they reach the socket in
/// one or a few writes instead of one per 8 KiB (tokio's default).
pub(crate) const PLAY_WRITE_BUFFER: usize = 64 * 1024;

/// Gives a connection that finished login the larger socket write buffer.
///
/// Handshake, status and login keep tokio's 8 KiB, so sockets that never authenticate (pings,
/// half-open logins, floods) cost no more memory than before. The switch is read here, when the
/// writer task of a logged-in connection starts: turning it on or off later only affects
/// connections that log in afterwards. Only an empty buffer is swapped (`send_packet_now` flushes
/// every login packet), so no byte is held back or reordered; otherwise the 8 KiB one stays.
pub(crate) fn play_write_buffer<W: AsyncWrite + Unpin>(
    encoder: TCPNetworkEncoder<BufWriter<W>>,
) -> TCPNetworkEncoder<BufWriter<W>> {
    if !pumpkin_util::lith::LARGE_WRITE_BUFFER.on() || !encoder.writer().buffer().is_empty() {
        return encoder;
    }
    encoder.map_writer(|buffer| BufWriter::with_capacity(PLAY_WRITE_BUFFER, buffer.into_inner()))
}

pub struct PendingConnection {
    pub id: u64,
    pub address: SocketAddr,
    pub server_address: String,
    pub version: AtomicCell<JavaMinecraftVersion>,
    pub connection_state: AtomicCell<ConnectionState>,
    pub close_token: CancellationToken,
    pub network_writer: TCPNetworkEncoder<BufWriter<JavaWriteHalf>>,
    pub network_reader: TCPNetworkDecoder<BufReader<JavaReadHalf>>,
    pub gameprofile: Option<GameProfile>,
    pub config: Option<PlayerConfig>,
    pub brand: Option<String>,
    pub packet_limiter: PacketRateLimiter,
    pub verify_token: Option<[u8; 4]>,
    /// The open key exchange of a 26.4 client.
    pub(super) key_exchange: Option<super::login::key_exchange::KeyExchange>,
    /// Decrypts the packets from a 26.4 client once it confirmed the encryption.
    pub(super) key_to_server: Option<super::login::key_exchange::StreamKey>,
    /// Connection options a 26.4 client has not confirmed yet, oldest first.
    pub(super) unconfirmed_options: std::collections::VecDeque<u8>,
    pub vine_challenge: Option<[u8; 16]>,
    pub velocity_message_id: Option<i32>,
    /// Whether a login was started. Used to reject a second `SLoginStart`, which
    /// would otherwise replace an already authenticated profile.
    pub login_started: bool,
    /// Whether `CLoginSuccess` has been sent, mirroring vanilla's
    /// `State::PROTOCOL_SWITCHING`. Login acknowledgement is only valid after it.
    pub login_success_sent: bool,
    /// Whether a plugin translates this connection on the wire in every state.
    pub wire_translated: AtomicBool,
    /// The protocol number of the handshake, also for versions this server does not know.
    pub protocol: i32,
    /// For the connection packet events.
    pub(crate) server: Weak<Server>,
    /// Keeps this connection registered in `JavaVersions` until it ends or moves to `JavaClient`.
    pub(crate) connection_registration: Option<JavaConnectionRegistration>,
    /// Out-of-band already-translated packets queued for the client before play.
    pub(crate) pushed_to_client_rx: Option<mpsc::Receiver<Bytes>>,
    /// Out-of-band already-translated packets queued for the server.
    pub(crate) pushed_to_server_rx: Option<mpsc::Receiver<RawPacket>>,
}

impl PendingConnection {
    #[must_use]
    pub fn new(
        tcp_stream: TcpStream,
        address: SocketAddr,
        id: u64,
        packet_limiter: PacketRateLimiter,
        server: Weak<Server>,
    ) -> Self {
        let (read, write) = tcp_stream.into_split();
        Self::from_transport(
            Box::new(read),
            Box::new(write),
            address,
            id,
            packet_limiter,
            server,
        )
    }

    /// A connection over any byte stream, such as the in-memory pipe of an integrated server.
    #[must_use]
    pub fn from_transport(
        read: JavaReadHalf,
        write: JavaWriteHalf,
        address: SocketAddr,
        id: u64,
        packet_limiter: PacketRateLimiter,
        server: Weak<Server>,
    ) -> Self {
        let close_token = CancellationToken::new();
        let (connection_registration, pushed_to_client_rx, pushed_to_server_rx) =
            if let Some(srv) = server.upgrade() {
                let (reg, to_client, to_server) = srv
                    .plugin_manager
                    .java_versions
                    .register_connection(id, close_token.clone());
                (Some(reg), Some(to_client), Some(to_server))
            } else {
                (None, None, None)
            };

        Self {
            id,
            address,
            server_address: String::new(),
            version: AtomicCell::new(CURRENT_MC_VERSION),
            connection_state: AtomicCell::new(ConnectionState::HandShake),
            close_token,
            network_writer: TCPNetworkEncoder::new(BufWriter::new(write)),
            network_reader: TCPNetworkDecoder::new(BufReader::new(read)),
            gameprofile: None,
            config: None,
            brand: None,
            packet_limiter,
            login_started: false,
            login_success_sent: false,
            verify_token: None,
            key_exchange: None,
            key_to_server: None,
            unconfirmed_options: std::collections::VecDeque::new(),
            vine_challenge: None,
            velocity_message_id: None,
            wire_translated: AtomicBool::new(false),
            protocol: CURRENT_MC_VERSION.protocol_version(),
            server,
            connection_registration,
            pushed_to_client_rx,
            pushed_to_server_rx,
        }
    }

    /// The protocol version used when encoding outgoing packets for this connection.
    #[must_use]
    pub fn encoding_version(&self) -> JavaMinecraftVersion {
        if self.wire_translated.load(Ordering::Acquire) {
            CURRENT_MC_VERSION
        } else {
            self.version.load()
        }
    }

    pub fn close(&self) {
        self.close_token.cancel();
    }

    pub fn is_closed(&self) -> bool {
        self.close_token.is_cancelled()
    }

    pub async fn await_close_interrupt(&self) {
        self.close_token.cancelled().await;
    }

    pub async fn set_encryption(&mut self, shared_secret: &[u8]) -> Result<(), EncryptionError> {
        let crypt_key: [u8; 16] = shared_secret
            .try_into()
            .map_err(|_| EncryptionError::SharedWrongLength)?;
        // Drain any already-queued out-of-band packets before switching the wire cipher.
        if !self.drain_pushed_to_client().await {
            return Err(EncryptionError::UnencryptedFlushFailed(
                "failed to write queued packets before encryption".to_string(),
            ));
        }
        // Drain all unencrypted outgoing bytes before switching the wire cipher.
        // A failed flush is fatal; the client must not see mixed wire modes.
        self.network_writer
            .flush()
            .await
            .map_err(|err| EncryptionError::UnencryptedFlushFailed(err.to_string()))?;
        self.network_writer
            .set_encryption(&crypt_key)
            .map_err(|_| EncryptionError::AlreadyEncrypted)?;
        self.network_reader
            .set_encryption(&crypt_key)
            .map_err(|_| EncryptionError::AlreadyEncrypted)?;
        Ok(())
    }

    pub fn set_compression(&mut self, compression: &CompressionInfo) {
        if compression.level > 9 {
            error!("Invalid compression level! Clients will not be able to read this!");
        }

        self.network_reader
            .set_compression(compression.threshold as usize);

        self.network_writer
            .set_compression((compression.threshold as usize, compression.level));
    }

    pub async fn get_packet(&mut self) -> Option<RawPacket> {
        let close_token = self.close_token.clone();
        let packet_result = tokio::select! {
            () = close_token.cancelled() => {
                debug!("Canceling pending connection packet processing");
                return None;
            },
            () = tokio::time::sleep(HANDSHAKE_IDLE_TIMEOUT) => {
                debug!(
                    "Client {} sent nothing for {}s before finishing login, dropping it",
                    self.id,
                    HANDSHAKE_IDLE_TIMEOUT.as_secs()
                );
                return None;
            },
            res = self.network_reader.get_raw_packet() => res,
        };

        match packet_result {
            Ok(packet) => Some(packet),
            Err(err) => {
                if !matches!(err, PacketDecodeError::ConnectionClosed) {
                    debug!("Failed to decode packet from client {}: {}", self.id, err);
                    let text = format!("Error while reading incoming packet {err}");
                    self.kick(TextComponent::text(text)).await;
                }
                None
            }
        }
    }

    /// Writes all currently queued out-of-band client packets directly without events.
    async fn drain_pushed_to_client(&mut self) -> bool {
        let mut drained = Vec::new();
        if let Some(rx) = self.pushed_to_client_rx.as_mut() {
            while let Ok(packet) = rx.try_recv() {
                drained.push(packet);
            }
        }
        for packet in drained {
            if let Err(err) = self.network_writer.write_packet(packet).await {
                warn!(
                    "Failed to send pushed packet to client {}: {}",
                    self.id, err
                );
                self.close();
                return false;
            }
        }
        true
    }

    /// Server for the connection packet events, only for clients below 26.3 after handshake.
    fn translating_server(&self) -> Option<Arc<Server>> {
        let version = self.version.load();
        if version == CURRENT_MC_VERSION {
            return None;
        }
        let state = self.connection_state.load();
        if state == ConnectionState::HandShake {
            return None;
        }
        let server = self.server.upgrade()?;
        if state == ConnectionState::Status
            && !self.wire_translated.load(Ordering::Acquire)
            && !server.plugin_manager.java_versions.is_registered(version)
        {
            return None;
        }
        Some(server)
    }

    /// Encoded as 26.3. `JavaConnectionPacketSentEvent` can rewrite it.
    pub async fn send_packet_now<P: ClientPacket>(&mut self, packet: &P) {
        if !self.drain_pushed_to_client().await {
            return;
        }
        let mut packet_buf = Vec::new();
        if let Err(err) =
            JavaClient::write_packet_for_version(packet, CURRENT_MC_VERSION, &mut packet_buf)
        {
            error!("Failed to write packet: {err:?}");
            return;
        }
        let (payload, extras) = self.translate_outgoing(Bytes::from(packet_buf)).await;
        if let Some(payload) = payload
            && let Err(err) = self.network_writer.write_packet(payload).await
        {
            warn!("Failed to send packet to client {}: {}", self.id, err);
            self.close();
            return;
        }
        for extra in extras {
            if let Err(err) = self.network_writer.write_packet(extra).await {
                warn!("Failed to send extra packet to client {}: {}", self.id, err);
                self.close();
                return;
            }
        }
        if !self.drain_pushed_to_client().await {
            return;
        }
        if let Err(err) = self.network_writer.flush().await {
            warn!("Failed to flush packet for client {}: {}", self.id, err);
            self.close();
        }
    }

    /// Sends a packet as it is, past the plugins that translate the others.
    pub(super) async fn send_login_packet(&mut self, packet_id: i32, payload: &[u8]) {
        if !self.drain_pushed_to_client().await {
            return;
        }
        let Some(packet) = Self::frame_raw_packet(packet_id, payload) else {
            return;
        };
        let sent = match self.network_writer.write_packet(packet).await {
            Ok(()) => self.network_writer.flush().await.map_err(|e| e.to_string()),
            Err(err) => Err(err.to_string()),
        };
        if let Err(err) = sent {
            warn!("Failed to send packet to client {}: {err}", self.id);
            self.close();
        }
    }

    fn frame_raw_packet(packet_id: i32, payload: &[u8]) -> Option<Bytes> {
        let mut framed = Vec::with_capacity(5 + payload.len());
        framed.write_var_int(&VarInt(packet_id)).ok()?;
        framed.extend_from_slice(payload);
        Some(framed.into())
    }

    /// `JavaConnectionPacketSentEvent` with the 26.3 packet. `(None, extras)` when cancelled.
    async fn translate_outgoing(&self, packet_data: Bytes) -> (Option<Bytes>, Vec<Bytes>) {
        let Some(server) = self.translating_server() else {
            return (Some(packet_data), Vec::new());
        };
        if !server
            .plugin_manager
            .has_handlers::<JavaConnectionPacketSentEvent>()
        {
            return (Some(packet_data), Vec::new());
        }

        let mut reader = &packet_data[..];
        let Ok(packet_id) = reader.get_var_int() else {
            return (Some(packet_data), Vec::new());
        };
        let payload = packet_data.slice(packet_data.len() - reader.len()..);
        let mut event = JavaConnectionPacketSentEvent::new(
            self.id,
            self.version.load(),
            self.connection_state.load(),
            packet_id.0,
            payload,
        );
        event = server.plugin_manager.fire(&server, event).await;
        let extras = event
            .extra_packets
            .iter()
            .filter_map(|(id, payload)| Self::frame_raw_packet(*id, payload))
            .collect();
        if event.cancelled {
            return (None, extras);
        }

        (
            Self::frame_raw_packet(event.packet_id, &event.payload),
            extras,
        )
    }

    /// `JavaConnectionPacketReceivedEvent` with the client's packet; handlers rewrite it to 26.3.
    /// `None` when cancelled.
    async fn translate_incoming(&self, packet: &RawPacket) -> Option<RawPacket> {
        let unchanged = || RawPacket {
            id: packet.id,
            payload: packet.payload.clone(),
        };
        let Some(server) = self.translating_server() else {
            return Some(unchanged());
        };
        if !server
            .plugin_manager
            .has_handlers::<JavaConnectionPacketReceivedEvent>()
        {
            return Some(unchanged());
        }

        let mut event = JavaConnectionPacketReceivedEvent::new(
            self.id,
            self.version.load(),
            self.connection_state.load(),
            packet.id,
            packet.payload.clone(),
        );
        event = server.plugin_manager.fire(&server, event).await;
        (!event.cancelled).then(|| RawPacket {
            id: event.packet_id,
            payload: event.payload,
        })
    }

    pub async fn kick(&mut self, reason: TextComponent) {
        match self.connection_state.load() {
            ConnectionState::Login => {
                self.send_packet_now(&CLoginDisconnect::new(
                    serde_json::to_string(&reason.0).unwrap_or_else(|_| String::new()),
                ))
                .await;
            }
            ConnectionState::Config => {
                self.send_packet_now(&CConfigDisconnect::new(&reason.get_text()))
                    .await;
            }
            ConnectionState::Play => {
                self.send_packet_now(&CPlayDisconnect::new(&reason)).await;
            }
            _ => {}
        }
        debug!("Closing connection for {}", self.id);
        self.close();
    }

    async fn read_haproxy_header(&mut self) -> bool {
        let Some(reader) = self.network_reader.reader_mut() else {
            return false;
        };
        let close_token = self.close_token.clone();
        let result = tokio::select! {
            () = close_token.cancelled() => {
                debug!("Canceling pending connection HAProxy header read");
                return false;
            },
            () = tokio::time::sleep(HANDSHAKE_IDLE_TIMEOUT) => {
                debug!(
                    "Client {} sent no HAProxy header for {}s, dropping it",
                    self.id,
                    HANDSHAKE_IDLE_TIMEOUT.as_secs()
                );
                return false;
            },
            res = crate::net::proxy::haproxy::read_header(reader) => res,
        };

        match result {
            Ok(Some(address)) => {
                debug!("Updated address from HAProxy header for client {}", self.id);
                self.address = address;
                true
            }
            Ok(None) => true,
            Err(err) => {
                debug!(
                    "Failed to read HAProxy header from client {}: {}",
                    self.id, err
                );
                false
            }
        }
    }

    /// Waits for the next packet to handle: pushed-to-server packets first, otherwise wire packets.
    /// Also writes any out-of-band pushed-to-client packets immediately while waiting.
    async fn next_incoming_packet(&mut self) -> Option<(RawPacket, bool)> {
        loop {
            if self.close_token.is_cancelled() {
                return None;
            }
            if !self.drain_pushed_to_client().await {
                return None;
            }
            // Pushed-to-server packets run right after the packet just handled, before the next wire read.
            if let Some(rx) = self.pushed_to_server_rx.as_mut()
                && let Ok(packet) = rx.try_recv()
            {
                return Some((packet, true));
            }

            let close_token = self.close_token.clone();
            let has_server_rx = self.pushed_to_server_rx.is_some();
            let has_client_rx = self.pushed_to_client_rx.is_some();

            enum PendingStep {
                Closed,
                Timeout,
                PushedToServer(Option<RawPacket>),
                PushedToClient(Option<Bytes>),
                Wire(Result<RawPacket, PacketDecodeError>),
            }

            let step = tokio::select! {
                biased;
                () = close_token.cancelled() => PendingStep::Closed,
                opt = recv_opt(&mut self.pushed_to_server_rx), if has_server_rx => {
                    PendingStep::PushedToServer(opt)
                }
                opt = recv_opt(&mut self.pushed_to_client_rx), if has_client_rx => {
                    PendingStep::PushedToClient(opt)
                }
                () = tokio::time::sleep(HANDSHAKE_IDLE_TIMEOUT) => PendingStep::Timeout,
                res = self.network_reader.get_raw_packet() => PendingStep::Wire(res),
            };

            match step {
                PendingStep::Closed => {
                    debug!("Canceling pending connection packet processing");
                    return None;
                }
                PendingStep::Timeout => {
                    debug!(
                        "Client {} sent nothing for {}s before finishing login, dropping it",
                        self.id,
                        HANDSHAKE_IDLE_TIMEOUT.as_secs()
                    );
                    return None;
                }
                PendingStep::PushedToServer(Some(packet)) => return Some((packet, true)),
                PendingStep::PushedToServer(None) => {
                    self.pushed_to_server_rx = None;
                }
                PendingStep::PushedToClient(Some(packet)) => {
                    if let Err(err) = self.network_writer.write_packet(packet).await {
                        warn!(
                            "Failed to send pushed packet to client {}: {}",
                            self.id, err
                        );
                        self.close();
                        return None;
                    }
                    if !self.drain_pushed_to_client().await {
                        return None;
                    }
                    if let Err(err) = self.network_writer.flush().await {
                        warn!(
                            "Failed to flush pushed packet for client {}: {}",
                            self.id, err
                        );
                        self.close();
                        return None;
                    }
                }
                PendingStep::PushedToClient(None) => {
                    self.pushed_to_client_rx = None;
                }
                PendingStep::Wire(Ok(packet)) => return Some((packet, false)),
                PendingStep::Wire(Err(err)) => {
                    if !matches!(err, PacketDecodeError::ConnectionClosed) {
                        debug!("Failed to decode packet from client {}: {}", self.id, err);
                        let text = format!("Error while reading incoming packet {err}");
                        self.kick(TextComponent::text(text)).await;
                    }
                    return None;
                }
            }
        }
    }

    pub async fn handle_login_sequence(&mut self, server: &Arc<Server>) -> PacketHandlerResult {
        if server.advanced_config.networking.proxy.enabled
            && server.advanced_config.networking.proxy.haproxy.enabled
            && !self.read_haproxy_header().await
        {
            return PacketHandlerResult::Stop;
        }

        while let Some((packet, from_push)) = self.next_incoming_packet().await {
            if !from_push && !self.packet_limiter.check_packet() {
                warn!(
                    "Pending client {} exceeded packet rate limit (rate: {}/s)",
                    self.id,
                    self.packet_limiter.max_rate()
                );
                self.kick(TextComponent::text(
                    server
                        .advanced_config
                        .networking
                        .java
                        .packet_limiter
                        .kick_message
                        .clone(),
                ))
                .await;
                return PacketHandlerResult::Stop;
            }

            match self.handle_packet_inner(server, &packet, !from_push).await {
                Ok(result) => {
                    if let Some(result) = result {
                        return result;
                    }
                }
                Err(error) => {
                    let text = format!("Error while reading incoming packet {error}");
                    debug!(
                        "Failed to read incoming packet with id {}: {}",
                        packet.id, error
                    );
                    self.kick(TextComponent::text(text)).await;
                }
            }
        }
        PacketHandlerResult::Stop
    }

    pub async fn handle_packet(
        &mut self,
        server: &Arc<Server>,
        packet: &RawPacket,
    ) -> Result<Option<PacketHandlerResult>, ReadingError> {
        self.handle_packet_inner(server, packet, true).await
    }

    async fn handle_packet_inner(
        &mut self,
        server: &Arc<Server>,
        packet: &RawPacket,
        translate: bool,
    ) -> Result<Option<PacketHandlerResult>, ReadingError> {
        if translate && let Some(result) = self.handle_option_login(server, packet).await {
            return Ok(result);
        }
        let translated;
        let packet = if translate {
            let Some(p) = self.translate_incoming(packet).await else {
                return Ok(None);
            };
            translated = p;
            &translated
        } else {
            packet
        };
        match self.connection_state.load() {
            ConnectionState::HandShake => self.handle_handshake_packet(server, packet).await,
            ConnectionState::Status => self.handle_status_packet(server, packet).await,
            ConnectionState::Login | ConnectionState::Transfer => {
                self.handle_login_packet(server, packet).await
            }
            ConnectionState::Config => self.handle_config_packet(server, packet).await,
            ConnectionState::Play => Ok(None),
        }
    }

    async fn handle_handshake_packet(
        &mut self,
        server: &Arc<Server>,
        packet: &RawPacket,
    ) -> Result<Option<PacketHandlerResult>, ReadingError> {
        debug!("Handling handshake group");
        let mut payload = &packet.payload[..];
        match packet.id {
            0 => {
                self.handle_handshake(
                    server,
                    pumpkin_protocol::java::server::handshake::SHandShake::read(
                        &mut payload,
                        &CURRENT_MC_VERSION,
                    )?,
                )
                .await;
                Ok(None)
            }
            _ => Err(ReadingError::Message(format!(
                "Failed to handle packet id {} in Handshake State",
                packet.id
            ))),
        }
    }

    async fn handle_status_packet(
        &mut self,
        server: &Arc<Server>,
        packet: &RawPacket,
    ) -> Result<Option<PacketHandlerResult>, ReadingError> {
        debug!("Handling status group");
        let mut payload = &packet.payload[..];
        let version = CURRENT_MC_VERSION;

        match packet.id {
            id if id == pumpkin_protocol::java::server::status::SStatusRequest::to_id(version) => {
                self.handle_status_request(server).await;
                Ok(None)
            }
            id if id
                == pumpkin_protocol::java::server::status::SStatusPingRequest::to_id(version) =>
            {
                self.handle_ping_request(
                    pumpkin_protocol::java::server::status::SStatusPingRequest::read(
                        &mut payload,
                        &version,
                    )?,
                )
                .await;
                Ok(None)
            }
            _ => Err(ReadingError::Message(format!(
                "Failed to handle java client packet id {} in Status State",
                packet.id
            ))),
        }
    }

    async fn handle_login_packet(
        &mut self,
        server: &Arc<Server>,
        packet: &RawPacket,
    ) -> Result<Option<PacketHandlerResult>, ReadingError> {
        debug!("Handling login group");
        let mut payload = &packet.payload[..];
        let version = CURRENT_MC_VERSION;

        match packet.id {
            id if id == pumpkin_protocol::java::server::login::SLoginStart::to_id(version) => {
                Ok(self
                    .handle_login_start(
                        server,
                        pumpkin_protocol::java::server::login::SLoginStart::read(
                            &mut payload,
                            &version,
                        )?,
                    )
                    .await)
            }
            id if id
                == pumpkin_protocol::java::server::login::SEncryptionResponse::to_id(version) =>
            {
                Ok(self
                    .handle_encryption_response(
                        server,
                        pumpkin_protocol::java::server::login::SEncryptionResponse::read(
                            &mut payload,
                            &version,
                        )?,
                    )
                    .await)
            }
            id if id
                == pumpkin_protocol::java::server::login::SLoginPluginResponse::to_id(version) =>
            {
                Ok(self
                    .handle_plugin_response(
                        server,
                        pumpkin_protocol::java::server::login::SLoginPluginResponse::read(
                            &mut payload,
                            &version,
                        )?,
                    )
                    .await)
            }
            id if id
                == pumpkin_protocol::java::server::login::SLoginCookieResponse::to_id(version) =>
            {
                self.handle_login_cookie_response(
                    &pumpkin_protocol::java::server::login::SLoginCookieResponse::read(
                        &mut payload,
                        &version,
                    )?,
                );
                Ok(None)
            }
            id if id
                == pumpkin_protocol::java::server::login::SLoginAcknowledged::to_id(version) =>
            {
                Ok(self.handle_login_acknowledged(server).await)
            }
            _ => Err(ReadingError::Message(format!(
                "Failed to handle packet id {} in Login State",
                packet.id
            ))),
        }
    }

    async fn handle_config_packet(
        &mut self,
        server: &Arc<Server>,
        packet: &RawPacket,
    ) -> Result<Option<PacketHandlerResult>, ReadingError> {
        debug!("Handling config group");
        let mut payload = &packet.payload[..];
        let version = CURRENT_MC_VERSION;

        match packet.id {
            id if id == SClientInformationConfig::to_id(version) => {
                self.handle_client_information_config(SClientInformationConfig::read(
                    &mut payload,
                    &version,
                )?)
                .await;
                Ok(None)
            }
            id if id == SPluginMessage::to_id(version) => {
                self.handle_plugin_message(SPluginMessage::read(&mut payload, &version)?)
                    .await;
                Ok(None)
            }
            id if id == SAcknowledgeFinishConfig::to_id(version) => {
                let Some(profile) = self.gameprofile.clone() else {
                    return Ok(Some(PacketHandlerResult::Stop));
                };
                let config = self.config.clone().unwrap_or_default();
                self.connection_state.store(ConnectionState::Play);
                if let Some(reason) = can_not_join(&profile, &self.address, server).await {
                    self.kick(reason).await;
                    Ok(Some(PacketHandlerResult::Stop))
                } else {
                    Ok(Some(PacketHandlerResult::ReadyToPlay(profile, config)))
                }
            }
            id if id == SKnownPacks::to_id(version) => {
                self.handle_known_packs(server).await;
                Ok(None)
            }
            id if id == SKeepAlive::to_id(version) => {
                let _keep_alive = SKeepAlive::read(&mut payload, &version)?;
                Ok(None)
            }
            id if id == SConfigResourcePack::to_id(version) => {
                self.handle_resource_pack_response(
                    server,
                    SConfigResourcePack::read(&mut payload, &version)?,
                )
                .await;
                Ok(None)
            }
            id if id == SConfigCookieResponse::to_id(version) => {
                self.handle_config_cookie_response(&SConfigCookieResponse::read(
                    &mut payload,
                    &version,
                )?);
                Ok(None)
            }
            id if id == SConfigPong::to_id(version) => {
                let _pong = SConfigPong::read(&mut payload, &version)?;
                Ok(None)
            }
            id if id == SAcceptCodeOfConduct::to_id(version) => {
                let _accept = SAcceptCodeOfConduct::read(&mut payload, &version)?;
                Ok(None)
            }
            _ => Err(ReadingError::Message(format!(
                "Failed to handle packet id {} in Config State",
                packet.id
            ))),
        }
    }

    pub async fn handle_client_information_config(
        &mut self,
        client_information: SClientInformationConfig<'_>,
    ) {
        debug!("Handling client settings");
        if let (Ok(main_hand), Ok(chat_mode)) = (
            Hand::try_from(client_information.main_hand.0),
            ChatMode::try_from(client_information.chat_mode.0),
        ) {
            self.config = Some(PlayerConfig {
                locale: client_information.locale.to_string(),
                view_distance: NonZero::new(client_information.view_distance as u8)
                    .unwrap_or(NonZero::<u8>::MIN),
                chat_mode,
                chat_colors: client_information.chat_colors,
                skin_parts: client_information.skin_parts,
                main_hand,
                text_filtering: client_information.text_filtering,
                server_listing: client_information.server_listing,
            });
        } else {
            self.kick(TextComponent::text("Invalid hand or chat type"))
                .await;
        }
    }

    pub async fn handle_plugin_message(&mut self, plugin_message: SPluginMessage<'_>) {
        debug!("Handling plugin message");
        if plugin_message.channel.starts_with(BRAND_CHANNEL_PREFIX) {
            debug!("Got a client brand");
            let mut brand_slice = plugin_message.data;
            match brand_slice.get_str_bounded_borrowed(256) {
                Ok(brand) => self.brand = Some(brand.to_string()),
                Err(e) => self.kick(TextComponent::text(e.to_string())).await,
            }
        }
    }

    pub async fn handle_resource_pack_response(
        &mut self,
        server: &Server,
        packet: SConfigResourcePack,
    ) {
        let resource_config = &server.advanced_config.resource_pack.java;
        if resource_config.enabled {
            use pumpkin_protocol::java::server::config::ResourcePackResponseResult;
            match packet.response_result() {
                ResourcePackResponseResult::Downloaded
                | ResourcePackResponseResult::DownloadSuccess
                | ResourcePackResponseResult::Discarded
                | ResourcePackResponseResult::Unknown(_) => {
                    self.start_known_packs(server).await;
                }
                ResourcePackResponseResult::Accepted => {}
                ResourcePackResponseResult::Declined => {
                    if resource_config.force {
                        self.kick(TextComponent::text("Required resource pack was declined"))
                            .await;
                    } else {
                        self.start_known_packs(server).await;
                    }
                }
                ResourcePackResponseResult::DownloadFail => {
                    if resource_config.force {
                        self.kick(TextComponent::text("Failed to download resource pack"))
                            .await;
                    } else {
                        self.start_known_packs(server).await;
                    }
                }
                ResourcePackResponseResult::InvalidUrl => {
                    self.kick(TextComponent::text("Invalid resource pack URL"))
                        .await;
                }
                ResourcePackResponseResult::ReloadFailed => {
                    self.kick(TextComponent::text("Failed to reload resource pack"))
                        .await;
                }
            }
        }
    }

    pub fn handle_config_cookie_response(&self, packet: &SConfigCookieResponse<'_>) {
        debug!(
            "Received cookie_response[config]: key: \"{}\", payload_length: \"{:?}\"",
            packet.key,
            packet.payload.as_ref().map(|p| p.len())
        );
    }
}
