//! The checksums of gzip (CRC-32) and zlib (Adler-32), each continued from an earlier value. The way is chosen at run time; all give
//! the same.

/// the CRC-32 polynomial, lowest power in the highest bit
const POLY: u32 = 0xedb8_8320;

/// `T[k][b]`: the remainder of the byte `b` followed by `k` zero bytes
static T: [[u32; 256]; 8] = {
    let mut t = [[0u32; 256]; 8];
    let mut i = 0;
    while i < 256 {
        let mut r = i as u32;
        let mut k = 0;
        while k < 8 {
            r = (r >> 1) ^ (POLY & 0u32.wrapping_sub(r & 1));
            k += 1;
        }
        t[0][i] = r;
        i += 1;
    }
    let mut i = 0;
    while i < 256 * 7 {
        let r = t[i / 256][i % 256];
        t[i / 256 + 1][i % 256] = (r >> 8) ^ t[0][(r & 255) as usize];
        i += 1;
    }
    t
};

/// The CRC-32 of what `crc` is of, followed by `b` (0: nothing yet).
pub(crate) fn crc32(crc: u32, b: &[u8]) -> u32 {
    #[cfg(target_arch = "x86_64")]
    if b.len() >= 128 && is_x86_feature_detected!("pclmulqdq") {
        if b.len() >= 512 && is_x86_feature_detected!("avx2") && is_x86_feature_detected!("vpclmulqdq") {
            // SAFETY: the features were just seen
            return unsafe { x86::crc_wide(crc, b) };
        }
        // SAFETY: as above
        return unsafe { x86::crc(crc, b) };
    }
    !table(!crc, b)
}

/// The register `r` (the inverted CRC) moved over `b`, eight bytes at a time.
fn table(mut r: u32, b: &[u8]) -> u32 {
    let (words, rest) = b.as_chunks::<8>();
    for w in words {
        let x = u64::from_le_bytes(*w) ^ r as u64;
        r = 0;
        for (k, t) in T.iter().rev().enumerate() {
            r ^= t[(x >> (8 * k)) as usize & 255];
        }
    }
    rest.iter().fold(r, |r, &x| (r >> 8) ^ T[0][((r ^ x as u32) & 255) as usize])
}

/// The Adler-32 of what `sum` is of, followed by `b` (1: nothing yet).
pub(crate) fn adler32(sum: u32, b: &[u8]) -> u32 {
    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("avx2") {
        #[target_feature(enable = "avx2")]
        fn wide(sum: u32, b: &[u8]) -> u32 {
            adler(sum, b)
        }
        // SAFETY: the feature was just seen
        return unsafe { wide(sum, b) };
    }
    adler(sum, b)
}

/// 32 bytes at a time, in a form that compilers turn into vector instructions.
#[inline(always)]
fn adler(sum: u32, b: &[u8]) -> u32 {
    let (mut a, mut s) = (sum & 0xffff, sum >> 16);
    // the most bytes before a 32-bit sum could overflow, in whole rows
    for c in b.chunks(5536) {
        let (rows, rest) = c.as_chunks::<32>();
        for r in rows {
            let (mut one, mut weighted) = (0i32, 0i32);
            for (i, &x) in r.iter().enumerate() {
                one += x as i32;
                weighted += (32 - i as i16) as i32 * (x as i16) as i32;
            }
            s += 32 * a + weighted as u32;
            a += one as u32;
        }
        for &x in rest {
            a += x as u32;
            s += a;
        }
        a %= 65521;
        s %= 65521;
    }
    (s << 16) | a
}

#[cfg(target_arch = "x86_64")]
mod x86 {
    use super::{table, POLY};
    use std::arch::x86_64::*;

    /// What a register of 128 bits is multiplied by to stand `bits` further on: x^(bits + 32) for its low half, x^(bits - 32) for
    /// its high half, modulo the polynomial.
    const fn fold(bits: u32) -> [i64; 2] {
        const fn power(n: u32) -> i64 {
            let mut r = 1u32 << 31;
            let mut i = 0;
            while i < n {
                r = (r >> 1) ^ (POLY & 0u32.wrapping_sub(r & 1));
                i += 1;
            }
            (r as i64) << 1
        }
        [power(bits + 32), power(bits - 32)]
    }
    const BY_16: [i64; 2] = fold(128);
    const BY_32: [i64; 2] = fold(256);
    const BY_64: [i64; 2] = fold(512);
    const BY_128: [i64; 2] = fold(1024);

    #[inline]
    #[target_feature(enable = "sse2")]
    fn load(b: &[u8; 16]) -> __m128i {
        // SAFETY: 16 bytes are read
        unsafe { _mm_loadu_si128(b.as_ptr().cast()) }
    }
    #[inline]
    #[target_feature(enable = "avx2")]
    fn load_wide(b: &[u8; 32]) -> __m256i {
        // SAFETY: 32 bytes are read
        unsafe { _mm256_loadu_si256(b.as_ptr().cast()) }
    }

