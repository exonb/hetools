//! A blob: v1 or v2 header, transform headers, page map (row lengths and shared data records), data; decoded to
//! its elements and the (offset, length) of each row in elements.
use crate::col::Enc;
use anyhow::{bail, ensure, Result};

pub(crate) struct Blob {
    /// decoded data (elements packed as stored: 2 bits for 2na, a byte for 4na / quality)
    pub data: Vec<u8>,
    /// per row: offset and length in elements
    pub rows: Vec<(u32, u32)>,
}

/// signed variable-length integer of the transform headers (big-endian 7-bit groups, sign in bit 6 of byte 0)
fn svlen(b: &[u8], p: &mut usize) -> Result<i64> {
    ensure!(*p < b.len(), "blob header truncated");
    let x = b[*p];
    *p += 1;
    let (neg, mut y) = (x & 0x40 != 0, (x & 0x3f) as i64);
    if x & 0x80 != 0 {
        loop {
            ensure!(*p < b.len(), "blob header truncated");
            let x = b[*p];
            *p += 1;
            y = (y << 7) | (x & 0x7f) as i64;
            if x & 0x80 == 0 {
                break;
            }
        }
    }
    Ok(if neg { -y } else { y })
}

/// unsigned variable-length integer of page maps
fn uvlen(b: &[u8], p: &mut usize) -> Result<u64> {
    let mut y = 0u64;
    loop {
        ensure!(*p < b.len(), "page map truncated");
        let x = b[*p];
        *p += 1;
        y = (y << 7) | (x & 0x7f) as u64;
        if x & 0x80 == 0 {
            return Ok(y);
        }
    }
}

struct Frame {
    flags: u8,
    version: u8,
    osize: i64,
}

fn frames(b: &[u8]) -> Result<Vec<Frame>> {
    if b.is_empty() {
        return Ok(vec![]);
    }
    ensure!(b[0] == 0, "blob headers: serialization version {}", b[0]);
    let (mut p, mut v) = (1, vec![]);
    while p < b.len() {
        ensure!(p + 2 <= b.len(), "blob header truncated");
        let (flags, version) = (b[p], b[p + 1]);
        p += 2;
        let _fmt = svlen(b, &mut p)?;
        let osize = svlen(b, &mut p)?;
        let (nop, narg) = (svlen(b, &mut p)?, svlen(b, &mut p)?);
        p += nop as usize;
        for _ in 0..narg {
            svlen(b, &mut p)?;
        }
        v.push(Frame { flags, version, osize });
    }
    Ok(v)
}

/// (offset, length) in elements of each of `rows` rows from a page map
fn page_map(m: &[u8], rows: usize) -> Result<Vec<(u32, u32)>> {
    ensure!(!m.is_empty(), "page map empty");
    let (variant, version) = (m[0] & 3, m[0] >> 2);
    ensure!(version <= 2, "page map version {version}");
    let mut p = 1;
    // leading counts, never deflated
    let nfix = [1, 2, 1, 2][variant as usize];
    let head: Vec<u64> = (0..nfix).map(|_| uvlen(m, &mut p)).collect::<Result<_>>()?;
    let body: Vec<u8> = if version >= 1 && !(variant == 0 && version == 1) { he_zip::inflate(&m[p..])? } else { m[p..].to_vec() };
    let mut q = 0;
    let mut list = |n: u64| -> Result<Vec<u64>> { (0..n).map(|_| uvlen(&body, &mut q)).collect() };
    let (lens, runs): (Vec<u64>, Vec<u64>) = match variant {
        0 => (vec![head[0]; rows], vec![1; rows]),
        1 => (vec![head[0]; rows], list(head[1])?),
        2 => {
            let (l, r) = (list(head[0])?, list(head[0])?);
            (l.iter().zip(&r).flat_map(|(&l, &r)| std::iter::repeat_n(l, r as usize)).collect(), vec![1; rows])
        }
        _ => {
            let (l, r) = (list(head[0])?, list(head[0])?);
            let d = list(head[1])?;
            (l.iter().zip(&r).flat_map(|(&l, &r)| std::iter::repeat_n(l, r as usize)).collect(), d)
        }
    };
    ensure!(lens.len() == rows, "page map: {} row lengths for {rows} rows", lens.len());
    if version == 2 && (variant == 0 || variant == 2) {
        let offs = list(rows as u64)?;
        return Ok(offs.into_iter().zip(lens).map(|(o, l)| (o as u32, l as u32)).collect());
    }
    // consecutive rows of one data record share its bytes
    let (mut out, mut o, mut r) = (Vec::with_capacity(rows), 0u64, 0usize);
    for k in runs {
        ensure!(r < rows, "page map: data records past the rows");
        let l = lens[r];
        for _ in 0..k {
            ensure!(r < rows, "page map: data records past the rows");
            out.push((o as u32, lens[r] as u32));
            r += 1;
        }
        o += l;
    }
    ensure!(r == rows, "page map covers {r} of {rows} rows");
    Ok(out)
}

