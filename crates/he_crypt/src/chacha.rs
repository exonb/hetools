//! ChaCha20: the key stream onto a buffer, in place.

#[cfg(test)]
mod tests;

pub type State = [u32; 16];

pub fn state(key: &[u32; 8], counter: u32, nonce: &[u8; 12]) -> State {
    let n = |i: usize| u32::from_le_bytes([nonce[i], nonce[i + 1], nonce[i + 2], nonce[i + 3]]);
    let [a, b, c, d, e, f, g, h] = *key;
    [0x61707865, 0x3320646e, 0x79622d32, 0x6b206574, a, b, c, d, e, f, g, h, counter, n(0), n(4), n(8)]
}

pub fn xor(s: State, data: &mut [u8]) {
    #[cfg(target_arch = "x86_64")]
    if data.len() > 64 && is_x86_feature_detected!("avx2") {
        // SAFETY: AVX2 is there
        return unsafe { avx2::xor(s, data) };
    }
    portable(s, data)
}

/// Quarter rounds on the four columns (D = 0) or diagonals (D = 1).
#[inline(always)]
fn round<const D: usize>(v: &mut State) {
    for i in 0..4 {
        let (b, c, d) = (4 + (i + D) % 4, 8 + (i + 2 * D) % 4, 12 + (i + 3 * D) % 4);
        v[i] = v[i].wrapping_add(v[b]);
        v[d] = (v[d] ^ v[i]).rotate_left(16);
        v[c] = v[c].wrapping_add(v[d]);
        v[b] = (v[b] ^ v[c]).rotate_left(12);
        v[i] = v[i].wrapping_add(v[b]);
        v[d] = (v[d] ^ v[i]).rotate_left(8);
        v[c] = v[c].wrapping_add(v[d]);
        v[b] = (v[b] ^ v[c]).rotate_left(7);
    }
}

pub fn block(s: &State) -> [u8; 64] {
    let mut v = *s;
    for _ in 0..10 {
        round::<0>(&mut v);
        round::<1>(&mut v);
    }
    let mut o = [0; 64];
    for (o, (v, s)) in o.as_chunks_mut::<4>().0.iter_mut().zip(v.iter().zip(s)) {
        *o = v.wrapping_add(*s).to_le_bytes();
    }
    o
}

pub fn portable(mut s: State, data: &mut [u8]) {
    for d in data.chunks_mut(64) {
        for (d, k) in d.iter_mut().zip(block(&s)) {
            *d ^= k;
        }
        s[12] = s[12].wrapping_add(1);
    }
}

/// Eight blocks at a time, one word of all eight in each vector.
#[cfg(target_arch = "x86_64")]
pub mod avx2 {
    use super::State;
    use std::arch::x86_64::*;

    #[inline]
    #[target_feature(enable = "avx2")]
    fn round<const D: usize>(v: &mut [__m256i; 16]) {
        let by16 = _mm256_broadcastsi128_si256(_mm_setr_epi8(2, 3, 0, 1, 6, 7, 4, 5, 10, 11, 8, 9, 14, 15, 12, 13));
        let by8 = _mm256_broadcastsi128_si256(_mm_setr_epi8(3, 0, 1, 2, 7, 4, 5, 6, 11, 8, 9, 10, 15, 12, 13, 14));
        for i in 0..4 {
            let (b, c, d) = (4 + (i + D) % 4, 8 + (i + 2 * D) % 4, 12 + (i + 3 * D) % 4);
            v[i] = _mm256_add_epi32(v[i], v[b]);
            v[d] = _mm256_shuffle_epi8(_mm256_xor_si256(v[d], v[i]), by16);
            v[c] = _mm256_add_epi32(v[c], v[d]);
            let x = _mm256_xor_si256(v[b], v[c]);
            v[b] = _mm256_or_si256(_mm256_slli_epi32::<12>(x), _mm256_srli_epi32::<20>(x));
            v[i] = _mm256_add_epi32(v[i], v[b]);
            v[d] = _mm256_shuffle_epi8(_mm256_xor_si256(v[d], v[i]), by8);
            v[c] = _mm256_add_epi32(v[c], v[d]);
            let x = _mm256_xor_si256(v[b], v[c]);
            v[b] = _mm256_or_si256(_mm256_slli_epi32::<7>(x), _mm256_srli_epi32::<25>(x));
        }
    }

    /// Vector i holds word i of every block -> vector j holds the eight words of block j.
    #[inline]
    #[target_feature(enable = "avx2")]
    fn transpose(r: &[__m256i]) -> [__m256i; 8] {
        let four = |r: &[__m256i]| {
            let (a, b) = (_mm256_unpacklo_epi32(r[0], r[1]), _mm256_unpackhi_epi32(r[0], r[1]));
            let (c, d) = (_mm256_unpacklo_epi32(r[2], r[3]), _mm256_unpackhi_epi32(r[2], r[3]));
            [_mm256_unpacklo_epi64(a, c), _mm256_unpackhi_epi64(a, c), _mm256_unpacklo_epi64(b, d), _mm256_unpackhi_epi64(b, d)]
        };
        let (x, y) = (four(&r[..4]), four(&r[4..8]));
        let low = |i: usize| _mm256_permute2x128_si256::<0x20>(x[i], y[i]);
        let high = |i: usize| _mm256_permute2x128_si256::<0x31>(x[i], y[i]);
        [low(0), low(1), low(2), low(3), high(0), high(1), high(2), high(3)]
    }

    #[inline]
    #[target_feature(enable = "avx2")]
    fn eight(s: &State, data: &mut [u8; 512]) {
        let mut start = s.map(|w| _mm256_set1_epi32(w as i32));
        start[12] = _mm256_add_epi32(start[12], _mm256_setr_epi32(0, 1, 2, 3, 4, 5, 6, 7));
        let mut v = start;
        for _ in 0..10 {
            round::<0>(&mut v);
            round::<1>(&mut v);
        }
        for (v, s) in v.iter_mut().zip(start) {
            *v = _mm256_add_epi32(*v, s);
        }
        let halves = [transpose(&v[..8]), transpose(&v[8..])];
        for (i, d) in data.as_chunks_mut::<32>().0.iter_mut().enumerate() {
            let p = d.as_mut_ptr().cast::<__m256i>();
            // SAFETY: 32 bytes are there, no alignment is asked for
            unsafe { _mm256_storeu_si256(p, _mm256_xor_si256(_mm256_loadu_si256(p), halves[i % 2][i / 2])) };
        }
    }

    #[target_feature(enable = "avx2")]
    pub fn xor(mut s: State, data: &mut [u8]) {
        let (whole, rest) = data.as_chunks_mut::<512>();
        for d in whole {
            eight(&s, d);
            s[12] = s[12].wrapping_add(8);
        }
        if !rest.is_empty() {
            let mut b = [0; 512];
            b[..rest.len()].copy_from_slice(rest);
            eight(&s, &mut b);
            rest.copy_from_slice(&b[..rest.len()]);
        }
    }
}
