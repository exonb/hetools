//! FDR reference curve of the native test by label permutation (off by default: `fdr_perm: N`).
//!
//! The two-group labels of a contrast are permuted among its samples; every permuted contrast goes through the same native test (the read counts are
//! reused, nothing is rescanned). Calls of the permuted contrasts estimate the false calls: for a nominal `fdr_bh` cut-off alpha, the p value that
//! the real calls reach (`p_cut`) is applied to every permuted contrast, and `fdr_est = mean permuted calls / real calls`. The curve maps the
//! nominal cut-off to an estimate of the false discovery proportion of THIS data set, so a user who accepts, say, 20% reads off a cut-off and
//! takes a more conservative one.
//!
//! Permutations are chosen to balance the groups: the overlap with the real groups is as close as possible to what random labels give
//! (n1 / 2 samples of each real group when both groups have n1 = n2 even samples: C(n1, n1/2)^2 / 2 splits, 18 for 4 v 4). Where an exact
//! balance is impossible (3 v 3, unequal groups) the closest splits are used and the curve is flagged `balanced = false`: they still carry part of the
//! real group difference, so the permuted calls are too many and the estimate (and the lfdr) is conservative there.
//!
//! The permutations do not depend on dPSI. Every method gets two curves from the same tests, differing only in the |dPSI| filter of the counted calls
//! (`Rule`): `<method>` = the method's own call rule (arbiter, seg, reef: the depth-adapted `dpsi_min` of each unit; views: the fixed limit of
//! their published rule), `<method>_fixdpsi` = |dPSI| >= `fusion_min_dpsi` for every method.
use crate::Params;
use anyhow::Result;
use crate::out::{Col, Sink, Table};

/// nominal fdr_bh cut-offs of the curve
pub const ALPHAS: [f64; 19] = [0.001, 0.005, 0.01, 0.02, 0.03, 0.05, 0.075, 0.1, 0.15, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9, 0.95, 0.99];
/// accepted false discovery proportions the recommendation is given for
pub const BUDGETS: [f64; 4] = [0.05, 0.1, 0.2, 0.3];
/// rank cut-offs of the top-N curve (the N smallest raw p of the real contrast)
pub const TOPN: [usize; 15] = [25, 50, 100, 200, 300, 500, 750, 1000, 1500, 2000, 3000, 5000, 7500, 10000, 20000];
/// bin width of the p histograms (`_nullhist`) in -log10(p); bins 0..=NLP_BINS (the last one holds p <= 1e-20)
pub const NLP_BIN: f64 = 0.01;
pub const NLP_BINS: u32 = 2000;

#[derive(Clone, Debug, Default)]
pub struct CurveRow {
    pub alpha: f64,
    /// largest raw p among the real calls at this alpha (the permuted calls are counted at p <= p_cut)
    pub p_cut: f64,
    pub real_calls: usize,
    pub null_mean: f64,
    pub null_sd: f64,
    pub fdr_est: f64,
    /// (mean + sd) / real calls: a more careful estimate
    pub fdr_hi: f64,
    /// the real calls merged into non-overlapping regions (`regions_of`); None without a locator
    pub regions: Option<usize>,
}

/// The calls merged into non-overlapping regions: units whose stretches overlap (same chromosome and strand) are one region, a unit's own
/// stretches are one region, a unit without a place is a region of its own. None without a locator.
pub fn regions_of<'a>(units: impl IntoIterator<Item = &'a Unit>) -> Option<usize> {
    if !crate::locate::on() {
        return None;
    }
    let mut parent: Vec<usize> = Vec::new();
    let mut iv: Vec<((u32, u8), i64, i64, usize)> = Vec::new();
    for u in units {
        let k = parent.len();
        parent.push(k);
        if let Some(r) = crate::locate::region(u.place) {
            iv.extend(r.regs.iter().map(|&(a, b)| ((r.chrom, r.strand), a.min(b), a.max(b), k)));
        }
    }
    fn root(p: &mut [usize], mut i: usize) -> usize {
        while p[i] != i {
            p[i] = p[p[i]];
            i = p[i];
        }
        i
    }
    iv.sort_unstable();
    let mut cur: Option<((u32, u8), i64, usize)> = None;
    for &(cs, a, b, k) in &iv {
        match cur {
            Some((c, end, r)) if c == cs && a < end => {
                let (x, y) = (root(&mut parent, k), root(&mut parent, r));
                parent[x] = y;
                cur = Some((c, end.max(b), r));
            }
            _ => cur = Some((cs, b, k)),
        }
    }
    Some((0..parent.len()).filter(|&i| root(&mut parent, i) == i).count())
}

#[derive(Clone, Debug, Default)]
pub struct Curve {
    pub rows: Vec<CurveRow>,
    /// permutations used / available at the chosen balance
    pub n_perm: usize,
    pub n_available: usize,
    /// the groups of the permutations are exactly balanced (equal share of each real group)
    pub balanced: bool,
    /// the permuted groups keep at most `MAX_KEPT` of the real group difference: a unit's behaviour under them is its own (`crate::cond`)
    pub even: bool,
    /// permutations: sample positions (contrast columns, experiment samples first) of the permuted experiment group
    pub splits: Vec<Vec<usize>>,
    /// per permutation the correlation of its contrast with the real one (`kept_corr`): the clfdr reads a permuted test with the real one
    /// taken out (`crate::cond`); empty: not a contrast's splits
    pub kappa: Vec<f64>,
    /// per permutation and nominal cut-off (ALPHAS): the calls of the permuted contrast at its own rule, q < alpha and the |dPSI| rule of the curve
    pub perm_q: Vec<Vec<usize>>,
    /// per permutation and nominal cut-off: the calls at p <= the p_cut of the real calls (the counts the curve averages)
    pub perm_p: Vec<Vec<usize>>,
    /// the raw-p curve from the same permutations (`rows_by_p`; empty for a view without raw p): alpha = p_cut = a raw p cut-off
    pub rows_p: Vec<CurveRow>,
    /// the top-N curve (`rows_by_rank`; empty without raw p): alpha = N, p_cut = the N-th smallest real p
    pub rows_n: Vec<CurveRow>,
    /// p histograms of the units of the rule (`p_hist`): (permutation, 0 = the real labels, bin of -log10 p, count), non-empty bins only. Any cut-off
    /// (p, BH q, top N, per-study optimisation) can be computed again from them without permuting
    pub hist: Vec<(u32, u32, u32)>,
    /// the best units with their place (`keep_units`, own rule only): real contrast first, then every permutation
    pub units: Option<std::sync::Arc<Vec<Vec<Unit>>>>,
    /// the curve of each unit type (`rows_by_kind`; empty when no unit has a type)
    pub by_kind: Vec<(u16, Vec<CurveRow>)>,
    /// the local fdr of the units' scores (`posterior::Lfdr`; None without units or permutations)
    pub lfdr: Option<std::sync::Arc<crate::Lfdr>>,
}

/// SplitMix64: a small seeded generator (the curve has to be reproducible).
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

fn bits(m: u64, n: usize) -> Vec<usize> {
    (0..n).filter(|&i| m >> i & 1 == 1).collect()
}

/// Gosper's hack: the next integer with the same number of set bits
fn next_comb(x: u64) -> u64 {
    let c = x & x.wrapping_neg();
    let r = x + c;
    (((r ^ x) >> 2) / c) | r
}

