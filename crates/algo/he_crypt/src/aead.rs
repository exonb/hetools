//! ChaCha20-Poly1305 with a nonce of 12 bytes and a tag of 16.
use crate::{chacha, poly::Poly, same};

#[cfg(test)]
mod tests;

/// The block counter has 32 bits and block 0 is taken.
const MOST: u64 = 64 * (u32::MAX as u64);

/// A key. Never seal twice with the same nonce.
#[derive(Clone)]
pub struct ChaChaPoly([u32; 8]);

impl ChaChaPoly {
    pub fn new(key: &[u8; 32]) -> ChaChaPoly {
        ChaChaPoly(std::array::from_fn(|i| u32::from_le_bytes([key[4 * i], key[4 * i + 1], key[4 * i + 2], key[4 * i + 3]])))
    }

    fn tag(&self, nonce: &[u8; 12], aad: &[u8], sealed: &[u8]) -> [u8; 16] {
        let first = chacha::block(&chacha::state(&self.0, 0, nonce));
        let mut p = Poly::new(first.first_chunk().expect("32 of 64 bytes"));
        p.padded(aad);
        p.padded(sealed);
        p.block((sealed.len() as u128) << 64 | aad.len() as u128, 1);
        p.finish()
    }

    /// Encrypt in place; gives the tag.
    #[must_use]
    pub fn seal(&self, nonce: &[u8; 12], aad: &[u8], data: &mut [u8]) -> [u8; 16] {
        assert!(data.len() as u64 <= MOST, "too long for one nonce");
        chacha::xor(chacha::state(&self.0, 1, nonce), data);
        self.tag(nonce, aad, data)
    }

    /// Check the tag, then decrypt in place. `false`: not sealed with this key, nonce and `aad`; `data` is as it was.
    #[must_use]
    pub fn open(&self, nonce: &[u8; 12], aad: &[u8], data: &mut [u8], tag: &[u8; 16]) -> bool {
        let good = data.len() as u64 <= MOST && same(&self.tag(nonce, aad, data), tag);
        if good {
            chacha::xor(chacha::state(&self.0, 1, nonce), data);
        }
        good
    }
}
