//! A physical column: its index (`idx` header, `idx0` journal, `idx1` blocks, `idx2` block entries) expanded at
//! open into the location of every blob, and its encoding (`md/cur` `schema@expr`).
use crate::kar::{Kar, NATIVE};
use crate::meta;
use anyhow::{bail, ensure, Context, Result};

/// A blob: rows `start .. start + span`, bytes at `off` (absolute in the archive), `size` without checksum.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Loc {
    pub start: i64,
    pub span: u64,
    pub off: u64,
    pub size: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Enc {
    Raw,
    Zip,
    Izip,
}

pub(crate) struct Column {
    pub blobs: Vec<Loc>,
    pub enc: Enc,
}

fn u32at(b: &[u8], p: usize) -> u32 {
    u32::from_le_bytes(b[p..p + 4].try_into().unwrap())
}
fn u64at(b: &[u8], p: usize) -> u64 {
    u64::from_le_bytes(b[p..p + 8].try_into().unwrap())
}

/// (start id, span, page, size) of the blobs of one idx1 block
fn block(i2: &[u8], pg: u64, gen: u32, range: u32, sid: i64) -> Result<Vec<(i64, u64, u64, u32)>> {
    let (size, it, pt) = ((gen & 0x07ff_ffff) as usize, (gen >> 27) & 3, (gen >> 29) & 3);
    ensure!(gen >> 31 == 0, "compressed idx2 block (not supported)");
    let p0 = pg as usize;
    if it == 3 && pt == 3 {
        ensure!(i2.len() >= p0 + 12, "idx2 truncated");
        let (pg0, sz) = (u64at(i2, p0), u32at(i2, p0 + 8));
        let per = range as u64 / size as u64;
        return Ok((0..size as u64).map(|k| (sid + (k * per) as i64, per, pg0 + sz as u64 * k, sz)).collect());
    }
    ensure!(i2.len() >= p0 + size, "idx2 truncated");
    let b = &i2[p0..p0 + size];
    // per type: header bytes, u64 per entry, u32 per entry (id side; the page side's Predictable header is 12)
    let hdr = |t: u32, pgs: bool| [0, 4, 8, if pgs { 12 } else { 0 }][t as usize];
    let d = |t: u32| [8, 8, 0, 0][t as usize];
    let s = |t: u32| [4, 0, 4, 0][t as usize];
    let per = d(it) + s(it) + d(pt) + s(pt);
    ensure!(per > 0, "idx2 block without entries");
    let n = (size - hdr(it, false) - hdr(pt, true)) / per;
    ensure!(hdr(it, false) + hdr(pt, true) + n * per == size, "idx2 block size");
    let mut p = 0;
    let ih = &b[p..p + hdr(it, false)];
    p += ih.len();
    let ph = &b[p..p + hdr(pt, true)];
    p += ph.len();
    let take = |p: &mut usize, w: usize| -> Vec<u64> {
        let v = (0..n).map(|i| if w == 8 { u64at(b, *p + 8 * i) } else { u32at(b, *p + 4 * i) as u64 }).collect();
        *p += w * n;
        v
    };
    let (id_d, pg_d) = (if d(it) > 0 { take(&mut p, 8) } else { vec![] }, if d(pt) > 0 { take(&mut p, 8) } else { vec![] });
    let (id_s, pg_s) = (if s(it) > 0 { take(&mut p, 4) } else { vec![] }, if s(pt) > 0 { take(&mut p, 4) } else { vec![] });
    // (start, span) of entry i for a type
    let expand = |t: u32, h: &[u8], dd: &[u64], ss: &[u64], pred: (u64, u64)| -> Vec<(u64, u64)> {
        match t {
            0 => (0..n).map(|i| (dd[i], ss[i])).collect(),
            1 => (0..n).map(|i| (dd[i], u32at(h, 0) as u64)).collect(),
            2 => {
                let mut x = u64at(h, 0);
                (0..n)
                    .map(|i| {
                        let r = (x, ss[i]);
                        x += ss[i];
                        r
                    })
                    .collect()
            }
            _ => (0..n as u64).map(|i| (pred.0 + pred.1 * i, pred.1)).collect(),
        }
    };
    let ids = expand(it, ih, &id_d, &id_s, (sid as u64, range as u64 / n.max(1) as u64));
    let pgs = expand(pt, ph, &pg_d, &pg_s, if pt == 3 { (u64at(ph, 0), u32at(ph, 8) as u64) } else { (0, 0) });
    Ok(ids.into_iter().zip(pgs).map(|((a, b), (c, d))| (a as i64, b, c, d as u32)).collect())
}

