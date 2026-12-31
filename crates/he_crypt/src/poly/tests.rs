use super::*;
use crate::testing::{hex, hexn, rfc8439, Big, Rng};

const CLAMP: u128 = 0x0ffffffc_0ffffffc_0ffffffc_0fffffff;

fn p() -> Big {
    Big::two_to(130).sub(&Big::from(5))
}

fn number(h: u128, top: u64) -> Big {
    Big::from(top as u128).mul(&Big::two_to(128)).add(&Big::from(h))
}

/// Poly1305 of any length (the AEAD only has whole blocks).
fn mac(key: &[u8; 32], data: &[u8]) -> [u8; 16] {
    let mut p = Poly::new(key);
    let (blocks, rest) = data.as_chunks::<16>();
    blocks.iter().for_each(|b| p.block(u128::from_le_bytes(*b), 1));
    if !rest.is_empty() {
        p.block(rest.iter().rev().fold(1, |m, x| m << 8 | *x as u128), 0);
    }
    p.finish()
}

/// The same as RFC 8439, section 2.5.1 has it.
fn slow(key: &[u8; 32], data: &[u8]) -> [u8; 16] {
    let half = |i: usize| u128::from_le_bytes(key[i..i + 16].try_into().unwrap());
    let r = Big::from(half(0) & CLAMP);
    let h = data.chunks(16).fold(Big::from(0), |h, b| h.add(&Big::of(&[b, &[1]].concat())).mul(&r).rem(&p()));
    h.add(&Big::from(half(16))).rem(&Big::two_to(128)).bytes()
}

#[test]
fn rfc() {
    let Some(all) = rfc8439("mac") else { return };
    assert_eq!(all.len(), 12);
    for t in &all {
        let (key, data, tag) = (hexn(t[0]), hex(t[1]), hexn(t[2]));
        assert_eq!(mac(&key, &data), tag, "{t:?}");
        assert_eq!(slow(&key, &data), tag, "{t:?}");
    }
}

/// One block from any accumulator the code can hold: right mod p, and `top` stays within its bound.
#[test]
fn one_block() {
    let mut rng = Rng(11);
    let edges = [0, 1, 4, 5, 6, u64::MAX as u128, 1 << 64, 1 << 127, u128::MAX - 5, u128::MAX - 4, u128::MAX - 1, u128::MAX];
    let rs = [0, 1, 2, CLAMP, CLAMP - 3, 0x0ffffffc_0ffffffc << 64, 0x0ffffffc_0fffffff, 4 << 64, 1 << 64 | 1];
    let one = |r: u128, h: u128, top: u64, m: u128, hi: u64| {
        let r = r & CLAMP;
        let mut x = Poly { r: [r as u64, (r >> 64) as u64], s: 0, h, top };
        x.block(m, hi);
        assert!(x.top <= 4);
        let right = number(h, top).add(&number(m, hi)).mul(&Big::from(r)).rem(&p());
        assert_eq!(number(x.h, x.top).rem(&p()), right, "r {r:x} h {top:x} {h:x} m {hi:x} {m:x}");
    };
    for r in rs {
        for h in edges {
            for m in edges {
                for top in [0, 3, 4] {
                    one(r, h, top, m, 1);
                }
            }
        }
    }
    for _ in 0..5000 {
        one(rng.wide(), rng.wide(), rng.below(5) as u64, rng.wide(), rng.below(2) as u64);
    }
}

/// The last reduction, for accumulators around 0, p, 2^130 and the largest one, and s at its extremes.
#[test]
fn last_step() {
    let mut rng = Rng(12);
    let mut around = Vec::new();
    for d in 0..12u128 {
        around.extend([(d, 0), (u128::MAX - d, 0), (d, 1), (d, 3), (u128::MAX - d, 3), (d, 4), (u128::MAX - d, 4)]);
    }
    around.extend((0..1000).map(|_| (rng.wide(), rng.below(5) as u64)));
    for (h, top) in around {
        for s in [0, 1, 1 << 127, u128::MAX, rng.wide()] {
            let tag = Poly { r: [0, 0], s, h, top }.finish();
            assert_eq!(tag, number(h, top).rem(&p()).add(&Big::from(s)).rem(&Big::two_to(128)).bytes(), "{top:x} {h:x} + {s:x}");
        }
    }
}

#[test]
fn whole_messages() {
    let mut rng = Rng(13);
    // r and s of all ones or zeros, blocks of all ones or zeros
    for (r, s) in [(0, 0), (0, 255), (255, 0), (255, 255)] {
        let key: [u8; 32] = std::array::from_fn(|i| if i < 16 { r } else { s });
        for fill in [0, 255] {
            for n in 0..=100 {
                let data = vec![fill; n];
                assert_eq!(mac(&key, &data), slow(&key, &data), "{n} times {fill}");
            }
        }
    }
    for _ in 0..500 {
        let n = rng.below(200);
        let (key, data) = (rng.array(), rng.bytes(n));
        assert_eq!(mac(&key, &data), slow(&key, &data), "{n} bytes");
    }
}

#[test]
fn filled_up() {
    let mut rng = Rng(14);
    for n in 0..70usize {
        let (key, mut data) = (rng.array(), rng.bytes(n));
        let mut p = Poly::new(&key);
        p.padded(&data);
        data.resize(n.next_multiple_of(16), 0);
        assert_eq!(p.finish(), slow(&key, &data), "{n} bytes");
    }
}
