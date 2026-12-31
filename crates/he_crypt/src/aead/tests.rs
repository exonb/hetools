use super::*;
use crate::testing::{hex, hexn, rfc8439, Rng};

/// key, nonce, aad, plain, sealed, tag -> whether that is so, and that a refusal leaves the data alone
fn one(t: &[&str]) -> bool {
    let (k, nonce, aad, plain, sealed, tag) = (ChaChaPoly::new(&hexn(t[0])), hexn(t[1]), hex(t[2]), hex(t[3]), hex(t[4]), hexn(t[5]));
    let mut d = plain.clone();
    let good = k.seal(&nonce, &aad, &mut d) == tag && d == sealed;
    d.clone_from(&sealed);
    assert_eq!(k.open(&nonce, &aad, &mut d, &tag), good, "{t:?}");
    assert_eq!(d, if good { plain } else { sealed }, "{t:?}");
    good
}

#[test]
fn rfc() {
    let Some(all) = rfc8439("aead") else { return };
    assert_eq!(all.len(), 2);
    assert!(all.iter().all(|t| one(t)));
}

/// Every length of the data around the sizes of the blocks, and up to 1 MB: opened again, and any other tag refused.
#[test]
fn there_and_back() {
    let mut rng = Rng(31);
    for n in (0..=1100).chain([65535, 65536, 65537, (1 << 20) - 1, 1 << 20]) {
        let (k, nonce) = (ChaChaPoly::new(&rng.array()), rng.array());
        let (aad, plain) = (rng.bytes(n % 40), rng.bytes(n));
        let mut d = plain.clone();
        let tag = k.seal(&nonce, &aad, &mut d);
        assert!(n < 16 || d != plain);
        let sealed = d.clone();
        let mut other = tag;
        other[rng.below(16)] ^= 1 << rng.below(8);
        assert!(!k.open(&nonce, &aad, &mut d, &other) && d == sealed, "{n} bytes");
        assert!(k.open(&nonce, &aad, &mut d, &tag) && d == plain, "{n} bytes");
    }
}

/// Every single bit of key, nonce, aad, data and tag counts, and so do the lengths.
#[test]
fn any_change_is_refused() {
    let mut rng = Rng(32);
    let (key, nonce, aad, mut sealed): ([u8; 32], [u8; 12], _, _) = (rng.array(), rng.array(), rng.bytes(13), rng.bytes(37));
    let tag = ChaChaPoly::new(&key).seal(&nonce, &aad, &mut sealed);
    let whole = [&key[..], &nonce, &aad, &sealed, &tag].concat();
    let open = |w: &[u8]| {
        let mut d = w[57..94].to_vec();
        let ok = ChaChaPoly::new(w[..32].try_into().unwrap()).open(w[32..44].try_into().unwrap(), &w[44..57], &mut d, w[94..].try_into().unwrap());
        assert!(ok || d == w[57..94]);
        ok
    };
    assert!(open(&whole));
    for bit in 0..8 * whole.len() {
        let mut w = whole.clone();
        w[bit / 8] ^= 1 << (bit % 8);
        assert!(!open(&w), "bit {bit}");
    }
    let k = ChaChaPoly::new(&key);
    let both = [&aad[..], &sealed].concat();
    for cut in (0..=both.len()).filter(|c| *c != aad.len()) {
        assert!(!k.open(&nonce, &both[..cut], &mut both[cut..].to_vec(), &tag), "aad of {cut}");
    }
    // zeros that the filling up would add anyway
    assert!(!k.open(&nonce, &[&aad[..], &[0]].concat(), &mut sealed.clone(), &tag));
    assert!(!k.open(&nonce, &aad, &mut [&sealed[..], &[0]].concat(), &tag));
    for n in 0..sealed.len() {
        assert!(!k.open(&nonce, &aad, &mut sealed[..n].to_vec(), &tag), "cut to {n}");
    }
}
