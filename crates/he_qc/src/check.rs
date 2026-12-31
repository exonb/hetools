//! The checks: pure functions of what a stage holds, judged by `Policy`.
use crate::ls;
use crate::types::{Finding, Level, Policy, Scope};

/// A design matrix: row-major `n` x `p`.
#[derive(Clone, Copy)]
pub struct Dm<'a> {
    pub x: &'a [f64],
    pub n: usize,
    pub p: usize,
}

/// The share of the tested columns' variation a term's columns take up beyond the rest of the model (columns neither tested nor of
/// the term): the largest over the tested columns t of 1 - rss(t | rest, term) / rss(t | rest). Near 1: the term and the tested
/// factor are confounded, and adjusting for the term removes the tested effect with it.
pub fn absorbed(d: Dm, tested: &[usize], term: &[usize]) -> f64 {
    let rest: Vec<usize> = (0..d.p).filter(|c| !tested.contains(c) && !term.contains(c)).collect();
    let with: Vec<usize> = rest.iter().chain(term).copied().collect();
    let (q0, q1) = (ls::basis(d.x, d.n, d.p, &rest), ls::basis(d.x, d.n, d.p, &with));
    tested
        .iter()
        .map(|&t| {
            let y: Vec<f64> = (0..d.n).map(|i| d.x[i * d.p + t]).collect();
            let r0 = ls::rss(&y, &q0);
            if r0 <= 1e-12 { 1.0 } else { 1.0 - ls::rss(&y, &q1) / r0 }
        })
        .fold(0.0, f64::max)
}

/// A sample measure `v` (one value per row of the design) against a test: the share of v's variation beyond the null model (the
/// columns not tested) that the tested columns explain, and the spread (max - min over the samples) of that tested part, in v's
/// units. A two-group test: the spread is the difference of the group means.
pub fn follows(v: &[f64], d: Dm, tested: &[usize]) -> (f64, f64) {
    let red: Vec<usize> = (0..d.p).filter(|c| !tested.contains(c)).collect();
    let all: Vec<usize> = (0..d.p).collect();
    let (q0, q1) = (ls::basis(d.x, d.n, d.p, &red), ls::basis(d.x, d.n, d.p, &all));
    let (f0, f1) = (ls::fitted(v, &q0), ls::fitted(v, &q1));
    let r0: f64 = v.iter().zip(&f0).map(|(a, b)| (a - b) * (a - b)).sum();
    let r1: f64 = v.iter().zip(&f1).map(|(a, b)| (a - b) * (a - b)).sum();
    let part: Vec<f64> = f1.iter().zip(&f0).map(|(a, b)| a - b).collect();
    let spread = part.iter().copied().fold(f64::NEG_INFINITY, f64::max) - part.iter().copied().fold(f64::INFINITY, f64::min);
    (if r0 <= 1e-12 { 0.0 } else { 1.0 - r1 / r0 }, spread)
}

/// A term of the null model judged by how much of the tested effect it takes up (`absorbed`).
pub fn confound(test: &str, term: &str, share: f64, pol: &Policy) -> Finding {
    let level = if share >= pol.absorb_fail {
        Level::Fail
    } else if share >= pol.absorb_warn {
        Level::Warn
    } else {
        Level::Pass
    };
    let note = match level {
        Level::Fail => format!("{term} and the tested factor are confounded: adjusting for {term} removes {:.0}% of the tested contrast with it; leave {term} out or do not read this test", share * 100.0),
        Level::Warn => format!("{term} overlaps the tested factor: adjusting for it removes {:.0}% of the tested contrast (less power, and part of a true effect may go with it)", share * 100.0),
        _ => String::new(),
    };
    Finding { stage: "design", scope: Scope::Term(test.into(), term.into()), check: "adjust_confound", value: share, limit: pol.absorb_warn, level, note }
}

/// A sample measure (`what`) judged by how closely it follows the tested factor (`follows`): a warning when the factor explains
/// at least `follow_r2` of it and its tested part spans at least `size` (in the measure's units).
pub fn follow(test: &str, check: &'static str, what: &str, r2: f64, spread: f64, size: f64, pol: &Policy) -> Finding {
    let warn = r2 >= pol.follow_r2 && spread >= size;
    let note = if warn {
        format!("the samples' {what} differs between the tested groups ({:.0}% of its variation, spread {:.2}): calls that depend on it may come from the samples, not the biology", r2 * 100.0, spread)
    } else {
        format!("the samples' {what} is not tied to the tested groups ({:.0}% of its variation, spread {:.2})", r2 * 100.0, spread)
    };
    Finding { stage: "design", scope: Scope::Test(test.into()), check, value: r2, limit: pol.follow_r2, level: if warn { Level::Warn } else { Level::Info }, note }
}

/// Which null a test's posteriors rest on: `rank` 0 relabelling, 1 sign flips, 2 an empirical null of its own p, 3 BH alone.
pub fn null_used(test: &str, rank: usize, why: &str) -> Finding {
    let level = match rank {
        0 | 1 => Level::Pass,
        2 => Level::Info,
        _ => Level::Warn,
    };
    Finding { stage: "test", scope: Scope::Test(test.into()), check: "null", value: rank as f64, limit: f64::NAN, level, note: why.into() }
}

