//! AES-128, encryption only. Without the instructions of the processor the S-box is computed (the inverse in GF(2^8)) and not looked
//! up: slow, about 10 MB/s, but in constant time.

const EACH: u128 = 0x01010101_01010101_01010101_01010101;

/// Sixteen products in GF(2^8), one in each byte.
fn times(mut a: u128, b: u128) -> u128 {
    let mut o = 0;
    for i in 0..8 {
        let bit = b >> i & EACH;
        o ^= a & (bit << 8).wrapping_sub(bit);
        a = double(a);
    }
    o
}

fn double(a: u128) -> u128 {
    let high = a >> 7 & EACH;
    (a & (EACH * 0x7f)) << 1 ^ high ^ high << 1 ^ high << 3 ^ high << 4
}

/// The S-box on every byte.
fn substitute(x: u128) -> u128 {
    let square = |a: u128| times(a, a);
    let x2 = square(x);
    let x3 = times(x2, x);
    let x12 = square(square(x3));
    let x240 = square(square(square(square(times(x12, x3)))));
    let i = times(times(x240, x12), x2);
    let turned = |n: u32| (i & (EACH * (0xff >> n))) << n | i >> (8 - n) & (EACH * (0xff >> (8 - n)));
    i ^ turned(1) ^ turned(2) ^ turned(3) ^ turned(4) ^ (EACH * 0x63)
}

fn shift_rows(x: u128) -> u128 {
    let b = x.to_le_bytes();
    u128::from_le_bytes(std::array::from_fn(|i| b[(i + 4 * (i % 4)) % 16]))
}

fn mix_columns(x: u128) -> u128 {
    // every column turned by n bytes
    let turned = |n: u32| {
        let low = u32::MAX >> (8 * n);
        let each = |w: u32| w as u128 * 0x00000001_00000001_00000001_00000001;
        x >> (8 * n) & each(low) | x << (32 - 8 * n) & each(!low)
    };
    double(x ^ turned(1)) ^ turned(1) ^ turned(2) ^ turned(3)
}

/// A key for encryption.
#[derive(Clone)]
pub struct Aes128(pub(crate) [[u8; 16]; 11]);

impl Aes128 {
    pub fn new(key: &[u8; 16]) -> Aes128 {
        let mut keys = [*key; 11];
        let mut w = u128::from_le_bytes(*key);
        let mut constant = 1;
        for k in &mut keys[1..] {
            let t = substitute(w >> 96) as u32;
            // word i becomes the sum of the words up to i and of the changed last one
            w ^= w << 32;
            w ^= w << 64;
            w ^= (t.rotate_right(8) ^ constant) as u128 * 0x00000001_00000001_00000001_00000001;
            constant = double(constant as u128) as u32;
            *k = w.to_le_bytes();
        }
        Aes128(keys)
    }

    /// Whether the processor has instructions for it.
    pub fn fast() -> bool {
        #[cfg(target_arch = "x86_64")]
        return is_x86_feature_detected!("aes") && is_x86_feature_detected!("pclmulqdq") && is_x86_feature_detected!("ssse3");
        #[cfg(not(target_arch = "x86_64"))]
        false
    }

    /// One block.
    #[must_use]
    pub fn encrypt(&self, block: &[u8; 16]) -> [u8; 16] {
        #[cfg(target_arch = "x86_64")]
        if Aes128::fast() {
            // SAFETY: the instructions are there
            return unsafe { ni::encrypt(self, block) };
        }
        self.portable(block)
    }

    pub(crate) fn portable(&self, block: &[u8; 16]) -> [u8; 16] {
        let key = |i: usize| u128::from_le_bytes(self.0[i]);
        let x = (1..10).fold(u128::from_le_bytes(*block) ^ key(0), |x, i| mix_columns(shift_rows(substitute(x))) ^ key(i));
        (shift_rows(substitute(x)) ^ key(10)).to_le_bytes()
    }
}

#[cfg(target_arch = "x86_64")]
pub(crate) mod ni {
    use super::Aes128;
    use std::arch::x86_64::*;

    #[inline]
    #[target_feature(enable = "sse2")]
    pub fn load(b: &[u8; 16]) -> __m128i {
        // SAFETY: 16 bytes are there, no alignment is asked for
        unsafe { _mm_loadu_si128(b.as_ptr().cast()) }
    }

    #[inline]
    #[target_feature(enable = "sse2")]
    pub fn store(b: &mut [u8; 16], x: __m128i) {
        // SAFETY: 16 bytes are there, no alignment is asked for
        unsafe { _mm_storeu_si128(b.as_mut_ptr().cast(), x) }
    }

    #[inline]
    #[target_feature(enable = "aes")]
    pub fn blocks<const N: usize>(k: &Aes128, x: &mut [__m128i; N]) {
        let first = load(&k.0[0]);
        for x in x.iter_mut() {
            *x = _mm_xor_si128(*x, first);
        }
        for k in &k.0[1..10] {
            let k = load(k);
            for x in x.iter_mut() {
                *x = _mm_aesenc_si128(*x, k);
            }
        }
        let last = load(&k.0[10]);
        for x in x.iter_mut() {
            *x = _mm_aesenclast_si128(*x, last);
        }
    }

    #[target_feature(enable = "aes")]
    pub fn encrypt(k: &Aes128, block: &[u8; 16]) -> [u8; 16] {
        let (mut x, mut o) = ([load(block)], [0; 16]);
        blocks(k, &mut x);
        store(&mut o, x[0]);
        o
    }
}

#[cfg(test)]
mod tests;
