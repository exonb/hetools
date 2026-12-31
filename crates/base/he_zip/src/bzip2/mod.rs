//! bzip2, from public descriptions of its format (there is no official specification).
//!
//! [`compress`] / [`decompress`]: `.bz2` files, any number of streams. The blocks of a stream (100 to 900 kB each) are compressed
//! and decompressed in parallel. Refused: "randomised" blocks, which no version since 0.9.5 (1999) writes, and data that is not
//! a stream behind the last one.
//!
//! `Fastest` and `Fast` write smaller blocks, which are sorted sooner; `Default` and `Best` write the largest.
mod bwt;
mod dec;
mod enc;

use crate::backend::bad;
use crate::Level;
use std::io;
use std::sync::LazyLock;

/// 48 bits that start a block (pi), and that end a stream (its square root)
const BLOCK: u64 = 0x314159265359;
const END: u64 = 0x177245385090;
/// symbols coded with one table before the next choice
const GROUP: usize = 50;
/// most symbols: 256 bytes, one more for runs, the end
const SYMBOLS: usize = 258;

pub fn compress(raw: &[u8]) -> Vec<u8> {
    compress_with(raw, Level::Default)
}
pub fn compress_with(raw: &[u8], l: Level) -> Vec<u8> {
    let size = match l {
        Level::Fastest => 2,
        Level::Fast => 5,
        Level::Default | Level::Best => 9,
    };
    enc::stream(raw, size)
}

pub fn decompress(z: &[u8]) -> io::Result<Vec<u8>> {
    decompress_max(z, usize::MAX)
}
/// `decompress`, an error once the content exceeds `max` bytes: for input that is not trusted
pub fn decompress_max(z: &[u8], max: usize) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    decompress_to(z, max, &mut out)?;
    Ok(out)
}
/// `decompress_max` into a buffer the caller uses again: `out` becomes the content (of no meaning after an error).
pub fn decompress_to(z: &[u8], max: usize, out: &mut Vec<u8>) -> io::Result<()> {
    out.clear();
    let starts = dec::starts(z);
    let cut = || bad("bzip2: the data ends early");
    let mut at = 0usize;
    // the blocks decoded ahead: those that start at places where the mark of a block was seen
    let (mut next, mut ready) = (0, Vec::new().into_iter());
    if z.is_empty() {
        return Err(bad("bzip2: no data"));
    }
    while at < z.len() {
        let head = z.get(at..at + 4).ok_or_else(cut)?;
        if head[..3] != *b"BZh" || !(b'1'..=b'9').contains(&head[3]) {
            return Err(bad(format!("bzip2: not a stream (at byte {at})")));
        }
        let size = (head[3] - b'0') as usize * 100_000;
        let mut r = dec::Bits::new(z, at * 8 + 32);
        let mut sum = 0u32;
        loop {
            let from = r.at();
            let mark = r.take(24) << 24 | r.take(24);
            if mark == END {
                break;
            }
            if mark != BLOCK || r.at() > z.len() * 8 {
                return Err(if r.at() > z.len() * 8 { cut() } else { bad("bzip2: neither a block nor the end of the stream") });
            }
            let b: io::Result<dec::Block> = loop {
                match ready.next() {
                    // (a mark inside of a block means nothing)
                    Some((start, _)) if start < from => continue,
                    Some((_, b)) => break b,
                    None => {
                        while starts[next] < from {
                            next += 1;
                        }
                        let turn = &starts[next..starts.len().min(next + 2 * he_par::width())];
                        next += turn.len();
                        let room = max - out.len();
                        ready = turn.iter().copied().zip(he_par::map(turn, |&s| dec::block(z, s + 48, room))).collect::<Vec<_>>().into_iter();
                    }
                }
            };
            let b = b?;
            if b.size > size {
                return Err(bad("bzip2: a block larger than the stream allows"));
            }
            if b.raw.len() > max - out.len() {
                return Err(bad(format!("the content exceeds the limit of {max} bytes")));
            }
            out.extend_from_slice(&b.raw);
            sum = sum.rotate_left(1) ^ b.sum;
            r = dec::Bits::new(z, b.end);
        }
        let want = (r.take(16) << 16 | r.take(16)) as u32;
        if r.at() > z.len() * 8 {
            return Err(cut());
        }
        if want != sum {
            return Err(bad("bzip2: wrong checksum of a stream"));
        }
        at = r.at().div_ceil(8);
    }
    Ok(())
}

