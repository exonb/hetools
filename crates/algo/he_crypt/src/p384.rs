//! ECDSA over P-384 with SHA-384 (FIPS 186-5), to verify only: the authorities above web servers sign so. Everything here is public,
//! so nothing is done to hide it, unlike in `p256`; the formulas for points are the same.
use he_hash::sha384;

type Limbs = [u64; 6];

const fn hex(s: &str) -> Limbs {
    let (s, mut o, mut i) = (s.as_bytes(), [0; 6], 0);
    while i < 96 {
        let d = if s[i] <= b'9' { s[i] - b'0' } else { s[i] - b'a' + 10 };
        o[5 - i / 16] = o[5 - i / 16] << 4 | d as u64;
        i += 1;
    }
    o
}

const P: Limbs = hex("fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffeffffffff0000000000000000ffffffff");
const N: Limbs = hex("ffffffffffffffffffffffffffffffffffffffffffffffffc7634d81f4372ddf581a0db248b0a77aecec196accc52973");
const B: Limbs = hex("b3312fa7e23ee7e4988e056be3f82d19181d9c6efe8141120314088f5013875ac656398d8a2ed19d2a85c8edd3ec2aef");
const GX: Limbs = hex("aa87ca22be8b05378eb1c71ef320ad746e1d3b628ba79b9859f741e082542a385502f25dbf55296c3a545e3872760ab7");
const GY: Limbs = hex("3617de4a96262c6f5d9e98bf9292dc29f8f41dbd289a147ce9da3113b5f0b8c00a60b1ce1d7e819d7a431d7c90ea0e5f");

fn sub(a: Limbs, b: Limbs) -> (Limbs, bool) {
    let mut borrow = false;
    let o = std::array::from_fn(|i| {
        let (x, p) = a[i].overflowing_sub(b[i]);
        let (x, q) = x.overflowing_sub(borrow as u64);
        borrow = p | q;
        x
    });
    (o, borrow)
}

fn sum(a: Limbs, b: Limbs) -> (Limbs, bool) {
    let mut carry = false;
    let o = std::array::from_fn(|i| {
        let (x, p) = a[i].overflowing_add(b[i]);
        let (x, q) = x.overflowing_add(carry as u64);
        carry = p | q;
        x
    });
    (o, carry)
}

/// Numbers below an odd modulus of 384 bits, in Montgomery's form.
struct Field {
    m: Limbs,
    /// `-1 / m` modulo 2^64
    inverse: u64,
    one: Limbs,
    square: Limbs,
}

impl Field {
    fn new(m: Limbs) -> Field {
        let inverse = (0..6).fold(1u64, |x, _| x.wrapping_mul(2u64.wrapping_sub(m[0].wrapping_mul(x)))).wrapping_neg();
        let mut f = Field { m, inverse, one: [1, 0, 0, 0, 0, 0], square: [0; 6] };
        let twice = |f: &Field, x: Limbs, n: usize| (0..n).fold(x, |x, _| f.add(x, x));
        f.one = twice(&f, f.one, 384);
        f.square = twice(&f, f.one, 384);
        f
    }

    /// `a`, less than `2 m`, modulo `m`
    fn reduce(&self, a: Limbs, carry: bool) -> Limbs {
        let (o, borrow) = sub(a, self.m);
        if borrow && !carry { a } else { o }
    }

    fn add(&self, a: Limbs, b: Limbs) -> Limbs {
        let (o, carry) = sum(a, b);
        self.reduce(o, carry)
    }

    fn sub(&self, a: Limbs, b: Limbs) -> Limbs {
        let (o, borrow) = sub(a, b);
        if borrow { sum(o, self.m).0 } else { o }
    }

    /// `a * b / 2^384`
    fn mul(&self, a: Limbs, b: Limbs) -> Limbs {
        let step = |t: u64, x: u64, y: u64, c: u64| {
            let s = t as u128 + x as u128 * y as u128 + c as u128;
            (s as u64, (s >> 64) as u64)
        };
        let mut t = [0u64; 8];
        for b in b {
            let mut c = 0;
            for j in 0..6 {
                (t[j], c) = step(t[j], a[j], b, c);
            }
            (t[6], t[7]) = step(t[6], 0, 0, c);
            let q = t[0].wrapping_mul(self.inverse);
            (_, c) = step(t[0], q, self.m[0], 0);
            for j in 1..6 {
                (t[j - 1], c) = step(t[j], q, self.m[j], c);
            }
            (t[5], c) = step(t[6], 0, 0, c);
            t[6] = t[7] + c;
        }
        self.reduce([t[0], t[1], t[2], t[3], t[4], t[5]], t[6] != 0)
    }

    fn of(&self, a: Limbs) -> Limbs {
        self.mul(a, self.square)
    }

    fn plain(&self, a: Limbs) -> Limbs {
        self.mul(a, [1, 0, 0, 0, 0, 0])
    }

    fn invert(&self, a: Limbs) -> Limbs {
        let (e, _) = sub(self.m, [2, 0, 0, 0, 0, 0]);
        (0..384).rev().fold(self.one, |x, i| {
            let x = self.mul(x, x);
            if bit(e, i) { self.mul(x, a) } else { x }
        })
    }

