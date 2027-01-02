//! The posterior of every unit from the permutations of its curve: the local false discovery rate of its score.
//! A curve holds the units of one rule for the real labels and for every permutation (the label sets under which every call is false).
//! In a bin of the score (-log10 of the raw p, of the view's q without one; bins of `NLP_BIN`), the mean permuted count against the real
//! count is the share of the real units there that the noise alone gives: lfdr = mean permuted / real. The ratio is taken over runs of bins
//! that hold at least one real unit, made non-decreasing towards the larger p (pool adjacent violators, weighted by the real counts) and
//! kept <= 1 (`open`: before that limit); P(real) = 1 - lfdr. The mean lfdr of the units above a cut-off is the curve's own estimate there (`fdr_est` of the raw-p
//! curve); the lfdr of one unit is what that unit alone carries.
//! The units are all the tested ones (`Rule::All`), never those past a |dPSI| limit: the real labels pass a limit more often than the
//! permuted ones, so the two sides would not be the same units, and the units below the limit would read a curve they are not in. The
//! effect is read once, by the call rule. The share of nulls is taken as 1: the posterior is conservative, like the curve.
//! The ratio is then f0 / f, and goes past 1: where no unit is real it is 1 / (the share of nulls), its level at the largest p (`top`).
//! ratio / top = the posterior with the share of nulls read from the curve. A unit between 1 and `top` still carries some evidence, which
//! the limit at 1 hides; both are kept (`Lfdr::open`) for a reading that adds the evidence of another data set.
use crate::cond::{self, Pos};
use crate::{nlp_bin, Rule, Unit, NLP_BIN, NLP_BINS};

/// The local fdr of every score bin (index = `nlp_bin`); NaN where the curve has no unit.
#[derive(Clone, Debug, Default)]
pub struct Lfdr {
    pub bins: Vec<f64>,
    /// `bins` before the limit at 1
    pub raw: Vec<f64>,
    /// per bin: real units, mean permuted units (the table `<label>_lfdr`)
    pub real: Vec<u32>,
    pub null: Vec<f64>,
    /// the last bin (p at or below 10^-(top x NLP_BIN) share it); 0 = `NLP_BINS`
    pub top: u32,
    /// [clfdr] per fold and knot of the stability the lfdr of every bin before the limit at 1 (`crate::cond`); empty without placed units
    pub knots: [Vec<Vec<f64>>; 2],
    /// [clfdr] a family in tiers (`Pos::tier`): the curves of each tier from its units alone, real and permuted, and `knots` empty; None: a
    /// tier without real units. Empty: one family
    pub tiers: Vec<Option<Lfdr>>,
}

/// `nlp_bin` with its last bin at `top`
fn bin_to(p: f64, top: u32) -> u32 {
    if top == NLP_BINS {
        return nlp_bin(p);
    }
    if p >= 1.0 {
        return 0;
    }
    if p <= 0.0 {
        return top;
    }
    ((-p.log10() / NLP_BIN).floor() as i64).clamp(0, top as i64) as u32
}

/// The lfdr of every bin, before the limit at 1, from its real (`r`) and expected null (`n`) units: see `Lfdr::from_counts`.
pub(crate) fn steps(r: &[f64], n: &[f64]) -> Vec<f64> {
    let nb = r.len();
    // runs of bins from the most significant down, each closed once it holds a real unit; the permuted units beyond the last real one
    // join the last run
    let mut runs: Vec<(usize, usize, f64, f64)> = Vec::new(); // (most significant bin, least significant bin, real, null)
    let (mut hi, mut rr, mut nn) = (nb - 1, 0f64, 0f64);
    for b in (0..nb).rev() {
        rr += r[b];
        nn += n[b];
        if rr > 0.0 {
            runs.push((hi, b, rr, nn));
            (rr, nn) = (0.0, 0.0);
            hi = b.saturating_sub(1);
        }
    }
    if let Some(last) = runs.last_mut() {
        last.3 += nn;
        last.1 = 0;
    }
    // pool adjacent violators: non-decreasing from the most significant run on, weights = real counts
    let mut blocks: Vec<(f64, f64, usize)> = Vec::new(); // (weighted sum, weight, runs)
    for &(_, _, rr, nn) in &runs {
        blocks.push((nn, rr, 1));
        while blocks.len() > 1 {
            let k = blocks.len();
            if blocks[k - 2].0 / blocks[k - 2].1 > blocks[k - 1].0 / blocks[k - 1].1 {
                let b = blocks.pop().expect("a block");
                let a = blocks.last_mut().expect("a block");
                (a.0, a.1, a.2) = (a.0 + b.0, a.1 + b.1, a.2 + b.2);
            } else {
                break;
            }
        }
    }
    let mut bins = vec![f64::NAN; nb];
    let mut k = 0;
    for (s, w, c) in blocks {
        let v = s / w;
        for &(hi, lo, _, _) in &runs[k..k + c] {
            for x in &mut bins[lo..=hi] {
                *x = v;
            }
        }
        k += c;
    }
    bins
}