/// Splits of the `n1 + n2` samples into groups of n1 and n2 (the experiment group is returned) whose overlap with the real experiment group (positions 0..n1)
/// is closest to the share random labels give; `b` of them at most. Returns (splits, available at that balance, exactly balanced).
pub fn choose_splits(n1: usize, n2: usize, b: usize, seed: u64) -> (Vec<Vec<usize>>, usize, bool) {
    let n = n1 + n2;
    let real: u64 = (1u64 << n1) - 1;
    let expect = (n1 * n1) as f64 / n as f64;
    let mut best = f64::INFINITY;
    let mut pool: Vec<u64> = Vec::new();
    if n <= 24 && n1 > 0 && n2 > 0 {
        let mut m: u64 = (1u64 << n1) - 1;
        let limit = 1u64 << n;
        while m < limit {
            let k = (m & real).count_ones() as usize;
            // not the real split, nor (equal groups) its mirror image, nor the mirror of an earlier split
            let mirror_dup = n1 == n2 && m & 1 == 0;
            if k != n1 && !(n1 == n2 && k == 0) && !mirror_dup {
                let dev = (k as f64 - expect).abs();
                if dev < best - 1e-9 {
                    best = dev;
                    pool.clear();
                }
                if (dev - best).abs() < 1e-9 {
                    pool.push(m);
                }
            }
            m = next_comb(m);
        }
    } else if n1 > 0 && n2 > 0 {
        // too many splits to list: random splits with the closest overlap
        // the other n1 - k come from the control group: at least n1 - n2 of the real experiment group stay (a much larger experiment group
        // emptied the control list before); cases that did not hit the limit keep the same k, so their splits do not change
        let k = (expect.round() as usize).min(n1).min(n2).max(if n1 == n2 { 1 } else { 0 }).max(n1.saturating_sub(n2));
        best = (k as f64 - expect).abs();
        let mut rng = Rng(seed ^ 0xA5A5);
        let mut seen = std::collections::HashSet::new();
        for _ in 0..(b.max(1) * 50) {
            let mut a: Vec<usize> = (0..n1).collect();
            let mut c: Vec<usize> = (n1..n).collect();
            let mut m = 0u64;
            for _ in 0..k {
                let i = rng.below(a.len());
                m |= 1 << a.swap_remove(i);
            }
            for _ in 0..(n1 - k) {
                let i = rng.below(c.len());
                m |= 1 << c.swap_remove(i);
            }
            if seen.insert(m) {
                pool.push(m);
            }
            if pool.len() >= b {
                break;
            }
        }
    }
    let available = pool.len();
    let mut rng = Rng(seed);
    // partial Fisher-Yates: b of the pool
    let take = b.min(pool.len());
    for i in 0..take {
        let j = i + rng.below(pool.len() - i);
        pool.swap(i, j);
    }
    pool.truncate(take);
    (pool.iter().map(|&m| bits(m, n)).collect(), available, best < 1e-9)
}

/// Permutations of a model test: `strata[i]` = the stratum of sample position i (the values of the formula's
/// variables that the test does not test, e.g. sex for a diet test); each permutation shuffles the positions within every stratum, so
/// the covariates stay with their samples and only the tested variable loses its link to the data. Returns at most `b` distinct
/// permutations (new position i takes the data of sample perm[i]), none the identity; `balanced` is false when a stratum is a single
/// sample or all strata are one (an interaction test: everything is permuted).
pub fn strata_perms(strata: &[u64], b: usize, seed: u64) -> (Vec<Vec<usize>>, bool) {
    let n = strata.len();
    let mut groups: std::collections::BTreeMap<u64, Vec<usize>> = std::collections::BTreeMap::new();
    for (i, &k) in strata.iter().enumerate() {
        groups.entry(k).or_default().push(i);
    }
    let movable = groups.values().any(|g| g.len() > 1);
    let balanced = movable && groups.len() > 1 && groups.values().all(|g| g.len() > 1);
    let mut rng = Rng(seed ^ 0x5EED);
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    if !movable {
        return (out, false);
    }
    for _ in 0..(b.max(1) * 50) {
        let mut perm: Vec<usize> = (0..n).collect();
        for g in groups.values() {
            let mut v = g.clone();
            for i in (1..v.len()).rev() {
                let j = rng.below(i + 1);
                v.swap(i, j);
            }
            for (k, &pos) in g.iter().enumerate() {
                perm[pos] = v[k];
            }
        }
        if perm.iter().enumerate().all(|(i, &x)| i == x) || !seen.insert(perm.clone()) {
            continue;
        }
        out.push(perm);
        if out.len() >= b {
            break;
        }
    }
    (out, balanced)
}

/// One tested unit of a view: raw p (NaN when the view has none), the view's own adjusted value (q), the effect size and the |dPSI| limit of the
/// unit's own call (`lim`: the depth-adapted `dpsi_min` of the arbiter, seg and reef rows; the fixed limit for a view without one).
/// A two-stage test (one test per region, the units chosen inside it) sets `cut` and `q_in` (`Unit::stage`): the curve carries the cut-off
/// of the real calls on `cut` (the region's p) over to the permutations and counts there the units with `cut` <= that cut-off whose own
/// inside value `q_in` is below the nominal level, as the real call needs both. A plain test leaves `cut` = p and `q_in` = 0.
#[derive(Clone, Copy, Debug)]
pub struct Unit {
    pub p: f64,
    pub q: f64,
    pub dpsi: f64,
    pub lim: f64,
    /// the value the p cut-off of the curve is carried over on (`p` for a plain test, the region's p for a two-stage one)
    pub cut: f64,
    /// the inside stage of a two-stage test: the unit counts at nominal level alpha only when `q_in` < alpha (0 for a plain test)
    pub q_in: f64,
    /// place of the unit (`crate::locate`; `locate::NONE` without a locator or when it is not placed)
    pub place: u32,
    /// type of the unit (`crate::kinds`; 0 = none): the false calls are also counted per type (`Curve::by_kind`, `<label>_by_type.csv`)
    pub kind: u16,
    /// the effects the call rule reads (`labels::Call`): dPSI as a share of the larger group PSI, and the plain dPSI (`new`: both `dpsi`)
    pub pct: f64,
    pub raw: f64,
    /// the unit across the real and the permuted sets (`locate::NONE`: its index), and its stability there (`crate::cond::stratify`)
    pub id: u32,
    pub pos: crate::cond::Pos,
}

impl Unit {
    /// `lim` falls back to `fixed` where the unit has none
    pub fn new(p: f64, q: f64, dpsi: f64, lim: f64, fixed: f64) -> Self {
        Unit { p, q, dpsi, lim: if lim.is_finite() { lim } else { fixed }, cut: p, q_in: 0.0, place: crate::locate::NONE, kind: 0, pct: dpsi, raw: dpsi, id: crate::locate::NONE, pos: crate::cond::POS_NONE }
    }
    /// the effects of the call rule: `pct` (the relative change: of the ratio of the two forms, OR - 1) and `raw` (the plain dPSI)
    pub fn effects(mut self, pct: f64, raw: f64) -> Self {
        self.pct = pct;
        self.raw = raw;
        self
    }
    /// a unit of a two-stage test: `cut` = its region's p, `q_in` = its adjusted value inside the region
    pub fn stage(mut self, cut: f64, q_in: f64) -> Self {
        self.cut = cut;
        self.q_in = q_in;
        self
    }
    pub fn at(mut self, place: u32) -> Self {
        self.place = place;
        self
    }
    pub fn id(mut self, id: u32) -> Self {
        self.id = id;
        self
    }
    /// the tier of the family it is read in (`cond::Pos::tier`)
    pub fn tier(mut self, tier: u8) -> Self {
        self.pos.tier = tier;
        self
    }
    /// the type of the unit (`crate::kinds::id`)
    pub fn kind(mut self, kind: u16) -> Self {
        self.kind = kind;
        self
    }
    /// ranking value: raw p, the view's q where it has none
    pub fn rank_value(&self) -> f64 {
        if self.p.is_finite() { self.p } else { self.q }
    }
}

