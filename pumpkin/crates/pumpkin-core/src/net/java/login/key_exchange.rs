//! The key exchange of Minecraft 26.4 (protocol 778) for clients a plugin translates to 26.3.
//!
//! The encryption and the compression of a connection are not part of what a packet translator can
//! change here, so the server talks these packets of the login itself: X25519 instead of RSA, one
//! key for each direction, and a new option of the connection starts for the packets from the
//! client only after the client confirmed it.

use curve25519_dalek::MontgomeryPoint;
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

/// The first protocol with this login.
pub const FIRST_PROTOCOL: i32 = 778;

/// Clientbound: salt, server name, public key, whether to authenticate.
pub const KEY_ID: i32 = 1;
/// Clientbound: the threshold.
pub const SETUP_COMPRESSION_ID: i32 = 3;
/// Clientbound: the options that apply to every packet after this one.
pub const APPLY_OPTIONS_ID: i32 = 6;
/// Serverbound: public key and integrity digest.
pub const CLIENT_KEY_ID: i32 = 1;
/// Serverbound: the options of the oldest open [`APPLY_OPTIONS_ID`] apply to every packet after
/// this one.
pub const OPTIONS_APPLIED_ID: i32 = 5;

pub const OPTION_ENCRYPTION: u8 = 1;
pub const OPTION_COMPRESSION: u8 = 2;

pub const SERVER_NAME: &str = "server";

/// The start of an X.509 encoded X25519 key; the 32 bytes of the key follow.
const X509_PREFIX: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x6e, 0x03, 0x21, 0x00,
];
const X509_LEN: usize = X509_PREFIX.len() + 32;

const SALT: [i64; 3] = [
    3_195_254_534_265_565_831,
    8_302_438_179_253_405_948,
    6_794_457_759_077_931_664,
];

type X509Key = [u8; X509_LEN];

/// The server's half of a key exchange.
pub struct KeyExchange {
    secret: [u8; 32],
    salt: i64,
    authenticate: bool,
}

/// A key and the first block for one direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamKey {
    pub key: [u8; 16],
    pub iv: [u8; 16],
}

pub struct SessionKeys {
    pub to_client: StreamKey,
    pub to_server: StreamKey,
    /// The server id for the session service.
    pub server_id: String,
}

fn hmac(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    #[expect(clippy::expect_used, reason = "HMAC takes keys of any length")]
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC key");
    for part in parts {
        mac.update(part);
    }
    mac.finalize().into_bytes().into()
}

fn x509(key: &[u8; 32]) -> X509Key {
    let mut out = [0; X509_LEN];
    out[..X509_PREFIX.len()].copy_from_slice(&X509_PREFIX);
    out[X509_PREFIX.len()..].copy_from_slice(key);
    out
}

/// `java.util.Random(seed).nextBytes`, called once for each block.
fn java_random_blocks(seed: i32) -> [[u8; 16]; 2] {
    const MULTIPLIER: u64 = 0x5_DEEC_E66D;
    const MASK: u64 = (1 << 48) - 1;
    let mut state = (i64::from(seed) as u64 ^ MULTIPLIER) & MASK;
    std::array::from_fn(|_| {
        let mut block = [0; 16];
        for word in block.chunks_exact_mut(4) {
            state = state.wrapping_mul(MULTIPLIER).wrapping_add(0xB) & MASK;
            word.copy_from_slice(&((state >> 16) as u32).to_le_bytes());
        }
        block
    })
}

/// RFC 4648 base 32 with the extended hex alphabet. The 25 bytes used here need no padding.
fn base32_hex(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHIJKLMNOPQRSTUV";
    bytes
        .chunks(5)
        .flat_map(|chunk| {
            let bits = chunk.iter().fold(0u64, |bits, b| bits << 8 | u64::from(*b));
            (0..8)
                .rev()
                .map(move |i| ALPHABET[(bits >> (i * 5)) as usize & 31] as char)
        })
        .collect()
}

impl KeyExchange {
    #[must_use]
    pub fn new(authenticate: bool) -> Self {
        Self {
            secret: rand::random(),
            salt: rand::random(),
            authenticate,
        }
    }

    fn public_key(&self) -> X509Key {
        x509(MontgomeryPoint::mul_base_clamped(self.secret).as_bytes())
    }

    /// The body of the packet [`KEY_ID`].
    #[must_use]
    pub fn request(&self) -> Vec<u8> {
        let mut body = self.salt.to_be_bytes().to_vec();
        for part in [SERVER_NAME.as_bytes(), &self.public_key()] {
            // Both are shorter than 128 bytes.
            body.push(part.len() as u8);
            body.extend_from_slice(part);
        }
        body.push(u8::from(self.authenticate));
        body
    }