impl Lfdr {
    /// From the units of `rule` of the real labels and of every permutation (None without units or permutations).
    pub fn of(real: &[Unit], null: &[Vec<Unit>], rule: Rule) -> Option<Lfdr> {
        let w = vec![1.0 / null.len().max(1) as f64; null.len()];
        Self::of_weighted(real, null, &w, rule)
    }

    /// `of` with a weight per null set instead of 1 / sets: the null sets of a leave-one-out (every reference sample in
    /// turn the one tested) test other numbers of units than the real one, so each set is scaled to the real units (weight = real units
    /// / its units / sets)
    pub fn of_weighted(real: &[Unit], null: &[Vec<Unit>], w: &[f64], rule: Rule) -> Option<Lfdr> {
        Self::of_weighted_to(real, null, w, rule, NLP_BINS)
    }

    /// `of_weighted` with the score bins up to -log10 p = `max_nlp` instead of 20: a test of one sample against a reference
    /// reads its far tail, where a few units of the target lie beyond everything the stand-ins show (p far below 1e-20).
    pub fn of_weighted_tail(real: &[Unit], null: &[Vec<Unit>], w: &[f64], rule: Rule, max_nlp: f64) -> Option<Lfdr> {
        Self::of_weighted_to(real, null, w, rule, ((max_nlp / NLP_BIN).round() as u32).max(NLP_BINS))
    }

    fn of_weighted_to(real: &[Unit], null: &[Vec<Unit>], w: &[f64], rule: Rule, top: u32) -> Option<Lfdr> {
        let nb = top as usize + 1;
        let nlp_bin = |p: f64| bin_to(p, top);
        let score = |u: &Unit| u.rank_value();
        let mut r = vec![0u32; nb];
        let mut n = vec![0f64; nb];
        for u in real.iter().filter(|u| rule.keep(u) && score(u).is_finite()) {
            r[nlp_bin(score(u)) as usize] += 1;
        }
        if null.is_empty() || r.iter().all(|&x| x == 0) {
            return None;
        }
        let hist = he_par::map(null, |v| {
            let mut h = vec![0u32; nb];
            v.iter().filter(|u| rule.keep(u) && score(u).is_finite()).for_each(|u| h[nlp_bin(score(u)) as usize] += 1);
            h
        });
        for (h, &wv) in hist.iter().zip(w) {
            n.iter_mut().zip(h).for_each(|(a, &c)| *a += wv * c as f64);
        }
        let all = Self::from_counts(r, n, top)?;
        let last = real.iter().map(|u| u.pos.tier).max().unwrap_or(0);
        if last > 0 {
            let of = |v: &[Unit], t: u8| -> Vec<Unit> { v.iter().filter(|u| u.pos.tier == t).map(|u| u.tier(0)).collect() };
            let tiers = (0..=last).map(|t| Self::of_weighted_to(&of(real, t), &he_par::map(null, |v| of(v, t)), w, rule, top)).collect();
            return Some(Lfdr { tiers, ..all });
        }
        let knots = cond::knots(real, null, w, nb, |u| (rule.keep(u) && score(u).is_finite()).then(|| nlp_bin(score(u)) as usize));
        Some(Lfdr { knots, ..all })
    }

    /// the curves of the tier of `pos`, and `pos` in them
    fn tier(&self, pos: Pos) -> Option<(&Lfdr, Pos)> {
        self.tiers.get(pos.tier as usize)?.as_ref().map(|l| (l, Pos { tier: 0, ..pos }))
    }

    /// `of` from score histograms: real units per bin (`crate::nlp_bin` of their p, `NLP_BINS` + 1 bins) and the null units expected
    /// per bin (the permutations' counts over their number): for tests of millions of units, whose permutations are counted as they
    /// are made rather than kept
    pub fn of_hist(real: Vec<u32>, null: Vec<f64>) -> Option<Lfdr> {
        Self::from_counts(real, null, NLP_BINS)
    }

    /// The posterior from the real units per score bin (`r`) and the null units expected there (`n`), bins up to `top`: runs of bins
    /// from the most significant down, each closed once it holds a real unit, the ratio pooled to be non-decreasing towards the larger p
    /// and kept <= 1. Shared by the permutation posterior and the empirical null (`crate::empirical`).
    pub(crate) fn from_counts(r: Vec<u32>, n: Vec<f64>, top: u32) -> Option<Lfdr> {
        if r.iter().all(|&x| x == 0) {
            return None;
        }
        let raw = steps(&r.iter().map(|&x| x as f64).collect::<Vec<_>>(), &n);
        let bins = raw.iter().map(|&x| if x > 1.0 { 1.0 } else { x }).collect();
        Some(Lfdr { bins, raw, real: r, null: n, top, knots: Default::default(), tiers: Vec::new() })
    }

    /// the local fdr of a unit of score `s` (raw p; the view's q without one); NaN when `s` is not finite
    pub fn at(&self, s: f64) -> f64 {
        if !s.is_finite() {
            return f64::NAN;
        }
        self.bins.get(self.bin(s)).copied().unwrap_or(f64::NAN)
    }

    fn bin(&self, s: f64) -> usize {
        bin_to(s, if self.top == 0 { NLP_BINS } else { self.top }) as usize
    }