/// The `locate::keep()` best units of the rule (by `Unit::rank_value`) of the real contrast (first) and of every permuted one; None without a
/// locator.
pub fn keep_units(real: &[Unit], null: &[Vec<Unit>], rule: Rule) -> Option<std::sync::Arc<Vec<Vec<Unit>>>> {
    let k = crate::locate::keep();
    if k == 0 {
        return None;
    }
    let best = |v: &[Unit]| -> Vec<Unit> {
        let mut u: Vec<Unit> = v.iter().filter(|u| rule.keep(u) && u.rank_value().is_finite()).copied().collect();
        u.sort_by(|a, b| a.rank_value().total_cmp(&b.rank_value()));
        u.truncate(k);
        u
    };
    let all: Vec<&[Unit]> = std::iter::once(real).chain(null.iter().map(|v| v.as_slice())).collect();
    Some(std::sync::Arc::new(he_par::map(&all, |v| best(v))))
}

/// The |dPSI| rule of a curve: `Own` = each unit's own limit (`Unit::lim`, the rule of the method's `sig`); `Fixed(d)` = |dPSI| >= d for every
/// method (the common 0.1 of the published rules); `All` = every tested unit: the lfdr and the clfdr (`Lfdr`). The permutations and the tests are the same; only the filter of the stored units differs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Rule {
    Own,
    Fixed(f64),
    All,
}

impl Rule {
    pub fn keep(&self, u: &Unit) -> bool {
        let least = match self {
            Rule::Own => u.lim,
            Rule::Fixed(d) => *d,
            Rule::All => return true,
        };
        u.dpsi.abs() >= least
    }
    /// file name of the curve: `<method>.csv` for the own rule, `<method>_fixdpsi.csv` for the fixed one
    pub fn label(&self, method: &str) -> String {
        match self {
            Rule::Own | Rule::All => method.to_string(),
            Rule::Fixed(_) => format!("{method}_fixdpsi"),
        }
    }
}

/// Both rules of every curve: the own rule first, then the fixed limit.
pub fn rules(min_dpsi: f64) -> [Rule; 2] {
    [Rule::Own, Rule::Fixed(min_dpsi)]
}

/// The units of the rule of one permuted contrast, sorted once for every cut-off: q (the finite ones, ascending) and (cut, q_in) by cut
/// (the finite cuts); `staged`: some unit has an inside stage (`q_in` > 0), so a cut-off on `cut` also reads `q_in`.
struct NullIx {
    q: Vec<f64>,
    cut: Vec<f64>,
    q_in: Vec<f64>,
    staged: bool,
}

impl NullIx {
    fn of(v: &[Unit], rule: Rule) -> NullIx {
        let mut q: Vec<f64> = v.iter().filter(|u| rule.keep(u) && u.q.is_finite()).map(|u| u.q).collect();
        q.sort_unstable_by(f64::total_cmp);
        let mut c: Vec<(f64, f64)> = v.iter().filter(|u| rule.keep(u) && u.cut.is_finite()).map(|u| (u.cut, u.q_in)).collect();
        c.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        let staged = c.iter().any(|x| x.1 != 0.0);
        let (cut, q_in) = c.into_iter().unzip();
        NullIx { q, cut, q_in, staged }
    }
    /// units with q < alpha
    fn q_calls(&self, alpha: f64) -> usize {
        self.q.partition_point(|&x| x < alpha)
    }
    /// units counted at nominal `alpha` against the p cut-off `pc` (the curve's transfer of the real calls): cut <= pc and q_in < alpha
    fn p_calls(&self, pc: f64, alpha: f64) -> usize {
        let n = self.cut.partition_point(|&x| x <= pc);
        if self.staged { self.q_in[..n].iter().filter(|&&x| x < alpha).count() } else { n }
    }
}

fn null_ix(null: &[Vec<Unit>], rule: Rule) -> Vec<NullIx> {
    he_par::map(null, |v| NullIx::of(v, rule))
}

/// Curve rows from the real units and the units of every permuted contrast. At a nominal cut-off alpha the real calls are the units with q < alpha that
/// pass the |dPSI| rule; where the view has raw p values, the permuted calls are those with p <= the largest p of the real calls (so the cut-off is the same
/// evidence in both), otherwise those with q < alpha.
pub fn rows_from_units(real: &[Unit], null: &[Vec<Unit>], rule: Rule) -> Vec<CurveRow> {
    rows_ix(real, &null_ix(null, rule), rule)
}

/// `rows_from_units` on the sorted permuted units: the real calls of every alpha are a prefix of the real units in q order, their cut-off
/// the running maximum of `cut` there.
fn rows_ix(real: &[Unit], nix: &[NullIx], rule: Rule) -> Vec<CurveRow> {
    let has_p = real.iter().any(|u| u.cut.is_finite());
    let mut by_q: Vec<&Unit> = real.iter().filter(|u| rule.keep(u) && u.q.is_finite()).collect();
    by_q.sort_unstable_by(|a, b| a.q.total_cmp(&b.q));
    let run: Vec<f64> = by_q
        .iter()
        .scan(0.0f64, |m, u| {
            if u.cut.is_finite() {
                *m = m.max(u.cut);
            }
            Some(*m)
        })
        .collect();
    he_par::map(&ALPHAS, |&alpha| {
        let r = by_q.partition_point(|u| u.q < alpha);
        let pc = if r > 0 { run[r - 1] } else { 0.0 };
        let counts: Vec<f64> = nix.iter().map(|n| (if has_p { n.p_calls(pc, alpha) } else { n.q_calls(alpha) }) as f64).collect();
        let b = counts.len() as f64;
        let mean = if b > 0.0 { counts.iter().sum::<f64>() / b } else { f64::NAN };
        let sd = if b > 1.0 { (counts.iter().map(|c| (c - mean).powi(2)).sum::<f64>() / (b - 1.0)).sqrt() } else { f64::NAN };
        let (est, hi) = if r > 0 && mean.is_finite() { ((mean / r as f64).min(1.0), ((mean + if sd.is_finite() { sd } else { 0.0 }) / r as f64).min(1.0)) } else { (f64::NAN, f64::NAN) };
        CurveRow { alpha, p_cut: if has_p { pc } else { alpha }, real_calls: r, null_mean: mean, null_sd: sd, fdr_est: est, fdr_hi: hi, regions: regions_of(by_q[..r].iter().copied()) }
    })
}

/// The curve of each unit type (`Unit::kind` > 0): `rows_from_units` on the real and permuted units of that type, so a type's calls at a nominal
/// cut-off (the units' own q) are set against the permuted calls of the same type (at the type's own p_cut). Empty when no unit has a type.
pub fn rows_by_kind(real: &[Unit], null: &[Vec<Unit>], rule: Rule) -> Vec<(u16, Vec<CurveRow>)> {
    let mut kinds: Vec<u16> = real.iter().chain(null.iter().flatten()).map(|u| u.kind).filter(|&k| k > 0).collect();
    kinds.sort_unstable();
    kinds.dedup();
    he_par::map(&kinds, |&k| {
        let r: Vec<Unit> = real.iter().filter(|u| u.kind == k).copied().collect();
        let nix: Vec<NullIx> = he_par::map(null, |v| {
            let n: Vec<Unit> = v.iter().filter(|u| u.kind == k).copied().collect();
            NullIx::of(&n, rule)
        });
        (k, rows_ix(&r, &nix, rule))
    })
}

