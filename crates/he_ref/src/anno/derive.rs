//! Merged genes -> the rows of the file: genes sorted, each gene's distinct exons and introns, transcripts as exon indices,
//! exon / intron flags (the jcdb rules), the main transcript, and the file-wide junction, site and name tables.
use super::model::*;
use std::collections::{BTreeMap, HashMap};

pub mod exf {
    pub const CODING: u16 = 1;
    pub const NMD: u16 = 2;
    /// internal exon of an NMD transcript, absent from every protein-coding transcript and not overlapping a coding exon
    pub const POISON: u16 = 4;
    /// only in retained_intron transcripts
    pub const RI_TX: u16 = 8;
    /// first / last exon in every transcript holding it
    pub const TERMINAL_ONLY: u16 = 16;
    /// terminal in some transcript and overlapping an internal exon of another one
    pub const TERM_OVERLAP: u16 = 32;
    pub const IN_CDS: u16 = 64;
    pub const TERMINAL: u16 = 128;
    pub const INTERNAL: u16 = 256;
}

pub mod inf {
    pub const TERM: u8 = 1;
    pub const TERM_OVERLAP: u8 = 2;
}

/// One gene laid out.
pub struct LGene {
    pub g: Gene,
    pub start: u32,
    pub end: u32,
    pub exons: Vec<(u32, u32)>,
    pub exon_ids: Vec<String>,
    pub exon_flags: Vec<u16>,
    /// per transcript (in `g.txs` order, sorted): indices into `exons`
    pub tx_exons: Vec<Vec<u16>>,
    pub introns: Vec<(u32, u32)>,
    pub intron_flags: Vec<u8>,
    pub main_tx: u32,
    pub exonic: u32,
}

pub struct Laid {
    pub chroms: Vec<String>,
    pub chrom_len: Vec<u64>,
    pub genes: Vec<LGene>,
    pub junctions: Vec<(u32, u32, u32, u8)>,
    pub sites: Vec<(u32, u32, u8)>,
    /// key -> hits (kind << 28 | row)
    pub names: Vec<(String, Vec<u32>)>,
    /// (name, class), sorted by name and class; row 0 is ("", 0)
    pub biotypes: Vec<(String, u8)>,
    /// sorted; row 0 is ""
    pub labels: Vec<String>,
}

impl Laid {
    /// The row of a biotype (name, class) in `biotypes`.
    pub fn bt(&self, name: &str, class: u8) -> u16 {
        self.biotypes.binary_search_by(|x| (x.0.as_str(), x.1).cmp(&(name, class))).map_or(0, |i| i as u16)
    }
    /// The row of a label in `labels`.
    pub fn label(&self, name: &str) -> u16 {
        self.labels.binary_search_by(|x| x.as_str().cmp(name)).map_or(0, |i| i as u16)
    }
}

/// Exon and intron flags of one gene (`exf`, `inf`; the jcdb rules), whatever the coordinate and index types: `exons` the
/// distinct exons sorted, `txs` each transcript's exon indices ascending, `tbio` each transcript's biotype class (`bio::*`; missing = other),
/// `cds` the CDS spans of the protein-coding transcripts. Returns the exon flags and every intron (sorted) with its flags.
pub fn gene_flags<T: Copy + Ord, X: Copy + Into<u64>, V: AsRef<[X]>>(exons: &[(T, T)], txs: &[V], tbio: &[u8], cds: &[(T, T)]) -> (Vec<u16>, Vec<((T, T), u8)>) {
    let n = exons.len();
    let mut f = vec![0u16; n];
    let (mut n_tx, mut n_ri, mut n_term) = (vec![0u32; n], vec![0u32; n], vec![0u32; n]);
    for (t, ix) in txs.iter().enumerate() {
        let ix = ix.as_ref();
        let b = tbio.get(t).copied().unwrap_or(bio::OTHER);
        let last = ix.len().saturating_sub(1);
        for (k, &x) in ix.iter().enumerate() {
            let x = x.into() as usize;
            let terminal = k == 0 || k == last;
            n_tx[x] += 1;
            if terminal {
                n_term[x] += 1;
                f[x] |= exf::TERMINAL;
            } else {
                f[x] |= exf::INTERNAL;
            }
            match b {
                bio::CODING => f[x] |= exf::CODING,
                bio::NMD => {
                    f[x] |= exf::NMD;
                    if !terminal {
                        f[x] |= exf::POISON;
                    }
                }
                bio::RETAINED_INTRON => n_ri[x] += 1,
                _ => {}
            }
        }
    }
    for x in 0..n {
        if f[x] & exf::CODING != 0 {
            f[x] &= !exf::POISON;
        }
        if n_tx[x] > 0 && n_ri[x] == n_tx[x] {
            f[x] |= exf::RI_TX;
        }
        if n_tx[x] > 0 && n_term[x] == n_tx[x] {
            f[x] |= exf::TERMINAL_ONLY;
        }
        let (s, e) = exons[x];
        if cds.iter().any(|&(a, b)| a < e && s < b) {
            f[x] |= exf::IN_CDS;
        }
    }
    let coding: Vec<(T, T)> = (0..n).filter(|&x| f[x] & exf::CODING != 0).map(|x| exons[x]).collect();
    for x in 0..n {
        if f[x] & exf::POISON != 0 {
            let (s, e) = exons[x];
            if coding.iter().any(|&(a, b)| a < e && s < b) {
                f[x] &= !exf::POISON;
            }
        }
    }
    for x in 0..n {
        if f[x] & exf::TERMINAL == 0 {
            continue;
        }
        let (s, e) = exons[x];
        for y in 0..n {
            let (a, b) = exons[y];
            if a >= e {
                break;
            }
            if y != x && f[y] & exf::INTERNAL != 0 && s < b {
                f[x] |= exf::TERM_OVERLAP;
                break;
            }
        }
    }
    // introns: (transcripts, terminal in them, next to a TERM_OVERLAP exon)
    let mut im: BTreeMap<(T, T), (u32, u32, bool)> = BTreeMap::new();
    for ix in txs {
        let ix = ix.as_ref();
        if ix.len() < 2 {
            continue;
        }
        let last = ix.len() - 2;
        for k in 0..=last {
            let (x, y) = (ix[k].into() as usize, ix[k + 1].into() as usize);
            let e = im.entry((exons[x].1, exons[y].0)).or_insert((0, 0, false));
            e.0 += 1;
            if k == 0 || k == last {
                e.1 += 1;
                e.2 |= (k == 0 && f[x] & exf::TERM_OVERLAP != 0) || (k == last && f[y] & exf::TERM_OVERLAP != 0);
            }
        }
    }
    let introns = im.into_iter().map(|(k, v)| (k, if v.1 == v.0 { inf::TERM | if v.2 { inf::TERM_OVERLAP } else { 0 } } else { 0 })).collect();
    (f, introns)
}

