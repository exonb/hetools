//! XXH32 and XXH64 with seed 0, from the published xxHash specification: the checksums of LZ4 and Zstandard frames.

const P32: [u32; 5] = [0x9E3779B1, 0x85EBCA77, 0xC2B2AE3D, 0x27D4EB2F, 0x165667B1];
const P64: [u64; 5] = [0x9E3779B185EBCA87, 0xC2B2AE3D27D4EB4F, 0x165667B19E3779F9, 0x85EBCA77C2B2AE63, 0x27D4EB2F165667C5];

pub(crate) fn xxh32(b: &[u8]) -> u32 {
    let round = |a: u32, x: u32| a.wrapping_add(x.wrapping_mul(P32[1])).rotate_left(13).wrapping_mul(P32[0]);
    let (stripes, rest) = b.as_chunks::<16>();
    let mut h = P32[4];
    if !stripes.is_empty() {
        let mut v = [P32[0].wrapping_add(P32[1]), P32[1], 0, 0u32.wrapping_sub(P32[0])];
        for s in stripes {
            for (a, x) in v.iter_mut().zip(s.as_chunks::<4>().0) {
                *a = round(*a, u32::from_le_bytes(*x));
            }
        }
        h = v.iter().zip([1, 7, 12, 18]).fold(0u32, |h, (a, r)| h.wrapping_add(a.rotate_left(r)));
    }
    h = h.wrapping_add(b.len() as u32);
    let (words, tail) = rest.as_chunks::<4>();
    for w in words {
        h = h.wrapping_add(u32::from_le_bytes(*w).wrapping_mul(P32[2])).rotate_left(17).wrapping_mul(P32[3]);
    }
    for &x in tail {
        h = h.wrapping_add((x as u32).wrapping_mul(P32[4])).rotate_left(11).wrapping_mul(P32[0]);
    }
    h = (h ^ (h >> 15)).wrapping_mul(P32[1]);
    h = (h ^ (h >> 13)).wrapping_mul(P32[2]);
    h ^ (h >> 16)
}

pub(crate) fn xxh64(b: &[u8]) -> u64 {
    let round = |a: u64, x: u64| a.wrapping_add(x.wrapping_mul(P64[1])).rotate_left(31).wrapping_mul(P64[0]);
    let (stripes, rest) = b.as_chunks::<32>();
    let mut h = P64[4];
    if !stripes.is_empty() {
        let mut v = [P64[0].wrapping_add(P64[1]), P64[1], 0, 0u64.wrapping_sub(P64[0])];
        for s in stripes {
            for (a, x) in v.iter_mut().zip(s.as_chunks::<8>().0) {
                *a = round(*a, u64::from_le_bytes(*x));
            }
        }
        h = v.iter().zip([1, 7, 12, 18]).fold(0u64, |h, (a, r)| h.wrapping_add(a.rotate_left(r)));
        for a in v {
            h = (h ^ round(0, a)).wrapping_mul(P64[0]).wrapping_add(P64[3]);
        }
    }
    h = h.wrapping_add(b.len() as u64);
    let (words, tail) = rest.as_chunks::<8>();
    for w in words {
        h = (h ^ round(0, u64::from_le_bytes(*w))).rotate_left(27).wrapping_mul(P64[0]).wrapping_add(P64[3]);
    }
    let (half, tail) = tail.as_chunks::<4>();
    for w in half {
        h = (h ^ (u32::from_le_bytes(*w) as u64).wrapping_mul(P64[0])).rotate_left(23).wrapping_mul(P64[1]).wrapping_add(P64[2]);
    }
    for &x in tail {
        h = (h ^ (x as u64).wrapping_mul(P64[4])).rotate_left(11).wrapping_mul(P64[0]);
    }
    h = (h ^ (h >> 33)).wrapping_mul(P64[1]);
    h = (h ^ (h >> 29)).wrapping_mul(P64[2]);
    h ^ (h >> 32)
}

#[cfg(test)]
#[test]
fn known_values() {
    assert_eq!((xxh32(b""), xxh32(b"abc")), (0x02cc5d05, 0x32d153ff));
    assert_eq!((xxh64(b""), xxh64(b"abc")), (0xef46db3751d8e999, 0x44bc2cf5ad770999));
}