/// The raw-p curve: at a cut-off t (the ALPHAS grid read as raw p) the real calls are the units with p <= t that pass the |dPSI| rule, the permuted
/// calls those of every permuted contrast with p <= t; for users who cut on p because the method's own adjusted value calls nothing. Empty when the
/// view has no raw p.
pub fn rows_by_p(real: &[Unit], null: &[Vec<Unit>], rule: Rule) -> Vec<CurveRow> {
    if !real.iter().any(|u| u.p.is_finite()) {
        return Vec::new();
    }
    let sorted = |v: &[Unit]| {
        let mut ps: Vec<f64> = v.iter().filter(|u| rule.keep(u) && u.p.is_finite()).map(|u| u.p).collect();
        ps.sort_by(f64::total_cmp);
        ps
    };
    let rp = sorted(real);
    let np: Vec<Vec<f64>> = he_par::map(null, |v| sorted(v));
    ALPHAS
        .iter()
        .map(|&t| {
            let r = rp.partition_point(|&x| x <= t);
            let counts: Vec<f64> = np.iter().map(|v| v.partition_point(|&x| x <= t) as f64).collect();
            let b = counts.len() as f64;
            let mean = if b > 0.0 { counts.iter().sum::<f64>() / b } else { f64::NAN };
            let sd = if b > 1.0 { (counts.iter().map(|c| (c - mean).powi(2)).sum::<f64>() / (b - 1.0)).sqrt() } else { f64::NAN };
            let (est, hi) = if r > 0 && mean.is_finite() { ((mean / r as f64).min(1.0), ((mean + if sd.is_finite() { sd } else { 0.0 }) / r as f64).min(1.0)) } else { (f64::NAN, f64::NAN) };
            CurveRow { alpha: t, p_cut: t, real_calls: r, null_mean: mean, null_sd: sd, fdr_est: est, fdr_hi: hi, regions: None }
        })
        .collect()
}

/// The top-N curve: at N (TOPN, at most the number of real units) the real calls are the units with p <= p_N, the N-th smallest real p (ties can
/// add a few), the permuted calls those of every permuted contrast with p <= p_N. Empty when the view has no raw p.
pub fn rows_by_rank(real: &[Unit], null: &[Vec<Unit>], rule: Rule) -> Vec<CurveRow> {
    if !real.iter().any(|u| u.p.is_finite()) {
        return Vec::new();
    }
    let sorted = |v: &[Unit]| {
        let mut ps: Vec<f64> = v.iter().filter(|u| rule.keep(u) && u.p.is_finite()).map(|u| u.p).collect();
        ps.sort_by(f64::total_cmp);
        ps
    };
    let rp = sorted(real);
    let np: Vec<Vec<f64>> = he_par::map(null, |v| sorted(v));
    TOPN.iter()
        .filter(|&&n| n <= rp.len())
        .map(|&n| {
            let t = rp[n - 1];
            let r = rp.partition_point(|&x| x <= t);
            let counts: Vec<f64> = np.iter().map(|v| v.partition_point(|&x| x <= t) as f64).collect();
            let b = counts.len() as f64;
            let mean = if b > 0.0 { counts.iter().sum::<f64>() / b } else { f64::NAN };
            let sd = if b > 1.0 { (counts.iter().map(|c| (c - mean).powi(2)).sum::<f64>() / (b - 1.0)).sqrt() } else { f64::NAN };
            let (est, hi) = if r > 0 && mean.is_finite() { ((mean / r as f64).min(1.0), ((mean + if sd.is_finite() { sd } else { 0.0 }) / r as f64).min(1.0)) } else { (f64::NAN, f64::NAN) };
            CurveRow { alpha: n as f64, p_cut: t, real_calls: r, null_mean: mean, null_sd: sd, fdr_est: est, fdr_hi: hi, regions: None }
        })
        .collect()
}

/// bin of a p value in the histograms: floor(-log10 p / NLP_BIN), 0 for p >= 1, NLP_BINS for p <= 1e-20 (and p = 0)
pub fn nlp_bin(p: f64) -> u32 {
    if p >= 1.0 {
        return 0;
    }
    if p <= 0.0 {
        return NLP_BINS;
    }
    ((-p.log10() / NLP_BIN).floor() as i64).clamp(0, NLP_BINS as i64) as u32
}

/// p histograms of the real (permutation 0) and every permuted contrast (1..): the units of the rule with a raw p; non-empty bins only.
pub fn p_hist(real: &[Unit], null: &[Vec<Unit>], rule: Rule) -> Vec<(u32, u32, u32)> {
    if !real.iter().any(|u| u.p.is_finite()) {
        return Vec::new();
    }
    let sets: Vec<&[Unit]> = std::iter::once(real).chain(null.iter().map(|v| v.as_slice())).collect();
    let hist = he_par::map(&sets, |v| {
        let mut h = vec![0u32; NLP_BINS as usize + 1];
        v.iter().filter(|u| rule.keep(u) && u.p.is_finite()).for_each(|u| h[nlp_bin(u.p) as usize] += 1);
        h
    });
    hist.iter().enumerate().flat_map(|(k, h)| h.iter().enumerate().filter(|(_, &c)| c > 0).map(move |(b, &c)| (k as u32, b as u32, c))).collect()
}

/// Calls of every permuted contrast at each nominal cut-off: (own rule q < alpha, p <= p_cut of the real calls); both with the |dPSI| rule.
pub fn perm_calls(rows: &[CurveRow], null: &[Vec<Unit>], rule: Rule) -> (Vec<Vec<usize>>, Vec<Vec<usize>>) {
    perm_calls_ix(rows, &null_ix(null, rule))
}

fn perm_calls_ix(rows: &[CurveRow], nix: &[NullIx]) -> (Vec<Vec<usize>>, Vec<Vec<usize>>) {
    he_par::map(nix, |n| (rows.iter().map(|r| n.q_calls(r.alpha)).collect(), rows.iter().map(|r| n.p_calls(r.p_cut, r.alpha)).collect())).into_iter().unzip()
}

/// The most of the real group difference a permutation may keep for the clfdr: 5 v 5 keeps a fifth (4 v 5 a tenth), 3 v 3 a third.
pub const MAX_KEPT: f64 = 0.2;

/// The largest part of the real group difference the `splits` (of `n1` + `n2` samples) keep: the real share of the one permuted group
/// less that of the other.
pub fn kept(splits: &[Vec<usize>], n1: usize, n2: usize) -> f64 {
    splits.iter().map(|s| s.iter().filter(|&&i| i < n1).count() as f64).map(|k| (k / n1 as f64 - (n1 as f64 - k) / n2 as f64).abs()).fold(0.0, f64::max)
}

/// Per split the correlation of its contrast with the real one (signed): `n1` experiment samples first, `n2` control, the split the
/// positions of its experiment group. With the same variance in every sample it is also the share of the real difference the split
/// keeps (`kept`, signed): 0 for 4 v 4, +-1/3 for 3 v 3.
pub fn kept_corr(splits: &[Vec<usize>], n1: usize, n2: usize) -> Vec<f64> {
    let (a1, a2) = (n1 as f64, n2 as f64);
    let norm = 1.0 / a1 + 1.0 / a2;
    splits
        .iter()
        .map(|s| {
            let a = s.iter().filter(|&&i| i < n1).count() as f64;
            // experiment samples kept in the experiment group, moved out; control samples moved in, kept out
            (a / (a1 * a1) - 2.0 * (a1 - a) / (a1 * a2) + (a2 - a1 + a) / (a2 * a2)) / norm
        })
        .collect()
}

/// The permutations of a contrast (sample positions of the permuted experiment group, experiment samples first) and how balanced they are.
pub fn splits_of(n1: usize, n2: usize, p: &Params) -> Curve {
    let (splits, available, balanced) = choose_splits(n1, n2, p.perm, p.seed);
    Curve { rows: Vec::new(), n_perm: splits.len(), n_available: available, balanced, even: kept(&splits, n1, n2) <= MAX_KEPT + 1e-9, kappa: kept_corr(&splits, n1, n2), splits, ..Default::default() }
}

/// The curve of one |dPSI| rule from the real and permuted units; `splits` gives the permutations.
pub fn curve_of(real: &[Unit], null: &[Vec<Unit>], splits: &Curve, rule: Rule) -> Curve {
    // the posterior is one per family, of every tested unit: it comes with the own-rule curve
    let post = rule == Rule::Own;
    let ((rows, perm_q, perm_p), (by_kind, (rows_p, rows_n, hist, units, lfdr))) = he_par::join(
        || {
            let nix = null_ix(null, rule);
            let rows = rows_ix(real, &nix, rule);
            let (q, p) = perm_calls_ix(&rows, &nix);
            (rows, q, p)
        },
        || {
            he_par::join(
                || rows_by_kind(real, null, rule),
                || {
                    let units = if rule == Rule::Own { keep_units(real, null, rule) } else { None };
                    (rows_by_p(real, null, rule), rows_by_rank(real, null, rule), p_hist(real, null, rule), units, post.then(|| crate::Lfdr::of(real, null, Rule::All)).flatten().map(std::sync::Arc::new))
                },
            )
        },
    );
    Curve { rows, n_perm: splits.n_perm, n_available: splits.n_available, balanced: splits.balanced, even: splits.even, splits: splits.splits.clone(), kappa: splits.kappa.clone(), perm_q, perm_p, rows_p, rows_n, hist, units, by_kind, lfdr }
}

