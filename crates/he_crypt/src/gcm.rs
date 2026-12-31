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
    /// its powers from the 16th down to the first, in the form of the fast paths; not set without them
    #[cfg(target_arch = "x86_64")]
    powers: [u128; 16],
}

/// How it is computed; all give the same.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Way {
    Portable,
    /// one block in a register
    #[cfg(target_arch = "x86_64")]
    Narrow,
    /// two, and all in one pass
    #[cfg(target_arch = "x86_64")]
    Wide,
}

impl Way {
    /// Those that this processor knows, the best one last.
    fn all() -> &'static [Way] {
        #[cfg(target_arch = "x86_64")]
        if Aes128::fast() {
            let wide = is_x86_feature_detected!("avx2") && is_x86_feature_detected!("vaes") && is_x86_feature_detected!("vpclmulqdq");
            return if wide { &[Way::Portable, Way::Narrow, Way::Wide] } else { &[Way::Portable, Way::Narrow] };
        }
        &[Way::Portable]
    }
    fn best() -> Way {
        *Way::all().last().expect("one at least")
    }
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
            powers: if Aes128::fast() { unsafe { ni::powers(h) } } else { [0; 16] },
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

    fn tag(&self, nonce: &[u8; 12], hash: [u8; 16]) -> [u8; 16] {
        let mask = self.aes.encrypt(&counter(nonce, 1));
        std::array::from_fn(|i| hash[i] ^ mask[i])
    }

    /// Encrypt in place; gives the tag.
    #[must_use]
    pub fn seal(&self, nonce: &[u8; 12], aad: &[u8], data: &mut [u8]) -> [u8; 16] {
        self.seal_by(nonce, aad, data, Way::best())
    }

    fn seal_by(&self, nonce: &[u8; 12], aad: &[u8], data: &mut [u8], way: Way) -> [u8; 16] {
        assert!(data.len() as u64 <= MOST, "too long for one nonce");
        let hash = match way {
            Way::Portable => {
                self.portable_xor(nonce, data);
                self.portable_ghash(aad, data, lengths(aad, data))
            }
            #[cfg(target_arch = "x86_64")]
            // SAFETY: the instructions are there
            _ => unsafe { ni::seal(&self.aes, &self.powers, nonce, aad, data, way == Way::Wide) },
        };
        self.tag(nonce, hash)
    }

    /// Check the tag, then decrypt in place. `false`: not sealed with this key, nonce and `aad`; `data` is as it was.
    #[must_use]
    pub fn open(&self, nonce: &[u8; 12], aad: &[u8], data: &mut [u8], tag: &[u8; 16]) -> bool {
        self.open_by(nonce, aad, data, tag, Way::best())
    }

    fn open_by(&self, nonce: &[u8; 12], aad: &[u8], data: &mut [u8], tag: &[u8; 16], way: Way) -> bool {
        if data.len() as u64 > MOST {
            return false;
        }
        match way {
            Way::Portable => {
                let good = same(&self.tag(nonce, self.portable_ghash(aad, data, lengths(aad, data))), tag);
                if good {
                    self.portable_xor(nonce, data);
                }
                good
            }
            #[cfg(target_arch = "x86_64")]
            // SAFETY: the instructions are there
            _ => unsafe { ni::open(&self.aes, &self.powers, nonce, aad, data, way == Way::Wide, |hash| same(&self.tag(nonce, hash), tag)) },
        }
    }
}

fn lengths(aad: &[u8], sealed: &[u8]) -> [u8; 16] {
    ((aad.len() as u128) << 67 | (sealed.len() as u128) << 3).to_be_bytes()
}

