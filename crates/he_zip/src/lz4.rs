//! LZ4, from the public LZ4 Block Format and LZ4 Frame Format documents.
//!
//! [`compress`] / [`decompress`]: `.lz4` files (frames: the current format and the legacy one, any number of them, skippable frames
//! in between; a frame that needs a dictionary is refused). [`block`] / [`unblock`]: one bare block, whose sizes the caller keeps.
//!
//! Frames are written with independent blocks of 4 MiB, the content's size and its checksum, so blocks are compressed and
//! decompressed in parallel. `Fastest` to `Default` search greedily (the format is chosen for its speed), `Best` finds the
//! cheapest encoding for the matches it knows; every level decompresses at the same speed.
use crate::backend::bad;
use crate::copy::{common, copy_back, copy_back_exact, copy_over, u32_at, u64_at, Part};
use crate::tree::{Match, Tree};
use crate::xxh::xxh32;
use crate::Level;
use std::io;
use std::ptr::copy_nonoverlapping;

const MAGIC: u32 = 0x184D2204;
const LEGACY: u32 = 0x184C2102;
const LEGACY_BLOCK: usize = 8 << 20;
/// raw bytes of the blocks written
const BLOCK: usize = 4 << 20;
/// the format's limits: farthest match, shortest match, literals that end a block, last start of a match before the end
const FAR: usize = 65535;
const MIN: usize = 4;
const TAIL: usize = 5;
const LAST: usize = 12;

pub fn compress(raw: &[u8]) -> Vec<u8> {
    compress_with(raw, Level::Default)
}
pub fn compress_with(raw: &[u8], l: Level) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() / 2 + 64);
    out.extend_from_slice(&MAGIC.to_le_bytes());
    // version 1, independent blocks, content size and checksum; the smallest block size that holds the content's blocks
    out.extend_from_slice(&[0b0110_1100, [64 << 10, 256 << 10, 1 << 20].iter().take_while(|&&s| raw.len() > s).fold(4, |k, _| k + 1) << 4]);
    out.extend_from_slice(&(raw.len() as u64).to_le_bytes());
    out.push((xxh32(&out[4..]) >> 8) as u8);
    let blocks: Vec<&[u8]> = raw.chunks(BLOCK).collect();
    let mut put = |b: &[u8], z: Vec<u8>| {
        let (z, stored) = if z.len() < b.len() { (&z[..], 0) } else { (b, 1 << 31) };
        out.extend_from_slice(&(z.len() as u32 | stored).to_le_bytes());
        out.extend_from_slice(z);
    };
    // (joined in turns, so that the blocks of a large input are not all held twice)
    for turn in blocks.chunks(64) {
        he_par::map(turn, |b| block_with(b, l)).into_iter().zip(turn).for_each(|(z, b)| put(b, z));
    }
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&xxh32(raw).to_le_bytes());
    out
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
    let mut r = Cut { z, at: 0 };
    if z.is_empty() {
        return Err(bad("lz4: no data"));
    }
    while r.at < z.len() {
        match r.u32()? {
            MAGIC => frame(&mut r, out, max)?,
            LEGACY => legacy(&mut r, out, max)?,
            m if is_skip(m) => {
                let n = r.u32()? as usize;
                r.take(n)?;
            }
            m => return Err(bad(format!("lz4: not a frame (magic {m:08x} at byte {})", r.at - 4))),
        }
    }
    Ok(())
}

fn is_skip(m: u32) -> bool {
    m & !15 == 0x184D2A50
}

/// a read position in the input
struct Cut<'a> {
    z: &'a [u8],
    at: usize,
}
impl<'a> Cut<'a> {
    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        let s = self.z.get(self.at..).and_then(|r| r.get(..n)).ok_or_else(|| bad("lz4: the data ends early"))?;
        self.at += n;
        Ok(s)
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32_at(self.take(4)?, 0))
    }
}

/// a block as it lies in the input
struct Block<'a> {
    z: &'a [u8],
    stored: bool,
}

