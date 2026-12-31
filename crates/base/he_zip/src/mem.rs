//! Whole buffers in memory. Above `PART` bytes the work is split into parts of a fixed size, done in parallel: gzip as members,
//! zlib / raw deflate as one stream whose parts end with a sync flush. The bytes do not depend on the threads.
use crate::backend::{deflate_part, raw_stream, zlib_stream};
use crate::member::{self, level, Sized, PART};
use crate::Level;
use std::io::{self, Read};

pub fn gzip(raw: &[u8]) -> Vec<u8> {
    gzip_with(raw, Level::Default)
}
pub fn gzip_with(raw: &[u8], l: Level) -> Vec<u8> {
    member::write_all(raw, l)
}

/// BGZF (the blocked gzip of BAM and bgzip, readable by any gunzip), ended by its end-of-file marker
pub fn bgzf(raw: &[u8]) -> Vec<u8> {
    member::bgzf_all(raw)
}

/// raw bytes a BGZF block holds at most
pub const BGZF_BLOCK: usize = crate::member::BGZF_PART;
/// BGZF's end-of-file marker
pub const BGZF_END: [u8; 28] = crate::member::BGZF_EOF;
/// One BGZF block holding `raw` (at most `BGZF_BLOCK` bytes), appended to `out`: for a writer that has to know where each block starts.
pub fn bgzf_block(raw: &[u8], l: Level, out: &mut Vec<u8>) {
    assert!(raw.len() <= BGZF_BLOCK, "a BGZF block of {} bytes", raw.len());
    crate::member::write_bgzf(raw, l, out);
}

/// every member of a gzip buffer (those that state their size inflated in parallel)
pub fn gunzip(z: &[u8]) -> io::Result<Vec<u8>> {
    match sized(z) {
        Some(ms) if ms.len() > 1 => {
            let parts = he_par::map(&ms, |m| -> io::Result<Vec<u8>> {
                let mut o = vec![0u8; m.isize];
                m.inflate(z, &mut o)?;
                Ok(o)
            });
            Ok(parts.into_iter().collect::<io::Result<Vec<_>>>()?.concat())
        }
        _ => decode(crate::backend::gz_stream(z), z.len() * 4),
    }
}

/// the members of `z` when every one states its size
fn sized(z: &[u8]) -> Option<Vec<Sized>> {
    let mut ms = Vec::new();
    let mut o = 0;
    while o < z.len() {
        let (len, bgzf) = member::stated(&z[o..])?;
        if len < 20 || o + len > z.len() {
            return None;
        }
        let isize = u32::from_le_bytes(z[o + len - 4..o + len].try_into().unwrap()) as usize;
        ms.push(Sized { at: o, len, isize, bgzf });
        o += len;
    }
    Some(ms)
}

pub fn zlib(raw: &[u8]) -> Vec<u8> {
    zlib_with(raw, Level::Default)
}
pub fn zlib_with(raw: &[u8], l: Level) -> Vec<u8> {
    // header: deflate, 32 KiB window, the level's class, no dictionary (a multiple of 31)
    let head: [u8; 2] = match l {
        Level::Fastest => [0x78, 0x01],
        Level::Fast => [0x78, 0x5e],
        Level::Default => [0x78, 0x9c],
        Level::Best => [0x78, 0xda],
    };
    let mut out = head.to_vec();
    out.extend_from_slice(&deflate_with(raw, l));
    out.extend_from_slice(&adler32(raw).to_be_bytes());
    out
}
pub fn unzlib(z: &[u8]) -> io::Result<Vec<u8>> {
    decode(zlib_stream(z), z.len() * 4)
}

/// raw deflate (no header, no checksum)
pub fn deflate(raw: &[u8]) -> Vec<u8> {
    deflate_with(raw, Level::Default)
}
pub fn deflate_with(raw: &[u8], l: Level) -> Vec<u8> {
    let n = raw.len().div_ceil(PART).max(1);
    let part = |i: usize| {
        let mut o = Vec::new();
        deflate_part(&raw[(i * PART).min(raw.len())..((i + 1) * PART).min(raw.len())], level(l), i + 1 == n, &mut o);
        o
    };
    if n == 1 {
        return part(0);
    }
    he_par::map_range(n, part).concat()
}
pub fn inflate(z: &[u8]) -> io::Result<Vec<u8>> {
    decode(raw_stream(z), z.len() * 4)
}
/// The raw deflate stream at the start of `z`, and the bytes it takes there (streams stored one after the other).
pub fn inflate_at(z: &[u8]) -> io::Result<(Vec<u8>, usize)> {
    let mut r = z;
    let v = decode(raw_stream(&mut r), z.len() * 2)?;
    Ok((v, z.len() - r.len()))
}

/// CRC-32 (gzip's)
pub fn crc32(b: &[u8]) -> u32 {
    crate::backend::crc32(b)
}

fn decode(mut d: impl Read, hint: usize) -> io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(hint);
    d.read_to_end(&mut out)?;
    Ok(out)
}

fn adler32(b: &[u8]) -> u32 {
    let (mut a, mut s) = (1u32, 0u32);
    for c in b.chunks(5552) {
        for &x in c {
            a += x as u32;
            s += a;
        }
        a %= 65521;
        s %= 65521;
    }
    (s << 16) | a
}
