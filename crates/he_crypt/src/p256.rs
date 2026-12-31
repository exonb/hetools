//! ECDSA over P-256 with SHA-256 (FIPS 186-5): nonces by RFC 6979, signing in constant time.
//!
//! Points are projective and added with the complete formulas of Renes, Costello and Batina (2016, algorithms 4 and 6): no case is
//! special, so none can be seen from outside.
use crate::random;
use he_hash::{hmac_sha256, sha256};
use std::hint::black_box;
use std::marker::PhantomData;
use std::ops::{Add, Mul, Sub};

type Limbs = [u64; 4];

const fn sub(a: Limbs, b: Limbs) -> (Limbs, u64) {
    let (mut o, mut borrow, mut i) = ([0; 4], 0, 0);
    while i < 4 {
        let t = (a[i] as u128).wrapping_sub(b[i] as u128 + borrow as u128);
        (o[i], borrow) = (t as u64, (t >> 127) as u64);
        i += 1;
    }
    (o, borrow)
}

/// `a + top * 2^256`, less than `2 m`, modulo `m`.
const fn reduce(a: Limbs, top: u64, m: Limbs) -> Limbs {
    let (mut o, borrow) = sub(a, m);
    let (keep, mut i) = (black_box(0u64.wrapping_sub(borrow & (top ^ 1))), 0);
    while i < 4 {
        o[i] ^= keep & (o[i] ^ a[i]);
        i += 1;
    }
    o
}

const fn add(a: Limbs, b: Limbs, m: Limbs) -> Limbs {
    let (mut o, mut carry, mut i) = ([0; 4], 0, 0);
    while i < 4 {
        let t = a[i] as u128 + b[i] as u128 + carry as u128;
        (o[i], carry) = (t as u64, (t >> 64) as u64);
        i += 1;
    }
    reduce(o, carry, m)
}

/// `-1 / m` modulo 2^64
const fn inverse64(m: u64) -> u64 {
    let (mut x, mut i) = (1u64, 0);
    while i < 6 {
        x = x.wrapping_mul(2u64.wrapping_sub(m.wrapping_mul(x)));
        i += 1;
    }
    x.wrapping_neg()
}

/// `2^n` modulo `m`
const fn two_to(n: usize, m: Limbs) -> Limbs {
    let (mut x, mut i) = ([1, 0, 0, 0], 0);
    while i < n {
        x = add(x, x, m);
        i += 1;
    }
    x
}

/// `a * b / 2^256` modulo `m`
#[inline(always)]
fn montgomery(a: Limbs, b: Limbs, m: Limbs, inverse: u64) -> Limbs {
    let step = |t: u64, x: u64, y: u64, c: u64| {
        let s = t as u128 + x as u128 * y as u128 + c as u128;
        (s as u64, (s >> 64) as u64)
    };
    let mut t = [0u64; 6];
    for b in b {
        let mut c = 0;
        for j in 0..4 {
            (t[j], c) = step(t[j], a[j], b, c);
        }
        (t[4], t[5]) = step(t[4], 0, 0, c);
        let q = t[0].wrapping_mul(inverse);
        (_, c) = step(t[0], q, m[0], 0);
        for j in 1..4 {
            (t[j - 1], c) = step(t[j], q, m[j], c);
        }
        (t[3], c) = step(t[4], 0, 0, c);
        t[4] = t[5] + c;
    }
    reduce([t[0], t[1], t[2], t[3]], t[4], m)
}

trait Modulus: Copy {
    const M: Limbs;
    const INVERSE: u64 = inverse64(Self::M[0]);
    /// 2^256, that is 1 in Montgomery's form
    const ONE: Limbs = two_to(256, Self::M);
    const SQUARE: Limbs = two_to(512, Self::M);
}

/// The field of the coordinates.
#[derive(Clone, Copy)]
struct P;
/// The scalars: numbers modulo the order of the group.
#[derive(Clone, Copy)]
struct N;

