//! The samples' 3' bias taken out of per-feature values (exon units, genes): the shared estimate.
//!
//! Every sample has a position-model slope `a` (log2 coverage from the 5' to the 3' end of the transcripts; degraded or 3'-biased
//! libraries have a large one). A feature whose measured value follows `a` carries a technical shift: when two groups differ in their
//! slopes it reads as a change between them, and a label permutation cannot show it (the bias travels with the samples).
//!
//! Per feature: weighted least squares of its value y (exon: the empirical logit; gene: the log count over the size factor) on `a`
//! inside the design groups (each group its own mean, so a difference between the groups is never taken for bias), weights = the
//! inverse sampling variance of y, quasi-likelihood scale with floor 1 -> slope b and its standard error se. The slopes of all
//! features are shrunk to 0 by their precision: normal prior N(0, tau^2), tau^2 by marginal maximum likelihood over the features
//! (each weighs by its precision, so the many shallow ones do not drown the deep ones), b~ = b tau^2 / (tau^2 + se^2). With a feature
//! covariate x (genes: log10 of the exonic length, the bias of degraded libraries is smooth in the length) the prior is centred on
//! the trend m(x) of the slopes (precision-weighted means in 20 bins of x, linear between them) and b~ = m(x) + (b - m(x)) f: genes
//! of one length share their information instead of each being shrunk to 0 alone. Few samples,
//! slopes that hardly differ inside the groups, or values that do not follow them give b~ near 0 or tau^2 = 0: nothing is changed.
//! The feature's value in sample s is then moved by -b~ (a_s - mean of a in its group): only the part of the bias that differs
//! between samples of one group is taken out, so neither the fit nor the fix can remove a difference between the groups.

/// slope and standard error of one feature (NaN when it cannot be estimated); `w[s] = 0` leaves sample s out
pub fn slope(y: &[f64], w: &[f64], a: &[f64], group: &[usize], ng: usize) -> (f64, f64) {
    let ns = y.len();
    let (mut sw, mut sa, mut sy) = (vec![0.0; ng], vec![0.0; ng], vec![0.0; ng]);
    for s in 0..ns {
        let g = group[s];
        sw[g] += w[s];
        sa[g] += w[s] * a[s];
        sy[g] += w[s] * y[s];
    }
    let (mut sxx, mut sxy) = (0.0, 0.0);
    for s in 0..ns {
        let g = group[s];
        if w[s] > 0.0 {
            let (da, dy) = (a[s] - sa[g] / sw[g], y[s] - sy[g] / sw[g]);
            sxx += w[s] * da * da;
            sxy += w[s] * da * dy;
        }
    }
    let used = w.iter().filter(|&&x| x > 0.0).count();
    let groups = sw.iter().filter(|&&x| x > 0.0).count();
    if used < groups + 3 || sxx <= 1e-12 {
        return (f64::NAN, f64::NAN);
    }
    let b = sxy / sxx;
    let mut rss = 0.0;
    for s in 0..ns {
        let g = group[s];
        if w[s] > 0.0 {
            let r = (y[s] - sy[g] / sw[g]) - b * (a[s] - sa[g] / sw[g]);
            rss += w[s] * r * r;
        }
    }
    let scale = (rss / (used - groups - 1) as f64).max(1.0);
    (b, (scale / sxx).sqrt())
}

/// Prior variance of the slopes: marginal maximum likelihood of tau^2 under b ~ N(0, tau^2 + se^2); golden section on log tau^2,
/// 0 when the likelihood is best there.
pub fn prior_var(fits: &[(f64, f64)]) -> f64 {
    let ok: Vec<&(f64, f64)> = fits.iter().filter(|x| x.0.is_finite() && x.1.is_finite()).collect();
    if ok.is_empty() {
        return 0.0;
    }
    let nll = |t2: f64| -> f64 {
        ok.iter()
            .map(|&&(b, se)| {
                let v = t2 + se * se;
                v.ln() + b * b / v
            })
            .sum()
    };
    let (mut lo, mut hi) = (-20.0f64, 10.0f64);
    let g = (5f64.sqrt() - 1.0) / 2.0;
    for _ in 0..80 {
        let (x1, x2) = (hi - g * (hi - lo), lo + g * (hi - lo));
        if nll(x1.exp()) < nll(x2.exp()) {
            hi = x2;
        } else {
            lo = x1;
        }
    }
    let t2 = ((lo + hi) / 2.0).exp();
    if nll(t2) < nll(0.0) {
        t2
    } else {
        0.0
    }
}

