//! Region labels of the calls of every method of a contrast, from the permutations of the FDR curves.
//!
//! A region is a unit's place (`crate::locate`; with an exact-region locator, the stretch whose inclusion the unit tests): the units of all
//! methods that test the same stretch meet there, whatever their events. Per method and region: the real call (the best unit of the
//! region by the call rule `Call`: its lfdr below the cut-off and |dPSI| at least the minimum, the union's rule), and in how many of the
//! N permutations the method calls the region (k), by the same rule: a permuted unit's lfdr is its family's posterior at its permuted
//! score (the posterior of the real against the permuted scores, one per family and labelling-free). The permutations are
//! balanced (`curve::choose_splits`), so a real group difference cancels in them: a region the method keeps calling there is called
//! because of the spread inside the groups. How often a method calls a region by chance depends on the method and on N, so k is read
//! against the method's own rate r (mean called regions per permutation / regions it tests): perm_p = P(X >= k), X ~ Binomial(N, r).
//! A called region is `stable` (k = 0), `sporadic` (k > 0, perm_p >= 0.05) or `unstable` (perm_p < 0.05).
//!
//! `summarize` gives a method's per-region summary as its permutations finish; the program keeps those of a contrast and hands them to
//! `write`, which writes `region_labels` (one row per region called by any method) and `region_labels_methods` (per method: regions
//! tested, N, r).
use crate::curve::Unit;
use crate::posterior::Lfdr;
use anyhow::Result;
use std::collections::{HashMap, HashSet};

use crate::out::{Sink, Table};

/// perm_p below this: `unstable`
pub const UNSTABLE_P: f64 = 0.05;

/// The effect rule of a call: |relative change| (`pct`: of the ratio of the two forms, OR - 1) >= `min_pct` and |dPSI| >= `min_abs` (the absolute floor: a
/// large share of a tiny PSI is no change). A limit <= 0 is no condition (the call is the score alone, a missing value passes); under a
/// limit a missing value is no effect.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Effect {
    pub min_pct: f64,
    pub min_abs: f64,
}

impl Effect {
    pub fn keeps(&self, pct: f64, dpsi: f64) -> bool {
        (self.min_pct <= 0.0 || pct.abs() >= self.min_pct) && (self.min_abs <= 0.0 || dpsi.abs() >= self.min_abs)
    }
}

/// The call rule: a score below `cut` and the effect rule. The one rule of every call (the union's rows, its null check, the region
/// labels); a NaN score is no call.
pub fn calls(score: f64, cut: f64, pct: f64, dpsi: f64, eff: Effect) -> bool {
    score < cut && eff.keeps(pct, dpsi)
}

/// The call rule of a unit of a family: its clfdr (the family's posterior at its score and stability, `Lfdr::of_unit`) below `lfdr`; a family
/// without a posterior: its BH q below `fdr`. The effect rule on the unit's `pct` and `raw` either way.
#[derive(Clone, Copy, Debug)]
pub struct Call {
    pub lfdr: f64,
    pub fdr: f64,
    pub eff: Effect,
}

impl Call {
    /// the unit's score (its clfdr; its q without a posterior) and whether it is called
    pub fn of(&self, u: &Unit, post: Option<&Lfdr>) -> (f64, bool) {
        let (s, cut) = match post {
            Some(l) => (l.of_unit(u), self.lfdr),
            None => (u.q, self.fdr),
        };
        (s, calls(s, cut, u.pct, u.raw, self.eff))
    }
}

/// One family of a method: its units under the real labels and every permutation, and its posterior.
pub struct Family<'a> {
    pub real: &'a [Unit],
    pub null: &'a [Vec<Unit>],
    pub post: Option<&'a Lfdr>,
}

/// One method's real call of a region.
#[derive(Clone, Copy, Debug)]
pub struct Real {
    pub p: f64,
    pub q: f64,
    /// the call's score: the clfdr (the BH q of a family without a posterior)
    pub lfdr: f64,
    /// the call's effect (`Unit::pct`)
    pub dpsi: f64,
    pub called: bool,
}

/// One method of a contrast, summarised per region.
#[derive(Clone, Debug)]
pub struct MethodPlaces {
    pub name: String,
    pub n_perm: usize,
    /// regions the method tests in the real contrast
    pub tested: usize,
    /// mean called regions per permutation
    pub null_mean: f64,
    pub real: HashMap<u32, Real>,
    /// permutations in which the method calls the region (regions called in at least one)
    pub k: HashMap<u32, u32>,
}