/// The curves of both rules (`rules(min_dpsi)`: own, fixed).
pub fn curves_of(real: &[Unit], null: &[Vec<Unit>], splits: &Curve, min_dpsi: f64) -> [Curve; 2] {
    let (own, fixed) = he_par::join(|| curve_of(real, null, splits, Rule::Own), || curve_of(real, null, splits, Rule::Fixed(min_dpsi)));
    [own, fixed]
}

/// The curve of several families of one test taken together (a test whose units fall into kinds with a correction each): at every
/// nominal cut-off each family's real and permuted calls at its own cut-off (its own BH and `p_cut`) are summed per permutation; the
/// raw-p, top-N and histogram parts pool the units (one cut-off on p for every family). `fams` = the families' curves of `rule`,
/// `real` / `null` = their units (per family; per permutation, per family).
pub fn sum_curve(fams: &[&Curve], real: &[&[Unit]], null: &[Vec<Vec<Unit>>], splits: &Curve, rule: Rule) -> Curve {
    let np = splits.splits.len();
    // the families' knots are their own: the pooled curve is the marginal one
    let bare = |u: &Unit| Unit { pos: crate::cond::POS_NONE, ..*u };
    let real_all: Vec<Unit> = real.iter().flat_map(|v| v.iter().map(bare)).collect();
    let rows: Vec<CurveRow> = (0..ALPHAS.len())
        .map(|a| {
            let real_calls: usize = fams.iter().map(|f| f.rows[a].real_calls).sum();
            let per: Vec<f64> = (0..np).map(|j| fams.iter().map(|f| f.perm_p[j][a] as f64).sum()).collect();
            let mean = if np > 0 { per.iter().sum::<f64>() / np as f64 } else { f64::NAN };
            let sd = if np > 1 { (per.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / (np - 1) as f64).sqrt() } else { f64::NAN };
            let (est, hi) = if real_calls > 0 && mean.is_finite() { ((mean / real_calls as f64).min(1.0), ((mean + if sd.is_finite() { sd } else { 0.0 }) / real_calls as f64).min(1.0)) } else { (f64::NAN, f64::NAN) };
            let regions = regions_of(real_all.iter().filter(|u| rule.keep(u) && u.q.is_finite() && u.q < ALPHAS[a]));
            CurveRow { alpha: ALPHAS[a], p_cut: f64::NAN, real_calls, null_mean: mean, null_sd: sd, fdr_est: est, fdr_hi: hi, regions }
        })
        .collect();
    let sum = |pick: &dyn Fn(&Curve) -> &Vec<Vec<usize>>| -> Vec<Vec<usize>> { (0..np).map(|j| (0..ALPHAS.len()).map(|a| fams.iter().map(|f| pick(f)[j][a]).sum()).collect()).collect() };
    let null_all: Vec<Vec<Unit>> = null.iter().map(|n| n.iter().flatten().map(bare).collect()).collect();
    Curve {
        rows,
        n_perm: splits.n_perm,
        n_available: splits.n_available,
        balanced: splits.balanced,
        even: splits.even,
        splits: splits.splits.clone(),
        kappa: splits.kappa.clone(),
        perm_q: sum(&|f| &f.perm_q),
        perm_p: sum(&|f| &f.perm_p),
        rows_p: rows_by_p(&real_all, &null_all, rule),
        rows_n: rows_by_rank(&real_all, &null_all, rule),
        hist: p_hist(&real_all, &null_all, rule),
        units: if rule == Rule::Own { keep_units(&real_all, &null_all, rule) } else { None },
        by_kind: rows_by_kind(&real_all, &null_all, rule),
        lfdr: (rule == Rule::Own).then(|| crate::Lfdr::of(&real_all, &null_all, Rule::All)).flatten().map(std::sync::Arc::new),
    }
}

/// Curves of a view of the contrast (own rule, fixed rule): `units(g1, g2, null)` tests the groups of GLOBAL sample indices and returns the tested units
/// (`null` = a permuted contrast: a view may skip the units that no rule of the curve counts, as long as the p values of the others stay exact); `cols` =
/// the contrast samples (experiment first), `splits` = the permutations of `native_curve` (positions in `cols`).
pub fn view_curve(units: &(dyn Fn(&[usize], &[usize], bool) -> Result<Vec<Unit>> + Sync), cols: &[usize], n1: usize, splits: &Curve, min_dpsi: f64) -> Result<[Curve; 2]> {
    let real = units(&cols[..n1], &cols[n1..], false)?;
    // the permutations are independent: a few side by side (each view is parallel inside; all of them at once held a full reef graph per split
    // and ran a 16-sample data set out of 64 GB), as `native_curve`
    let side = crate::side();
    let mut null: Vec<Vec<Unit>> = Vec::with_capacity(splits.splits.len());
    for chunk in splits.splits.chunks(side) {
        let part = he_par::map(chunk, |s| {
            let g1: Vec<usize> = s.iter().map(|&j| cols[j]).collect();
            let g2: Vec<usize> = (0..cols.len()).filter(|j| !s.contains(j)).map(|j| cols[j]).collect();
            units(&g1, &g2, true)
        })
        .into_iter()
        .collect::<Result<Vec<_>>>()?;
        null.extend(part);
    }
    Ok(curves_of(&real, &null, splits, min_dpsi))
}

/// For every accepted false discovery proportion: the loosest nominal alpha of the curve whose estimate stays within it (`fdr_est`), and the same with the
/// more careful estimate (`fdr_hi`). `None` = no cut-off of the curve keeps within it.
pub fn recommend(c: &Curve) -> Vec<(f64, Option<&CurveRow>, Option<&CurveRow>)> {
    BUDGETS
        .iter()
        .map(|&b| {
            let pick = |f: &dyn Fn(&CurveRow) -> f64| c.rows.iter().filter(|r| r.real_calls > 0 && f(r).is_finite() && f(r) <= b).last();
            (b, pick(&|r| r.fdr_est), pick(&|r| r.fdr_hi))
        })
        .collect()
}

/// The curve of a method into `out` (the contrast's tables): the one of the rule of its call (`Rule::Own`, the first of
/// `rules(min_dpsi)`). One curve per method: the fixed-limit curve is not written.
pub fn write_both(out: &dyn Sink, contrast: &str, method: &str, curves: &[Curve; 2], samples: &[String], min_dpsi: f64) -> Result<()> {
    write(out, contrast, method, &curves[0], samples, rules(min_dpsi)[0])
}

