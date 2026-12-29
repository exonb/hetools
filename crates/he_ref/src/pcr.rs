//! Primer search on a genome (an in-silico PCR): every site of one or two short sequences (12 to 64 bases) on both strands with
//! at most a few mismatches, found by a scan of the 2-bit genome (no index), then the products: a site on the plus strand and
//! one on the minus strand of the same record whose span is within a size range. Every pairing counts (forward with reverse,
//! and either primer with itself), as in a real reaction.
//!
//! The scan keeps the last 64 bases in a u128 and compares each primer (and its reverse complement) by XOR and a popcount of
//! the differing base pairs; IUPAC codes and N in a primer match anything. Sites touching an N run are dropped (N is stored as
//! A). The genome only: a primer across an exon junction has no genome site.
use crate::seq::SeqFile;

pub const MIN_LEN: usize = 12;
pub const MAX_LEN: usize = 64;
/// bases at the 3' end whose mismatches are counted apart (they decide extension)
pub const END3: usize = 5;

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
}

impl Default for Opts {
    fn default() -> Opts {
        Opts { max_mm: 2, min_size: 50, max_size: 800, max_sites: 5000, max_products: 200 }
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

const LO: u128 = 0x5555_5555_5555_5555_5555_5555_5555_5555;

/// sites in genome bases a..b (one record from `rec0`, the record's start on the genome) of the patterns
fn scan(genome: &[u8], rec0: u64, a: u64, b: u64, ps: &[Pat], max_mm: u32, chrom: usize, out: &mut Vec<Site>) {
    let lmax = ps.iter().map(|p| p.m).max().unwrap();
    let mut w = 0u128;
    for i in a..b {
        let base = ((genome[(i >> 2) as usize] >> ((i & 3) * 2)) & 3) as u128;
        w = (w << 2) | base;
        if i + 1 < a + lmax as u64 && i + 1 - a < ps.iter().map(|p| p.m).min().unwrap() as u64 {
            continue;
        }
        for p in ps {
            if i + 1 < a + p.m as u64 {
                continue;
            }
            let x = (w ^ p.code) & p.care;
            let y = (x | (x >> 1)) & LO;
            let mm = y.count_ones();
            if mm <= max_mm {
                let end3 = if p.strand == b'+' { y & ((1u128 << (2 * END3)) - 1) } else { y >> (2 * (p.m - END3)) };
                let start = i + 1 - p.m as u64 - rec0;
                out.push(Site { primer: p.primer, chrom, strand: p.strand, start, end: start + p.m as u64, mm, mm3: end3.count_ones() });
            }
        }
    }
}

const PIECE: u64 = 1 << 22;

/// Sites and products of `primers` (one or two sequences of MIN_LEN..=MAX_LEN bases).
pub fn search(seq: &SeqFile, primers: &[&[u8]], o: &Opts) -> Found {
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
    let cap = o.max_sites + 1;
    let found: Vec<Vec<Site>> = he_par::map(&pieces, |&(c, a, b)| {
        let mut v = Vec::new();
        let s = seq.start(c);
        scan(genome, s, a, b, &ps, o.max_mm, c, &mut v);
        // a site wholly inside the overlap belongs to the next piece
        let own = a + PIECE;
        v.retain(|x| x.start + s < own);
        let nr = seq.packed(c).1;
        v.retain(|x| {
            let k = nr.partition_point(|r| (r[1] as u64) <= x.start);
            k == nr.len() || (nr[k][0] as u64) >= x.end
        });
        v.truncate(cap * primers.len());
        v
    });
    let mut sites: Vec<Site> = found.into_iter().flatten().collect();
    sites.sort_by_key(|x| (x.mm, x.mm3, x.chrom, x.start));
    let mut kept = vec![0usize; primers.len()];
    let mut truncated = false;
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
    let mut out = Vec::new();
    for (f, s) in sites.iter().enumerate().filter(|x| x.1.strand == b'+') {
        let lo = rev.partition_point(|&i| (sites[i].chrom, sites[i].end) < (s.chrom, s.start + o.min_size));
        for &r in &rev[lo..] {
            let t = &sites[r];
            if t.chrom != s.chrom || t.end > s.start + o.max_size {
                break;
            }
            if t.start >= s.start {
                out.push(Product { chrom: s.chrom, start: s.start, end: t.end, fwd: f, rev: r });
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
