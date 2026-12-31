//! The .xz container, from the public .xz File Format specification.
//!
//! [`compress`] / [`decompress`]: any number of streams, padding between them, any number of blocks, the checks CRC32, CRC64 and
//! SHA-256 (another one is passed over, as the format allows), the filters LZMA2 and Delta. Blocks with a filter for the machine
//! code of some processor (BCJ) are refused.
//!
//! The blocks of a file are found by its index and decompressed in parallel. Large inputs are written as blocks, each with its
//! sizes and a CRC64, compressed in parallel.
use crate::backend::bad;
use crate::copy::{u32_at, u64_at, Part};
use crate::lzma::{self, over};
use crate::{crc32, Level};
use std::io;
use std::sync::LazyLock;

const HEAD: [u8; 6] = [0xfd, b'7', b'z', b'X', b'Z', 0];
const FOOT: [u8; 2] = *b"YZ";
const CRC64: u8 = 4;
const LZMA2: u64 = 0x21;
const DELTA: u64 = 3;

/// raw bytes of a block written
fn block_size(l: Level) -> usize {
    match l {
        Level::Fastest => 8 << 20,
        Level::Fast => 16 << 20,
        Level::Default => 24 << 20,
        Level::Best => 64 << 20,
    }
}

pub fn compress(raw: &[u8]) -> Vec<u8> {
    compress_with(raw, Level::Default)
}
pub fn compress_with(raw: &[u8], l: Level) -> Vec<u8> {
    let flags = [0, CRC64];
    let mut out = HEAD.to_vec();
    out.extend_from_slice(&flags);
    out.extend_from_slice(&crc32(&flags).to_le_bytes());
    let parts: Vec<&[u8]> = raw.chunks(block_size(l)).collect();
    let mut index = vec![0];
    put(&mut index, parts.len() as u64);
    for (b, raw) in he_par::map(&parts, |p| block(p, l)).iter().zip(&parts) {
        out.extend_from_slice(b);
        // (the size in the index leaves out the padding, which lies before the check)
        put(&mut index, b.len() as u64 + 8);
        put(&mut index, raw.len() as u64);
        pad(&mut out);
        out.extend_from_slice(&crc64(raw).to_le_bytes());
    }
    pad(&mut index);
    index.extend_from_slice(&crc32(&index).to_le_bytes());
    out.extend_from_slice(&index);
    let mut foot = (index.len() as u32 / 4 - 1).to_le_bytes().to_vec();
    foot.extend_from_slice(&flags);
    out.extend_from_slice(&crc32(&foot).to_le_bytes());
    out.extend_from_slice(&foot);
    out.extend_from_slice(&FOOT);
    out
}

/// header and data of a block
fn block(raw: &[u8], l: Level) -> Vec<u8> {
    let z = lzma::encode2(raw, l);
    // one filter, both sizes given
    let mut out = vec![0, 0xc0];
    put(&mut out, z.len() as u64);
    put(&mut out, raw.len() as u64);
    let dict = lzma::dict(l, raw.len());
    let k = dict.ilog2();
    put(&mut out, LZMA2);
    out.extend_from_slice(&[1, if dict.is_power_of_two() { 2 * (k - 12) } else { 2 * (k - 12) + 1 } as u8]);
    pad(&mut out);
    out[0] = (out.len() / 4) as u8;
    out.extend_from_slice(&crc32(&out).to_le_bytes());
    out.extend_from_slice(&z);
    out
}

fn pad(out: &mut Vec<u8>) {
    out.resize(out.len().next_multiple_of(4), 0);
}

