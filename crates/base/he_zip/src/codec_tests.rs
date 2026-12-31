//! The codec: what is written reads back, streams and slices agree, and a stream that is damaged, cut or invalid is an error.
use crate::backend::{adler32, decode, deflate_part, gz_stream, Kind, Stream};
use crate::{gunzip, gzip, gzip_with, inflate_at, unzlib, zlib, Level};
use std::io::{self, BufRead, Read};

struct Random(u64);
impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() >> 20) as usize % n
    }
}

/// Input that comes `step` bytes at a time.
struct Drops<'a>(&'a [u8], usize);
impl Read for Drops<'_> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let n = self.0.len().min(self.1).min(b.len());
        b[..n].copy_from_slice(&self.0[..n]);
        self.consume(n);
        Ok(n)
    }
}
impl BufRead for Drops<'_> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        Ok(&self.0[..self.0.len().min(self.1)])
    }
    fn consume(&mut self, n: usize) {
        self.0 = &self.0[n..];
    }
}

/// Data of several kinds: no information, noise, four letters, words, records of numbers, long repeats, one far repeat.
fn data(kind: usize, n: usize) -> Vec<u8> {
    let mut r = Random(kind as u64 * 7919 + 1);
    let mut v = Vec::with_capacity(n + 300);
    let far: Vec<u8> = (0..32768).map(|_| r.next() as u8).collect();
    while v.len() < n {
        match kind {
            0 => v.push(0),
            1 => v.push(r.next() as u8),
            2 => v.push(b"ACGT"[r.below(4)]),
            3 => v.extend_from_slice([&b"the "[..], b"quick ", b"brown ", b"fox\n", b"jumps ", b"over "][r.below(6)]),
            4 => v.extend_from_slice(&((v.len() / 8) as u64 * 300 + r.below(9) as u64).to_le_bytes()),
            5 => {
                let (at, len) = (r.below(v.len() + 1), r.below(300));
                let from = v.len() - at.min(v.len()).min(9);
                (0..len).for_each(|i| v.push(if from + i < v.len() { v[from + i] } else { r.next() as u8 }));
                v.push(r.next() as u8);
            }
            _ => v.extend_from_slice(&far),
        }
    }
    v.truncate(n);
    v
}
const KINDS: usize = 7;

fn stream(kind: Kind, z: &[u8], step: usize) -> io::Result<(Vec<u8>, usize)> {
    let mut r = Drops(z, step);
    let mut o = Vec::new();
    Stream::new(kind, &mut r).read_to_end(&mut o)?;
    Ok((o, z.len() - r.0.len()))
}

#[test]
fn round_trips_at_every_level() {
    for kind in 0..KINDS {
        for n in [0, 1, 2, 3, 4, 5, 8, 9, 11, 257, 258, 259, 300, 8191, 32768, 32769, 65535, 65536, 65537, 400_000] {
            let raw = data(kind, n);
            for level in [1, 3, 6, 9] {
                let mut z = Vec::new();
                deflate_part(&raw, level, true, &mut z);
                // (stored blocks at the worst)
                assert!(z.len() <= n + 5 * (n / 65535 + 2), "{kind} {n} {level}: {}", z.len());
                let len = z.len();
                z.extend_from_slice(b"what follows");
                assert!(inflate_at(&z).unwrap() == (raw.clone(), len), "{kind} {n} {level}");
                if n < 400_000 || kind == 5 {
                    for step in [1, 7, 4096] {
                        assert!(stream(Kind::Raw, &z, step).unwrap() == (raw.clone(), len), "{kind} {n} {level} by {step}");
                    }
                }
                // parts joined by sync flushes; then the same bytes again, whatever came before
                let mut parts = Vec::new();
                deflate_part(&raw[..n / 3], level, false, &mut parts);
                deflate_part(&raw[n / 3..], level, true, &mut parts);
                assert!(inflate_at(&parts).unwrap().0 == raw);
                // (and without the instructions of newer processors)
                crate::backend::PLAIN.set(true);
                let mut again = Vec::new();
                deflate_part(&raw, level, true, &mut again);
                assert!(again[..] == z[..len]);
                assert!(inflate_at(&z).unwrap() == (raw.clone(), len));
                crate::backend::PLAIN.set(false);
            }
        }
    }
}