/// The rows of a curve as columns (`type` first when given): alpha, p_cut, real_calls, null_mean, null_sd, fdr_est, fdr_hi, n_perm,
/// balanced, min_dpsi (missing for the own rule), dpsi_rule, regions (the real calls merged into non-overlapping regions, `regions_of`).
fn rows_table(rows: &[(&str, &CurveRow)], c: &Curve, rule: Rule, typed: bool) -> Table {
    let mut t = Table::default();
    let col = |f: &dyn Fn(&CurveRow) -> f64| rows.iter().map(|r| f(r.1)).collect::<Vec<f64>>();
    if typed {
        t.str("type", rows.iter().map(|r| r.0.to_string()).collect());
    }
    let (rule_s, lim) = match rule {
        Rule::Own => ("own", f64::NAN),
        Rule::All => ("all", f64::NAN),
        Rule::Fixed(d) => ("fixed", d),
    };
    let n = rows.len();
    t.num("alpha", col(&|r| r.alpha))
        .num("p_cut", col(&|r| r.p_cut))
        .int("real_calls", rows.iter().map(|r| r.1.real_calls as i64).collect())
        .num("null_mean", col(&|r| r.null_mean))
        .num("null_sd", col(&|r| r.null_sd))
        .num("fdr_est", col(&|r| r.fdr_est))
        .num("fdr_hi", col(&|r| r.fdr_hi))
        .int("n_perm", vec![c.n_perm as i64; n])
        .flag("balanced", vec![c.balanced; n])
        .num("min_dpsi", vec![lim; n])
        .str("dpsi_rule", vec![rule_s.to_string(); n])
        .num("regions", col(&|r| r.regions.map_or(f64::NAN, |x| x as f64)));
    t
}

/// accepted_fdr and the loosest cut-off (and its real calls) of each estimate (`recommend`); `x` = the name of the cut-off
fn recommend_table(c: &Curve, x: &str) -> Table {
    let rec = recommend(c);
    let a = |f: &dyn Fn(&(f64, Option<&CurveRow>, Option<&CurveRow>)) -> Option<f64>| rec.iter().map(|r| f(r).unwrap_or(f64::NAN)).collect::<Vec<f64>>();
    let mut t = Table::default();
    t.num("accepted_fdr", a(&|r| Some(r.0)))
        .num(format!("{x}_est"), a(&|r| r.1.map(|r| r.alpha)))
        .num("real_calls_est", a(&|r| r.1.map(|r| r.real_calls as f64)))
        .num(format!("{x}_careful"), a(&|r| r.2.map(|r| r.alpha)))
        .num("real_calls_careful", a(&|r| r.2.map(|r| r.real_calls as f64)))
        .int("n_perm", vec![c.n_perm as i64; rec.len()])
        .flag("balanced", vec![c.balanced; rec.len()]);
    t
}

/// The tables of a curve (label = `Rule::label(method)`): `<label>`, `<label>_recommend`, `<label>_permutations`, `<label>_by_type`,
/// `<label>_rawp` (+ `_recommend`), `<label>_topn`, `<label>_units`, `<label>_lfdr`, `<label>_nullhist` and the figure `<label>_curve`.
/// `dpsi_rule`: `own` (each unit's own limit, the rule of the method's call; `min_dpsi` missing) or `fixed` (`min_dpsi` for every unit).
pub fn write(out: &dyn Sink, contrast: &str, method: &str, c: &Curve, samples: &[String], rule: Rule) -> Result<()> {
    let method = rule.label(method);
    let method = method.as_str();
    fn all(v: &[CurveRow]) -> Vec<(&str, &CurveRow)> {
        v.iter().map(|r| ("", r)).collect()
    }
    out.table(method, &rows_table(&all(&c.rows), c, rule, false))?;
    out.table(&format!("{method}_recommend"), &recommend_table(c, "alpha"))?;
    // q_calls_<alpha>: the calls of the permuted contrast at its own rule (q < alpha, the |dPSI| rule of the curve), the false calls of that
    // label set; p_calls_<alpha>: the calls at p <= the p_cut of the real calls at alpha (the counts that the curve averages)
    let mut t = Table::default();
    t.int("permutation", (1..=c.splits.len() as i64).collect())
        .str("experiment_group", c.splits.iter().map(|s| s.iter().map(|&j| samples[j].as_str()).collect::<Vec<_>>().join(";")).collect());
    for (pre, m) in [("q_calls", &c.perm_q), ("p_calls", &c.perm_p)] {
        for (a, r) in c.rows.iter().enumerate() {
            t.int(format!("{pre}_{}", r.alpha), (0..c.splits.len()).map(|i| m.get(i).and_then(|v| v.get(a)).map_or(0, |&x| x as i64)).collect());
        }
    }
    out.table(&format!("{method}_permutations"), &t)?;
    out.figure(&format!("{method}_curve"), c, &format!("{method} {contrast}"))?;
    if !c.by_kind.is_empty() {
        // the curve of each unit type (its real calls against the permuted calls of the same type); the type ids follow the order the types
        // were first met in the process (steps that run side by side change it): by name
        let mut kinds: Vec<(String, &Vec<CurveRow>)> = c.by_kind.iter().map(|(k, v)| (crate::kinds::name(*k), v)).collect();
        kinds.sort_by(|a, b| a.0.cmp(&b.0));
        let rows: Vec<(&str, &CurveRow)> = kinds.iter().flat_map(|(k, v)| v.iter().map(move |r| (k.as_str(), r))).collect();
        out.table(&format!("{method}_by_type"), &rows_table(&rows, c, rule, true))?;
    }
    if !c.rows_p.is_empty() {
        // the same columns, alpha = p_cut = the raw p cut-off
        let pc = Curve { rows: c.rows_p.clone(), n_perm: c.n_perm, n_available: c.n_available, balanced: c.balanced, ..Default::default() };
        let mut t = rows_table(&all(&pc.rows), c, rule, false);
        t.cols.retain(|x| x.0 != "regions");
        t.str("cut", vec!["raw_p".to_string(); pc.rows.len()]);
        out.table(&format!("{method}_rawp"), &t)?;
        out.table(&format!("{method}_rawp_recommend"), &recommend_table(&pc, "p"))?;
    }
    if !c.rows_n.is_empty() {
        // alpha = N; marginal_fdr = permuted calls added / real calls added since the previous N (the noise share of the increment: the
        // signal-to-noise optimum of a data set is where it passes 0.5); td_est = real calls - mean permuted calls
        let (mut r0, mut m0) = (0usize, 0.0f64);
        let (mut marg, mut td) = (Vec::new(), Vec::new());
        for r in &c.rows_n {
            let dr = r.real_calls.saturating_sub(r0) as f64;
            marg.push(if dr > 0.0 && r.null_mean.is_finite() { ((r.null_mean - m0) / dr).clamp(0.0, 1.0) } else { f64::NAN });
            td.push(if r.null_mean.is_finite() { r.real_calls as f64 - r.null_mean } else { f64::NAN });
            r0 = r.real_calls;
            if r.null_mean.is_finite() {
                m0 = r.null_mean;
            }
        }
        let mut t = rows_table(&all(&c.rows_n), c, rule, false);
        t.cols.retain(|x| x.0 != "regions");
        let at = t.cols.iter().position(|x| x.0 == "n_perm").unwrap_or(t.cols.len());
        t.cols.insert(at, ("td_est".into(), Col::Num(td)));
        t.cols.insert(at, ("marginal_fdr".into(), Col::Num(marg)));
        t.str("cut", vec!["top_n".to_string(); c.rows_n.len()]);
        out.table(&format!("{method}_topn"), &t)?;
    }
    if let Some(us) = c.units.as_ref() {
        // the best units of the real labels (perm 0) and of every permutation, rank = 1-based position by p (q for a view without p) among
        // the units of the rule; the place's cells empty when the unit is not placed
        let it = || us.iter().enumerate().flat_map(|(k, v)| v.iter().enumerate().map(move |(i, u)| (k, i, u)));
        let mut t = Table::default();
        t.int("perm", it().map(|x| x.0 as i64).collect()).int("rank", it().map(|x| x.1 as i64 + 1).collect());
        crate::locate::columns(&mut t, it().map(|x| x.2.place));
        t.num("p", it().map(|x| x.2.p).collect()).num("q", it().map(|x| x.2.q).collect()).num("dpsi", it().map(|x| x.2.dpsi).collect());
        out.table(&format!("{method}_units"), &t)?;
    }
    if let Some(l) = c.lfdr.as_ref() {
        // the posterior of the units by score bin (nlp = lower edge in -log10 p, q for a view without p): real units, mean permuted units,
        // lfdr (P(real) = 1 - lfdr), the real units at or above the bin and their mean lfdr (the curve's estimate there)
        let rows = l.rows();
        let mut t = Table::default();
        t.num("nlp", rows.iter().map(|r| r.0).collect())
            .int("real", rows.iter().map(|r| r.1 as i64).collect())
            .num("null_mean", rows.iter().map(|r| r.2).collect())
            .num("lfdr", rows.iter().map(|r| r.3).collect())
            .int("calls", rows.iter().map(|r| r.4 as i64).collect())
            .num("mean_lfdr", rows.iter().map(|r| r.5).collect());
        out.table(&format!("{method}_lfdr"), &t)?;
    }
    if !c.hist.is_empty() {
        // p histogram of the real labels (perm 0) and of every permutation (1..n_perm); nlp = lower edge of the bin in -log10(p)
        let mut t = Table::default();
        t.int("perm", c.hist.iter().map(|x| x.0 as i64).collect())
            .num("nlp", c.hist.iter().map(|x| x.1 as f64 * NLP_BIN).collect())
            .int("count", c.hist.iter().map(|x| x.2 as i64).collect());
        out.table(&format!("{method}_nullhist"), &t)?;
    }
    Ok(())
}