impl MethodPlaces {
    /// chance of the method calling one region in one permutation
    pub fn rate(&self) -> f64 {
        if self.tested == 0 { 0.0 } else { (self.null_mean / self.tested as f64).min(1.0) }
    }
    pub fn k_of(&self, place: u32) -> u32 {
        self.k.get(&place).copied().unwrap_or(0)
    }
}

/// Per region: the method's real call and its permutation count, every unit judged by `call` with its family's posterior.
pub fn summarize(name: &str, fams: &[Family], call: Call) -> MethodPlaces {
    let placed = |u: &&Unit| u.place != crate::locate::NONE;
    let mut best: HashMap<u32, Real> = HashMap::new();
    for f in fams {
        for u in f.real.iter().filter(placed) {
            let (s, c) = call.of(u, f.post);
            let x = Real { p: u.p, q: u.q, lfdr: s, dpsi: u.pct, called: c };
            let e = best.entry(u.place).or_insert(x);
            // a called unit beats one that is not; among called ones the largest |dpsi_pct|, else the smallest score
            let better = (c && !e.called) || (c == e.called && if c { u.pct.abs() > e.dpsi.abs() } else { s < e.lfdr || !e.lfdr.is_finite() });
            if better {
                *e = x;
            }
        }
    }
    let n_perm = fams.iter().map(|f| f.null.len()).max().unwrap_or(0);
    let mut k: HashMap<u32, u32> = HashMap::new();
    let mut tot = 0usize;
    let called: Vec<HashSet<u32>> = he_par::map_range(n_perm, |j| {
        fams.iter()
            .flat_map(|f| f.null.get(j).map_or(&[][..], |v| &v[..]).iter().filter(placed).filter(|u| call.of(u, f.post).1).map(|u| u.place))
            .collect()
    });
    for s in called {
        tot += s.len();
        for p in s {
            *k.entry(p).or_insert(0) += 1;
        }
    }
    let null_mean = if n_perm == 0 { 0.0 } else { tot as f64 / n_perm as f64 };
    MethodPlaces { name: name.to_string(), n_perm, tested: best.len(), null_mean, real: best, k }
}

/// P(X >= k), X ~ Binomial(n, r)
pub fn binom_upper(k: u32, n: usize, r: f64) -> f64 {
    if k == 0 {
        return 1.0;
    }
    if r <= 0.0 {
        return 0.0;
    }
    if r >= 1.0 {
        return 1.0;
    }
    let mut pmf = (1.0 - r).powi(n as i32); // P(X = 0)
    let mut below = 0.0;
    for j in 0..(k as usize).min(n + 1) {
        below += pmf;
        pmf *= (n - j) as f64 / (j + 1) as f64 * r / (1.0 - r);
    }
    (1.0 - below).clamp(0.0, 1.0)
}

/// The tier of a method's real call of a region ("" when it does not call it).
pub fn tier(m: &MethodPlaces, place: u32) -> &'static str {
    match m.real.get(&place) {
        Some(r) if r.called => {
            let k = m.k_of(place);
            if k == 0 {
                "stable"
            } else if binom_upper(k, m.n_perm, m.rate()) < UNSTABLE_P {
                "unstable"
            } else {
                "sporadic"
            }
        }
        _ => "",
    }
}

