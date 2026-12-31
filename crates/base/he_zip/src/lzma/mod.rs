//! LZMA and LZMA2, from the public domain LZMA specification (LZMA SDK) and, for the chunks of LZMA2, from public descriptions of
//! that format; there is no official one.
//!
//! [`compress`] / [`decompress`]: `.lzma` files (one stream with its header). Containers keep parameters and sizes themselves and
//! use the bare streams: [`encode`] / [`decode`] for LZMA, [`encode2`] / [`decode2`] for LZMA2; `.xz` files are in [`crate::xz`].
//!
//! `Fastest` and `Fast` take matches as they are found, `Default` and `Best` search trees and weigh whole runs of matches; `Best`
//! looks longer and farther back. One stream is the work of one thread; decompression too.
mod dec;
mod enc;
mod lzma2;
mod model;
mod parse;

pub use lzma2::{decode2, encode2};
pub(crate) use lzma2::{chunks, Place};
pub use model::Props;

use crate::backend::bad;
use crate::copy::{u32_at, u64_at};
use crate::Level;
use dec::{Decoder, Out, Range, Stop};
use std::io;

/// smallest dictionary there is
const DICT_MIN: u32 = 1 << 12;

pub fn compress(raw: &[u8]) -> Vec<u8> {
    compress_with(raw, Level::Default)
}
pub fn compress_with(raw: &[u8], l: Level) -> Vec<u8> {
    let p = Props::default();
    let mut out = vec![p.byte()];
    out.extend_from_slice(&dict(l, raw.len()).to_le_bytes());
    out.extend_from_slice(&(raw.len() as u64).to_le_bytes());
    out.extend_from_slice(&encode(raw, l, false));
    out
}

/// the dictionary that `level` uses for `n` bytes (the decoder has to be told): 2^k or 3 * 2^k
pub fn dict(l: Level, n: usize) -> u32 {
    let most = enc::window(l);
    let mut d = DICT_MIN;
    while (d as usize) < n.min(most) {
        d = if d.is_power_of_two() { d / 2 * 3 } else { d / 3 * 4 };
    }
    d
}

/// The bare LZMA stream of `raw` (parameters `Props::default()`, dictionary [`dict`]), with an end marker or without.
pub fn encode(raw: &[u8], l: Level, marker: bool) -> Vec<u8> {
    enc::stream(raw, l, marker)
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
    let head = z.get(..13).ok_or_else(|| bad("lzma: the data ends early"))?;
    let props = Props::from_byte(head[0]).ok_or_else(|| bad("lzma: not an lzma file"))?;
    let size = Some(u64_at(head, 5)).filter(|&n| n != u64::MAX);
    let used = decode(&z[13..], props, u32_at(head, 1), size, max, out)?;
    if 13 + used != z.len() {
        return Err(bad("lzma: more data behind the end of the stream"));
    }
    Ok(())
}

/// Decode the bare LZMA stream at the start of `z` into `out` (which becomes the content); the bytes of `z` used. Without a `size`
/// the stream has to end with a marker; with one it may.
pub fn decode(z: &[u8], props: Props, dict: u32, size: Option<u64>, max: usize, out: &mut Vec<u8>) -> io::Result<usize> {
    let damaged = || bad("lzma: damaged data, or its end is missing");
    out.clear();
    if props.lc > 8 || props.lp > 4 || props.pb > 4 {
        return Err(bad("lzma: parameters that do not exist"));
    }
    if size.is_some_and(|n| n > max as u64) {
        return Err(over(max));
    }
    let limit = size.map_or(max, |n| n as usize);
    let mut rc = Range::new(z, 0).ok_or_else(damaged)?;
    let mut d = Decoder::new(props);
    let dict = dict.max(DICT_MIN) as usize;
    // (a stated size is believed as far as the input could hold it at a common rate)
    out.reserve(limit.min(z.len().saturating_mul(16)).saturating_add(SLACK));
    let mut pos = 0;
    loop {
        let mut o = Out { to: out.as_mut_ptr(), base: 0, pos, limit, room: out.capacity(), dict };
        // SAFETY: the room is that of `out`, `pos` bytes of it are written
        let stop = unsafe { d.stream(z, z.len(), &mut rc, &mut o) };
        // SAFETY: as said
        unsafe { out.set_len(o.pos) };
        pos = o.pos;
        match stop.ok_or_else(damaged)? {
            Stop::Room => out.reserve(pos.max(1 << 16)),
            Stop::Marker if rc.finished() && size.is_none_or(|n| n == pos as u64) => return Ok(rc.at),
            Stop::Full if size.is_some() && rc.finished() => return Ok(rc.at),
            Stop::Full => {
                // only the marker can follow: a symbol more, for which there is no place
                out.reserve(1);
                let mut o = Out { to: out.as_mut_ptr(), base: 0, pos, limit: pos + 1, room: out.capacity(), dict };
                // SAFETY: as above, one byte more
                return match unsafe { d.stream(z, z.len(), &mut rc, &mut o) } {
                    Some(Stop::Marker) if rc.finished() && o.pos == pos => Ok(rc.at),
                    Some(_) if size.is_none() => Err(over(max)),
                    _ => Err(damaged()),
                };
            }
            _ => return Err(damaged()),
        }
    }
}

/// room behind the content that makes the last copies fast
const SLACK: usize = model::MAX + 16;

pub(crate) fn over(max: usize) -> io::Error {
    bad(format!("the content exceeds the limit of {max} bytes"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::samples;

    #[test]
    fn round_trips() {
        for raw in samples::all() {
            for l in samples::LEVELS {
                assert!(decompress(&compress_with(&raw, l)).unwrap() == raw);
                let z = encode2(&raw, l);
                assert!(z.len() <= raw.len() + raw.len() / 10000 + 16);
                let mut out = Vec::new();
                assert_eq!(decode2(&[&z[..], b"xx"].concat(), dict(l, raw.len()), raw.len(), &mut out).unwrap(), z.len());
                assert!(out == raw);
                assert!(raw.is_empty() || decode2(&z, u32::MAX, raw.len() - 1, &mut out).is_err());
            }
            // the end marker, with and without a size
            let z = encode(&raw, Level::Fast, true);
            for size in [None, Some(raw.len() as u64)] {
                let mut out = Vec::new();
                assert_eq!(decode(&z, Props::default(), u32::MAX, size, raw.len(), &mut out).unwrap(), z.len());
                assert!(out == raw);
            }
            assert!(decode(&z, Props::default(), u32::MAX, Some(raw.len() as u64 + 1), usize::MAX, &mut Vec::new()).is_err());
        }
    }

    #[test]
    fn damage() {
        // (LZMA has no checksum: damage may go unseen, but neither a cut nor anything unsafe)
        for l in [Level::Fast, Level::Default] {
            let raw = samples::text(20_000);
            let (a, b) = (compress_with(&raw, l), encode2(&raw, l));
            for n in 0..a.len() {
                assert!(decompress(&a[..n]).is_err());
            }
            for n in 0..b.len() {
                assert!(decode2(&b[..n], 1 << 20, 1 << 20, &mut Vec::new()).is_err());
            }
            samples::noise(&a, |z| drop(decompress_max(z, 1 << 20)));
            samples::noise(&b, |z| drop(decode2(z, 1 << 20, 1 << 20, &mut Vec::new())));
        }
        assert!(decompress(b"\xe1\0\0\0\0").is_err());
    }
}