#[test]
fn containers() {
    let raw = data(3, 100_000);
    assert_eq!(adler32(b"Wikipedia"), 0x11e6_0398);
    // a header with every field; its checksum is over all before it
    let mut m = vec![0x1f, 0x8b, 8, 2 | 4 | 8 | 16, 1, 2, 3, 4, 0, 3, 3, 0, b'x', b'y', 0];
    m.extend_from_slice(b"name\0comment\0");
    let crc = crate::crc32(&m) as u16;
    m.extend_from_slice(&crc.to_le_bytes());
    deflate_part(&raw, 6, true, &mut m);
    m.extend_from_slice(&crate::crc32(&raw).to_le_bytes());
    m.extend_from_slice(&(raw.len() as u32).to_le_bytes());
    let two = [&m[..], &gzip(b""), &gzip(b"end")].concat();
    let all = [&raw[..], b"end"].concat();
    let both = |z: &[u8]| -> io::Result<Vec<u8>> {
        let a = decode(Kind::Gzip, z);
        let b = stream(Kind::Gzip, z, 1000);
        assert_eq!(a.is_ok(), b.is_ok());
        if let (Ok(a), Ok(b)) = (&a, &b) {
            assert!(a == b);
        }
        Ok(a?.0)
    };
    assert!(both(&two).unwrap() == all);
    // any other byte in the header (but the time, the system and the like), the checksum or the size
    for i in (0..4).chain(10..30).chain(m.len() - 8..m.len()) {
        let mut x = m.clone();
        x[i] ^= 0x40;
        assert!(both(&x).is_err(), "byte {i}");
    }
    assert!(both(&[&m[..], b"rubbish"].concat()).is_err());
    assert!(both(&[&m[..], &[0]].concat()).is_err());
    assert!(gunzip(b"").is_err() && unzlib(b"").is_err() && inflate_at(b"").is_err());
    let z = zlib(&raw);
    assert!(unzlib(&z).unwrap() == raw);
    for i in [0, 1, z.len() - 1] {
        let mut x = z.clone();
        x[i] ^= 1;
        assert!(unzlib(&x).is_err());
    }
    assert!(unzlib(&[0x78, 0xbb, 0, 0, 0, 0]).is_err(), "a preset dictionary");
    // what came before an error is given out first, and the error stays
    let mut s = gz_stream(&m[..m.len() - 4]);
    let mut o = vec![0; raw.len()];
    s.read_exact(&mut o).unwrap();
    assert!(o == raw && s.read(&mut o).is_err() && s.read(&mut o).is_err());
}

/// Bits written by hand.
#[derive(Default)]
struct Hand(Vec<u8>, usize);
impl Hand {
    fn bits(mut self, x: u32, n: usize) -> Self {
        for i in 0..n {
            if self.1.is_multiple_of(8) {
                self.0.push(0);
            }
            *self.0.last_mut().unwrap() |= ((x >> i & 1) as u8) << (self.1 % 8);
            self.1 += 1;
        }
        self
    }
    /// a code: its first bit is its highest
    fn code(self, x: u32, n: usize) -> Self {
        self.bits(x.reverse_bits() >> (32 - n), n)
    }
    /// the start of a block with its own codes, up to the lengths: 258 codes for literals and lengths, one distance; the code
    /// lengths 0, 1, 2 and 18 have codes of two bits: 00, 01, 10, 11
    fn own(self) -> Self {
        let mut h = self.bits(1, 1).bits(2, 2).bits(1, 5).bits(0, 5).bits(15, 4);
        for s in crate::inflate::ORDER {
            h = h.bits(if [0, 1, 2, 18].contains(&s) { 2 } else { 0 }, 3);
        }
        h
    }
    /// so many zeros among the lengths
    fn zeros(self, n: usize) -> Self {
        self.code(3, 2).bits(n as u32 - 11, 7)
    }
}

