//! Aligned runs (cSRA): a read is kept as its differences to a reference. PRIMARY_ALIGNMENT gives where it starts
//! (GLOBAL_REF_START), the bases that shift against the reference (HAS_REF_OFFSET, REF_OFFSET) and those that differ
//! (HAS_MISMATCH, MISMATCH); REFERENCE cuts the sequences into rows of MAX_SEQ_LEN bases, either stored there (CMP_READ) or in
//! a file of its own named by the accession, which `prefetch` puts beside the `.sra`.
use crate::blob::Blob;
use crate::col::Column;
use crate::kar::Kar;
use crate::{meta, Cur, Src};
use anyhow::{bail, ensure, Context, Result};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// 4na code of a base that is not known
const N: u8 = 15;

/// Bases of a sequence: 2 bits each, and the stretches that are no plain A / C / G / T.
#[derive(Default)]
struct Bases {
    two: Vec<u8>,
    len: usize,
    /// (start, end, 4na code), ascending
    other: Vec<(u32, u32, u8)>,
}

struct Seq {
    name: String,
    circular: bool,
    /// None: the rows `first ..` of the run's own REFERENCE table
    file: Option<PathBuf>,
    first: i64,
    rows: i64,
    bases: OnceLock<std::result::Result<Bases, String>>,
}

pub(crate) struct Align {
    start: Column,
    has_off: Column,
    off: Column,
    has_mis: Column,
    mis: Column,
    refs: Refs,
}

struct Refs {
    /// bases per row of the REFERENCE table
    chunk: usize,
    /// per row (row ids from 1): sequence and 0-based start in it
    rows: Vec<(u32, u32)>,
    seqs: Vec<Seq>,
    local: Option<(Column, Option<Column>)>,
}

impl Bases {
    /// Append a row: `l` 2na elements from `o` of `b`, and the 4na codes of its last bases.
    fn push(&mut self, b: &Blob, o: usize, l: usize, alt: &[u8]) {
        if self.len % 4 == 0 && o % 4 == 0 {
            self.two.extend_from_slice(&b.data[o / 4..(o + l).div_ceil(4)]);
        } else {
            for i in 0..l {
                let (p, s) = (self.len + i, b.two(o + i));
                if p % 4 == 0 {
                    self.two.push(0);
                }
                *self.two.last_mut().unwrap() |= s << (6 - 2 * (p & 3));
            }
        }
        let a0 = self.len + l - alt.len();
        for (i, &c) in alt.iter().enumerate().filter(|x| *x.1 != 0) {
            let p = (a0 + i) as u32;
            match self.other.last_mut() {
                Some(x) if x.1 == p && x.2 == c => x.1 += 1,
                _ => self.other.push((p, p + 1, c)),
            }
        }
        self.len += l;
    }

    /// 4na codes of `out.len()` bases from `p`; outside the sequence: round again when circular, else N.
    fn copy(&self, p: i64, circular: bool, out: &mut [u8]) {
        let n = out.len();
        if p < 0 || p as usize + n > self.len {
            for (i, c) in out.iter_mut().enumerate() {
                let q = p + i as i64;
                let q = if circular && self.len > 0 { q.rem_euclid(self.len as i64) } else { q };
                *c = N;
                if (0..self.len as i64).contains(&q) {
                    self.copy(q, false, std::slice::from_mut(c));
                }
            }
            return;
        }
        let p = p as usize;
        for (i, c) in out.iter_mut().enumerate() {
            let q = p + i;
            *c = 1 << ((self.two[q >> 2] >> (6 - 2 * (q & 3))) & 3);
        }
        let k = self.other.partition_point(|x| x.1 as usize <= p);
        for &(s, e, c) in self.other[k..].iter().take_while(|x| (x.0 as usize) < p + n) {
            out[(s as usize).max(p) - p..(e as usize).min(p + n) - p].fill(c);
        }
    }
}

