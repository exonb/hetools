//! XSalsa20-Poly1305 with a nonce of 24 bytes and a tag of 16, as in NaCl: its `secretbox`, and its `box` when the key is agreed on by
//! X25519. For protocols that ask for it (CurveZMQ); new ones take [`crate::ChaChaPoly`].
use crate::{poly::Poly, same, x25519};

#[cfg(test)]
mod tests;

type State = [u32; 16];

/// "expa" "nd 3" "2-by" "te k"
const NAME: [u32; 4] = [0x61707865, 0x3320646e, 0x79622d32, 0x6b206574];

fn words<const N: usize>(b: &[u8]) -> [u32; N] {
    std::array::from_fn(|i| u32::from_le_bytes([b[4 * i], b[4 * i + 1], b[4 * i + 2], b[4 * i + 3]]))
}

fn state(k: &[u32; 8], n: [u32; 4]) -> State {
    let ([a, b, c, d, e, f, g, h], [w, x, y, z]) = (*k, NAME);
    [w, a, b, c, d, x, n[0], n[1], n[2], n[3], y, e, f, g, h, z]
}

/// Twenty rounds, without the addition of the start.
#[inline(always)]
fn rounds(mut v: State) -> State {
    // the columns, each from the diagonal on, then the rows
    let mut quarter = |a: usize, b: usize, c: usize, d: usize| {
        v[b] ^= v[a].wrapping_add(v[d]).rotate_left(7);
        v[c] ^= v[b].wrapping_add(v[a]).rotate_left(9);
        v[d] ^= v[c].wrapping_add(v[b]).rotate_left(13);
        v[a] ^= v[d].wrapping_add(v[c]).rotate_left(18);
    };
    for _ in 0..10 {
        for i in 0..4 {
            quarter(5 * i, (5 * i + 4) % 16, (5 * i + 8) % 16, (5 * i + 12) % 16);
        }
        for i in 0..4 {
            let at = |n: usize| 4 * i + (i + n) % 4;
            quarter(at(0), at(1), at(2), at(3));
        }
    }
    v
}

/// HSalsa20: another key, from a key and 16 bytes.
fn derive(key: &[u32; 8], with: &[u8; 16]) -> [u32; 8] {
    let v = rounds(state(key, words(with)));
    [v[0], v[5], v[10], v[15], v[6], v[7], v[8], v[9]]
}

/// The key stream from its block `count` on, onto `data`.
fn xor(key: &[u32; 8], nonce: [u32; 2], mut count: u64, data: &mut [u8]) {
    for d in data.chunks_mut(64) {
        let s = state(key, [nonce[0], nonce[1], count as u32, (count >> 32) as u32]);
        for (d, (v, s)) in d.chunks_mut(4).zip(rounds(s).iter().zip(s)) {
            d.iter_mut().zip(v.wrapping_add(s).to_le_bytes()).for_each(|(d, k)| *d ^= k);
        }
        count += 1;
    }
}

/// A key. Never seal twice with the same nonce.
#[derive(Clone)]
pub struct XSalsaPoly([u32; 8]);

impl XSalsaPoly {
    /// As `secretbox` uses it.
    pub fn new(key: &[u8; 32]) -> XSalsaPoly {
        XSalsaPoly(words(key))
    }

    /// The key of `box`: the same for either side, from its own private and the other's public key. `None`: that is a point of small
    /// order.
    pub fn between(ours: &[u8; 32], theirs: &[u8; 32]) -> Option<XSalsaPoly> {
        let k = x25519(ours, theirs);
        (!same(&k, &[0; 32])).then(|| XSalsaPoly(derive(&words(&k), &[0; 16])))
    }

    /// Key and nonce of the stream, the first 32 bytes of which are the key of the tag; the data comes right after them.
    fn start(&self, nonce: &[u8; 24]) -> ([u32; 8], [u32; 2], [u8; 64]) {
        let (first, last) = nonce.split_first_chunk::<16>().expect("24 bytes");
        let (k, n) = (derive(&self.0, first), words(last));
        let mut b = [0; 64];
        xor(&k, n, 0, &mut b);
        (k, n, b)
    }

    fn apply((k, n, first): &([u32; 8], [u32; 2], [u8; 64]), data: &mut [u8]) {
        let (head, rest) = data.split_at_mut(data.len().min(32));
        head.iter_mut().zip(&first[32..]).for_each(|(d, k)| *d ^= k);
        xor(k, *n, 1, rest);
    }

    fn tag(first: &[u8; 64], sealed: &[u8]) -> [u8; 16] {
        let mut p = Poly::new(first.first_chunk().expect("32 of 64 bytes"));
        let (blocks, rest) = sealed.as_chunks::<16>();
        blocks.iter().for_each(|b| p.block(u128::from_le_bytes(*b), 1));
        if !rest.is_empty() {
            let mut b = [0; 16];
            b[..rest.len()].copy_from_slice(rest);
            b[rest.len()] = 1;
            p.block(u128::from_le_bytes(b), 0);
        }
        p.finish()
    }

    /// Encrypt in place; gives the tag (NaCl writes it before the data).
    #[must_use]
    pub fn seal(&self, nonce: &[u8; 24], data: &mut [u8]) -> [u8; 16] {
        let s = self.start(nonce);
        XSalsaPoly::apply(&s, data);
        XSalsaPoly::tag(&s.2, data)
    }

    /// Check the tag, then decrypt in place. `false`: not sealed with this key and nonce; `data` is as it was.
    #[must_use]
    pub fn open(&self, nonce: &[u8; 24], data: &mut [u8], tag: &[u8; 16]) -> bool {
        let s = self.start(nonce);
        let good = same(&XSalsaPoly::tag(&s.2, data), tag);
        if good {
            XSalsaPoly::apply(&s, data);
        }
        good
    }
}