/// Append a number, 7 bits to a byte, the lowest first.
fn put(out: &mut Vec<u8>, mut v: u64) {
    while v >= 128 {
        out.push(v as u8 | 128);
        v >>= 7;
    }
    out.push(v as u8);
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
    let blocks = blocks(z)?;
    let total = blocks.iter().try_fold(0u64, |s, b| s.checked_add(b.raw)).ok_or_else(|| bad("xz: sizes beyond any file"))?;
    if total > max as u64 {
        return Err(over(max));
    }
    let total = total as usize;
    // (sizes are only believed as far as the input could hold them at a common rate; beyond that the buffer grows with the content)
    if total <= z.len().saturating_mul(256) {
        out.reserve(total + SLACK);
        if blocks.len() > 1 {
            let starts = blocks.iter().scan(0, |at, b| Some(std::mem::replace(at, *at + b.raw as usize)));
            let places: Vec<(&Block, usize)> = blocks.iter().zip(starts).collect();
            let to = Part::new(out.as_mut_ptr());
            let done = he_par::map(&places, |&(b, at)| {
                // SAFETY: the block has its own `raw` bytes of the reserved room
                decode(z, b, |_, _| Ok((Part::new(unsafe { to.get().add(at) }), b.raw as usize)))
            });
            done.into_iter().collect::<io::Result<()>>()?;
            // SAFETY: every block was as long as the index said
            unsafe { out.set_len(total) };
            return Ok(());
        }
    }
    for b in &blocks {
        let base = out.len();
        decode(z, b, |n, more| {
            // SAFETY: n bytes of the block were written
            unsafe { out.set_len(base + n) };
            out.reserve(more + SLACK);
            Ok((Part::new(unsafe { out.as_mut_ptr().add(base) }), out.capacity() - base))
        })?;
        // SAFETY: as above
        unsafe { out.set_len(base + b.raw as usize) };
    }
    Ok(())
}

/// room behind a block that makes its last copies fast
const SLACK: usize = 300;

/// A block as the index of its stream has it: where it starts, its bytes without the padding, the bytes of its content, the kind
/// of its check.
struct Block {
    at: usize,
    size: usize,
    raw: u64,
    check: u8,
}

fn check_size(check: u8) -> usize {
    [0, 4, 4, 4, 8, 8, 8, 16, 16, 16, 32, 32, 32, 64, 64, 64][check as usize]
}

fn number(b: &[u8], at: &mut usize) -> io::Result<u64> {
    let mut v = 0;
    for k in 0..9 {
        let x = *b.get(*at).ok_or_else(|| bad("xz: a number is cut"))?;
        *at += 1;
        v |= (x as u64 & 127) << (7 * k);
        if x < 128 {
            if x == 0 && k > 0 {
                break;
            }
            return Ok(v);
        }
    }
    Err(bad("xz: a number that is not written as it has to be"))
}

/// The blocks of all streams, found from the end of the file backwards: padding, footer, index, header of each stream.
fn blocks(z: &[u8]) -> io::Result<Vec<Block>> {
    let mut streams = Vec::new();
    let mut end = z.len();
    if z.len() < 6 || z[..6] != HEAD {
        return Err(bad("xz: not an xz file"));
    }
    if !end.is_multiple_of(4) {
        return Err(bad("xz: the data ends early, or something follows it"));
    }
    while end > 0 {
        while end >= 4 && z[end - 4..end] == [0; 4] {
            end -= 4;
        }
        if end < 32 {
            return Err(bad("xz: no whole stream"));
        }
        let foot = &z[end - 12..end];
        if foot[10..] != FOOT || u32_at(foot, 0) != crc32(&foot[4..10]) {
            return Err(bad("xz: no end of a stream where one must be; the data ends early or is damaged"));
        }
        let flags = [foot[8], foot[9]];
        if flags[0] != 0 || flags[1] > 15 {
            return Err(bad("xz: a stream this version of the format does not define"));
        }
        let size = (u32_at(foot, 4) as usize).saturating_add(1).saturating_mul(4);
        let from = (end - 12).checked_sub(size).filter(|&i| i >= 12).ok_or_else(|| bad("xz: wrong size of the index"))?;
        let index = &z[from..end - 16];
        if u32_at(z, end - 16) != crc32(index) || index[0] != 0 {
            return Err(bad("xz: damaged index"));
        }
        let mut at = 1;
        let n = number(index, &mut at)?;
        if n > index.len() as u64 / 2 {
            return Err(bad("xz: damaged index"));
        }
        let mut list = Vec::with_capacity(n as usize);
        let mut sum = 0usize;
        for _ in 0..n {
            let size = number(index, &mut at)?;
            let raw = number(index, &mut at)?;
            if size < 5 || size > (from - 12 - sum) as u64 {
                return Err(bad("xz: the index does not fit the blocks"));
            }
            list.push(Block { at: sum, size: size as usize, raw, check: flags[1] });
            sum += (size as usize).next_multiple_of(4);
            if sum > from - 12 {
                return Err(bad("xz: the index does not fit the blocks"));
            }
        }
        if index.len() - at > 3 || index[at..].iter().any(|&x| x != 0) {
            return Err(bad("xz: damaged index"));
        }
        let start = from - sum;
        let head = &z[start - 12..start];
        if head[..6] != HEAD || head[6..8] != flags || u32_at(head, 8) != crc32(&flags) {
            return Err(bad("xz: the start of a stream does not fit its end"));
        }
        list.iter_mut().for_each(|b| b.at += start);
        streams.push(list);
        end = start - 12;
    }
    Ok(streams.into_iter().rev().flatten().collect())
}

