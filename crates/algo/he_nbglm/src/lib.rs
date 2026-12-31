//! he_nbglm: differential expression of a count matrix with a negative-binomial GLM: one-factor designs (`fit`, `results`) and general
//! design matrices with covariates, blocks and numeric variables (`design`).
//!
//! Method: Love, Huber & Anders (2014), "Moderated estimation of fold change and dispersion for RNA-seq data with DESeq2", Genome
//! Biology 15:550 (the DESeq2 method): median-of-ratios normalisation, Cox–Reid adjusted gene-wise dispersions, a parametric
//! mean–dispersion trend, empirical-Bayes shrinkage of the dispersions towards it, Wald tests, Cook's distance flagging and
//! independent filtering. This crate is an independent implementation written from the published method; results are close to
//! DESeq2's but not bit-identical (see `fit` for where the numerical choices differ).
//!
//! Input = genes × samples counts and a group per sample; no genomic notion. Shared by several programs.
#![allow(clippy::needless_range_loop, clippy::too_many_arguments)]

mod cooks;
pub mod design;
mod disp;
mod nb;
pub use nb::CountGrid;
mod norm;
mod peak;
mod results;
mod util;

use anyhow::{bail, Result};

pub use norm::{log_geo_means, size_factor_of, size_factors};
pub use results::FILTER_ALPHA;

static GPU: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether the dispersion searches of the general designs may use a GPU beside the pool (`peak`), for the program's setting; off
/// until it is called, and then no driver is loaded. On, a device is looked for, and without a usable one the pool does all as when
/// off. The peaks of the device are the pool's within about 1e-6 in ln alpha where they are well defined, not the same bits.
pub fn use_gpu(on: bool) {
    GPU.store(on, std::sync::atomic::Ordering::Relaxed);
    if on {
        // starts opening the device
        he_gpu::present();
    }
}

fn gpu_on() -> bool {
    GPU.load(std::sync::atomic::Ordering::Relaxed) && he_gpu::present()
}

/// The device in use, None when off or without a usable one (waits for it to open).
pub fn gpu() -> Option<String> {
    gpu_on().then(he_gpu::device).flatten()
}

/// Smallest dispersion considered.
pub const MIN_DISP: f64 = 1e-8;
/// Means are floored here while dispersions are estimated, and in the information of the coefficients.
const MIN_MU: f64 = 0.5;
/// Lower bound of the prior variance of log dispersions.
const MIN_PRIOR_VAR: f64 = 0.25;
/// Gene-wise estimates this many log-residual SDs above the trend keep their own value.
const OUTLIER_SD: f64 = 2.0;
/// Genes simulated for the expected sampling variance when the residual df are ≤ 3.
const SIM_GENES: usize = 4000;

pub struct Data {
    /// n genes × m samples, column-major (counts[i + n*j]), integers
    pub counts: Vec<f64>,
    pub n: usize,
    pub m: usize,
    /// level of every sample (0 = reference level)
    pub group: Vec<usize>,
    pub levels: Vec<String>,
    /// optional n×m average transcript length per gene and sample: gene × sample normalisation factors are used instead of
    /// size factors
    pub avg_len: Option<Vec<f64>>,
}

pub struct Fit {
    pub sf: Vec<f64>,
    /// n×m normalisation factors (column-major)
    pub nf: Vec<f64>,
    pub base_mean: Vec<f64>,
    pub disp_gene_est: Vec<f64>,
    pub disp_fit: Vec<f64>,
    pub dispersion: Vec<f64>,
    pub disp_outlier: Vec<bool>,
    pub trend: String,
    pub prior_var: f64,
    /// n×p log2 coefficients and standard errors (column-major); coefficient 0 = reference level, k = level k − reference
    pub beta: Vec<f64>,
    pub beta_se: Vec<f64>,
    pub beta_conv: Vec<bool>,
    /// per gene p×p covariance of the natural-log coefficients (row-major blocks, gene i at i·p²)
    pub cov: Vec<f64>,
    /// n×m Cook's distances (column-major)
    pub cooks: Vec<f64>,
    /// largest Cook's distance over samples in groups with at least 3 samples (NaN if none)
    pub max_cooks: Vec<f64>,
    /// model matrix m×p (column-major)
    pub x: Vec<f64>,
    pub p: usize,
    /// rows with at least one count
    pub nz: Vec<bool>,
    pub notes: Vec<String>,
}