/// The second layer (`fusion_cluster`) is on, but it cannot read the test (`why`): the test has no rows of it.
pub fn layer_not_run(test: &str, why: &str) -> Finding {
    Finding { stage: "test", scope: Scope::Test(test.into()), check: "cluster_layer", value: f64::NAN, limit: f64::NAN, level: Level::Warn, note: format!("no cluster table for this test: {why}; its other results are not affected") }
}

/// Whether a test's units are ranked and called by the clfdr (given their own behaviour under the permutations) or fall back to the
/// lfdr: `sets` permutations of the `least` it needs, `kept` = the part of the real difference the permuted groups keep (NaN: not
/// known, a model test), at most `most`; `even`: the permutations pass; `taken_out`: a permuted test is read with the real one taken
/// out (`he_fdr::cond`, a contrast's splits), so one that keeps more passes too.
pub fn conditional(test: &str, sets: usize, least: usize, kept: f64, most: f64, even: bool, taken_out: bool) -> Finding {
    let back = "ranked and called by the lfdr instead (clfdr = lfdr): a unit that is unstable under permuted labels is not told from a quiet one of the same p";
    let (level, note) = if sets < least {
        (Level::Warn, format!("{sets} permutations, the clfdr needs {least}: {back}"))
    } else if !even && taken_out {
        (Level::Pass, format!("clfdr from {sets} permutations; they keep {:.0}% of the real difference, read with it taken out", kept * 100.0))
    } else if !even && kept.is_finite() {
        (Level::Warn, format!("the permuted groups keep {:.0}% of the real difference (at most {:.0}% for the clfdr): {back}; more samples per group help (4 v 4 keeps none)", kept * 100.0, most * 100.0))
    } else if !even {
        (Level::Warn, format!("the permuted groups are not balanced: {back}"))
    } else {
        (Level::Pass, format!("clfdr from {sets} permutations"))
    };
    Finding { stage: "test", scope: Scope::Test(test.into()), check: "clfdr", value: kept, limit: most, level, note }
}

/// An empirical null fitted on a family's p (its width `sigma0`, null share `pi0`), or not fitted (`err`: the family falls back to
/// BH).
pub fn empirical(test: &str, family: &str, fit: Result<(f64, f64), &str>) -> Finding {
    let scope = Scope::Family(test.into(), family.into());
    match fit {
        Ok((s0, pi0)) => Finding { stage: "test", scope, check: "empirical_null", value: s0, limit: f64::NAN, level: Level::Pass, note: format!("sigma0 {s0:.3}, pi0 {pi0:.3}") },
        Err(e) => Finding { stage: "test", scope, check: "empirical_null", value: f64::NAN, limit: f64::NAN, level: Level::Warn, note: format!("not fitted ({e}): BH alone, no calibrated lfdr") },
    }
}

/// A measure the samples share (their median and range), recorded as it is (`Info`): a bias common to all samples cancels in the
/// tests, but it is there.
pub fn shared(check: &'static str, what: &str, v: &[f64]) -> Finding {
    let mut s: Vec<f64> = v.iter().copied().filter(|x| x.is_finite()).collect();
    s.sort_by(f64::total_cmp);
    let med = if s.is_empty() { f64::NAN } else { s[s.len() / 2] };
    let (lo, hi) = (s.first().copied().unwrap_or(f64::NAN), s.last().copied().unwrap_or(f64::NAN));
    Finding { stage: "sample", scope: Scope::Run, check, value: med, limit: f64::NAN, level: Level::Info, note: format!("{what} of the samples: median {med:+.2}, from {lo:+.2} to {hi:+.2}") }
}

/// A per-sample measure recorded as it is (`Info`).
pub fn sample_value(sample: &str, check: &'static str, value: f64, note: String) -> Finding {
    Finding { stage: "sample", scope: Scope::Sample(sample.into()), check, value, limit: f64::NAN, level: Level::Info, note }
}

/// Mouse genes whose change between groups is first a question of the background, with what to check (mouse gene names: a human
/// NNT is not one). C57BL/6J carries a deletion of Nnt exons 7-11 that C57BL/6N does not (GRCm39 is 6J: a 6N transcript runs into
/// exons the reference lacks, so the junctions and the expression of Nnt move).
pub const SUBSTRAIN_MARKERS: [(&str, &str); 1] = [("Nnt", "C57BL/6J lacks Nnt exons 7-11, C57BL/6N keeps them: check whether the compared samples mix 6J and 6N backgrounds")];

/// A test whose calls hold a substrain marker gene (`SUBSTRAIN_MARKERS`): one warning per marker, `value` its calls among `genes`
/// (the called rows' gene names, a name once per call; `A;B` lists and GTF quotes read). Nothing is checked beyond the calls the
/// test made.
pub fn substrain<'a>(test: &str, stage: &'static str, genes: impl IntoIterator<Item = &'a str>) -> Vec<Finding> {
    let mut n = [0usize; SUBSTRAIN_MARKERS.len()];
    for g in genes {
        for (k, (m, _)) in SUBSTRAIN_MARKERS.iter().enumerate() {
            if g.split([';', ',']).any(|x| x.trim().trim_matches('"') == *m) {
                n[k] += 1;
            }
        }
    }
    SUBSTRAIN_MARKERS
        .iter()
        .zip(n)
        .filter(|x| x.1 > 0)
        .map(|((m, why), k)| Finding { stage, scope: Scope::Test(test.into()), check: "substrain_marker", value: k as f64, limit: f64::NAN, level: Level::Warn, note: format!("{m} called ({k}): {why}") })
        .collect()
}