impl Modulus for P {
    const M: Limbs = [0xffffffffffffffff, 0x00000000ffffffff, 0x0000000000000000, 0xffffffff00000001];
}

impl Modulus for N {
    const M: Limbs = [0xf3b9cac2fc632551, 0xbce6faada7179e84, 0xffffffffffffffff, 0xffffffff00000000];
}

/// A number below the modulus, in Montgomery's form.
#[derive(Clone, Copy)]
struct Num<M>(Limbs, PhantomData<M>);

impl<M: Modulus> Add for Num<M> {
    type Output = Num<M>;
    #[inline(always)]
    fn add(self, b: Num<M>) -> Num<M> {
        Num(add(self.0, b.0, M::M), PhantomData)
    }
}

impl<M: Modulus> Sub for Num<M> {
    type Output = Num<M>;
    #[inline(always)]
    fn sub(self, b: Num<M>) -> Num<M> {
        let (o, borrow) = sub(self.0, b.0);
        let mask = black_box(0u64.wrapping_sub(borrow));
        let (mut o, mut carry) = (o, 0u128);
        for (o, m) in o.iter_mut().zip(M::M) {
            carry += *o as u128 + (m & mask) as u128;
            *o = carry as u64;
            carry >>= 64;
        }
        Num(o, PhantomData)
    }
}

impl<M: Modulus> Mul for Num<M> {
    type Output = Num<M>;
    #[inline(always)]
    fn mul(self, b: Num<M>) -> Num<M> {
        Num(montgomery(self.0, b.0, M::M, M::INVERSE), PhantomData)
    }
}

impl<M: Modulus> Num<M> {
    const ZERO: Num<M> = Num([0; 4], PhantomData);
    const ONE: Num<M> = Num(M::ONE, PhantomData);

    fn limbs(b: &[u8; 32]) -> Limbs {
        std::array::from_fn(|i| u64::from_be_bytes(b[24 - 8 * i..32 - 8 * i].try_into().expect("8 bytes")))
    }

    /// Of a number that is less than the modulus already.
    fn of(b: &[u8; 32]) -> Option<Num<M>> {
        let l = Self::limbs(b);
        (sub(l, M::M).1 == 1).then(|| Num(l, PhantomData) * Num(M::SQUARE, PhantomData))
    }

    /// Modulo the modulus, which is more than half of 2^256.
    fn reduced(b: &[u8; 32]) -> Num<M> {
        Num(reduce(Self::limbs(b), 0, M::M), PhantomData) * Num(M::SQUARE, PhantomData)
    }

    fn bytes(self) -> [u8; 32] {
        let l = montgomery(self.0, [1, 0, 0, 0], M::M, M::INVERSE);
        let mut o = [0; 32];
        for (o, l) in o.as_chunks_mut::<8>().0.iter_mut().zip(l.iter().rev()) {
            *o = l.to_be_bytes();
        }
        o
    }

    fn is(self, b: Num<M>) -> bool {
        black_box(self.0.iter().zip(b.0).fold(0, |d, (x, y)| d | (x ^ y))) == 0
    }

    fn is_zero(self) -> bool {
        self.is(Num::ZERO)
    }

    /// self^(m - 2); the exponent is no secret. 0 gives 0.
    fn invert(self) -> Num<M> {
        let (e, _) = sub(M::M, [2, 0, 0, 0]);
        (0..256).rev().fold(Num::ONE, |x, i| {
            let x = x * x;
            if e[i / 64] >> (i % 64) & 1 == 1 { x * self } else { x }
        })
    }
}

/// (x / z, y / z); (0, 1, 0) is the neutral point.
#[derive(Clone, Copy)]
struct Point {
    x: Num<P>,
    y: Num<P>,
    z: Num<P>,
}

const NEUTRAL: Point = Point { x: Num::ZERO, y: Num::ONE, z: Num::ZERO };

