//! Places of the tested units of the FDR curves: the exact region a unit tests (chromosome id of the program's annotation, strand,
//! sorted stretches), so two units share a place only when they test the same stretches. A program installs the table (`install`,
//! once, before the curves); the `keep` best units of each curve (raw p; q for a method without p) are then written with their place
//! (`<method>_units`; `Curve::units` holds them). Without it nothing is placed or kept.
//!
//! A place id is the row of the region in this process's table (the order the regions are met in); a program that stores places keeps
//! their regions (`region`) and places them again (`of_cid`). Text is made only for a table that leaves as a file (`Region::text`).
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, RwLock};

/// a unit without a place (not placed, or no table)
pub const NONE: u32 = u32::MAX;

/// The region of a place: chromosome id, strand (b'+' / b'-' / b'.'), sorted distinct stretches.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Region {
    pub chrom: u32,
    pub strand: u8,
    pub regs: Box<[(i64, i64)]>,
}

impl Region {
    pub fn new(chrom: u32, strand: u8, regs: &[(i64, i64)]) -> Region {
        let mut r = regs.to_vec();
        r.sort_unstable();
        r.dedup();
        Region { chrom, strand, regs: r.into_boxed_slice() }
    }
    /// first start, last end
    pub fn span(&self) -> (i64, i64) {
        (self.regs.iter().map(|r| r.0.min(r.1)).min().unwrap_or(0), self.regs.iter().map(|r| r.0.max(r.1)).max().unwrap_or(0))
    }
    /// "chr1:+:100-200,300-400"
    pub fn text(&self) -> String {
        let c = chrom_name(self.chrom);
        format!("{}:{}:{}", c, self.strand as char, self.regs.iter().map(|(s, e)| format!("{s}-{e}")).collect::<Vec<_>>().join(","))
    }
}

struct Installed {
    /// chromosome names by chromosome id of the program's annotation
    chroms: Vec<String>,
    chrom_id: HashMap<String, u32>,
    /// (chromosome id, strand) of every gene of the program's annotation
    genes: Vec<(u32, u8)>,
    keep: usize,
    ids: Mutex<HashMap<Arc<Region>, u32>>,
    rows: RwLock<Vec<Arc<Region>>>,
}

static LOC: OnceLock<Installed> = OnceLock::new();

/// Install the table: `chroms` / `genes` = the annotation's chromosome names and (chromosome id, strand) per gene (for `of` /
/// `of_gene`); `keep` = units written per contrast and permutation. A second call is ignored.
pub fn install(chroms: Vec<String>, genes: Vec<(u32, u8)>, keep: usize) {
    if LOC.get().is_some() {
        return;
    }
    let chrom_id = chroms.iter().enumerate().map(|(i, c)| (c.clone(), i as u32)).collect();
    let _ = LOC.set(Installed { chroms, chrom_id, genes, keep, ids: Mutex::default(), rows: RwLock::default() });
}

/// units kept per contrast and permutation (0 = no table)
pub fn keep() -> usize {
    LOC.get().map_or(0, |x| x.keep)
}

pub fn on() -> bool {
    LOC.get().is_some()
}

/// place of regions on an annotation chromosome strand
pub fn of_cid(cid: u32, strand: u8, regs: &[(i64, i64)]) -> u32 {
    let Some(x) = LOC.get() else { return NONE };
    if regs.is_empty() || cid as usize >= x.chroms.len() {
        return NONE;
    }
    let r = Arc::new(Region::new(cid, strand, regs));
    let mut ids = x.ids.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&i) = ids.get(&r) {
        return i;
    }
    let mut rows = x.rows.write().unwrap_or_else(|e| e.into_inner());
    let i = rows.len() as u32;
    rows.push(r.clone());
    ids.insert(r, i);
    i
}

/// place of regions on a chromosome (by name) strand
pub fn of(chrom: &str, strand: u8, regs: &[(i64, i64)]) -> u32 {
    match LOC.get().and_then(|x| x.chrom_id.get(chrom).copied()) {
        Some(c) => of_cid(c, strand, regs),
        None => NONE,
    }
}

/// place of regions of an annotation gene
pub fn of_gene(gene: u32, regs: &[(i64, i64)]) -> u32 {
    match LOC.get().and_then(|x| x.genes.get(gene as usize).copied()) {
        Some((c, s)) => of_cid(c, s, regs),
        None => NONE,
    }
}

/// the region of a place (None for `NONE` or without a table)
pub fn region(id: u32) -> Option<Arc<Region>> {
    let x = LOC.get()?;
    x.rows.read().unwrap_or_else(|e| e.into_inner()).get(id as usize).cloned()
}

/// name of an annotation chromosome id ("" when unknown)
pub fn chrom_name(cid: u32) -> &'static str {
    LOC.get().and_then(|x| x.chroms.get(cid as usize)).map_or("", |s| s.as_str())
}

/// The place columns of a table: chromosome, strand, starts and ends of the stretches (lists); empty cells for `NONE`.
pub fn columns(t: &mut crate::out::Table, places: impl IntoIterator<Item = u32>) {
    let (mut chrom, mut strand, mut off, mut s, mut e) = (Vec::new(), Vec::new(), vec![0u32], Vec::new(), Vec::new());
    for p in places {
        match region(p) {
            Some(r) => {
                chrom.push(chrom_name(r.chrom).to_string());
                strand.push((r.strand as char).to_string());
                s.extend(r.regs.iter().map(|x| x.0));
                e.extend(r.regs.iter().map(|x| x.1));
            }
            None => {
                chrom.push(String::new());
                strand.push(String::new());
            }
        }
        off.push(s.len() as u32);
    }
    t.str("chrom", chrom).str("strand", strand).list("starts", off.clone(), s).list("ends", off, e);
}
