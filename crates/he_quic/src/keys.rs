//! The protection of packets (RFC 9001, 5 and 6).
use he_crypt::{chacha20_mask, hkdf_extract, Aes128, AesGcm};
use he_tls::{expand_label, Aead, Suite};

const SALT: [u8; 20] = [0x38, 0x76, 0x2c, 0xf7, 0xf5, 0x59, 0x34, 0xb3, 0x4d, 0x17, 0x9a, 0xe6, 0xa4, 0xc8, 0x0c, 0xad, 0xcc, 0xbb, 0x7f, 0x0a];
const RETRY_KEY: [u8; 16] = [0xbe, 0x0c, 0x69, 0x0b, 0x9f, 0x66, 0x57, 0x5a, 0x1d, 0x76, 0x6b, 0x54, 0xe3, 0x68, 0xc8, 0x4e];
const RETRY_NONCE: [u8; 12] = [0x46, 0x15, 0x99, 0xd3, 0x5d, 0x63, 0x2b, 0xf2, 0x23, 0x98, 0x25, 0xbb];
pub const TAG: usize = 16;

#[derive(Clone)]
enum Mask {
    Aes(Aes128),
    ChaCha([u8; 32]),
}

/// The keys of one direction at one level.
#[derive(Clone)]
pub struct Keys {
    pub suite: Suite,
    secret: [u8; 32],
    aead: Aead,
    iv: [u8; 12],
    mask: Mask,
}

impl Keys {
    pub fn new(suite: Suite, secret: [u8; 32]) -> Keys {
        let mut hp = [0; 32];
        expand_label(&secret, "quic hp", &[], &mut hp[..suite.key_len()]);
        let mask = match suite {
            Suite::Aes128Gcm => Mask::Aes(Aes128::new(hp.first_chunk().expect("16 of 32 bytes"))),
            Suite::ChaCha20Poly1305 => Mask::ChaCha(hp),
        };
        Keys::with(suite, secret, mask)
    }

    fn with(suite: Suite, secret: [u8; 32], mask: Mask) -> Keys {
        let mut iv = [0; 12];
        expand_label(&secret, "quic iv", &[], &mut iv);
        Keys { suite, secret, aead: Aead::new(suite, &secret, "quic key"), iv, mask }
    }

    /// Those of the first packets: client, server.
    pub fn initial(dcid: &[u8]) -> [Keys; 2] {
        let first = hkdf_extract(&SALT, dcid);
        ["client in", "server in"].map(|l| {
            let mut secret = [0; 32];
            expand_label(&first, l, &[], &mut secret);
            Keys::new(Suite::Aes128Gcm, secret)
        })
    }

    /// Those after a key update; the mask of the headers stays.
    pub fn next(&self) -> Keys {
        let mut secret = [0; 32];
        expand_label(&self.secret, "quic ku", &[], &mut secret);
        Keys::with(self.suite, secret, self.mask.clone())
    }

    pub fn mask(&self, sample: &[u8; 16]) -> [u8; 5] {
        match &self.mask {
            Mask::Aes(k) => *k.encrypt(sample).first_chunk().expect("5 of 16 bytes"),
            Mask::ChaCha(k) => chacha20_mask(k, sample),
        }
    }

    fn nonce(&self, pn: u64) -> [u8; 12] {
        let n = (pn as u128).to_be_bytes();
        std::array::from_fn(|i| self.iv[i] ^ n[4 + i])
    }

    pub fn seal(&self, pn: u64, head: &[u8], body: &mut [u8]) -> [u8; TAG] {
        self.aead.seal(&self.nonce(pn), head, body)
    }

    /// `body` with the tag at its end; false leaves it as it was.
    #[must_use]
    pub fn open(&self, pn: u64, head: &[u8], body: &mut [u8]) -> bool {
        let Some((data, tag)) = body.split_last_chunk_mut::<TAG>() else { return false };
        self.aead.open(&self.nonce(pn), head, data, tag)
    }
}

/// The tag of a Retry packet that answers a first packet to `original`.
pub fn retry_tag(original: &[u8], packet: &[u8]) -> [u8; TAG] {
    let all = [&[original.len() as u8][..], original, packet].concat();
    AesGcm::new(&RETRY_KEY).seal(&RETRY_NONCE, &all, &mut [])
}
