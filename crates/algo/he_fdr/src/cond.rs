//! [clfdr] The stability of a unit and the conditional local fdr: P(null | p, stability).
//!
//! One curve for all the units of a family gives an lfdr that is a monotone function of p: it sets the level, never the order. A unit
//! whose test also gives small p under permuted labels (outlying samples, a poor dispersion) is then read like a quiet one. Here the
//! curve is conditioned on what the unit itself does under the null.
//!
//! - Stability of a unit: a quantile (the median) of its own -log10 p over the permutations. The p of the real labels takes no part.
//! - Two folds: the even permutations give the stability and the odd ones the null of the curves, then the other way round; the two lfdr
//!   are averaged. No permuted p is both the condition and the null. A unit of a permutation is read on the fold whose stability does not
//!   hold that permutation.
//! - No strata: up to `CLASSES` knots at the quantiles of the stability (over the real units with p < `CUT_P`), a curve at every knot, and
//!   a unit between two knots counts in both curves by its distance to them (`Unit::pos`) and reads its lfdr between them. A curve is
//!   shrunk to the fold's curve of all units by `SHRINK` real units.
//!
//! A split that is not even keeps part of the real difference (3 v 3: a third), so a unit with a real change also gives small p under the
//! permuted labels and would be taken for an unstable one. Given the correlation of each split's contrast with the real one (`kappa`,
//! `curve::kept_corr`), a permuted test is read with the real one taken out: z' = (z - kappa z_real) / sqrt(1 - kappa^2), the z signed by
//! the unit's dPSI. Under no change z' is the permuted z of an even split; a real change no longer leaks into it, and neither does the
//! noise the two contrasts share. Without `kappa`, a design whose splits are not even (`Curve::even`) reads the marginal lfdr.
//!
//! - Reliability: the stability is a median of a few permuted p, noisy when the permutations are few (3 v 3: four or five per fold). The
//!   rank correlation of the two folds' places (`reliability`, rho) measures it, and every knot's curve is rho of its own and 1 - rho of
//!   the fold's curve of all units: a stability the folds do not agree on moves the lfdr only as far as it is reproduced.
//!
//! The curve of all units (`Lfdr::at`) stays as it was: the marginal lfdr.
use crate::{Rule, Unit};

/// Where a unit reads its clfdr.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pos {
    /// its place between the knots of either fold; NaN: none (the marginal lfdr is read)
    pub at: [f32; 2],
    /// the tier of its family, each with curves of its own (`Lfdr::tiers`); all 0: one family
    pub tier: u8,
}
pub const POS_NONE: Pos = Pos { at: [f32::NAN; 2], tier: 0 };

/// most knots of a family, the real units (p < `CUT_P`) a knot needs, and the least permutations
pub const CLASSES: usize = 8;
pub const PER_CLASS: usize = 50;
pub const MIN_SETS: usize = 8;
/// the real units the knots are spread over: the stability matters where a call is possible
pub const CUT_P: f64 = 0.1;
/// weight of the fold's curve of all units in the curve of a knot, in real units
pub const SHRINK: f64 = 100.0;

/// How the stability is read.
#[derive(Clone, Copy, Debug)]
pub struct Stability {
    /// the quantile of a unit's null -log10 p
    pub q: f64,
    /// the -log10 p of a unit a null set does not hold (a null kept by its tail only: 0); NaN: that set is left out
    pub absent: f64,
}

impl Default for Stability {
    fn default() -> Self {
        Stability { q: 0.5, absent: f64::NAN }
    }
}

fn nlp(u: &Unit) -> f32 {
    let p = u.rank_value();
    if p.is_nan() { f32::NAN } else { (-p.clamp(1e-300, 1.0).log10()).max(0.0) as f32 }
}

/// quantile `q` of the finite values of `v` (linear between ranks; reorders `v`); NaN without one
fn quantile(v: &mut [f32], q: f64) -> f32 {
    v.sort_unstable_by(f32::total_cmp); // NaN last
    sorted_quantile(&v[..v.partition_point(|x| !x.is_nan())], q)
}

