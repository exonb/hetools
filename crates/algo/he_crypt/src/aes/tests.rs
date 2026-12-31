use super::*;
use crate::testing::{hexn, Rng};

fn both(k: &Aes128, b: &[u8; 16]) -> [u8; 16] {
    let o = k.portable(b);
    assert_eq!(k.encrypt(b), o);
    o
}

/// FIPS 197: the cipher (appendices B and C.1) and the last round key of A.1
#[test]
fn fips197() {
    let k = Aes128::new(&hexn("2b7e151628aed2a6abf7158809cf4f3c"));
    assert_eq!(k.0[10], hexn("d014f9a8c9ee2589e13f0cc8b6630ca6"));
    assert_eq!(both(&k, &hexn("3243f6a8885a308d313198a2e0370734")), hexn("3925841d02dc09fbdc118597196a0b32"));
    let k = Aes128::new(&hexn("000102030405060708090a0b0c0d0e0f"));
    assert_eq!(both(&k, &hexn("00112233445566778899aabbccddeeff")), hexn("69c4e0d86a7b0430d8cdb78070b4c55a"));
}

/// RFC 9001, appendices A.2 and A.3: the masks of the headers
#[test]
fn rfc9001() {
    for (key, sample, mask) in [
        ("9f50449e04a0e810283a1e9933adedd2", "d1b1c98dd7689fb8ec11d242b123dc9b", "437b9aec36"),
        ("c206b8d9b9f0f37644430b490eeaa314", "2cd0991cd25b0aac406a5816b6394100", "2ec0d8356a"),
    ] {
        assert_eq!(both(&Aes128::new(&hexn(key)), &hexn(sample))[..5], hexn::<5>(mask));
    }
}

/// The S-box of every byte by its definition: the inverse is searched for.
#[test]
fn s_box() {
    let product = |a: u8, b: u8| {
        let long = (0..8).filter(|i| b >> i & 1 == 1).fold(0u32, |o, i| o ^ (a as u32) << i);
        (8..16).rev().fold(long, |o, i| if o >> i & 1 == 1 { o ^ 0x11b << (i - 8) } else { o }) as u8
    };
    for x in 0..=255u8 {
        let inverse = (0..=255).find(|y| product(x, *y) == 1).unwrap_or(0);
        let want = (0..5).fold(0x63, |o, n| o ^ inverse.rotate_left(n));
        assert_eq!(substitute(EACH * x as u128), EACH * want as u128, "{x}");
    }
}

#[test]
fn paths() {
    let mut rng = Rng(6);
    for _ in 0..2000 {
        both(&Aes128::new(&rng.array()), &rng.array());
    }
}
