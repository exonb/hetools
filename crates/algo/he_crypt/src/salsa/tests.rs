use super::*;
use crate::testing::{hex, hexn, Rng};

fn bytes(k: [u32; 8]) -> Vec<u8> {
    k.iter().flat_map(|w| w.to_le_bytes()).collect()
}

/// NaCl's tests core1, core2 (the key of the box, then the first key of its stream) and box.
#[test]
fn nacl() {
    let (alice, bob) = (hexn("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a"), hexn("de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f"));
    let nonce: [u8; 24] = hexn("69696ee955b62b73cd62bda875fc73d68219e0036b7a0b37");
    let shared = x25519(&alice, &bob);
    assert_eq!(shared[..], hex("4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742"));
    let k = XSalsaPoly::between(&alice, &bob).unwrap();
    assert_eq!(bytes(k.0), hex("1b27556473e985d462cd51197a9a46c76009549eac6474f206c4ee0844f68389"));
    assert_eq!(bytes(k.start(&nonce).0), hex("dc908dda0b9344a953629b733820778880f3ceb421bb61b91cbd4c3e66256ce4"));
    let plain = hex("be075fc53c81f2d5cf141316ebeb0c7b5228c52a4c62cbd44b66849b64244ffce5ecbaaf33bd751a1ac728d45e6c61296cdc3c01233561\
        f41db66cce314adb310e3be8250c46f06dceea3a7fa1348057e2f6556ad6b1318a024a838f21af1fde048977eb48f59ffd4924ca1c6090\
        2e52f0a089bc76897040e082f937763848645e0705");
    let mut d = plain.clone();
    let tag = k.seal(&nonce, &mut d);
    assert_eq!([&tag[..], &d].concat(), hex("f3ffc7703f9400e52a7dfb4b3d3305d98e993b9f48681273c29650ba32fc76ce48332ea7164d96a4476fb8c531a1186ac0dfc17c98dce8\
        7b4da7f011ec48c97271d2c20f9b928fe2270d6fb863d51738b48eeee314a7cc8ab932164548e526ae90224368517acfeabd6bb3732bc0\
        e9da99832b61ca01b6de56244a9e88d5f9b37973f622a43d14a6599b1f654cb45a74e355a5"));
    assert!(k.open(&nonce, &mut d, &tag) && d == plain);
    // a point of small order
    assert!(XSalsaPoly::between(&alice, &hexn("e0eb7a7c3b41b8ae1656e3faf19fc46ada098deb9c32b1fd866205165f49b800")).is_none());
}

/// Every length around the sizes of the blocks: opened again; any other bit is refused, and leaves the data alone.
#[test]
fn there_and_back() {
    let mut rng = Rng(77);
    for n in (0..=300).chain([65535, 65536, 65537]) {
        let (key, nonce) = (rng.array(), rng.array());
        let k = XSalsaPoly::new(&key);
        let plain = rng.bytes(n);
        let mut d = plain.clone();
        let tag = k.seal(&nonce, &mut d);
        let sealed = d.clone();
        for _ in 0..8 {
            let (mut key, mut nonce, mut tag) = (key, nonce, tag);
            let bit = 1 << rng.below(8);
            match rng.below(if n > 0 { 4 } else { 3 }) {
                0 => key[rng.below(32)] ^= bit,
                1 => nonce[rng.below(24)] ^= bit,
                2 => tag[rng.below(16)] ^= bit,
                _ => d[rng.below(n)] ^= bit,
            }
            let before = d.clone();
            assert!(!XSalsaPoly::new(&key).open(&nonce, &mut d, &tag) && d == before, "{n} bytes");
            d.clone_from(&sealed);
        }
        assert!(k.open(&nonce, &mut d, &tag) && d == plain, "{n} bytes");
    }
}
