//! Reads of a local unaligned SRA run (`.sra`, as NCBI serves them) without NCBI's library.
//!
//! A run is a KAR archive ([`kar`]) of a VDB database (`tbl/SEQUENCE`) or a bare table. The reads come from
//! the physical columns READ (2na), ALTREAD (4na codes of ambiguous bases, OR-ed into the spot's tail) and
//! ORIGINAL_QUALITY / QUALITY (phred), cut into reads by READ_LEN and kept by READ_TYPE (biological), as
//! `fasterq-dump --split-files`: a paired run gives mate 1 and mate 2, named `ACC.SPOT`, quality as phred+33.
//! Spot descriptors (READ_LEN / READ_TYPE) are static (table metadata) in current Illumina loads. A run of one
//! read per spot whose lengths vary (long reads) stores READ_LEN as a column: the read is then the whole READ row,
//! whose length the page map gives. Spots of several reads of varying length, SRA Lite (no quality) and aligned
//! runs (cSRA) are refused with a message.
//! Log-odds qualities (early Illumina loads) are turned into phred.
//!
//! Columns are indexed at open; blobs are decoded on demand and independently, so ranges of spots decode in
//! parallel ([`Run::ranges`], [`Run::decode`]).
mod blob;
mod col;
mod kar;
mod meta;

use anyhow::{bail, ensure, Context, Result};
use col::Column;
use std::path::Path;

/// (name, bases, qualities as phred+33)
pub type Rec = (String, Vec<u8>, Vec<u8>);

pub struct Run {
    kar: kar::Kar,
    acc: String,
    read: Column,
    alt: Option<Column>,
    qual: Option<Column>,
    /// stored quality byte -> phred+33
    phred: [u8; 256],
    /// biological reads: (start, length) inside the spot; one read of any length: `(0, 0)`
    reads: Vec<(usize, usize)>,
    /// None: one read per spot, as long as its row
    spot_len: Option<usize>,
    rna: bool,
    first: i64,
    end: i64,
}

/// One range of spots decoded: the reads of each mate (single-end: mate 2 empty). Every spot
/// of a run has the same reads, so a pair never loses a mate.
#[derive(Default)]
pub struct Spots {
    pub mates: [Vec<Rec>; 2],
}

/// 4na code -> base
const BASES: &[u8; 16] = b".ACMGRSVTWYHKDBN";

/// Stored quality byte -> phred+33. Log-odds values (signed) become round(10 log10(10^(q/10) + 1)); below -5: no call, 0;
/// at most 40, as NCBI's library.
fn phred_table(log_odds: bool) -> [u8; 256] {
    std::array::from_fn(|x| match x as u8 as i8 {
        q if log_odds && q < -5 => 33,
        q if log_odds => (10.0 * (10f64.powf(q as f64 / 10.0) + 1.0).log10()).round().min(40.0) as u8 + 33,
        _ => (x as u8).saturating_add(33),
    })
}

