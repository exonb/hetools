//! The annotation file (schema `anno`, `schema/anno.hs`): built from a main GTF (Ensembl) and optionally an added one (NCBI
//! RefSeq, `merge`), mapped as it is. Positions are 0-based half-open.
pub mod derive;
pub mod gtf;
pub mod merge;
pub mod model;
mod write;

use crate::schema::anno as s;
use crate::seq::SeqFile;
use crate::{err, ident, ident_src, put};
use he_block::{map::Map, BlockHead};
use he_hash::Fp;
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

pub const EXT: &str = "hanno";

/// The build rules (merge, flags, main transcript): bump when they change without a schema change, so files are rebuilt.
pub const BUILD: u32 = 3;

/// What an annotation file is made from.
#[derive(Clone, Debug, Default)]
pub struct Sources {
    /// the main annotation (Ensembl / GENCODE GTF, plain or gzip)
    pub gtf: PathBuf,
    /// an annotation merged in (NCBI RefSeq GTF)
    pub add: Option<PathBuf>,
    /// the NCBI assembly report of `add` (RefSeq accessions -> sequence names)
    pub report: Option<PathBuf>,
    /// the genome (FASTA or its sequence file): chromosome lengths, and the splice-motif check of `add`
    pub fa: Option<PathBuf>,
}

impl Sources {
    pub fn fingerprint(&self) -> u64 {
        let f = Fp::new("he_ref anno").u64(s::VERSION as u64).u64(BUILD as u64).file_portable(&self.gtf);
        let f = [&self.add, &self.report, &self.fa].iter().fold(f, |f, p| match p {
            Some(p) => f.str("+").file_portable(p),
            None => f.str("-"),
        });
        f.0
    }
    /// Where the file of these sources lives: beside the main GTF, `X.hanno`, or `X+Y.hanno` with an added annotation Y.
    pub fn default_path(&self) -> PathBuf {
        let p = crate::beside(&self.gtf, EXT);
        match &self.add {
            None => p,
            Some(a) => {
                let y = crate::beside(a, EXT);
                let y = y.file_stem().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
                let x = p.file_stem().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
                p.with_file_name(format!("{x}+{y}.{EXT}"))
            }
        }
    }
}

/// What a build did (printed by the caller).
pub struct Built {
    pub merge: Option<merge::Stat>,
    pub genes: usize,
    pub txs: usize,
}

fn seq_of(p: &Path) -> io::Result<SeqFile> {
    if p.extension().is_some_and(|e| e == crate::seq::EXT) {
        SeqFile::open(p)
    } else {
        SeqFile::of(p, None)
    }
}

/// Build the annotation file of `src` at `out`.
pub fn build(src: &Sources, out: &Path) -> io::Result<Built> {
    let seq = src.fa.as_deref().map(seq_of).transpose()?;
    let main_b = he_zip::whole(&src.gtf)?;
    let add_b = src.add.as_deref().map(he_zip::whole).transpose()?;
    let (mut main, add) = he_par::join(|| gtf::read(&main_b), || add_b.as_deref().map(gtf::read));
    main.genes.retain(|g| !g.txs.is_empty());
    for g in &mut main.genes {
        g.flags |= model::gflag::MAIN;
        for t in &mut g.txs {
            t.tags |= model::tag::MAIN;
        }
    }
    let report = src.report.as_deref().map(std::fs::read_to_string).transpose()?.map(|t| merge::report_names(&t));
    let stat = add.map(|a| merge::merge(&mut main, a, report.as_ref(), seq.as_ref()));
    let len_of = |c: &str| seq.as_ref().and_then(|s| s.chrom(c).map(|i| s.len(i)));
    let laid = derive::lay(main.chroms, len_of, main.genes).map_err(err)?;
    let mut source = vec![("gtf".to_string(), src.gtf.display().to_string())];
    for (k, v) in [("add", &src.add), ("report", &src.report), ("fa", &src.fa)] {
        if let Some(p) = v {
            source.push((k.to_string(), p.display().to_string()));
        }
    }
    if let Some(st) = &stat {
        for c in &st.chroms {
            source.push((format!("chrom {}", c.added), format!("{} {} ({}; {} of {} introns shared)", if c.used { "->" } else { "x" }, c.main.as_deref().unwrap_or("-"), c.why, c.same, c.introns)));
        }
    }
    let content = laid.genes.iter().fold(Fp::new("anno content"), |f, g| {
        let f = f.str(&g.g.id).u64(g.g.chrom as u64).u64(g.g.strand as u64);
        g.exons.iter().fold(f, |f, e| f.u64(e.0 as u64).u64(e.1 as u64))
    });
    let (genes, txs) = (laid.genes.len(), laid.genes.iter().map(|g| g.g.txs.len()).sum());
    let r = write::region(&laid, &source, ident(src.fingerprint(), content.0))?;
    put(out, r.bytes())?;
    Ok(Built { merge: stat, genes, txs })
}