fn lay_gene(mut g: Gene) -> Result<LGene, String> {
    g.txs.sort_by(|a, b| a.span().cmp(&b.span()).then_with(|| a.id.cmp(&b.id)));
    let mut ex: BTreeMap<(u32, u32), String> = BTreeMap::new();
    for t in &g.txs {
        for (e, id) in t.exons.iter().zip(&t.exon_ids) {
            let slot = ex.entry(*e).or_default();
            if slot.is_empty() {
                *slot = id.clone();
            }
        }
    }
    if ex.len() > u16::MAX as usize {
        return Err(format!("gene {}: {} distinct exons, more than u16", g.id, ex.len()));
    }
    let (exons, exon_ids): (Vec<(u32, u32)>, Vec<String>) = ex.into_iter().unzip();
    let ix: HashMap<(u32, u32), u16> = exons.iter().enumerate().map(|(i, e)| (*e, i as u16)).collect();
    let tx_exons: Vec<Vec<u16>> = g.txs.iter().map(|t| t.exons.iter().map(|e| ix[e]).collect()).collect();
    let tbio: Vec<u8> = g.txs.iter().map(|t| t.biotype).collect();
    let cds: Vec<(u32, u32)> = g.txs.iter().filter(|t| t.biotype == bio::CODING).filter_map(|t| t.cds_span()).collect();
    let (exon_flags, iv) = gene_flags(&exons, &tx_exons, &tbio, &cds);
    let (introns, intron_flags): (Vec<(u32, u32)>, Vec<u8>) = iv.into_iter().unzip();
    let key = |t: &Tx| (t.tags & tag::MANE != 0, t.tags & tag::CANONICAL != 0, t.tags & tag::MAIN != 0, t.cds_len(), t.len());
    let main_tx = (0..g.txs.len()).max_by(|&a, &b| key(&g.txs[a]).cmp(&key(&g.txs[b])).then(b.cmp(&a))).map_or(NONE, |i| i as u32);
    // the union of the exons
    let mut exonic = 0u32;
    let mut cur: Option<(u32, u32)> = None;
    for &(s, e) in &exons {
        match cur {
            Some((a, b)) if s <= b => cur = Some((a, b.max(e))),
            _ => {
                if let Some((a, b)) = cur {
                    exonic += b - a;
                }
                cur = Some((s, e));
            }
        }
    }
    exonic += cur.map_or(0, |(a, b)| b - a);
    if g.biotype_name.is_empty() {
        // an added gene without a biotype: its main transcript's
        if let Some(t) = g.txs.get(main_tx as usize) {
            g.biotype_name = t.biotype_name.clone();
            g.biotype = if t.biotype == bio::CODING { bio::CODING } else { bio::code(&g.biotype_name) };
        }
    }
    let (start, end) = g.span();
    Ok(LGene { g, start, end, exons, exon_ids, exon_flags, tx_exons, introns, intron_flags, main_tx, exonic })
}