const fn hex32(s: &str) -> [u8; 32] {
    let (s, mut o, mut i) = (s.as_bytes(), [0; 32], 0);
    while i < 64 {
        o[i / 2] = o[i / 2] << 4 | if s[i] <= b'9' { s[i] - b'0' } else { s[i] - b'a' + 10 };
        i += 1;
    }
    o
}

const B: [u8; 32] = hex32("5ac635d8aa3a93e7b3ebbd55769886bc651d06b0cc53b0f63bce3c3e27d2604b");
const GX: [u8; 32] = hex32("6b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296");
const GY: [u8; 32] = hex32("4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5");

fn thrice(a: Num<P>) -> Num<P> {
    a + a + a
}

impl Point {
    fn base() -> Point {
        Point { x: Num::reduced(&GX), y: Num::reduced(&GY), z: Num::ONE }
    }

    /// 4, x, y; `None` if that is no point of the curve. The order is prime: every point but the neutral one generates the group.
    fn of(b: &[u8; 65]) -> Option<Point> {
        let half = |i: usize| b[i..i + 32].try_into().expect("32 bytes");
        let (x, y): (Num<P>, Num<P>) = (Num::of(&half(1))?, Num::of(&half(33))?);
        (b[0] == 4 && (y * y).is(x * x * x - thrice(x) + Num::reduced(&B))).then_some(Point { x, y, z: Num::ONE })
    }

    fn add(self, q: Point, b: Num<P>) -> Point {
        let (xx, yy, zz) = (self.x * q.x, self.y * q.y, self.z * q.z);
        let xy = (self.x + self.y) * (q.x + q.y) - (xx + yy);
        let yz = (self.y + self.z) * (q.y + q.z) - (yy + zz);
        let xz = (self.x + self.z) * (q.x + q.z) - (xx + zz);
        let u = thrice(xz - b * zz);
        let zz3 = thrice(zz);
        let v = thrice(b * xz - (zz3 + xx));
        let w = thrice(xx) - zz3;
        let (less, more) = (yy - u, yy + u);
        Point { x: more * xy - yz * v, y: more * less + w * v, z: less * yz + xy * w }
    }

    fn double(self, b: Num<P>) -> Point {
        let (xx, yy, zz) = (self.x * self.x, self.y * self.y, self.z * self.z);
        let twice = |a: Num<P>| a + a;
        let (xy, xz, yz) = (twice(self.x * self.y), twice(self.x * self.z), twice(self.y * self.z));
        let u = thrice(b * zz - xz);
        let zz3 = thrice(zz);
        let v = thrice(b * xz - (zz3 + xx));
        let w = thrice(xx) - zz3;
        let (less, more) = (yy - u, yy + u);
        Point { x: less * xy - yz * v, y: more * less + w * v, z: twice(twice(yz * yy)) }
    }

    /// Windows of 4 bits; every entry of the table is read for each of them.
    fn times(self, k: Num<N>) -> Point {
        let b = Num::reduced(&B);
        let mut table = [NEUTRAL; 16];
        for i in 1..16 {
            table[i] = table[i - 1].add(self, b);
        }
        let mut r = NEUTRAL;
        for byte in k.bytes() {
            for digit in [byte >> 4, byte & 15] {
                for _ in 0..4 {
                    r = r.double(b);
                }
                r = r.add(pick(&table, digit), b);
            }
        }
        r
    }

    /// The neutral point gives (0, 0).
    fn affine(self) -> [Num<P>; 2] {
        let i = self.z.invert();
        [self.x * i, self.y * i]
    }
}

fn pick(table: &[Point; 16], digit: u8) -> Point {
    let mut o = Point { x: Num::ZERO, y: Num::ZERO, z: Num::ZERO };
    for (i, p) in table.iter().enumerate() {
        let differs = (i as u64) ^ digit as u64;
        let mask = black_box(0u64.wrapping_sub(differs.wrapping_sub(1) >> 63));
        for (o, p) in [(&mut o.x, p.x), (&mut o.y, p.y), (&mut o.z, p.z)] {
            for (o, p) in o.0.iter_mut().zip(p.0) {
                *o |= p & mask;
            }
        }
    }
    o
}

