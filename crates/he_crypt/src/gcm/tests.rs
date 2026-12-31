use super::*;
use crate::testing::{hex, hexn, named, Rng};

/// All ways, there and back; key, nonce, aad, plain, sealed, tag.
fn one(t: [&str; 6]) {
    let (k, nonce, aad, plain, sealed, tag) = (AesGcm::new(&hexn(t[0])), hexn(t[1]), hex(t[2]), hex(t[3]), hex(t[4]), hexn(t[5]));
    for &way in Way::all() {
        let mut d = plain.clone();
        assert_eq!((k.seal_by(&nonce, &aad, &mut d, way), &d), (tag, &sealed));
        assert!(k.open_by(&nonce, &aad, &mut d, &tag, way) && d == plain);
    }
}

/// RFC 9001, appendix A.3: the first packet of a server. The nonce is the iv with the packet number 1.
#[test]
fn rfc9001() {
    let Some(t) = named("rfc9001.txt") else { return };
    one([0, 1, 2, 3, 4, 5].map(|i| t[&format!("GCM_{i}")].as_str()));
}

/// All ways give the same bytes for all lengths around the sizes of the blocks; any other bit is refused.
#[test]
fn paths() {
    let mut rng = Rng(7);
    for n in (0..=400).chain([511, 512, 513, 1200, 4095, 4096, 16401]) {
        let (k, nonce, aad, plain) = (AesGcm::new(&rng.array()), rng.array(), rng.bytes((n * 7) % 300), rng.bytes(n));
        let mut a = plain.clone();
        let tag = k.seal_by(&nonce, &aad, &mut a, Way::Portable);
        for &way in &Way::all()[1..] {
        let mut b = plain.clone();
        assert_eq!(k.seal_by(&nonce, &aad, &mut b, way), tag, "{n} bytes, {way:?}");
        assert!(a == b, "{n} bytes");
        let mut wrong = tag;
        wrong[rng.below(16)] ^= 1 << rng.below(8);
        assert!(!k.open_by(&nonce, &aad, &mut b, &wrong, way) && a == b);
        if n > 0 {
            let (i, bit) = (rng.below(n), 1 << rng.below(8));
            b[i] ^= bit;
            assert!(!k.open_by(&nonce, &aad, &mut b, &tag, way));
            b[i] ^= bit;
        }
        assert!(k.open_by(&nonce, &aad, &mut b, &tag, way) && b == plain);
        }
    }
}