#[test]
fn streams_made_by_hand() {
    let h = Hand::default;
    let good = |z: Hand, want: &[u8]| {
        assert_eq!(inflate_at(&z.0).unwrap(), (want.to_vec(), z.0.len()));
        assert_eq!(stream(Kind::Raw, &z.0, 1).unwrap().0, want);
    };
    let wrong = |z: Hand, why: &str| {
        // (with bytes behind it, so that it is not just cut)
        for more in [0, 400] {
            let z = [&z.0[..], &vec![0; more]].concat();
            for e in [inflate_at(&z).map(|_| ()), stream(Kind::Raw, &z, 3).map(|_| ())] {
                let e = e.expect_err(why).to_string();
                assert!(more == 0 || e.contains(why), "{why}: {e}");
            }
        }
    };
    // stored: empty, then "ab" as the last
    good(h().bits(0, 8).bits(0, 16).bits(0xffff, 16).bits(1, 8).bits(2, 16).bits(0xfffd, 16).bits(0x6261, 16), b"ab");
    wrong(h().bits(1, 8).bits(2, 16).bits(0xfffc, 16), "stored block");
    wrong(h().bits(7, 3), "type of block");
    // fixed: 'a', then 258 of it (285) and 10 (264) of the distance 1, the end
    good(h().bits(3, 3).code(0x30 + 97, 8).code(0xc5, 8).code(0, 5).code(8, 7).code(0, 5).code(0, 7), &[97; 269]);
    wrong(h().bits(3, 3).code(0xc6, 8), "literal or length");
    wrong(h().bits(3, 3).code(0x30 + 97, 8).code(1, 7).code(30, 5), "an invalid distance");
    wrong(h().bits(3, 3).code(0x30 + 97, 8).code(1, 7).code(1, 5), "before the start");
    // own codes: byte 0 and the end with one bit each
    good(h().own().code(1, 2).zeros(138).zeros(117).code(1, 2).code(0, 2).code(0, 2).code(0, 1).code(1, 1), &[0]);
    // byte 0 '0', the end '10', length 3 '11', and the one distance '0'; then its other bit
    let one = || h().own().code(1, 2).zeros(138).zeros(117).code(2, 2).code(2, 2).code(1, 2);
    good(one().code(0, 1).code(3, 2).code(0, 1).code(2, 2), &[0; 4]);
    wrong(one().code(0, 1).code(3, 2).code(1, 1), "an invalid distance");
    wrong(h().own().code(1, 2).zeros(138).zeros(117).code(1, 2).code(1, 2).code(0, 2), "too many codes");
    wrong(h().own().code(2, 2).zeros(138).zeros(117).code(1, 2).code(0, 2).code(0, 2), "incomplete");
    wrong(h().own().code(1, 2).zeros(138).zeros(117).code(0, 2).code(1, 2).code(0, 2), "end of a block");
    wrong(h().own().zeros(138).zeros(138), "too many lengths");
    wrong(h().bits(1, 1).bits(2, 2).bits(30, 5).bits(0, 9), "too many symbols");
    wrong(h().bits(1, 1).bits(2, 2).bits(1, 5).bits(30, 5).bits(0, 4), "too many symbols");
    wrong(h().bits(1, 1).bits(2, 2).bits(1, 10).bits(0, 4).bits(0, 12), "incomplete");
    // the code lengths 16 and 17 have one bit each
    wrong(h().bits(1, 1).bits(2, 2).bits(1, 10).bits(0, 4).bits(1 | 1 << 3, 12).bits(0, 1), "before the first");
}

/// Whatever the damage: no panic, the same from slices and streams, and never a wrong result that passes for a right one.
#[test]
fn damaged_and_cut() {
    let mut r = Random(99);
    for kind in 0..KINDS {
        let raw = data(kind, 20_000);
        for level in [Level::Fastest, Level::Best] {
            let z = gzip_with(&raw, level);
            for i in 0..if cfg!(debug_assertions) { 60 } else { 400 } {
                let mut x = z.clone();
                match i % 3 {
                    0 => x.truncate(r.below(z.len())),
                    1 => x[20 + r.below(z.len() - 20)] ^= 1 << r.below(8),
                    _ => (0..4).for_each(|_| x[20 + r.below(z.len() - 20)] = r.next() as u8),
                }
                if x == z {
                    continue;
                }
                // (the last bits before the checksum may mean nothing)
                assert!(gunzip(&x).is_ok_and(|o| i % 3 > 0 && o == raw) || gunzip(&x).is_err());
                let mut o = vec![0; raw.len()];
                assert!(crate::backend::gunzip_member(&x, &mut o).is_err() || o == raw);
                let (a, b) = (inflate_at(&x[20.min(x.len())..]), stream(Kind::Raw, &x[20.min(x.len())..], 1 + r.below(50)));
                assert_eq!(a.is_ok(), b.is_ok());
                if let (Ok(a), Ok(b)) = (a, b) {
                    assert!(a == b);
                }
            }
        }
        // noise as a stream
        for _ in 0..200 {
            let x: Vec<u8> = (0..300).map(|_| r.next() as u8).collect();
            let _ = inflate_at(&x);
        }
    }
    // sizes that are not true: an error, not the memory for them
    let mut z = gzip(b"four");
    let n = z.len();
    z[n - 4..].fill(0xff);
    let two = [&z[..], &z].concat();
    assert!(gunzip(&two).is_err() && crate::member::read(&mut &two[..], &mut Vec::new()).is_err());
    z[16..20].fill(0xff);
    let mut held = Vec::new();
    assert!(crate::member::read(&mut &z[..], &mut held).is_err() && held.capacity() < 1 << 20);
    // room for more or less than a member holds
    let z = gzip(b"four");
    for n in [0, 3, 5, 1000] {
        assert!(crate::backend::gunzip_member(&z, &mut vec![0; n]).is_err());
    }
}
