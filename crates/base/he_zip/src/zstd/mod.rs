//! Zstandard, from RFC 8878.
//!
//! [`compress`] / [`decompress`]: `.zst` files (any number of frames, skippable ones in between). Every kind of block, literals and
//! tables, repeated offsets and tables, content size and checksum are read; a frame that needs a dictionary is refused. An offset
//! beyond the frame's window is an error; the size of the window is not limited, since the content is in memory anyway.
//!
//! Large inputs are written as several frames, each stating its size, which are compressed and decompressed in parallel (and are
//! one stream to any decoder that reads a whole file). `Fastest` and `Fast` look at one earlier place for a match, `Default` at
//! two, `Best` searches trees of all of them and weighs whole runs of matches against each other.
mod bits;
mod dec;
mod enc;
mod find;
mod fse;
mod huf;
mod parse;

use crate::backend::bad;
use crate::copy::{u32_at, Part};
use crate::xxh::xxh64;
use crate::Level;
use dec::{Place, State, BLOCK};
use std::io;

const MAGIC: u32 = 0xFD2FB528;

pub fn compress(raw: &[u8]) -> Vec<u8> {
    compress_with(raw, Level::Default)
}
pub fn compress_with(raw: &[u8], l: Level) -> Vec<u8> {
    let part = enc::part(l);
    if raw.len() <= part {
        return enc::frame(raw, l);
    }
    let parts: Vec<&[u8]> = raw.chunks(part).collect();
    he_par::map(&parts, |p| enc::frame(p, l)).concat()
}

/// every frame of `z`, one after the other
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
    let frames = frames(z)?;
    let known: Option<u64> = frames.iter().try_fold(0u64, |s, f| s.checked_add(f.content?));
    if known.is_some_and(|n| n > max as u64) {
        return Err(over(max));
    }
    // (a size is only believed as far as the input could hold it at a common rate; beyond that the buffer grows with the content)
    if let Some(n) = known.map(|n| n as usize).filter(|&n| n <= z.len().saturating_mul(256) + BLOCK) {
        out.reserve(n + SLACK);
        if frames.len() > 1 {
            let sizes = frames.iter().map(|f| f.content.unwrap() as usize);
            let starts = sizes.scan(0, |at, n| Some(std::mem::replace(at, *at + n)));
            let places: Vec<(&Frame, usize)> = frames.iter().zip(starts).collect();
            let to = Part::new(out.as_mut_ptr());
            let done = he_par::map(&places, |&(f, at)| {
                let size = f.content.unwrap() as usize;
                // SAFETY: the frame has its own `size` bytes of the reserved room
                frame(z, f, max, |_, _| Ok((Part::new(unsafe { to.get().add(at) }), size)))
            });
            done.into_iter().collect::<io::Result<Vec<_>>>()?;
            // SAFETY: every frame was as long as it said
            unsafe { out.set_len(n) };
            return Ok(());
        }
    }
    for f in &frames {
        let base = out.len();
        let n = frame(z, f, max - base, |n, more| {
            // SAFETY: n bytes of the frame were written
            unsafe { out.set_len(base + n) };
            out.reserve(more + SLACK);
            Ok((Part::new(unsafe { out.as_mut_ptr().add(base) }), out.capacity() - base))
        })?;
        // SAFETY: as above
        unsafe { out.set_len(base + n) };
    }
    Ok(())
}

/// room behind a block that makes its last copies fast
const SLACK: usize = 32;

fn over(max: usize) -> io::Error {
    bad(format!("the content exceeds the limit of {max} bytes"))
}

/// A frame as it lies in the input: its first block and what its header says.
struct Frame {
    at: usize,
    window: u64,
    content: Option<u64>,
    checksum: bool,
}

/// Find the frames of `z`: headers and block sizes, all of them inside the input.
fn frames(z: &[u8]) -> io::Result<Vec<Frame>> {
    let cut = || bad("zstd: the data ends early");
    let get = |at: usize, n: usize| z.get(at..).and_then(|r| r.get(..n)).ok_or_else(cut);
    let int = |at: usize, n: usize| Ok::<u64, io::Error>(get(at, n)?.iter().rev().fold(0, |v, &b| v << 8 | b as u64));
    let mut v = Vec::new();
    let mut at = 0;
    if z.is_empty() {
        return Err(bad("zstd: no data"));
    }
    while at < z.len() {
        let magic = int(at, 4)? as u32;
        at += 4;
        if magic & !15 == 0x184D2A50 {
            let n = int(at, 4)? as usize;
            get(at + 4, n)?;
            at += 4 + n;
            continue;
        }
        if magic != MAGIC {
            return Err(bad(format!("zstd: not a frame (magic {magic:08x} at byte {})", at - 4)));
        }
        let d = int(at, 1)?;
        at += 1;
        if d & 8 != 0 {
            return Err(bad("zstd: a frame header this version of the format does not define"));
        }
        let single = d & 32 != 0;
        let mut window = 0;
        if !single {
            let w = int(at, 1)?;
            at += 1;
            let base = 1u64 << (10 + (w >> 3));
            window = base + base / 8 * (w & 7);
        }
        let n = [0, 1, 2, 4][d as usize & 3];
        let id = int(at, n)?;
        at += n;
        if id != 0 {
            return Err(bad(format!("zstd: the frame needs dictionary {id}")));
        }
        let n = [single as usize, 2, 4, 8][d as usize >> 6];
        let size = int(at, n)? + if n == 2 { 256 } else { 0 };
        at += n;
        let f = Frame { at, window: if single { size } else { window }, content: (n > 0).then_some(size), checksum: d & 4 != 0 };
        // the most the blocks can hold
        let mut most = 0u64;
        loop {
            let (last, kind, n) = block_head(int(at, 3)?);
            let (size, bytes) = match kind {
                0 => (n, n),
                1 => (n, 1),
                2 => (BLOCK, n),
                _ => return Err(bad("zstd: a block of a reserved type")),
            };
            get(at + 3, bytes)?;
            at += 3 + bytes;
            most += size as u64;
            if last {
                break;
            }
        }
        if f.checksum {
            get(at, 4)?;
            at += 4;
        }
        if f.content.is_some_and(|c| c > most) {
            return Err(bad("zstd: the blocks cannot hold the content size stated"));
        }
        v.push(f);
    }
    Ok(v)
}