    #[inline]
    #[target_feature(enable = "pclmulqdq,sse2")]
    fn on(x: __m128i, k: __m128i, next: __m128i) -> __m128i {
        _mm_xor_si128(next, _mm_xor_si128(_mm_clmulepi64_si128::<0x00>(x, k), _mm_clmulepi64_si128::<0x11>(x, k)))
    }
    #[inline]
    #[target_feature(enable = "avx2,vpclmulqdq")]
    fn on_wide(x: __m256i, k: __m256i, next: __m256i) -> __m256i {
        _mm256_xor_si256(next, _mm256_xor_si256(_mm256_clmulepi64_epi128::<0x00>(x, k), _mm256_clmulepi64_epi128::<0x11>(x, k)))
    }
    #[inline]
    #[target_feature(enable = "sse2")]
    fn by(k: [i64; 2]) -> __m128i {
        _mm_set_epi64x(k[1], k[0])
    }

    /// The end of both ways: `x` stands for all before `b`.
    #[target_feature(enable = "pclmulqdq,sse2")]
    fn finish(mut x: __m128i, b: &[u8]) -> u32 {
        let (rows, rest) = b.as_chunks::<16>();
        for r in rows {
            x = on(x, by(BY_16), load(r));
        }
        let mut last = [0u8; 16];
        // SAFETY: 16 bytes are written
        unsafe { _mm_storeu_si128(last.as_mut_ptr().cast(), x) };
        !table(table(0, &last), rest)
    }

    /// `b`: 64 bytes at least
    #[target_feature(enable = "pclmulqdq,sse2")]
    pub(super) fn crc(crc: u32, b: &[u8]) -> u32 {
        let (rows, rest) = b.as_chunks::<64>();
        let four = |r: &[u8; 64]| -> [__m128i; 4] {
            let q = r.as_chunks::<16>().0;
            [load(&q[0]), load(&q[1]), load(&q[2]), load(&q[3])]
        };
        let mut x = four(&rows[0]);
        x[0] = _mm_xor_si128(x[0], _mm_cvtsi32_si128(!crc as i32));
        let k = by(BY_64);
        for r in &rows[1..] {
            let n = four(r);
            for i in 0..4 {
                x[i] = on(x[i], k, n[i]);
            }
        }
        let k = by(BY_16);
        finish(on(on(on(x[0], k, x[1]), k, x[2]), k, x[3]), rest)
    }

    /// `b`: 128 bytes at least
    #[target_feature(enable = "pclmulqdq,avx2,vpclmulqdq")]
    pub(super) fn crc_wide(crc: u32, b: &[u8]) -> u32 {
        let (rows, rest) = b.as_chunks::<128>();
        let four = |r: &[u8; 128]| -> [__m256i; 4] {
            let q = r.as_chunks::<32>().0;
            [load_wide(&q[0]), load_wide(&q[1]), load_wide(&q[2]), load_wide(&q[3])]
        };
        let mut x = four(&rows[0]);
        x[0] = _mm256_xor_si256(x[0], _mm256_zextsi128_si256(_mm_cvtsi32_si128(!crc as i32)));
        let k = _mm256_broadcastsi128_si256(by(BY_128));
        for r in &rows[1..] {
            let n = four(r);
            for i in 0..4 {
                x[i] = on_wide(x[i], k, n[i]);
            }
        }
        let k = _mm256_broadcastsi128_si256(by(BY_32));
        let y = on_wide(on_wide(on_wide(x[0], k, x[1]), k, x[2]), k, x[3]);
        finish(on(_mm256_castsi256_si128(y), by(BY_16), _mm256_extracti128_si256::<1>(y)), rest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_way_gives_the_same() {
        assert_eq!(!table(!0, b"123456789"), 0xcbf4_3926);
        assert_eq!(adler32(1, b"Wikipedia"), 0x11e6_0398);
        // (all bytes 255: the largest sums)
        let mut x = 1u32;
        let noise: Vec<u8> = (0..20_000).map(|_| (x = x.wrapping_mul(69069).wrapping_add(5), x >> 24).1 as u8).collect();
        for b in [&noise[..], &[255; 20_000]] {
            for n in (0..700).chain([4095, 4096, 5535, 5536, 5537, 19_999]) {
                let b = &b[n % 7..][..n];
                let crc = !b.iter().fold(!7u32, |r, &x| (r >> 8) ^ T[0][((r ^ x as u32) & 255) as usize]);
                assert_eq!(!table(!7, b), crc);
                assert_eq!(crc32(7, b), crc);
                #[cfg(target_arch = "x86_64")]
                if n >= 64 && is_x86_feature_detected!("pclmulqdq") {
                    // SAFETY: the feature was just seen
                    assert_eq!(unsafe { x86::crc(7, b) }, crc);
                    if n >= 128 && is_x86_feature_detected!("avx2") && is_x86_feature_detected!("vpclmulqdq") {
                        // SAFETY: as above
                        assert_eq!(unsafe { x86::crc_wide(7, b) }, crc);
                    }
                }
                let (a, s) = b.iter().fold((9u32, 11u32), |(a, s), &x| ((a + x as u32) % 65521, (s + a + x as u32) % 65521));
                assert_eq!(adler32(11 << 16 | 9, b), s << 16 | a);
                assert_eq!(adler(11 << 16 | 9, b), s << 16 | a);
            }
        }
    }
}
