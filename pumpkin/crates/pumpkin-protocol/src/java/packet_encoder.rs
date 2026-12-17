use bytes::Bytes;
use flate2::{Compress, Compression, FlushCompress, Status};
use pumpkin_util::{lith, version::JavaMinecraftVersion};
use thiserror::Error;
use tokio::io::{AsyncWrite, AsyncWriteExt};

use crate::{
    Aes128Cfb8Enc, ClientPacket, CompressionLevel, CompressionThreshold, MAX_PACKET_DATA_SIZE,
    MAX_PACKET_SIZE, PacketEncodeError, VarInt, WritingError, ser::NetworkWriteExt,
};

// raw -> compress -> encrypt

/// Frame buffers larger than this are not kept between batches (`lith::FRAME_BUFFER_REUSE`):
/// a batch of chunks can be megabytes, and the buffer lives as long as the connection.
///
/// Measured play batches average a few dozen bytes, so 16 KiB keeps every ordinary batch
/// allocation-free while 2000 connections hold at most 32 MiB of idle frame buffers (on top of
/// the socket write buffers, 64 KiB each with `lith::LARGE_WRITE_BUFFER`: 128 MiB at 2000).
pub const MAX_KEPT_FRAME_BUFFER: usize = 16 * 1024;

/// Free output room that always lets zlib move on (a stored block header is 5 bytes, the
/// trailer 4): less is treated as full, more without progress as a broken compressor.
const COMPRESS_SLACK: usize = 64;

/// Encoder: Server -> Client
/// Supports `ZLib` endecoding/compression
/// Supports Aes128 Encryption
pub struct TCPNetworkEncoder<W: AsyncWrite + Unpin> {
    writer: W,
    cipher: Option<Aes128Cfb8Enc>,
    // compression and compression threshold
    compression: Option<(CompressionThreshold, CompressionLevel)>,
    // Reused compressor to avoid constructing zlib state per packet.
    compressor: Option<(CompressionLevel, Compress)>,
    // Reused compression buffer to avoid allocating a new Vec for each packet.
    compression_scratch: Vec<u8>,
    frame_scratch: Vec<u8>,
}

impl<W: AsyncWrite + Unpin> TCPNetworkEncoder<W> {
    pub const fn new(writer: W) -> Self {
        Self {
            writer,
            cipher: None,
            compression: None,
            compressor: None,
            compression_scratch: Vec::new(),
            frame_scratch: Vec::new(),
        }
    }

    pub const fn set_compression(
        &mut self,
        compression_info: (CompressionThreshold, CompressionLevel),
    ) {
        self.compression = Some(compression_info);
    }

    /// Replaces the underlying writer (e.g. a larger socket buffer once the client is logged in).
    /// Cipher, compression and scratch buffers stay as they are.
    #[must_use]
    pub fn map_writer(self, f: impl FnOnce(W) -> W) -> Self {
        let Self {
            writer,
            cipher,
            compression,
            compressor,
            compression_scratch,
            frame_scratch,
        } = self;
        Self {
            writer: f(writer),
            cipher,
            compression,
            compressor,
            compression_scratch,
            frame_scratch,
        }
    }

    /// The underlying writer.
    pub const fn writer(&self) -> &W {
        &self.writer
    }

    /// An empty buffer to frame a batch of packets into. With `lith::FRAME_BUFFER_REUSE`
    /// (Krypton-style) the one of the last batch, so a batch costs no allocation; else a new one.
    pub fn take_frame_buffer(&mut self) -> Vec<u8> {
        if lith::FRAME_BUFFER_REUSE.on() {
            let mut frame = std::mem::take(&mut self.frame_scratch);
            frame.clear();
            frame
        } else {
            Vec::new()
        }
    }

    /// Gives a buffer from [`Self::take_frame_buffer`] back once its frames are written.
    pub fn return_frame_buffer(&mut self, mut frame: Vec<u8>) {
        if lith::FRAME_BUFFER_REUSE.on() && frame.capacity() <= MAX_KEPT_FRAME_BUFFER {
            frame.clear();
            self.frame_scratch = frame;
        }
    }

    /// NOTE: Encryption can only be set; a minecraft stream cannot go back to being unencrypted
    pub fn set_encryption(&mut self, key: &[u8; 16]) -> Result<(), PacketEncodeError> {
        self.set_encryption_with_iv(key, key)
    }

    /// [`Self::set_encryption`] with a first block of its own, as since Minecraft 26.4.
    pub fn set_encryption_with_iv(
        &mut self,
        key: &[u8; 16],
        iv: &[u8; 16],
    ) -> Result<(), PacketEncodeError> {
        if self.cipher.is_some() {
            return Err(PacketEncodeError::Message(
                "Encryption already enabled".into(),
            ));
        }
        let cipher = Aes128Cfb8Enc::new_from_slices(key, iv)
            .map_err(|_| PacketEncodeError::Message("Invalid key".into()))?;
        self.cipher = Some(cipher);
        Ok(())
    }

