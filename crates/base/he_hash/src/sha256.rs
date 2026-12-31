//! SHA-256 (FIPS 180-4), HMAC-SHA-256 (RFC 2104) and PBKDF2-HMAC-SHA-256 (RFC 8018): what a SCRAM-SHA-256 login needs.

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3,
    0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
    0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208,
    0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// A running SHA-256.
#[derive(Clone)]
pub struct Sha256 {
    h: [u32; 8],
    buf: [u8; 64],
    n: usize,
    len: u64,
}

impl Default for Sha256 {
    fn default() -> Self {
        Sha256 { h: [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19], buf: [0; 64], n: 0, len: 0 }
    }
}

impl Sha256 {
    pub fn update(&mut self, mut d: &[u8]) {
        self.len += d.len() as u64;
        if self.n > 0 {
            let k = (64 - self.n).min(d.len());
            self.buf[self.n..self.n + k].copy_from_slice(&d[..k]);
            self.n += k;
            d = &d[k..];
            if self.n < 64 {
                return;
            }
            blocks(&mut self.h, &self.buf);
            self.n = 0;
        }
        let (whole, r) = d.split_at(d.len() / 64 * 64);
        blocks(&mut self.h, whole);
        self.buf[..r.len()].copy_from_slice(r);
        self.n = r.len();
    }

    pub fn finish(mut self) -> [u8; 32] {
        let bits = self.len.wrapping_mul(8);
        self.update(&[0x80]);
        while self.n != 56 {
            self.update(&[0]);
        }
        self.update(&bits.to_be_bytes());
        let mut o = [0u8; 32];
        for (i, w) in self.h.iter().enumerate() {
            o[4 * i..4 * i + 4].copy_from_slice(&w.to_be_bytes());
        }
        o
    }
}

/// Whole blocks of 64 bytes.
fn blocks(h: &mut [u32; 8], d: &[u8]) {
    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("sha") && is_x86_feature_detected!("sse4.1") && is_x86_feature_detected!("ssse3") {
        // SAFETY: the processor has these instructions
        return unsafe { x86::blocks(h, d) };
    }
    d.as_chunks::<64>().0.iter().for_each(|b| block(h, b));
}

fn block(state: &mut [u32; 8], b: &[u8]) {
    let mut w = [0u32; 64];
    for i in 0..16 {
        w[i] = u32::from_be_bytes(b[4 * i..4 * i + 4].try_into().unwrap());
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
    }
    let [mut a, mut b_, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for i in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ (!e & g);
        let t1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let maj = (a & b_) ^ (a & c) ^ (b_ & c);
        let t2 = s0.wrapping_add(maj);
        (h, g, f, e, d, c, b_, a) = (g, f, e, d.wrapping_add(t1), c, b_, a, t1.wrapping_add(t2));
    }
    for (x, y) in state.iter_mut().zip([a, b_, c, d, e, f, g, h]) {
        *x = x.wrapping_add(y);
    }
}

/// The instructions of the processor for it (about five times as fast).
#[cfg(target_arch = "x86_64")]
mod x86 {
    use super::K;
    use std::arch::x86_64::*;

    #[target_feature(enable = "sha,sse4.1,ssse3")]
    pub fn blocks(h: &mut [u32; 8], d: &[u8]) {
        let load = |p: *const u8| unsafe { _mm_loadu_si128(p.cast()) };
        let swap = _mm_set_epi64x(0x0c0d0e0f_08090a0b, 0x04050607_00010203);
        // (the instructions want the state as ABEF and CDGH)
        // SAFETY: `h` has 32 bytes
        let (abcd, efgh) = (_mm_shuffle_epi32::<0xb1>(load(h.as_ptr().cast())), _mm_shuffle_epi32::<0x1b>(load(unsafe { h.as_ptr().add(4) }.cast())));
        let (mut x, mut y) = (_mm_alignr_epi8::<8>(abcd, efgh), _mm_blend_epi16::<0xf0>(efgh, abcd));
        for b in d.as_chunks::<64>().0 {
            let (x0, y0) = (x, y);
            let mut w = [0, 16, 32, 48].map(|i| _mm_shuffle_epi8(load(b[i..i + 16].as_ptr()), swap));
            for i in 0..16 {
                let k = _mm_add_epi32(w[i % 4], load(K[4 * i..4 * i + 4].as_ptr().cast()));
                y = _mm_sha256rnds2_epu32(y, x, k);
                x = _mm_sha256rnds2_epu32(x, y, _mm_shuffle_epi32::<0x0e>(k));
                let [a, b, c, d] = [0, 1, 2, 3].map(|j| w[(i + j) % 4]);
                w[i % 4] = _mm_sha256msg2_epu32(_mm_add_epi32(_mm_sha256msg1_epu32(a, b), _mm_alignr_epi8::<4>(d, c)), d);
            }
            (x, y) = (_mm_add_epi32(x, x0), _mm_add_epi32(y, y0));
        }
        let (x, y) = (_mm_shuffle_epi32::<0x1b>(x), _mm_shuffle_epi32::<0xb1>(y));
        // SAFETY: `h` has 32 bytes
        unsafe {
            _mm_storeu_si128(h.as_mut_ptr().cast(), _mm_blend_epi16::<0xf0>(x, y));
            _mm_storeu_si128(h.as_mut_ptr().add(4).cast(), _mm_alignr_epi8::<8>(y, x));
        }
    }
}

pub fn sha256(d: &[u8]) -> [u8; 32] {
    let mut s = Sha256::default();
    s.update(d);
    s.finish()
}

pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..32].copy_from_slice(&sha256(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let (mut i, mut o) = (Sha256::default(), Sha256::default());
    i.update(&k.map(|x| x ^ 0x36));
    i.update(msg);
    o.update(&k.map(|x| x ^ 0x5c));
    o.update(&i.finish());
    o.finish()
}

/// The first 32 bytes of PBKDF2-HMAC-SHA-256 (one block: SCRAM's `Hi`).
pub fn pbkdf2_sha256(password: &[u8], salt: &[u8], rounds: u32) -> [u8; 32] {
    let mut s = salt.to_vec();
    s.extend_from_slice(&1u32.to_be_bytes());
    let mut u = hmac_sha256(password, &s);
    let mut t = u;
    for _ in 1..rounds {
        u = hmac_sha256(password, &u);
        for (a, b) in t.iter_mut().zip(u) {
            *a ^= b;
        }
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;
    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }
    #[test]
    fn both_ways() {
        let d: Vec<u8> = (0..64 * 9u32).map(|i| (i * i / 7) as u8).collect();
        let (mut a, mut b) = (Sha256::default().h, Sha256::default().h);
        blocks(&mut a, &d);
        d.chunks_exact(64).for_each(|x| block(&mut b, x));
        assert_eq!(a, b);
    }
    #[test]
    fn vectors() {
        assert_eq!(hex(&sha256(b"abc")), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(hex(&sha256(&[b'a'; 1000])), "41edece42d63e8d9bf515a9ba6932e1c20cbc9f5a5d134645adb5db1b9737ea3");
        assert_eq!(hex(&hmac_sha256(b"key", b"The quick brown fox jumps over the lazy dog")), "f7bc83f430538424b13298e6aa6fb143ef4d59a14946175997479dbc2d1a3cd8");
        // RFC 7914 section 11
        assert_eq!(hex(&pbkdf2_sha256(b"passwd", b"salt", 1)), "55ac046e56e3089fec1691c22544b605f94185216dde0465e68b9d57c20dacbc");
    }
}