    /// [clfdr] the local fdr at score `s` given the unit's stability (`pos`, `crate::cond`); the marginal one (`at`) without it
    pub fn cond(&self, s: f64, pos: Pos) -> f64 {
        if !s.is_finite() {
            return f64::NAN;
        }
        if let Some((l, pos)) = self.tier(pos) {
            return l.cond(s, pos);
        }
        cond::read(&self.knots, self.bin(s), pos).unwrap_or_else(|| self.at(s))
    }

    /// [clfdr] `cond` before the limit at 1, and its level where no unit is real (the largest p)
    pub fn open(&self, s: f64, pos: Pos) -> [f64; 2] {
        if !s.is_finite() {
            return [f64::NAN; 2];
        }
        if let Some((l, pos)) = self.tier(pos) {
            return l.open(s, pos);
        }
        let at = |b: usize| cond::read_open(&self.knots, b, pos).unwrap_or_else(|| self.raw.get(b).copied().unwrap_or(f64::NAN));
        [at(self.bin(s)), at(0)]
    }

    /// [clfdr] `cond` of a unit
    pub fn of_unit(&self, u: &Unit) -> f64 {
        self.cond(u.rank_value(), u.pos)
    }

    /// `<label>_lfdr` rows: (lower edge of the bin in -log10 p, real units, mean permuted units, lfdr, real units at or above the bin,
    /// mean lfdr of them) for the bins with a unit
    pub fn rows(&self) -> Vec<(f64, u32, f64, f64, u64, f64)> {
        let mut out = Vec::new();
        let (mut calls, mut sum) = (0u64, 0f64);
        for b in (0..self.bins.len()).rev() {
            if self.real[b] == 0 && self.null[b] == 0.0 {
                continue;
            }
            calls += self.real[b] as u64;
            sum += self.real[b] as f64 * self.bins[b];
            out.push((b as f64 * NLP_BIN, self.real[b], self.null[b], self.bins[b], calls, if calls > 0 { sum / calls as f64 } else { f64::NAN }));
        }
        out.reverse();
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(p: f64) -> Unit {
        Unit::new(p, p, 0.5, f64::NAN, 0.1)
    }

    #[test]
    fn posterior_from_permutations() {
        // real: 10 units at p = 1e-6 (no permuted unit there), 10 at p = 0.01 (5 permuted on average), 10 at p = 0.5 (10 permuted)
        let real: Vec<Unit> = [1e-6; 10].iter().chain(&[0.01; 10]).chain(&[0.5; 10]).map(|&p| u(p)).collect();
        let perm = |k: usize| -> Vec<Unit> { [0.01].repeat(k).iter().chain(&[0.5; 10]).map(|&p| u(p)).collect() };
        let null = vec![perm(4), perm(6)];
        let l = Lfdr::of(&real, &null, Rule::Own).unwrap();
        assert_eq!(l.at(1e-6), 0.0);
        assert!((l.at(0.01) - 0.5).abs() < 1e-12);
        assert!((l.at(0.5) - 1.0).abs() < 1e-12);
        // non-decreasing towards the larger p even where the raw ratio is not
        let real2: Vec<Unit> = [1e-6; 2].iter().chain(&[1e-3; 10]).map(|&p| u(p)).collect();
        let null2 = vec![vec![u(1e-6)], vec![u(1e-6)]];
        let l2 = Lfdr::of(&real2, &null2, Rule::Own).unwrap();
        assert!(l2.at(1e-6) <= l2.at(1e-3) + 1e-12);
        assert!((l2.at(1e-6) - 1.0 / 12.0).abs() < 1e-12, "{}", l2.at(1e-6));
        // the mean lfdr of the calls above a cut-off is the permuted / real count there
        let rows = l.rows();
        let top = rows.iter().find(|r| (r.0 - 2.0).abs() < 1e-9).unwrap();
        assert_eq!(top.4, 20);
        assert!((top.5 - 0.25).abs() < 1e-12);
        assert!(Lfdr::of(&real, &[], Rule::Own).is_none());
    }

    #[test]
    fn the_far_tail_is_read_with_a_wider_range() {
        // the target: one unit at 1e-90 and 20 at 1e-3; the stand-ins: one unit each at 1e-70 and 20 at 1e-3
        let real: Vec<Unit> = [1e-90].iter().chain(&[1e-3; 20]).map(|&p| u(p)).collect();
        let null: Vec<Vec<Unit>> = (0..2).map(|_| [1e-70].iter().chain(&[1e-3; 20]).map(|&p| u(p)).collect()).collect();
        let w = vec![0.5, 0.5];
        // capped at 1e-20 both lie in the last bin: the stand-ins' unit is as strong as the target's
        assert!((Lfdr::of_weighted(&real, &null, &w, Rule::Own).unwrap().at(1e-90) - 1.0).abs() < 1e-12);
        // read to 1e-300 the target's unit lies beyond every stand-in
        let t = Lfdr::of_weighted_tail(&real, &null, &w, Rule::Own, 300.0).unwrap();
        assert_eq!(t.at(1e-90), 0.0);
        assert!(t.at(1e-70).is_finite());
    }
}
