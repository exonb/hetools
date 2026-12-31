//! Gzip members that state their size: he_zip's own (FEXTRA subfield `HZ`, u32 total length) and BGZF's (`BC`, u16 total - 1).
//! Any gunzip reads them as one stream; a reader that knows the sizes can inflate members apart, in parallel.
use crate::backend::{bad, crc32, deflate_part};
use crate::Level;
use std::io::{self, Read};

/// raw bytes per member: fixed, so the output does not depend on the threads
pub(crate) const PART: usize = 4 << 20;

const HEAD: usize = 20;

pub(crate) fn level(l: Level) -> u32 {
    match l {
        Level::Fastest => 1,
        Level::Fast => 3,
        Level::Default => 6,
        Level::Best => 9,
    }
}

/// One member holding `raw`, appended to `out`.
pub(crate) fn write(raw: &[u8], l: Level, out: &mut Vec<u8>) {
    let at = out.len();
    let xfl = match l {
        Level::Fastest | Level::Fast => 4,
        Level::Default => 0,
        Level::Best => 2,
    };
    out.extend_from_slice(&[0x1f, 0x8b, 8, 4, 0, 0, 0, 0, xfl, 255, 8, 0, b'H', b'Z', 4, 0, 0, 0, 0, 0]);
    deflate_part(raw, level(l), true, out);
    out.extend_from_slice(&crc32(raw).to_le_bytes());
    out.extend_from_slice(&(raw.len() as u32).to_le_bytes());
    let n = (out.len() - at) as u32;
    out[at + 16..at + HEAD].copy_from_slice(&n.to_le_bytes());
}

/// `raw` as members of `PART` bytes, compressed in parallel (one empty member for no bytes).
pub(crate) fn write_all(raw: &[u8], l: Level) -> Vec<u8> {
    if raw.len() <= PART {
        let mut out = Vec::with_capacity(raw.len() / 3 + 64);
        write(raw, l, &mut out);
        return out;
    }
    let parts = he_par::map_range(raw.len().div_ceil(PART), |i| {
        let mut o = Vec::new();
        write(&raw[i * PART..((i + 1) * PART).min(raw.len())], l, &mut o);
        o
    });
    parts.concat()
}

/// The size a member's header states (`BC` or `HZ`), from its first bytes (at least 12, the extra field when there is one);
/// None when it states none. `bgzf`: the size came from `BC`.
pub(crate) fn stated(h: &[u8]) -> Option<(usize, bool)> {
    if h.len() < 12 || h[0] != 0x1f || h[1] != 0x8b || h[2] != 8 || h[3] & 4 == 0 {
        return None;
    }
    let xlen = u16::from_le_bytes([h[10], h[11]]) as usize;
    let x = h.get(12..12 + xlen)?;
    let mut i = 0;
    while i + 4 <= x.len() {
        let len = u16::from_le_bytes([x[i + 2], x[i + 3]]) as usize;
        let v = x.get(i + 4..i + 4 + len)?;
        match (&x[i..i + 2], len) {
            (b"BC", 2) => return Some((u16::from_le_bytes([v[0], v[1]]) as usize + 1, true)),
            (b"HZ", 4) => return Some((u32::from_le_bytes(v.try_into().unwrap()) as usize, false)),
            _ => {}
        }
        i += 4 + len;
    }
    None
}

