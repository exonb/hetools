//! Sequence search on a genome (a nucleotide BLAST for close sequences): the 32-mers of a query (both strands) found through
//! the seed index, the exact matches grouped by diagonal, each group aligned to the genome around it (banded Smith-Waterman,
//! affine gaps), one hit (HSP) per group; a spliced query (mRNA, cDNA) gives one hit per exon block.
//!
//! Sensitivity is that of a 32-base exact seed: a hit needs one stretch of 32 identical bases, so sequences of the same or a
//! close species are found, distant homologs are not. Scores are BLASTN's (+2 / -3, gaps 5 + 2 per base), with its Karlin-
//! Altschul values for them (lambda 0.625, K 0.41) for the bit score and the E-value against the whole genome.
use crate::seed::{base, code16, Layout, SeedFile, K};
use crate::seq::SeqFile;

/// Search settings.
#[derive(Clone, Debug)]
pub struct Opts {
    /// 32-mers whose minimizer has more genome positions are skipped (repeats)
    pub max_hits: usize,
    /// bases aligned beyond the outermost seeds of a group
    pub flank: usize,
    /// diagonal slack around a group (indels)
    pub band: usize,
    /// hits reported, best first
    pub max_out: usize,
    /// hits with a larger E-value are dropped
    pub max_evalue: f64,
    /// exact seeds kept per strand (memory bound; a long repeat-rich query reaches it)
    pub max_seeds: usize,
    /// cells of one banded alignment (13 bytes each); a larger group is skipped
    pub max_cells: usize,
}

impl Default for Opts {
    fn default() -> Opts {
        Opts { max_hits: 2000, flank: 300, band: 24, max_out: 50, max_evalue: 1e-5, max_seeds: 500_000, max_cells: 12_000_000 }
    }
}

/// One local alignment of the query on the genome. Positions 0-based half-open; the query ones on the query as given, the
/// genome ones on record `chrom` (plus strand); `strand` '-' = the reverse complement of the query aligns.
#[derive(Clone, Debug)]
pub struct Hsp {
    pub chrom: usize,
    pub strand: u8,
    pub q_start: usize,
    pub q_end: usize,
    pub g_start: u64,
    pub g_end: u64,
    pub score: i32,
    pub bits: f64,
    pub evalue: f64,
    /// alignment columns, identical columns, mismatches, gap openings, gap columns
    pub len: usize,
    pub ident: usize,
    pub mismatch: usize,
    pub gap_open: usize,
    pub gaps: usize,
    /// the aligned rows (query as aligned, i.e. reverse complemented on '-'; genome plus strand), '-' in gaps
    pub q_row: String,
    pub g_row: String,
}

const MATCH: i32 = 2;
const MISMATCH: i32 = -3;
const GAP_OPEN: i32 = 5;
const GAP_EXT: i32 = 2;
const LAMBDA: f64 = 0.625;
const KAPPA: f64 = 0.41;

/// codes 0..3 of a query, 4 for anything else (N, IUPAC)
fn codes(q: &[u8]) -> Vec<u8> {
    q.iter().map(|&b| crate::seed::enc(b).unwrap_or(4)).collect()
}

fn revcomp(c: &[u8]) -> Vec<u8> {
    c.iter().rev().map(|&b| if b < 4 { 3 - b } else { 4 }).collect()
}

/// exact seeds (query offset, genome position) of one strand: every 32-mer found through its minimizer and checked
fn seeds(seed: &SeedFile, genome: &[u8], glen: u64, q: &[u8], o: &Opts) -> Vec<(usize, u64)> {
    let n = q.len();
    let mut out = Vec::new();
    if n < 2 * K {
        return out;
    }
    let text: Vec<u8> = q.iter().map(|&c| if c < 4 { b"ACGT"[c as usize] } else { b'N' }).collect();
    let code_at = |i: usize| code16(&text[i..i + K]);
    let keys: Vec<Option<(u64, u32)>> = (0..=n - K).map(|i| code_at(i).map(|c| (seed.key(c), c))).collect();
    for p in 0..=n - 2 * K {
        // the minimizer of the 32-mer at p: leftmost least key of its 17 16-mers
        let mut m = None::<(usize, u64, u32)>;
        let mut ok = true;
        for (i, k) in keys.iter().enumerate().skip(p).take(K + 1) {
            match k {
                None => {
                    ok = false;
                    break;
                }
                Some((key, c)) => {
                    if m.is_none_or(|x| *key < x.1) {
                        m = Some((i, *key, *c));
                    }
                }
            }
        }
        let Some((mi, _, mc)) = m.filter(|_| ok) else { continue };
        let hits = seed.hits(mc);
        if hits.len() > o.max_hits {
            continue;
        }
        let off = (mi - p) as u64;
        for &h in hits {
            let Some(g) = (h as u64).checked_sub(off) else { continue };
            if g + 2 * K as u64 > glen {
                continue;
            }
            if (0..2 * K).all(|j| base(genome, g as usize + j) as u8 == q[p + j]) {
                out.push((p, g));
                if out.len() >= o.max_seeds {
                    return out;
                }
            }
        }
    }
    out
}