/// The CRC-32 of this format: the polynomial of gzip, the highest bit first.
fn crc(b: &[u8]) -> u32 {
    static T: LazyLock<Box<[[u32; 256]; 8]>> = LazyLock::new(|| {
        let mut t = Box::new([[0u32; 256]; 8]);
        for (i, x) in t[0].iter_mut().enumerate() {
            *x = (0..8).fold((i as u32) << 24, |c, _| c << 1 ^ (0x04C11DB7 & 0u32.wrapping_sub(c >> 31)));
        }
        for k in 1..8 {
            for i in 0..256 {
                let c = t[k - 1][i];
                t[k][i] = c << 8 ^ t[0][(c >> 24) as usize];
            }
        }
        t
    });
    let t = &**T;
    let mut c = !0u32;
    let (words, rest) = b.as_chunks::<8>();
    for w in words {
        let x = u64::from_be_bytes(*w) ^ (c as u64) << 32;
        c = (0..8).fold(0, |c, k| c ^ t[k][(x >> (8 * k)) as usize & 255]);
    }
    for &x in rest {
        c = c << 8 ^ t[0][(c >> 24) as usize ^ x as usize];
    }
    !c
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::samples;

    #[test]
    fn round_trips() {
        assert_eq!(crc(b"123456789"), 0xfc891918);
        for raw in samples::all() {
            for l in [Level::Fastest, Level::Default] {
                let z = compress_with(&raw, l);
                assert!(z.len() <= raw.len() + raw.len() / 50 + 250);
                assert!(decompress(&z).unwrap() == raw);
                assert!(raw.is_empty() || decompress_max(&z, raw.len() - 1).is_err());
            }
        }
        // several blocks, two streams
        let raw = samples::text(1_000_000);
        let z = compress_with(&raw, Level::Fastest);
        assert!(decompress(&[&z[..], &z].concat()).unwrap() == [&raw[..], &raw].concat());
        assert!(decompress(&[&z[..], b"BZ"].concat()).is_err());
    }

    /// Runs around the lengths where their coding changes.
    #[test]
    fn runs() {
        let raw: Vec<u8> = (1..600usize).flat_map(|n| vec![n as u8; n]).collect();
        assert!(decompress(&compress(&raw)).unwrap() == raw);
        // a block filled up inside a run
        let raw = [samples::text(199_975), vec![b'x'; 1000]].concat();
        assert!(decompress(&compress_with(&raw, Level::Fastest)).unwrap() == raw);
    }

    #[test]
    fn damage() {
        samples::damage(&compress(&samples::text(3000)), |z| decompress_max(z, 1 << 20));
        // a known file: "hello\n"
        let z = [
            0x42, 0x5a, 0x68, 0x39, 0x31, 0x41, 0x59, 0x26, 0x53, 0x59, 0xc1, 0xc0, 0x80, 0xe2, 0x00, 0x00, 0x01, 0x41, 0x00, 0x00, 0x10, 0x02, 0x44, 0xa0, 0x00, 0x30, 0xcd, 0x00,
            0xc3, 0x46, 0x29, 0x97, 0x17, 0x72, 0x45, 0x38, 0x50, 0x90, 0xc1, 0xc0, 0x80, 0xe2,
        ];
        assert_eq!(decompress(&z).unwrap(), b"hello\n");
    }
}