/// Decode a block to where `place` says, and check it.
fn decode(z: &[u8], b: &Block, mut place: impl lzma::Place) -> io::Result<()> {
    let damaged = || bad("xz: damaged block header");
    let head = (z[b.at] as usize + 1) * 4;
    let tail = check_size(b.check);
    if z[b.at] == 0 || head + tail >= b.size {
        return Err(damaged());
    }
    let h = &z[b.at..b.at + head - 4];
    if crc32(h) != u32_at(z, b.at + head - 4) {
        return Err(damaged());
    }
    let size = b.size - head - tail;
    if h[1] & 0x3c != 0 {
        return Err(bad("xz: a block this version of the format does not define"));
    }
    let mut at = 2;
    for (bit, want) in [(0x40, size as u64), (0x80, b.raw)] {
        if h[1] & bit != 0 && number(h, &mut at)? != want {
            return Err(bad("xz: a block of another size than the index says"));
        }
    }
    let filters = h[1] as usize & 3;
    let mut deltas = Vec::new();
    let mut dict = 0;
    for i in 0..=filters {
        let id = number(h, &mut at)?;
        let n = number(h, &mut at)?;
        let props = h.get(at..).filter(|p| n <= p.len() as u64).ok_or_else(damaged)?;
        let props = &props[..n as usize];
        at += props.len();
        match (id, props) {
            (LZMA2, &[k]) if i == filters && k <= 40 => dict = if k == 40 { u32::MAX } else { (2 | (k as u32 & 1)) << (k / 2 + 11) },
            (DELTA, &[k]) if i < filters => deltas.push(k as usize + 1),
            (LZMA2 | DELTA, _) => return Err(damaged()),
            (4..=11, _) => return Err(bad("xz: filters for machine code (BCJ) are not supported")),
            _ => return Err(bad(format!("xz: filter {id:#x} is not supported"))),
        }
    }
    if h[at..].iter().any(|&x| x != 0) {
        return Err(damaged());
    }
    let from = b.at + head;
    let mut start = Part::new(std::ptr::null_mut());
    let (used, n) = lzma::chunks(&z[from..from + size], dict, b.raw as usize, |n, more| {
        let p = place(n, more)?;
        start = p.0;
        Ok(p)
    })?;
    if used != size || n as u64 != b.raw {
        return Err(bad("xz: a block of another size than the index says"));
    }
    // SAFETY: n bytes were written there (none when nothing was placed)
    let raw: &mut [u8] = if n == 0 { &mut [] } else { unsafe { std::slice::from_raw_parts_mut(start.get(), n) } };
    for d in deltas.into_iter().rev() {
        for i in d..raw.len() {
            raw[i] = raw[i].wrapping_add(raw[i - d]);
        }
    }
    let check = b.at + b.size.next_multiple_of(4) - tail;
    if z[from + size..check].iter().any(|&x| x != 0) {
        return Err(bad("xz: damaged padding"));
    }
    let check = &z[check..check + tail];
    let good = match b.check {
        1 => u32_at(check, 0) == crc32(raw),
        CRC64 => u64_at(check, 0) == crc64(raw),
        10 => check == he_hash::sha256(raw),
        _ => true,
    };
    if good { Ok(()) } else { Err(bad("xz: wrong checksum")) }
}

