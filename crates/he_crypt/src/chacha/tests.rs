use super::*;
use crate::testing::{hex, hexn, rfc8439, Rng};

fn words(key: &str) -> [u32; 8] {
    let b: [u8; 32] = hexn(key);
    std::array::from_fn(|i| u32::from_le_bytes(b[4 * i..4 * i + 4].try_into().unwrap()))
}

/// Every path this computer has.
fn paths() -> Vec<fn(State, &mut [u8])> {
    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("avx2") {
        // SAFETY: AVX2 is there
        return vec![xor, portable, |s, d| unsafe { avx2::xor(s, d) }];
    }
    vec![xor, portable]
}

/// RFC 8439, sections 2.1.1 (as a column) and 2.2.1 (the diagonal 2, 7, 8, 13)
#[test]
fn quarter_rounds() {
    let mut v = [0; 16];
    (v[1], v[5], v[9], v[13]) = (0x11111111, 0x01020304, 0x9b8d6f43, 0x01234567);
    round::<0>(&mut v);
    assert_eq!((v[1], v[5], v[9], v[13]), (0xea2a92f4, 0xcb1cf8ce, 0x4581472e, 0x5881c4bb));
    let mut v = [
        0x879531e0, 0xc5ecf37d, 0x516461b1, 0xc9a62f8a, 0x44c20ef3, 0x3390af7f, 0xd9fc690b, 0x2a5f714c, 0x53372767, 0xb00a5631, 0x974c541a, 0x359e9963,
        0x5c971061, 0x3d631689, 0x2098d9d6, 0x91dbd320,
    ];
    round::<1>(&mut v);
    assert_eq!((v[2], v[7], v[8], v[13]), (0xbdb886dc, 0xcfacafd2, 0xe46bea80, 0xccc07c79));
}

#[test]
fn rfc_blocks() {
    let Some(all) = rfc8439("block") else { return };
    assert_eq!(all.len(), 6);
    for t in &all {
        let s = state(&words(t[0]), t[2].parse().unwrap(), &hexn(t[1]));
        assert_eq!(block(&s), hexn::<64>(t[3]), "{t:?}");
        for xor in paths() {
            let mut d = [0; 64];
            xor(s, &mut d);
            assert_eq!(d, hexn::<64>(t[3]), "{t:?}");
        }
    }
}

#[test]
fn rfc_encryption() {
    let Some(all) = rfc8439("cipher") else { return };
    assert_eq!(all.len(), 4);
    for t in &all {
        for xor in paths() {
            let mut d = hex(t[3]);
            xor(state(&words(t[0]), t[2].parse().unwrap(), &hexn(t[1])), &mut d);
            assert_eq!(d, hex(t[4]), "{t:?}");
        }
    }
}

#[test]
fn rfc_one_time_keys() {
    let Some(all) = rfc8439("key") else { return };
    assert_eq!(all.len(), 4);
    for t in &all {
        assert_eq!(block(&state(&words(t[0]), 0, &hexn(t[1])))[..32], hexn::<32>(t[2]), "{t:?}");
    }
}

/// All paths against single blocks: every length up to more than two times 512, some up to 1 MB, any place in memory, and the
/// counter running over within the eight blocks. What lies around the data stays as it is.
#[test]
fn paths_agree() {
    let mut rng = Rng(21);
    let large = [4095, 4096, 4097, 65535, 65536, 65537, (1 << 20) - 512, (1 << 20) - 1, 1 << 20];
    for n in (0..=1100).chain(large) {
        let counter = if n % 2 == 0 { u32::MAX - rng.below(20) as u32 } else { rng.next() as u32 };
        let mut s: State = std::array::from_fn(|_| rng.next() as u32);
        s[12] = counter;
        let at = rng.below(33);
        let data = rng.bytes(at + n + 40);
        let mut right = data.clone();
        for (i, d) in right[at..at + n].chunks_mut(64).enumerate() {
            let mut s = s;
            s[12] = counter.wrapping_add(i as u32);
            d.iter_mut().zip(block(&s)).for_each(|(d, k)| *d ^= k);
        }
        for xor in paths() {
            let mut d = data.clone();
            xor(s, &mut d[at..at + n]);
            assert!(d == right, "{n} bytes");
        }
    }
}
