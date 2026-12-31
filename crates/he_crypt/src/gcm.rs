//! AES-128-GCM (SP 800-38D) with a nonce of 12 bytes and a tag of 16.
use crate::aes::Aes128;
use crate::same;

/// The block counter has 32 bits, and its first two values are taken.
const MOST: u64 = 16 * (u32::MAX as u64 - 1);

/// A key. Never seal twice with the same nonce.
#[derive(Clone)]
pub struct AesGcm {
    aes: Aes128,
    /// the key of GHASH
    h: u128,
    /// its first eight powers, in the form of the fast path; not set without it
    #[cfg(target_arch = "x86_64")]
    powers: [u128; 8],
}

/// The product in GF(2^128); the first bit of a block is the highest of the number and belongs to x^0.
fn times(a: u128, mut b: u128) -> u128 {
    let mut o = 0;
    for i in (0..128).rev() {
        o ^= b & std::hint::black_box(0u128.wrapping_sub(a >> i & 1));
        b = b >> 1 ^ (0xe1 << 120) & std::hint::black_box(0u128.wrapping_sub(b & 1));
    }
    o
}

fn padded(d: &[u8]) -> impl Iterator<Item = [u8; 16]> + '_ {
    d.chunks(16).map(|c| {
        let mut b = [0; 16];
        b[..c.len()].copy_from_slice(c);
        b
    })
}

fn counter(nonce: &[u8; 12], n: u32) -> [u8; 16] {
    let mut b = [0; 16];
    b[..12].copy_from_slice(nonce);
    b[12..].copy_from_slice(&n.to_be_bytes());
    b
}

impl AesGcm {
    pub fn new(key: &[u8; 16]) -> AesGcm {
        let aes = Aes128::new(key);
        let h = u128::from_be_bytes(aes.encrypt(&[0; 16]));
        AesGcm {
            aes,
            h,
            #[cfg(target_arch = "x86_64")]
            // SAFETY: the instructions are there
            powers: if Aes128::fast() { unsafe { ni::powers(h) } } else { [0; 8] },
        }
    }

    fn portable_ghash(&self, aad: &[u8], sealed: &[u8], lengths: [u8; 16]) -> [u8; 16] {
        let blocks = padded(aad).chain(padded(sealed)).chain([lengths]);
        blocks.fold(0, |y, b| times(y ^ u128::from_be_bytes(b), self.h)).to_be_bytes()
    }

    fn portable_xor(&self, nonce: &[u8; 12], data: &mut [u8]) {
        for (n, d) in (2..).zip(data.chunks_mut(16)) {
            for (d, k) in d.iter_mut().zip(self.aes.portable(&counter(nonce, n))) {
                *d ^= k;
            }
        }
    }

    fn tag(&self, nonce: &[u8; 12], aad: &[u8], sealed: &[u8], fast: bool) -> [u8; 16] {
        let lengths = ((aad.len() as u128) << 67 | (sealed.len() as u128) << 3).to_be_bytes();
        let hash = match fast {
            #[cfg(target_arch = "x86_64")]
            // SAFETY: the instructions are there
            true => unsafe { ni::ghash(&self.powers, aad, sealed, &lengths) },
            _ => self.portable_ghash(aad, sealed, lengths),
        };
        let mask = self.aes.encrypt(&counter(nonce, 1));
        std::array::from_fn(|i| hash[i] ^ mask[i])
    }

    fn xor(&self, nonce: &[u8; 12], data: &mut [u8], fast: bool) {
        match fast {
            #[cfg(target_arch = "x86_64")]
            // SAFETY: the instructions are there
            true => unsafe { ni::xor(&self.aes, nonce, data) },
            _ => self.portable_xor(nonce, data),
        }
    }

    /// Encrypt in place; gives the tag.
    #[must_use]
    pub fn seal(&self, nonce: &[u8; 12], aad: &[u8], data: &mut [u8]) -> [u8; 16] {
        self.seal_by(nonce, aad, data, Aes128::fast())
    }

    fn seal_by(&self, nonce: &[u8; 12], aad: &[u8], data: &mut [u8], fast: bool) -> [u8; 16] {
        assert!(data.len() as u64 <= MOST, "too long for one nonce");
        self.xor(nonce, data, fast);
        self.tag(nonce, aad, data, fast)
    }

    /// Check the tag, then decrypt in place. `false`: not sealed with this key, nonce and `aad`; `data` is as it was.
    #[must_use]
    pub fn open(&self, nonce: &[u8; 12], aad: &[u8], data: &mut [u8], tag: &[u8; 16]) -> bool {
        self.open_by(nonce, aad, data, tag, Aes128::fast())
    }

    fn open_by(&self, nonce: &[u8; 12], aad: &[u8], data: &mut [u8], tag: &[u8; 16], fast: bool) -> bool {
        let good = data.len() as u64 <= MOST && same(&self.tag(nonce, aad, data, fast), tag);
        if good {
            self.xor(nonce, data, fast);
        }
        good
    }
}

/// Eight blocks at a time. GHASH is computed as POLYVAL (RFC 8452, appendix A), whose bits lie the way the multiplier wants them.
#[cfg(target_arch = "x86_64")]
mod ni {
    use super::padded;
    use crate::aes::{ni::*, Aes128};
    use std::arch::x86_64::*;