    fn compress_packet_data(
        &mut self,
        packet_data: &[u8],
        compression_level: CompressionLevel,
    ) -> Result<(), PacketEncodeError> {
        self.compression_scratch.clear();
        let reserve_hint = packet_data
            .len()
            .saturating_add(packet_data.len() / 16)
            .saturating_add(64);
        // Empty after `clear()`, so `reserve` makes room for the whole hint.
        self.compression_scratch.reserve(reserve_hint);

        let needs_new_compressor = match self.compressor.as_ref() {
            Some((level, _)) => *level != compression_level,
            None => true,
        };
        if needs_new_compressor {
            self.compressor = Some((
                compression_level,
                Compress::new(Compression::new(compression_level), true),
            ));
        }

        let (_, compressor) = self.compressor.as_mut().ok_or_else(|| {
            PacketEncodeError::Message("compressor must be present after initialization".into())
        })?;
        compressor.reset();
        // Level 0 (stored blocks) can need more room than the hint: then the compressor stops
        // with `Ok` and continues once there is more space. The room doubles each time it runs
        // out, up to `limit`: output past that cannot fit in a packet (`MAX_PACKET_SIZE`).
        // Every round must move input or output (a stall with free room is a backend error),
        // so the loop ends: output is bounded by `limit`, input by the packet.
        let limit = reserve_hint
            .max(MAX_PACKET_SIZE as usize)
            .saturating_add(COMPRESS_SLACK);
        loop {
            let (in_before, out_before) = (compressor.total_in(), compressor.total_out());
            let consumed = usize::try_from(in_before).unwrap_or(usize::MAX);
            let status = compressor
                .compress_vec(
                    packet_data.get(consumed..).unwrap_or_default(),
                    &mut self.compression_scratch,
                    FlushCompress::Finish,
                )
                .map_err(|err| PacketEncodeError::CompressionFailed(err.to_string()))?;
            if matches!(status, Status::StreamEnd) {
                return Ok(());
            }
            let progressed =
                compressor.total_in() != in_before || compressor.total_out() != out_before;
            let room = self.compression_scratch.capacity() - self.compression_scratch.len();
            if room >= COMPRESS_SLACK {
                if progressed {
                    continue;
                }
                return Err(PacketEncodeError::CompressionFailed(format!(
                    "Compressor made no progress with {room} bytes free ({status:?})"
                )));
            }
            let capacity = self.compression_scratch.capacity();
            if capacity >= limit {
                return Err(PacketEncodeError::TooLong(self.compression_scratch.len()));
            }
            let grown = capacity.saturating_mul(2).max(COMPRESS_SLACK).min(limit);
            self.compression_scratch
                .reserve_exact(grown - self.compression_scratch.len());
        }
    }

    /// Appends a Clientbound `ClientPacket` to the internal buffer and applies compression when needed.
    ///
    /// If compression is enabled and the packet size exceeds the threshold, the packet is compressed.
    /// The packet is prefixed with its length and, if compressed, the uncompressed data length.
    /// The packet format is as follows:
    ///
    /// **Uncompressed:**
    /// |-----------------------|
    /// | Packet Length (`VarInt`)|
    /// |-----------------------|
    /// | Packet ID (`VarInt`)    |
    /// |-----------------------|
    /// | Data (Byte Array)     |
    /// |-----------------------|
    ///
    /// **Compressed:**
    /// |------------------------|
    /// | Packet Length (`VarInt`) |
    /// |------------------------|
    /// | Data Length (`VarInt`)   |
    /// |------------------------|
    /// | Packet ID (`VarInt`)     |
    /// |------------------------|
    /// | Data (Byte Array)      |
    /// |------------------------|
    ///
    /// -   `Packet Length`: The total length of the packet *excluding* the `Packet Length` field itself.
    /// -   `Data Length`: (Only present in compressed packets) The length of the uncompressed `Packet ID` and `Data`.
    /// -   `Packet ID`: The ID of the packet.
    /// -   `Data`: The packet's data.
    ///
    /// NOTE: This method does not flush. Call [`Self::flush`] to flush buffered data.
    pub async fn write_packet(&mut self, packet_data: Bytes) -> Result<(), PacketEncodeError> {
        let mut frame = std::mem::take(&mut self.frame_scratch);
        frame.clear();
        let framed = self.frame_packet(&packet_data, &mut frame);
        let result = match framed {
            Ok(()) => self.write_frame(&mut frame).await,
            Err(err) => Err(err),
        };
        self.frame_scratch = frame;
        result
    }

    /// Encrypts the owned frame in place, then writes the resulting ciphertext through
    /// the existing writer. On a write error, the connection must be discarded:
    /// the cipher has already advanced and the frame cannot be retried.
    pub async fn write_frame(&mut self, frame: &mut [u8]) -> Result<(), PacketEncodeError> {
        if let Some(cipher) = &mut self.cipher {
            cipher.encrypt(frame);
        }
        self.writer
            .write_all(frame)
            .await
            .map_err(|err| PacketEncodeError::Message(err.to_string()))
    }

    #[must_use]
    pub fn is_compressing_packet(&self, packet_data: &Bytes) -> bool {
        self.compression
            .is_some_and(|(threshold, _)| packet_data.len() >= threshold)
    }