fn sorted_quantile(v: &[f32], q: f64) -> f32 {
    if v.is_empty() {
        return f32::NAN;
    }
    let x = q * (v.len() - 1) as f64;
    let (i, w) = (x as usize, x.fract() as f32);
    v[i] + if w > 0.0 { w * (v[i + 1] - v[i]) } else { 0.0 }
}

/// the place of `x` between the knots (ascending, distinct), held at the ends
fn place(knots: &[f32], x: f32) -> f32 {
    if x.is_nan() || knots.is_empty() {
        return f32::NAN;
    }
    let i = knots.partition_point(|&k| k <= x);
    if i == 0 {
        0.0
    } else if i == knots.len() {
        (i - 1) as f32
    } else {
        (i - 1) as f32 + (x - knots[i - 1]) / (knots[i] - knots[i - 1])
    }
}

/// The stability of every unit in either half of the null sets, by `Unit::id` (of `ids` ids; without ids by the unit's index).
pub type Stable = [Vec<f32>; 2];

fn key(i: usize, u: &Unit) -> usize {
    if u.id == crate::locate::NONE { i } else { u.id as usize }
}

/// most |kappa| a split may have to be read with the real test taken out (its z' has sd sqrt(1 - kappa^2) of the noise left)
pub const MAX_KAPPA: f64 = 0.5;

/// the signed z of a unit's test: its p two-sided, the sign of its dPSI (NaN without one)
fn z_of(u: &Unit) -> f64 {
    let d = if u.dpsi.is_finite() && u.dpsi != 0.0 { u.dpsi } else { u.raw };
    let p = u.rank_value();
    if p.is_nan() || !d.is_finite() || d == 0.0 {
        return f64::NAN;
    }
    let n = he_math::distribution::Normal::new(0.0, 1.0).expect("standard normal");
    use he_math::distribution::ContinuousCDF;
    n.inverse_cdf(1.0 - 0.5 * p.clamp(1e-300, 1.0)) * d.signum()
}

/// -log10 p of z (two-sided)
fn nlp_z(z: f64) -> f32 {
    use he_math::distribution::ContinuousCDF;
    let p = 2.0 * he_math::distribution::Normal::new(0.0, 1.0).expect("standard normal").sf(z.abs());
    (-p.clamp(1e-300, 1.0).log10()).max(0.0) as f32
}

/// The stability of the units (`Stable`) from the null sets; None with fewer than `MIN_SETS`. `kappa` (one per set, or empty): read each
/// permuted test with the real one taken out (`real`, the real units); a set beyond `MAX_KAPPA` holds no unit.
pub fn stability(real: &[Unit], null: &[Vec<Unit>], kappa: &[f64], ids: usize, st: Stability) -> Option<Stable> {
    let zr: Vec<f64> = if kappa.is_empty() {
        Vec::new()
    } else {
        let mut z = vec![f64::NAN; ids];
        real.iter().enumerate().for_each(|(i, u)| z[key(i, u)] = z_of(u));
        z
    };
    // every set keeps its place (the folds are its even and odd sets); one beyond MAX_KAPPA holds nothing
    let sets: Vec<(&Vec<Unit>, f64)> = null.iter().enumerate().map(|(j, v)| (v, kappa.get(j).copied().unwrap_or(0.0))).collect();
    (sets.iter().filter(|(_, k)| k.abs() <= MAX_KAPPA).count() >= MIN_SETS).then(|| {
        // the null -log10 p of every unit, one column per set
        let m: Vec<Vec<f32>> = he_par::map(&sets, |&(v, k)| {
            if k.abs() > MAX_KAPPA {
                return vec![f32::NAN; ids];
            }
            let mut c = vec![st.absent as f32; ids];
            let s = (1.0 - k * k).sqrt();
            for (i, u) in v.iter().enumerate() {
                let j = key(i, u);
                c[j] = match zr.get(j) {
                    Some(&r) if k != 0.0 && r.is_finite() => {
                        let z = z_of(u);
                        if z.is_finite() { nlp_z((z - k * r) / s) } else { nlp(u) }
                    }
                    _ => nlp(u),
                };
            }
            c
        });
        std::array::from_fn(|f| {
            let half: Vec<&[f32]> = m.iter().skip(f).step_by(2).map(|c| &c[..]).collect();
            he_par::map_pieces(ids, |r| {
                let mut row = vec![0f32; half.len()];
                r.map(|k| {
                    row.iter_mut().zip(&half).for_each(|(x, c)| *x = c[k]);
                    quantile(&mut row, st.q)
                })
                .collect::<Vec<f32>>()
            })
            .concat()
        })
    })
}

