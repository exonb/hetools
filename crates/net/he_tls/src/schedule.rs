//! The secrets and keys of RFC 8446, section 7. Both suites use SHA-256.
use crate::types::Suite;
use crate::wire::frame;
use he_crypt::{hkdf_expand, hkdf_extract, Aes128, AesGcm, ChaChaPoly};
use he_hash::{hmac_sha256, sha256};

pub type Secret = [u8; 32];

/// HKDF-Expand-Label; `label` is without the "tls13 " before it.
pub fn expand_label(secret: &[u8; 32], label: &str, context: &[u8], out: &mut [u8]) {
    let mut info = Vec::with_capacity(64);
    info.extend(u16::try_from(out.len()).expect("a short key").to_be_bytes());
    frame::<1>(&mut info, |o| o.extend([b"tls13 ", label.as_bytes()].concat()));
    frame::<1>(&mut info, |o| o.extend(context));
    hkdf_expand(secret, &info, out);
}

/// 32 bytes of it: Derive-Secret, with the hash of the messages.
pub fn derive(secret: &Secret, label: &str, context: &[u8]) -> Secret {
    let mut o = [0; 32];
    expand_label(secret, label, context, &mut o);
    o
}

/// The secrets of the handshake (client, server), and the master secret.
pub fn handshake_secrets(shared: &Secret, hash: &Secret) -> ([Secret; 2], Secret) {
    let next = |s: &Secret| derive(s, "derived", &sha256(&[]));
    let handshake = hkdf_extract(&next(&hkdf_extract(&[0; 32], &[0; 32])), shared);
    let master = hkdf_extract(&next(&handshake), &[0; 32]);
    (["c hs traffic", "s hs traffic"].map(|l| derive(&handshake, l, hash)), master)
}

/// The first secrets of the data: client, server.
pub fn app_secrets(master: &Secret, hash: &Secret) -> [Secret; 2] {
    ["c ap traffic", "s ap traffic"].map(|l| derive(master, l, hash))
}

/// What a Finished message holds.
pub fn finished(secret: &Secret, hash: &Secret) -> Secret {
    hmac_sha256(&derive(secret, "finished", &[]), hash)
}

impl Suite {
    pub(crate) const ALL: [Suite; 2] = [Suite::Aes128Gcm, Suite::ChaCha20Poly1305];

    pub fn code(self) -> u16 {
        match self {
            Suite::Aes128Gcm => 0x1301,
            Suite::ChaCha20Poly1305 => 0x1303,
        }
    }

    pub(crate) fn of(code: u16) -> Option<Suite> {
        Suite::ALL.into_iter().find(|s| s.code() == code)
    }

    /// This side's order: AES first only where the processor does it.
    pub(crate) fn preferred() -> [Suite; 2] {
        let [aes, chacha] = Suite::ALL;
        if Aes128::fast() { [aes, chacha] } else { [chacha, aes] }
    }

    pub fn key_len(self) -> usize {
        match self {
            Suite::Aes128Gcm => 16,
            Suite::ChaCha20Poly1305 => 32,
        }
    }
}

/// The cipher of a suite with a key.
#[derive(Clone)]
#[allow(clippy::large_enum_variant)]
pub enum Aead {
    Aes128Gcm(AesGcm),
    ChaCha20Poly1305(ChaChaPoly),
}

impl Aead {
    /// With the key that `label` gives: "key" for TLS, "quic key" for QUIC.
    pub fn new(suite: Suite, secret: &[u8; 32], label: &str) -> Aead {
        let mut key = [0; 32];
        expand_label(secret, label, &[], &mut key[..suite.key_len()]);
        match suite {
            Suite::Aes128Gcm => Aead::Aes128Gcm(AesGcm::new(key.first_chunk().expect("16 of 32 bytes"))),
            Suite::ChaCha20Poly1305 => Aead::ChaCha20Poly1305(ChaChaPoly::new(&key)),
        }
    }

    /// Encrypt in place; gives the tag.
    #[must_use]
    pub fn seal(&self, nonce: &[u8; 12], aad: &[u8], data: &mut [u8]) -> [u8; 16] {
        match self {
            Aead::Aes128Gcm(k) => k.seal(nonce, aad, data),
            Aead::ChaCha20Poly1305(k) => k.seal(nonce, aad, data),
        }
    }

    /// Check the tag, then decrypt in place; `false` leaves the data as it was.
    #[must_use]
    pub fn open(&self, nonce: &[u8; 12], aad: &[u8], data: &mut [u8], tag: &[u8; 16]) -> bool {
        match self {
            Aead::Aes128Gcm(k) => k.open(nonce, aad, data, tag),
            Aead::ChaCha20Poly1305(k) => k.open(nonce, aad, data, tag),
        }
    }
}

/// The key of one direction with the number of its next record.
pub struct RecordKey {
    pub suite: Suite,
    secret: Secret,
    aead: Aead,
    iv: [u8; 12],
    pub count: u64,
}

impl RecordKey {
    pub fn new(suite: Suite, secret: Secret) -> RecordKey {
        let mut iv = [0; 12];
        expand_label(&secret, "iv", &[], &mut iv);
        RecordKey { suite, secret, aead: Aead::new(suite, &secret, "key"), iv, count: 0 }
    }

    /// The one after a KeyUpdate.
    pub fn next(&self) -> RecordKey {
        RecordKey::new(self.suite, derive(&self.secret, "traffic upd", &[]))
    }

    fn nonce(&self) -> [u8; 12] {
        let n = (self.count as u128).to_be_bytes();
        std::array::from_fn(|i| self.iv[i] ^ n[4 + i])
    }

    pub fn seal(&mut self, aad: &[u8], data: &mut [u8]) -> [u8; 16] {
        let tag = self.aead.seal(&self.nonce(), aad, data);
        self.count = self.count.checked_add(1).expect("fewer than 2^64 records");
        tag
    }

    /// A refused record is not counted.
    pub fn open(&mut self, aad: &[u8], data: &mut [u8], tag: &[u8; 16]) -> bool {
        let good = self.aead.open(&self.nonce(), aad, data, tag);
        self.count += good as u64;
        good
    }
}