    #[allow(clippy::too_many_lines)]
    pub fn frame_packet(
        &mut self,
        packet_data: &Bytes,
        out: &mut Vec<u8>,
    ) -> Result<(), PacketEncodeError> {
        let data_len = packet_data.len();
        if data_len > MAX_PACKET_DATA_SIZE {
            return Err(PacketEncodeError::TooLong(data_len));
        }

        let data_len_var_int: VarInt = data_len.try_into().map_err(|_| {
            PacketEncodeError::Message(format!(
                "Packet data length is too large to fit in VarInt! ({data_len})"
            ))
        })?;

        let mut header_buf = [0u8; 10];
        let mut header_cursor = std::io::Cursor::new(&mut header_buf[..]);

        let payload_to_write: &[u8] = if let Some((compression_threshold, compression_level)) =
            self.compression
        {
            if data_len >= compression_threshold {
                self.compress_packet_data(packet_data.as_ref(), compression_level)?;
                debug_assert!(!self.compression_scratch.is_empty());

                let full_packet_len_var_int: VarInt = (data_len_var_int.written_size()
                    + self.compression_scratch.len())
                .try_into()
                .map_err(|_| {
                    PacketEncodeError::Message(format!(
                        "Full packet length is too large to fit in VarInt! ({data_len})"
                    ))
                })?;

                let complete_serialization_length =
                    full_packet_len_var_int.written_size() + full_packet_len_var_int.0 as usize;
                if complete_serialization_length > MAX_PACKET_SIZE as usize {
                    return Err(PacketEncodeError::TooLong(complete_serialization_length));
                }

                full_packet_len_var_int
                    .encode(&mut header_cursor)
                    .map_err(|err| PacketEncodeError::Message(err.to_string()))?;
                data_len_var_int
                    .encode(&mut header_cursor)
                    .map_err(|err| PacketEncodeError::Message(err.to_string()))?;

                self.compression_scratch.as_slice()
            } else {
                let data_len_var_int: VarInt = 0.into();
                let full_packet_len_var_int: VarInt = (data_len_var_int.written_size() + data_len)
                    .try_into()
                    .map_err(|_| {
                        PacketEncodeError::Message(format!(
                            "Full packet length is too large to fit in VarInt! ({data_len})"
                        ))
                    })?;

                let complete_serialization_length =
                    full_packet_len_var_int.written_size() + full_packet_len_var_int.0 as usize;
                if complete_serialization_length > MAX_PACKET_SIZE as usize {
                    return Err(PacketEncodeError::TooLong(complete_serialization_length));
                }

                full_packet_len_var_int
                    .encode(&mut header_cursor)
                    .map_err(|err| PacketEncodeError::Message(err.to_string()))?;
                data_len_var_int
                    .encode(&mut header_cursor)
                    .map_err(|err| PacketEncodeError::Message(err.to_string()))?;

                packet_data.as_ref()
            }
        } else {
            let full_packet_len_var_int: VarInt = data_len_var_int;

            let complete_serialization_length =
                full_packet_len_var_int.written_size() + full_packet_len_var_int.0 as usize;
            if complete_serialization_length > MAX_PACKET_SIZE as usize {
                return Err(PacketEncodeError::TooLong(complete_serialization_length));
            }

            full_packet_len_var_int
                .encode(&mut header_cursor)
                .map_err(|err| PacketEncodeError::Message(err.to_string()))?;

            packet_data.as_ref()
        };

        let header_len = header_cursor.position() as usize;
        let header_bytes = &header_buf[..header_len];

        out.reserve(header_len + payload_to_write.len());
        out.extend_from_slice(header_bytes);
        out.extend_from_slice(payload_to_write);

        Ok(())
    }

    pub async fn flush(&mut self) -> Result<(), PacketEncodeError> {
        self.writer
            .flush()
            .await
            .map_err(|err| PacketEncodeError::Message(err.to_string()))
    }
}

pub fn write_packet<P: ClientPacket + ?Sized>(
    packet: &P,
    version: &JavaMinecraftVersion,
    mut write: impl std::io::Write,
) -> Result<(), WritingError> {
    let version_number = P::to_id(*version);
    if version_number == -1 {
        return Err(WritingError::UnsupportedVersion(*version));
    }
    write.write_var_int(&VarInt(version_number))?;
    packet.write_packet_data(write, version)
}

pub fn serialize_packet<P: ClientPacket + ?Sized>(
    packet: &P,
    version: &JavaMinecraftVersion,
) -> Result<Bytes, WritingError> {
    let mut packet_buf = Vec::new();
    write_packet(packet, version, &mut packet_buf)?;
    Ok(packet_buf.into())
}

#[derive(Error, Debug)]
#[error("Invalid compression Level")]
pub struct CompressionLevelError;

#[cfg(test)]
mod tests {
    use std::io::Read;

    use super::*;
    use crate::java::client::status::CStatusResponse;
    use crate::packet::MultiVersionJavaPacket;
    use crate::ser::{NetworkReadExt, NetworkWriteExt};
    use crate::{ClientPacket, ReadingError};
    use aes::Aes128;
    use aes::cipher::KeyIvInit;
    use cfb8::Decryptor as Cfb8Decryptor;
    use flate2::read::ZlibDecoder;
    use pumpkin_data::packet::clientbound::status::STATUS_RESPONSE;
    use pumpkin_macros::java_packet;
    use pumpkin_util::version::JavaMinecraftVersion;

    /// Define a custom packet for testing maximum packet size
    #[java_packet(STATUS_RESPONSE)]
    pub struct MaxSizePacket {
        data: Vec<u8>,
    }

    impl MaxSizePacket {
        pub fn new(size: usize) -> Self {
            Self {
                data: vec![0xAB; size], // Fill with arbitrary data
            }
        }
    }

    impl ClientPacket for MaxSizePacket {
        fn write_packet_data(
            &self,
            mut write: impl std::io::Write,
            _version: &JavaMinecraftVersion,
        ) -> Result<(), crate::WritingError> {
            write
                .write_all(&self.data)
                .map_err(crate::WritingError::IoError)?;
            Ok(())
        }
    }

    /// Helper function to decode a `VarInt` from bytes
    fn decode_varint(buffer: &mut &[u8]) -> Result<i32, ReadingError> {
        Ok(buffer.get_var_int()?.0)
    }

    /// Helper function to decompress data using libdeflater's Zlib decompressor
    fn decompress_zlib(data: &[u8], expected_size: usize) -> Result<Vec<u8>, std::io::Error> {
        assert!(!data.is_empty());
        let mut decompressed = vec![0u8; expected_size];
        ZlibDecoder::new(data).read_exact(&mut decompressed)?;
        Ok(decompressed)
    }

    /// Helper function to decrypt data using AES-128 CFB-8 mode
    fn decrypt_aes128(
        encrypted_data: &mut [u8],
        key: &[u8; 16],
        iv: &[u8; 16],
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut decryptor =
            Cfb8Decryptor::<Aes128>::new_from_slices(key, iv).map_err(|_| "Invalid key/iv")?;
        decryptor.decrypt(encrypted_data);
        Ok(())
    }