/// The nonces of RFC 6979, section 3.2, for one key and hash.
struct Nonces {
    k: [u8; 32],
    v: [u8; 32],
}

impl Nonces {
    fn new(secret: &[u8; 32], hash: &[u8; 32]) -> Nonces {
        let mut n = Nonces { k: [0; 32], v: [1; 32] };
        n.stir(&[&[0], &secret[..], hash].concat());
        n.stir(&[&[1], &secret[..], hash].concat());
        n
    }

    fn stir(&mut self, more: &[u8]) {
        self.k = hmac_sha256(&self.k, &[&self.v, more].concat());
        self.v = hmac_sha256(&self.k, &self.v);
    }

    fn next(&mut self) -> [u8; 32] {
        self.v = hmac_sha256(&self.k, &self.v);
        let k = self.v;
        self.stir(&[0]);
        k
    }
}

/// A private key of P-256 with its public one.
#[derive(Clone)]
pub struct SigningKey {
    secret: Num<N>,
    public: [u8; 65],
}

impl SigningKey {
    pub fn new() -> SigningKey {
        // one number in 2^32 is too large
        std::iter::repeat_with(random).find_map(|b| SigningKey::of(&b)).expect("endless")
    }

    /// From the number, highest byte first; `None` for 0 and for the order of the group or more.
    pub fn of(secret: &[u8; 32]) -> Option<SigningKey> {
        let secret = Num::of(secret).filter(|s| !s.is_zero())?;
        let mut public = [4; 65];
        for (o, x) in public[1..].as_chunks_mut::<32>().0.iter_mut().zip(Point::base().times(secret).affine()) {
            *o = x.bytes();
        }
        Some(SigningKey { secret, public })
    }

    pub fn bytes(&self) -> [u8; 32] {
        self.secret.bytes()
    }

    /// 4, x, y: the uncompressed form.
    pub fn public(&self) -> &[u8; 65] {
        &self.public
    }

    /// The signature (r, s) of the SHA-256 of a message; the same message gives the same signature.
    #[must_use]
    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        let z = Num::<N>::reduced(&sha256(message));
        let mut nonces = Nonces::new(&self.bytes(), &z.bytes());
        loop {
            let Some(k) = Num::<N>::of(&nonces.next()).filter(|k| !k.is_zero()) else { continue };
            let r = Num::<N>::reduced(&Point::base().times(k).affine()[0].bytes());
            let s = k.invert() * (z + r * self.secret);
            if !r.is_zero() && !s.is_zero() {
                let mut o = [0; 64];
                o[..32].copy_from_slice(&r.bytes());
                o[32..].copy_from_slice(&s.bytes());
                return o;
            }
        }
    }
}

impl Default for SigningKey {
    fn default() -> Self {
        SigningKey::new()
    }
}

/// Whether (r, s) is a signature of the SHA-256 of `message` by the owner of `public` (4, x, y). `false` too if `public` is no point.
#[must_use]
pub fn p256_verify(public: &[u8; 65], message: &[u8], signature: &[u8; 64]) -> bool {
    let half = |i: usize| Num::<N>::of(signature[i..i + 32].try_into().expect("32 bytes")).filter(|x| !x.is_zero());
    let (Some(q), Some(r), Some(s)) = (Point::of(public), half(0), half(32)) else { return false };
    let w = s.invert();
    let z = Num::<N>::reduced(&sha256(message));
    let p = Point::base().times(z * w).add(q.times(r * w), Num::reduced(&B));
    !p.z.is_zero() && Num::<N>::reduced(&p.affine()[0].bytes()).is(r)
}

#[cfg(test)]
mod tests;