/// Writes the labels of a contrast's methods `ms` to `out` (`region_labels_methods`, `region_labels`). Returns (regions called, stable,
/// unstable).
pub fn write(out: &dyn Sink, mut ms: Vec<MethodPlaces>) -> Result<(usize, usize, usize)> {
    // the methods of a contrast may be added from steps that run side by side: the table follows their names, not that order
    ms.sort_by(|a, b| a.name.cmp(&b.name));
    if ms.is_empty() {
        return Ok((0, 0, 0));
    }
    let mut t = Table::default();
    t.str("method", ms.iter().map(|m| m.name.clone()).collect())
        .int("regions_tested", ms.iter().map(|m| m.tested as i64).collect())
        .int("regions_called", ms.iter().map(|m| m.real.values().filter(|r| r.called).count() as i64).collect())
        .int("n_perm", ms.iter().map(|m| m.n_perm as i64).collect())
        .num("null_calls_mean", ms.iter().map(|m| m.null_mean).collect())
        .num("rate", ms.iter().map(|m| m.rate()).collect());
    out.table("region_labels_methods", &t)?;
    let mut places: Vec<u32> = ms.iter().flat_map(|m| m.real.iter().filter(|(_, r)| r.called).map(|(&p, _)| p)).collect::<HashSet<_>>().into_iter().collect();
    struct Row {
        place: u32,
        label: &'static str,
        n_called: usize,
        n_stable: usize,
        n_unstable: usize,
        dir: &'static str,
        min_lfdr: f64,
    }
    let mut rows: Vec<Row> = places
        .drain(..)
        .map(|p| {
            let calls: Vec<(&MethodPlaces, &Real)> = ms.iter().filter_map(|m| m.real.get(&p).filter(|r| r.called).map(|r| (m, r))).collect();
            let n_stable = calls.iter().filter(|(m, _)| tier(m, p) == "stable").count();
            let n_unstable = calls.iter().filter(|(m, _)| tier(m, p) == "unstable").count();
            let up = calls.iter().filter(|(_, r)| r.dpsi > 0.0).count();
            let down = calls.iter().filter(|(_, r)| r.dpsi < 0.0).count();
            let dir = match (up, down) {
                (0, 0) => "NA",
                (_, 0) => "up",
                (0, _) => "down",
                _ => "mixed",
            };
            let label = match (n_stable > 0, n_unstable > 0) {
                (true, false) => "stable",
                (true, true) => "mixed",
                (false, true) => "unstable",
                (false, false) => "sporadic",
            };
            let min_lfdr = calls.iter().map(|(_, r)| r.lfdr).fold(f64::INFINITY, f64::min);
            Row { place: p, label, n_called: calls.len(), n_stable, n_unstable, dir, min_lfdr }
        })
        .collect();
    let rank = |l: &str| ["stable", "mixed", "sporadic", "unstable"].iter().position(|x| *x == l).unwrap_or(9);
    // ties by the region itself: the place ids follow the order the places were first met in the process (steps side by side change it)
    rows.sort_by_cached_key(|r| (rank(r.label), std::cmp::Reverse(r.n_stable), OrdF(r.min_lfdr), crate::locate::region(r.place)));
    let s = |f: &dyn Fn(&Row) -> String| rows.iter().map(f).collect::<Vec<String>>();
    let mut t = Table::default();
    crate::locate::columns(&mut t, rows.iter().map(|r| r.place));
    t.str("label", s(&|r| r.label.to_string()))
        .int("n_called", rows.iter().map(|r| r.n_called as i64).collect())
        .int("n_stable", rows.iter().map(|r| r.n_stable as i64).collect())
        .int("n_unstable", rows.iter().map(|r| r.n_unstable as i64).collect())
        .str("direction", s(&|r| r.dir.to_string()))
        .str("methods_called", s(&|r| ms.iter().filter(|m| m.real.get(&r.place).is_some_and(|x| x.called)).map(|m| m.name.as_str()).collect::<Vec<_>>().join(";")));
    // per method: its call, lfdr, q, dPSI, k (permutations calling the region; missing where the method neither tests the region in the
    // real contrast nor calls it in a permutation), perm_p and tier; the cells of a region the method does not test are empty
    for m in &ms {
        let n = &m.name;
        let real = |r: &Row| m.real.get(&r.place);
        let f = |g: &dyn Fn(&Real) -> f64| rows.iter().map(|r| real(r).map_or(f64::NAN, g)).collect::<Vec<f64>>();
        t.str(format!("{n}_call"), s(&|r| real(r).map_or("", |x| if !x.called { "ns" } else if x.dpsi > 0.0 { "up" } else if x.dpsi < 0.0 { "down" } else { "called" }).to_string()))
            .num(format!("{n}_lfdr"), f(&|x| x.lfdr))
            .num(format!("{n}_q"), f(&|x| x.q))
            .num(format!("{n}_dpsi"), f(&|x| x.dpsi))
            .num(format!("{n}_k"), rows.iter().map(|r| { let k = m.k_of(r.place); if real(r).is_some() || k > 0 { k as f64 } else { f64::NAN } }).collect())
            .num(format!("{n}_perm_p"), rows.iter().map(|r| real(r).map_or(f64::NAN, |_| binom_upper(m.k_of(r.place), m.n_perm, m.rate()))).collect())
            .str(format!("{n}_tier"), s(&|r| tier(m, r.place).to_string()));
    }
    out.table("region_labels", &t)?;
    Ok((rows.len(), rows.iter().filter(|r| r.label == "stable").count(), rows.iter().filter(|r| r.label == "unstable").count()))
}

/// Total order of an f64 for sort keys (`f64::total_cmp`).
#[derive(PartialEq)]
struct OrdF(f64);
impl Eq for OrdF {}
impl PartialOrd for OrdF {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for OrdF {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        self.0.total_cmp(&o.0)
    }
}