/// Read the next whole member onto the end of `buf`: Ok(None) at a clean end of the input; an error for a member that states no size.
pub(crate) fn read(r: &mut impl Read, buf: &mut Vec<u8>) -> io::Result<Option<Sized>> {
    let at = buf.len();
    buf.resize(at + 12, 0);
    let got = read_full(r, &mut buf[at..])?;
    if got == 0 {
        buf.truncate(at);
        return Ok(None);
    }
    if got < 12 {
        return Err(bad("gzip: truncated member header"));
    }
    if buf[at + 3] & 4 == 0 {
        return Err(bad("gzip: a member without its size (neither BGZF nor he_zip)"));
    }
    let xlen = u16::from_le_bytes([buf[at + 10], buf[at + 11]]) as usize;
    buf.resize(at + 12 + xlen, 0);
    r.read_exact(&mut buf[at + 12..]).map_err(|_| bad("gzip: truncated member header"))?;
    let (total, bgzf) = stated(&buf[at..]).ok_or_else(|| bad("gzip: a member without its size (neither BGZF nor he_zip)"))?;
    if total < 12 + xlen + 8 {
        return Err(bad("gzip: invalid member size"));
    }
    let left = total - 12 - xlen;
    if left <= 1 << 20 {
        buf.resize(at + total, 0);
        r.read_exact(&mut buf[at + 12 + xlen..]).map_err(|_| bad("gzip: truncated member"))?;
    } else if r.by_ref().take(left as u64).read_to_end(buf)? < left {
        // (memory for what is there, not for what a damaged header states)
        return Err(bad("gzip: truncated member"));
    }
    let m = &buf[at..];
    let isize = u32::from_le_bytes(m[total - 4..].try_into().unwrap()) as usize;
    if !possible(total, isize) {
        return Err(bad("gzip: invalid member size"));
    }
    Ok(Some(Sized { at, len: total, isize, bgzf }))
}

/// Whether a member of `len` bytes can hold `isize`: deflate makes 258 bytes of two bits at the best.
pub(crate) fn possible(len: usize, isize: usize) -> bool {
    isize / 1032 <= len
}

fn read_full(r: &mut impl Read, b: &mut [u8]) -> io::Result<usize> {
    let mut got = 0;
    while got < b.len() {
        match r.read(&mut b[got..]) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(got)
}

/// A member read into a buffer: where it starts, its length, the bytes it inflates to.
#[derive(Clone, Copy)]
pub(crate) struct Sized {
    pub(crate) at: usize,
    pub(crate) len: usize,
    pub(crate) isize: usize,
    pub(crate) bgzf: bool,
}

impl Sized {
    /// inflate into `out` (its size), the CRC checked
    pub(crate) fn inflate(&self, buf: &[u8], out: &mut [u8]) -> io::Result<()> {
        crate::backend::gunzip_member(&buf[self.at..self.at + self.len], out)
    }
    /// BGZF's end-of-file marker (an empty BGZF block)
    pub(crate) fn is_eof(&self) -> bool {
        self.bgzf && self.isize == 0
    }
}


/// raw bytes per BGZF block (its compressed size must fit 64 KiB)
pub(crate) const BGZF_PART: usize = 0xff00;

/// BGZF's end-of-file marker: an empty block
pub(crate) const BGZF_EOF: [u8; 28] = [0x1f, 0x8b, 8, 4, 0, 0, 0, 0, 0, 0xff, 6, 0, b'B', b'C', 2, 0, 0x1b, 0, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0];

/// One BGZF block holding `raw` (at most `BGZF_PART` bytes), appended to `out`.
pub(crate) fn write_bgzf(raw: &[u8], l: Level, out: &mut Vec<u8>) {
    let at = out.len();
    out.extend_from_slice(&[0x1f, 0x8b, 8, 4, 0, 0, 0, 0, 0, 0xff, 6, 0, b'B', b'C', 2, 0, 0, 0]);
    deflate_part(raw, level(l), true, out);
    out.extend_from_slice(&crc32(raw).to_le_bytes());
    out.extend_from_slice(&(raw.len() as u32).to_le_bytes());
    let n = (out.len() - at - 1) as u16;
    out[at + 16..at + 18].copy_from_slice(&n.to_le_bytes());
}

/// `raw` as BGZF (blocks compressed in parallel) with the end-of-file marker
pub(crate) fn bgzf_all(raw: &[u8]) -> Vec<u8> {
    let blocks: Vec<&[u8]> = raw.chunks(BGZF_PART).collect();
    let per = 64;
    let parts = he_par::map_range(blocks.len().div_ceil(per), |i| {
        let mut o = Vec::new();
        blocks[i * per..((i + 1) * per).min(blocks.len())].iter().for_each(|b| write_bgzf(b, Level::Default, &mut o));
        o
    });
    let mut out = parts.concat();
    out.extend_from_slice(&BGZF_EOF);
    out
}