pub struct Res {
    pub lfc: Vec<f64>,
    pub se: Vec<f64>,
    pub stat: Vec<f64>,
    pub pvalue: Vec<f64>,
    pub padj: Vec<f64>,
    pub cooks_outlier: usize,
    /// quantile of baseMean and its value below which genes were filtered out before adjustment
    pub filter_theta: f64,
    pub filter_cutoff: f64,
}

/// Intercept + one indicator per non-reference level, m×p column-major.
fn design(group: &[usize], levels: usize) -> Vec<f64> {
    let m = group.len();
    let mut x = vec![0.0; m * levels];
    for j in 0..m {
        x[j] = 1.0;
        if group[j] > 0 {
            x[j + m * group[j]] = 1.0;
        }
    }
    x
}

fn check(d: &Data) -> Result<()> {
    if d.counts.len() != d.n * d.m || d.group.len() != d.m {
        bail!("count matrix: {} values, {} groups for {} genes × {} samples", d.counts.len(), d.group.len(), d.n, d.m);
    }
    let l = d.levels.len();
    if l < 2 {
        bail!("the design needs at least two groups");
    }
    for g in 0..l {
        if !d.group.contains(&g) {
            bail!("group {} has no samples", d.levels[g]);
        }
    }
    if d.group.iter().any(|&g| g >= l) {
        bail!("a sample has a group outside the {} levels", l);
    }
    if d.m <= l {
        bail!("no replicates: {} samples for {} groups, the dispersion cannot be estimated", d.m, l);
    }
    if d.counts.iter().any(|&c| !(c >= 0.0) || !c.is_finite()) {
        bail!("counts must be finite and non-negative");
    }
    Ok(())
}