/// x position (0..1 of the plot width) of a nominal cut-off: piecewise linear, so that the usual 0.05 sits at one third of the axis
/// (0-0.01, 0.01-0.05, 0.05-0.2, 0.2-0.5, 0.5-1 get 12%, 21%, 22%, 23%, 22% of the width)
fn x_frac(a: f64) -> f64 {
    const V: [f64; 6] = [0.0, 0.01, 0.05, 0.2, 0.5, 1.0];
    const P: [f64; 6] = [0.0, 0.12, 1.0 / 3.0, 0.55, 0.78, 1.0];
    let a = a.clamp(0.0, 1.0);
    for i in 1..V.len() {
        if a <= V[i] {
            return P[i - 1] + (a - V[i - 1]) / (V[i] - V[i - 1]) * (P[i] - P[i - 1]);
        }
    }
    1.0
}

/// ticks of the nominal cut-off axis
const X_TICKS: [f64; 6] = [0.0, 0.01, 0.05, 0.2, 0.5, 1.0];

/// `native_curve.svg`: nominal fdr_bh (log axis) against the estimated false discovery proportion; the recommended cut-off of every accepted proportion is marked.
pub fn svg(c: &Curve, contrast: &str) -> String {
    let (w, h, ml, mr, mt, mb) = (720.0f64, 460.0f64, 70.0f64, 30.0f64, 50.0f64, 70.0f64);
    let (pw, ph) = (w - ml - mr, h - mt - mb);
    let ymax = c.rows.iter().filter_map(|r| if r.fdr_hi.is_finite() { Some(r.fdr_hi) } else { None }).fold(0.35f64, f64::max).min(1.0);
    let ymax = (ymax * 20.0).ceil() / 20.0;
    let x = |a: f64| ml + x_frac(a) * pw;
    let y = |v: f64| mt + ph - (v / ymax).clamp(0.0, 1.0) * ph;
    let mut o = String::new();
    o.push_str(&format!("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{h}\" viewBox=\"0 0 {w} {h}\" font-family=\"sans-serif\" font-size=\"12\">
"));
    o.push_str(&format!("<rect width=\"{w}\" height=\"{h}\" fill=\"white\"/>
"));
    o.push_str(&format!("<text x=\"{ml}\" y=\"24\" font-size=\"15\" font-weight=\"bold\">FDR reference curve: {contrast}</text>
"));
    o.push_str(&format!(
        "<text x=\"{ml}\" y=\"40\" fill=\"#555\">{} permutations of {} available{}; lower bound of the false discovery proportion</text>
",
        c.n_perm,
        c.n_available,
        if c.balanced { ", balanced" } else { ", NOT exactly balanced" }
    ));
    // grid and axes
    let mut t = 0.0;
    while t <= ymax + 1e-9 {
        o.push_str(&format!("<line x1=\"{ml}\" y1=\"{0}\" x2=\"{1}\" y2=\"{0}\" stroke=\"#e3e3e3\"/><text x=\"{2}\" y=\"{3}\" text-anchor=\"end\">{4:.0}%</text>
", y(t), ml + pw, ml - 6.0, y(t) + 4.0, t * 100.0));
        t += 0.05;
    }
    for a in X_TICKS {
        let xa = x(a);
        o.push_str(&format!("<line x1=\"{0}\" y1=\"{1}\" x2=\"{0}\" y2=\"{2}\" stroke=\"#e3e3e3\"/><text x=\"{0}\" y=\"{3}\" text-anchor=\"middle\">{4}</text>
", xa, mt, mt + ph, mt + ph + 16.0, a));
    }
        o.push_str(&format!("<line x1=\"{0}\" y1=\"{1}\" x2=\"{0}\" y2=\"{2}\" stroke=\"#444\" stroke-width=\"1.5\" stroke-dasharray=\"6 4\"/>
", x(0.05), mt, mt + ph));
    o.push_str(&format!("<rect x=\"{ml}\" y=\"{mt}\" width=\"{pw}\" height=\"{ph}\" fill=\"none\" stroke=\"#666\"/>
"));
    o.push_str(&format!("<text x=\"{0}\" y=\"{1}\" text-anchor=\"middle\">nominal fdr cut-off</text>
", ml + pw / 2.0, h - 28.0));
    o.push_str(&format!("<text transform=\"translate(18,{0}) rotate(-90)\" text-anchor=\"middle\">estimated false discovery proportion</text>
", mt + ph / 2.0));
    // accepted proportions
    for b in BUDGETS {
        if b <= ymax {
            o.push_str(&format!("<line x1=\"{ml}\" y1=\"{0}\" x2=\"{1}\" y2=\"{0}\" stroke=\"#c2a35c\" stroke-dasharray=\"4 3\"/><text x=\"{1}\" y=\"{2}\" text-anchor=\"end\" fill=\"#8a6d1f\">accept {3:.0}%</text>
", y(b), ml + pw - 4.0, y(b) - 3.0, b * 100.0));
        }
    }
    let pts = |f: &dyn Fn(&CurveRow) -> f64| c.rows.iter().filter(|r| r.real_calls > 0 && f(r).is_finite()).map(|r| format!("{:.1},{:.1}", x(r.alpha), y(f(r)))).collect::<Vec<_>>().join(" ");
    o.push_str(&format!("<polyline points=\"{}\" fill=\"none\" stroke=\"#d6604d\" stroke-width=\"1.6\" stroke-dasharray=\"5 3\"/>
", pts(&|r| r.fdr_hi)));
    o.push_str(&format!("<polyline points=\"{}\" fill=\"none\" stroke=\"#2a78d6\" stroke-width=\"2\"/>
", pts(&|r| r.fdr_est)));
    for r in c.rows.iter().filter(|r| r.real_calls > 0 && r.fdr_est.is_finite()) {
        o.push_str(&format!("<circle cx=\"{:.1}\" cy=\"{:.1}\" r=\"2.6\" fill=\"#2a78d6\"><title>fdr &lt; {}: {} real calls, estimate {:.1}%</title></circle>
", x(r.alpha), y(r.fdr_est), r.alpha, r.real_calls, r.fdr_est * 100.0));
    }
    // recommended cut-offs
    for (b, e, _) in recommend(c) {
        if let Some(r) = e {
            o.push_str(&format!("<line x1=\"{0:.1}\" y1=\"{1:.1}\" x2=\"{0:.1}\" y2=\"{2:.1}\" stroke=\"#1a9850\" stroke-width=\"1\"/><text x=\"{0:.1}\" y=\"{3:.1}\" text-anchor=\"middle\" fill=\"#1a9850\" font-size=\"11\">{4}</text>
", x(r.alpha), y(b), mt + ph, mt + ph - 4.0, r.alpha));
        }
    }
    // legend
    let ly = mt + 14.0;
    o.push_str(&format!("<line x1=\"{0}\" y1=\"{ly}\" x2=\"{1}\" y2=\"{ly}\" stroke=\"#2a78d6\" stroke-width=\"2\"/><text x=\"{2}\" y=\"{3}\">mean permuted calls / real calls</text>
", ml + 10.0, ml + 40.0, ml + 46.0, ly + 4.0));
    let ly2 = ly + 16.0;
    o.push_str(&format!("<line x1=\"{0}\" y1=\"{ly2}\" x2=\"{1}\" y2=\"{ly2}\" stroke=\"#d6604d\" stroke-width=\"1.6\" stroke-dasharray=\"5 3\"/><text x=\"{2}\" y=\"{3}\">(mean + sd) / real calls</text>
", ml + 10.0, ml + 40.0, ml + 46.0, ly2 + 4.0));
    let ly3 = ly2 + 16.0;
    o.push_str(&format!("<line x1=\"{0}\" y1=\"{ly3}\" x2=\"{0}\" y2=\"{1}\" stroke=\"#1a9850\"/><text x=\"{2}\" y=\"{3}\">recommended cut-off for the accepted proportion</text>
", ml + 25.0, ly3 + 8.0, ml + 46.0, ly3 + 4.0));
    o.push_str("</svg>
");
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn four_v_four_has_eighteen_balanced_splits() {
        let (s, avail, bal) = choose_splits(4, 4, 100, 1);
        assert_eq!((s.len(), avail, bal), (18, 18, true));
        // every split takes two samples of each real group, none is the real split or its mirror
        for x in &s {
            assert_eq!(x.iter().filter(|&&i| i < 4).count(), 2);
        }
        let mut u = s.clone();
        u.sort_unstable();
        u.dedup();
        assert_eq!(u.len(), 18);
    }

    #[test]
    fn only_the_least_even_designs_keep_too_much() {
        let even = |a, b| splits_of(a, b, &Params { perm: 20, seed: 1 }).even;
        assert!(even(4, 4) && even(4, 5) && even(5, 5) && !even(3, 3));
    }

    #[test]
    fn three_v_three_is_flagged_unbalanced() {
        let (s, avail, bal) = choose_splits(3, 3, 100, 1);
        assert!(!bal);
        assert_eq!(s.len(), avail);
        assert_eq!(s.len(), 9);
        for x in &s {
            let k = x.iter().filter(|&&i| i < 3).count();
            assert!(k == 1 || k == 2);
        }
    }

    #[test]
    fn at_most_b_and_reproducible() {
        let a = choose_splits(4, 4, 5, 7);
        let b = choose_splits(4, 4, 5, 7);
        assert_eq!(a.0.len(), 5);
        assert_eq!(a.0, b.0);
        assert_eq!(a.1, 18);
    }

    #[test]
    fn own_and_fixed_rules_filter_the_same_units_differently() {
        // a: small effect above its own (deep) limit; b: large effect; c: effect between the fixed limit and its own (shallow) limit
        let real = vec![Unit::new(1e-6, 0.001, 0.05, 0.04, 0.1), Unit::new(1e-5, 0.002, 0.30, 0.08, 0.1), Unit::new(1e-4, 0.003, 0.15, 0.20, 0.1)];
        let null = vec![vec![Unit::new(1e-5, 0.5, 0.06, 0.05, 0.1), Unit::new(1e-5, 0.5, 0.12, 0.25, 0.1)]];
        let splits = Curve { n_perm: 1, n_available: 1, balanced: true, splits: vec![vec![0]], ..Default::default() };
        let [own, fixed] = curves_of(&real, &null, &splits, 0.1);
        let at = |c: &Curve| c.rows.iter().find(|r| (r.alpha - 0.05).abs() < 1e-12).cloned().unwrap();
        // own: a and b are calls (largest p 1e-5); null: only the first unit passes its own limit, p 1e-5 <= 1e-5
        assert_eq!((at(&own).real_calls, at(&own).null_mean), (2, 1.0));
        // fixed 0.1: b and c are calls (largest p 1e-4); null: only the second unit (|dPSI| 0.12)
        assert_eq!((at(&fixed).real_calls, at(&fixed).null_mean), (2, 1.0));
        assert_eq!(at(&own).p_cut, 1e-5);
        assert_eq!(at(&fixed).p_cut, 1e-4);
        // a unit without a limit of its own falls back to the fixed one
        assert_eq!(Unit::new(0.1, 0.1, 0.1, f64::NAN, 0.1).lim, 0.1);
        assert_eq!((Rule::Own.label("lc"), Rule::Fixed(0.1).label("lc")), ("lc".to_string(), "lc_fixdpsi".to_string()));
        // raw-p curve: the q of the units plays no part; at p <= 0.001 own: a, b real (c fails its limit), null: the first unit
        let rp = |c: &Curve, t: f64| c.rows_p.iter().find(|r| (r.alpha - t).abs() < 1e-12).cloned().unwrap();
        assert_eq!((rp(&own, 0.001).real_calls, rp(&own, 0.001).null_mean, rp(&own, 0.001).p_cut), (2, 1.0, 0.001));
        assert_eq!(rp(&own, 0.001).fdr_est, 0.5);
        // a view without raw p has no raw-p curve
        let nop = vec![Unit::new(f64::NAN, 0.01, 0.3, 0.1, 0.1)];
        assert!(rows_by_p(&nop, &[nop.clone()], Rule::Own).is_empty());
    }

    #[test]
    fn top_n_rows_and_p_histograms() {
        // 30 real units p = 1e-6 .. (k+1) 1e-6, one permutation with 5 units below 1e-5
        let real: Vec<Unit> = (0..30).map(|k| Unit::new((k + 1) as f64 * 1e-6, 0.01, 0.3, 0.1, 0.1)).collect();
        let null = vec![(0..5).map(|k| Unit::new((k + 1) as f64 * 2e-6, 0.5, 0.3, 0.1, 0.1)).collect::<Vec<_>>()];
        let rows = rows_by_rank(&real, &null, Rule::Own);
        assert_eq!(rows.len(), 1); // only N = 25 fits 30 units
        let r = &rows[0];
        assert_eq!((r.alpha, r.real_calls), (25.0, 25));
        assert!((r.p_cut - 25e-6).abs() < 1e-12);
        assert_eq!(r.null_mean, 5.0);
        assert!((r.fdr_est - 0.2).abs() < 1e-12);
        assert_eq!((nlp_bin(1.0), nlp_bin(0.1), nlp_bin(0.0), nlp_bin(1e-30)), (0, 100, NLP_BINS, NLP_BINS));
        let h = p_hist(&real, &null, Rule::Own);
        let tot = |k: u32| h.iter().filter(|x| x.0 == k).map(|x| x.2).sum::<u32>();
        assert_eq!((tot(0), tot(1)), (30, 5));
        // a view without raw p: neither
        let nop = vec![Unit::new(f64::NAN, 0.01, 0.3, 0.1, 0.1)];
        assert!(rows_by_rank(&nop, &[nop.clone()], Rule::Own).is_empty() && p_hist(&nop, &[nop.clone()], Rule::Own).is_empty());
    }

    #[test]
    fn strata_permutations_keep_the_strata() {
        let strata = [0u64, 0, 0, 1, 1, 1];
        let (ps, bal) = strata_perms(&strata, 20, 3);
        assert!(bal && !ps.is_empty() && ps.len() <= 20);
        for p in &ps {
            for (i, &x) in p.iter().enumerate() {
                assert_eq!(strata[i], strata[x]);
            }
        }
        assert!(strata_perms(&[0, 1, 2], 5, 1).0.is_empty());
    }

    #[test]
    fn mirror_splits_are_not_repeated() {
        let (s, _, bal) = choose_splits(2, 2, 10, 1);
        assert!(bal);
        assert_eq!(s.len(), 2); // {0,2} ~ {1,3} and {0,3} ~ {1,2}; each split counted once, not with its mirror image
    }
}