/// The rows `from ..` (`n`) of a READ-like and an ALTREAD-like column as one sequence.
fn load(k: &Kar, read: &Column, alt: Option<&Column>, from: i64, n: i64) -> Result<Bases> {
    let (mut rd, mut al) = (Cur::new(k, read, 2), alt.map(|c| Cur::new(k, c, 8)));
    let mut s = Bases::default();
    for id in from..from + n {
        let alt = match al.as_mut() {
            Some(a) => a.row(id)?.map_or(&[][..], |(b, o, l)| &b.data[o..o + l]),
            None => &[],
        };
        let (b, o, l) = rd.row(id)?.with_context(|| format!("reference row {id} missing"))?;
        ensure!(alt.len() <= l, "reference row {id}: ALTREAD longer than the row");
        s.push(b, o, l, alt);
    }
    Ok(s)
}

/// A reference sequence in its own file (a bare table of rows, as REFERENCE's).
fn load_file(p: &Path) -> Result<Bases> {
    let k = Kar::open(p)?;
    let t = if k.has_prefix("tbl/SEQUENCE/") { "tbl/SEQUENCE/" } else { "" };
    let read = Column::open(&k, &format!("{t}col/READ"))?;
    let alt = k.file(&format!("{t}col/ALTREAD/idx1")).map(|_| Column::open(&k, &format!("{t}col/ALTREAD"))).transpose()?;
    let (Some(a), Some(z)) = (read.blobs.first(), read.blobs.last()) else { bail!("{}: empty", p.display()) };
    load(&k, &read, alt.as_ref(), a.start, z.start + z.span as i64 - a.start)
}

impl Refs {
    fn open(k: &Kar, dir: &Path) -> Result<Refs> {
        const T: &str = "tbl/REFERENCE/";
        let md = meta::parse(&k.read_all(&format!("{T}md/cur"))?)?;
        let src = |c: &str| Src::open(k, &md, T, c);
        let id = src("SEQ_ID")?.context("REFERENCE: no SEQ_ID")?;
        let start = src("SEQ_START")?.context("REFERENCE: no SEQ_START")?;
        let circ = src("CIRCULAR")?;
        let chunk = match src("MAX_SEQ_LEN")? {
            Some(Src::Static(v)) if v.len() == 4 => u32::from_le_bytes(v[..].try_into()?) as usize,
            None => 5000,
            _ => bail!("REFERENCE: MAX_SEQ_LEN"),
        };
        ensure!(chunk > 0, "REFERENCE: MAX_SEQ_LEN 0");
        let col = |c: &str| k.file(&format!("{T}col/{c}/idx1")).map(|_| Column::open(k, &format!("{T}col/{c}"))).transpose();
        let local = col("CMP_READ")?.map(|c| Ok::<_, anyhow::Error>((c, col("CMP_ALTREAD")?))).transpose()?;
        let end = [&id, &start].iter().filter_map(|s| s.end()).max().context("REFERENCE: no rows")?;
        let (mut idc, mut stc) = (id.cur(k, 8), start.cur(k, 32));
        let mut cic = circ.as_ref().map(|c| c.cur(k, 1));
        let mut cmp = local.as_ref().map(|c| Cur::new(k, &c.0, 2));
        let (mut rows, mut seqs): (Vec<(u32, u32)>, Vec<Seq>) = (vec![], vec![]);
        for r in 1..end {
            let name = idc.bytes(r)?;
            if seqs.last().is_none_or(|s: &Seq| s.name.as_bytes() != name) {
                let name = String::from_utf8_lossy(name).into_owned();
                let here = match cmp.as_mut() {
                    Some(c) => c.row(r)?.is_some_and(|x| x.2 > 0),
                    None => false,
                };
                let file = (!here).then(|| dir.join(&name));
                if let Some(f) = file.as_ref().filter(|f| !f.is_file()) {
                    bail!("reference sequence {name} of this aligned .sra is not beside it ({})", f.display());
                }
                let circular = match cic.as_mut() {
                    Some(c) => c.bit(r)?,
                    None => false,
                };
                seqs.push(Seq { name, circular, file, first: r, rows: 0, bases: OnceLock::new() });
            }
            let q = seqs.last_mut().unwrap();
            let at = q.rows * chunk as i64;
            q.rows += 1;
            // 1-based; 0 on rows without a base (the N at a chromosome's start)
            let s = stc.int(r, 0)?;
            ensure!(s == 0 || s == at + 1, "REFERENCE row {r}: SEQ_START {s}, not {}", at + 1);
            rows.push((seqs.len() as u32 - 1, at as u32));
        }
        drop((idc, stc, cic, cmp));
        Ok(Refs { chunk, rows, seqs, local })
    }

