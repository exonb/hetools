//! MD5 (RFC 1321) of a byte stream, for file identities that other tools check (`md5sum`). Not for security.

const S: [u32; 64] = [
    7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4,
    11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
];

const T: [u32; 64] = [
    0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1,
    0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453,
    0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942,
    0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05,
    0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d,
    0x85845dd1, 0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
];

/// Streaming MD5: `update` any number of times, then `hex` / `digest`.
#[derive(Clone)]
pub struct Md5 {
    st: [u32; 4],
    buf: [u8; 64],
    nbuf: usize,
    len: u64,
}

impl Default for Md5 {
    fn default() -> Self {
        Md5 { st: [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476], buf: [0; 64], nbuf: 0, len: 0 }
    }
}

impl Md5 {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn update(&mut self, mut b: &[u8]) {
        self.len = self.len.wrapping_add(b.len() as u64);
        if self.nbuf > 0 {
            let n = (64 - self.nbuf).min(b.len());
            self.buf[self.nbuf..self.nbuf + n].copy_from_slice(&b[..n]);
            self.nbuf += n;
            b = &b[n..];
            if self.nbuf < 64 {
                return;
            }
            let blk = self.buf;
            self.block(&blk);
            self.nbuf = 0;
        }
        let mut c = b.chunks_exact(64);
        for blk in &mut c {
            self.block(blk.try_into().unwrap());
        }
        let r = c.remainder();
        self.buf[..r.len()].copy_from_slice(r);
        self.nbuf = r.len();
    }

    fn block(&mut self, blk: &[u8; 64]) {
        let m: [u32; 16] = std::array::from_fn(|i| u32::from_le_bytes(blk[4 * i..4 * i + 4].try_into().unwrap()));
        let [mut a, mut b, mut c, mut d] = self.st;
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let x = a.wrapping_add(f).wrapping_add(T[i]).wrapping_add(m[g]).rotate_left(S[i]);
            (a, d, c) = (d, c, b);
            b = b.wrapping_add(x);
        }
        for (s, v) in self.st.iter_mut().zip([a, b, c, d]) {
            *s = s.wrapping_add(v);
        }
    }

    pub fn digest(mut self) -> [u8; 16] {
        let bits = self.len.wrapping_mul(8);
        self.update(&[0x80]);
        while self.nbuf != 56 {
            self.update(&[0]);
        }
        self.update(&bits.to_le_bytes());
        let mut o = [0u8; 16];
        for (i, s) in self.st.iter().enumerate() {
            o[4 * i..4 * i + 4].copy_from_slice(&s.to_le_bytes());
        }
        o
    }

    /// lower-case hex, as `md5sum` prints it
    pub fn hex(self) -> String {
        self.digest().iter().map(|b| format!("{b:02x}")).collect()
    }
}

/// MD5 of one buffer, lower-case hex.
pub fn md5_hex(b: &[u8]) -> String {
    let mut h = Md5::new();
    h.update(b);
    h.hex()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rfc1321() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(md5_hex(b"12345678901234567890123456789012345678901234567890123456789012345678901234567890"), "57edf4a22be3c955ac49da2e2107b67a");
        let mut h = Md5::new();
        for c in b"message digest".chunks(3) {
            h.update(c);
        }
        assert_eq!(h.hex(), "f96b697d7cb7938d525a2f31aaf161d0");
    }
}
