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
    ops: Vec<u8>,
    args: Vec<i64>,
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
        ensure!(nop >= 0 && p + nop as usize <= b.len(), "blob header truncated");
        let ops = b[p..p + nop as usize].to_vec();
        p += nop as usize;
        let args = (0..narg).map(|_| svlen(b, &mut p)).collect::<Result<_>>()?;
        v.push(Frame { flags, version, osize, ops, args });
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

/// Integers of `w` bytes from byte planes, each a raw deflate stream, over one or two series (FORMAT.md 5.2, versions 1-3)
fn iunzip(f: &Frame, z: &[u8], w: usize) -> Result<Vec<u8>> {
    ensure!((1..=3).contains(&f.version), "izip version {} (not supported)", f.version);
    ensure!(f.ops.len() == 1 && matches!(f.args.len(), 2 | 4), "izip header: version {}, {} ops, {} args", f.version, f.ops.len(), f.args.len());
    let n = f.osize as usize / w;
    let (mut y, mut p) = (vec![0u64; n], 0);
    for k in (0..w).filter(|k| f.ops[0] >> k & 1 != 0) {
        let (s, used) = he_zip::inflate_at(&z[p..])?;
        ensure!(s.len() == n, "izip plane {k}: {} of {n} values", s.len());
        p += used;
        y.iter_mut().zip(&s).for_each(|(y, &b)| *y |= (b as u64) << (8 * k));
    }
    const POS: i64 = 0x7fff_ffff_ffff_fff0;
    const NEG: i64 = POS + 1;
    const BOTH: i64 = POS + 2;
    // a difference with its sign in bit 0
    let both = |v: u64| if v & 1 == 0 { v >> 1 } else { (v >> 1).wrapping_neg() };
    let step = |slope: i64, v: u64| match slope {
        POS => Ok(v),
        NEG => Ok(v.wrapping_neg()),
        BOTH => Ok(both(v)),
        s => bail!("izip: slope {s} of two series"),
    };
    let (min, slope) = (f.args[0] as u64, f.args[1]);
    if f.args.len() == 4 {
        // each series starts from its min (0 is a value like any other: PRIMARY_ALIGNMENT_ID of an unaligned read)
        let mut last = [min, f.args[2] as u64];
        for y in &mut y {
            let s = (*y & 1) as usize;
            last[s] = last[s].wrapping_add(step(f.args[1 + 2 * s], *y >> 1)?);
            *y = last[s];
        }
    } else if matches!(slope, POS | NEG | BOTH) {
        let mut last = min;
        for (i, y) in y.iter_mut().enumerate() {
            if i > 0 {
                last = last.wrapping_add(step(slope, *y)?);
            }
            *y = last;
        }
    } else {
        y.iter_mut().enumerate().for_each(|(i, y)| *y = y.wrapping_add(min).wrapping_add((slope as u64).wrapping_mul(i as u64)));
    }
    Ok(y.iter().flat_map(|y| y.to_le_bytes().into_iter().take(w)).collect())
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
        Enc::Izip => match fr.first() {
            Some(f) if f.flags & 1 != 0 => data.to_vec(),
            Some(f) => iunzip(f, data, bits / 8)?,
            None => bail!("izip-encoded blob without header"),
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

impl Blob {
    /// 2-bit element `i`
    pub(crate) fn two(&self, i: usize) -> u8 {
        (self.data[i >> 2] >> (6 - 2 * (i & 3))) & 3
    }
    /// 1-bit element `i`
    pub(crate) fn bit(&self, i: usize) -> bool {
        self.data[i >> 3] >> (7 - (i & 7)) & 1 != 0
    }
    /// element `i` of a column of integers `w` bytes wide
    pub(crate) fn int(&self, i: usize, w: usize) -> i64 {
        int(&self.data[i * w..(i + 1) * w])
    }
}

/// a little-endian integer of 1 to 8 bytes: signed, but a byte (READ_TYPE) is taken as it is
pub(crate) fn int(b: &[u8]) -> i64 {
    let mut x = [if b.len() > 1 && b[b.len() - 1] & 0x80 != 0 { 0xff } else { 0 }; 8];
    x[..b.len()].copy_from_slice(b);
    i64::from_le_bytes(x)
}
