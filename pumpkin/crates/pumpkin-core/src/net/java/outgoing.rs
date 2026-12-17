//! Tick-thread enqueue is non-blocking; socket write/flush is a dedicated task.
//! Vanilla `suspendFlushing` / `resumeFlushing` write a game tick without flushing,
//! then `Connection.flushChannel` once so `CBlockEvent` and entity motion share a tick.

use std::collections::VecDeque;
use std::sync::{
    Arc, Weak,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::Duration;

use bytes::Bytes;
use pumpkin_protocol::{
    ConnectionState, MAX_PACKET_SIZE, PacketEncodeError,
    codec::var_int::VarInt,
    java::packet_encoder::TCPNetworkEncoder,
    ser::{NetworkReadExt, NetworkWriteExt},
};
use pumpkin_util::version::JavaMinecraftVersion;
use tokio::io::AsyncWrite;
use tokio::sync::{
    mpsc::{UnboundedReceiver, error::TryRecvError},
    oneshot,
};
use tokio::time::{Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;
use tracing::warn;

use crate::{
    net::decrement_pending_bytes, plugin::server::packet::JavaConnectionPacketSentEvent,
    server::Server,
};

/// Max wait for the disconnect flush (`kick_explicit`, writer drain on close).
pub const DISCONNECT_FLUSH_TIMEOUT: Duration = Duration::from_secs(5);

/// Fallback for bytes written while suspended when the hold ends without a `Flush`
const TICK_FLUSH_INTERVAL: Duration = Duration::from_millis(50);
const MAX_FRAME_BATCH_DATA_SIZE: usize = MAX_PACKET_SIZE as usize;

#[derive(Clone, Copy, PartialEq, Eq)]
enum FlushRequest {
    None,
    /// `send_packet_now` / `try_enqueue`. Vanilla `send(..., flush)` is false while suspended.
    IfNotSuspended,
    /// `Connection.flushChannel`. Always, including while still suspended.
    Always,
}

impl FlushRequest {
    const fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::Always, _) | (_, Self::Always) => Self::Always,
            (Self::IfNotSuspended, _) | (_, Self::IfNotSuspended) => Self::IfNotSuspended,
            (Self::None, Self::None) => Self::None,
        }
    }

    const fn should_flush(self, suspended: bool) -> bool {
        match self {
            Self::Always => true,
            Self::IfNotSuspended => !suspended,
            Self::None => false,
        }
    }
}

pub enum Completion {
    /// After `write_frame` into the `BufWriter`.
    Framed(oneshot::Sender<()>),
    /// After the TCP flush. Disconnect: `close()` follows, so the flush must be done.
    /// Flushes also while suspended, else a kick awaited inside the tick waits on its own barrier.
    Flushed(oneshot::Sender<()>),
}

/// Decrements a pushed-to-client inflight counter when the packet is written or dropped.
pub struct InflightGuard(Arc<AtomicUsize>);

impl InflightGuard {
    #[must_use]
    pub const fn new(counter: Arc<AtomicUsize>) -> Self {
        Self(counter)
    }
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Per-connection context for play-state wire translation in the writer task.
pub struct WireTranslator {
    pub server: Weak<Server>,
    pub version: JavaMinecraftVersion,
    pub connection_id: u64,
}

pub enum OutgoingPacket {
    Data {
        data: Bytes,
        completion: Option<Completion>,
        /// Whether play-state wire translation runs on this packet.
        translate: bool,
        /// Bytes reserved in `pending_bytes` (0 for out-of-band pushed packets).
        reserved_bytes: usize,
        /// Keeps the bounded push counter accurate until the packet leaves the queue.
        inflight_guard: Option<InflightGuard>,
    },
    /// End-of-tick barrier (`Connection.flushChannel`).
    Flush,
}

struct FramePacket {
    data: Bytes,
    completion: Option<Completion>,
    translate: bool,
    reserved_bytes: usize,
    _inflight_guard: Option<InflightGuard>,
}

impl OutgoingPacket {
    #[must_use]
    pub const fn normal(data: Bytes) -> Self {
        let reserved_bytes = data.len();
        Self::Data {
            data,
            completion: None,
            translate: true,
            reserved_bytes,
            inflight_guard: None,
        }
    }

    #[must_use]
    pub const fn high_priority(data: Bytes, completion: oneshot::Sender<()>) -> Self {
        let reserved_bytes = data.len();
        Self::Data {
            data,
            completion: Some(Completion::Framed(completion)),
            translate: true,
            reserved_bytes,
            inflight_guard: None,
        }
    }

    #[must_use]
    pub const fn flushed(data: Bytes, completion: oneshot::Sender<()>) -> Self {
        let reserved_bytes = data.len();
        Self::Data {
            data,
            completion: Some(Completion::Flushed(completion)),
            translate: true,
            reserved_bytes,
            inflight_guard: None,
        }
    }

    /// An already-translated packet pushed out of band; written without events.
    #[must_use]
    pub const fn pushed_raw(data: Bytes, guard: InflightGuard) -> Self {
        Self::Data {
            data,
            completion: None,
            translate: false,
            reserved_bytes: 0,
            inflight_guard: Some(guard),
        }
    }

