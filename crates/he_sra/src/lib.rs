//! Reads of a local SRA run (`.sra`, as NCBI serves them) without NCBI's library.
//!
//! A run is a KAR archive ([`kar`]) of a VDB database (`tbl/SEQUENCE`) or a bare table. The reads come from
//! the physical columns READ (2na), ALTREAD (4na codes of ambiguous bases, OR-ed into the spot's tail) and
//! ORIGINAL_QUALITY / QUALITY (phred), cut into reads by READ_LEN and kept by READ_TYPE (biological), as
//! `fasterq-dump --split-files`: a paired run gives mate 1 and mate 2, named `ACC.SPOT`, quality as phred+33.
//! Spot descriptors (READ_LEN / READ_TYPE) are static (table metadata) in current Illumina loads, columns where they
//! vary; a paired run's spots with one read only are left out. A run of one read per spot whose lengths vary (long
//! reads) takes the whole READ row, whose length the page map gives.
//! Log-odds qualities (early Illumina loads) are turned into phred.
//!
//! Aligned runs (cSRA, from a submitted BAM) store only the unaligned reads (CMP_READ); the others are restored from their
//! alignments and the reference sequences ([`align`]), files named by accession that must lie beside the `.sra`.
//! SRA Lite (no quality) is refused with a message.
//!
//! Columns are indexed at open; blobs are decoded on demand and independently, so ranges of spots decode in
//! parallel ([`Run::ranges`], [`Run::decode`]).
mod align;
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
    /// READ, or CMP_READ of an aligned run (its unaligned reads one after the other)
    read: Column,
    alt: Option<Column>,
    qual: Column,
    /// stored quality byte -> phred+33
    phred: [u8; 256],
    /// READ_LEN per read of a spot; None: one read per spot, as long as its row
    lens: Option<Src>,
    types: Src,
    /// PRIMARY_ALIGNMENT_ID per read (0: not aligned) and the alignments
    aligned: Option<(Src, align::Align)>,
    paired: bool,
    rna: bool,
    first: i64,
    end: i64,
}

/// READ_TYPE bits
const BIOLOGICAL: i64 = 1;
const REVERSE: i64 = 4;

/// Reads a column by row, the blob of the last row kept: rows in ascending order decode each blob once.
struct Cur<'a> {
    kar: &'a kar::Kar,
    c: &'a Column,
    bits: usize,
    i: usize,
    b: Option<blob::Blob>,
}

impl<'a> Cur<'a> {
    fn new(kar: &'a kar::Kar, c: &'a Column, bits: usize) -> Self {
        Cur { kar, c, bits, i: 0, b: None }
    }
    /// blob, offset and length (elements) of a row; None: the column does not have it
    fn row(&mut self, id: i64) -> Result<Option<(&blob::Blob, usize, usize)>> {
        let Some(i) = self.c.find(id) else { return Ok(None) };
        let l = self.c.blobs[i];
        if self.b.is_none() || self.i != i {
            self.b = Some(blob::decode(&self.kar.read_abs(l.off, l.size)?, l.span as usize, self.bits, self.c.enc)?);
            self.i = i;
        }
        let b = self.b.as_ref().unwrap();
        let (o, n) = b.rows[(id - l.start) as usize];
        Ok(Some((b, o as usize, n as usize)))
    }
}

/// A column that is stored, or the same value for every row (table metadata).
enum Src {
    Static(Vec<u8>),
    Col(Column),
}