/// banded local alignment (affine gaps) of q[qa..qb] against the genome, diagonals g - q in [d0, d1]; None when nothing
/// scores. Returns (score, q range, g range, rows, counts).
#[allow(clippy::type_complexity)]
fn align(genome: &[u8], glen: u64, q: &[u8], qa: usize, qb: usize, d0: i64, d1: i64) -> Option<(i32, (usize, usize), (u64, u64), Vec<(u8, u8)>)> {
    let w = (d1 - d0 + 1) as usize;
    let rows = qb - qa;
    const NEG: i32 = i32::MIN / 4;
    // H (best), E (gap in the query: genome bases consumed), F (gap in the genome)
    let mut h = vec![NEG; (rows + 1) * (w + 2)];
    let mut e = vec![NEG; (rows + 1) * (w + 2)];
    let mut f = vec![NEG; (rows + 1) * (w + 2)];
    // traceback: 0 stop, 1 diag, 2 from E (left), 3 from F (up); bit 4: E extends, bit 5: F extends
    let mut tb = vec![0u8; (rows + 1) * (w + 2)];
    let at = |i: usize, k: usize| i * (w + 2) + k;
    let gpos = |i: usize, k: usize| -> i64 { (qa + i) as i64 + d0 + k as i64 - 1 };
    let mut best = (0, 0usize, 0usize);
    for i in 1..=rows {
        for k in 1..=w {
            // cell (query base qa + i - 1, genome base g); band column k = diagonal d0 + k - 1
            let g = gpos(i - 1, k);
            if g < 0 || g as u64 >= glen {
                continue;
            }
            let qc = q[qa + i - 1];
            let gc = base(genome, g as usize) as u8;
            let s = if qc < 4 && qc == gc { MATCH } else { MISMATCH };
            // diagonal predecessor: (i - 1, same diagonal k); left (genome - 1, same i): k - 1; up (query - 1, same g): k + 1
            let d = h[at(i - 1, k)].max(0) + s;
            let (eo, ee) = (h[at(i, k - 1)] - GAP_OPEN - GAP_EXT, e[at(i, k - 1)] - GAP_EXT);
            let (fo, fe) = (h[at(i - 1, k + 1)] - GAP_OPEN - GAP_EXT, f[at(i - 1, k + 1)] - GAP_EXT);
            let ev = eo.max(ee);
            let fv = fo.max(fe);
            let mut t = if ee > eo { 16 } else { 0 } | if fe > fo { 32 } else { 0 };
            let hv = d.max(ev).max(fv).max(0);
            t |= if hv == 0 { 0 } else if hv == d { 1 } else if hv == ev { 2 } else { 3 };
            h[at(i, k)] = hv;
            e[at(i, k)] = ev;
            f[at(i, k)] = fv;
            tb[at(i, k)] = t;
            if hv > best.0 {
                best = (hv, i, k);
            }
        }
    }
    if best.0 <= 0 {
        return None;
    }
    // traceback
    let (mut i, mut k) = (best.1, best.2);
    let mut cols: Vec<(u8, u8)> = Vec::new();
    let mut state = 0u8; // 0 H, 2 E, 3 F
    let q_end = qa + i;
    let g_end = gpos(i - 1, k) as u64 + 1;
    loop {
        let t = tb[at(i, k)];
        let st = if state == 0 { t & 3 } else { state };
        match st {
            0 => break,
            1 => {
                let g = gpos(i - 1, k) as usize;
                cols.push((q[qa + i - 1], base(genome, g) as u8));
                i -= 1;
                state = 0;
                if i == 0 || h[at(i, k)] <= 0 {
                    break;
                }
            }
            2 => {
                let g = gpos(i - 1, k) as usize;
                cols.push((5, base(genome, g) as u8));
                let ext = t & 16 != 0;
                k -= 1;
                state = if ext { 2 } else { 0 };
                if k == 0 {
                    break;
                }
            }
            _ => {
                cols.push((q[qa + i - 1], 5));
                let ext = t & 32 != 0;
                i -= 1;
                k += 1;
                state = if ext { 3 } else { 0 };
                if i == 0 || k > w {
                    break;
                }
            }
        }
    }
    cols.reverse();
    let q_start = q_end - cols.iter().filter(|c| c.0 != 5).count();
    let g_start = g_end - cols.iter().filter(|c| c.1 != 5).count() as u64;
    Some((best.0, (q_start, q_end), (g_start, g_end), cols))
}

