//! CRC-32C (Castagnoli): finds what went wrong on the way, not what somebody changed on purpose.

const POLY: u32 = 0x82f6_3b78;
const TABLES: [[u32; 256]; 8] = tables();

const fn tables() -> [[u32; 256]; 8] {
    let mut t = [[0; 256]; 8];
    let mut i = 0;
    while i < 256 {
        let (mut c, mut k) = (i as u32, 0);
        while k < 8 {
            c = c >> 1 ^ if c & 1 == 1 { POLY } else { 0 };
            k += 1;
        }
        t[0][i] = c;
        i += 1;
    }
    let mut n = 1;
    while n < 8 {
        let mut i = 0;
        while i < 256 {
            t[n][i] = t[n - 1][i] >> 8 ^ t[0][(t[n - 1][i] & 0xff) as usize];
            i += 1;
        }
        n += 1;
    }
    t
}

pub fn crc32c(d: &[u8]) -> u32 {
    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("sse4.2") {
        // SAFETY: the instructions are there
        return !unsafe { fast(!0, d) };
    }
    !slow(!0, d)
}

fn slow(mut c: u32, d: &[u8]) -> u32 {
    let (words, rest) = d.as_chunks::<8>();
    for w in words {
        let x = u64::from_le_bytes(*w) ^ c as u64;
        c = (0..8).fold(0, |c, i| c ^ TABLES[7 - i][(x >> (8 * i) & 0xff) as usize]);
    }
    rest.iter().fold(c, |c, b| c >> 8 ^ TABLES[0][((c ^ *b as u32) & 0xff) as usize])
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse4.2")]
fn fast(c: u32, d: &[u8]) -> u32 {
    use std::arch::x86_64::{_mm_crc32_u64, _mm_crc32_u8};
    let (words, rest) = d.as_chunks::<8>();
    let c = words.iter().fold(c as u64, |c, w| _mm_crc32_u64(c, u64::from_le_bytes(*w))) as u32;
    rest.iter().fold(c, |c, b| _mm_crc32_u8(c, *b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_and_both_ways() {
        assert_eq!(crc32c(b"123456789"), 0xe306_9283);
        let d: Vec<u8> = (0..999u32).map(|i| (i * i >> 3) as u8).collect();
        assert!((0..d.len()).all(|n| crc32c(&d[n..]) == !slow(!0, &d[n..])));
    }
}
