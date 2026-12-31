//! Primer search on a genome (an in-silico PCR): every site of one or two short sequences (12 to 64 bases) on both strands with
//! at most a few mismatches, found by a scan of the 2-bit genome (no index), then the products: a site on the plus strand and
//! one on the minus strand of the same record whose span is within a size range. Every pairing counts (forward with reverse,
//! and either primer with itself), as in a real reaction.
//!
//! The scan keeps the last 64 bases in a u128 and compares each primer (and its reverse complement) by XOR and a popcount of
//! the differing base pairs; IUPAC codes and N in a primer match anything. Sites touching an N run are dropped (N is stored as
//! A). The genome only: a primer across an exon junction has no genome site.
use crate::seq::SeqFile;
use std::sync::atomic::{AtomicUsize, Ordering};

pub const MIN_LEN: usize = 12;
pub const MAX_LEN: usize = 64;
/// bases at the 3' end whose mismatches are counted apart (they decide extension)
pub const END3: usize = 5;
/// matching bases a site needs at least (definite primer bases minus mismatches): fewer match all over the genome
pub const MIN_INFORMATIVE: usize = 11;

/// A primer that can be searched with `max_mm` mismatches: MIN_LEN..=MAX_LEN bases, IUPAC letters, enough definite ones.
pub fn check(p: &[u8], max_mm: u32) -> Result<(), String> {
    if p.len() < MIN_LEN || p.len() > MAX_LEN {
        return Err(format!("a primer needs {MIN_LEN} to {MAX_LEN} bases (got {})", p.len()));
    }
    if let Some(&b) = p.iter().find(|b| !b"ACGTRYSWKMBDHVN".contains(&b.to_ascii_uppercase())) {
        return Err(format!("not a base: {:?}", b as char));
    }
    let definite = p.iter().filter(|&&b| crate::seed::enc(b).is_some()).count();
    if definite < MIN_INFORMATIVE + max_mm as usize {
        return Err(format!("a primer needs at least {} definite bases (A, C, G, T) with {max_mm} mismatches allowed", MIN_INFORMATIVE + max_mm as usize));
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub struct Opts {
    /// mismatches allowed per site
    pub max_mm: u32,
    /// product sizes, inclusive
    pub min_size: u64,
    pub max_size: u64,
    /// sites kept per primer (repeats); beyond it the result says truncated
    pub max_sites: usize,
    pub max_products: usize,
    /// every position compared with every primer (no seed filter; to check the filter)
    pub full_scan: bool,
}

impl Default for Opts {
    fn default() -> Opts {
        Opts { max_mm: 2, min_size: 50, max_size: 800, max_sites: 5000, max_products: 200, full_scan: false }
    }
}

/// A primer site: `start..end` on record `chrom` (0-based half-open, plus strand); strand '+' = the primer as given lies on
/// the plus strand (it extends rightwards), '-' = its reverse complement does (it extends leftwards).
#[derive(Clone, Copy, Debug)]
pub struct Site {
    pub primer: u8,
    pub chrom: usize,
    pub strand: u8,
    pub start: u64,
    pub end: u64,
    pub mm: u32,
    /// mismatches among the 3'-most END3 bases of the primer
    pub mm3: u32,
}

/// A product: from the start of a plus-strand site to the end of a minus-strand one (indices into the sites).
#[derive(Clone, Copy, Debug)]
pub struct Product {
    pub chrom: usize,
    pub start: u64,
    pub end: u64,
    pub fwd: usize,
    pub rev: usize,
}

pub struct Found {
    pub sites: Vec<Site>,
    pub products: Vec<Product>,
    /// a primer had more than max_sites sites (the extra ones, and their products, are missing)
    pub truncated: bool,
}

/// one primer strand as compared: the code (first base in the high bits), the care mask, the length
struct Pat {
    primer: u8,
    strand: u8,
    m: usize,
    code: u128,
    care: u128,
}

fn pats(primer: u8, p: &[u8]) -> [Pat; 2] {
    let m = p.len();
    let (mut code, mut care, mut rcode, mut rcare) = (0u128, 0u128, 0u128, 0u128);
    for (j, &b) in p.iter().enumerate() {
        let (c, k) = match crate::seed::enc(b) {
            Some(c) => (c as u128, 3u128),
            None => (0, 0),
        };
        let sh = 2 * (m - 1 - j);
        code |= c << sh;
        care |= k << sh;
        // the reverse complement: base j of the primer is base m-1-j of it, complemented
        rcode |= ((3 - c) & k) << (2 * j);
        rcare |= k << (2 * j);
    }
    [Pat { primer, strand: b'+', m, code, care }, Pat { primer, strand: b'-', m, code: rcode, care: rcare }]
}

/// the low 2m bits
fn bits(m: usize) -> u128 {
    if m >= 64 { u128::MAX } else { (1u128 << (2 * m)) - 1 }
}

const LO: u128 = 0x5555_5555_5555_5555_5555_5555_5555_5555;

/// mismatches and 3'-end mismatches of a pattern against the window of its length ending at a position (code `w`, first
/// base in the high bits)
#[inline]
fn hit(p: &Pat, w: u128, max_mm: u32) -> Option<(u32, u32)> {
    let x = (w ^ p.code) & p.care;
    let y = (x | (x >> 1)) & LO;
    let mm = y.count_ones();
    if mm > max_mm {
        return None;
    }
    let end3 = if p.strand == b'+' { y & ((1u128 << (2 * END3)) - 1) } else { y >> (2 * (p.m - END3)) };
    Some((mm, end3.count_ones()))
}

#[inline]
fn base_at(genome: &[u8], i: u64) -> u32 {
    ((genome[(i >> 2) as usize] >> ((i & 3) * 2)) & 3) as u32
}

/// One stretch of one record to scan: genome bases a..b, sites starting in a..own kept, the record from rec0 to rec1.
#[derive(Clone, Copy)]
struct Span {
    chrom: usize,
    rec0: u64,
    rec1: u64,
    a: u64,
    b: u64,
}

/// Seed filter (pigeonhole): with at most k mismatches, one of k + 1 disjoint pieces of a primer matches exactly. The pieces
/// (l bases, 4..=10) of every pattern are in a table indexed by the l-mer code; a position whose l-mer is in it is
/// checked in full. None when a primer has ambiguous bases or the pieces would be shorter than 4 (then every position is
/// compared).
struct Filter {
    l: usize,
    table: Vec<u32>,
    /// per probe bit: (pattern, first base of the piece in the pattern)
    probes: Vec<(usize, usize)>,
}

fn filter(ps: &[Pat], max_mm: u32) -> Option<Filter> {
    let k = max_mm as usize + 1;
    if ps.iter().any(|p| p.care != bits(p.m)) {
        return None;
    }
    let l = (ps.iter().map(|p| p.m).min()? / k).min(10);
    if l < 4 || ps.len() * k > 32 {
        return None;
    }
    let mut table = vec![0u32; 1 << (2 * l)];
    let mut probes = Vec::new();
    for (pi, p) in ps.iter().enumerate() {
        for t in 0..k {
            let a = t * l;
            let code = ((p.code >> (2 * (p.m - a - l))) as u64 & ((1u64 << (2 * l)) - 1)) as usize;
            table[code] |= 1 << probes.len();
            probes.push((pi, a));
        }
    }
    Some(Filter { l, table, probes })
}

#[allow(clippy::too_many_arguments)]
/// sites in a span by the filter; stops when the sites found by every span together pass `budget`
fn scan_filtered(genome: &[u8], sp: Span, own: u64, ps: &[Pat], f: &Filter, max_mm: u32, found: &AtomicUsize, budget: usize, out: &mut Vec<Site>) {
    let mask = (1u32 << (2 * f.l)) - 1;
    let mut w = 0u32;
    for i in sp.a..sp.b {
        w = ((w << 2) | base_at(genome, i)) & mask;
        if i + 1 < sp.a + f.l as u64 {
            continue;
        }
        let mut e = f.table[w as usize];
        while e != 0 {
            let bit = e.trailing_zeros() as usize;
            e &= e - 1;
            let (pi, pa) = f.probes[bit];
            let p = &ps[pi];
            let Some(s) = (i + 1 - f.l as u64).checked_sub(pa as u64) else { continue };
            if s < sp.a || s >= own || s + p.m as u64 > sp.rec1 {
                continue;
            }
            let code = (s..s + p.m as u64).fold(0u128, |c, j| (c << 2) | base_at(genome, j) as u128);
            if let Some((mm, mm3)) = hit(p, code, max_mm) {
                let start = s - sp.rec0;
                out.push(Site { primer: p.primer, chrom: sp.chrom, strand: p.strand, start, end: start + p.m as u64, mm, mm3 });
                if found.fetch_add(1, Ordering::Relaxed) >= budget {
                    return;
                }
            }
        }
    }
    // a site whose pieces match several times is found as often
    out.sort_unstable_by_key(|x| (x.start, x.primer, x.strand));
    out.dedup_by_key(|x| (x.start, x.primer, x.strand));
}

#[allow(clippy::too_many_arguments)]
/// sites in a span, every position compared with every pattern
fn scan(genome: &[u8], sp: Span, own: u64, ps: &[Pat], max_mm: u32, found: &AtomicUsize, budget: usize, out: &mut Vec<Site>) {
    let mut w = 0u128;
    for i in sp.a..sp.b {
        w = (w << 2) | base_at(genome, i) as u128;
        for p in ps {
            if i + 1 < sp.a + p.m as u64 {
                continue;
            }
            let s = i + 1 - p.m as u64;
            if s >= own {
                continue;
            }
            if let Some((mm, mm3)) = hit(p, w, max_mm) {
                let start = s - sp.rec0;
                out.push(Site { primer: p.primer, chrom: sp.chrom, strand: p.strand, start, end: start + p.m as u64, mm, mm3 });
                if found.fetch_add(1, Ordering::Relaxed) >= budget {
                    return;
                }
            }
        }
    }
}

const PIECE: u64 = 1 << 22;

/// Sites and products of `primers` (one or two sequences passing `check`; others give nothing). Memory is bounded: the scan
/// stops after 4 x max_sites sites per primer (truncated).
pub fn search(seq: &SeqFile, primers: &[&[u8]], o: &Opts) -> Found {
    if primers.is_empty() || primers.len() > 2 || primers.iter().any(|p| check(p, o.max_mm).is_err()) {
        return Found { sites: Vec::new(), products: Vec::new(), truncated: false };
    }
    let ps: Vec<Pat> = primers.iter().enumerate().flat_map(|(i, p)| pats(i as u8, p)).collect();
    let lmax = ps.iter().map(|p| p.m).max().unwrap_or(0) as u64;
    let genome = seq.genome();
    // pieces: (record, a, b) on the genome, each running lmax - 1 bases into the next so no site is lost
    let mut pieces = Vec::new();
    for c in 0..seq.n_chrom() {
        let (s, n) = (seq.start(c), seq.len(c));
        let mut a = s;
        while a < s + n {
            let b = (a + PIECE + lmax - 1).min(s + n);
            pieces.push((c, a, b));
            a += PIECE;
        }
    }
    let budget = 4 * (o.max_sites + 1) * primers.len();
    let count = AtomicUsize::new(0);
    let fl = if o.full_scan { None } else { filter(&ps, o.max_mm) };
    let found: Vec<Vec<Site>> = he_par::map(&pieces, |&(c, a, b)| {
        let mut v = Vec::new();
        if count.load(Ordering::Relaxed) >= budget {
            return v;
        }
        let s = seq.start(c);
        let sp = Span { chrom: c, rec0: s, rec1: s + seq.len(c), a, b };
        // a site starting in the overlap belongs to the next piece
        let own = a + PIECE;
        match &fl {
            Some(f) => scan_filtered(genome, sp, own, &ps, f, o.max_mm, &count, budget, &mut v),
            None => scan(genome, sp, own, &ps, o.max_mm, &count, budget, &mut v),
        }
        let nr = seq.packed(c).1;
        v.retain(|x| {
            let k = nr.partition_point(|r| (r[1] as u64) <= x.start);
            k == nr.len() || (nr[k][0] as u64) >= x.end
        });
        v
    });
    let over = count.load(Ordering::Relaxed) >= budget;
    let mut sites: Vec<Site> = found.into_iter().flatten().collect();
    sites.sort_by_key(|x| (x.mm, x.mm3, x.chrom, x.start));
    let mut kept = vec![0usize; primers.len()];
    let mut truncated = over;
    sites.retain(|x| {
        let k = &mut kept[x.primer as usize];
        *k += 1;
        truncated |= *k > o.max_sites;
        *k <= o.max_sites
    });
    let products = pair(&sites, o);
    Found { sites, products, truncated }
}

/// products of the sites within the size range, the fewest mismatches (3' ones weighed 3 times) first
fn pair(sites: &[Site], o: &Opts) -> Vec<Product> {
    let mut rev: Vec<usize> = (0..sites.len()).filter(|&i| sites[i].strand == b'-').collect();
    rev.sort_by_key(|&i| (sites[i].chrom, sites[i].end));
    // bounded: a repeat array of sites would pair every one with every one
    let limit = 200 * o.max_products.max(1);
    let mut out = Vec::new();
    'all: for (f, s) in sites.iter().enumerate().filter(|x| x.1.strand == b'+') {
        let lo = rev.partition_point(|&i| (sites[i].chrom, sites[i].end) < (s.chrom, s.start + o.min_size));
        for &r in &rev[lo..] {
            let t = &sites[r];
            if t.chrom != s.chrom || t.end > s.start + o.max_size {
                break;
            }
            if t.start >= s.start {
                out.push(Product { chrom: s.chrom, start: s.start, end: t.end, fwd: f, rev: r });
                if out.len() >= limit {
                    break 'all;
                }
            }
        }
    }
    let cost = |p: &Product| {
        let (a, b) = (&sites[p.fwd], &sites[p.rev]);
        a.mm + b.mm + 3 * (a.mm3 + b.mm3)
    };
    out.sort_by_key(|p| (cost(p), p.end - p.start, p.chrom, p.start));
    out.truncate(o.max_products);
    out
}
