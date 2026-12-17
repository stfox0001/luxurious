//! AES-128/CFB8 of a Java connection: the server encrypts what it sends and decrypts what it
//! receives, both with the shared secret as key and as initial vector.
//!
//! With `pumpkin_util::lith::CFB8_FAST` (Krypton-style) the shift register lives in one 128-bit
//! value, and decryption works out the key stream of many bytes at once: the key stream byte of
//! position `i` is the first byte of `AES(previous 16 ciphertext bytes)`, and on decryption all
//! of those are already known, so the block cipher runs on several registers in parallel.
//! Without it the `cfb8` crate does the work. Both keep the same register, so the switch may
//! change between two calls of one stream; the bytes are the same either way.

use aes::Aes128;
use aes::cipher::{BlockCipherEncrypt, InnerIvInit, InvalidLength, IvState, KeyInit};
use pumpkin_util::lith;

/// Bytes whose key stream is computed in one go on decryption.
const DECRYPT_LANES: usize = 32;

fn new_parts(key: &[u8], iv: &[u8]) -> Result<(Aes128, [u8; 16]), InvalidLength> {
    let cipher = Aes128::new_from_slice(key)?;
    let register: [u8; 16] = iv.try_into().map_err(|_| InvalidLength)?;
    Ok((cipher, register))
}

/// CFB8 encryption (server to client).
pub struct Aes128Cfb8Enc {
    cipher: Aes128,
    /// The last 16 ciphertext bytes (the initial vector before any). Stale while `plain` is set.
    register: [u8; 16],
    /// The `cfb8` crate's state while the switch is off, kept between calls like before the
    /// switch existed; its register moves back to `register` when the switch turns on.
    plain: Option<cfb8::Encryptor<Aes128>>,
}

impl Aes128Cfb8Enc {
    pub fn new_from_slices(key: &[u8], iv: &[u8]) -> Result<Self, InvalidLength> {
        let (cipher, register) = new_parts(key, iv)?;
        Ok(Self {
            cipher,
            register,
            plain: None,
        })
    }

    /// Encrypts `buf` in place, continuing the stream.
    pub fn encrypt(&mut self, buf: &mut [u8]) {
        if lith::CFB8_FAST.on() {
            if let Some(plain) = self.plain.take() {
                self.register = plain.iv_state().into();
            }
            self.encrypt_fast(buf);
        } else {
            self.encrypt_plain(buf);
        }
    }

    fn encrypt_plain(&mut self, buf: &mut [u8]) {
        let (cipher, register) = (&self.cipher, self.register);
        self.plain
            .get_or_insert_with(|| {
                cfb8::Encryptor::<Aes128>::inner_iv_init(cipher.clone(), &register.into())
            })
            .encrypt(buf);
    }

    fn encrypt_fast(&mut self, buf: &mut [u8]) {
        // Little-endian: byte 0 of the register is the lowest byte of the value.
        let mut register = u128::from_le_bytes(self.register);
        for byte in buf {
            let mut block = aes::Block::from(register.to_le_bytes());
            self.cipher.encrypt_block(&mut block);
            let encrypted = *byte ^ block[0];
            *byte = encrypted;
            register = (register >> 8) | (u128::from(encrypted) << 120);
        }
        self.register = register.to_le_bytes();
    }
}

/// CFB8 decryption (client to server).
pub struct Aes128Cfb8Dec {
    cipher: Aes128,
    /// The last 16 ciphertext bytes (the initial vector before any). Stale while `plain` is set.
    register: [u8; 16],
    /// The `cfb8` crate's state while the switch is off, kept between calls like before the
    /// switch existed; its register moves back to `register` when the switch turns on.
    plain: Option<cfb8::Decryptor<Aes128>>,
}

impl Aes128Cfb8Dec {
    pub fn new_from_slices(key: &[u8], iv: &[u8]) -> Result<Self, InvalidLength> {
        let (cipher, register) = new_parts(key, iv)?;
        Ok(Self {
            cipher,
            register,
            plain: None,
        })
    }