/// A mapped annotation file.
pub struct AnnoFile {
    // views into the mapping, checked once; declared first so they drop first
    b: s::Block<'static>,
    chroms: HashMap<String, usize>,
    head: BlockHead,
    _map: Map,
    pub path: PathBuf,
}

fn bare(s: &str) -> &str {
    match s.strip_prefix("chr").unwrap_or(s) {
        "M" => "MT",
        x => x,
    }
}

impl AnnoFile {
    pub fn open(path: &Path) -> io::Result<AnnoFile> {
        let f = std::fs::File::open(path).map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
        let map = Map::new(&f)?;
        let head = BlockHead::read(&map).map_err(|e| err(format!("{}: {e}", path.display())))?;
        let b = s::read(&head, &map).map_err(|e| err(format!("{}: {e}", path.display())))?;
        // SAFETY: the views point into the mapping, which lives (at a fixed address) as long as the AnnoFile
        let b: s::Block<'static> = unsafe { std::mem::transmute::<s::Block<'_>, s::Block<'static>>(b) };
        let mut chroms = HashMap::new();
        for i in 0..b.chrom.rows {
            let n = b.chrom.name.str(i);
            chroms.insert(n.to_string(), i);
            chroms.entry(bare(n).to_string()).or_insert(i);
        }
        Ok(AnnoFile { b, chroms, head, _map: map, path: path.to_path_buf() })
    }

    /// The file of `src` (at `path`, default `Sources::default_path`), built first when missing or made from other sources.
    pub fn of(src: &Sources, path: Option<&Path>) -> io::Result<AnnoFile> {
        let p = path.map_or_else(|| src.default_path(), Path::to_path_buf);
        if let Ok(f) = AnnoFile::open(&p) {
            if ident_src(&f.head.ident) == src.fingerprint() {
                return Ok(f);
            }
        }
        build(src, &p)?;
        AnnoFile::open(&p)
    }

