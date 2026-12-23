//! The circadian clock of the samples against the tested groups. Samples taken at different times of day differ in the clock genes
//! and in everything the clock drives (expression and splicing), and a test cannot tell that from its own effect. The clock genes
//! peak in a known order, so a difference of sampling time has a pattern of its own: it is fitted as one shift of the clock (two
//! numbers) to all of them, and how much of their change that shift explains separates it from a change of single clock genes.
use crate::check::Dm;
use crate::ls;
use crate::types::{Finding, Level, Policy, Scope};

/// A clock gene: its symbols (upper case, current one first), half its log2 swing over a day and the hour of its peak.
pub struct ClockGene {
    pub sym: &'static [&'static str],
    pub half: f64,
    pub peak: f64,
}

const fn g(sym: &'static [&'static str], half: f64, peak: f64) -> ClockGene {
    ClockGene { sym, half, peak }
}

/// Cosines fitted on mouse heart over two days, every 4 h (GSE201207, 24 animals). Only the order of the peaks and the
/// relative swings matter: a clock that runs at another phase (human, night-active or not) shifts all genes alike and fits as well.
pub const GENES: [ClockGene; 16] = [
    g(&["BMAL1", "ARNTL"], 1.89, 0.7),
    g(&["NPAS2"], 0.95, 1.7),
    g(&["CLOCK"], 0.41, 2.3),
    g(&["CRY1"], 0.56, 18.5),
    g(&["RORC"], 0.40, 20.7),
    g(&["NFIL3"], 0.95, 21.5),
    g(&["NR1D1"], 1.60, 7.3),
    g(&["BHLHE41"], 0.56, 10.0),
    g(&["CIART", "GM129"], 1.33, 10.4),
    g(&["DBP"], 2.04, 10.5),
    g(&["NR1D2"], 0.98, 10.5),
    g(&["PER1"], 1.00, 11.3),
    g(&["PER3"], 1.06, 11.8),
    g(&["TEF"], 0.73, 12.3),
    g(&["HLF"], 0.88, 12.6),
    g(&["PER2"], 1.42, 13.5),
];

/// Fewer expressed clock genes than this do not tell a shift of the clock from a change of single genes.
pub const MIN_GENES: usize = 6;

/// The clock gene of a symbol (any case), as an index of `GENES`.
pub fn gene_of(sym: &str) -> Option<usize> {
    GENES.iter().position(|g| g.sym.iter().any(|s| s.eq_ignore_ascii_case(sym)))
}

/// What a test's groups differ by on the clock.
pub struct Shift {
    /// expressed clock genes used
    pub genes: usize,
    /// the largest shift between two samples' tested parts, in units of the reference swing (1: a clock against its daily mean; 2: opposite times)
    pub size: f64,
    /// share of the clock genes' tested change that one shift of the clock explains
    pub fit: f64,
    /// share of the samples' clock variation (beyond the null model) that the tested factor explains
    pub r2: f64,
}

impl Shift {
    /// The size as a difference of sampling time (hours, 0 to 12), for a clock that swings as the reference does.
    pub fn hours(&self) -> f64 {
        24.0 / std::f64::consts::PI * (self.size / 2.0).min(1.0).asin()
    }
}

/// `expr`: the expressed clock genes (index of `GENES`, log2 expression per row of the design `d`). None with fewer than `MIN_GENES`.
pub fn shift(expr: &[(usize, Vec<f64>)], d: Dm, tested: &[usize]) -> Option<Shift> {
    if expr.len() < MIN_GENES {
        return None;
    }
    let red: Vec<usize> = (0..d.p).filter(|c| !tested.contains(c)).collect();
    let all: Vec<usize> = (0..d.p).collect();
    let (q0, q1) = (ls::basis(d.x, d.n, d.p, &red), ls::basis(d.x, d.n, d.p, &all));
    let xy: Vec<[f64; 2]> = expr
        .iter()
        .map(|&(i, _)| {
            let (s, c) = (GENES[i].peak * std::f64::consts::TAU / 24.0).sin_cos();
            [GENES[i].half * c, GENES[i].half * s]
        })
        .collect();
    let (a, b, c) = xy.iter().fold((0.0, 0.0, 0.0), |(a, b, c), v| (a + v[0] * v[0], b + v[0] * v[1], c + v[1] * v[1]));
    let det = a * c - b * b;
    if det <= 1e-9 {
        return None;
    }
    // the clock position (least squares over the genes) of every sample in a gene x sample matrix
    let place = |m: &[Vec<f64>]| -> Vec<[f64; 2]> {
        (0..d.n)
            .map(|j| {
                let (u, v) = xy.iter().zip(m).fold((0.0, 0.0), |(u, v), (k, y)| (u + k[0] * y[j], v + k[1] * y[j]));
                [(c * u - b * v) / det, (a * v - b * u) / det]
            })
            .collect()
    };
    let sq = |v: &[[f64; 2]]| v.iter().map(|p| p[0] * p[0] + p[1] * p[1]).sum::<f64>();
    let (f0, f1): (Vec<Vec<f64>>, Vec<Vec<f64>>) = expr.iter().map(|(_, y)| (ls::fitted(y, &q0), ls::fitted(y, &q1))).unzip();
    let part: Vec<Vec<f64>> = f1.iter().zip(&f0).map(|(x, y)| x.iter().zip(y).map(|(p, q)| p - q).collect()).collect();
    let rest: Vec<Vec<f64>> = expr.iter().zip(&f0).map(|((_, x), y)| x.iter().zip(y).map(|(p, q)| p - q).collect()).collect();
    let (pos, tot) = (place(&part), sq(&place(&rest)));
    let change: f64 = part.iter().flatten().map(|x| x * x).sum();
    let left: f64 = xy.iter().zip(&part).map(|(k, y)| y.iter().zip(&pos).map(|(y, p)| (y - k[0] * p[0] - k[1] * p[1]).powi(2)).sum::<f64>()).sum();
    let size = pos.iter().enumerate().flat_map(|(i, p)| pos[..i].iter().map(move |q| (p[0] - q[0]).hypot(p[1] - q[1]))).fold(0.0, f64::max);
    Some(Shift { genes: expr.len(), size, fit: if change <= 1e-12 { 0.0 } else { 1.0 - left / change }, r2: if tot <= 1e-12 { 0.0 } else { sq(&pos) / tot } })
}