impl Run {
    pub fn open(p: &Path) -> Result<Run> {
        let k = kar::Kar::open(p)?;
        let acc = p.file_stem().and_then(|s| s.to_str()).unwrap_or("SRR").to_string();
        if k.has_prefix("tbl/PRIMARY_ALIGNMENT/") || k.has_prefix("tbl/REFERENCE/") {
            bail!("{}: aligned run (cSRA, not supported)", p.display());
        }
        let tbl = if k.has_prefix("tbl/SEQUENCE/") { "tbl/SEQUENCE/" } else { "" };
        ensure!(k.file(&format!("{tbl}col/CMP_READ/idx1")).is_none(), "{}: aligned run (cSRA, not supported)", p.display());
        ensure!(k.file(&format!("{tbl}col/READ/idx1")).is_some(), "{}: no READ column", p.display());
        let md = meta::parse(&k.read_all(&format!("{tbl}md/cur"))?)?;
        let physical = |c: &str| k.file(&format!("{tbl}col/{c}/idx1")).is_some();
        for c in ["READ_TYPE", "READ_SEG"] {
            ensure!(!physical(c), "{}: physical {c} (variable spot layout, not supported)", p.display());
        }
        let stat = |c: &str| meta::find(&md, &format!("col/{c}/row")).map(|n| n.value.clone());
        let types = stat("READ_TYPE").with_context(|| format!("{}: no READ_TYPE", p.display()))?;
        let any_len = physical("READ_LEN") || physical("READ_START");
        ensure!(!any_len || types.len() == 1 && types[0] & 1 != 0, "{}: {} reads per spot of varying length (not supported)", p.display(), types.len());
        let lens: Vec<usize> = if any_len {
            vec![0]
        } else {
            stat("READ_LEN")
                .with_context(|| format!("{}: no READ_LEN", p.display()))?
                .chunks_exact(4)
                .map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize)
                .collect()
        };
        ensure!(types.len() == lens.len(), "{}: READ_TYPE / READ_LEN differ in length", p.display());
        let mut reads = vec![];
        let mut s = 0;
        for (&l, &t) in lens.iter().zip(&types) {
            if t & 1 != 0 && (l > 0 || any_len) {
                reads.push((s, l));
            }
            s += l;
        }
        ensure!(matches!(reads.len(), 1 | 2), "{}: {} biological reads per spot", p.display(), reads.len());
        let rna = meta::find(&md, "RNA_FLAG").is_some_and(|n| n.value.first() == Some(&b'1'));
        let colp = |c: &str| format!("{tbl}col/{c}");
        let has = |c: &str| k.file(&format!("{}/idx1", colp(c))).is_some();
        let read = Column::open(&k, &colp("READ"))?;
        let alt = if has("ALTREAD") { Some(Column::open(&k, &colp("ALTREAD"))?) } else { None };
        let mut log_odds = false;
        let qual = if has("ORIGINAL_QUALITY") {
            Some(Column::open(&k, &colp("ORIGINAL_QUALITY"))?)
        } else if has("QUALITY") {
            let md = meta::parse(&k.read_all(&format!("{}/md/cur", colp("QUALITY")))?)?;
            let ty = meta::find(&md, "schema").and_then(|n| n.attr("type")).unwrap_or(b"");
            log_odds = String::from_utf8_lossy(ty).contains("log_odds");
            Some(Column::open(&k, &colp("QUALITY"))?)
        } else {
            bail!("{}: no quality column (SRA Lite, not supported yet)", p.display());
        };
        ensure!(alt.is_some() || !read.blobs.is_empty(), "{}: empty READ", p.display());
        let first = read.blobs.first().map_or(1, |b| b.start);
        let end = read.blobs.last().map_or(1, |b| b.start + b.span as i64);
        Ok(Run { kar: k, acc, read, alt, qual, phred: phred_table(log_odds), reads, spot_len: (!any_len).then_some(s), rna, first, end })
    }
    pub fn accession(&self) -> &str {
        &self.acc
    }
    pub fn paired(&self) -> bool {
        self.reads.len() == 2
    }
    /// spot ids `first .. end`
    pub fn spots(&self) -> (i64, i64) {
        (self.first, self.end)
    }
    /// The spots cut into ranges of whole READ blobs, each about `per` spots: ranges decode independently.
    pub fn ranges(&self, per: u64) -> Vec<(i64, i64)> {
        let mut v: Vec<(i64, i64)> = vec![];
        for b in &self.read.blobs {
            let e = b.start + b.span as i64;
            match v.last_mut() {
                Some(r) if ((r.1 - r.0) as u64) < per => r.1 = e,
                _ => v.push((b.start, e)),
            }
        }
        v
    }
    fn blob(&self, c: &Column, i: usize, bits: usize) -> Result<blob::Blob> {
        let l = c.blobs[i];
        blob::decode(&self.kar.read_abs(l.off, l.size)?, l.span as usize, bits, c.enc)
    }
    /// Reads of spots `from .. to`.
    pub fn decode(&self, from: i64, to: i64) -> Result<Spots> {
        let mut out = Spots::default();
        let n = (to - from).max(0) as usize;
        for m in 0..self.reads.len() {
            out.mates[m].reserve(n);
        }
        // the blob of a column holding a row, decoded once per range
        struct Cur<'a> {
            c: &'a Column,
            bits: usize,
            i: usize,
            b: Option<blob::Blob>,
        }
        let cur = |x: &mut Cur, id: i64| -> Result<Option<(usize, usize)>> {
            let Some(i) = x.c.find(id) else { return Ok(None) };
            if x.b.is_none() || x.i != i {
                x.b = Some(self.blob(x.c, i, x.bits)?);
                x.i = i;
            }
            let r = x.b.as_ref().unwrap().rows[(id - x.c.blobs[i].start) as usize];
            Ok(Some((r.0 as usize, r.1 as usize)))
        };
        let mut rd = Cur { c: &self.read, bits: 2, i: 0, b: None };
        let mut al = self.alt.as_ref().map(|c| Cur { c, bits: 8, i: 0, b: None });
        let mut ql = Cur { c: self.qual.as_ref().unwrap(), bits: 8, i: 0, b: None };
        let mut code = vec![0u8; self.spot_len.unwrap_or(0)];
        for id in from..to {
            let (o, l) = cur(&mut rd, id)?.with_context(|| format!("spot {id}: no READ"))?;
            match self.spot_len {
                Some(n) => ensure!(l == n, "spot {id}: {l} bases, the layout says {n}"),
                None => code.resize(l, 0),
            }
            let d = &rd.b.as_ref().unwrap().data;
            for (j, c) in code.iter_mut().enumerate() {
                let i = o + j;
                *c = 1 << ((d[i >> 2] >> (6 - 2 * (i & 3))) & 3);
            }
            if let Some(a) = al.as_mut() {
                if let Some((ao, k)) = cur(a, id)? {
                    let ad = &a.b.as_ref().unwrap().data;
                    ensure!(k <= l, "spot {id}: ALTREAD longer than the spot");
                    for j in 0..k {
                        code[l - k + j] |= ad[ao + j];
                    }
                }
            }
            let (qo, k) = cur(&mut ql, id)?.with_context(|| format!("spot {id}: no quality"))?;
            ensure!(k == l, "spot {id}: {k} qualities for {l} bases");
            let qd = &ql.b.as_ref().unwrap().data;
            let name = format!("{}.{}", self.acc, id);
            for (m, &(s, rl)) in self.reads.iter().enumerate() {
                let rl = if self.spot_len.is_none() { l } else { rl };
                let mut seq: Vec<u8> = code[s..s + rl].iter().map(|&c| BASES[(c & 15) as usize]).collect();
                if self.rna {
                    seq.iter_mut().filter(|b| **b == b'T').for_each(|b| *b = b'U');
                }
                let q: Vec<u8> = qd[qo + s..qo + s + rl].iter().map(|&x| self.phred[x as usize]).collect();
                out.mates[m].push((name.clone(), seq, q));
            }
        }
        Ok(out)
    }
}