enum SrcCur<'a> {
    Static(&'a [u8], usize),
    Col(Cur<'a>),
}

impl Src {
    fn open(k: &kar::Kar, md: &[meta::Node], tbl: &str, c: &str) -> Result<Option<Src>> {
        if k.file(&format!("{tbl}col/{c}/idx1")).is_some() {
            return Ok(Some(Src::Col(Column::open(k, &format!("{tbl}col/{c}"))?)));
        }
        Ok(meta::find(md, &format!("col/{c}/row")).map(|n| Src::Static(n.value.clone())))
    }
    /// the row after the last (a static column has no end)
    fn end(&self) -> Option<i64> {
        match self {
            Src::Static(_) => None,
            Src::Col(c) => Some(c.end()),
        }
    }
    fn cur<'a>(&'a self, k: &'a kar::Kar, bits: usize) -> SrcCur<'a> {
        match self {
            Src::Static(v) => SrcCur::Static(v, bits),
            Src::Col(c) => SrcCur::Col(Cur::new(k, c, bits)),
        }
    }
}

impl SrcCur<'_> {
    /// the row's integers (8 to 64 bits wide)
    fn ints(&mut self, id: i64, out: &mut Vec<i64>) -> Result<()> {
        out.clear();
        match self {
            SrcCur::Static(v, bits) => out.extend(v.chunks_exact(*bits / 8).map(blob::int)),
            SrcCur::Col(c) => {
                let w = c.bits / 8;
                let (b, o, n) = c.row(id)?.with_context(|| format!("row {id} missing"))?;
                out.extend(b.data[o * w..(o + n) * w].chunks_exact(w).map(blob::int));
            }
        }
        Ok(())
    }
    fn int(&mut self, id: i64, i: usize) -> Result<i64> {
        let mut v = vec![];
        self.ints(id, &mut v)?;
        v.get(i).copied().with_context(|| format!("row {id}: no value {i}"))
    }
    fn bytes(&mut self, id: i64) -> Result<&[u8]> {
        Ok(match self {
            SrcCur::Static(v, _) => v,
            SrcCur::Col(c) => {
                let (b, o, n) = c.row(id)?.with_context(|| format!("row {id} missing"))?;
                &b.data[o..o + n]
            }
        })
    }
    /// the row's first bit (a static bool is a byte)
    fn bit(&mut self, id: i64) -> Result<bool> {
        Ok(match self {
            SrcCur::Static(v, _) => v.first().is_some_and(|&x| x != 0),
            SrcCur::Col(c) => c.row(id)?.is_some_and(|(b, o, n)| n > 0 && b.bit(o)),
        })
    }
}