/// The hits of `query` (bases as letters; anything but ACGT breaks the seeds and aligns as a mismatch) on the genome of
/// `seq`, best first.
pub fn search(seq: &SeqFile, seed: &SeedFile, l: &Layout, query: &[u8], o: &Opts) -> Vec<Hsp> {
    let genome = seq.genome();
    let fwd = codes(query);
    let n = fwd.len();
    let gsize: f64 = l.records.iter().map(|r| r.1 as f64).sum();
    let mut out: Vec<Hsp> = Vec::new();
    for strand in [b'+', b'-'] {
        let q = if strand == b'+' { fwd.clone() } else { revcomp(&fwd) };
        let mut sd = seeds(seed, genome, l.len, &q, o);
        sd.sort_by_key(|&(p, g)| (g as i64 - p as i64, p));
        // groups: seeds on nearby diagonals, one after another
        let mut groups: Vec<(usize, usize, i64, i64, usize)> = Vec::new(); // (q first, q last, d min, d max, seeds)
        for &(p, g) in &sd {
            let d = g as i64 - p as i64;
            match groups.last_mut() {
                Some(x) if d - x.3 <= o.band as i64 && p + 2 * K + o.flank >= x.0 && p <= x.1 + 2 * o.flank => {
                    x.0 = x.0.min(p);
                    x.1 = x.1.max(p);
                    x.3 = d;
                    x.4 += 1;
                }
                _ => groups.push((p, p, d, d, 1)),
            }
        }
        groups.sort_by_key(|x| std::cmp::Reverse(x.4));
        groups.truncate(4 * o.max_out);
        for (qf, ql, dmin, dmax, _) in groups {
            let qa = qf.saturating_sub(o.flank);
            let qb = (ql + 2 * K + o.flank).min(n);
            let width = (dmax - dmin) as usize + 2 * o.band + 3;
            if (qb - qa + 1).saturating_mul(width) > o.max_cells {
                continue;
            }
            let Some((score, (qs, qe), (gs, ge), cols)) = align(genome, l.len, &q, qa, qb, dmin - o.band as i64, dmax + o.band as i64) else { continue };
            // the record of the hit (an alignment never crosses into the padding of the next record: it scores as A, the
            // record end is checked)
            let c = l.records.partition_point(|r| r.0 <= gs).saturating_sub(1);
            if ge > l.records[c].0 + l.records[c].1 {
                continue;
            }
            let bits = (LAMBDA * score as f64 - KAPPA.ln()) / std::f64::consts::LN_2;
            let evalue = KAPPA * n as f64 * gsize * (-LAMBDA * score as f64).exp();
            if evalue > o.max_evalue {
                continue;
            }
            let letter = |x: u8| if x < 4 { b"ACGT"[x as usize] as char } else if x == 4 { 'N' } else { '-' };
            let (mut ident, mut mismatch, mut gaps, mut gap_open) = (0, 0, 0, 0);
            // column kind: 0 aligned, 1 gap in the query, 2 gap in the genome
            let kind = |c: (u8, u8)| if c.0 == 5 { 1 } else if c.1 == 5 { 2 } else { 0 };
            let mut prev = 0;
            for &c in &cols {
                let t = kind(c);
                if t != 0 {
                    gaps += 1;
                    gap_open += (t != prev) as usize;
                } else if c.0 == c.1 {
                    ident += 1;
                } else {
                    mismatch += 1;
                }
                prev = t;
            }
            let (q_start, q_end) = if strand == b'+' { (qs, qe) } else { (n - qe, n - qs) };
            out.push(Hsp {
                chrom: c,
                strand,
                q_start,
                q_end,
                g_start: gs - l.records[c].0,
                g_end: ge - l.records[c].0,
                score,
                bits,
                evalue,
                len: cols.len(),
                ident,
                mismatch,
                gap_open,
                gaps,
                q_row: cols.iter().map(|c| letter(c.0)).collect(),
                g_row: cols.iter().map(|c| letter(c.1)).collect(),
            });
        }
    }
    // one hit per place: drop a hit that overlaps a better one on the genome and the query by more than half
    out.sort_by(|a, b| b.score.cmp(&a.score).then(a.chrom.cmp(&b.chrom)).then(a.g_start.cmp(&b.g_start)));
    let mut kept: Vec<Hsp> = Vec::new();
    for h in out {
        let over = |a: (u64, u64), b: (u64, u64)| a.1.min(b.1).saturating_sub(a.0.max(b.0));
        let dup = kept.iter().any(|k| {
            k.chrom == h.chrom
                && k.strand == h.strand
                && 2 * over((k.g_start, k.g_end), (h.g_start, h.g_end)) > h.g_end - h.g_start
                && 2 * over((k.q_start as u64, k.q_end as u64), (h.q_start as u64, h.q_end as u64)) > (h.q_end - h.q_start) as u64
        });
        if !dup {
            kept.push(h);
        }
        if kept.len() >= o.max_out {
            break;
        }
    }
    kept
}
