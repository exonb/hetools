//! The mask of QUIC's header protection for ChaCha20 (RFC 9001, section 5.4.4). For AES it is one block, [`crate::Aes128::encrypt`].
use crate::chacha;

#[must_use]
pub fn chacha20_mask(key: &[u8; 32], sample: &[u8; 16]) -> [u8; 5] {
    let word = |b: &[u8], i: usize| u32::from_le_bytes([b[4 * i], b[4 * i + 1], b[4 * i + 2], b[4 * i + 3]]);
    let nonce = sample.last_chunk().expect("12 of 16 bytes");
    let stream = chacha::block(&chacha::state(&std::array::from_fn(|i| word(key, i)), word(sample, 0), nonce));
    *stream.first_chunk().expect("5 of 64 bytes")
}

/// RFC 9001, appendix A.5
#[test]
fn rfc9001() {
    use crate::testing::hexn;
    let key = hexn("25a282b9e82f06f21f488917a4fc8f1b73573685608597d0efcb076b0ab7a7a4");
    assert_eq!(chacha20_mask(&key, &hexn("5e5cd55c41f69080575d7999c25a5bfb")), hexn("aefefe7d03"));
}