    fn ingest(self, flush_request: &mut FlushRequest, packets: &mut VecDeque<FramePacket>) {
        match self {
            Self::Flush => *flush_request = flush_request.merge(FlushRequest::Always),
            Self::Data {
                data,
                completion,
                translate,
                reserved_bytes,
                inflight_guard,
            } => {
                *flush_request = flush_request.merge(match completion {
                    Some(Completion::Flushed(_)) => FlushRequest::Always,
                    // off-tick sends flush at once -> mid-tick ones wait for `Flush`.
                    Some(Completion::Framed(_)) | None => FlushRequest::IfNotSuspended,
                });
                packets.push_back(FramePacket {
                    data,
                    completion,
                    translate,
                    reserved_bytes,
                    _inflight_guard: inflight_guard,
                });
            }
        }
    }
}

fn frame_raw_packet(packet_id: i32, payload: &[u8]) -> Option<Bytes> {
    let mut framed = Vec::with_capacity(5 + payload.len());
    framed.write_var_int(&VarInt(packet_id)).ok()?;
    framed.extend_from_slice(payload);
    Some(framed.into())
}

/// Runs `JavaConnectionPacketSentEvent` in queue order for play packets of a wire-translated client.
async fn translate_queued_packets(
    packets: VecDeque<FramePacket>,
    translator: &WireTranslator,
    ctx: &WriterCtx,
) -> VecDeque<FramePacket> {
    let Some(server) = translator.server.upgrade() else {
        return packets;
    };
    if !server
        .plugin_manager
        .has_handlers::<JavaConnectionPacketSentEvent>()
    {
        return packets;
    }

    let mut out = VecDeque::with_capacity(packets.len());
    for mut packet in packets {
        if !packet.translate {
            out.push_back(packet);
            continue;
        }

        let mut reader = &packet.data[..];
        let Ok(packet_id) = reader.get_var_int() else {
            out.push_back(packet);
            continue;
        };
        let payload = packet.data.slice(packet.data.len() - reader.len()..);
        let mut event = JavaConnectionPacketSentEvent::new(
            translator.connection_id,
            translator.version,
            ConnectionState::Play,
            packet_id.0,
            payload,
        );
        event = server.plugin_manager.fire(&server, event).await;

        let mut extras: Vec<Bytes> = event
            .extra_packets
            .iter()
            .filter_map(|(id, payload)| frame_raw_packet(*id, payload))
            .collect();

        if event.cancelled {
            if extras.is_empty() {
                decrement_pending_bytes(&ctx.pending_bytes, packet.reserved_bytes);
                if let Some(Completion::Framed(tx) | Completion::Flushed(tx)) = packet.completion {
                    let _ = tx.send(());
                }
            } else {
                let last_idx = extras.len() - 1;
                let mut reserved = packet.reserved_bytes;
                let mut completion = packet.completion.take();
                let mut inflight_guard = packet._inflight_guard.take();
                for (idx, extra) in extras.drain(..).enumerate() {
                    out.push_back(FramePacket {
                        data: extra,
                        completion: if idx == last_idx {
                            completion.take()
                        } else {
                            None
                        },
                        translate: false,
                        reserved_bytes: std::mem::take(&mut reserved),
                        _inflight_guard: inflight_guard.take(),
                    });
                }
            }
            continue;
        }

        let Some(translated_data) = frame_raw_packet(event.packet_id, &event.payload) else {
            decrement_pending_bytes(&ctx.pending_bytes, packet.reserved_bytes);
            if let Some(Completion::Framed(tx) | Completion::Flushed(tx)) = packet.completion {
                let _ = tx.send(());
            }
            continue;
        };

        if extras.is_empty() {
            out.push_back(FramePacket {
                data: translated_data,
                completion: packet.completion,
                translate: false,
                reserved_bytes: packet.reserved_bytes,
                _inflight_guard: packet._inflight_guard,
            });
        } else {
            let mut completion = packet.completion.take();
            out.push_back(FramePacket {
                data: translated_data,
                completion: None,
                translate: false,
                reserved_bytes: packet.reserved_bytes,
                _inflight_guard: packet._inflight_guard.take(),
            });
            let last_idx = extras.len() - 1;
            for (idx, extra) in extras.drain(..).enumerate() {
                out.push_back(FramePacket {
                    data: extra,
                    completion: if idx == last_idx {
                        completion.take()
                    } else {
                        None
                    },
                    translate: false,
                    reserved_bytes: 0,
                    _inflight_guard: None,
                });
            }
        }
    }
    out
}

/// A single oversized packet is framed alone.
fn take_frame_batch(packets: &mut VecDeque<FramePacket>) -> Vec<FramePacket> {
    let mut batch = Vec::new();
    let mut data_len = 0usize;

    while let Some(packet) = packets.pop_front() {
        let next_len = data_len.saturating_add(packet.data.len());
        if !batch.is_empty() && next_len > MAX_FRAME_BATCH_DATA_SIZE {
            packets.push_front(packet);
            break;
        }

        data_len = next_len;
        batch.push(packet);
    }

    batch
}

fn frame_packet_batch<W: AsyncWrite + Unpin>(
    mut writer: TCPNetworkEncoder<W>,
    batch: &[FramePacket],
) -> (TCPNetworkEncoder<W>, Vec<u8>, Option<PacketEncodeError>) {
    // Krypton-style (`lith::FRAME_BUFFER_REUSE`): the last batch's buffer, no allocation.
    let mut frame = writer.take_frame_buffer();
    let mut frame_err = None;
    for packet in batch {
        if let Err(err) = writer.frame_packet(&packet.data, &mut frame) {
            frame_err = Some(err);
            break;
        }
    }
    (writer, frame, frame_err)
}

/// Compressing batches are framed on a blocking task.
async fn frame_batch_maybe_offload<W: AsyncWrite + Unpin + Send + 'static>(
    writer: TCPNetworkEncoder<W>,
    packet_batch: Vec<FramePacket>,
) -> Result<
    (
        TCPNetworkEncoder<W>,
        Vec<FramePacket>,
        Vec<u8>,
        Option<PacketEncodeError>,
    ),
    tokio::task::JoinError,
> {
    let needs_offload = packet_batch
        .iter()
        .any(|packet| writer.is_compressing_packet(&packet.data));

    if needs_offload {
        tokio::task::spawn_blocking(move || {
            let (writer, frame, frame_err) = frame_packet_batch(writer, &packet_batch);
            (writer, packet_batch, frame, frame_err)
        })
        .await
    } else {
        let (writer, frame, frame_err) = frame_packet_batch(writer, &packet_batch);
        Ok((writer, packet_batch, frame, frame_err))
    }
}

/// Shared, never mutated by the writer loop.
struct WriterCtx {
    close_token: CancellationToken,
    suspend_flushing: Arc<AtomicBool>,
    pending_bytes: Arc<AtomicUsize>,
    id: u64,
}

/// Reason flush left the writer loop.
enum FlushExit {
    /// `close()` during a stalled flush -> Buffer for `drain_on_close`.
    Closing,
    /// Socket error.
    Failed,
}

/// Flush, else leave the writer loop
/// drain on close / stop on socket error.
macro_rules! flush_or_exit {
    ($state:expr, $writer:expr, $ctx:expr) => {
        match $state.flush_and_stamp(&mut $writer, $ctx).await {
            Ok(()) => {}
            Err(FlushExit::Closing) => break,
            Err(FlushExit::Failed) => {
                $ctx.close_token.cancel();
                return;
            }
        }
    };
}

/// Write state between two TCP flushes.
struct FlushState {
    /// Written to the `BufWriter`, not flushed yet.
    unflushed: bool,
    /// Tokio clock so paused-time tests drive the 50ms fallback.
    last_tcp_flush: Instant,
    /// `Completion::Flushed` of written frames. Sent after the next successful flush.
    on_flush: Vec<oneshot::Sender<()>>,
}

impl FlushState {
    fn new() -> Self {
        Self {
            unflushed: false,
            last_tcp_flush: Instant::now(),
            on_flush: Vec::new(),
        }
    }

    /// After a successful TCP flush: `Flushed` completions fire.
    fn flushed(&mut self) {
        self.unflushed = false;
        for completion in self.on_flush.drain(..) {
            let _ = completion.send(());
        }
    }

    /// `Ok(true)` if TCP flush ran.
    async fn flush<W: AsyncWrite + Unpin>(
        &mut self,
        writer: &mut TCPNetworkEncoder<W>,
        ctx: &WriterCtx,
    ) -> Result<bool, FlushExit> {
        let did_flush = self.unflushed;
        if did_flush {
            // Flush first: a `try_kick` racing this flush still gets out on a healthy socket.
            let flushed = tokio::select! {
                biased;
                res = writer.flush() => res,
                // Stalled flush: `drain_on_close` resumes it
                // bounded by DISCONNECT_FLUSH_TIMEOUT
                () = ctx.close_token.cancelled() => return Err(FlushExit::Closing),
            };
            if let Err(err) = flushed {
                if !ctx.close_token.is_cancelled() {
                    warn!("Failed to flush packets for client {}: {err}", ctx.id);
                }
                return Err(FlushExit::Failed);
            }
            self.flushed();
        }
        Ok(did_flush)
    }

    async fn flush_and_stamp<W: AsyncWrite + Unpin>(
        &mut self,
        writer: &mut TCPNetworkEncoder<W>,
        ctx: &WriterCtx,
    ) -> Result<(), FlushExit> {
        if self.flush(writer, ctx).await? {
            self.last_tcp_flush = Instant::now();
        }
        Ok(())
    }

    fn should_flush_now(
        &self,
        flush_request: FlushRequest,
        disconnected: bool,
        ctx: &WriterCtx,
    ) -> bool {
        let suspended = ctx.suspend_flushing.load(Ordering::Acquire);
        let fallback_due =
            self.unflushed && !suspended && self.last_tcp_flush.elapsed() >= TICK_FLUSH_INTERVAL;
        flush_request.should_flush(suspended) || disconnected || fallback_due
    }
}

/// What woke the writer loop.
enum WriterStep {
    Packet(OutgoingPacket),
    /// 50ms elapsed with unflushed bytes.
    Flush,
    Stop,
}

