//! HKDF with SHA-256 (RFC 5869).
use he_hash::hmac_sha256;

/// A key from `secret`, which need not be uniform.
#[must_use]
pub fn hkdf_extract(salt: &[u8], secret: &[u8]) -> [u8; 32] {
    hmac_sha256(salt, secret)
}

/// Fill `out`, at most 255 * 32 bytes, from a uniform `key`; another `info` gives independent bytes.
pub fn hkdf_expand(key: &[u8; 32], info: &[u8], out: &mut [u8]) {
    assert!(out.len() <= 255 * 32, "too much for one key");
    let mut block = Vec::new();
    for (n, o) in (1..=255u8).zip(out.chunks_mut(32)) {
        block = hmac_sha256(key, &[&block, info, &[n]].concat()).to_vec();
        o.copy_from_slice(&block[..o.len()]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::hex;

    /// RFC 5869, appendices A.1 to A.3
    #[test]
    fn rfc5869() {
        let one = |secret: &str, salt: &str, info: &str, key: &str, want: &str| {
            let k = hkdf_extract(&hex(salt), &hex(secret));
            assert_eq!(k.to_vec(), hex(key));
            let mut o = vec![0; want.len() / 2];
            hkdf_expand(&k, &hex(info), &mut o);
            assert_eq!(o, hex(want));
        };
        let up = |from: u8, to: u8| (from..=to).map(|b| format!("{b:02x}")).collect::<String>();
        one(
            &"0b".repeat(22),
            &up(0, 12),
            &up(0xf0, 0xf9),
            "077709362c2e32df0ddc3f0dc47bba6390b6c73bb50f9c3122ec844ad7c2b3e5",
            "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865",
        );
        one(
            &up(0, 0x4f),
            &up(0x60, 0xaf),
            &up(0xb0, 0xff),
            "06a6b88c5853361a06104c9ceb35b45cef760014904671014a193f40c15fc244",
            "b11e398dc80327a1c8e7f78c596a49344f012eda2d4efad8a050cc4c19afa97c59045a99cac7827271cb41c65e590e09da3275600c2f09b8367793a9aca3db71\
             cc30c58179ec3e87c14c01d5c1f3434f1d87",
        );
        one(
            &"0b".repeat(22),
            "-",
            "-",
            "19ef24a32c717b167f33a91d6f648bdf96596776afdb6377ac434c1c293ccb04",
            "8da4e775a563c18f715f802a063c5a31b8a11f5c5ee1879ec3454e5f3c738d2d9d201395faa4b61a96c8",
        );
    }

    /// The most that is allowed, and that a shorter output is the beginning of a longer one.
    #[test]
    fn lengths() {
        let mut long = vec![0; 255 * 32];
        hkdf_expand(&[7; 32], b"x", &mut long);
        for n in 0..100 {
            let mut o = vec![0; n];
            hkdf_expand(&[7; 32], b"x", &mut o);
            assert_eq!(o, long[..n]);
        }
        assert_ne!(long[..32], long[32..64]);
    }
}