impl Column {
    /// the column in directory `dir` (e.g. `tbl/SEQUENCE/col/READ`)
    pub(crate) fn open(k: &Kar, dir: &str) -> Result<Column> {
        let md = meta::parse(&k.read_all(&format!("{dir}/md/cur"))?)?;
        let expr = meta::find(&md, "schema").and_then(|n| n.attr("expr")).map(|e| String::from_utf8_lossy(e).into_owned()).unwrap_or_default();
        let enc = if expr.is_empty() {
            Enc::Raw
        } else if expr.contains("delta") {
            bail!("{dir}: encoding {expr} (not supported yet)")
        } else if expr.contains("izip_encoding") {
            Enc::Izip
        } else if expr.contains("zip_encoding") || expr.contains("bool_encoding") {
            Enc::Zip
        } else {
            bail!("{dir}: encoding {expr} (not supported)")
        };
        let i1 = k.read_all(&format!("{dir}/idx1"))?;
        ensure!(i1.len() >= 8 && u32at(&i1, 0) == NATIVE, "{dir}/idx1: byte order");
        // (data size bound, idx2 size bound, idx0 count, blocks, page size, checksum, first block in idx1)
        let (data_eof, idx2_eof, idx0_n, nblk, pgsz, cs, b0) = if u32at(&i1, 4) == 1 {
            (u64at(&i1, 8), u64at(&i1, 16), None, u32at(&i1, 24), u32at(&i1, 28), i1[32], 40)
        } else {
            let h = k.read_all(&format!("{dir}/idx"))?;
            ensure!(h.len() >= 37 && u32at(&h, 0) == NATIVE, "{dir}/idx: header");
            match u32at(&h, 4) {
                2 => (u64at(&h, 8), u64at(&h, 16), None, u32at(&h, 28), u32at(&h, 32), h[36], 8),
                3 => (u64at(&h, 8), u64at(&h, 16), Some(u32at(&h, 24)), u32at(&h, 28), u32at(&h, 32), h[36], 8),
                v => bail!("{dir}/idx: version {v}"),
            }
        };
        let ck = match cs {
            0 => 0,
            1 => 4,
            2 => 16,
            c => bail!("{dir}: checksum type {c}"),
        };
        let (doff, dsize) = k.file(&format!("{dir}/data")).with_context(|| format!("{dir}/data missing"))?;
        ensure!(data_eof <= dsize, "{dir}/data shorter than its index says");
        let i2 = if idx2_eof > 0 { k.read(&format!("{dir}/idx2"), 0, idx2_eof as usize)? } else { vec![] };
        let mut ent: Vec<(i64, u64, u64, u32)> = vec![];
        for b in 0..nblk as usize {
            let p = b0 + 24 * b;
            ensure!(i1.len() >= p + 24, "{dir}/idx1 truncated");
            ent.extend(block(&i2, u64at(&i1, p), u32at(&i1, p + 8), u32at(&i1, p + 12), u64at(&i1, p + 16) as i64)?);
        }
        // idx0: a journal of single blobs, later entries replacing earlier ones of the same rows
        let i0 = k.file(&format!("{dir}/idx0")).map_or(Ok(vec![]), |(_, s)| if s == 0 { Ok(vec![]) } else { k.read_all(&format!("{dir}/idx0")) })?;
        let n0 = idx0_n.map_or(i0.len() / 24, |n| n as usize);
        for i in 0..n0.min(i0.len() / 24) {
            let p = 24 * i;
            let (pg, gen, range, sid) = (u64at(&i0, p), u32at(&i0, p + 8), u32at(&i0, p + 12), u64at(&i0, p + 16) as i64);
            ent.retain(|e| !(e.0 == sid && e.1 == range as u64));
            if gen >> 31 == 0 {
                ent.push((sid, range as u64, pg, gen & 0x7fff_ffff));
            }
        }
        ent.sort_by_key(|e| e.0);
        let blobs = ent
            .into_iter()
            .map(|(start, span, pg, size)| {
                let off = pg * pgsz as u64;
                ensure!(off + size as u64 <= data_eof && size as usize >= ck, "{dir}: blob past the data");
                Ok(Loc { start, span, off: doff + off, size: size as usize - ck })
            })
            .collect::<Result<_>>()?;
        Ok(Column { blobs, enc })
    }
    /// the row after the last
    pub(crate) fn end(&self) -> i64 {
        self.blobs.last().map_or(1, |b| b.start + b.span as i64)
    }
    /// index of the blob holding row `id`
    pub(crate) fn find(&self, id: i64) -> Option<usize> {
        let i = self.blobs.partition_point(|b| b.start <= id).checked_sub(1)?;
        (id < self.blobs[i].start + self.blobs[i].span as i64).then_some(i)
    }
}
