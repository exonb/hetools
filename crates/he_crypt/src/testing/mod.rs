//! What the tests share: tables, repeatable random numbers, slow arithmetic.
mod big;
mod kept;
pub use big::Big;
pub use kept::{kept, named};

/// `-` is empty.
pub fn hex(s: &str) -> Vec<u8> {
    let digits = s.trim_matches('-').as_bytes();
    assert!(digits.len() % 2 == 0);
    digits.chunks(2).map(|x| u8::from_str_radix(std::str::from_utf8(x).unwrap(), 16).unwrap()).collect()
}

pub fn hexn<const N: usize>(s: &str) -> [u8; N] {
    hex(s).try_into().unwrap()
}

/// The fields of every line but the comments.
pub fn table(text: &str) -> impl Iterator<Item = Vec<&str>> {
    text.lines().filter(|l| !l.starts_with('#')).map(|l| l.split(' ').collect())
}

/// The lines of one kind, without the kind.
pub fn rfc8439(kind: &str) -> Option<Vec<Vec<&'static str>>> {
    let of = |l: Vec<&'static str>| (l[0] == kind).then(|| l[1..].to_vec());
    Some(table(kept("rfc8439.txt")?.leak()).filter_map(of).collect())
}

/// SplitMix64: the same numbers in every run.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let z = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        let z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    pub fn wide(&mut self) -> u128 {
        (self.next() as u128) << 64 | self.next() as u128
    }

    pub fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.next() as u8).collect()
    }

    pub fn array<const N: usize>(&mut self) -> [u8; N] {
        std::array::from_fn(|_| self.next() as u8)
    }
}