fn frame(r: &mut Cut, out: &mut Vec<u8>, max: usize) -> io::Result<()> {
    let head = r.at;
    let d = r.take(2)?;
    let (flg, bd) = (d[0], d[1]);
    if flg >> 6 != 1 || flg & 2 != 0 || bd & 0x8f != 0 || bd >> 4 < 4 {
        return Err(bad("lz4: a frame header this version of the format does not define"));
    }
    let size = 1usize << (2 * (bd >> 4) + 8);
    let content = if flg & 8 != 0 { Some(u64_at(r.take(8)?, 0)) } else { None };
    if flg & 1 != 0 {
        return Err(bad(format!("lz4: the frame needs dictionary {}", r.u32()?)));
    }
    let hc = (xxh32(&r.z[head..r.at]) >> 8) as u8;
    if r.take(1)?[0] != hc {
        return Err(bad("lz4: wrong frame header checksum"));
    }
    let mut blocks = Vec::new();
    loop {
        let n = r.u32()?;
        if n == 0 {
            break;
        }
        let (stored, n) = (n >> 31 != 0, (n & 0x7fff_ffff) as usize);
        if n > size {
            return Err(bad("lz4: a block larger than the frame allows"));
        }
        let z = r.take(n)?;
        if flg & 16 != 0 && r.u32()? != xxh32(z) {
            return Err(bad("lz4: wrong block checksum"));
        }
        blocks.push(Block { z, stored });
    }
    let base = out.len();
    if !(flg & 32 != 0 && blocks.len() > 1 && side_by_side(&blocks, size, out, max)) {
        for b in &blocks {
            append(b, size, out, base, max)?;
        }
    }
    if content.is_some_and(|c| c != (out.len() - base) as u64) {
        return Err(bad("lz4: the content is not of the size stated"));
    }
    if flg & 4 != 0 && r.u32()? != xxh32(&out[base..]) {
        return Err(bad("lz4: wrong content checksum"));
    }
    Ok(())
}

/// the format of the first versions: compressed blocks of 8 MiB up to the end or the next frame (or a size of 0: Linux kernel)
fn legacy(r: &mut Cut, out: &mut Vec<u8>, max: usize) -> io::Result<()> {
    let mut full = true;
    while r.at < r.z.len() {
        let n = r.u32()?;
        if n == 0 {
            break;
        }
        if n == MAGIC || n == LEGACY || is_skip(n) {
            r.at -= 4;
            break;
        }
        if !full {
            return Err(bad("lz4: a short block inside a legacy frame"));
        }
        let from = out.len();
        append(&Block { z: r.take(n as usize)?, stored: false }, LEGACY_BLOCK, out, from, max)?;
        full = out.len() - from == LEGACY_BLOCK;
    }
    Ok(())
}

/// the most bytes a block of `n` compressed ones can hold
fn most(n: usize) -> usize {
    n.saturating_mul(255)
}

fn over(max: usize) -> io::Error {
    bad(format!("the content exceeds the limit of {max} bytes"))
}

/// Decode one block of at most `size` bytes to the end of `out`; its matches may reach back to `out[base..]`.
fn append(b: &Block, size: usize, out: &mut Vec<u8>, base: usize, max: usize) -> io::Result<()> {
    let room = max - out.len();
    if b.stored {
        if b.z.len() > room {
            return Err(over(max));
        }
        out.extend_from_slice(b.z);
        return Ok(());
    }
    let cap = size.min(most(b.z.len()));
    out.reserve(cap.min(room));
    let at = out.len();
    // SAFETY: the room was reserved; decode stays in it and says how much it filled
    match unsafe { decode(b.z, out.as_mut_ptr().add(at), at - base, cap.min(room)) } {
        Some(n) => unsafe { out.set_len(at + n) },
        None if room < cap => return Err(over(max)),
        None => return Err(bad("lz4: damaged block")),
    }
    Ok(())
}

/// Decode independent blocks in parallel, each where it lies when all before it are full. False (and `out` as it was) when they are
/// not, or on any error: the caller then goes through them in order.
fn side_by_side(blocks: &[Block], size: usize, out: &mut Vec<u8>, max: usize) -> bool {
    let (last, full) = blocks.split_last().unwrap();
    let whole = full.len().saturating_mul(size);
    let end = if last.stored { last.z.len() } else { size.min(most(last.z.len())) };
    let at = out.len();
    if full.iter().any(|b| if b.stored { b.z.len() != size } else { most(b.z.len()) < size }) || whole.saturating_add(end) > max - at {
        return false;
    }
    out.reserve(whole + end);
    // SAFETY: the room was reserved
    let to = Part::new(unsafe { out.as_mut_ptr().add(at) });
    let got = he_par::map_range(blocks.len(), |i| {
        let (b, cap) = (&blocks[i], if i < full.len() { size } else { end });
        // SAFETY: block i has its own `size` bytes from i * size on (the last one `end`)
        unsafe {
            let d = to.get().add(i * size);
            if b.stored {
                copy_nonoverlapping(b.z.as_ptr(), d, b.z.len());
                return Some(b.z.len());
            }
            decode(b.z, d, 0, cap)
        }
    });
    let ok = got.iter().enumerate().all(|(i, n)| n.is_some_and(|n| i == full.len() || n == size));
    if ok {
        // SAFETY: every byte up to there was written
        unsafe { out.set_len(at + whole + got[full.len()].unwrap()) };
    }
    ok
}

