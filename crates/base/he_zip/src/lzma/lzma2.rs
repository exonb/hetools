//! LZMA2: LZMA in chunks of up to 2 MiB raw and 64 KiB coded, each with its sizes, some of them just stored.
use super::dec::{Decoder, Out, Range, Stop};
use super::enc::{window, Coder};
use super::model::Props;
use super::{over, DICT_MIN, SLACK};
use crate::backend::bad;
use crate::copy::Part;
use crate::Level;
use std::io;

/// raw and coded bytes of a chunk at most
const RAW: usize = 1 << 21;
const CODED: usize = 1 << 16;

/// Where the content goes: asked before every chunk with the bytes written and the bytes to come, it gives the start of the
/// content and the room there.
pub(crate) trait Place: FnMut(usize, usize) -> io::Result<(Part, usize)> {}
impl<F: FnMut(usize, usize) -> io::Result<(Part, usize)>> Place for F {}

/// Decode the LZMA2 stream at the start of `z` into `out` (which becomes the content); the bytes of `z` used.
pub fn decode2(z: &[u8], dict: u32, max: usize, out: &mut Vec<u8>) -> io::Result<usize> {
    out.clear();
    let (used, n) = chunks(z, dict, max, |n, more| {
        // SAFETY: n bytes were written
        unsafe { out.set_len(n) };
        out.reserve(more + SLACK);
        Ok((Part::new(out.as_mut_ptr()), out.capacity()))
    })?;
    // SAFETY: as above
    unsafe { out.set_len(n) };
    Ok(used)
}

/// Decode chunks up to the end of the stream: the bytes of `z` used, the bytes of content, at most `max`.
pub(crate) fn chunks(z: &[u8], dict: u32, max: usize, mut place: impl Place) -> io::Result<(usize, usize)> {
    let cut = || bad("lzma2: the data ends early");
    let damaged = || bad("lzma2: damaged data");
    let dict = dict.max(DICT_MIN) as usize;
    let (mut at, mut pos, mut base) = (0usize, 0usize, 0usize);
    let mut d: Option<Decoder> = None;
    let mut props = Props::default();
    // what the next chunk has to bring: a new dictionary, parameters, a new state
    let (mut need_dict, mut need_props, mut need_state) = (true, true, true);
    loop {
        let c = *z.get(at).ok_or_else(cut)?;
        if c == 0 {
            return Ok((at + 1, pos));
        }
        if c == 1 || c >= 0xe0 {
            (need_dict, need_props, need_state) = (false, true, true);
            base = pos;
        } else if need_dict {
            return Err(damaged());
        }
        if c < 0x80 {
            // stored
            if c > 2 {
                return Err(damaged());
            }
            let h = z.get(at + 1..at + 3).ok_or_else(cut)?;
            let n = u16::from_be_bytes([h[0], h[1]]) as usize + 1;
            let b = z.get(at + 3..at + 3 + n).ok_or_else(cut)?;
            if n > max - pos {
                return Err(over(max));
            }
            let (to, room) = place(pos, n)?;
            if n > room - pos {
                return Err(damaged());
            }
            // SAFETY: the room was checked
            unsafe { std::ptr::copy_nonoverlapping(b.as_ptr(), to.get().add(pos), n) };
            (at, pos) = (at + 3 + n, pos + n);
            continue;
        }
        let h = z.get(at + 1..at + 5).ok_or_else(cut)?;
        let raw = ((c as usize & 31) << 16 | (h[0] as usize) << 8 | h[1] as usize) + 1;
        let coded = u16::from_be_bytes([h[2], h[3]]) as usize + 1;
        at += 5;
        if c >= 0xc0 {
            props = z.get(at).ok_or_else(cut).and_then(|&b| Props::from_byte(b).filter(|p| p.lc + p.lp <= 4).ok_or_else(damaged))?;
            need_props = false;
            at += 1;
        } else if need_props {
            return Err(damaged());
        }
        if c >= 0xa0 {
            match &mut d {
                Some(d) => d.reset(props),
                _ => d = Some(Decoder::new(props)),
            }
            need_state = false;
        } else if need_state {
            return Err(damaged());
        }
        let end = at + coded;
        if end > z.len() {
            return Err(cut());
        }
        if raw > max - pos {
            return Err(over(max));
        }
        let (to, room) = place(pos, raw)?;
        if raw > room - pos {
            return Err(damaged());
        }
        let mut rc = Range::new(z, at).filter(|r| r.at <= end).ok_or_else(damaged)?;
        let mut o = Out { to: to.get(), base, pos, limit: pos + raw, room, dict };
        // SAFETY: the room is what `place` gave, `pos` bytes of it are written
        let stop = unsafe { d.as_mut().unwrap().stream(z, end, &mut rc, &mut o) };
        if stop != Some(Stop::Full) || rc.at != end || !rc.finished() {
            return Err(damaged());
        }
        (at, pos) = (end, pos + raw);
    }
}

/// The LZMA2 stream of `raw`, for a dictionary of [`super::dict`].
pub fn encode2(raw: &[u8], l: Level) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() / 2 + 64);
    let mut c = Coder::new(raw, window(l), l);
    let mut from = 0;
    // what the next chunk says anew: 3 the dictionary, 2 the parameters, 1 the state
    let mut anew = 3u8;
    while from < raw.len() {
        let z = c.chunk(RAW, CODED);
        let n = c.pos() - from;
        if z.len() < n {
            let size = n - 1;
            out.push(0x80 | anew << 5 | (size >> 16) as u8);
            out.extend_from_slice(&(size as u16).to_be_bytes());
            out.extend_from_slice(&((z.len() - 1) as u16).to_be_bytes());
            if anew >= 2 {
                out.push(Props::default().byte());
            }
            out.extend_from_slice(&z);
            anew = 0;
        } else {
            for b in raw[from..from + n].chunks(CODED) {
                out.push(if anew == 3 { 1 } else { 2 });
                out.extend_from_slice(&((b.len() - 1) as u16).to_be_bytes());
                out.extend_from_slice(b);
                // (the parameters are still to be said when no chunk said them yet)
                anew = if anew >= 2 { 2 } else { 1 };
            }
            c.forget();
        }
        from += n;
    }
    out.push(0);
    out
}