/// The shrunk slopes of every feature (0 where none) and a line for the log.
pub struct Shrunk {
    pub b: Vec<f64>,
    pub note: String,
}

fn sd(v: &[f64]) -> f64 {
    let n = v.len() as f64;
    let m = v.iter().sum::<f64>() / n;
    (v.iter().map(|x| (x - m).powi(2)).sum::<f64>() / (n - 1.0).max(1.0)).sqrt()
}

/// Trend of the slopes on the covariate: (bin centre, precision-weighted mean) of 20 equal-count bins, weights 1 / (tau2 + se^2)
fn trend(fits: &[(f64, f64)], x: &[f64], tau2: f64) -> Vec<(f64, f64)> {
    let mut ix: Vec<usize> = (0..fits.len()).filter(|&i| fits[i].0.is_finite() && fits[i].1.is_finite() && x[i].is_finite()).collect();
    ix.sort_by(|&p, &q| x[p].total_cmp(&x[q]));
    let nb = (ix.len() / 200).clamp(1, 20);
    (0..nb)
        .filter_map(|k| {
            let s = &ix[k * ix.len() / nb..(k + 1) * ix.len() / nb];
            let w: Vec<f64> = s.iter().map(|&i| 1.0 / (tau2 + fits[i].1 * fits[i].1)).collect();
            let sw: f64 = w.iter().sum();
            (sw > 0.0).then(|| (s.iter().map(|&i| x[i]).sum::<f64>() / s.len() as f64, s.iter().zip(&w).map(|(&i, w)| w * fits[i].0).sum::<f64>() / sw))
        })
        .collect()
}

fn at(t: &[(f64, f64)], v: f64) -> f64 {
    if t.is_empty() || !v.is_finite() {
        return 0.0;
    }
    if v <= t[0].0 {
        return t[0].1;
    }
    for w in t.windows(2) {
        if v <= w[1].0 {
            let f = (v - w[0].0) / (w[1].0 - w[0].0).max(1e-12);
            return w[0].1 + f * (w[1].1 - w[0].1);
        }
    }
    t.last().unwrap().1
}

/// From the per-feature fits (`slope`): the shrunk slopes, towards 0 (`x` None) or towards their trend on the covariate `x`. `what`
/// names the features in the note.
pub fn shrink(fits: &[(f64, f64)], a: &[f64], group: &[usize], x: Option<&[f64]>, what: &str) -> Shrunk {
    let ns = a.len();
    let within: Vec<f64> = (0..ns)
        .map(|s| {
            let m: Vec<f64> = (0..ns).filter(|&t| group[t] == group[s]).map(|t| a[t]).collect();
            a[s] - m.iter().sum::<f64>() / m.len() as f64
        })
        .collect();
    let (sd_all, sd_in) = (sd(a), sd(&within));
    let n_fit = fits.iter().filter(|x| x.0.is_finite() && x.1.is_finite()).count();
    let none = |why: String| Shrunk { b: vec![0.0; fits.len()], note: format!("3' bias fix of the {what}: none ({why}; slope a sd {sd_all:.3}, inside the groups {sd_in:.3})") };
    if n_fit == 0 || sd_in <= 1e-9 {
        return none(format!("{n_fit} {what} with a slope"));
    }
    // the prior mean: 0, or the trend on the covariate (estimated with the prior variance, a few rounds)
    let (mut tau2, mut tr) = (prior_var(fits), Vec::new());
    if let Some(x) = x {
        for _ in 0..4 {
            tr = trend(fits, x, tau2);
            let res: Vec<(f64, f64)> = fits.iter().enumerate().map(|(i, &(b, se))| (b - at(&tr, x[i]), se)).collect();
            tau2 = prior_var(&res);
        }
    }
    let mean = |i: usize| x.map_or(0.0, |x| at(&tr, x[i]));
    let trend_moves = x.is_some() && tr.iter().any(|t| (t.1 * sd_all).abs() > 0.02);
    if tau2 <= 0.0 && !trend_moves {
        return none(format!("the slopes of the {n_fit} {what} on a are within their noise"));
    }
    let mut shrink: Vec<f64> = Vec::with_capacity(n_fit);
    let mut moved = 0usize;
    let b: Vec<f64> = fits
        .iter()
        .enumerate()
        .map(|(i, &(b, se))| {
            if !(b.is_finite() && se.is_finite()) {
                return 0.0;
            }
            let f = if tau2 > 0.0 { tau2 / (tau2 + se * se) } else { 0.0 };
            shrink.push(f);
            let m = mean(i);
            let bt = m + (b - m) * f;
            if (bt * sd_all).abs() > 0.1 {
                moved += 1;
            }
            bt
        })
        .collect();
    shrink.sort_by(|x, y| x.total_cmp(y));
    let trend_text = if tr.is_empty() { String::new() } else { format!(", prior mean along the covariate {:+.3} .. {:+.3}", tr.first().unwrap().1, tr.last().unwrap().1) };
    let note = format!(
        "3' bias fix of the {what}: slope a sd {sd_all:.3} (inside the groups {sd_in:.3}), {n_fit} {what} fitted{trend_text}, prior sd of their slopes {:.3}, median shrinkage factor {:.2}, {moved} moved by more than 0.1 (log scale) per sd of a",
        tau2.sqrt(),
        shrink[shrink.len() / 2]
    );
    Shrunk { b, note }
}