    /// The columns themselves (every table of the schema).
    pub fn block(&self) -> &s::Block<'_> {
        &self.b
    }
    /// The content fingerprint (gene ids, strands and exons).
    pub fn content(&self) -> u64 {
        u64::from_le_bytes(self.head.ident[8..16].try_into().unwrap())
    }

    /// Chromosome row of a name (`chr` prefix and M / MT tolerated).
    pub fn chrom(&self, name: &str) -> Option<usize> {
        self.chroms.get(name).or_else(|| self.chroms.get(bare(name))).copied()
    }
    pub fn chrom_name(&self, c: usize) -> &str {
        self.b.chrom.name.str(c)
    }
    pub fn genes_of(&self, c: usize) -> std::ops::Range<usize> {
        self.b.chrom.gene_lo[c] as usize..self.b.chrom.gene_hi[c] as usize
    }

    /// Genes overlapping `[s, e)` on chromosome `c`, ascending.
    pub fn genes_overlapping(&self, c: usize, s: u32, e: u32, out: &mut Vec<usize>) {
        let g = &self.b.gene;
        he_seq::iv::overlapping(|i| g.start[i], |i| g.end[i], |i| g.maxend[i], self.genes_of(c), s, e, out);
    }
    /// A batch of intervals on chromosome `c`, sorted by start: `f(query, overlapping genes)`.
    pub fn genes_overlapping_batch(&self, c: usize, q: &[(u32, u32)], f: impl FnMut(usize, &[usize])) {
        let g = &self.b.gene;
        he_seq::iv::batch(|i| g.start[i], |i| g.end[i], |i| g.maxend[i], self.genes_of(c), q, f);
    }

    /// Hits of a name (gene id / symbol, transcript id / name, NCBI ids, CCDS, `GENEID:n`; any case, version ignored):
    /// `(kind, row)`, kind 1 gene, 2 transcript, 3 exon (Ensembl exon ids).
    pub fn find(&self, key: &str) -> Vec<(u32, usize)> {
        let k = key.trim();
        let k = match k.rsplit_once('.') {
            Some((a, v)) if !v.is_empty() && v.bytes().all(|c| c.is_ascii_digit()) => a,
            _ => k,
        }
        .to_ascii_uppercase();
        let n = &self.b.name;
        let i = partition(n.rows, |i| n.key.str(i) < k.as_str());
        if i < n.rows && n.key.str(i) == k {
            n.hits.get(i).iter().map(|&h| (h >> 28, (h & ((1 << 28) - 1)) as usize)).collect()
        } else {
            vec![]
        }
    }
    /// Keys starting with `prefix` (upper-cased), at most `limit`, in order.
    pub fn keys_with(&self, prefix: &str, limit: usize) -> Vec<&str> {
        let p = prefix.trim().to_ascii_uppercase();
        let n = &self.b.name;
        let i = partition(n.rows, |i| n.key.str(i) < p.as_str());
        (i..n.rows).map(|i| n.key.str(i)).take_while(|k| k.starts_with(&p)).take(limit).collect()
    }

    /// The exons of transcript `t`, in order.
    pub fn tx_exons(&self, t: usize) -> impl Iterator<Item = (u32, u32)> + '_ {
        let b = &self.b;
        let lo = b.gene.exon_lo[b.tx.gene[t] as usize] as usize;
        b.tx.exons.get(t).iter().map(move |&i| (b.exon.start[lo + i as usize], b.exon.end[lo + i as usize]))
    }

    /// Exon map of chromosome `c` over the transcripts `keep` accepts: the gene extents of those transcripts merged where
    /// they overlap ("loci"), and their exons merged; both sorted, half-open.
    pub fn exon_map(&self, c: usize, mut keep: impl FnMut(usize, usize) -> bool) -> (Vec<(u32, u32)>, Vec<(u32, u32)>) {
        let b = &self.b;
        let (mut loci, mut ex) = (Vec::new(), Vec::new());
        for g in self.genes_of(c) {
            let (mut lo, mut hi) = (u32::MAX, 0);
            for t in b.gene.tx_lo[g] as usize..b.gene.tx_hi[g] as usize {
                if !keep(g, t) {
                    continue;
                }
                for (s, e) in self.tx_exons(t) {
                    ex.push((s, e));
                    (lo, hi) = (lo.min(s), hi.max(e));
                }
            }
            if lo < hi {
                loci.push((lo, hi));
            }
        }
        (union(loci), union(ex))
    }

    /// Strand mask (1 '+', 2 '-') of an annotated junction; 0 when not annotated.
    pub fn junction(&self, c: usize, s: u32, e: u32) -> u8 {
        let j = &self.b.junction;
        let key = (c as u32, s, e);
        let i = partition(j.rows, |i| (j.chrom[i], j.start[i], j.end[i]) < key);
        if i < j.rows && (j.chrom[i], j.start[i], j.end[i]) == key {
            j.strand[i]
        } else {
            0
        }
    }
    /// Site mask at a position (1 / 2 intron start + / -, 4 / 8 intron end + / -, 16 exon start, 32 exon end).
    pub fn site(&self, c: usize, pos: u32) -> u8 {
        let x = &self.b.site;
        let key = (c as u32, pos);
        let i = partition(x.rows, |i| (x.chrom[i], x.pos[i]) < key);
        if i < x.rows && (x.chrom[i], x.pos[i]) == key {
            x.mask[i]
        } else {
            0
        }
    }

    /// A value of the `source` table.
    pub fn source(&self, key: &str) -> Option<&str> {
        let s = &self.b.source;
        (0..s.rows).find(|&i| s.key.str(i) == key).map(|i| s.value.str(i))
    }
}

/// Sorted, overlapping or touching intervals merged.
fn union(mut v: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
    v.sort_unstable();
    let mut out: Vec<(u32, u32)> = Vec::with_capacity(v.len());
    for (a, b) in v {
        match out.last_mut() {
            Some(l) if a <= l.1 => l.1 = l.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

fn partition(n: usize, lt: impl Fn(usize) -> bool) -> usize {
    let (mut a, mut b) = (0, n);
    while a < b {
        let m = a + (b - a) / 2;
        if lt(m) {
            a = m + 1;
        } else {
            b = m;
        }
    }
    a
}