/// Give every unit its place (`Unit::pos`) between the knots of its stability `x`, spread over the real units of its tier, of `rule` and `counts`.
pub fn place_units(x: &Stable, real: &mut [Unit], null: &mut [Vec<Unit>], rule: Rule, counts: impl Fn(&Unit) -> bool) {
    let spread = |t: u8, x: &[f32]| -> Vec<f32> {
        let near = |u: &Unit| u.pos.tier == t && rule.keep(u) && u.rank_value() < CUT_P && counts(u);
        let mut near: Vec<f32> = real.iter().enumerate().filter(|(_, u)| near(u)).map(|(i, u)| x[key(i, u)]).filter(|v| !v.is_nan()).collect();
        near.sort_unstable_by(f32::total_cmp);
        let g = (near.len() / PER_CLASS).clamp(1, CLASSES);
        let mut knots: Vec<f32> = (0..g).map(|c| sorted_quantile(&near, (c as f64 + 0.5) / g as f64)).filter(|v| !v.is_nan()).collect();
        knots.dedup();
        knots
    };
    let last = real.iter().map(|u| u.pos.tier).max().unwrap_or(0);
    let knots: Vec<[Vec<f32>; 2]> = (0..=last).map(|t| std::array::from_fn(|f| spread(t, &x[f]))).collect();
    let put = |v: &mut [Unit], f: usize| v.iter_mut().enumerate().for_each(|(i, u)| u.pos.at[f] = knots.get(u.pos.tier as usize).map_or(f32::NAN, |k| place(&k[f], x[f][key(i, u)])));
    (0..2).for_each(|f| put(real, f));
    // a null set is placed by the fold that does not hold it
    let mut sets: Vec<(usize, &mut Vec<Unit>)> = null.iter_mut().enumerate().collect();
    he_par::for_each_mut(&mut sets, |(j, v)| put(v, 1 - *j % 2));
}

/// Both steps: every unit its place by its stability. A unit is the same in every set by its `Unit::id`, or by its index when the ids are
/// not set (sets of one length). Permutations that are not `even` (`Curve::even`) and come without `kappa`, fewer than `MIN_SETS` usable
/// ones, or sets that cannot be matched: no places, so every reading is the marginal one.
pub fn stratify(real: &mut [Unit], null: &mut [Vec<Unit>], rule: Rule, even: bool, kappa: &[f64], st: Stability, counts: impl Fn(&Unit) -> bool) {
    if (!even && kappa.is_empty()) || real.first().is_none_or(|u| u.id == crate::locate::NONE && null.iter().any(|v| v.len() != real.len())) {
        return;
    }
    let ids = std::iter::once(&*real).chain(null.iter().map(|v| v.as_slice())).flat_map(|v| v.iter().enumerate().map(|(i, u)| key(i, u) + 1)).max().unwrap_or(0);
    if let Some(x) = stability(real, null, kappa, ids, st) {
        place_units(&x, real, null, rule, counts);
    }
}

/// the two knots a place reads and the weight of the upper one, of `g` knots
fn between(pos: f32, g: usize) -> (usize, usize, f64) {
    let p = (pos as f64).clamp(0.0, (g - 1) as f64);
    let lo = (p as usize).min(g.saturating_sub(2));
    (lo, (lo + 1).min(g - 1), p - lo as f64)
}