/// Design group of every sample as 0..: `of[s]` = its group, None = a group of its own
pub fn group_ids(of: &[Option<usize>]) -> Vec<usize> {
    let mut map: Vec<(usize, usize)> = Vec::new();
    let mut next = 0;
    of.iter()
        .map(|g| match g {
            Some(g) => match map.iter().find(|x| x.0 == *g) {
                Some(x) => x.1,
                None => {
                    map.push((*g, next));
                    next += 1;
                    next - 1
                }
            },
            None => {
                next += 1;
                next - 1
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slope_inside_groups_ignores_the_group_difference() {
        // two groups differ in the value and in a, but inside each group the value does not follow a: no slope
        let a = [0.0, 0.1, 0.2, 0.3, 2.0, 2.1, 2.2, 2.3];
        let group = [0, 0, 0, 0, 1, 1, 1, 1];
        let w = [100.0; 8];
        let y: Vec<f64> = (0..8).map(|s| if s < 4 { -1.0 + 0.01 * (s % 2) as f64 } else { 0.5 + 0.01 * (s % 2) as f64 }).collect();
        let (b, se) = slope(&y, &w, &a, &group, 2);
        assert!(b.abs() < 2.0 * se, "{} {}", b, se);
        // inside the groups the value follows a: a clear slope
        let y: Vec<f64> = (0..8).map(|s| 3.0 * (a[s] - [0.15, 2.15][group[s]]) + [0.0, 1.0][group[s]]).collect();
        let (b, se) = slope(&y, &w, &a, &group, 2);
        assert!((b - 3.0).abs() < 1e-9 && se < 0.5, "{} {}", b, se);
    }

    #[test]
    fn no_signal_no_shift() {
        // slopes that are pure noise: tau^2 = 0, every shrunk slope 0
        let fits: Vec<(f64, f64)> = (0..400).map(|i| (((i * 37 % 101) as f64 / 101.0 - 0.5) * 0.2, 1.0)).collect();
        assert_eq!(prior_var(&fits), 0.0);
        let a = [0.0, 1.0, 2.0, 3.0];
        let s = shrink(&fits, &a, &[0, 0, 1, 1], None, "units");
        assert!(s.b.iter().all(|&b| b == 0.0));
        // a real spread of slopes: tau^2 > 0
        let fits: Vec<(f64, f64)> = (0..400).map(|i| (if i % 2 == 0 { 2.0 } else { -2.0 }, 0.3)).collect();
        assert!(prior_var(&fits) > 1.0);
    }

    #[test]
    fn trend_prior_follows_the_covariate() {
        // noisy slopes whose mean grows with the covariate: the shrunk slopes follow the trend, not 0
        let x: Vec<f64> = (0..2000).map(|i| i as f64 / 2000.0).collect();
        let fits: Vec<(f64, f64)> = x.iter().enumerate().map(|(i, &v)| (v + if i % 2 == 0 { 0.8 } else { -0.8 }, 1.0)).collect();
        let a = [0.0, 1.0, 2.0, 3.0];
        let s = shrink(&fits, &a, &[0, 0, 1, 1], Some(&x), "genes");
        let (lo, hi) = (s.b[..200].iter().sum::<f64>() / 200.0, s.b[1800..].iter().sum::<f64>() / 200.0);
        assert!(lo < 0.2 && hi > 0.8, "{} {}", lo, hi);
    }

    #[test]
    fn groups_number_in_order() {
        assert_eq!(group_ids(&[Some(5), Some(5), None, Some(2), Some(5)]), vec![0, 0, 1, 2, 0]);
    }
}

// ------------------------------------------------------------------------------------------------
// the per-sample position shape of the coverage

/// [SPEC_SEG §8.3] Per-sample position bias of the coverage along the transcript, one shape per sample for every gene: a continuous
/// two-piece line in the transcript position t (0 = 5', 1 = 3'), f_s(t) = a_s t + c_s max(0, t - b), log2 against the mean of all
/// samples. One turning point b, shared by the samples (it comes from the library protocol: 10x 3' tag libraries rise towards the
/// poly(A) end and fall in the last stretch; a whole-transcript library with degradation is a plain line, c = 0 within noise).
/// The free constant of each sample (its depth) is left out: only differences of f between two positions are used.
#[derive(Clone, Debug, Default)]
pub struct PosShape {
    pub b: f64,
    /// [sample] (a, c)
    pub beta: Vec<(f64, f64)>,
    /// genes in the fit
    pub n_genes: usize,
    /// residual sum of squares around the gene means: no shape, one line (best b, c = 0), the fitted shape
    pub sse: (f64, f64, f64),
}

impl PosShape {
    pub fn f(&self, s: usize, t: f64) -> f64 {
        let (a, c) = self.beta.get(s).copied().unwrap_or((0.0, 0.0));
        a * t + c * (t - self.b).max(0.0)
    }

    /// log2 of the mean of 2^f_s over the transcript (t uniform in 0..1): what the shape does to a whole gene's count, one number per
    /// sample (genes differ by their own response to it, `slope`)
    pub fn count_bias(&self, s: usize) -> f64 {
        const N: usize = 200;
        ((0..N).map(|i| 2f64.powf(self.f(s, (i as f64 + 0.5) / N as f64))).sum::<f64>() / N as f64).log2()
    }

    /// The shape of every sample less the mean shape of its group (`group[s]`, ids 0..): the part of the bias that differs between
    /// samples of one group. Corrected with this, no difference between the groups is taken out: a group-wide shift (degradation
    /// that differs by group, or a real global 3' end change) stays in the data and is left to the quality checks. The turning
    /// point is shared, so the mean of the (a, c) is the mean of the curves.
    pub fn within_groups(&self, group: &[usize]) -> PosShape {
        let m = self.group_means(group);
        let beta = self.beta.iter().enumerate().map(|(s, &(a, c))| group.get(s).map_or((a, c), |&g| (a - m[g].0, c - m[g].1))).collect();
        PosShape { beta, ..self.clone() }
    }

    /// The mean (a, c) of every group (`group[s]`, ids 0..): the part of the bias shared by a group's samples
    pub fn group_means(&self, group: &[usize]) -> Vec<(f64, f64)> {
        let ng = group.iter().copied().max().map_or(0, |g| g + 1);
        let mut m = vec![(0.0, 0.0, 0usize); ng];
        for (s, &(a, c)) in self.beta.iter().enumerate() {
            if let Some(&g) = group.get(s) {
                m[g] = (m[g].0 + a, m[g].1 + c, m[g].2 + 1);
            }
        }
        m.iter().map(|&(a, c, n)| if n > 0 { (a / n as f64, c / n as f64) } else { (0.0, 0.0) }).collect()
    }
}

/// Turning points tried for the position shape.
pub const SHAPE_KNOTS: [f64; 19] = [0.05, 0.1, 0.15, 0.2, 0.25, 0.3, 0.35, 0.4, 0.45, 0.5, 0.55, 0.6, 0.65, 0.7, 0.75, 0.8, 0.85, 0.9, 0.95];

/// The position shape from per-gene points: (t of each point, [sample] log2 value of each point less its mean over the samples).
/// Within each gene and sample the values, t and the hinge term are centred, so a gene's expression change is no part of the fit;
/// a least-squares fit per sample for every candidate turning point, the one with the smallest residual over all samples kept.
pub fn fit_position_shape(genes: &[(Vec<f64>, Vec<Vec<f64>>)], ns: usize) -> PosShape {
    fit_shape_knots(genes, ns, &SHAPE_KNOTS)
}

/// `fit_position_shape` over the turning points `knots` (one: the shape of a fixed frame, e.g. a library's, every sample fitted
/// on its own)
pub fn fit_shape_knots(genes: &[(Vec<f64>, Vec<Vec<f64>>)], ns: usize, knots: &[f64]) -> PosShape {
    let nk = knots.len();
    // per knot, per sample: [s11, s12, s22, s1y, s2y, syy]
    let zero = || -> Vec<[f64; 6]> { vec![[0.0; 6]; nk * ns] };
    // genes in fixed runs of GENE_RUN, each run summed in gene order, the runs then summed in order: the same sums on every run and
    // thread count (a fold / reduce follows the work stealing, and its last bits with it)
    const GENE_RUN: usize = 64;
    let add = |mut a: Vec<[f64; 6]>, (t, r): &(Vec<f64>, Vec<Vec<f64>>)| {
            let m = t.len() as f64;
            if t.is_empty() {
                return a;
            }
            let tm = t.iter().sum::<f64>() / m;
            let y: Vec<Vec<f64>> = r
                .iter()
                .map(|r| {
                    let rm = r.iter().sum::<f64>() / m;
                    r.iter().map(|x| x - rm).collect()
                })
                .collect();
            for (k, &b) in knots.iter().enumerate() {
                let h: Vec<f64> = t.iter().map(|x| (x - b).max(0.0)).collect();
                let hm = h.iter().sum::<f64>() / m;
                for s in 0..ns {
                    let q = &mut a[k * ns + s];
                    for i in 0..t.len() {
                        let (x1, x2, yy) = (t[i] - tm, h[i] - hm, y[s][i]);
                        q[0] += x1 * x1;
                        q[1] += x1 * x2;
                        q[2] += x2 * x2;
                        q[3] += x1 * yy;
                        q[4] += x2 * yy;
                        q[5] += yy * yy;
                    }
                }
            }
            a
        };
    let chunks: Vec<_> = genes.chunks(GENE_RUN).collect();
    let runs: Vec<Vec<[f64; 6]>> = he_par::map(&chunks, |c| c.iter().fold(zero(), &add));
    let acc = runs.into_iter().fold(zero(), |mut a, b| {
        for (x, y) in a.iter_mut().zip(&b) {
            for i in 0..6 {
                x[i] += y[i];
            }
        }
        a
    });
    let n_genes = genes.iter().filter(|g| !g.0.is_empty()).count();
    if n_genes == 0 || ns == 0 {
        return PosShape { b: 0.5, beta: vec![(0.0, 0.0); ns], n_genes, sse: (0.0, 0.0, 0.0) };
    }
    let solve = |q: &[f64; 6]| -> ((f64, f64), f64) {
        let det = q[0] * q[2] - q[1] * q[1];
        if det.abs() <= 1e-12 * (q[0] * q[2]).max(1e-300) {
            let a = if q[0] > 0.0 { q[3] / q[0] } else { 0.0 };
            return ((a, 0.0), q[5] - a * q[3]);
        }
        let a = (q[2] * q[3] - q[1] * q[4]) / det;
        let c = (q[0] * q[4] - q[1] * q[3]) / det;
        ((a, c), q[5] - a * q[3] - c * q[4])
    };
    let sse0: f64 = (0..ns).map(|s| acc[s][5]).sum();
    let line: f64 = (0..ns).map(|s| { let q = &acc[s]; q[5] - if q[0] > 0.0 { q[3] * q[3] / q[0] } else { 0.0 } }).sum();
    let (mut best, mut best_sse) = (0usize, f64::INFINITY);
    for k in 0..nk {
        let sse: f64 = (0..ns).map(|s| solve(&acc[k * ns + s]).1).sum();
        if sse < best_sse {
            best = k;
            best_sse = sse;
        }
    }
    PosShape { b: knots[best], beta: (0..ns).map(|s| solve(&acc[best * ns + s]).0).collect(), n_genes, sse: (sse0, line, best_sse) }
}

