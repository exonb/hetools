//! Generated inputs for the tests of the formats.
use crate::Level;
use std::io;

pub(crate) const LEVELS: [Level; 4] = [Level::Fastest, Level::Fast, Level::Default, Level::Best];

/// a small fixed random number generator (splitmix64)
pub(crate) struct Rng(pub u64);
impl Rng {
    pub(crate) fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let mut x = self.0;
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
        x ^ (x >> 31)
    }
    pub(crate) fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// `n` bytes of words, common ones more often
pub(crate) fn text(n: usize) -> Vec<u8> {
    let mut r = Rng(n as u64);
    let words: Vec<Vec<u8>> = (0..500).map(|_| (0..2 + r.below(8)).map(|_| b'a' + (r.below(26) * r.below(26) / 26) as u8).collect()).collect();
    let mut o = Vec::with_capacity(n + 16);
    while o.len() < n {
        let w = r.below(500) * r.below(500) / 500;
        o.extend_from_slice(&words[w]);
        o.push(if r.below(12) == 0 { b'\n' } else { b' ' });
    }
    o.truncate(n);
    o
}

/// text, random bytes, runs, a table of numbers, few symbols, parts of all of them; from nothing to a few hundred thousand bytes
pub(crate) fn all() -> Vec<Vec<u8>> {
    let mut r = Rng(7);
    let mut v: Vec<Vec<u8>> = (0..40).chain([63, 64, 65, 255, 256, 257, 1023, 65535, 65536, 65537, 131071, 131072, 131073]).map(text).collect();
    v.extend((0..20).chain([255, 1000, 65536, 140_000]).map(|n| (0..n).map(|_| r.next() as u8).collect()));
    v.extend((1..20).chain([255, 270, 1000, 65536, 131072, 300_001]).map(|n| vec![b'x'; n]));
    v.push((0..60_000u32).flat_map(|i| (i * 7 + i % 13).to_le_bytes()).collect());
    v.push((0..150_000).map(|_| b"ACGT"[r.below(4)]).collect());
    v.push((0..100_000).map(|_| (r.below(16) * r.below(16) * r.below(2)) as u8).collect());
    let mut mix = Vec::new();
    while mix.len() < 500_000 {
        let s = v[r.below(v.len())].clone();
        let at = r.below(s.len() + 1);
        mix.extend_from_slice(&s[at..(at + r.below(70_000)).min(s.len())]);
        mix.resize(mix.len() + r.below(3) * r.below(400), r.next() as u8);
    }
    v.push(mix);
    v
}

/// Random changes of `z`, each given to `f`.
pub(crate) fn noise(z: &[u8], f: impl Fn(&[u8])) {
    let mut r = Rng(z.len() as u64);
    for _ in 0..3000 {
        let mut b = z.to_vec();
        for _ in 0..1 + r.below(4) {
            let reach = 1 << r.below(20);
            let at = r.below(b.len().min(reach));
            match r.below(4) {
                0 => b[at] = r.next() as u8,
                1 => b[at] ^= 1 << r.below(8),
                2 => drop(b.remove(at)),
                _ => b.insert(at, r.next() as u8),
            }
            if b.is_empty() {
                break;
            }
        }
        f(&b);
    }
}

/// A checksummed stream `z`: every cut is an error, and damage is one or leaves the content alone.
pub(crate) fn damage(z: &[u8], f: impl Fn(&[u8]) -> io::Result<Vec<u8>>) {
    let raw = f(z).unwrap();
    let step = (z.len() / 1500).max(1);
    for n in (0..z.len()).step_by(step).chain(z.len().saturating_sub(40)..z.len()) {
        assert!(f(&z[..n]).is_err(), "cut at {n} of {}", z.len());
    }
    noise(z, |b| assert!(f(b).map_or(true, |o| o == raw)));
}