/// CRC-64 (ECMA-182, reflected), 16 bytes at a time
fn crc64(b: &[u8]) -> u64 {
    static T: LazyLock<Box<[[u64; 256]; 16]>> = LazyLock::new(|| {
        let mut t = Box::new([[0u64; 256]; 16]);
        for (i, x) in t[0].iter_mut().enumerate() {
            *x = (0..8).fold(i as u64, |c, _| c >> 1 ^ (0xC96C5795D7870F42 & 0u64.wrapping_sub(c & 1)));
        }
        for k in 1..16 {
            for i in 0..256 {
                let c = t[k - 1][i];
                t[k][i] = c >> 8 ^ t[0][c as usize & 255];
            }
        }
        t
    });
    let t = &**T;
    let mut c = !0u64;
    let (words, rest) = b.as_chunks::<16>();
    for w in words {
        let (x, y) = (u64_at(w, 0) ^ c, u64_at(w, 8));
        c = (0..8).fold(0, |c, k| c ^ t[15 - k][(x >> (8 * k)) as usize & 255] ^ t[7 - k][(y >> (8 * k)) as usize & 255]);
    }
    for &x in rest {
        c = c >> 8 ^ t[0][(c as u8 ^ x) as usize];
    }
    !c
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::samples;

    #[test]
    fn round_trips() {
        assert_eq!(crc64(b"123456789"), 0x995dc9bbdf1939fa);
        for raw in samples::all() {
            for l in [Level::Fastest, Level::Default] {
                let z = compress_with(&raw, l);
                assert!(z.len() <= raw.len() + raw.len() / 10000 + 80);
                assert!(decompress(&z).unwrap() == raw);
                assert!(raw.is_empty() || decompress_max(&z, raw.len() - 1).is_err());
                // two streams, padding behind each
                let z = [&z[..], &[0; 8], &z, &[0; 4]].concat();
                assert!(decompress(&z).unwrap() == [&raw[..], &raw].concat());
                assert!(decompress(&z[..z.len() - 1]).is_err() && decompress(&[&[0; 4], &z[..]].concat()).is_err());
            }
        }
        // several blocks
        let raw = samples::text(9_000_000);
        let z = compress_with(&raw, Level::Fastest);
        assert!(blocks(&z).unwrap().len() > 1 && decompress(&z).unwrap() == raw);
    }

    /// A file put together here with other checks and filters.
    #[test]
    fn by_hand() {
        let raw: Vec<u8> = (0..1000u32).flat_map(|i| (i * 3).to_le_bytes()).collect();
        let sub: Vec<u8> = raw.iter().enumerate().map(|(i, x)| x.wrapping_sub(if i >= 4 { raw[i - 4] } else { 0 })).collect();
        let file = |filters: &[u8], count: u8, content: &[u8], check: u8, sum: &[u8]| {
            let data = lzma::encode2(content, Level::Default);
            let mut b = vec![0, count - 1];
            b.extend_from_slice(filters);
            pad(&mut b);
            b[0] = (b.len() / 4) as u8;
            b.extend_from_slice(&crc32(&b).to_le_bytes());
            b.extend_from_slice(&data);
            let mut index = vec![0, 1];
            put(&mut index, (b.len() + sum.len()) as u64);
            put(&mut index, content.len() as u64);
            pad(&mut index);
            index.extend_from_slice(&crc32(&index).to_le_bytes());
            pad(&mut b);
            let mut z = [&HEAD[..], &[0, check], &crc32(&[0, check]).to_le_bytes(), &b, sum, &index].concat();
            let foot = [&(index.len() as u32 / 4 - 1).to_le_bytes()[..], &[0, check]].concat();
            z.extend_from_slice(&crc32(&foot).to_le_bytes());
            z.extend_from_slice(&foot);
            z.extend_from_slice(&FOOT);
            z
        };
        let sha = he_hash::sha256(&raw);
        assert!(decompress(&file(&[3, 1, 3, 0x21, 1, 20], 2, &sub, 10, &sha)).unwrap() == raw);
        assert!(decompress(&file(&[0x21, 1, 20], 1, &raw, 1, &crc32(&raw).to_le_bytes())).unwrap() == raw);
        assert!(decompress(&file(&[0x21, 1, 20], 1, &raw, 0, &[])).unwrap() == raw);
        assert!(decompress(&file(&[0x21, 1, 20], 1, &raw, 15, &[7; 64])).unwrap() == raw);
        for (filters, n) in [(&[0x21u8, 1, 41][..], 1), (&[3, 1, 3], 1), (&[4, 0, 0x21, 1, 20], 2), (&[0x21, 1, 20, 0x21, 1, 20], 2), (&[0x21, 1, 20, 1], 1)] {
            assert!(decompress(&file(filters, n, &raw, 0, &[])).is_err());
        }
        // a dictionary smaller than the distances used
        let far = [samples::text(5000), samples::text(5000)].concat();
        assert!(decompress(&file(&[0x21, 1, 0], 1, &far, 0, &[])).is_err());
    }

    #[test]
    fn damage() {
        samples::damage(&compress(&samples::text(3000)), |z| decompress_max(z, 1 << 20));
        samples::damage(&compress_with(&samples::text(200_000), Level::Fast), |z| decompress_max(z, 1 << 20));
    }
}