    /// the sequence and 0-based position of a global reference position
    fn at(&self, k: &Kar, g: u64) -> Result<(&Seq, &Bases, i64)> {
        let (r, o) = ((g / self.chunk as u64) as usize, (g % self.chunk as u64) as i64);
        let &(s, p) = self.rows.get(r).with_context(|| format!("reference position {g} past the references"))?;
        let q = &self.seqs[s as usize];
        let b = q.bases.get_or_init(|| {
            match (&q.file, &self.local) {
                (Some(f), _) => load_file(f),
                (None, Some((c, a))) => load(k, c, a.as_ref(), q.first, q.rows),
                _ => unreachable!("a sequence without bases"),
            }
            .map_err(|e| format!("reference sequence {}: {e:#}", q.name))
        });
        match b {
            Ok(b) => Ok((q, b, p as i64 + o)),
            Err(e) => bail!("{e}"),
        }
    }
}

/// A read to restore: alignment row, where its bases go, and whether it is the reference's other strand.
pub(crate) struct Want {
    pub id: i64,
    pub at: usize,
    pub len: usize,
    pub reverse: bool,
}

impl Align {
    /// `dir`: the folder of the `.sra`, where its reference sequences are
    pub(crate) fn open(k: &Kar, dir: &Path) -> Result<Align> {
        let col = |c: &str| Column::open(k, &format!("tbl/PRIMARY_ALIGNMENT/col/{c}"));
        Ok(Align {
            start: col("GLOBAL_REF_START")?,
            has_off: col("HAS_REF_OFFSET")?,
            off: col("REF_OFFSET")?,
            has_mis: col("HAS_MISMATCH")?,
            mis: col("MISMATCH")?,
            refs: Refs::open(k, dir)?,
        })
    }

    /// Restore the 4na codes of `want` into `out`, in the order of the alignment rows so that each blob is decoded once.
    pub(crate) fn restore(&self, k: &Kar, want: &mut [Want], out: &mut [u8]) -> Result<()> {
        want.sort_unstable_by_key(|w| w.id);
        let (mut st, mut ho, mut of) = (Cur::new(k, &self.start, 64), Cur::new(k, &self.has_off, 1), Cur::new(k, &self.off, 32));
        let (mut hm, mut mm) = (Cur::new(k, &self.has_mis, 1), Cur::new(k, &self.mis, 8));
        for w in want.iter() {
            let gone = || format!("alignment {} missing", w.id);
            let read = &mut out[w.at..w.at + w.len];
            let (seq, bases, mut p) = {
                let (b, o, _) = st.row(w.id)?.with_context(gone)?;
                self.refs.at(k, b.int(o, 8) as u64)?
            };
            let (hb, h, l) = ho.row(w.id)?.with_context(gone)?;
            ensure!(l == w.len, "alignment {}: {l} bases, the spot says {}", w.id, w.len);
            let (ob, o, n) = of.row(w.id)?.with_context(gone)?;
            // stretches between the bases that shift
            let (mut from, mut used) = (0, 0);
            for i in 0..l {
                if hb.bit(h + i) {
                    bases.copy(p, seq.circular, &mut read[from..i]);
                    ensure!(used < n, "alignment {}: REF_OFFSET too short", w.id);
                    p += (i - from) as i64 + ob.int(o + used, 4);
                    (from, used) = (i, used + 1);
                }
            }
            bases.copy(p, seq.circular, &mut read[from..]);
            let (hb, h, l) = hm.row(w.id)?.with_context(gone)?;
            ensure!(l == w.len, "alignment {}: HAS_MISMATCH of {l} bases", w.id);
            let (mb, o, n) = mm.row(w.id)?.with_context(gone)?;
            let mut used = 0;
            for (i, c) in read.iter_mut().enumerate() {
                if hb.bit(h + i) {
                    ensure!(used < n, "alignment {}: MISMATCH too short", w.id);
                    *c = mb.data[o + used];
                    used += 1;
                }
            }
            if w.reverse {
                read.reverse();
                // the complement of a 4na code is its four bits mirrored
                read.iter_mut().for_each(|c| *c = (*c & 1) << 3 | (*c & 2) << 1 | (*c & 4) >> 1 | (*c & 8) >> 3);
            }
        }
        Ok(())
    }
}