    /// Helper function to build a packet with optional compression and encryption
    async fn build_packet_with_encoder<T: ClientPacket>(
        packet: &T,
        compression_info: Option<(CompressionThreshold, CompressionLevel)>,
        key: Option<&[u8; 16]>,
    ) -> Result<Box<[u8]>, Box<dyn std::error::Error>> {
        let mut buf = Vec::new();
        let mut encoder = TCPNetworkEncoder::new(&mut buf);
        if let Some(compression_info) = compression_info {
            encoder.set_compression(compression_info);
        }

        if let Some(key) = key {
            encoder.set_encryption(key).map_err(|e| e.to_string())?;
        }

        let mut packet_buf = Vec::new();
        let writer = &mut packet_buf;
        writer.write_var_int(&VarInt(T::to_id(JavaMinecraftVersion::V_1_21_11)))?;
        packet.write_packet_data(writer, &JavaMinecraftVersion::V_1_21_11)?;

        encoder
            .write_packet(packet_buf.into())
            .await
            .map_err(|e| e.to_string())?;

        Ok(buf.into_boxed_slice())
    }

    /// Test encoding without compression and encryption
    #[tokio::test]
    async fn encode_without_compression_and_encryption() -> Result<(), Box<dyn std::error::Error>> {
        // Create a CStatusResponse packet
        let packet =
            CStatusResponse::new(String::from("{\"description\": \"A Minecraft Server\"}"));

        // Build the packet without compression and encryption
        let packet_bytes = build_packet_with_encoder(&packet, None, None).await?;

        // Decode the packet manually to verify correctness
        let mut buffer = &packet_bytes[..];

        // Read packet length VarInt
        let packet_length = decode_varint(&mut buffer).map_err(|e| e.to_string())?;
        assert_eq!(
            packet_length as usize,
            buffer.len(),
            "Packet length mismatch"
        );

        // Read packet ID VarInt
        let decoded_packet_id = decode_varint(&mut buffer).map_err(|e| e.to_string())?;
        assert_eq!(
            decoded_packet_id,
            CStatusResponse::to_id(JavaMinecraftVersion::V_1_21_11)
        );

        // Remaining buffer is the payload
        // We need to obtain the expected payload
        let mut expected_payload = Vec::new();
        packet.write_packet_data(&mut expected_payload, &JavaMinecraftVersion::V_1_21_11)?;

        assert_eq!(buffer, expected_payload);
        Ok(())
    }

    /// Test encoding with compression
    #[tokio::test]
    async fn encode_with_compression() -> Result<(), Box<dyn std::error::Error>> {
        // Create a CStatusResponse packet
        let packet = CStatusResponse::new("{\"description\": \"A Minecraft Server\"}".to_string());

        // Build the packet with compression enabled
        let packet_bytes = build_packet_with_encoder(&packet, Some((0, 6)), None).await?;

        // Decode the packet manually to verify correctness
        let mut buffer = &packet_bytes[..];

        // Read packet length VarInt
        let packet_length = decode_varint(&mut buffer).map_err(|e| e.to_string())?;
        assert_eq!(
            packet_length as usize,
            buffer.len(),
            "Packet length mismatch"
        );

        // Read data length VarInt (uncompressed data length)
        let data_length = decode_varint(&mut buffer).map_err(|e| e.to_string())?;
        let mut expected_payload = Vec::new();
        packet.write_packet_data(&mut expected_payload, &JavaMinecraftVersion::V_1_21_11)?;
        let uncompressed_data_length =
            VarInt(CStatusResponse::to_id(JavaMinecraftVersion::V_1_21_11)).written_size()
                + expected_payload.len();
        assert_eq!(data_length as usize, uncompressed_data_length);

        // Remaining buffer is the compressed data
        let compressed_data = buffer;

        // Decompress the data
        let decompressed_data = decompress_zlib(compressed_data, data_length as usize)?;

        // Verify packet ID and payload
        let mut decompressed_buffer = &decompressed_data[..];

        // Read packet ID VarInt
        let decoded_packet_id =
            decode_varint(&mut decompressed_buffer).map_err(|e| e.to_string())?;
        assert_eq!(
            decoded_packet_id,
            CStatusResponse::to_id(JavaMinecraftVersion::V_1_21_11)
        );

        // Remaining buffer is the payload
        assert_eq!(decompressed_buffer, expected_payload);
        Ok(())
    }

    /// Test encoding with encryption
    #[tokio::test]
    async fn encode_with_encryption() -> Result<(), Box<dyn std::error::Error>> {
        // Create a CStatusResponse packet
        let packet = CStatusResponse::new("{\"description\": \"A Minecraft Server\"}".to_string());

        // Encryption key and IV (IV is the same as key in this case)
        let key = [0x00u8; 16]; // Example key

        // Build the packet with encryption enabled (no compression)
        let mut packet_bytes = build_packet_with_encoder(&packet, None, Some(&key)).await?;

        // Decrypt the packet
        decrypt_aes128(&mut packet_bytes, &key, &key)?;

        // Decode the packet manually to verify correctness
        let mut buffer = &packet_bytes[..];

        // Read packet length VarInt
        let packet_length = decode_varint(&mut buffer).map_err(|e| e.to_string())?;
        assert_eq!(
            packet_length as usize,
            buffer.len(),
            "Packet length mismatch"
        );

        // Read packet ID VarInt
        let decoded_packet_id = decode_varint(&mut buffer).map_err(|e| e.to_string())?;
        assert_eq!(
            decoded_packet_id,
            CStatusResponse::to_id(JavaMinecraftVersion::V_1_21_11)
        );

        // Remaining buffer is the payload
        let mut expected_payload = Vec::new();
        packet.write_packet_data(&mut expected_payload, &JavaMinecraftVersion::V_1_21_11)?;
        assert_eq!(buffer, expected_payload);
        Ok(())
    }

