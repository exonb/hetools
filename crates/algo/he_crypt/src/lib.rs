//! The few primitives of an encrypted connection, without dependencies: [`Secret`] / [`x25519`] (RFC 7748), [`ChaChaPoly`]
//! (RFC 8439), [`random`] bytes of the operating system, [`same`] in constant time. SHA-256 and HMAC are in `he_hash`.
//!
//! No branch and no memory address depends on a secret. Rust promises nothing about the time compiled code takes: masks go
//! through `black_box`, which is an effort and not a guarantee. Keys are not wiped from memory after use.
mod aead;
mod aes;
mod chacha;
mod gcm;
mod hkdf;
mod mask;
mod p256;
mod p384;
mod poly;
mod rand;
mod salsa;
#[cfg(test)]
mod testing;
mod x25519;

pub use aead::ChaChaPoly;
pub use aes::Aes128;
pub use gcm::AesGcm;
pub use hkdf::{hkdf_expand, hkdf_extract};
pub use mask::chacha20_mask;
pub use p256::{p256_verify, SigningKey};
pub use p384::p384_verify;
pub use rand::{fill, random};
pub use salsa::XSalsaPoly;
pub use x25519::{x25519, Secret};

/// Whether two byte strings are equal, in a time that depends only on their lengths.
#[must_use]
pub fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && std::hint::black_box(a.iter().zip(b).fold(0, |d, (x, y)| d | (x ^ y))) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_sees_every_bit() {
        for n in 0..70 {
            let a: Vec<u8> = (0..n).map(|i| (i as u8).wrapping_mul(7)).collect();
            assert!(same(&a, &a.clone()));
            assert!(!same(&a, &[&a[..], &[0]].concat()));
            for bit in 0..8 * n {
                let mut b = a.clone();
                b[bit / 8] ^= 1 << (bit % 8);
                assert!(!same(&a, &b));
            }
        }
    }

    /// Every byte is written, also beyond what one call of the system may give.
    #[test]
    fn random_fills() {
        for n in [0, 1, 31, 32, 255, 256, 257, 512, 513, 5000] {
            let mut seen = vec![0; n];
            for _ in 0..40 {
                let mut b = vec![0; n];
                fill(&mut b);
                seen.iter_mut().zip(b).for_each(|(s, b)| *s |= b);
            }
            assert!(seen.iter().all(|s| *s == 255), "{n} bytes");
        }
        assert_ne!(random::<32>(), random::<32>());
    }
}