    fn is_below(&self, a: Limbs) -> bool {
        sub(a, self.m).1
    }
}

fn bit(a: Limbs, i: usize) -> bool {
    a[i / 64] >> (i % 64) & 1 == 1
}

fn limbs(b: &[u8]) -> Limbs {
    std::array::from_fn(|i| u64::from_be_bytes(b[40 - 8 * i..48 - 8 * i].try_into().expect("8 bytes")))
}

/// (x / z, y / z); (0, 1, 0) is the neutral point.
type Point = [Limbs; 3];

/// Complete for every two points (Renes, Costello and Batina, algorithm 4).
fn add(f: &Field, b: Limbs, p: Point, q: Point) -> Point {
    let (add, sub, mul) = (|x, y| f.add(x, y), |x, y| f.sub(x, y), |x, y| f.mul(x, y));
    let thrice = |x| add(add(x, x), x);
    let ([x1, y1, z1], [x2, y2, z2]) = (p, q);
    let (xx, yy, zz) = (mul(x1, x2), mul(y1, y2), mul(z1, z2));
    let xy = sub(mul(add(x1, y1), add(x2, y2)), add(xx, yy));
    let yz = sub(mul(add(y1, z1), add(y2, z2)), add(yy, zz));
    let xz = sub(mul(add(x1, z1), add(x2, z2)), add(xx, zz));
    let u = thrice(sub(xz, mul(b, zz)));
    let zz3 = thrice(zz);
    let v = thrice(sub(mul(b, xz), add(zz3, xx)));
    let w = sub(thrice(xx), zz3);
    let (less, more) = (sub(yy, u), add(yy, u));
    [sub(mul(more, xy), mul(yz, v)), add(mul(more, less), mul(w, v)), add(mul(less, yz), mul(xy, w))]
}

/// Whether (r, s) is a signature of the SHA-384 of `message` by the owner of `public` (4, x, y). `false` too if `public` is no point.
#[must_use]
pub fn p384_verify(public: &[u8; 97], message: &[u8], signature: &[u8; 96]) -> bool {
    let (f, n) = (Field::new(P), Field::new(N));
    let (x, y) = (limbs(&public[1..49]), limbs(&public[49..]));
    let (r, s) = (limbs(&signature[..48]), limbs(&signature[48..]));
    if public[0] != 4 || !f.is_below(x) || !f.is_below(y) || [r, s].iter().any(|k| *k == [0; 6] || !n.is_below(*k)) {
        return false;
    }
    let (b, x, y) = (f.of(B), f.of(x), f.of(y));
    let cube = f.mul(f.mul(x, x), x);
    if f.mul(y, y) != f.add(f.sub(cube, f.add(f.add(x, x), x)), b) {
        return false;
    }
    let w = n.invert(n.of(s));
    // z / s and r / s, as plain numbers
    let z = n.reduce(limbs(&sha384(message)), false);
    let (k, l) = (n.mul(z, w), n.mul(r, w));
    let (g, q) = ([f.of(GX), f.of(GY), f.one], [x, y, f.one]);
    let both = add(&f, b, g, q);
    let p = (0..384).rev().fold([[0; 6], f.one, [0; 6]], |p, i| {
        let p = add(&f, b, p, p);
        match (bit(k, i), bit(l, i)) {
            (false, false) => p,
            (true, false) => add(&f, b, p, g),
            (false, true) => add(&f, b, p, q),
            (true, true) => add(&f, b, p, both),
        }
    });
    p[2] != [0; 6] && n.reduce(f.plain(f.mul(p[0], f.invert(p[2]))), false) == r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::hex as bytes;

    /// Made by OpenSSL.
    #[test]
    fn signature() {
        let public = bytes("0418a3c45fe0ae6cb80d054891fd5c43019ae4bceb182d5f11073740c56f3cfcfe0649ace4c172cfd40b63fe41f1e22b8a47766ca95b21373f8045ab5c8ccf90c9eb0061cd412070bedf390a6a0b4326fa45370e15aa6a9542350dfc78395b9e06");
        let signature = bytes("bdaa0ec4e04a48640ad3c1d36b3634a29d3af38c96fac54f2403ebde86fa0052658481f7ef3a8cdab8ada346fbc14d51c938bbcf32e0577f3f166a85c51ad2b6ea524fdd551929ac92117c5e6b50914a706eb0af814d34c5b4397cff3ee84ddb");
        let (public, signature): ([u8; 97], [u8; 96]) = (public.try_into().unwrap(), signature.try_into().unwrap());
        assert!(p384_verify(&public, b"a message", &signature));
        assert!(!p384_verify(&public, b"a massage", &signature));
        for i in [0, 47, 48, 95] {
            let mut s = signature;
            s[i] ^= 1;
            assert!(!p384_verify(&public, b"a message", &s));
        }
        let mut other = public;
        other[96] ^= 1;
        assert!(!p384_verify(&other, b"a message", &signature));
        assert!(!p384_verify(&public, b"a message", &[0; 96]));
    }
}