    /// Test encoding with both compression and encryption
    #[tokio::test]
    async fn encode_with_compression_and_encryption() -> Result<(), Box<dyn std::error::Error>> {
        // Create a CStatusResponse packet
        let packet = CStatusResponse::new("{\"description\": \"A Minecraft Server\"}".to_string());

        // Encryption key and IV (IV is the same as key in this case)
        let key = [0x01u8; 16]; // Example key

        // Build the packet with both compression and encryption enabled
        // Compression threshold is set to 0 to force compression
        let mut packet_bytes = build_packet_with_encoder(&packet, Some((0, 6)), Some(&key)).await?;

        // Decrypt the packet
        decrypt_aes128(&mut packet_bytes, &key, &key)?;

        // Decode the packet manually to verify correctness
        let mut buffer = &packet_bytes[..];

        // Read packet length VarInt
        let packet_length = decode_varint(&mut buffer).map_err(|e| e.to_string())?;
        assert_eq!(
            packet_length as usize,
            buffer.len(),
            "Packet length mismatch"
        );

        // Read data length VarInt (uncompressed data length)
        let data_length = decode_varint(&mut buffer).map_err(|e| e.to_string())?;
        let mut expected_payload = Vec::new();
        packet.write_packet_data(&mut expected_payload, &JavaMinecraftVersion::V_1_21_11)?;
        let uncompressed_data_length =
            VarInt(CStatusResponse::to_id(JavaMinecraftVersion::V_1_21_11)).written_size()
                + expected_payload.len();
        assert_eq!(data_length as usize, uncompressed_data_length);

        // Remaining buffer is the compressed data
        let compressed_data = buffer;

        // Decompress the data
        let decompressed_data = decompress_zlib(compressed_data, data_length as usize)?;

        // Verify packet ID and payload
        let mut decompressed_buffer = &decompressed_data[..];

        // Read packet ID VarInt
        let decoded_packet_id =
            decode_varint(&mut decompressed_buffer).map_err(|e| e.to_string())?;
        assert_eq!(
            decoded_packet_id,
            CStatusResponse::to_id(JavaMinecraftVersion::V_1_21_11)
        );

        // Remaining buffer is the payload
        assert_eq!(decompressed_buffer, expected_payload);
        Ok(())
    }

    /// Test encoding with zero-length payload
    #[tokio::test]
    async fn encode_with_zero_length_payload() -> Result<(), Box<dyn std::error::Error>> {
        // Create a CStatusResponse packet with empty payload
        let packet = CStatusResponse::new(String::new());

        // Build the packet without compression and encryption
        let packet_bytes = build_packet_with_encoder(&packet, None, None).await?;

        // Decode the packet manually to verify correctness
        let mut buffer = &packet_bytes[..];

        // Read packet length VarInt
        let packet_length = decode_varint(&mut buffer).map_err(|e| e.to_string())?;
        assert_eq!(
            packet_length as usize,
            buffer.len(),
            "Packet length mismatch"
        );

        // Read packet ID VarInt
        let decoded_packet_id = decode_varint(&mut buffer).map_err(|e| e.to_string())?;
        assert_eq!(
            decoded_packet_id,
            CStatusResponse::to_id(JavaMinecraftVersion::V_1_21_11)
        );

        // Remaining buffer is the payload (empty)
        let mut expected_payload = Vec::new();
        packet.write_packet_data(&mut expected_payload, &JavaMinecraftVersion::V_1_21_11)?;

        assert_eq!(
            buffer.len(),
            expected_payload.len(),
            "Payload length mismatch"
        );
        assert_eq!(buffer, expected_payload);
        Ok(())
    }

    /// Test encoding with maximum length payload
    #[tokio::test]
    async fn encode_with_maximum_string_length() -> Result<(), Box<dyn std::error::Error>> {
        // Maximum allowed string length is 32767 bytes
        let max_string_length = 32767;
        let payload_str = "A".repeat(max_string_length);
        let packet = CStatusResponse::new(payload_str);

        // Build the packet without compression and encryption
        let packet_bytes = build_packet_with_encoder(&packet, None, None).await?;

        // Verify that the packet size does not exceed MAX_PACKET_SIZE as usize
        assert!(
            packet_bytes.len() <= MAX_PACKET_SIZE as usize,
            "Packet size exceeds maximum allowed size"
        );

        // Decode the packet manually to verify correctness
        let mut buffer = &packet_bytes[..];

        // Read packet length VarInt
        let packet_length = decode_varint(&mut buffer).map_err(|e| e.to_string())?;
        assert_eq!(
            packet_length as usize,
            buffer.len(),
            "Packet length mismatch"
        );

        // Read packet ID VarInt
        let decoded_packet_id = decode_varint(&mut buffer).map_err(|e| e.to_string())?;
        // Assume packet ID is 0 for CStatusResponse
        assert_eq!(
            decoded_packet_id,
            CStatusResponse::to_id(JavaMinecraftVersion::V_1_21_11)
        );

        // Remaining buffer is the payload
        let mut expected_payload = Vec::new();
        packet.write_packet_data(&mut expected_payload, &JavaMinecraftVersion::V_1_21_11)?;

        assert_eq!(buffer, expected_payload);
        Ok(())
    }

    /// Test encoding a packet that exceeds `MAX_PACKET_SIZE` as usize
    #[tokio::test]
    async fn encode_packet_exceeding_maximum_size() -> Result<(), Box<dyn std::error::Error>> {
        // Create a custom packet with data exceeding MAX_PACKET_SIZE as usize
        let data_size = MAX_PACKET_SIZE as usize + 1; // Exceed by 1 byte
        let packet = MaxSizePacket::new(data_size);

        // Build the packet without compression and encryption
        // This should return PacketEncodeError::TooLong
        let result = build_packet_with_encoder(&packet, None, None).await;
        assert!(result.is_err());
        // We can't easily check for TooLong since it's boxed, but we verified it returns an error
        Ok(())
    }