async fn next_step(
    packet_receiver: &mut UnboundedReceiver<OutgoingPacket>,
    flush_interval: &mut tokio::time::Interval,
    state: &FlushState,
    ctx: &WriterCtx,
) -> WriterStep {
    // Order: close, packets, 50ms fallback.
    tokio::select! {
        biased;
        () = ctx.close_token.cancelled() => WriterStep::Stop,
        res = packet_receiver.recv() => res.map_or(WriterStep::Stop, WriterStep::Packet),
        _ = flush_interval.tick(), if state.unflushed
            && !ctx.suspend_flushing.load(Ordering::Acquire) => WriterStep::Flush,
    }
}

fn drain_until_barrier(
    first: OutgoingPacket,
    packet_receiver: &mut UnboundedReceiver<OutgoingPacket>,
) -> (FlushRequest, VecDeque<FramePacket>, bool) {
    let mut flush_request = FlushRequest::None;
    let mut packets = VecDeque::new();
    let mut disconnected = false;
    match first {
        OutgoingPacket::Flush => flush_request = FlushRequest::Always,
        data @ OutgoingPacket::Data { .. } => {
            data.ingest(&mut flush_request, &mut packets);
            loop {
                match packet_receiver.try_recv() {
                    Ok(OutgoingPacket::Flush) => {
                        flush_request = flush_request.merge(FlushRequest::Always);
                        break;
                    }
                    Ok(packet) => packet.ingest(&mut flush_request, &mut packets),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
    }
    (flush_request, packets, disconnected)
}

async fn write_queued_frames<W: AsyncWrite + Unpin + Send + 'static>(
    mut writer: TCPNetworkEncoder<W>,
    mut packets_to_frame: VecDeque<FramePacket>,
    state: &mut FlushState,
    ctx: &WriterCtx,
) -> Option<TCPNetworkEncoder<W>> {
    let (close_token, id) = (&ctx.close_token, ctx.id);
    while !packets_to_frame.is_empty() {
        let frame_batch = take_frame_batch(&mut packets_to_frame);
        let (returned_writer, returned_batch, mut frame, frame_err) =
            match frame_batch_maybe_offload(writer, frame_batch).await {
                Ok(result) => result,
                Err(err) => {
                    if !close_token.is_cancelled() {
                        warn!("Packet framing task failed for client {id}: {err}");
                    }
                    return None;
                }
            };
        writer = returned_writer;

        if let Some(err) = frame_err {
            if !close_token.is_cancelled() {
                warn!("Failed to frame packet for client {id}: {err}");
            }
            return None;
        }

        if let Err(err) = writer.write_frame(&mut frame).await {
            if !close_token.is_cancelled() {
                warn!("Failed to send packet batch to client {id}: {err}");
            }
            return None;
        }

        writer.return_frame_buffer(frame);

        // Released once the batch is in the `BufWriter`, as before the Krypton switches. With
        // `lith::LARGE_WRITE_BUFFER` a stalled client's last up to 64 KiB of wire bytes count as
        // sent instead of 8 KiB (a bound, small against `MAX_PENDING_BYTES`); holding them until
        // the flush would count a whole tick of already written data against a healthy client.
        let written_bytes: usize = returned_batch
            .iter()
            .map(|packet| packet.reserved_bytes)
            .sum();
        decrement_pending_bytes(&ctx.pending_bytes, written_bytes);
        state.unflushed = true;

        // The frame is in the `BufWriter`
        // `Framed` releases now
        // `Flushed` waits for the TCP flush
        for packet in returned_batch {
            match packet.completion {
                Some(Completion::Framed(completion)) => {
                    let _ = completion.send(());
                }
                Some(Completion::Flushed(completion)) => state.on_flush.push(completion),
                None => {}
            }
        }
    }

    Some(writer)
}

enum WriteOutcome<W: AsyncWrite + Unpin> {
    Open(TCPNetworkEncoder<W>),
    /// `close()` mid-write. Batch finished, drain gets the rest of the budget.
    Closing(TCPNetworkEncoder<W>, Instant),
    Failed,
}

/// `write_queued_frames`, raced against `close()`. On close the same future keeps
/// running under `DISCONNECT_FLUSH_TIMEOUT`: dropping `write_all` cuts a frame in half.
async fn write_or_close<W: AsyncWrite + Unpin + Send + 'static>(
    writer: TCPNetworkEncoder<W>,
    packets: VecDeque<FramePacket>,
    state: &mut FlushState,
    ctx: &WriterCtx,
) -> WriteOutcome<W> {
    let write = write_queued_frames(writer, packets, state, ctx);
    tokio::pin!(write);
    tokio::select! {
        biased;
        res = &mut write => res.map_or(WriteOutcome::Failed, WriteOutcome::Open),
        () = ctx.close_token.cancelled() => {
            let deadline = Instant::now() + DISCONNECT_FLUSH_TIMEOUT;
            match tokio::time::timeout_at(deadline, write).await {
                Ok(Some(writer)) => WriteOutcome::Closing(writer, deadline),
                // Stalled past the budget, or socket error.
                _ => WriteOutcome::Failed,
            }
        }
    }
}

#[cfg(test)]
pub async fn run_outgoing_packet_writer<W: AsyncWrite + Unpin + Send + 'static>(
    packet_receiver: UnboundedReceiver<OutgoingPacket>,
    writer: TCPNetworkEncoder<W>,
    close_token: CancellationToken,
    suspend_flushing: Arc<AtomicBool>,
    pending_bytes: Arc<AtomicUsize>,
    id: u64,
) {
    run_outgoing_packet_writer_with_translator(
        packet_receiver,
        writer,
        close_token,
        suspend_flushing,
        pending_bytes,
        id,
        None,
    )
    .await;
}

pub async fn run_outgoing_packet_writer_with_translator<W: AsyncWrite + Unpin + Send + 'static>(
    mut packet_receiver: UnboundedReceiver<OutgoingPacket>,
    mut writer: TCPNetworkEncoder<W>,
    close_token: CancellationToken,
    suspend_flushing: Arc<AtomicBool>,
    pending_bytes: Arc<AtomicUsize>,
    id: u64,
    wire_translator: Option<WireTranslator>,
) {
    let ctx = WriterCtx {
        close_token,
        suspend_flushing,
        pending_bytes,
        id,
    };
    let mut state = FlushState::new();

    let mut flush_interval = tokio::time::interval(TICK_FLUSH_INTERVAL);
    flush_interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
    // `interval` fires immediately; skip so an empty connection is not flushed.
    flush_interval.tick().await;

    loop {
        if ctx.close_token.is_cancelled() {
            break;
        }

        let first = match next_step(&mut packet_receiver, &mut flush_interval, &state, &ctx).await {
            WriterStep::Packet(packet) => packet,
            WriterStep::Flush => {
                flush_or_exit!(state, writer, &ctx);
                continue;
            }
            WriterStep::Stop => break,
        };

        let (flush_request, mut packets_to_frame, disconnected) =
            drain_until_barrier(first, &mut packet_receiver);

        if let Some(ref translator) = wire_translator
            && !packets_to_frame.is_empty()
        {
            // Translate outside any select so a packet is never dropped mid-translation.
            packets_to_frame = translate_queued_packets(packets_to_frame, translator, &ctx).await;
        }

        if !packets_to_frame.is_empty() {
            match write_or_close(writer, packets_to_frame, &mut state, &ctx).await {
                WriteOutcome::Open(returned) => writer = returned,
                WriteOutcome::Closing(returned, deadline) => {
                    drain_on_close(
                        packet_receiver,
                        returned,
                        state,
                        &ctx,
                        deadline,
                        wire_translator.as_ref(),
                    )
                    .await;
                    return;
                }
                WriteOutcome::Failed => {
                    ctx.close_token.cancel();
                    return;
                }
            }
        }

        if state.should_flush_now(flush_request, disconnected, &ctx) {
            flush_or_exit!(state, writer, &ctx);
        }

        // Flushed above already, so skip the final flush.
        if disconnected {
            return;
        }
    }

    let deadline = Instant::now() + DISCONNECT_FLUSH_TIMEOUT;
    drain_on_close(
        packet_receiver,
        writer,
        state,
        &ctx,
        deadline,
        wire_translator.as_ref(),
    )
    .await;
}