    /// Reads the client's answer. `None` when it is malformed or does not fit the request.
    #[must_use]
    pub fn finish(&self, answer: &[u8], client_name: &str, protocol: i32) -> Option<SessionKeys> {
        let (len, answer) = answer.split_first()?;
        if usize::from(*len) != X509_LEN || answer.len() != X509_LEN + 32 {
            return None;
        }
        let (client_key, digest) = answer.split_at(X509_LEN);
        let raw_key: [u8; 32] = client_key.strip_prefix(&X509_PREFIX)?.try_into().ok()?;
        let shared = MontgomeryPoint(raw_key).mul_clamped(self.secret).to_bytes();
        // A key of low order: anyone could know the result.
        if shared == [0; 32] {
            return None;
        }

        let server_key = self.public_key();
        let salt = self.salt.to_be_bytes();
        let mut extract_salt = salt.to_vec();
        for part in SALT {
            extract_salt.extend_from_slice(&part.to_be_bytes());
        }
        let root = hmac(&extract_salt, &[&shared]);
        let expand = |label: &str| hmac(&root, &[label.as_bytes(), &[1]]);
        let names = format!("a={SERVER_NAME};b={client_name}");
        let connection = format!("{names};protocol={protocol}");

        let expected = hmac(
            &expand(&format!("verify;{names}")),
            &[
                &protocol.to_be_bytes(),
                b"+",
                &salt,
                b"+",
                &[if self.authenticate { 1 } else { 2 }],
                b"+",
                SERVER_NAME.as_bytes(),
                b"+",
                &server_key,
                b"+",
                client_name.as_bytes(),
                b"+",
                client_key,
            ],
        );
        // In constant time.
        if expected
            .iter()
            .zip(digest)
            .fold(0, |diff, (a, b)| diff | (a ^ b))
            != 0
        {
            return None;
        }

        // `Arrays.hashCode(byte[])`
        let seed = expected.iter().fold(1i32, |hash, b| {
            hash.wrapping_mul(31).wrapping_add(i32::from(*b as i8))
        });
        let [to_client_iv, to_server_iv] = java_random_blocks(seed);
        let stream = |label: &str, iv| {
            let mut key = [0; 16];
            key.copy_from_slice(&expand(&format!("{label};{connection}"))[..16]);
            StreamKey { key, iv }
        };
        let id = hmac(
            &expand(&format!("authenticate;{names}")),
            &[&server_key, b"+", client_key],
        );
        Some(SessionKeys {
            to_client: stream("a_to_b", to_client_iv),
            to_server: stream("b_to_a", to_server_iv),
            server_id: base32_hex(&id[..25]),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
            .collect()
    }

    /// Computed with the classes of the 26.4 client.
    #[test]
    fn same_keys_as_the_client() {
        let exchange = KeyExchange {
            secret: hex("030a11181f262d343b424950575e656c737a81888f969da4abb2b9c0c7ced5dc")
                .try_into()
                .unwrap(),
            salt: 0x1122_3344_5566_7788,
            authenticate: true,
        };
        let mut answer = hex(concat!(
            "2c302a300506032b656e032100",
            "b709001cacee90feada1ae3d7f491db6e06dc0f02c37cf76319a6dfdcfa6bc0f",
            "5d96d191ee1b5d2aef3f0c503437b6ec0a354fd9919132d96dc4de6428449066"
        ));
        let keys = exchange.finish(&answer, "ST_fox", 778).unwrap();
        let stream = |key: &str, iv: &str| StreamKey {
            key: hex(key).try_into().unwrap(),
            iv: hex(iv).try_into().unwrap(),
        };
        assert_eq!(
            keys.to_client,
            stream(
                "619defc595a2f8548075bdcdf57d74db",
                "bb20af275784c371f71ca063949f7707"
            )
        );
        assert_eq!(
            keys.to_server,
            stream(
                "a1dec787c0d9fdb2cd402206bacdf0d5",
                "c4db661983491ee0376a9113c0189661"
            )
        );
        assert_eq!(keys.server_id, "LSQD26027HBA08VNN5SUP8NJA178LSDFLTVM9NAD");

        assert!(exchange.finish(&answer, "Someone", 778).is_none());
        assert!(exchange.finish(&answer, "ST_fox", 779).is_none());
        assert!(exchange.finish(&answer[..40], "ST_fox", 778).is_none());
        assert!(exchange.finish(&[], "ST_fox", 778).is_none());
        *answer.last_mut().unwrap() ^= 1;
        assert!(exchange.finish(&answer, "ST_fox", 778).is_none());
    }

    #[test]
    fn a_key_everyone_knows_is_refused() {
        let mut answer = vec![X509_LEN as u8];
        answer.extend_from_slice(&x509(&[0; 32]));
        answer.extend_from_slice(&[0; 32]);
        assert!(KeyExchange::new(true).finish(&answer, "a", 778).is_none());
    }

    #[test]
    fn request_layout() {
        let request = KeyExchange::new(false).request();
        assert_eq!(request.len(), 8 + 1 + 6 + 1 + 44 + 1);
        assert_eq!(&request[8..16], b"\x06server\x2c");
        assert_eq!(request.last(), Some(&0));
    }
}