    /// Test encoding with a small payload that should not be compressed
    #[tokio::test]
    async fn encode_small_payload_no_compression() -> Result<(), Box<dyn std::error::Error>> {
        // Create a CStatusResponse packet with small payload
        let packet = CStatusResponse::new(String::from("Hi"));

        // Build the packet with compression enabled
        // Compression threshold is set to a value higher than payload length
        let packet_bytes = build_packet_with_encoder(&packet, Some((10, 6)), None).await?;

        // Decode the packet manually to verify that it was not compressed
        let mut buffer = &packet_bytes[..];

        // Read packet length VarInt
        let packet_length = decode_varint(&mut buffer).map_err(|e| e.to_string())?;
        assert_eq!(
            packet_length as usize,
            buffer.len(),
            "Packet length mismatch"
        );

        // Read data length VarInt (should be 0 indicating no compression)
        let data_length = decode_varint(&mut buffer).map_err(|e| e.to_string())?;
        assert_eq!(
            data_length, 0,
            "Data length should be 0 indicating no compression"
        );

        // Read packet ID VarInt
        let decoded_packet_id = decode_varint(&mut buffer).map_err(|e| e.to_string())?;
        assert_eq!(
            decoded_packet_id,
            CStatusResponse::to_id(JavaMinecraftVersion::V_1_21_11)
        );

        // Remaining buffer is the payload
        let mut expected_payload = Vec::new();
        packet.write_packet_data(&mut expected_payload, &JavaMinecraftVersion::V_1_21_11)?;

        assert_eq!(buffer, expected_payload);
        Ok(())
    }

    /// A downstream writer that alternates Pending and short successful writes.
    /// The encoder must keep the entire encrypted frame alive across all retries.
    struct PartialPendingWriter {
        bytes: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
        max_write: usize,
        pending_next: bool,
    }

    impl AsyncWrite for PartialPendingWriter {
        fn poll_write(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
            buf: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            if self.pending_next {
                self.pending_next = false;
                cx.waker().wake_by_ref();
                return std::task::Poll::Pending;
            }
            self.pending_next = true;
            let len = buf.len().min(self.max_write);
            self.bytes.lock().unwrap().extend_from_slice(&buf[..len]);
            std::task::Poll::Ready(Ok(len))
        }

        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }

        fn poll_shutdown(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn encrypted_frames_keep_cipher_state_through_partial_pending_writes() {
        let key = [0x35; 16];
        let mut first: Vec<u8> = (0..50_000).map(|i| (i % 251) as u8).collect();
        let mut second: Vec<u8> = (0..3_000).map(|i| (i % 197) as u8).collect();
        let first_len = first.len();
        let mut expected = first.clone();
        expected.extend_from_slice(&second);
        Aes128Cfb8Enc::new_from_slices(&key, &key)
            .unwrap()
            .encrypt(&mut expected);

        let bytes = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut encoder = TCPNetworkEncoder::new(PartialPendingWriter {
            bytes: bytes.clone(),
            max_write: 137,
            pending_next: true,
        });
        encoder.set_encryption(&key).unwrap();
        encoder.write_frame(&mut first).await.unwrap();
        encoder.flush().await.unwrap();
        assert!(encoder.set_encryption(&key).is_err());
        encoder.write_frame(&mut second).await.unwrap();
        encoder.flush().await.unwrap();

        assert_eq!(first.as_slice(), &expected[..first_len]);
        assert_eq!(second.as_slice(), &expected[first_len..]);
        assert_eq!(*bytes.lock().unwrap(), expected);
    }

    #[tokio::test]
    async fn buffered_plaintext_is_flushed_before_encryption_activation() {
        let key = [0x59; 16];
        let mut output = Vec::new();
        let mut encoder =
            TCPNetworkEncoder::new(tokio::io::BufWriter::with_capacity(256, &mut output));

        let mut plaintext = vec![1, 2, 3, 4, 5];
        encoder.write_frame(&mut plaintext).await.unwrap();
        // Before flush the plaintext remains only in the outer BufWriter.
        encoder.flush().await.unwrap();
        encoder.set_encryption(&key).unwrap();
        let mut encrypted = vec![6, 7, 8, 9, 10];
        encoder.write_frame(&mut encrypted).await.unwrap();
        encoder.flush().await.unwrap();

        let mut expected_encrypted = vec![6, 7, 8, 9, 10];
        Aes128Cfb8Enc::new_from_slices(&key, &key)
            .unwrap()
            .encrypt(&mut expected_encrypted);
        drop(encoder);
        assert_eq!(&output[..5], &[1, 2, 3, 4, 5]);
        assert_eq!(&output[5..], expected_encrypted);
    }

    #[tokio::test]
    async fn encrypted_frame_write_zero_is_reported() {
        let key = [0x13; 16];
        let bytes = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut encoder = TCPNetworkEncoder::new(PartialPendingWriter {
            bytes,
            max_write: 0,
            pending_next: false,
        });
        encoder.set_encryption(&key).unwrap();
        let mut frame = vec![1, 2, 3];
        let result = encoder.write_frame(&mut frame).await;
        assert!(result.is_err());
    }

    /// The Krypton-style switches that act in the encoder.
    fn krypton() -> [&'static pumpkin_util::lith::Switch; 2] {
        [&lith::CFB8_FAST, &lith::FRAME_BUFFER_REUSE]
    }

    /// Sets the Krypton switches from the bits of `mask` and restores them when dropped.
    struct KryptonSwitches(Vec<bool>);

    impl KryptonSwitches {
        fn set(mask: u8) -> Self {
            let before = krypton().iter().map(|switch| switch.on()).collect();
            for (bit, switch) in krypton().iter().enumerate() {
                switch.set(mask & (1 << bit) != 0);
            }
            Self(before)
        }
    }

    impl Drop for KryptonSwitches {
        fn drop(&mut self) {
            for (switch, &on) in krypton().iter().zip(&self.0) {
                switch.set(on);
            }
        }
    }

    /// Packet id plus payload: compressible, incompressible and around the threshold.
    fn krypton_packets() -> Vec<Bytes> {
        let mut noise = 0x1234_5678u32;
        let mut random = |len: usize| -> Vec<u8> {
            (0..len)
                .map(|_| {
                    noise ^= noise << 13;
                    noise ^= noise >> 17;
                    noise ^= noise << 5;
                    noise as u8
                })
                .collect()
        };
        let mut packets = Vec::new();
        for len in [1usize, 2, 63, 64, 255, 256, 257, 1000, 32_768, 300_000] {
            packets.push((0..len).map(|i| (i % 7) as u8).collect::<Vec<u8>>());
        }
        for len in [255usize, 256, 257, 5000, 100_000] {
            packets.push(random(len));
        }
        // A chunk-like packet: long runs, small palettes.
        packets.push(
            (0..1_500_000usize)
                .map(|i| if i % 4096 < 3000 { 0 } else { (i / 64) as u8 })
                .collect(),
        );
        packets.into_iter().map(Bytes::from).collect()
    }

    /// How `krypton_stream_via` frames the packets.
    #[derive(Clone, Copy)]
    enum Framing {
        /// One `write_packet` per packet (login, `send_packet_now`).
        PerPacket,
        /// The connection writer's path: batches of up to three packets, each framed into
        /// `take_frame_buffer`, written with `write_frame`, given back with `return_frame_buffer`.
        Batches,
    }

    /// The wire bytes for `packets` (all through one encoder) as the connection writer frames
    /// them, decrypted again.
    fn krypton_stream(
        packets: &[Bytes],
        compression: Option<(CompressionThreshold, CompressionLevel)>,
        key: Option<[u8; 16]>,
    ) -> Vec<u8> {
        krypton_stream_via(packets, compression, key, Framing::Batches).0
    }

    /// The decrypted wire bytes, and how many batches got a buffer that already had room (a
    /// reused one).
    fn krypton_stream_via(
        packets: &[Bytes],
        compression: Option<(CompressionThreshold, CompressionLevel)>,
        key: Option<[u8; 16]>,
        framing: Framing,
    ) -> (Vec<u8>, usize) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let mut wire = Vec::new();
        let mut reused = 0;
        runtime.block_on(async {
            let mut encoder = TCPNetworkEncoder::new(&mut wire);
            if let Some(compression) = compression {
                encoder.set_compression(compression);
            }
            if let Some(key) = key {
                encoder.set_encryption(&key).unwrap();
            }
            match framing {
                Framing::PerPacket => {
                    for packet in packets {
                        encoder.write_packet(packet.clone()).await.unwrap();
                    }
                }
                Framing::Batches => {
                    for batch in packets.chunks(3) {
                        let mut frame = encoder.take_frame_buffer();
                        assert!(frame.is_empty());
                        if frame.capacity() > 0 {
                            reused += 1;
                        }
                        for packet in batch {
                            encoder.frame_packet(packet, &mut frame).unwrap();
                        }
                        encoder.write_frame(&mut frame).await.unwrap();
                        encoder.return_frame_buffer(frame);
                    }
                }
            }
        });
        if let Some(key) = key {
            decrypt_aes128(&mut wire, &key, &key).unwrap();
        }
        (wire, reused)
    }

    /// Splits a decrypted stream into its packets (id plus payload), inflating compressed ones,
    /// and checks every frame the way the client does.
    fn krypton_decode(
        mut wire: &[u8],
        compression: Option<(CompressionThreshold, CompressionLevel)>,
    ) -> Vec<Vec<u8>> {
        let mut packets = Vec::new();
        while !wire.is_empty() {
            let len = decode_varint(&mut wire).unwrap() as usize;
            let mut frame = &wire[..len];
            wire = &wire[len..];
            let Some((threshold, _)) = compression else {
                packets.push(frame.to_vec());
                continue;
            };
            let data_len = decode_varint(&mut frame).unwrap() as usize;
            if data_len == 0 {
                assert!(
                    frame.len() < threshold,
                    "uncompressed frame over the threshold"
                );
                packets.push(frame.to_vec());
            } else {
                assert!(
                    data_len >= threshold,
                    "compressed frame under the threshold"
                );
                let packet = decompress_zlib(frame, data_len).unwrap();
                let mut rest = Vec::new();
                ZlibDecoder::new(frame).read_to_end(&mut rest).unwrap();
                assert_eq!(
                    rest.len(),
                    data_len,
                    "declared length is the inflated length"
                );
                packets.push(packet);
            }
        }
        packets
    }

    /// Every combination of the Krypton switches gives the client the same bytes as all off,
    /// and those decode (decrypted and inflated) to the packets sent, in the same order. The
    /// batches go through the writer's frame-buffer path, which reuses buffers only with
    /// `FRAME_BUFFER_REUSE`; one `write_packet` per packet gives the same bytes too.
    #[test]
    fn krypton_switches_keep_every_packet_identical() {
        let _guard = crate::TEST_SWITCH_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let packets = krypton_packets();
        let expected: Vec<Vec<u8>> = packets.iter().map(|packet| packet.to_vec()).collect();
        let compressions = [
            None,
            Some((256, 4)),
            Some((0, 1)),
            Some((256, 9)),
            Some((256, 0)),
            Some((64, 9)),
        ];
        for compression in compressions {
            for key in [None, Some([0x42u8; 16])] {
                let plain = {
                    let _switches = KryptonSwitches::set(0);
                    let (plain, reused) =
                        krypton_stream_via(&packets, compression, key, Framing::Batches);
                    assert_eq!(reused, 0, "no reuse with the switch off");
                    plain
                };
                assert_eq!(krypton_decode(&plain, compression), expected);
                for mask in 0..4u8 {
                    let _switches = KryptonSwitches::set(mask);
                    for framing in [Framing::Batches, Framing::PerPacket] {
                        let (wire, reused) =
                            krypton_stream_via(&packets, compression, key, framing);
                        assert!(
                            wire == plain,
                            "wire bytes differ: {compression:?} key {} mask {mask}",
                            key.is_some()
                        );
                        if matches!(framing, Framing::Batches) {
                            // Bit 1 is FRAME_BUFFER_REUSE.
                            assert_eq!(reused > 0, mask & 2 != 0, "reuse follows the switch");
                        }
                    }
                }
            }
        }
    }