/// close only after the disconnect is sent. `try_kick` enqueues it and
/// closes at once, so frame and flush what was admitted before `close()`.
/// A write or flush stalled at close time resumes here. Socket errors return before this.
async fn drain_on_close<W: AsyncWrite + Unpin + Send + 'static>(
    mut packet_receiver: UnboundedReceiver<OutgoingPacket>,
    mut writer: TCPNetworkEncoder<W>,
    mut state: FlushState,
    ctx: &WriterCtx,
    deadline: Instant,
    wire_translator: Option<&WireTranslator>,
) {
    packet_receiver.close();
    let mut packets = VecDeque::new();
    // Closing: flushes once below, suspended or not.
    let mut flush_request = FlushRequest::None;
    while let Ok(packet) = packet_receiver.try_recv() {
        packet.ingest(&mut flush_request, &mut packets);
    }

    // Stalled peer give up like `kick_explicit`.
    let _ = tokio::time::timeout_at(deadline, async move {
        if let Some(translator) = wire_translator
            && !packets.is_empty()
        {
            packets = translate_queued_packets(packets, translator, ctx).await;
        }
        if !packets.is_empty() {
            writer = write_queued_frames(writer, packets, &mut state, ctx).await?;
        }
        if state.unflushed && writer.flush().await.is_ok() {
            state.flushed();
        }
        Some(())
    })
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::pin::Pin;
    use std::task::{Context, Poll};
    struct RecordingWriter {
        writes: Arc<std::sync::Mutex<Vec<u8>>>,
        flushes: Arc<AtomicUsize>,
    }

    impl AsyncWrite for RecordingWriter {
        fn poll_write(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            self.writes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .extend_from_slice(buf);
            Poll::Ready(Ok(buf.len()))
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            self.flushes.fetch_add(1, Ordering::SeqCst);
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    /// Writes land in the `BufWriter`, the TCP flush never finishes.
    struct StalledFlushWriter {
        flush_polls: Arc<AtomicUsize>,
    }

    impl AsyncWrite for StalledFlushWriter {
        fn poll_write(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            Poll::Ready(Ok(buf.len()))
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            self.flush_polls.fetch_add(1, Ordering::SeqCst);
            Poll::Pending
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    /// Socket stalls until open: TCP flush always, writes unless `writes_pass`.
    #[derive(Default)]
    struct SocketGate {
        open: AtomicBool,
        writes_pass: bool,
        waker: std::sync::Mutex<Option<std::task::Waker>>,
        flushed: AtomicUsize,
    }

    impl SocketGate {
        fn stalled_flush() -> Arc<Self> {
            Arc::new(Self {
                writes_pass: true,
                ..Self::default()
            })
        }

        fn stalled_write() -> Arc<Self> {
            Arc::new(Self::default())
        }

        /// true once open, else parks waker
        fn poll_open(&self, cx: &Context<'_>) -> bool {
            *self
                .waker
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(cx.waker().clone());
            self.open.load(Ordering::SeqCst)
        }

        fn open(&self) {
            self.open.store(true, Ordering::SeqCst);
            let waker = self
                .waker
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some(waker) = waker {
                waker.wake();
            }
        }
    }

    struct GatedWriter {
        writes: Arc<std::sync::Mutex<Vec<u8>>>,
        gate: Arc<SocketGate>,
    }

    impl AsyncWrite for GatedWriter {
        fn poll_write(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            if !self.gate.writes_pass && !self.gate.poll_open(cx) {
                return Poll::Pending;
            }
            self.writes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .extend_from_slice(buf);
            Poll::Ready(Ok(buf.len()))
        }

        fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            if !self.gate.poll_open(cx) {
                return Poll::Pending;
            }
            self.gate.flushed.fetch_add(1, Ordering::SeqCst);
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    fn packet(n: u8) -> OutgoingPacket {
        OutgoingPacket::normal(Bytes::from(vec![n]))
    }

    async fn run_writer(
        rx: UnboundedReceiver<OutgoingPacket>,
        writes: Arc<std::sync::Mutex<Vec<u8>>>,
        flushes: Arc<AtomicUsize>,
        suspend: Arc<AtomicBool>,
        close: CancellationToken,
    ) {
        run_outgoing_packet_writer(
            rx,
            TCPNetworkEncoder::new(RecordingWriter { writes, flushes }),
            close,
            suspend,
            Arc::new(AtomicUsize::new(0)),
            0,
        )
        .await;
    }

    fn spawn_gated_writer(
        rx: UnboundedReceiver<OutgoingPacket>,
        writes: Arc<std::sync::Mutex<Vec<u8>>>,
        gate: Arc<SocketGate>,
        close: CancellationToken,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(run_outgoing_packet_writer(
            rx,
            TCPNetworkEncoder::new(GatedWriter { writes, gate }),
            close,
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicUsize::new(0)),
            0,
        ))
    }

    fn spawn_writer(
        rx: UnboundedReceiver<OutgoingPacket>,
        writes: Arc<std::sync::Mutex<Vec<u8>>>,
        flushes: Arc<AtomicUsize>,
        suspend: Arc<AtomicBool>,
        close: CancellationToken,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(run_writer(rx, writes, flushes, suspend, close))
    }

    #[tokio::test(start_paused = true)]
    async fn tick_barrier_flushes_once_not_every_sixty_four() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let writes = Arc::new(std::sync::Mutex::new(Vec::new()));
        let flushes = Arc::new(AtomicUsize::new(0));
        let suspend = Arc::new(AtomicBool::new(false));
        let close = CancellationToken::new();

        let writer = spawn_writer(rx, writes, flushes.clone(), suspend, close.clone());

        for i in 0..200u8 {
            tx.send(packet(i)).unwrap();
        }
        tx.send(OutgoingPacket::Flush).unwrap();

        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(
            flushes.load(Ordering::SeqCst),
            1,
            "200 packets plus a tick barrier must be one flush, not 200/64 batches"
        );

        drop(tx);
        close.cancel();
        writer.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn off_tick_enqueue_flushes_immediately() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let writes = Arc::new(std::sync::Mutex::new(Vec::new()));
        let flushes = Arc::new(AtomicUsize::new(0));
        let suspend = Arc::new(AtomicBool::new(false));
        let close = CancellationToken::new();

        let writer = spawn_writer(rx, writes, flushes.clone(), suspend, close.clone());

        tx.send(packet(1)).unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(
            flushes.load(Ordering::SeqCst),
            1,
            "keep-alive / pong outside the tick must not wait for the 50ms fallback"
        );

        drop(tx);
        close.cancel();
        writer.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn suspend_flushing_holds_the_fifty_ms_flush_until_resume() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let writes = Arc::new(std::sync::Mutex::new(Vec::new()));
        let flushes = Arc::new(AtomicUsize::new(0));
        let suspend = Arc::new(AtomicBool::new(true));
        let close = CancellationToken::new();

        let writer = spawn_writer(rx, writes, flushes.clone(), suspend.clone(), close.clone());

        tx.send(packet(1)).unwrap();
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(
            flushes.load(Ordering::SeqCst),
            0,
            "mid-tick 50ms timer must not flush while suspendFlushing is set"
        );

        suspend.store(false, Ordering::Release);
        tx.send(OutgoingPacket::Flush).unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(flushes.load(Ordering::SeqCst), 1);

        drop(tx);
        close.cancel();
        writer.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn send_packet_now_does_not_flush_while_suspended() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let writes = Arc::new(std::sync::Mutex::new(Vec::new()));
        let flushes = Arc::new(AtomicUsize::new(0));
        let suspend = Arc::new(AtomicBool::new(true));
        let close = CancellationToken::new();

        let writer = spawn_writer(rx, writes, flushes.clone(), suspend, close.clone());

        tx.send(packet(1)).unwrap();
        let (done_tx, done_rx) = oneshot::channel();
        tx.send(OutgoingPacket::high_priority(
            Bytes::from_static(&[2]),
            done_tx,
        ))
        .unwrap();
        tokio::time::timeout(Duration::from_millis(50), done_rx)
            .await
            .expect("send_packet_now must complete without waiting for tick-end flush")
            .expect("writer dropped");
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(
            flushes.load(Ordering::SeqCst),
            0,
            "send_packet_now must not flush CBlockEvent / entity motion mid-tick"
        );

        tx.send(OutgoingPacket::Flush).unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(flushes.load(Ordering::SeqCst), 1);

        drop(tx);
        close.cancel();
        writer.await.unwrap();
    }

    /// Unsuspended, `high_priority` requests a flush -> the completion is tied to
    /// `write_frame`, so a stalled TCP flush must not hold it back.
    #[tokio::test(start_paused = true)]
    async fn send_packet_now_completes_before_the_tcp_flush() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let flush_polls = Arc::new(AtomicUsize::new(0));
        let close = CancellationToken::new();

        let writer = tokio::spawn(run_outgoing_packet_writer(
            rx,
            TCPNetworkEncoder::new(StalledFlushWriter {
                flush_polls: flush_polls.clone(),
            }),
            close.clone(),
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicUsize::new(0)),
            0,
        ));

        let (done_tx, done_rx) = oneshot::channel();
        tx.send(OutgoingPacket::high_priority(
            Bytes::from_static(&[1]),
            done_tx,
        ))
        .unwrap();

        tokio::time::timeout(Duration::from_millis(50), done_rx)
            .await
            .expect("send_packet_now must not wait for the TCP flush")
            .expect("writer dropped");

        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(
            flush_polls.load(Ordering::SeqCst),
            1,
            "the flush was attempted and is still pending"
        );

        // Close during the stall
        writer.abort();
    }

    /// `kick_explicit` closes on completion: must not fire while the frame sits in the buffer.
    #[tokio::test(start_paused = true)]
    async fn disconnect_completes_only_after_the_tcp_flush() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let flush_polls = Arc::new(AtomicUsize::new(0));
        let close = CancellationToken::new();

        let writer = tokio::spawn(run_outgoing_packet_writer(
            rx,
            TCPNetworkEncoder::new(StalledFlushWriter {
                flush_polls: flush_polls.clone(),
            }),
            close.clone(),
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicUsize::new(0)),
            0,
        ));

        let (done_tx, mut done_rx) = oneshot::channel();
        tx.send(OutgoingPacket::flushed(Bytes::from_static(&[1]), done_tx))
            .unwrap();

        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(flush_polls.load(Ordering::SeqCst), 1, "flush attempted");
        assert!(
            matches!(done_rx.try_recv(), Err(oneshot::error::TryRecvError::Empty)),
            "disconnect completion must wait for the stalled TCP flush"
        );

        // Stalled past `DISCONNECT_FLUSH_TIMEOUT`.
        close.cancel();
        writer.abort();
        let _ = writer.await;
        assert!(done_rx.await.is_err(), "failed flush drops the completion");
    }

    /// Busy connection: `try_kick` lands while an earlier flush is stalled.
    /// Disconnect must still go out once the socket drains.
    #[tokio::test(start_paused = true)]
    async fn close_during_stalled_flush_still_sends_the_disconnect() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let writes = Arc::new(std::sync::Mutex::new(Vec::new()));
        let gate = SocketGate::stalled_flush();
        let close = CancellationToken::new();
        let writer = spawn_gated_writer(rx, writes.clone(), gate.clone(), close.clone());

        tx.send(packet(1)).unwrap();
        tx.send(OutgoingPacket::Flush).unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;

        tx.send(packet(0xDC)).unwrap();
        close.cancel();
        tokio::time::sleep(Duration::from_millis(20)).await;
        gate.open();

        tokio::time::timeout(Duration::from_millis(50), writer)
            .await
            .expect("drain must finish once the socket drains")
            .unwrap();
        assert_eq!(
            writes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .last(),
            Some(&0xDC),
            "disconnect written after the stalled flush"
        );
        assert_eq!(gate.flushed.load(Ordering::SeqCst), 1);
    }

    /// Full socket buffer: `try_kick` lands mid-write. Frame finishes whole, then the disconnect.
    #[tokio::test(start_paused = true)]
    async fn close_during_stalled_write_finishes_the_frame() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let writes = Arc::new(std::sync::Mutex::new(Vec::new()));
        let gate = SocketGate::stalled_write();
        let close = CancellationToken::new();
        let writer = spawn_gated_writer(rx, writes.clone(), gate.clone(), close.clone());

        tx.send(packet(1)).unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;

        tx.send(packet(0xDC)).unwrap();
        close.cancel();
        tokio::time::sleep(Duration::from_millis(20)).await;
        gate.open();

        tokio::time::timeout(Duration::from_millis(50), writer)
            .await
            .expect("drain must finish once the socket drains")
            .unwrap();
        assert_eq!(
            *writes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            [1, 1, 1, 0xDC],
            "stalled frame written whole, disconnect behind it"
        );
        assert_eq!(gate.flushed.load(Ordering::SeqCst), 1);
    }

    /// If Peer never reads `close()`, must still end the writer within the disconnect budget
    #[tokio::test(start_paused = true)]
    async fn close_bounds_a_stalled_write() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let writes = Arc::new(std::sync::Mutex::new(Vec::new()));
        let close = CancellationToken::new();
        let writer = spawn_gated_writer(rx, writes, SocketGate::stalled_write(), close.clone());

        tx.send(packet(1)).unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        close.cancel();

        tokio::time::timeout(DISCONNECT_FLUSH_TIMEOUT + Duration::from_secs(1), writer)
            .await
            .expect("stalled write must give up at DISCONNECT_FLUSH_TIMEOUT")
            .unwrap();
    }

    /// `try_kick`: enqueue mid-tick, `close()` at once. The disconnect must still go out.
    #[tokio::test(start_paused = true)]
    async fn close_writes_and_flushes_the_queued_disconnect() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let writes = Arc::new(std::sync::Mutex::new(Vec::new()));
        let flushes = Arc::new(AtomicUsize::new(0));
        let suspend = Arc::new(AtomicBool::new(true));
        let close = CancellationToken::new();

        let writer = spawn_writer(rx, writes.clone(), flushes.clone(), suspend, close.clone());
        tokio::time::sleep(Duration::from_millis(10)).await;

        tx.send(packet(0xDC)).unwrap();
        close.cancel();
        tokio::time::timeout(Duration::from_millis(50), writer)
            .await
            .expect("drain on close must not hang on a healthy socket")
            .unwrap();

        assert_eq!(flushes.load(Ordering::SeqCst), 1, "flushed despite suspend");
        assert_eq!(
            writes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .last(),
            Some(&0xDC),
            "disconnect written before the writer stops"
        );
    }

    /// `close()` before the writer ever ran: the queue is still drained.
    #[tokio::test(start_paused = true)]
    async fn close_before_start_still_drains_the_queue() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let writes = Arc::new(std::sync::Mutex::new(Vec::new()));
        let flushes = Arc::new(AtomicUsize::new(0));
        let close = CancellationToken::new();

        for i in 1..=3 {
            tx.send(packet(i)).unwrap();
        }
        close.cancel();
        run_writer(
            rx,
            writes.clone(),
            flushes.clone(),
            Arc::new(AtomicBool::new(false)),
            close,
        )
        .await;

        let written = writes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let payloads: Vec<u8> = written.chunks(2).map(|frame| frame[1]).collect();
        assert_eq!(payloads, [1, 2, 3], "one [len, id] frame per queued packet");
        assert_eq!(flushes.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn send_packet_now_does_not_overtake_queued_tick_packets() {
        const TICK: u8 = 0xAA;
        const NOW: u8 = 0xBB;

        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let writes = Arc::new(std::sync::Mutex::new(Vec::new()));
        let flushes = Arc::new(AtomicUsize::new(0));
        let suspend = Arc::new(AtomicBool::new(true));
        let close = CancellationToken::new();

        let writer = spawn_writer(rx, writes.clone(), flushes, suspend, close.clone());

        tx.send(packet(TICK)).unwrap();
        let (done_tx, done_rx) = oneshot::channel();
        tx.send(OutgoingPacket::high_priority(
            Bytes::from_static(&[NOW]),
            done_tx,
        ))
        .unwrap();
        tokio::time::timeout(Duration::from_millis(50), done_rx)
            .await
            .expect("send_packet_now must complete")
            .expect("writer dropped");

        let written = writes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let tick_at = written.iter().position(|&b| b == TICK);
        let now_at = written.iter().position(|&b| b == NOW);
        assert!(
            tick_at.is_some() && now_at.is_some() && tick_at < now_at,
            "FIFO: tick packet {TICK:#x} must be written before send_packet_now {NOW:#x}, got {written:?}"
        );

        drop(tx);
        close.cancel();
        writer.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn flush_stops_drain_so_later_packets_are_the_next_tick() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let writes = Arc::new(std::sync::Mutex::new(Vec::new()));
        let flushes = Arc::new(AtomicUsize::new(0));
        let suspend = Arc::new(AtomicBool::new(true));
        let close = CancellationToken::new();

        let writer = spawn_writer(rx, writes, flushes.clone(), suspend, close.clone());

        tx.send(packet(1)).unwrap();
        tx.send(OutgoingPacket::Flush).unwrap();
        tx.send(packet(2)).unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(
            flushes.load(Ordering::SeqCst),
            1,
            "Flush must not pull the next tick's packets into this TCP flush"
        );

        tx.send(OutgoingPacket::Flush).unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(flushes.load(Ordering::SeqCst), 2);

        drop(tx);
        close.cancel();
        writer.await.unwrap();
    }

    /// Records the wire bytes, where each TCP flush ended (`cuts`) and where each socket write
    /// ended (`write_ends`, so bytes handed to the socket before a flush are seen). `slow`: a
    /// slow client, whose socket takes 1 to 100 bytes per write and is not ready every other time.
    struct FlushCutWriter {
        writes: Arc<std::sync::Mutex<Vec<u8>>>,
        cuts: Arc<std::sync::Mutex<Vec<usize>>>,
        write_ends: Arc<std::sync::Mutex<Vec<usize>>>,
        slow: bool,
        calls: usize,
    }

    impl AsyncWrite for FlushCutWriter {
        fn poll_write(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            let take = if self.slow {
                self.calls += 1;
                if self.calls.is_multiple_of(2) {
                    cx.waker().wake_by_ref();
                    return Poll::Pending;
                }
                buf.len().min(1 + self.calls % 100)
            } else {
                buf.len()
            };
            let mut writes = self
                .writes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            writes.extend_from_slice(&buf[..take]);
            let end = writes.len();
            drop(writes);
            self.write_ends
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(end);
            Poll::Ready(Ok(take))
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            let len = self
                .writes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len();
            let mut cuts = self
                .cuts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if cuts.last() != Some(&len) {
                cuts.push(len);
            }
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    /// Reads a byte slice and counts what was read, so packets can be placed in flushes.
    struct CountingReader {
        data: Vec<u8>,
        pos: Arc<AtomicUsize>,
    }

    impl tokio::io::AsyncRead for CountingReader {
        fn poll_read(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            let pos = self.pos.load(Ordering::SeqCst);
            let take = buf.remaining().min(self.data.len() - pos);
            buf.put_slice(&self.data[pos..pos + take]);
            self.pos.store(pos + take, Ordering::SeqCst);
            Poll::Ready(Ok(()))
        }
    }

    /// The packets of every game tick: small ones, ones over the threshold, one large buffer
    /// that goes out in several ticks, and a tick of many small packets (more than 8 KiB).
    fn krypton_ticks() -> Vec<Vec<Bytes>> {
        let shared = Bytes::from(
            std::iter::once(0x27u8)
                .chain((0..40_000u32).map(|i| (i / 100) as u8))
                .collect::<Vec<u8>>(),
        );
        (0..6u8)
            .map(|tick| {
                let mut packets = vec![
                    Bytes::from(vec![0x10, tick]),
                    Bytes::from(
                        std::iter::once(0x11u8)
                            .chain((0..300u32).map(|i| (i % 5) as u8 + tick))
                            .collect::<Vec<u8>>(),
                    ),
                    Bytes::from(vec![0x12; 255]),
                    Bytes::from(vec![0x13; 256]),
                ];
                if tick % 2 == 0 {
                    packets.push(shared.clone());
                }
                packets.push(Bytes::from(vec![0x14, tick, tick]));
                if tick == 3 {
                    packets.extend((0..3000u32).map(|i| Bytes::from(vec![0x15, i as u8, tick])));
                }
                packets
            })
            .collect()
    }

    /// The Krypton switches of the writer path, saved on creation and restored when dropped.
    struct KryptonSwitches([bool; 3]);

    impl KryptonSwitches {
        fn all() -> [&'static pumpkin_util::lith::Switch; 3] {
            [
                &pumpkin_util::lith::CFB8_FAST,
                &pumpkin_util::lith::FRAME_BUFFER_REUSE,
                &pumpkin_util::lith::LARGE_WRITE_BUFFER,
            ]
        }

        fn save() -> Self {
            Self(Self::all().map(pumpkin_util::lith::Switch::on))
        }

        fn set(on: bool) {
            for switch in Self::all() {
                switch.set(on);
            }
        }
    }

    impl Drop for KryptonSwitches {
        fn drop(&mut self) {
            for (switch, on) in Self::all().into_iter().zip(self.0) {
                switch.set(on);
            }
        }
    }

    const KRYPTON_KEY: [u8; 16] = [0x5a; 16];

    /// A running writer task and what it wrote.
    struct KryptonRun {
        tx: tokio::sync::mpsc::UnboundedSender<OutgoingPacket>,
        writer: tokio::task::JoinHandle<()>,
        writes: Arc<std::sync::Mutex<Vec<u8>>>,
        cuts: Arc<std::sync::Mutex<Vec<usize>>>,
        write_ends: Arc<std::sync::Mutex<Vec<usize>>>,
        pending_bytes: Arc<AtomicUsize>,
    }

    /// A writer task on `socket` with compression, encryption and the socket buffer a
    /// logged-in connection gets (8 KiB at accept, then `play_write_buffer`), mid-tick (only
    /// barriers flush).
    fn spawn_writer_on<S: AsyncWrite + Unpin + Send + 'static>(
        socket: S,
        close: CancellationToken,
    ) -> (
        tokio::sync::mpsc::UnboundedSender<OutgoingPacket>,
        tokio::task::JoinHandle<()>,
        Arc<AtomicUsize>,
    ) {
        let mut encoder = crate::net::java::pending::play_write_buffer(TCPNetworkEncoder::new(
            tokio::io::BufWriter::new(socket),
        ));
        encoder.set_compression((256, 4));
        encoder.set_encryption(&KRYPTON_KEY).unwrap();
        let pending_bytes = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let writer = tokio::spawn(run_outgoing_packet_writer(
            rx,
            encoder,
            close,
            Arc::new(AtomicBool::new(true)),
            pending_bytes.clone(),
            0,
        ));
        (tx, writer, pending_bytes)
    }

    /// A writer task with compression, encryption and the socket buffer a logged-in connection
    /// gets (8 KiB at accept, then `play_write_buffer`).
    fn spawn_krypton_writer(slow: bool, close: CancellationToken) -> KryptonRun {
        let writes = Arc::new(std::sync::Mutex::new(Vec::new()));
        let cuts = Arc::new(std::sync::Mutex::new(Vec::new()));
        let write_ends = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (tx, writer, pending_bytes) = spawn_writer_on(
            FlushCutWriter {
                writes: writes.clone(),
                cuts: cuts.clone(),
                write_ends: write_ends.clone(),
                slow,
                calls: 0,
            },
            close,
        );
        KryptonRun {
            tx,
            writer,
            writes,
            cuts,
            write_ends,
            pending_bytes,
        }
    }

    /// Queues a packet the way `JavaClient` does (counted in `pending_bytes`).
    fn krypton_send(
        tx: &tokio::sync::mpsc::UnboundedSender<OutgoingPacket>,
        pending_bytes: &AtomicUsize,
        packet: Bytes,
    ) {
        pending_bytes.fetch_add(packet.len(), Ordering::SeqCst);
        tx.send(OutgoingPacket::normal(packet)).unwrap();
    }

    /// Decrypts and decodes the wire bytes: per TCP flush, the packets (id and payload).
    async fn krypton_decode_flushes(
        writes: &std::sync::Mutex<Vec<u8>>,
        cuts: &std::sync::Mutex<Vec<usize>>,
    ) -> Vec<Vec<(i32, Vec<u8>)>> {
        use pumpkin_protocol::java::packet_decoder::TCPNetworkDecoder;
        let data = writes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let cuts = cuts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert_eq!(cuts.last(), Some(&data.len()), "everything flushed");
        let pos = Arc::new(AtomicUsize::new(0));
        let end = data.len();
        let mut decoder = TCPNetworkDecoder::new(CountingReader {
            data,
            pos: pos.clone(),
        });
        decoder.set_compression(256);
        decoder.set_encryption(&KRYPTON_KEY).unwrap();
        let mut flushes = vec![Vec::new(); cuts.len()];
        while pos.load(Ordering::SeqCst) < end {
            let packet = decoder.get_raw_packet().await.unwrap();
            let at = pos.load(Ordering::SeqCst);
            let flush = cuts.iter().position(|&cut| at <= cut).unwrap();
            flushes[flush].push((packet.id, packet.payload.to_vec()));
        }
        flushes
    }

    /// One run of the writer over `krypton_ticks`, every Krypton switch `on` or off: per TCP
    /// flush, the packets the client decodes. `slow`: the client's socket is slow.
    async fn krypton_flushes(on: bool, slow: bool) -> Vec<Vec<(i32, Vec<u8>)>> {
        KryptonSwitches::set(on);
        let KryptonRun {
            tx,
            writer,
            writes,
            cuts,
            pending_bytes,
            ..
        } = spawn_krypton_writer(slow, CancellationToken::new());
        for tick in krypton_ticks() {
            for packet in tick {
                krypton_send(&tx, &pending_bytes, packet);
            }
            tx.send(OutgoingPacket::Flush).unwrap();
        }
        drop(tx);
        writer.await.unwrap();
        assert_eq!(
            pending_bytes.load(Ordering::SeqCst),
            0,
            "pending bytes drained"
        );
        krypton_decode_flushes(&writes, &cuts).await
    }

    fn krypton_expected(ticks: Vec<Vec<Bytes>>) -> Vec<Vec<(i32, Vec<u8>)>> {
        ticks
            .into_iter()
            .map(|tick| {
                tick.into_iter()
                    .map(|packet| (i32::from(packet[0]), packet[1..].to_vec()))
                    .collect()
            })
            .collect()
    }

    /// The Krypton switches change neither the packets the client decodes nor their order nor
    /// the tick (TCP flush) they arrive in, with a fast and with a slow client.
    #[tokio::test(flavor = "multi_thread")]
    async fn krypton_switches_keep_packets_order_and_ticks() {
        let _serial = crate::world::probe::LITH_SWITCHES.lock().await;
        let _restore = KryptonSwitches::save();
        let expected = krypton_expected(krypton_ticks());
        for slow in [false, true] {
            let off = krypton_flushes(false, slow).await;
            assert_eq!(off, expected, "switches off, slow {slow}");
            for round in 0..2 {
                assert_eq!(
                    krypton_flushes(true, slow).await,
                    expected,
                    "switches on, slow {slow}, round {round}"
                );
            }
        }
    }

    /// A kick: more than 64 KiB queued mid-tick (no tick flush yet), then `close()`. Every
    /// packet still reaches the client, in order, with the switches off and on.
    #[tokio::test(flavor = "multi_thread")]
    async fn krypton_close_delivers_everything_buffered() {
        let _serial = crate::world::probe::LITH_SWITCHES.lock().await;
        let _restore = KryptonSwitches::save();
        let packets: Vec<Bytes> = (0..8000u32)
            .map(|i| Bytes::from(vec![0x16, i as u8, (i >> 8) as u8, 7, 7, 7, 7, 7, 7, 7]))
            .chain(std::iter::once(Bytes::from(vec![0x1d; 600])))
            .collect();
        let expected: Vec<(i32, Vec<u8>)> = krypton_expected(vec![packets.clone()])
            .into_iter()
            .flatten()
            .collect();
        for on in [false, true] {
            for slow in [false, true] {
                KryptonSwitches::set(on);
                let close = CancellationToken::new();
                let KryptonRun {
                    tx,
                    writer,
                    writes,
                    cuts,
                    pending_bytes,
                    ..
                } = spawn_krypton_writer(slow, close.clone());
                for packet in &packets {
                    krypton_send(&tx, &pending_bytes, packet.clone());
                }
                close.cancel();
                writer.await.unwrap();
                assert_eq!(
                    pending_bytes.load(Ordering::SeqCst),
                    0,
                    "drain_on_close releases everything, on {on} slow {slow}"
                );
                let got: Vec<(i32, Vec<u8>)> = krypton_decode_flushes(&writes, &cuts)
                    .await
                    .into_iter()
                    .flatten()
                    .collect();
                assert_eq!(got.len(), expected.len(), "on {on} slow {slow}");
                assert!(got == expected, "on {on} slow {slow}");
            }
        }
    }

    /// What the socket sees during one run over `krypton_ticks`.
    struct SocketView {
        /// All bytes, encrypted, in socket order.
        wire: Vec<u8>,
        /// Byte offsets where TCP flushes ended.
        cuts: Vec<usize>,
        /// Per tick: bytes of that tick handed to the socket before its barrier.
        early: Vec<usize>,
        /// Number of socket writes.
        writes: usize,
    }

    /// One run over `krypton_ticks`. Every 500th packet and the tick's last one are sent with a
    /// `Framed` completion that the test waits for, so the writer frames a big tick in several
    /// batches (each under 8 KiB, together over it) whatever the scheduling. Before each barrier
    /// the test reads how much of the tick already reached the socket.
    async fn krypton_socket_view(on: bool, slow: bool) -> SocketView {
        KryptonSwitches::set(on);
        let KryptonRun {
            tx,
            writer,
            writes,
            cuts,
            write_ends,
            pending_bytes,
        } = spawn_krypton_writer(slow, CancellationToken::new());
        let lock = |m: &Arc<std::sync::Mutex<Vec<usize>>>| {
            m.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
        };
        let mut early = Vec::new();
        for tick in krypton_ticks() {
            let count = tick.len();
            for (i, packet) in tick.into_iter().enumerate() {
                if (i + 1) % 500 != 0 && i + 1 != count {
                    krypton_send(&tx, &pending_bytes, packet);
                    continue;
                }
                let (framed, framed_rx) = oneshot::channel();
                pending_bytes.fetch_add(packet.len(), Ordering::SeqCst);
                tx.send(OutgoingPacket::high_priority(packet, framed))
                    .unwrap();
                framed_rx.await.unwrap();
            }
            // The barrier before this tick has flushed (the channel is ordered).
            let flushed = lock(&cuts).last().copied().unwrap_or(0);
            let visible = writes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len();
            early.push(visible - flushed);
            tx.send(OutgoingPacket::Flush).unwrap();
        }
        drop(tx);
        writer.await.unwrap();
        SocketView {
            wire: writes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
            cuts: lock(&cuts),
            early,
            writes: lock(&write_ends).len(),
        }
    }

    /// Socket writes are recorded apart from flushes, so bytes that reach the socket before
    /// the tick barrier are seen. Both buffer sizes put the same bytes on the wire with the same
    /// flush boundaries (every tick goes out with its own barrier). Inside a tick they differ,
    /// and this test pins down how: with 8 KiB the tick of 3000 packets (more than 8 KiB) is
    /// partly handed to the socket before its barrier; with 64 KiB nothing is, for every tick
    /// (each is under 64 KiB), like vanilla's `suspendFlushing`, and in fewer socket writes.
    #[tokio::test(flavor = "multi_thread")]
    async fn krypton_socket_writes_per_tick() {
        let _serial = crate::world::probe::LITH_SWITCHES.lock().await;
        let _restore = KryptonSwitches::save();
        for slow in [false, true] {
            let off = krypton_socket_view(false, slow).await;
            let on = krypton_socket_view(true, slow).await;
            assert!(off.wire == on.wire, "same wire bytes, slow {slow}");
            assert_eq!(off.cuts, on.cuts, "same flush boundaries, slow {slow}");
            assert_eq!(on.cuts.len(), krypton_ticks().len(), "one flush per tick");
            assert!(
                off.early[3] > 0,
                "the harness sees early socket writes (8 KiB), slow {slow}: {:?}",
                off.early
            );
            assert!(
                on.early.iter().all(|&early| early == 0),
                "64 KiB holds every tick until its barrier, slow {slow}: {:?}",
                on.early
            );
            if !slow {
                assert!(
                    on.writes < off.writes,
                    "fewer socket writes: {} vs {}",
                    on.writes,
                    off.writes
                );
            }
        }
    }

    /// A socket that takes `room` bytes in total and then never again (a stalled client whose
    /// kernel buffer is full). Counts finished flushes.
    struct StalledSocket {
        room: usize,
        flushes: Arc<AtomicUsize>,
        /// Set once a write found no room: nothing wakes the writer after that.
        stuck: Arc<AtomicBool>,
    }

    impl AsyncWrite for StalledSocket {
        fn poll_write(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            if self.room == 0 {
                self.stuck.store(true, Ordering::SeqCst);
                return Poll::Pending;
            }
            let take = buf.len().min(self.room);
            self.room -= take;
            Poll::Ready(Ok(take))
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            self.flushes.fetch_add(1, Ordering::SeqCst);
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    /// A client stops reading: its socket takes 40 000 bytes, then nothing. Three ticks of
    /// about 30 KB (incompressible) each. A batch counts as sent once it is in the `BufWriter`,
    /// as before the Krypton switches. With 8 KiB (switch off, the old golden) the writer blocks
    /// inside the second tick's write, so everything after the first tick is pending. With
    /// 64 KiB the second tick fits in the buffer and the writer blocks in its flush, so only the
    /// third tick is pending: the difference is bounded by the larger buffer (64 KiB of wire
    /// bytes), tiny against `MAX_PENDING_BYTES`.
    #[tokio::test(start_paused = true)]
    async fn krypton_stalled_client_pending_bytes() {
        let _serial = crate::world::probe::LITH_SWITCHES.lock().await;
        let _restore = KryptonSwitches::save();
        let mut noise = 0x2545_f491u32;
        let ticks: Vec<Vec<Bytes>> = (0..3)
            .map(|_| {
                (0..10)
                    .map(|_| {
                        Bytes::from(
                            std::iter::once(0x30u8)
                                .chain((0..3000).map(|_| {
                                    noise ^= noise << 13;
                                    noise ^= noise >> 17;
                                    noise ^= noise << 5;
                                    noise as u8
                                }))
                                .collect::<Vec<u8>>(),
                        )
                    })
                    .collect()
            })
            .collect();
        let tick_len = |tick: &Vec<Bytes>| tick.iter().map(Bytes::len).sum::<usize>();
        let total: usize = ticks.iter().map(tick_len).sum();
        for on in [false, true] {
            KryptonSwitches::set(on);
            let flushes = Arc::new(AtomicUsize::new(0));
            let stuck = Arc::new(AtomicBool::new(false));
            let close = CancellationToken::new();
            let (tx, writer, pending_bytes) = spawn_writer_on(
                StalledSocket {
                    room: 40_000,
                    flushes: flushes.clone(),
                    stuck: stuck.clone(),
                },
                close.clone(),
            );
            for tick in &ticks {
                for packet in tick {
                    krypton_send(&tx, &pending_bytes, packet.clone());
                }
                tx.send(OutgoingPacket::Flush).unwrap();
            }
            for _ in 0..100_000 {
                if stuck.load(Ordering::SeqCst) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            assert!(
                stuck.load(Ordering::SeqCst),
                "the writer reached the full socket"
            );
            // Let the writer settle on the stalled write (nothing wakes it).
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert_eq!(
                flushes.load(Ordering::SeqCst),
                1,
                "first tick flushed, on {on}"
            );
            let expected = if on {
                tick_len(&ticks[2])
            } else {
                total - tick_len(&ticks[0])
            };
            assert_eq!(pending_bytes.load(Ordering::SeqCst), expected, "on {on}");
            close.cancel();
            writer.await.unwrap();
        }
    }

    /// The larger socket buffer only once logged in, and only with the switch on.
    #[tokio::test]
    async fn play_write_buffer_follows_the_switch() {
        let _serial = crate::world::probe::LITH_SWITCHES.lock().await;
        let _restore = KryptonSwitches::save();
        for on in [false, true] {
            pumpkin_util::lith::LARGE_WRITE_BUFFER.set(on);
            let mut encoder = crate::net::java::pending::play_write_buffer(TCPNetworkEncoder::new(
                tokio::io::BufWriter::new(Vec::<u8>::new()),
            ));
            // 9000 bytes: past tokio's 8 KiB buffer (written through), within 64 KiB (held).
            encoder.write_frame(&mut [1u8; 9000]).await.unwrap();
            assert_eq!(encoder.writer().buffer().len() == 9000, on, "switch {on}");
        }
    }
}