/// Decode a blob of `rows` rows whose elements are `bits` wide.
pub(crate) fn decode(raw: &[u8], rows: usize, bits: usize, enc: Enc) -> Result<Blob> {
    ensure!(!raw.is_empty(), "empty blob");
    let h = raw[0];
    let (adjust, hdr, map, data, fixed): (usize, &[u8], &[u8], &[u8], Option<u64>) = if h & 0x80 == 0 {
        let rls = [1, 2, 4, 0][((h >> 5) & 3) as usize];
        ensure!(raw.len() > rls, "blob truncated");
        let rl = if rls == 0 { 1 } else { raw[1..1 + rls].iter().rev().fold(0u64, |a, &b| (a << 8) | b as u64) };
        (((h >> 2) & 7) as usize, &[], &[], &raw[1 + rls..], Some(rl))
    } else {
        ensure!(h >> 6 == 2, "blob header {h:#x}");
        ensure!(h & 8 == 0, "big-endian blob (not supported)");
        let (hs, ms, off) = match (h >> 4) & 3 {
            0 => (raw[1] as usize, raw[2] as usize, 3),
            1 => (raw[1] as usize, u16::from_le_bytes([raw[2], raw[3]]) as usize, 4),
            2 => (raw[1] as usize, u32::from_le_bytes(raw[2..6].try_into()?) as usize, 6),
            _ => (u32::from_le_bytes(raw[1..5].try_into()?) as usize, u32::from_le_bytes(raw[5..9].try_into()?) as usize, 9),
        };
        ensure!(raw.len() >= off + hs + ms, "blob truncated");
        ((8 - (h & 7) as usize) & 7, &raw[off..off + hs], &raw[off + hs..off + hs + ms], &raw[off + hs + ms..], None)
    };
    let fr = frames(hdr)?;
    let data = match enc {
        Enc::Raw => data.to_vec(),
        Enc::Zip => match fr.first() {
            Some(f) if f.flags & 1 != 0 => data.to_vec(),
            Some(f) if f.version == 1 || f.version == 2 => {
                let d = he_zip::inflate(data)?;
                ensure!(d.len() as i64 == f.osize, "unzip: {} bytes, header says {}", d.len(), f.osize);
                d
            }
            Some(f) => bail!("unzip version {}", f.version),
            None => bail!("zip-encoded blob without header"),
        },
    };
    // element count: a stored blob's adjust drops unused bits of its last byte; a decoded one is whole bytes
    let nbits = data.len() * 8 - if enc == Enc::Raw { adjust } else { 0 };
    let elems = (nbits / bits) as u64;
    let rows_v = if !map.is_empty() {
        page_map(map, rows)?
    } else {
        let rl = fixed.unwrap_or(if rows == 0 { 0 } else { elems / rows as u64 });
        (0..rows as u64).map(|r| ((r * rl) as u32, rl as u32)).collect()
    };
    if let Some(&(o, l)) = rows_v.last() {
        ensure!(o as u64 + l as u64 <= elems, "blob rows past its {elems} elements");
    }
    Ok(Blob { data, rows: rows_v })
}