/// A test's clock shift judged: a warning when it is large (`clock_size`) and the clock genes move together as they do over a day
/// (`clock_fit`). Reported whatever the outcome.
pub fn follow(test: &str, s: &Shift, pol: &Policy) -> Finding {
    let (big, alike) = (s.size >= pol.clock_size, s.fit >= pol.clock_fit);
    let num = format!("shift {:.2}, {:.0}% of the change of {} clock genes; the groups explain {:.0}% of the samples' clock variation", s.size, s.fit * 100.0, s.genes, s.r2 * 100.0);
    let (level, note) = match (big, alike) {
        (true, true) => (Level::Warn, format!("the clock genes differ between the tested groups as if sampled about {:.0} h apart ({num}): check the sampling times; clock-driven genes and splicing (Dbp, Per, Nr1d1, the exons of Tef) may come from the time of day, not from the tested effect (a condition can also shift the clock itself)", s.hours())),
        (true, false) => (Level::Info, format!("clock genes differ between the tested groups, but not together as over a day ({num})")),
        _ => (Level::Pass, format!("the clock genes agree between the tested groups ({num})")),
    };
    Finding { stage: "sample", scope: Scope::Test(test.into()), check: "clock_follows", value: s.size, limit: pol.clock_size, level, note }
}

/// The clock was not checked, and why.
pub fn unchecked(scope: Scope, why: &str) -> Finding {
    Finding { stage: "sample", scope, check: "clock_follows", value: f64::NAN, limit: f64::NAN, level: Level::Info, note: format!("clock genes not checked: {why}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 3 v 3 samples whose clock genes follow the reference at the given hours; `noise` is added to single genes of the first group.
    fn two_groups(h1: f64, h2: f64, noise: f64) -> Shift {
        let x: Vec<f64> = (0..6).flat_map(|i| [1.0, (i < 3) as u8 as f64]).collect();
        let expr: Vec<(usize, Vec<f64>)> = GENES
            .iter()
            .enumerate()
            .map(|(k, g)| {
                let y = |i: usize| {
                    let h = if i < 3 { h1 } else { h2 } + (i % 3) as f64 * 0.5;
                    5.0 + g.half * ((h - g.peak) * std::f64::consts::TAU / 24.0).cos() + if i < 3 && k % 2 == 0 { noise } else { 0.0 }
                };
                (k, (0..6).map(y).collect())
            })
            .collect();
        shift(&expr, Dm { x: &x, n: 6, p: 2 }, &[1]).unwrap()
    }

    #[test]
    fn a_shift_of_the_clock_is_told_from_the_same_time_and_from_single_genes() {
        let pol = Policy::default();
        let s = two_groups(10.0, 4.0, 0.0);
        assert!((s.hours() - 6.0).abs() < 0.2 && s.fit > 0.99 && s.r2 > 0.9);
        assert!(follow("t", &s, &pol).level == Level::Warn);
        assert!(follow("t", &two_groups(4.0, 4.0, 0.0), &pol).level == Level::Pass);
        assert!(follow("t", &two_groups(4.0, 4.0, 1.5), &pol).level < Level::Warn);
        assert!(gene_of("Arntl") == gene_of("BMAL1") && gene_of("Actb").is_none());
    }
}