/// Fit the model for every gene.
///
/// Numerical choices of this implementation: gene-wise and shrunken dispersions are found by a grid over log dispersion refined
/// by golden-section search, with the means held at the group means of the normalised counts; the trend is a gamma GLM
/// (a0 + a1/mean) refitted without outlying genes, or a trimmed mean if that fails; when the residual degrees of freedom are ≤ 3
/// the expected sampling variance of the log estimates is measured by a seeded simulation instead of trigamma(df/2); the
/// group means are fitted one by one, a group without counts getting the mean at which no count is the median outcome; Cook's distances use an outlier-resistant moment dispersion
/// (see the `cooks` module).
pub fn fit(d: &Data, threads: usize) -> Result<Fit> {
    check(d)?;
    let (n, m, levels) = (d.n, d.m, d.levels.len());
    let threads = threads.max(1);
    let (sf, nf) = norm::factors(&d.counts, d.avg_len.as_deref(), n, m)?;
    let x = design(&d.group, levels);
    let p = levels;
    let df = m - p;
    let grid = nb::Grid::of(m);
    let row = |v: &[f64], i: usize| -> Vec<f64> { (0..m).map(|j| v[i + n * j]).collect() };
    let nz: Vec<bool> = (0..n).map(|i| (0..m).any(|j| d.counts[i + n * j] > 0.0)).collect();
    let base_mean: Vec<f64> = (0..n).map(|i| (0..m).map(|j| d.counts[i + n * j] / nf[i + n * j]).sum::<f64>() / m as f64).collect();
    let mut notes = Vec::new();

    // gene-wise dispersions with the means at the group means
    let mus: Vec<Vec<f64>> = (0..n).map(|i| disp::group_mu(&row(&d.counts, i), &row(&nf, i), &d.group, levels)).collect();
    let (gene_est, shape): (Vec<f64>, Vec<disp::Shape>) = util::par_map(threads, n, |i| {
        let y = row(&d.counts, i);
        if nz[i] { disp::estimate(&grid, &grid.counts_part(&y), &y, &mus[i], &x, p) } else { (f64::NAN, [0.0; nb::GRID]) }
    })
    .into_iter()
    .unzip();

    // trend
    // genes that show extra-Poisson variation around their group means by the method of moments; for the others the dispersion
    // is not separable from Poisson noise, and they would pull the trend and widen the prior with noise only
    let over_poisson = |i: usize| -> bool {
        let (y, f) = (row(&d.counts, i), row(&nf, i));
        let q: Vec<f64> = mus[i].iter().zip(&f).map(|(u, v)| u / v).collect();
        (0..m).map(|j| (y[j] / f[j] - q[j]).powi(2) - q[j] / f[j]).sum::<f64>() > 0.0
    };
    let usable: Vec<bool> = (0..n).map(|i| nz[i] && gene_est[i] >= 100.0 * MIN_DISP && over_poisson(i)).collect();
    let (trend, note) = disp::fit_trend(&base_mean, &gene_est, &usable);
    notes.extend(note);
    let disp_fit: Vec<f64> = (0..n).map(|i| if nz[i] { trend.at(base_mean[i]) } else { f64::NAN }).collect();

    // width of the prior: spread of log residuals minus their expected sampling variance
    let resid: Vec<f64> = (0..n).filter(|&i| usable[i]).map(|i| (gene_est[i] / disp_fit[i]).ln()).collect();
    if resid.is_empty() {
        bail!("no gene has a usable dispersion estimate");
    }
    let resid_var = util::mad(&resid).powi(2);
    let expected = if df > 3 {
        disp::trigamma_log_var(df)
    } else {
        let ids: Vec<usize> = (0..n).filter(|&i| usable[i]).collect();
        let stride = (ids.len() as f64 / SIM_GENES as f64).max(1.0);
        let pick: Vec<usize> = (0..ids.len().min(SIM_GENES)).map(|k| ids[(k as f64 * stride) as usize]).collect();
        let genes: Vec<(Vec<f64>, f64, Vec<f64>)> = pick
            .iter()
            .map(|&i| {
                let y = row(&d.counts, i);
                let f = row(&nf, i);
                let q: Vec<f64> = (0..levels)
                    .map(|g| {
                        let js: Vec<usize> = (0..m).filter(|&j| d.group[j] == g).collect();
                        js.iter().map(|&j| y[j] / f[j]).sum::<f64>() / js.len() as f64
                    })
                    .collect();
                (q, disp_fit[i], f)
            })
            .collect();
        let v = disp::simulated_log_var(&genes, &d.group, levels, &x, p, &grid, threads);
        notes.push(format!("{} residual degrees of freedom: expected sampling variance of log dispersions {:.4} by simulation", df, v));
        v
    };
    let prior_var = (resid_var - expected).max(MIN_PRIOR_VAR);

    // shrunken dispersions; strong outliers above the trend keep their own estimate
    let map: Vec<f64> = util::par_map(threads, n, |i| {
        if nz[i] {
            disp::shrink(&grid, &shape[i], &row(&d.counts, i), &mus[i], &x, p, (disp_fit[i].ln(), prior_var))
        } else {
            f64::NAN
        }
    });
    let disp_outlier: Vec<bool> = (0..n).map(|i| nz[i] && gene_est[i].ln() > disp_fit[i].ln() + OUTLIER_SD * resid_var.sqrt()).collect();
    let dispersion: Vec<f64> = (0..n).map(|i| if disp_outlier[i] { gene_est[i] } else { map[i] }).collect();

    // coefficients and Cook's distances
    let ln2 = std::f64::consts::LN_2;
    let sizes: Vec<usize> = (0..levels).map(|g| d.group.iter().filter(|&&h| h == g).count()).collect();
    let consist = cooks::consistency(&sizes);
    let checked: Vec<bool> = (0..m).map(|j| sizes[d.group[j]] >= cooks::MIN_REPS).collect();
    let per_gene: Vec<Option<(nb::Glm, Vec<f64>)>> = util::par_map(threads, n, |i| {
        if !nz[i] {
            return None;
        }
        let (y, f) = (row(&d.counts, i), row(&nf, i));
        let g = nb::fit_groups(&y, &f, &d.group, levels, dispersion[i], MIN_MU);
        let rob = cooks::robust_disp(&y, &f, &d.group, levels, &consist, disp_fit[i]);
        let ck = if rob.is_finite() { cooks::distances(&y, &g.mu, &g.hat, rob, p) } else { vec![f64::NAN; m] };
        Some((g, ck))
    });
    let mut beta = vec![f64::NAN; n * p];
    let mut beta_se = vec![f64::NAN; n * p];
    let mut beta_conv = vec![false; n];
    let mut cov = vec![f64::NAN; n * p * p];
    let mut cooks_d = vec![f64::NAN; n * m];
    let mut max_cooks = vec![f64::NAN; n];
    for (i, r) in per_gene.into_iter().enumerate() {
        let Some((g, ck)) = r else { continue };
        for k in 0..p {
            beta[i + n * k] = g.beta[k] / ln2;
            beta_se[i + n * k] = g.cov[k * p + k].sqrt() / ln2;
        }
        beta_conv[i] = g.converged;
        cov[i * p * p..(i + 1) * p * p].copy_from_slice(&g.cov);
        for j in 0..m {
            cooks_d[i + n * j] = ck[j];
        }
        max_cooks[i] = (0..m).filter(|&j| checked[j] && ck[j].is_finite()).map(|j| ck[j]).fold(f64::NAN, f64::max);
    }
    let not_conv = (0..n).filter(|&i| nz[i] && !beta_conv[i]).count();
    if not_conv > 0 {
        notes.push(format!("{} genes: a group mean did not converge", not_conv));
    }
    Ok(Fit {
        sf,
        nf,
        base_mean,
        disp_gene_est: gene_est,
        disp_fit,
        dispersion,
        disp_outlier,
        trend: trend.describe(),
        prior_var,
        beta,
        beta_se,
        beta_conv,
        cov,
        cooks: cooks_d,
        max_cooks,
        x,
        p,
        nz,
        notes,
    })
}