    const POLYNOMIAL: u128 = 0xc2000000_00000000_00000000_00000001;

    #[inline]
    #[target_feature(enable = "sse2")]
    fn vector(x: u128) -> __m128i {
        load(&x.to_le_bytes())
    }

    /// Products added up: 256 bits, not yet reduced.
    #[derive(Clone, Copy)]
    struct Sum {
        low: __m128i,
        middle: __m128i,
        high: __m128i,
    }

    #[inline]
    #[target_feature(enable = "pclmulqdq")]
    fn add_product(s: &mut Sum, a: __m128i, b: __m128i) {
        s.low = _mm_xor_si128(s.low, _mm_clmulepi64_si128::<0x00>(a, b));
        s.high = _mm_xor_si128(s.high, _mm_clmulepi64_si128::<0x11>(a, b));
        let cross = _mm_xor_si128(_mm_clmulepi64_si128::<0x01>(a, b), _mm_clmulepi64_si128::<0x10>(a, b));
        s.middle = _mm_xor_si128(s.middle, cross);
    }

    /// Divided by x^128, modulo the polynomial.
    #[inline]
    #[target_feature(enable = "pclmulqdq")]
    fn reduce(s: Sum) -> __m128i {
        let p = vector(POLYNOMIAL);
        let mut low = _mm_xor_si128(s.low, _mm_slli_si128::<8>(s.middle));
        let high = _mm_xor_si128(s.high, _mm_srli_si128::<8>(s.middle));
        for _ in 0..2 {
            low = _mm_xor_si128(_mm_clmulepi64_si128::<0x10>(low, p), _mm_shuffle_epi32::<78>(low));
        }
        _mm_xor_si128(high, low)
    }

    #[inline]
    #[target_feature(enable = "sse2")]
    fn nothing() -> Sum {
        let zero = _mm_setzero_si128();
        Sum { low: zero, middle: zero, high: zero }
    }

    #[target_feature(enable = "pclmulqdq")]
    pub fn powers(h: u128) -> [u128; 8] {
        // h times x
        let h = h << 1 ^ POLYNOMIAL & std::hint::black_box(0u128.wrapping_sub(h >> 127));
        let mut o = [h; 8];
        for i in 1..8 {
            let (mut s, mut b) = (nothing(), [0; 16]);
            add_product(&mut s, vector(o[i - 1]), vector(h));
            store(&mut b, reduce(s));
            o[i] = u128::from_le_bytes(b);
        }
        o
    }

    #[inline]
    #[target_feature(enable = "ssse3")]
    fn turned(x: __m128i) -> __m128i {
        _mm_shuffle_epi8(x, _mm_setr_epi8(15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0))
    }

    /// Up to eight blocks.
    #[inline]
    #[target_feature(enable = "pclmulqdq,ssse3")]
    fn absorb(powers: &[u128; 8], y: __m128i, blocks: &[[u8; 16]]) -> __m128i {
        let (mut s, mut y) = (nothing(), y);
        for (b, h) in blocks.iter().zip(powers[..blocks.len()].iter().rev()) {
            add_product(&mut s, _mm_xor_si128(turned(load(b)), y), vector(*h));
            y = _mm_setzero_si128();
        }
        reduce(s)
    }

    #[target_feature(enable = "pclmulqdq,ssse3")]
    pub fn ghash(powers: &[u128; 8], aad: &[u8], sealed: &[u8], lengths: &[u8; 16]) -> [u8; 16] {
        let mut y = _mm_setzero_si128();
        for d in [aad, sealed] {
            let (blocks, rest) = d.as_chunks::<16>();
            for b in blocks.chunks(8) {
                y = absorb(powers, y, b);
            }
            for b in padded(rest) {
                y = absorb(powers, y, &[b]);
            }
        }
        let mut o = [0; 16];
        store(&mut o, turned(absorb(powers, y, std::slice::from_ref(lengths))));
        o
    }

    #[target_feature(enable = "aes,ssse3")]
    pub fn xor(k: &Aes128, nonce: &[u8; 12], data: &mut [u8]) {
        let word = |i: usize| i32::from_le_bytes([nonce[i], nonce[i + 1], nonce[i + 2], nonce[i + 3]]);
        let (a, b, c) = (word(0), word(4), word(8));
        let mut n = 2u32;
        for d in data.chunks_mut(128) {
            let mut x = [_mm_setzero_si128(); 8];
            for x in &mut x {
                *x = _mm_setr_epi32(a, b, c, n.to_be() as i32);
                n = n.wrapping_add(1);
            }
            blocks(k, &mut x);
            let (whole, rest) = d.as_chunks_mut::<16>();
            for (d, x) in whole.iter_mut().zip(x) {
                store(d, _mm_xor_si128(load(d), x));
            }
            if !rest.is_empty() {
                let mut last = [0; 16];
                store(&mut last, x[whole.len()]);
                rest.iter_mut().zip(last).for_each(|(d, k)| *d ^= k);
            }
        }
    }
}

#[cfg(test)]
mod tests;