    /// The threshold edges: `len >= threshold` is compressed, also at level 0 (stored blocks,
    /// which can need more room than the compressor's first buffer).
    #[test]
    fn compression_keeps_the_threshold_edges() {
        for level in [0, 4, 9] {
            for (len, compressed) in [(255usize, false), (256, true), (257, true), (70_000, true)] {
                let packet = Bytes::from(vec![9u8; len]);
                let wire = krypton_stream(std::slice::from_ref(&packet), Some((256, level)), None);
                let mut frame = &wire[..];
                let _frame_len = decode_varint(&mut frame).unwrap();
                let data_len = decode_varint(&mut frame).unwrap() as usize;
                assert_eq!(data_len != 0, compressed, "len {len} level {level}");
                assert_eq!(
                    krypton_decode(&wire, Some((256, level))),
                    [packet.to_vec()],
                    "len {len} level {level}"
                );
            }
        }
    }

    /// The compression buffer gets room for the whole hint even after a smaller packet left it
    /// with some capacity (level 0 stores, so it needs about the packet's size), and a packet
    /// whose stored output cannot fit in a frame is refused as too long.
    #[test]
    fn compression_buffer_grows_after_smaller_packets() {
        for level in [0, 1, 9] {
            let mut encoder = TCPNetworkEncoder::new(Vec::new());
            encoder.set_compression((64, level));
            for len in [100usize, 400, 1000, 5000, 70_000, 300_000] {
                let packet = Bytes::from((0..len).map(|i| (i * 7 % 251) as u8).collect::<Vec<_>>());
                let mut frame = Vec::new();
                encoder.frame_packet(&packet, &mut frame).unwrap();
                // The whole hint is reserved up front, not only the part above the old capacity.
                assert!(
                    encoder.compression_scratch.capacity() >= len + len / 16 + 64,
                    "level {level} len {len}"
                );
                let mut wire = &frame[..];
                let _ = decode_varint(&mut wire).unwrap();
                let data_len = decode_varint(&mut wire).unwrap() as usize;
                assert_eq!(data_len, len, "level {level}");
                assert_eq!(decompress_zlib(wire, data_len).unwrap(), packet.to_vec());
            }
        }
        let mut encoder = TCPNetworkEncoder::new(Vec::new());
        encoder.set_compression((64, 0));
        let mut noise = 0x9e37_79b9u32;
        let big = Bytes::from(
            (0..3 * 1024 * 1024)
                .map(|_| {
                    noise ^= noise << 13;
                    noise ^= noise >> 17;
                    noise ^= noise << 5;
                    noise as u8
                })
                .collect::<Vec<u8>>(),
        );
        let mut frame = Vec::new();
        assert!(matches!(
            encoder.frame_packet(&big, &mut frame),
            Err(PacketEncodeError::TooLong(_))
        ));
    }

    /// The compression rewrite (whole reserve, retry loop) has no switch, so its output at the
    /// levels that worked before must be the bytes one `compress_vec` call into a buffer with
    /// plenty of room gives (the old path), also after smaller packets left a smaller buffer.
    #[test]
    fn compression_output_matches_one_shot_reference() {
        for level in [1, 4, 9] {
            let mut encoder = TCPNetworkEncoder::new(Vec::new());
            for len in [100usize, 300, 5000, 70_000, 300_000, 1000, 2_000_000] {
                let packet: Vec<u8> = (0..len)
                    .map(|i| (i * 31 % 253) as u8 ^ (i >> 9) as u8)
                    .collect();
                encoder.compress_packet_data(&packet, level).unwrap();
                let mut reference = Vec::with_capacity(len * 2 + 1024);
                let status = Compress::new(Compression::new(level), true)
                    .compress_vec(&packet, &mut reference, FlushCompress::Finish)
                    .unwrap();
                assert!(matches!(status, Status::StreamEnd));
                assert!(
                    encoder.compression_scratch == reference,
                    "level {level} len {len}"
                );
            }
        }
    }

    /// The reused frame buffer starts empty every time and is not kept when it grew large.
    #[test]
    fn frame_buffer_reuse_hands_out_empty_buffers() {
        let _guard = crate::TEST_SWITCH_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for on in [false, true] {
            let _switches = KryptonSwitches::set(if on { 2 } else { 0 });
            let mut encoder = TCPNetworkEncoder::new(Vec::new());
            let mut frame = encoder.take_frame_buffer();
            assert!(frame.is_empty());
            frame.extend_from_slice(&[1, 2, 3]);
            encoder.return_frame_buffer(frame);
            let frame = encoder.take_frame_buffer();
            assert!(frame.is_empty());
            assert_eq!(frame.capacity() >= 3, on, "kept only with the switch");
            encoder.return_frame_buffer(vec![0; MAX_KEPT_FRAME_BUFFER + 1]);
            assert!(encoder.take_frame_buffer().capacity() <= MAX_KEPT_FRAME_BUFFER);
        }
    }
}