/// One bare block (no frame, no sizes, no checksum) of any length up to 2 GiB.
pub fn block(raw: &[u8]) -> Vec<u8> {
    block_with(raw, Level::Default)
}
pub fn block_with(raw: &[u8], l: Level) -> Vec<u8> {
    assert!(raw.len() < 1 << 31, "an lz4 block of {} bytes", raw.len());
    let mut out = Vec::with_capacity(raw.len() + raw.len() / 255 + 16);
    let anchor = if raw.len() <= LAST {
        0
    } else {
        match l {
            Level::Fastest => greedy(raw, 5, &mut out),
            Level::Fast | Level::Default => greedy(raw, 1, &mut out),
            Level::Best => cheapest(raw, &mut out),
        }
    };
    sequence(raw, anchor, raw.len(), None, &mut out);
    out
}
/// The content of one bare block, at most `max` bytes.
pub fn unblock(z: &[u8], max: usize) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    append(&Block { z, stored: false }, usize::MAX, &mut out, 0, max)?;
    Ok(out)
}

/// Decode block `z` to `to`, `cap` bytes at most, after `hist` bytes that its matches may use. None when it is damaged or longer.
///
/// # Safety
/// `hist` bytes lie before `to`, `cap` bytes may be written there.
unsafe fn decode(z: &[u8], to: *mut u8, hist: usize, cap: usize) -> Option<usize> {
    // the rest of a length whose 4 bits are full
    #[inline(always)]
    fn more(z: &[u8], i: &mut usize) -> Option<usize> {
        let mut n = 0usize;
        loop {
            let x = *z.get(*i)?;
            *i += 1;
            n += x as usize;
            if x != 255 {
                return Some(n);
            }
        }
    }
    let (mut i, mut o) = (0usize, 0usize);
    let zp = z.as_ptr();
    // SAFETY: the short way runs only while 32 bytes of input and 64 of room are left, more than a step of it reads and writes;
    // the general way checks every length against what is left
    unsafe {
        loop {
            let mut near = z.len() - i >= 32 && cap - o >= 64;
            let t = *z.get(i)? as usize;
            i += 1;
            let mut n = t >> 4;
            if near && n < 15 {
                copy_nonoverlapping(zp.add(i), to.add(o), 16);
                i += n;
                o += n;
            } else {
                if n == 15 {
                    n += more(z, &mut i)?;
                }
                if n > z.len() - i || n > cap - o {
                    return None;
                }
                if z.len() - i - n >= 16 && cap - o - n >= 16 {
                    copy_over(zp.add(i), to.add(o), n);
                } else {
                    copy_nonoverlapping(zp.add(i), to.add(o), n);
                }
                i += n;
                o += n;
                if i == z.len() {
                    return Some(o);
                }
                if z.len() - i < 2 {
                    return None;
                }
                near = cap - o >= 32;
            }
            let dist = u16::from_le_bytes([*zp.add(i), *zp.add(i + 1)]) as usize;
            i += 2;
            if dist == 0 || dist > hist + o {
                return None;
            }
            let mut n = t & 15;
            let d = to.add(o);
            if near && n < 15 && dist >= 8 {
                let s = d.sub(dist);
                copy_nonoverlapping(s, d, 8);
                copy_nonoverlapping(s.add(8), d.add(8), 8);
                copy_nonoverlapping(s.add(16), d.add(16), 2);
                o += n + MIN;
                continue;
            }
            if n == 15 {
                n += more(z, &mut i)?;
            }
            n += MIN;
            if n > cap - o {
                return None;
            }
            if cap - o - n >= 16 {
                copy_back(d, dist, n);
            } else {
                copy_back_exact(d, dist, n);
            }
            o += n;
        }
    }
}