/// last block, type, size
fn block_head(h: u64) -> (bool, u64, usize) {
    (h & 1 != 0, h >> 1 & 3, (h >> 3) as usize)
}

/// Decode one frame, at most `max` bytes. `place(n, more)`, asked before each block of up to `more` bytes, gives where the frame
/// starts, its first `n` bytes kept, and the room there.
fn frame(z: &[u8], f: &Frame, max: usize, mut place: impl FnMut(usize, usize) -> io::Result<(Part, usize)>) -> io::Result<usize> {
    let size = f.window.min(BLOCK as u64) as usize;
    let mut state = State::new(f.window);
    let (mut at, mut n) = (f.at, 0usize);
    let start = loop {
        let (last, kind, len) = block_head(u32_at(&[z[at], z[at + 1], z[at + 2], 0], 0) as u64);
        at += 3;
        if len > size {
            return Err(bad("zstd: a block larger than the frame allows"));
        }
        let (start, room) = place(n, size)?;
        let room = room - n;
        let cap = size.min(room).min(max - n);
        // SAFETY: `place` gave `room` bytes from there on
        let to = Place { to: unsafe { start.get().add(n) }, hist: n, room, cap };
        let got = match kind {
            2 => {
                let from = at;
                at += len;
                // SAFETY: as said
                unsafe { state.block(z, from, at, &to) }
            }
            _ if len > cap => None,
            // SAFETY: len <= cap
            0 => {
                unsafe { std::ptr::copy_nonoverlapping(z[at..at + len].as_ptr(), to.to, len) };
                at += len;
                Some(len)
            }
            _ => {
                unsafe { std::ptr::write_bytes(to.to, z[at], len) };
                at += 1;
                Some(len)
            }
        };
        n += match got {
            Some(k) => k,
            None if max - n < size => return Err(over(max)),
            None => return Err(bad("zstd: damaged block")),
        };
        if last {
            break start;
        }
    };
    if f.content.is_some_and(|c| c != n as u64) {
        return Err(bad("zstd: the content is not of the size stated"));
    }
    // SAFETY: n bytes were written there
    if f.checksum && u32_at(z, at) != xxh64(unsafe { std::slice::from_raw_parts(start.get(), n) }) as u32 {
        return Err(bad("zstd: wrong content checksum"));
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::samples;

    #[test]
    fn round_trips() {
        for raw in samples::all() {
            for l in samples::LEVELS {
                let z = compress_with(&raw, l);
                assert!(z.len() <= raw.len() + raw.len() / 10000 + 32);
                assert!(decompress(&z).unwrap() == raw);
                assert!(raw.is_empty() || decompress_max(&z, raw.len() - 1).is_err());
            }
        }
        // several frames, a skippable one between them, frames that do not say their size
        let raw = samples::text(9_000_000);
        for l in [Level::Fastest, Level::Default] {
            let z = compress_with(&raw, l);
            assert!(frames(&z).unwrap().len() > 1 && decompress(&z).unwrap() == raw);
        }
        let hand = b"\x28\xb5\x2f\xfd\x00\x00\x18\x00\x00abc\x23\x00\x00z\x50\x2a\x4d\x18\x01\x00\x00\x00!";
        assert_eq!(decompress(&[&hand[..], hand].concat()).unwrap(), b"abczzzzabczzzz");
        assert!(decompress_max(&[&hand[..], hand].concat(), 13).is_err());
    }

    #[test]
    fn damage() {
        for l in samples::LEVELS {
            samples::damage(&compress_with(&samples::text(3000), l), |z| decompress_max(z, 1 << 20));
        }
        samples::damage(&compress_with(&samples::text(200_000), Level::Best), |z| decompress_max(z, 1 << 20));
        assert!(decompress(b"").is_err());
        // a dictionary, a reserved bit, a reserved block type
        for z in [&b"\x28\xb5\x2f\xfd\x01\x00\x07\x01\x00\x00"[..], b"\x28\xb5\x2f\xfd\x08\x00\x01\x00\x00", b"\x28\xb5\x2f\xfd\x00\x00\x07\x00\x00"] {
            assert!(decompress(z).is_err());
        }
    }
}