    /// Decrypts `buf` in place, continuing the stream.
    pub fn decrypt(&mut self, buf: &mut [u8]) {
        if lith::CFB8_FAST.on() {
            if let Some(plain) = self.plain.take() {
                self.register = plain.iv_state().into();
            }
            self.decrypt_fast(buf);
        } else {
            self.decrypt_plain(buf);
        }
    }

    fn decrypt_plain(&mut self, buf: &mut [u8]) {
        let (cipher, register) = (&self.cipher, self.register);
        self.plain
            .get_or_insert_with(|| {
                cfb8::Decryptor::<Aes128>::inner_iv_init(cipher.clone(), &register.into())
            })
            .decrypt(buf);
    }

    fn decrypt_fast(&mut self, buf: &mut [u8]) {
        // The register followed by the ciphertext of this round.
        let mut history = [0u8; 16 + DECRYPT_LANES];
        let mut blocks = [aes::Block::default(); DECRYPT_LANES];
        for chunk in buf.chunks_mut(DECRYPT_LANES) {
            let len = chunk.len();
            history[..16].copy_from_slice(&self.register);
            history[16..16 + len].copy_from_slice(chunk);
            for (lane, block) in blocks[..len].iter_mut().enumerate() {
                block.copy_from_slice(&history[lane..lane + 16]);
            }
            self.cipher.encrypt_blocks(&mut blocks[..len]);
            for (byte, block) in chunk.iter_mut().zip(&blocks[..len]) {
                *byte ^= block[0];
            }
            self.register.copy_from_slice(&history[len..len + 16]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::KeyIvInit;

    /// Restores the switch when a test ends or fails.
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            lith::CFB8_FAST.set(self.0);
        }
    }

    fn data(len: usize, seed: u32) -> Vec<u8> {
        (0..len)
            .map(|i| ((i as u32).wrapping_mul(2_654_435_761).wrapping_add(seed) >> 13) as u8)
            .collect()
    }

    /// Splits `len` into uneven pieces, as socket reads and frames come.
    fn pieces(len: usize) -> Vec<usize> {
        let sizes = [1, 2, 3, 15, 16, 17, 31, 32, 33, 64, 100, 1000, 4097];
        let mut out = Vec::new();
        let mut left = len;
        let mut i = 0;
        while left > 0 {
            let take = sizes[i % sizes.len()].min(left);
            out.push(take);
            left -= take;
            i += 1;
        }
        out
    }

    /// Both paths against the `cfb8` crate as reference, in pieces, also flipping the switch
    /// between pieces of one stream.
    #[test]
    fn cfb8_matches_the_reference_both_ways() {
        let _guard = crate::TEST_SWITCH_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _restore = Restore(lith::CFB8_FAST.on());
        for (key, len) in [([0u8; 16], 0usize), ([0x01; 16], 1), ([0x35; 16], 70_001)] {
            let iv: [u8; 16] = std::array::from_fn(|i| key[i] ^ (i as u8));
            let plain = data(len, u32::from(key[0]));
            let mut reference = plain.clone();
            cfb8::Encryptor::<Aes128>::new_from_slices(&key, &iv)
                .unwrap()
                .encrypt(&mut reference);

            for mode in 0..3 {
                let mut encryptor = Aes128Cfb8Enc::new_from_slices(&key, &iv).unwrap();
                let mut decryptor = Aes128Cfb8Dec::new_from_slices(&key, &iv).unwrap();
                let mut buf = plain.clone();
                let mut at = 0;
                for (n, piece) in pieces(len).into_iter().enumerate() {
                    lith::CFB8_FAST.set(match mode {
                        0 => false,
                        1 => true,
                        _ => n % 2 == 0,
                    });
                    encryptor.encrypt(&mut buf[at..at + piece]);
                    at += piece;
                }
                assert_eq!(buf, reference, "encrypt mode {mode} len {len}");
                let mut at = 0;
                for (n, piece) in pieces(len).into_iter().rev().enumerate() {
                    lith::CFB8_FAST.set(match mode {
                        0 => false,
                        1 => true,
                        _ => n % 2 == 1,
                    });
                    decryptor.decrypt(&mut buf[at..at + piece]);
                    at += piece;
                }
                assert_eq!(buf, plain, "decrypt mode {mode} len {len}");
            }
        }
    }

    /// Known answer: AES-128 CFB8 vector of NIST SP 800-38A (F.3.7).
    #[test]
    fn cfb8_nist_vector() {
        let _guard = crate::TEST_SWITCH_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _restore = Restore(lith::CFB8_FAST.on());
        let key = [
            0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf,
            0x4f, 0x3c,
        ];
        let iv: [u8; 16] = std::array::from_fn(|i| i as u8);
        let plain = [
            0x6b, 0xc1, 0xbe, 0xe2, 0x2e, 0x40, 0x9f, 0x96, 0xe9, 0x3d, 0x7e, 0x11, 0x73, 0x93,
            0x17, 0x2a, 0xae, 0x2d,
        ];
        let cipher = [
            0x3b, 0x79, 0x42, 0x4c, 0x9c, 0x0d, 0xd4, 0x36, 0xba, 0xce, 0x9e, 0x0e, 0xd4, 0x58,
            0x6a, 0x4f, 0x32, 0xb9,
        ];
        for fast in [false, true] {
            lith::CFB8_FAST.set(fast);
            let mut buf = plain;
            Aes128Cfb8Enc::new_from_slices(&key, &iv)
                .unwrap()
                .encrypt(&mut buf);
            assert_eq!(buf, cipher, "fast {fast}");
            Aes128Cfb8Dec::new_from_slices(&key, &iv)
                .unwrap()
                .decrypt(&mut buf);
            assert_eq!(buf, plain, "fast {fast}");
        }
    }

    #[test]
    fn cfb8_rejects_bad_lengths() {
        assert!(Aes128Cfb8Enc::new_from_slices(&[0; 15], &[0; 16]).is_err());
        assert!(Aes128Cfb8Dec::new_from_slices(&[0; 16], &[0; 15]).is_err());
    }

    /// Hands out its bytes in pieces of 1, 33 and 4097 bytes and flips `cfb8_fast` before each
    /// read, as a socket read loop would see them.
    struct Dribble {
        data: Vec<u8>,
        pos: usize,
        reads: usize,
        flip: bool,
    }

    impl tokio::io::AsyncRead for Dribble {
        fn poll_read(
            mut self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            let size = [1, 33, 4097][self.reads % 3];
            if self.flip {
                lith::CFB8_FAST.set(self.reads.is_multiple_of(2));
            }
            self.reads += 1;
            let take = size.min(buf.remaining()).min(self.data.len() - self.pos);
            buf.put_slice(&self.data[self.pos..self.pos + take]);
            self.pos += take;
            std::task::Poll::Ready(Ok(()))
        }
    }

    /// The connection's `StreamDecryptor` with uneven reads, fast, plain and switched between
    /// reads, gives back exactly what the `cfb8` crate encrypted.
    #[test]
    fn stream_decryptor_uneven_reads() {
        use tokio::io::AsyncReadExt;
        let _guard = crate::TEST_SWITCH_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _restore = Restore(lith::CFB8_FAST.on());
        let key = [0x6b; 16];
        let plain = data(50_003, 9);
        let mut wire = plain.clone();
        cfb8::Encryptor::<Aes128>::new_from_slices(&key, &key)
            .unwrap()
            .encrypt(&mut wire);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        for mode in 0..3 {
            lith::CFB8_FAST.set(mode == 1);
            let mut reader = crate::StreamDecryptor::new(
                Aes128Cfb8Dec::new_from_slices(&key, &key).unwrap(),
                Dribble {
                    data: wire.clone(),
                    pos: 0,
                    reads: 0,
                    flip: mode == 2,
                },
            );
            let mut out = Vec::new();
            runtime.block_on(async {
                // Small destination buffers too, so reads end mid-block.
                let mut piece = [0u8; 7];
                loop {
                    let n = reader.read(&mut piece).await.unwrap();
                    if n == 0 {
                        break;
                    }
                    out.extend_from_slice(&piece[..n]);
                    if out.len() > 20_000 {
                        reader.read_to_end(&mut out).await.unwrap();
                        break;
                    }
                }
            });
            assert!(out == plain, "mode {mode}");
        }
    }
}
