//! Poly1305: the accumulator as 128 bits and a few more, `r` as two limbs of 64.

#[cfg(test)]
mod tests;

pub struct Poly {
    r: [u64; 2],
    s: u128,
    h: u128,
    /// bits 128.. of the accumulator, at most 4 between blocks
    top: u64,
}

impl Poly {
    /// `key` is for one message only.
    pub fn new(key: &[u8; 32]) -> Poly {
        let half = |i: usize| u128::from_le_bytes(key[i..i + 16].try_into().expect("16 bytes"));
        let r = half(0) & 0x0ffffffc_0ffffffc_0ffffffc_0fffffff;
        Poly { r: [r as u64, (r >> 64) as u64], s: half(16), h: 0, top: 0 }
    }

    /// h = (h + m + hi * 2^128) * r mod 2^130 - 5, not fully reduced.
    #[inline(always)]
    pub fn block(&mut self, m: u128, hi: u64) {
        let [r0, r1] = self.r;
        let mul = |a: u64, b: u64| a as u128 * b as u128;
        let (h, carry) = self.h.overflowing_add(m);
        let (h0, h1, h2) = (h as u64, (h >> 64) as u64, self.top + hi + carry as u64);
        // r0, r1 < 2^60 and h2 < 8: no sum overflows
        let d0 = mul(h0, r0);
        let d1 = mul(h1, r0) + mul(h0, r1) + (d0 >> 64);
        let d2 = mul(h2, r0) + mul(h1, r1) + (d1 >> 64);
        let d3 = h2 * r1 + (d2 >> 64) as u64;
        // what lies above bit 130 comes back five times: c = 4 q, c + c / 4 = 5 q
        let c = (d3 as u128) << 64 | (d2 as u64 & !3) as u128;
        let (h, carry) = ((d1 as u64 as u128) << 64 | d0 as u64 as u128).overflowing_add(c + (c >> 2));
        (self.h, self.top) = (h, (d2 as u64 & 3) + carry as u64);
    }

    /// Whole blocks, the last one filled up with zeros.
    pub fn padded(&mut self, d: &[u8]) {
        let (blocks, rest) = d.as_chunks::<16>();
        for b in blocks {
            self.block(u128::from_le_bytes(*b), 1);
        }
        if !rest.is_empty() {
            let mut b = [0; 16];
            b[..rest.len()].copy_from_slice(rest);
            self.block(u128::from_le_bytes(b), 1);
        }
    }

    pub fn finish(self) -> [u8; 16] {
        // h < 2 p: take h - p = h + 5 - 2^130 when that is not negative
        let (g, carry) = self.h.overflowing_add(5);
        let mask = std::hint::black_box(0u128.wrapping_sub(((self.top + carry as u64) >> 2) as u128));
        (self.h ^ (mask & (self.h ^ g))).wrapping_add(self.s).to_le_bytes()
    }
}