fn strip_version(s: &str) -> &str {
    match s.rsplit_once('.') {
        Some((a, v)) if !v.is_empty() && v.bytes().all(|c| c.is_ascii_digit()) => a,
        _ => s,
    }
}

/// Lay out merged genes on `chroms` (lengths: from the sequence file when known, else the largest end).
pub fn lay(chroms: Vec<String>, len_of: impl Fn(&str) -> Option<u64>, genes: Vec<Gene>) -> Result<Laid, String> {
    let mut genes: Vec<LGene> = he_par::map_owned(genes, lay_gene).into_iter().collect::<Result<_, _>>()?;
    genes.sort_by(|a, b| (a.g.chrom, a.start, a.end).cmp(&(b.g.chrom, b.start, b.end)).then_with(|| a.g.id.cmp(&b.g.id)));
    let mut chrom_len: Vec<u64> = chroms.iter().map(|c| len_of(c).unwrap_or(0)).collect();
    for g in &genes {
        let l = &mut chrom_len[g.g.chrom as usize];
        *l = (*l).max(g.end as u64);
    }
    let mut junc: BTreeMap<(u32, u32, u32), u8> = BTreeMap::new();
    let mut site: BTreeMap<(u32, u32), u8> = BTreeMap::new();
    let mut names: BTreeMap<String, Vec<u32>> = BTreeMap::new();
    let (mut tx_row, mut exon_row) = (0u32, 0u32);
    for (gi, g) in genes.iter().enumerate() {
        let c = g.g.chrom;
        let m = match g.g.strand {
            0 => 1u8,
            1 => 2,
            _ => 3,
        };
        for &(s, e) in &g.introns {
            *junc.entry((c, s, e)).or_insert(0) |= m;
            *site.entry((c, s)).or_insert(0) |= m;
            *site.entry((c, e)).or_insert(0) |= m << 2;
        }
        for &(s, e) in &g.exons {
            *site.entry((c, s)).or_insert(0) |= 16;
            *site.entry((c, e)).or_insert(0) |= 32;
        }
        let mut put = |k: &str, hit: u32| {
            let k = strip_version(k.trim()).to_ascii_uppercase();
            if !k.is_empty() {
                let v = names.entry(k).or_default();
                if v.last() != Some(&hit) {
                    v.push(hit);
                }
            }
        };
        let gh = 1 << 28 | gi as u32;
        for k in [&g.g.id, &g.g.symbol, &g.g.ncbi_symbol].into_iter().chain(&g.g.alias) {
            put(k, gh);
        }
        if !g.g.ncbi_id.is_empty() {
            put(&format!("GENEID:{}", g.g.ncbi_id), gh);
        }
        for (k, id) in g.exon_ids.iter().enumerate() {
            put(id, 3 << 28 | (exon_row + k as u32));
        }
        for (k, t) in g.g.txs.iter().enumerate() {
            // exon ids of transcripts that differ from the exon table (Ensembl ids follow the phase)
            for (id, &x) in t.exon_ids.iter().zip(&g.tx_exons[k]) {
                put(id, 3 << 28 | (exon_row + x as u32));
            }
        }
        exon_row += g.exons.len() as u32;
        for t in &g.g.txs {
            let th = 2 << 28 | tx_row;
            for k in [&t.id, &t.name, &t.ncbi_id, &t.ccds].into_iter().chain(&t.alias) {
                put(k, th);
            }
            tx_row += 1;
        }
    }
    if tx_row >= 1 << 28 || exon_row >= 1 << 28 || genes.len() >= 1 << 28 {
        return Err("more than 2^28 genes, transcripts or exons".into());
    }
    let mut biotypes: Vec<(String, u8)> = genes
        .iter()
        .flat_map(|g| {
            [(g.g.biotype_name.clone(), g.g.biotype), (g.g.ncbi_biotype_name.clone(), bio::code(&g.g.ncbi_biotype_name))]
                .into_iter()
                .chain(g.g.txs.iter().map(|t| (t.biotype_name.clone(), t.biotype)))
        })
        .chain(std::iter::once((String::new(), 0)))
        .collect();
    biotypes.sort_unstable();
    biotypes.dedup();
    let mut labels: Vec<String> = genes
        .iter()
        .flat_map(|g| [g.g.source.clone(), g.g.ncbi_source.clone()].into_iter().chain(g.g.txs.iter().map(|t| t.tsl.clone())))
        .chain(std::iter::once(String::new()))
        .collect();
    labels.sort_unstable();
    labels.dedup();
    if biotypes.len() > u16::MAX as usize || labels.len() > u16::MAX as usize {
        return Err("more than 65535 biotypes or labels".into());
    }
    Ok(Laid {
        biotypes,
        labels,
        chroms,
        chrom_len,
        genes,
        junctions: junc.into_iter().map(|((c, s, e), m)| (c, s, e, m)).collect(),
        sites: site.into_iter().map(|((c, p), m)| (c, p, m)).collect(),
        names: names.into_iter().collect(),
    })
}