/// Write a sequence: the literals `raw[from..to]`, then the match (distance, length) unless it is the last.
#[inline(always)]
fn sequence(raw: &[u8], from: usize, to: usize, m: Option<(usize, usize)>, out: &mut Vec<u8>) {
    let lits = &raw[from..to];
    let (n, len) = (lits.len(), m.map_or(0, |(_, n)| n - MIN));
    out.reserve(n + n / 255 + len / 255 + 32);
    // SAFETY: room for the token, the literals (16 bytes at least), the distance and both lengths was reserved
    unsafe {
        let start = out.as_mut_ptr().add(out.len());
        let mut p = start;
        let more = |mut p: *mut u8, mut n: usize| {
            while n >= 255 {
                *p = 255;
                p = p.add(1);
                n -= 255;
            }
            *p = n as u8;
            p.add(1)
        };
        *p = ((n.min(15) << 4) | len.min(15)) as u8;
        p = p.add(1);
        if n < 15 && from + 16 <= raw.len() {
            copy_nonoverlapping(lits.as_ptr(), p, 16);
        } else {
            if n >= 15 {
                p = more(p, n - 15);
            }
            copy_nonoverlapping(lits.as_ptr(), p, n);
        }
        p = p.add(n);
        if let Some((dist, _)) = m {
            copy_nonoverlapping((dist as u16).to_le_bytes().as_ptr(), p, 2);
            p = p.add(2);
            if len >= 15 {
                p = more(p, len - 15);
            }
        }
        out.set_len(out.len() + p.offset_from(start) as usize);
    }
}

/// Take the first match found, by one table of the last place of every 5 bytes; the longer nothing is found, the larger the steps
/// (`skip` is the first one). Returns where the final literals start.
fn greedy(raw: &[u8], skip: usize, out: &mut Vec<u8>) -> usize {
    const BITS: u32 = 13;
    let hash = |x: u64| ((x << 24).wrapping_mul(0x9E3779B185EBCA87) >> (64 - BITS)) as usize;
    let mut last = [0u32; 1 << BITS];
    let (stop, end) = (raw.len() - LAST, raw.len() - TAIL);
    let (mut p, mut anchor) = (1usize, 0usize);
    while p <= stop {
        let mut tries = skip << 6;
        let mut a;
        loop {
            let h = hash(u64_at(raw, p));
            a = last[h] as usize;
            last[h] = p as u32;
            if p - a <= FAR && u32_at(raw, a) == u32_at(raw, p) {
                break;
            }
            p += tries >> 6;
            tries += 1;
            if p > stop {
                return anchor;
            }
        }
        while p > anchor && a > 0 && raw[a - 1] == raw[p - 1] {
            (a, p) = (a - 1, p - 1);
        }
        let n = MIN + common(raw, a + MIN, p + MIN, end);
        sequence(raw, anchor, p, Some((p - a, n)), out);
        p += n;
        anchor = p;
        if p <= stop {
            last[hash(u64_at(raw, p - 2))] = p as u32 - 2;
        }
    }
    anchor
}