/// Eight blocks at a time, or sixteen in the wide way. GHASH is computed as POLYVAL (RFC 8452, appendix A), whose bits lie the way the multiplier wants them.
#[cfg(target_arch = "x86_64")]
mod ni {
    use super::{lengths, padded};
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
    pub fn powers(h: u128) -> [u128; 16] {
        // h times x
        let h = h << 1 ^ POLYNOMIAL & std::hint::black_box(0u128.wrapping_sub(h >> 127));
        let mut o = [h; 16];
        for i in (0..15).rev() {
            let (mut s, mut b) = (nothing(), [0; 16]);
            add_product(&mut s, vector(o[i + 1]), vector(h));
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
    fn absorb(powers: &[u128; 16], y: __m128i, blocks: &[[u8; 16]]) -> __m128i {
        let (mut s, mut y) = (nothing(), y);
        for (b, h) in blocks.iter().zip(&powers[16 - blocks.len()..]) {
            add_product(&mut s, _mm_xor_si128(turned(load(b)), y), vector(*h));
            y = _mm_setzero_si128();
        }
        reduce(s)
    }

    #[target_feature(enable = "pclmulqdq,ssse3")]
    fn hash(powers: &[u128; 16], mut y: __m128i, d: &[u8]) -> __m128i {
        let (blocks, rest) = d.as_chunks::<16>();
        for b in blocks.chunks(8) {
            y = absorb(powers, y, b);
        }
        for b in padded(rest) {
            y = absorb(powers, y, &[b]);
        }
        y
    }

    #[target_feature(enable = "pclmulqdq,ssse3")]
    fn finish(powers: &[u128; 16], y: __m128i, lengths: [u8; 16]) -> [u8; 16] {
        let mut o = [0; 16];
        store(&mut o, turned(absorb(powers, y, &[lengths])));
        o
    }

    /// Encrypts, and gives the hash of it.
    #[target_feature(enable = "aes,pclmulqdq,ssse3")]
    pub fn seal(k: &Aes128, powers: &[u128; 16], nonce: &[u8; 12], aad: &[u8], data: &mut [u8], wide: bool) -> [u8; 16] {
        let l = lengths(aad, data);
        let mut y = hash(powers, _mm_setzero_si128(), aad);
        let done = if wide {
            // SAFETY: the caller has seen that the instructions are there
            unsafe { both::<true>(k, powers, nonce, &mut y, data) }
        } else {
            0
        };
        let rest = &mut data[done..];
        xor(k, nonce, done / 16, rest);
        finish(powers, hash(powers, y, rest), l)
    }

    /// Decrypts if the hash is `good`, else leaves it as it was.
    #[target_feature(enable = "aes,pclmulqdq,ssse3")]
    pub fn open(k: &Aes128, powers: &[u128; 16], nonce: &[u8; 12], aad: &[u8], data: &mut [u8], wide: bool, good: impl FnOnce([u8; 16]) -> bool) -> bool {
        let l = lengths(aad, data);
        let mut y = hash(powers, _mm_setzero_si128(), aad);
        let done = if wide {
            // SAFETY: the caller has seen that the instructions are there
            unsafe { both::<false>(k, powers, nonce, &mut y, data) }
        } else {
            0
        };
        let (first, rest) = data.split_at_mut(done);
        let good = good(finish(powers, hash(powers, y, rest), l));
        if good {
            xor(k, nonce, done / 16, rest);
        } else {
            xor(k, nonce, 0, first);
        }
        good
    }

    #[inline]
    #[target_feature(enable = "avx2")]
    fn two(a: &[u8; 32]) -> __m256i {
        // SAFETY: 32 bytes are read
        unsafe { _mm256_loadu_si256(a.as_ptr().cast()) }
    }

    /// Sixteen blocks.
    #[inline]
    #[target_feature(enable = "pclmulqdq,avx2,vpclmulqdq")]
    fn absorb_wide(h: &[__m256i; 8], y: __m128i, d: &[u8; 256]) -> __m128i {
        let turn = _mm256_broadcastsi128_si256(_mm_setr_epi8(15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0));
        let zero = _mm256_setzero_si256();
        let (mut low, mut middle, mut high) = (zero, zero, zero);
        let mut before = _mm256_inserti128_si256::<0>(zero, y);
        for (d, h) in d.as_chunks::<32>().0.iter().zip(h) {
            let q = _mm256_xor_si256(_mm256_shuffle_epi8(two(d), turn), before);
            before = zero;
            low = _mm256_xor_si256(low, _mm256_clmulepi64_epi128::<0x00>(q, *h));
            high = _mm256_xor_si256(high, _mm256_clmulepi64_epi128::<0x11>(q, *h));
            let cross = _mm256_xor_si256(_mm256_clmulepi64_epi128::<0x01>(q, *h), _mm256_clmulepi64_epi128::<0x10>(q, *h));
            middle = _mm256_xor_si256(middle, cross);
        }
        let one = |x: __m256i| _mm_xor_si128(_mm256_castsi256_si128(x), _mm256_extracti128_si256::<1>(x));
        reduce(Sum { low: one(low), middle: one(middle), high: one(high) })
    }

    /// En- or decrypts as many times 256 bytes as there are and hashes what is sealed, in one pass; gives how many bytes that were.
    #[target_feature(enable = "aes,pclmulqdq,ssse3,avx2,vaes,vpclmulqdq")]
    fn both<const SEAL: bool>(k: &Aes128, powers: &[u128; 16], nonce: &[u8; 12], y: &mut __m128i, data: &mut [u8]) -> usize {
        let (parts, _) = data.as_chunks_mut::<256>();
        let keys = k.0.each_ref().map(|r| _mm256_broadcastsi128_si256(load(r)));
        let h: [__m256i; 8] = std::array::from_fn(|i| {
            // SAFETY: two of the sixteen powers are read
            unsafe { _mm256_loadu_si256(powers.as_ptr().add(2 * i).cast()) }
        });
        // (the counter is kept as a number, and turned when it is used)
        let last = _mm256_broadcastsi128_si256(_mm_setr_epi8(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 15, 14, 13, 12));
        let word = |i: usize| i32::from_le_bytes([nonce[i], nonce[i + 1], nonce[i + 2], nonce[i + 3]]);
        let (a, b, c) = (word(0), word(4), word(8));
        let mut n = _mm256_setr_epi32(a, b, c, 2, a, b, c, 3);
        let step = _mm256_setr_epi32(0, 0, 0, 2, 0, 0, 0, 2);
        for i in 0..parts.len() {
            // (what is sealed here is hashed beside the next: the processor would have to wait for it)
            if !SEAL {
                *y = absorb_wide(&h, *y, &parts[i]);
            } else if i > 0 {
                *y = absorb_wide(&h, *y, &parts[i - 1]);
            }
            let mut x = [_mm256_setzero_si256(); 8];
            for x in &mut x {
                *x = _mm256_xor_si256(_mm256_shuffle_epi8(n, last), keys[0]);
                n = _mm256_add_epi32(n, step);
            }
            for r in &keys[1..10] {
                for x in &mut x {
                    *x = _mm256_aesenc_epi128(*x, *r);
                }
            }
            for (d, x) in parts[i].as_chunks_mut::<32>().0.iter_mut().zip(x) {
                let to = _mm256_xor_si256(two(d), _mm256_aesenclast_epi128(x, keys[10]));
                // SAFETY: 32 bytes are written
                unsafe { _mm256_storeu_si256(d.as_mut_ptr().cast(), to) };
            }
        }
        if let Some(d) = parts.last().filter(|_| SEAL) {
            *y = absorb_wide(&h, *y, d);
        }
        256 * parts.len()
    }

    #[target_feature(enable = "aes,ssse3")]
    fn xor(k: &Aes128, nonce: &[u8; 12], before: usize, data: &mut [u8]) {
        let word = |i: usize| i32::from_le_bytes([nonce[i], nonce[i + 1], nonce[i + 2], nonce[i + 3]]);
        let (a, b, c) = (word(0), word(4), word(8));
        let mut n = 2 + before as u32;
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