/// Wald test of level `a` versus level `b` (log2 fold change a / b), Cook's flagging and independent filtering.
pub fn results(d: &Data, f: &Fit, a: usize, b: usize) -> Res {
    results::results(d, f, a, b)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2000 null genes and 200 genes with a 4-fold change, 4 v 4, NB with a mean-dependent dispersion.
    fn simulated(effect: bool) -> (Data, Vec<bool>) {
        let (n, m) = (2200, 8);
        let mut rng = util::Rng::new(11);
        let sf = [0.8, 1.0, 1.25, 0.9, 1.1, 1.0, 0.7, 1.3];
        let mut counts = vec![0.0; n * m];
        let mut de = vec![false; n];
        for i in 0..n {
            let mean = (rng.unif() * 9.0).exp() * 2.0;
            let alpha = 0.05 + 1.0 / mean;
            de[i] = effect && i >= 2000;
            for j in 0..m {
                let fc = if de[i] && j >= 4 { 4.0 } else { 1.0 };
                counts[i + n * j] = rng.nbinom(sf[j] * mean * fc, alpha);
            }
        }
        let d = Data { counts, n, m, group: vec![0, 0, 0, 0, 1, 1, 1, 1], levels: vec!["ctl".into(), "case".into()], avg_len: None };
        (d, de)
    }

    #[test]
    fn finds_true_changes_and_holds_the_null() {
        let (d, de) = simulated(true);
        let f = fit(&d, 2).unwrap();
        assert!(f.trend.starts_with("parametric"), "{}", f.trend);
        let r = results(&d, &f, 1, 0);
        let called: Vec<usize> = (0..d.n).filter(|&i| r.padj[i] < 0.05).collect();
        let tp = called.iter().filter(|&&i| de[i]).count();
        let fp = called.len() - tp;
        assert!(tp > 150, "tp {tp}");
        assert!((fp as f64) < 0.1 * called.len() as f64, "fp {fp} of {}", called.len());
        let lfc: Vec<f64> = (2000..d.n).filter(|&i| r.padj[i] < 0.05).map(|i| r.lfc[i]).collect();
        let mean_lfc = lfc.iter().sum::<f64>() / lfc.len() as f64;
        assert!((mean_lfc - 2.0).abs() < 0.2, "{mean_lfc}");
    }

    #[test]
    fn null_p_values_are_uniform() {
        let (d, _) = simulated(false);
        let f = fit(&d, 2).unwrap();
        let r = results(&d, &f, 1, 0);
        let p: Vec<f64> = r.pvalue.iter().cloned().filter(|v| v.is_finite()).collect();
        let below = p.iter().filter(|&&v| v < 0.05).count() as f64 / p.len() as f64;
        assert!(below < 0.07, "{below}");
        assert!(r.padj.iter().filter(|&&q| q < 0.05).count() < 5);
    }

    #[test]
    fn rejects_designs_without_replicates() {
        let d = Data { counts: vec![1.0, 2.0], n: 1, m: 2, group: vec![0, 1], levels: vec!["a".into(), "b".into()], avg_len: None };
        assert!(fit(&d, 1).is_err());
    }
}