/// The cheapest encoding with the matches a tree finds. A distance costs the same whatever it is, so the longest match at each
/// place is all there is to know; the costs are then summed from the end of a segment backwards.
/// Returns where the final literals start.
fn cheapest(raw: &[u8], out: &mut Vec<u8>) -> usize {
    const SEGMENT: usize = 128 << 10;
    /// a match that long is followed instead of searched again
    const LONG: usize = 256;
    let (stop, end) = (raw.len() - LAST, raw.len() - TAIL);
    let mut tree = Tree::new(raw.len(), FAR + 1, MIN, 64, LONG);
    let mut found = Vec::new();
    let mut best = vec![Match::default(); SEGMENT];
    // cost in bytes from here on, and the literals the cheapest encoding starts with
    let mut cost = vec![(0u32, 0u32); SEGMENT + 1];
    let mut anchor = 0;
    let mut from = 0;
    while from < raw.len() {
        let to = (from + SEGMENT).min(raw.len());
        let limit = end.min(to);
        let mut known = Match::default();
        for p in from..to {
            known.len = known.len.saturating_sub(1);
            if p > stop {
                known = Match::default();
            } else if known.len as usize >= LONG {
                tree.skip(raw, p, end);
            } else {
                found.clear();
                tree.find(raw, p, end, limit, &mut found);
                known = found.last().copied().unwrap_or_default();
            }
            best[p - from] = if known.len as usize >= MIN { known } else { Match::default() };
        }
        cost[to - from] = (0, 0);
        for i in (0..to - from).rev() {
            let (c, run) = (cost[i + 1].0 + 1, cost[i + 1].1 + 1);
            let mut here = (c + (run >= 15 && (run - 15) % 255 == 0) as u32, run);
            let Match { len: n, dist } = best[i];
            best[i].len = 1;
            if n > 0 {
                let mut take = |k: u32| {
                    let c = cost[i + k as usize].0 + 3 + if k >= 19 { (k - 19) / 255 + 1 } else { 0 };
                    if c <= here.0 {
                        here = (c, 0);
                        best[i] = Match { len: k, dist };
                    }
                };
                (MIN as u32..=n.min(18)).for_each(&mut take);
                if n > 18 {
                    // the longest one, and the longest one with a byte of length less
                    if n >= 19 + 255 {
                        take(19 + (n - 19) / 255 * 255 - 1);
                    }
                    take(n);
                }
            }
            cost[i] = here;
        }
        let mut p = from;
        while p < to {
            let Match { len: n, dist } = best[p - from];
            let n = n as usize;
            if n > 1 {
                sequence(raw, anchor, p, Some((dist as usize, n)), out);
                anchor = p + n;
            }
            p += n;
        }
        from = to;
    }
    anchor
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
                assert!(z.len() <= raw.len() + raw.len() / 1000 + 64);
                assert!(decompress(&z).unwrap() == raw);
                let b = block_with(&raw, l);
                assert!(unblock(&b, raw.len()).unwrap() == raw);
                assert!(raw.is_empty() || unblock(&b, raw.len() - 1).is_err());
            }
        }
    }

    #[test]
    fn by_hand() {
        // 3 literals, a match of 5 at distance 3, 5 literals
        assert_eq!(unblock(b"\x31abc\x03\x00\x5012345", 99).unwrap(), b"abcabcab12345");
        // distance 1, a length with one more byte; literals with one more byte
        assert_eq!(unblock(&[&b"\x1fa\x01\x00\x01\xf0\x00"[..], &[b'x'; 15]].concat(), 99).unwrap(), [vec![b'a'; 21], vec![b'x'; 15]].concat());
        assert_eq!(unblock(b"\x00", 0).unwrap(), b"");
        for bad in [&b""[..], b"\x31abc\x00\x00\x5012345", b"\x31abc\x04\x00\x5012345", b"\x31abc\x03\x00", b"\x31abc\x03", b"\xf0", b"\xf0\xff", b"\x50abcd"] {
            assert!(unblock(bad, 1000).is_err());
        }
        // linked blocks and block checksums, a stored block, a skippable frame, a legacy frame
        let mut z = b"\x04\x22\x4d\x18\x50\x40".to_vec();
        z.push((xxh32(&z[4..]) >> 8) as u8);
        for (b, stored) in [(&b"\x80abcdefgh"[..], 0u32), (b"\x01\x08\x00\x50vwxyz", 0), (b"end", 1 << 31)] {
            z.extend_from_slice(&(b.len() as u32 | stored).to_le_bytes());
            z.extend_from_slice(b);
            z.extend_from_slice(&xxh32(b).to_le_bytes());
        }
        z.extend_from_slice(&[0; 4]);
        z.extend_from_slice(b"\x5a\x2a\x4d\x18\x02\x00\x00\x00??");
        z.extend_from_slice(b"\x02\x21\x4c\x18\x03\x00\x00\x00\x20hi");
        assert_eq!(decompress(&z).unwrap(), b"abcdefghabcdevwxyzendhi");
        assert_eq!(decompress_max(&z, 23).unwrap().len(), 23);
        assert!(decompress_max(&z, 22).is_err());
        // blocks side by side that end in a long literal and a match right at their end
        let raw: Vec<u8> = (0..4u8).flat_map(|k| [vec![k; 1000], samples::text(65536 - 1018), vec![k + 9; 18]].concat()).collect();
        let mut z = b"\x04\x22\x4d\x18\x60\x40\x82".to_vec();
        for b in raw.chunks(65536) {
            let mut o = Vec::new();
            sequence(b, 0, 1, Some((1, 999)), &mut o);
            sequence(b, 1000, 65536 - 17, Some((1, 16)), &mut o);
            sequence(b, 65535, 65536, None, &mut o);
            z.extend_from_slice(&(o.len() as u32).to_le_bytes());
            z.extend_from_slice(&o);
        }
        z.extend_from_slice(&[0; 4]);
        assert!(decompress(&z).unwrap() == raw);
    }

    #[test]
    fn damage() {
        samples::damage(&compress(&samples::text(3000)), decompress);
        samples::damage(&compress_with(&samples::text(90_000), Level::Best), |z| decompress_max(z, 1 << 20));
        // without checksums, only a clean end is asked for
        let b = block(&samples::text(3000));
        samples::noise(&b, |z| drop(unblock(z, 5000)));
    }
}
