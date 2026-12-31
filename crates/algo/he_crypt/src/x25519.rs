//! X25519: the Montgomery ladder over 2^255 - 19, five limbs of 51 bits.
use crate::{random, same};
use std::hint::black_box;

#[cfg(test)]
mod tests;

/// Limbs may exceed 51 bits: products take up to 2^54 and give less than 2^51 + 2^13.
#[derive(Clone, Copy)]
struct Fe([u64; 5]);

const M: u64 = (1 << 51) - 1;
const ZERO: Fe = Fe([0; 5]);
const ONE: Fe = Fe([1, 0, 0, 0, 0]);

#[inline(always)]
fn carry(mut r: [u128; 5]) -> Fe {
    for i in 0..4 {
        r[i + 1] += r[i] >> 51;
    }
    let mut o = r.map(|x| x as u64 & M);
    o[0] += (r[4] >> 51) as u64 * 19;
    o[1] += o[0] >> 51;
    o[0] &= M;
    Fe(o)
}

impl Fe {
    /// The highest bit is ignored.
    fn of(b: &[u8; 32]) -> Fe {
        let w = |i: usize| u64::from_le_bytes(b[i..i + 8].try_into().expect("8 bytes"));
        Fe([w(0) & M, w(6) >> 3 & M, w(12) >> 6 & M, w(19) >> 1 & M, w(24) >> 12 & M])
    }

    fn bytes(self) -> [u8; 32] {
        let Fe(mut l) = carry(self.0.map(u128::from));
        // l < 2 p; q = 1 if l >= p
        let q = l.iter().fold(19, |c, x| (x + c) >> 51);
        l[0] += 19 * q;
        for i in 0..4 {
            l[i + 1] += l[i] >> 51;
            l[i] &= M;
        }
        l[4] &= M;
        let w = [l[0] | l[1] << 51, l[1] >> 13 | l[2] << 38, l[2] >> 26 | l[3] << 25, l[3] >> 39 | l[4] << 12];
        let mut o = [0; 32];
        for (o, w) in o.as_chunks_mut::<8>().0.iter_mut().zip(w) {
            *o = w.to_le_bytes();
        }
        o
    }

    #[inline(always)]
    fn add(self, b: Fe) -> Fe {
        Fe(std::array::from_fn(|i| self.0[i] + b.0[i]))
    }

    /// `b` must come out of a product; 2 p is added.
    #[inline(always)]
    fn sub(self, b: Fe) -> Fe {
        Fe(std::array::from_fn(|i| self.0[i] + (2 * M - if i == 0 { 36 } else { 0 }) - b.0[i]))
    }

    #[inline(always)]
    fn mul(self, b: Fe) -> Fe {
        let [a0, a1, a2, a3, a4] = self.0;
        let [b0, b1, b2, b3, b4] = b.0;
        let [c1, c2, c3, c4] = [b1 * 19, b2 * 19, b3 * 19, b4 * 19];
        let m = |x: u64, y: u64| x as u128 * y as u128;
        carry([
            m(a0, b0) + m(a1, c4) + m(a2, c3) + m(a3, c2) + m(a4, c1),
            m(a0, b1) + m(a1, b0) + m(a2, c4) + m(a3, c3) + m(a4, c2),
            m(a0, b2) + m(a1, b1) + m(a2, b0) + m(a3, c4) + m(a4, c3),
            m(a0, b3) + m(a1, b2) + m(a2, b1) + m(a3, b0) + m(a4, c4),
            m(a0, b4) + m(a1, b3) + m(a2, b2) + m(a3, b1) + m(a4, b0),
        ])
    }

    #[inline(always)]
    fn square(self) -> Fe {
        let [a0, a1, a2, a3, a4] = self.0;
        let (d0, d1, d2, c3, c4) = (2 * a0, 2 * a1, 2 * a2, 19 * a3, 19 * a4);
        let m = |x: u64, y: u64| x as u128 * y as u128;
        carry([
            m(a0, a0) + m(d1, c4) + m(d2, c3),
            m(d0, a1) + m(d2, c4) + m(a3, c3),
            m(d0, a2) + m(a1, a1) + m(2 * a3, c4),
            m(d0, a3) + m(d1, a2) + m(a4, c4),
            m(d0, a4) + m(d1, a3) + m(a2, a2),
        ])
    }

    fn squares(self, n: u32) -> Fe {
        (0..n).fold(self, |x, _| x.square())
    }

    /// self^(p - 2)
    fn invert(self) -> Fe {
        let x2 = self.square();
        let x9 = x2.squares(2).mul(self);
        let x11 = x9.mul(x2);
        // e(n) = self^(2^n - 1)
        let e5 = x11.square().mul(x9);
        let e10 = e5.squares(5).mul(e5);
        let e20 = e10.squares(10).mul(e10);
        let e40 = e20.squares(20).mul(e20);
        let e50 = e40.squares(10).mul(e10);
        let e100 = e50.squares(50).mul(e50);
        let e200 = e100.squares(100).mul(e100);
        e200.squares(50).mul(e50).squares(5).mul(x11)
    }
}

/// Exchange `a` and `b` if `bit` is 1.
#[inline(always)]
fn swap(bit: u64, a: &mut Fe, b: &mut Fe) {
    let mask = black_box(0u64.wrapping_sub(bit));
    for (a, b) in a.0.iter_mut().zip(&mut b.0) {
        let t = mask & (*a ^ *b);
        *a ^= t;
        *b ^= t;
    }
}

/// The function of RFC 7748, section 5; the result may be all zero.
pub fn x25519(scalar: &[u8; 32], u: &[u8; 32]) -> [u8; 32] {
    let mut k = *scalar;
    k[0] &= 248;
    k[31] = k[31] & 127 | 64;
    let x1 = Fe::of(u);
    let (mut x2, mut z2, mut x3, mut z3) = (ONE, ZERO, x1, ONE);
    let mut before = 0;
    for t in (0..255).rev() {
        let bit = (k[t / 8] >> (t % 8) & 1) as u64;
        swap(before ^ bit, &mut x2, &mut x3);
        swap(before ^ bit, &mut z2, &mut z3);
        before = bit;
        let (a, b) = (x2.add(z2), x2.sub(z2));
        let (aa, bb) = (a.square(), b.square());
        let e = aa.sub(bb);
        let (da, cb) = (x3.sub(z3).mul(a), x3.add(z3).mul(b));
        x3 = da.add(cb).square();
        z3 = da.sub(cb).square().mul(x1);
        x2 = aa.mul(bb);
        z2 = aa.add(carry(e.0.map(|x| x as u128 * 121665))).mul(e);
    }
    swap(before, &mut x2, &mut x3);
    swap(before, &mut z2, &mut z3);
    x2.mul(z2.invert()).bytes()
}

/// A private key made for one exchange.
pub struct Secret([u8; 32]);

impl Secret {
    pub fn new() -> Secret {
        Secret(random())
    }

    pub fn public(&self) -> [u8; 32] {
        let mut nine = [0; 32];
        nine[0] = 9;
        x25519(&self.0, &nine)
    }

    /// The shared secret (to be hashed before use); `None` if the other side sent a point of small order.
    pub fn agree(self, theirs: &[u8; 32]) -> Option<[u8; 32]> {
        let k = x25519(&self.0, theirs);
        (!same(&k, &[0; 32])).then_some(k)
    }
}

/// A private key made elsewhere: 32 random bytes.
impl From<[u8; 32]> for Secret {
    fn from(k: [u8; 32]) -> Secret {
        Secret(k)
    }
}

impl Default for Secret {
    fn default() -> Self {
        Secret::new()
    }
}