/// The curves of the knots of either fold (per knot the lfdr of every score bin, before the limit at 1): real units against the null units placed by that fold,
/// the sets of weight `w`, `bin` the score bin of a unit the curve counts.
pub(crate) fn knots(real: &[Unit], null: &[Vec<Unit>], w: &[f64], nb: usize, bin: impl Fn(&Unit) -> Option<usize> + Sync) -> [Vec<Vec<f64>>; 2] {
    let all_w: f64 = w.iter().sum();
    let rho = reliability(real, |u| bin(u).is_some() && u.rank_value() < CUT_P);
    std::array::from_fn(|f| {
        let top = real.iter().map(|u| u.pos.at[f]).filter(|p| !p.is_nan()).fold(f32::NAN, f32::max);
        if top.is_nan() {
            return Vec::new();
        }
        let g = top.ceil() as usize + 1;
        let hist = |v: &[Unit]| {
            let mut h = vec![vec![0f64; nb]; g];
            for u in v.iter().filter(|u| !u.pos.at[f].is_nan()) {
                let Some(b) = bin(u) else { continue };
                let (lo, hi, t) = between(u.pos.at[f], g);
                h[lo][b] += 1.0 - t;
                h[hi][b] += t;
            }
            h
        };
        let r = hist(real);
        let mut n = vec![vec![0f64; nb]; g];
        // the sets this fold reads stand for all of them
        let own: f64 = null.iter().zip(w).skip(1 - f).step_by(2).map(|x| x.1).sum();
        let sets: Vec<(&Vec<Unit>, f64)> = null.iter().zip(w).skip(1 - f).step_by(2).map(|(v, &wv)| (v, wv * all_w / own)).collect();
        for (h, (_, wt)) in he_par::map(&sets, |(v, _)| hist(v)).iter().zip(&sets) {
            n.iter_mut().flatten().zip(h.iter().flatten()).for_each(|(a, x)| *a += wt * x);
        }
        let pool = |h: &[Vec<f64>]| -> Vec<f64> { (0..nb).map(|b| h.iter().map(|x| x[b]).sum()).collect() };
        let (rp, np) = (pool(&r), pool(&n));
        let k = SHRINK / rp.iter().sum::<f64>().max(1.0);
        let add = |a: &[f64], p: &[f64]| -> Vec<f64> { a.iter().zip(p).map(|(a, p)| a + k * p).collect() };
        let flat = crate::posterior::steps(&rp, &np);
        r.iter().zip(&n).map(|(r, n)| crate::posterior::steps(&add(r, &rp), &add(n, &np)).iter().zip(&flat).map(|(k, m)| rho * k + (1.0 - rho) * m).collect()).collect()
    })
}

/// How far the stability can be trusted: the rank correlation of the two folds' places over the real units `near` holds, in [0, 1].
/// Few permutations give a noisy median, the folds then disagree and the knots' curves are drawn to the fold's curve of all units.
fn reliability(real: &[Unit], near: impl Fn(&Unit) -> bool) -> f64 {
    let (a, b): (Vec<f64>, Vec<f64>) = real.iter().filter(|u| u.pos.at.iter().all(|x| !x.is_nan()) && near(u)).map(|u| (u.pos.at[0] as f64, u.pos.at[1] as f64)).unzip();
    if a.len() < PER_CLASS {
        return 0.0;
    }
    let (ra, rb) = (ranks(&a), ranks(&b));
    let m = (a.len() as f64 + 1.0) / 2.0;
    let (mut sab, mut saa, mut sbb) = (0.0, 0.0, 0.0);
    ra.iter().zip(&rb).for_each(|(x, y)| {
        let (x, y) = (x - m, y - m);
        sab += x * y;
        saa += x * x;
        sbb += y * y;
    });
    let r = sab / (saa * sbb).sqrt();
    if r.is_finite() { r.clamp(0.0, 1.0) } else { 0.0 }
}