/// One range of spots decoded: the reads of each mate (single-end: mate 2 empty). A pair never loses a mate: spots of a
/// paired run with one read only are left out.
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
        let at = |e: &str| format!("{}: {e}", p.display());
        let acc = p.file_stem().and_then(|s| s.to_str()).unwrap_or("SRR").to_string();
        let tbl = if k.has_prefix("tbl/SEQUENCE/") { "tbl/SEQUENCE/" } else { "" };
        let has = |c: &str| k.file(&format!("{tbl}col/{c}/idx1")).is_some();
        let col = |c: &str| Column::open(&k, &format!("{tbl}col/{c}"));
        let aligned = has("CMP_READ") || has("PRIMARY_ALIGNMENT_ID");
        let (rc, ac) = if aligned { ("CMP_READ", "CMP_ALTREAD") } else { ("READ", "ALTREAD") };
        ensure!(has(rc), at(&format!("no {rc} column")));
        ensure!(!has("READ_SEG"), at("physical READ_SEG (old spot layout, not supported)"));
        let md = meta::parse(&k.read_all(&format!("{tbl}md/cur"))?)?;
        let src = |c: &str| Src::open(&k, &md, tbl, c);
        let types = src("READ_TYPE")?.with_context(|| at("no READ_TYPE"))?;
        let one = matches!(&types, Src::Static(t) if t.len() == 1);
        let lens = if one && !aligned && (has("READ_LEN") || has("READ_START")) { None } else { Some(src("READ_LEN")?.with_context(|| at("no READ_LEN"))?) };
        let rna = meta::find(&md, "RNA_FLAG").is_some_and(|n| n.value.first() == Some(&b'1'));
        let read = col(rc)?;
        let alt = has(ac).then(|| col(ac)).transpose()?;
        let mut log_odds = false;
        let qual = if has("ORIGINAL_QUALITY") {
            col("ORIGINAL_QUALITY")?
        } else if has("QUALITY") {
            let md = meta::parse(&k.read_all(&format!("{tbl}col/QUALITY/md/cur"))?)?;
            let ty = meta::find(&md, "schema").and_then(|n| n.attr("type")).unwrap_or(b"");
            log_odds = String::from_utf8_lossy(ty).contains("log_odds");
            col("QUALITY")?
        } else {
            bail!(at("no quality column (SRA Lite, not supported yet)"));
        };
        let aligned = if aligned {
            let ids = src("PRIMARY_ALIGNMENT_ID")?.with_context(|| at("no PRIMARY_ALIGNMENT_ID"))?;
            Some((ids, align::Align::open(&k, p.parent().unwrap_or(Path::new("."))).with_context(|| at("aligned run"))?))
        } else {
            None
        };
        // every spot has its qualities; READ of an aligned run may lack spots
        let of = if aligned.is_some() { &qual } else { &read };
        ensure!(!of.blobs.is_empty(), at("no reads"));
        let (first, end) = (of.blobs[0].start, of.end());
        let mut run = Run { kar: k, acc, read, alt, qual, phred: phred_table(log_odds), lens, types, aligned, paired: false, rna, first, end };
        let n = run.reads_per_spot()?;
        ensure!(matches!(n, 1 | 2), at(&format!("{n} biological reads per spot")));
        run.paired = n == 2;
        Ok(run)
    }

    /// Most biological reads of a spot, among the first ones (all alike when the layout is static).
    fn reads_per_spot(&self) -> Result<usize> {
        let Some(l) = &self.lens else { return Ok(1) };
        let fixed = matches!((l, &self.types), (Src::Static(_), Src::Static(_)));
        let (mut lc, mut tc) = (l.cur(&self.kar, 32), self.types.cur(&self.kar, 8));
        let (mut lens, mut types, mut n) = (vec![], vec![], 0);
        for id in self.first..self.end.min(self.first + if fixed { 1 } else { 10_000 }) {
            lc.ints(id, &mut lens)?;
            tc.ints(id, &mut types)?;
            n = n.max(lens.iter().zip(&types).filter(|x| *x.0 > 0 && x.1 & BIOLOGICAL != 0).count());
        }
        Ok(n)
    }

    pub fn accession(&self) -> &str {
        &self.acc
    }
    pub fn paired(&self) -> bool {
        self.paired
    }
    /// spot ids `first .. end`
    pub fn spots(&self) -> (i64, i64) {
        (self.first, self.end)
    }
    /// The spots cut into ranges of whole READ blobs (quality blobs of an aligned run), each about `per` spots: ranges decode independently.
    pub fn ranges(&self, per: u64) -> Vec<(i64, i64)> {
        let mut v: Vec<(i64, i64)> = vec![];
        for b in &if self.aligned.is_some() { &self.qual } else { &self.read }.blobs {
            let e = b.start + b.span as i64;
            match v.last_mut() {
                Some(r) if ((r.1 - r.0) as u64) < per => r.1 = e,
                _ => v.push((b.start, e)),
            }
        }
        v
    }
    /// Reads of spots `from .. to`.
    pub fn decode(&self, from: i64, to: i64) -> Result<Spots> {
        let k = &self.kar;
        let n = (to - from).max(0) as usize;
        // 4na codes of all spots, one after the other; aligned reads are filled in at the end
        let mut code: Vec<u8> = vec![];
        // (spot, length, type) of each read
        let mut reads: Vec<(i64, u32, u8)> = Vec::with_capacity(2 * n);
        let mut want: Vec<align::Want> = vec![];
        let mut rd = Cur::new(k, &self.read, 2);
        let mut al = self.alt.as_ref().map(|c| Cur::new(k, c, 8));
        let mut lc = self.lens.as_ref().map(|l| l.cur(k, 32));
        let mut tc = self.types.cur(k, 8);
        let mut ic = self.aligned.as_ref().map(|a| a.0.cur(k, 64));
        let (mut lens, mut types, mut ids, mut own) = (vec![], vec![], vec![], vec![]);
        for id in from..to {
            tc.ints(id, &mut types)?;
            let row = rd.row(id)?;
            // the bases stored for the spot
            own.clear();
            match row {
                Some((b, o, l)) => own.extend((o..o + l).map(|i| 1u8 << b.two(i))),
                None => ensure!(ic.is_some(), "spot {id}: no READ"),
            }
            let l = own.len();
            if let Some((b, o, a)) = match al.as_mut() {
                Some(a) => a.row(id)?,
                None => None,
            } {
                ensure!(a <= l, "spot {id}: ALTREAD longer than the spot");
                own[l - a..].iter_mut().zip(&b.data[o..o + a]).for_each(|(c, x)| *c |= x);
            }
            match lc.as_mut() {
                Some(c) => c.ints(id, &mut lens)?,
                None => {
                    lens.clear();
                    lens.push(l as i64);
                }
            }
            ensure!(lens.len() == types.len(), "spot {id}: READ_TYPE / READ_LEN differ in length");
            match ic.as_mut() {
                Some(c) => {
                    c.ints(id, &mut ids)?;
                    ensure!(ids.len() == lens.len(), "spot {id}: PRIMARY_ALIGNMENT_ID / READ_LEN differ in length");
                }
                None => ids.resize(lens.len(), 0),
            }
            let mut used = 0;
            for ((&rl, &t), &a) in lens.iter().zip(&types).zip(&ids) {
                ensure!(rl >= 0, "spot {id}: READ_LEN {rl}");
                let (at, rl) = (code.len(), rl as usize);
                if a > 0 && rl > 0 {
                    want.push(align::Want { id: a, at, len: rl, reverse: t & REVERSE != 0 });
                    code.resize(at + rl, 0);
                } else {
                    ensure!(used + rl <= l, "spot {id}: {l} bases, the layout says more");
                    code.extend_from_slice(&own[used..used + rl]);
                    used += rl;
                }
                reads.push((id, rl as u32, t as u8));
            }
            ensure!(used == l, "spot {id}: {l} bases, the layout says {used}");
        }
        if let Some((_, a)) = &self.aligned {
            a.restore(k, &mut want, &mut code)?;
        }
        let mut out = Spots::default();
        out.mates.iter_mut().take(1 + self.paired as usize).for_each(|m| m.reserve(n));
        let mut ql = Cur::new(k, &self.qual, 8);
        let mut at = 0;
        for spot in reads.chunk_by(|a, b| a.0 == b.0) {
            let id = spot[0].0;
            let l: usize = spot.iter().map(|r| r.1 as usize).sum();
            let (qb, qo, ql) = ql.row(id)?.with_context(|| format!("spot {id}: no quality"))?;
            ensure!(ql == l, "spot {id}: {ql} qualities for {l} bases");
            let keep = |r: &&(i64, u32, u8)| r.1 > 0 && r.2 as i64 & BIOLOGICAL != 0;
            let whole = spot.iter().filter(keep).count() == 1 + self.paired as usize;
            ensure!(whole || self.paired || !spot.iter().any(|r| keep(&r)), "spot {id}: more than one read in a single-end run");
            let (mut s, mut m) = (0, 0);
            for r in spot {
                let rl = r.1 as usize;
                if whole && keep(&r) {
                    let mut seq: Vec<u8> = code[at + s..at + s + rl].iter().map(|&c| BASES[(c & 15) as usize]).collect();
                    if self.rna {
                        seq.iter_mut().filter(|b| **b == b'T').for_each(|b| *b = b'U');
                    }
                    let q: Vec<u8> = qb.data[qo + s..qo + s + rl].iter().map(|&x| self.phred[x as usize]).collect();
                    out.mates[m].push((format!("{}.{id}", self.acc), seq, q));
                    m += 1;
                }
                s += rl;
            }
            at += l;
        }
        Ok(out)
    }
}

/// Physical columns of an archive: path, element type, encoding, blobs (to look at a file this reader refuses).
pub fn columns(p: &Path) -> Result<Vec<String>> {
    let k = kar::Kar::open(p)?;
    let mut v = vec![];
    for d in k.dirs_with("idx1") {
        let md = meta::parse(&k.read_all(&format!("{d}/md/cur"))?)?;
        let at = |a: &str| meta::find(&md, "schema").and_then(|n| n.attr(a)).map(|x| String::from_utf8_lossy(x).into_owned()).unwrap_or_default();
        let (_, size) = k.file(&format!("{d}/data")).unwrap_or((0, 0));
        let c = Column::open(&k, &d);
        v.push(format!("{d}\t{}\t{}\t{size}\t{}", at("type"), at("expr"), c.map_or_else(|e| format!("{e:#}"), |c| c.blobs.len().to_string())));
    }
    Ok(v)
}
