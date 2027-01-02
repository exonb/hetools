//! BLAKE3 of a whole message, 32 bytes, without key: to name contents as others do. Portable, about as fast as an MD5.

const IV: [u32; 8] = [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];
const ORDER: [usize; 16] = [2, 6, 3, 10, 7, 0, 4, 13, 1, 11, 12, 5, 9, 14, 15, 8];
const CHUNK: usize = 1024;
const START: u32 = 1;
const END: u32 = 2;
const PARENT: u32 = 4;
const ROOT: u32 = 8;

fn mix(v: &mut [u32; 16], [a, b, c, d]: [usize; 4], x: u32, y: u32) {
    for (m, r, s) in [(x, 16, 12), (y, 8, 7)] {
        v[a] = v[a].wrapping_add(v[b]).wrapping_add(m);
        v[d] = (v[d] ^ v[a]).rotate_right(r);
        v[c] = v[c].wrapping_add(v[d]);
        v[b] = (v[b] ^ v[c]).rotate_right(s);
    }
}

fn compress(h: &[u32; 8], mut m: [u32; 16], counter: u64, len: usize, flags: u32) -> [u32; 8] {
    let mut v = [0; 16];
    v[..8].copy_from_slice(h);
    v[8..12].copy_from_slice(&IV[..4]);
    v[12..].copy_from_slice(&[counter as u32, (counter >> 32) as u32, len as u32, flags]);
    for round in 0..7 {
        if round > 0 {
            m = ORDER.map(|i| m[i]);
        }
        for i in 0..4 {
            mix(&mut v, [i, 4 + i, 8 + i, 12 + i], m[2 * i], m[2 * i + 1]);
        }
        for i in 0..4 {
            mix(&mut v, [i, 4 + (i + 1) % 4, 8 + (i + 2) % 4, 12 + (i + 3) % 4], m[8 + 2 * i], m[9 + 2 * i]);
        }
    }
    std::array::from_fn(|i| v[i] ^ v[i + 8])
}

/// `root`: [`ROOT`] if there is nothing but this chunk.
fn chunk(d: &[u8], n: u64, root: u32) -> [u32; 8] {
    let last = d.len().saturating_sub(1) / 64;
    (0..=last).fold(IV, |h, i| {
        let b = &d[64 * i..d.len().min(64 * i + 64)];
        let mut whole = [0; 64];
        whole[..b.len()].copy_from_slice(b);
        let words = std::array::from_fn(|k| u32::from_le_bytes(whole.as_chunks::<4>().0[k]));
        compress(&h, words, n, b.len(), if i == 0 { START } else { 0 } | if i == last { END | root } else { 0 })
    })
}

/// The tree over `d`, whose first chunk is the `n`-th: at the left as many chunks as the greatest power of two that leaves something.
fn tree(d: &[u8], n: u64, root: u32) -> [u32; 8] {
    if d.len() <= CHUNK {
        return chunk(d, n, root);
    }
    let left = 1usize << ((d.len() - 1) / CHUNK).ilog2();
    let (a, b) = d.split_at(left * CHUNK);
    let mut m = [0; 16];
    m[..8].copy_from_slice(&tree(a, n, 0));
    m[8..].copy_from_slice(&tree(b, n + left as u64, 0));
    compress(&IV, m, 0, 64, PARENT | root)
}

pub fn blake3(d: &[u8]) -> [u8; 32] {
    let mut o = [0; 32];
    for (o, h) in o.as_chunks_mut::<4>().0.iter_mut().zip(tree(d, 0, ROOT)) {
        *o = h.to_le_bytes();
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Against the first authors' own implementation.
    #[test]
    fn vectors() {
        let d: Vec<u8> = (0..102_400).map(|i| (i % 251) as u8).collect();
        for (n, h) in [
            (0, "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262"),
            (1, "2d3adedff11b61f14c886e35afa036736dcd87a74d27b5c1510225d0f592e213"),
            (64, "4eed7141ea4a5cd4b788606bd23f46e212af9cacebacdc7d1f4c6dc7f2511b98"),
            (65, "de1e5fa0be70df6d2be8fffd0e99ceaa8eb6e8c93a63f2d8d1c30ecb6b263dee"),
            (1024, "42214739f095a406f3fc83deb889744ac00df831c10daa55189b5d121c855af7"),
            (1025, "d00278ae47eb27b34faecf67b4fe263f82d5412916c1ffd97c8cb7fb814b8444"),
            (3072, "b98cb0ff3623be03326b373de6b9095218513e64f1ee2edd2525c7ad1e5cffd2"),
            (5000, "ee78d92070de3df1c57c37002abf0a6b1a6589acdeef4d8ffac7cf3d9e8f2836"),
            (102_400, "bc3e3d41a1146b069abffad3c0d44860cf664390afce4d9661f7902e7943e085"),
        ] {
            assert_eq!(blake3(&d[..n]).iter().map(|x| format!("{x:02x}")).collect::<String>(), h, "{n}");
        }
    }
}