/// ranks from 1, ties sharing their mean rank
fn ranks(v: &[f64]) -> Vec<f64> {
    let mut o: Vec<usize> = (0..v.len()).collect();
    o.sort_unstable_by(|&i, &j| v[i].total_cmp(&v[j]));
    let mut r = vec![0.0; v.len()];
    let mut i = 0;
    while i < o.len() {
        let j = i + o[i..].iter().take_while(|&&k| v[k] == v[o[i]]).count();
        let mean = (i + j + 1) as f64 / 2.0;
        o[i..j].iter().for_each(|&k| r[k] = mean);
        i = j;
    }
    r
}

/// The lfdr of score bin `b` at a place: between its knots, the mean of the folds that place the unit; None without one.
pub(crate) fn read(knots: &[Vec<Vec<f64>>; 2], b: usize, pos: Pos) -> Option<f64> {
    read_by(knots, b, pos, |x| if x > 1.0 { 1.0 } else { x })
}

/// `read` of the curves before their limit at 1
pub(crate) fn read_open(knots: &[Vec<Vec<f64>>; 2], b: usize, pos: Pos) -> Option<f64> {
    read_by(knots, b, pos, |x| x)
}

fn read_by(knots: &[Vec<Vec<f64>>; 2], b: usize, pos: Pos, f: impl Fn(f64) -> f64) -> Option<f64> {
    let (mut s, mut n) = (0.0, 0.0);
    for (k, p) in knots.iter().zip(pos.at).filter(|(k, p)| !k.is_empty() && !p.is_nan()) {
        let (lo, hi, t) = between(p, k.len());
        s += (1.0 - t) * f(k[lo][b]) + t * f(k[hi][b]);
        n += 1.0;
    }
    (n > 0.0).then(|| s / n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Lfdr;

    /// 2000 quiet units and 200 whose permuted p are small too; the real labels: 100 quiet and 100 unstable units at p = 1e-4
    #[test]
    fn an_unstable_unit_ranks_below_a_quiet_one_of_the_same_p() {
        let u = |p: f64| Unit::new(p, p, 0.5, 0.0, 0.0);
        let flat = |i: usize, j: usize| ((i * 7919 + j * 104_729) % 9973) as f64 / 9973.0 + 1e-5;
        let p_null = |i: usize, j: usize| if i < 2000 { flat(i, j) } else { flat(i, j) * if (i + j / 2) % 2 == 0 { 1e-4 } else { 1e-2 } };
        let mut real: Vec<Unit> = (0..2200).map(|i| u(if i < 100 || i >= 2100 { 1e-4 } else { p_null(i, 99) })).collect();
        let mut null: Vec<Vec<Unit>> = (0..20).map(|j| (0..2200).map(|i| u(p_null(i, j))).collect()).collect();
        let marginal = Lfdr::of(&real, &null, Rule::Own).unwrap();
        assert_eq!(marginal.of_unit(&real[0]), marginal.at(1e-4));
        stratify(&mut real, &mut null, Rule::Own, false, &[], Stability::default(), |_| true);
        assert!(real[0].pos.at[0].is_nan());
        stratify(&mut real, &mut null, Rule::Own, true, &[], Stability::default(), |_| true);
        let l = Lfdr::of(&real, &null, Rule::Own).unwrap();
        assert_eq!(l.at(1e-4), marginal.at(1e-4));
        let (quiet, unstable) = (l.of_unit(&real[0]), l.of_unit(&real[2150]));
        // drawn to the family curve by the folds' agreement (rho), the order stays
        assert!(quiet < 0.6 * unstable, "{quiet} {unstable}");
        // a permuted unit is read on one fold only
        assert!(null[0][0].pos.at[0].is_nan() && !null[0][0].pos.at[1].is_nan());
    }

    #[test]
    fn places() {
        assert_eq!(place(&[1.0, 2.0, 4.0], 3.0), 1.5);
        assert_eq!((place(&[1.0, 2.0], 0.0), place(&[1.0, 2.0], 9.0)), (0.0, 1.0));
        assert_eq!(quantile(&mut [3.0, f32::NAN, 1.0], 0.5), 2.0);
    }
}
