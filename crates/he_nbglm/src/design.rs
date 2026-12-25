//! Negative-binomial GLM with a general design matrix (covariates, blocks, numeric variables, interactions): the same method as the
//! one-factor fit (`crate::fit`) with the coefficients found by iteratively reweighted least squares.
//!
//! Steps (Love et al. 2014, "Methods"): normalisation as `fit`; the means for the gene-wise dispersions from the least-squares fit
//! of the normalised counts on the design (floored at MIN_MU); Cox–Reid adjusted gene-wise dispersions, the mean–dispersion trend,
//! the prior width and the shrunken dispersions as `fit` (when the residual degrees of freedom are <= 3 the trigamma approximation is
//! used, noted); coefficients by IRLS at the final dispersion (natural log link, offset ln of the normalisation factor, a tiny ridge
//! that keeps a level without counts finite); Cook's distances with the outlier-resistant moment dispersion over the cells of the
//! design (samples with identical design rows; cells of >= 3 samples are checked).
//! Tests: a Wald test of a linear combination of the coefficients, or a multi-degree-of-freedom Wald test of a set of coefficients;
//! Cook's flagging and independent filtering as `results`.
use anyhow::{bail, Result};
use he_math::distribution::{ChiSquared, ContinuousCDF, FisherSnedecor};

use crate::cooks;
use crate::disp;
use crate::nb::{self, CountGrid};
use crate::norm;
use crate::util::{self, bh, cholesky, p_two_sided};
use crate::{MIN_DISP, MIN_MU, MIN_PRIOR_VAR, OUTLIER_SD};

/// Ridge added to XᵀWX in the IRLS (natural-log scale) on the coefficients other than the intercept: keeps the coefficients of a
/// cell without counts bounded (a weak normal prior of variance 1 / RIDGE; negligible next to the information of a gene with reads).
const RIDGE: f64 = 1e-2;
/// Largest absolute coefficient (natural log): a level without counts stops here.
const MAX_BETA: f64 = 30.0;

pub struct DesignData {
    /// n genes × m samples, column-major (counts[i + n*j]), integers
    pub counts: Vec<f64>,
    pub n: usize,
    pub m: usize,
    /// m × p design matrix, column-major (x[j + m*k])
    pub x: Vec<f64>,
    pub p: usize,
    /// optional n×m average transcript length per gene and sample (normalisation factors instead of size factors)
    pub avg_len: Option<Vec<f64>>,
    /// optional n×m normalisation factors (column-major), used as they are instead of size factors (DESeq2's
    /// normalizationFactors); base means are taken on counts / factors, so rows scaled to geometric mean 1 keep them on the
    /// count scale. Not together with `avg_len`.
    pub norm_factors: Option<Vec<f64>>,
}

pub struct DesignFit {
    pub sf: Vec<f64>,
    pub nf: Vec<f64>,
    pub base_mean: Vec<f64>,
    pub disp_gene_est: Vec<f64>,
    pub disp_fit: Vec<f64>,
    pub dispersion: Vec<f64>,
    pub trend: String,
    pub prior_var: f64,
    /// with per-row prior means (`fit_design_prior`): the variance of ln dispersion the data show about them beyond the
    /// sampling variance and the given variances, added to every row's prior; NaN otherwise
    pub prior_extra: f64,
    /// n×p natural-log coefficients (column-major)
    pub beta: Vec<f64>,
    /// per gene p×p covariance of the natural-log coefficients (row-major blocks, gene i at i·p²)
    pub cov: Vec<f64>,
    pub conv: Vec<bool>,
    pub max_cooks: Vec<f64>,
    pub nz: Vec<bool>,
    pub p: usize,
    pub notes: Vec<String>,
}

pub struct DesignTest {
    /// effect on the log2 scale (the linear combination for a Wald test of a combination; NaN for a set of coefficients)
    pub lfc: Vec<f64>,
    pub se: Vec<f64>,
    /// z (one degree of freedom) or the Wald chi-square (several)
    pub stat: Vec<f64>,
    pub df: usize,
    /// denominator degrees of freedom per gene (a random-effects mean: t or F); empty = infinite (the Wald tests)
    pub df2: Vec<f64>,
    pub pvalue: Vec<f64>,
    pub padj: Vec<f64>,
    pub cooks_outlier: usize,
    pub filter_theta: f64,
    pub filter_cutoff: f64,
}

/// Solve the SPD system A b = r (row-major p×p) by Cholesky; None if A is not positive definite.
fn solve_spd(a: &[f64], r: &[f64], p: usize) -> Option<Vec<f64>> {
    let l = cholesky(a, p)?;
    let mut z = vec![0.0; p];
    for i in 0..p {
        let s: f64 = (0..i).map(|k| l[i * p + k] * z[k]).sum();
        z[i] = (r[i] - s) / l[i * p + i];
    }
    let mut b = vec![0.0; p];
    for i in (0..p).rev() {
        let s: f64 = (i + 1..p).map(|k| l[k * p + i] * b[k]).sum();
        b[i] = (z[i] - s) / l[i * p + i];
    }
    Some(b)
}

/// Inverse of an SPD matrix (row-major), None if not positive definite.
pub fn inv_spd(a: &[f64], p: usize) -> Option<Vec<f64>> {
    let mut out = vec![0.0; p * p];
    for c in 0..p {
        let mut e = vec![0.0; p];
        e[c] = 1.0;
        let col = solve_spd(a, &e, p)?;
        for r in 0..p {
            out[r * p + c] = col[r];
        }
    }
    Some(out)
}

fn xtw_vec(x: &[f64], w: &[f64], z: &[f64], m: usize, p: usize) -> Vec<f64> {
    (0..p).map(|k| (0..m).map(|j| x[j + m * k] * w[j] * z[j]).sum()).collect()
}

fn with_ridge(mut a: Vec<f64>, p: usize, lambda: f64) -> Vec<f64> {
    for k in 0..p {
        a[k * p + k] += lambda;
    }
    a
}

/// The ridge on every column but the intercept (a column of ones)
fn ridge_cols(a: Vec<f64>, x: &[f64], m: usize, p: usize, lambda: f64) -> Vec<f64> {
    let mut a = a;
    for k in 0..p {
        if !(0..m).all(|j| x[j + m * k] == 1.0) {
            a[k * p + k] += lambda;
        }
    }
    with_ridge(a, p, 1e-10)
}

/// Least-squares means of the normalised counts on the design, times the normalisation factors, floored at MIN_MU (the means of
/// the gene-wise dispersion estimate).
fn linear_mu(y: &[f64], nf: &[f64], x: &[f64], m: usize, p: usize) -> Vec<f64> {
    let q: Vec<f64> = (0..m).map(|j| y[j] / nf[j]).collect();
    let one = vec![1.0; m];
    let a = with_ridge(util::xtwx(x, &one, m, p), p, 1e-10);
    match solve_spd(&a, &xtw_vec(x, &one, &q, m, p), p) {
        Some(b) => (0..m).map(|j| (nf[j] * (0..p).map(|k| x[j + m * k] * b[k]).sum::<f64>()).max(MIN_MU)).collect(),
        None => (0..m).map(|j| (nf[j] * q.iter().sum::<f64>() / m as f64).max(MIN_MU)).collect(),
    }
}

/// NB deviance of one gene.
fn deviance(y: &[f64], mu: &[f64], alpha: f64) -> f64 {
    let r = 1.0 / alpha;
    2.0 * y
        .iter()
        .zip(mu)
        .map(|(&yj, &u)| {
            let a = if yj > 0.0 { yj * (yj / u).ln() } else { 0.0 };
            a - (yj + r) * ((1.0 + alpha * yj) / (1.0 + alpha * u)).ln()
        })
        .sum::<f64>()
}

/// Least mean the IRLS works with.
const MU_FLOOR: f64 = 1e-10;

/// eta = X b + lnf (at least ln MU_FLOOR) and mu = exp(eta).
fn means(x: &[f64], b: &[f64], lnf: &[f64], eta: &mut [f64], mu: &mut [f64]) {
    let m = lnf.len();
    eta.copy_from_slice(lnf);
    for (c, b) in x.chunks_exact(m).zip(b) {
        eta.iter_mut().zip(c).for_each(|(e, x)| *e += x * b);
    }
    for (e, u) in eta.iter_mut().zip(mu) {
        *e = e.max(MU_FLOOR.ln());
        *u = e.exp();
    }
}

/// One gene's IRLS fit at dispersion `alpha`. Returns (natural-log coefficients, covariance, means, hat diagonal, converged).
/// The working space is allocated once per fit: a row has few samples, an allocation costs as much as a step's arithmetic.
pub fn irls(y: &[f64], nf: &[f64], x: &[f64], m: usize, p: usize, alpha: f64) -> (Vec<f64>, Vec<f64>, Vec<f64>, Vec<f64>, bool) {
    let lnf: Vec<f64> = nf.iter().map(|f| f.ln()).collect();
    // the ridge of every column: none on the intercept (a column of ones)
    let ridge: Vec<f64> = x.chunks_exact(m).map(|c| if c.iter().all(|&v| v == 1.0) { 0.0 } else { RIDGE }).collect();
    // penalised deviance (the ridge is part of the objective, so the steps can be checked against it)
    let objective = |mu: &[f64], b: &[f64]| deviance(y, mu, alpha) + b.iter().zip(&ridge).map(|(b, r)| r * b * b).sum::<f64>();
    let (mut a, mut w, mut z) = (vec![0.0; p * p], vec![1.0; m], vec![0.0; m]);
    // the weighted normal equations' solution in `b`; false if they are singular
    let solve = |a: &mut [f64], w: &[f64], z: &[f64], b: &mut [f64], ridge: &dyn Fn(usize) -> f64| -> bool {
        util::xtwx_into(x, w, m, p, a);
        for k in 0..p {
            a[k * p + k] += ridge(k);
            b[k] = x[m * k..m * (k + 1)].iter().zip(w).zip(z).map(|((x, w), z)| x * w * z).sum();
        }
        let ok = util::cholesky_mut(a, p);
        if ok {
            util::chol_solve_mut(a, b, p);
        }
        ok
    };
    // start: least squares of ln((y + 0.1) / nf)
    for j in 0..m {
        z[j] = ((y[j] + 0.1) / nf[j]).ln();
    }
    let mut beta = vec![0.0; p];
    if !solve(&mut a, &w, &z, &mut beta, &|_| 1e-8) {
        beta.fill(0.0);
    }
    let (mut eta, mut mu) = (vec![0.0; m], vec![0.0; m]);
    let (mut nb, mut neta, mut nmu) = (beta.clone(), eta.clone(), mu.clone());
    means(x, &beta, &lnf, &mut eta, &mut mu);
    let mut dev = objective(&mu, &beta);
    let mut conv = false;
    for _ in 0..100 {
        for j in 0..m {
            w[j] = mu[j] / (1.0 + alpha * mu[j]);
            z[j] = (eta[j] - lnf[j]) + (y[j] - mu[j]) / mu[j];
        }
        if !solve(&mut a, &w, &z, &mut nb, &|k| ridge[k] + 1e-10) {
            break;
        }
        nb.iter_mut().for_each(|v| *v = v.clamp(-MAX_BETA, MAX_BETA));
        means(x, &nb, &lnf, &mut neta, &mut nmu);
        let mut ndev = objective(&nmu, &nb);
        // step halving while the objective rises
        let mut h = 0;
        while ndev > dev + 1e-10 * dev.abs() && h < 30 {
            nb.iter_mut().zip(&beta).for_each(|(n, b)| *n = 0.5 * (b + *n));
            means(x, &nb, &lnf, &mut neta, &mut nmu);
            ndev = objective(&nmu, &nb);
            h += 1;
        }
        let change = (ndev - dev).abs() / (ndev.abs() + 0.1);
        std::mem::swap(&mut beta, &mut nb);
        std::mem::swap(&mut eta, &mut neta);
        std::mem::swap(&mut mu, &mut nmu);
        dev = ndev;
        if change < 1e-8 {
            conv = true;
            break;
        }
    }
    // information with the means floored at MIN_MU (a level near zero keeps a finite, conservative standard error)
    for (w, u) in w.iter_mut().zip(&mu) {
        *w = u.max(MIN_MU) / (1.0 + alpha * u.max(MIN_MU));
    }
    util::xtwx_into(x, &w, m, p, &mut a);
    (0..p).for_each(|k| a[k * p + k] += ridge[k] + 1e-10);
    let mut cov = vec![f64::NAN; p * p];
    if util::cholesky_mut(&mut a, p) {
        // symmetric: its rows are its columns
        for (k, e) in cov.chunks_exact_mut(p).enumerate() {
            e.fill(0.0);
            e[k] = 1.0;
            util::chol_solve_mut(&a, e, p);
        }
    }
    let hat: Vec<f64> = (0..m).map(|j| w[j] * (0..p).map(|r| x[j + m * r] * (0..p).map(|c| cov[r * p + c] * x[j + m * c]).sum::<f64>()).sum::<f64>()).collect();
    (beta, cov, mu, hat, conv)
}

/// Cells of the design: samples with identical rows (the groups of Cook's moment dispersion).
fn cells(x: &[f64], m: usize, p: usize) -> (Vec<usize>, usize) {
    let mut keys: Vec<Vec<u64>> = Vec::new();
    let mut cell = vec![0; m];
    for j in 0..m {
        let k: Vec<u64> = (0..p).map(|c| x[j + m * c].to_bits()).collect();
        cell[j] = match keys.iter().position(|v| *v == k) {
            Some(i) => i,
            None => {
                keys.push(k);
                keys.len() - 1
            }
        };
    }
    (cell, keys.len())
}

/// Rank of X (m×p column-major) by Cholesky of XᵀX: p when it is positive definite.
fn full_rank(x: &[f64], m: usize, p: usize) -> bool {
    cholesky(&util::xtwx(x, &vec![1.0; m], m, p), p).is_some()
}

/// Fit the design for every gene.
pub fn fit_design(d: &DesignData, threads: usize) -> Result<DesignFit> {
    fit_design_prior(d, threads, None)
}

/// `fit_design` with the dispersion prior given per row (`prior[i]` = [ln prior mean, its variance], e.g. from a reference of
/// many samples) in place of the mean–dispersion trend; rows with a non-finite entry keep the trend. The prior width of a row is
/// its variance plus the extra variance the data show: over the usable rows with a given mean, the squared MAD of ln(gene-wise
/// estimate / prior mean) less the sampling variance of the log estimate and the median given variance (floored at 0). A row's
/// gene-wise estimate is kept instead of the MAP when it lies OUTLIER_SD of that total spread above its prior mean.
pub fn fit_design_prior(d: &DesignData, threads: usize, prior: Option<&[[f64; 2]]>) -> Result<DesignFit> {
    fit_design_on(d, None, threads, prior)
}

/// `fit_design_prior` with the counts' table made before (`CountGrid::new` on the same counts): designs fitted on the same counts
/// (permuted labels) share one.
pub fn fit_design_on(d: &DesignData, table: Option<&CountGrid>, threads: usize, prior: Option<&[[f64; 2]]>) -> Result<DesignFit> {
    let (n, m, p) = (d.n, d.m, d.p);
    if table.is_some_and(|t| (t.n, t.m) != (n, m)) {
        bail!("design fit: the table of the counts is not of {} × {}", n, m);
    }
    if prior.is_some_and(|v| v.len() != n) {
        bail!("design fit: {} prior rows for {} genes", prior.map_or(0, |v| v.len()), n);
    }
    if d.counts.len() != n * m || d.x.len() != m * p {
        bail!("design fit: {} counts for {} × {}, {} design values for {} × {}", d.counts.len(), n, m, d.x.len(), m, p);
    }
    if m <= p {
        bail!("design fit: {} samples for {} coefficients, the dispersion cannot be estimated", m, p);
    }
    if !full_rank(&d.x, m, p) {
        bail!("design fit: the design matrix is not of full rank");
    }
    if d.counts.iter().any(|&c| !(c >= 0.0) || !c.is_finite()) {
        bail!("counts must be finite and non-negative");
    }
    let threads = threads.max(1);
    let (sf, nf) = match &d.norm_factors {
        Some(_) if d.avg_len.is_some() => bail!("design fit: normalisation factors and transcript lengths both given"),
        Some(f) => norm::given(f, n, m)?,
        None => norm::factors(&d.counts, d.avg_len.as_deref(), n, m)?,
    };
    let df = m - p;
    let row = |v: &[f64], i: usize| -> Vec<f64> { (0..m).map(|j| v[i + n * j]).collect() };
    let nz: Vec<bool> = (0..n).map(|i| (0..m).any(|j| d.counts[i + n * j] > 0.0)).collect();
    let base_mean: Vec<f64> = (0..n).map(|i| (0..m).map(|j| d.counts[i + n * j] / nf[i + n * j]).sum::<f64>() / m as f64).collect();
    let mut notes = Vec::new();
    let own;
    let table = match table {
        Some(t) => t,
        None => {
            own = CountGrid::new(&d.counts, n, m, threads);
            &own
        }
    };
    let grid = &table.grid;
    // the means of the gene-wise dispersions: a design of groups (as many distinct rows as coefficients) -> the least-squares group
    // means; otherwise (numeric variables, blocks with a second factor) the GLM means, at a rough dispersion first, then once more at
    // the gene-wise estimate (multiplicative effects are not followed by a linear fit: its residuals would inflate the dispersions)
    let (cell, ncell) = cells(&d.x, m, p);
    let groups_only = ncell == p;
    let glm_mu = |i: usize, a: f64| -> Vec<f64> { irls(&row(&d.counts, i), &row(&nf, i), &d.x, m, p, a).2.iter().map(|u| u.max(MIN_MU)).collect() };
    let mus0: Vec<Vec<f64>> = util::par_map(threads, n, |i| if groups_only || !nz[i] { linear_mu(&row(&d.counts, i), &row(&nf, i), &d.x, m, p) } else { glm_mu(i, 0.1) });
    let estimate = |mus: &[Vec<f64>]| -> (Vec<f64>, Vec<disp::Shape>) {
        util::par_map(threads, n, |i| if nz[i] { disp::estimate(grid, &table.rows[i], &row(&d.counts, i), &mus[i], &d.x, p) } else { (f64::NAN, [0.0; nb::GRID]) }).into_iter().unzip()
    };
    let (est0, shape0) = estimate(&mus0);
    let (mus, gene_est, shape) = if groups_only {
        (mus0, est0, shape0)
    } else {
        drop(shape0);
        let mus: Vec<Vec<f64>> = util::par_map(threads, n, |i| if nz[i] { glm_mu(i, est0[i]) } else { mus0[i].clone() });
        let (est, shape) = estimate(&mus);
        (mus, est, shape)
    };
    let over_poisson = |i: usize| -> bool {
        let (y, f) = (row(&d.counts, i), row(&nf, i));
        (0..m).map(|j| (y[j] / f[j] - mus[i][j] / f[j]).powi(2) - mus[i][j] / (f[j] * f[j])).sum::<f64>() > 0.0
    };
    let usable: Vec<bool> = (0..n).map(|i| nz[i] && gene_est[i] >= 100.0 * MIN_DISP && over_poisson(i)).collect();
    let (trend, note) = disp::fit_trend(&base_mean, &gene_est, &usable);
    notes.extend(note);
    let disp_fit: Vec<f64> = (0..n).map(|i| if nz[i] { trend.at(base_mean[i]) } else { f64::NAN }).collect();
    let resid: Vec<f64> = (0..n).filter(|&i| usable[i]).map(|i| (gene_est[i] / disp_fit[i]).ln()).collect();
    if resid.is_empty() {
        bail!("no gene has a usable dispersion estimate");
    }
    let resid_var = util::mad(&resid).powi(2);
    if df <= 3 {
        notes.push(format!("{} residual degrees of freedom: the expected sampling variance of log dispersions by trigamma (approximate)", df));
    }
    let prior_var = (resid_var - disp::trigamma_log_var(df.max(1))).max(MIN_PRIOR_VAR);
    // per row: ln prior mean, prior variance, the spread of ln gene-wise estimates about the mean (the outlier rule)
    let given = |i: usize| prior.map(|v| v[i]).filter(|x| x[0].is_finite() && x[1].is_finite());
    let extra = match prior {
        Some(_) => {
            let ix: Vec<usize> = (0..n).filter(|&i| usable[i] && given(i).is_some()).collect();
            if ix.is_empty() {
                bail!("no gene with a given prior has a usable dispersion estimate");
            }
            let r: Vec<f64> = ix.iter().map(|&i| gene_est[i].ln() - given(i).unwrap()[0]).collect();
            let vg = util::median(&ix.iter().map(|&i| given(i).unwrap()[1]).collect::<Vec<_>>());
            let spread = util::mad(&r).powi(2);
            let extra = (spread - disp::trigamma_log_var(df.max(1)) - vg).max(0.0);
            notes.push(format!(
                "dispersion prior given on {} rows: spread of ln estimates about it {spread:.4} on {} usable rows, sampling {:.4}, median given variance {vg:.4}, extra {extra:.4}",
                (0..n).filter(|&i| given(i).is_some()).count(),
                ix.len(),
                disp::trigamma_log_var(df.max(1))
            ));
            extra
        }
        None => f64::NAN,
    };
    let row_prior = |i: usize| -> (f64, f64, f64) {
        match given(i) {
            Some([mu, v]) => (mu, v + extra, (v + extra + disp::trigamma_log_var(df.max(1))).sqrt()),
            None => (disp_fit[i].ln(), prior_var, resid_var.sqrt()),
        }
    };
    let map: Vec<f64> = util::par_map(threads, n, |i| {
        if nz[i] {
            let (mu, v, _) = row_prior(i);
            disp::shrink(grid, &shape[i], &row(&d.counts, i), &mus[i], &d.x, p, (mu, v))
        } else {
            f64::NAN
        }
    });
    let dispersion: Vec<f64> = (0..n)
        .map(|i| {
            let (mu, _, sd) = row_prior(i);
            if nz[i] && gene_est[i].ln() > mu + OUTLIER_SD * sd { gene_est[i] } else { map[i] }
        })
        .collect();
    let sizes: Vec<usize> = (0..ncell).map(|c| cell.iter().filter(|&&h| h == c).count()).collect();
    let consist = cooks::consistency(&sizes);
    let checked: Vec<bool> = (0..m).map(|j| sizes[cell[j]] >= cooks::MIN_REPS).collect();
    let per: Vec<Option<(Vec<f64>, Vec<f64>, bool, f64)>> = util::par_map(threads, n, |i| {
        if !nz[i] {
            return None;
        }
        let (y, f) = (row(&d.counts, i), row(&nf, i));
        let (b, cov, mu, hat, conv) = irls(&y, &f, &d.x, m, p, dispersion[i]);
        let rob = cooks::robust_disp(&y, &f, &cell, ncell, &consist, disp_fit[i]);
        let ck = if rob.is_finite() { cooks::distances(&y, &mu, &hat, rob, p) } else { vec![f64::NAN; m] };
        let mx = (0..m).filter(|&j| checked[j] && ck[j].is_finite()).map(|j| ck[j]).fold(f64::NAN, f64::max);
        Some((b, cov, conv, mx))
    });
    let mut beta = vec![f64::NAN; n * p];
    let mut cov = vec![f64::NAN; n * p * p];
    let mut conv = vec![false; n];
    let mut max_cooks = vec![f64::NAN; n];
    for (i, r) in per.into_iter().enumerate() {
        let Some((b, c, ok, mx)) = r else { continue };
        for k in 0..p {
            beta[i + n * k] = b[k];
        }
        cov[i * p * p..(i + 1) * p * p].copy_from_slice(&c);
        conv[i] = ok;
        max_cooks[i] = mx;
    }
    let not_conv = (0..n).filter(|&i| nz[i] && !conv[i]).count();
    if not_conv > 0 {
        notes.push(format!("{} genes: the IRLS did not converge", not_conv));
    }
    Ok(DesignFit { sf, nf, base_mean, disp_gene_est: gene_est, disp_fit, dispersion, trend: trend.describe(), prior_var, prior_extra: extra, beta, cov, conv, max_cooks, nz, p, notes })
}

/// Cook's cutoff of a design with p coefficients and m samples (99 % quantile of F(p, m − p)).
fn cooks_cutoff(m: usize, p: usize) -> f64 {
    if m > p {
        FisherSnedecor::new(p as f64, (m - p) as f64).map(|fd| fd.inverse_cdf(0.99)).unwrap_or(f64::INFINITY)
    } else {
        f64::INFINITY
    }
}

fn finish(f: &DesignFit, m: usize, lfc: Vec<f64>, se: Vec<f64>, stat: Vec<f64>, df: usize, mut pvalue: Vec<f64>) -> DesignTest {
    let cutoff = cooks_cutoff(m, f.p);
    let mut cooks_outlier = 0;
    for i in 0..pvalue.len() {
        if pvalue[i].is_finite() && f.max_cooks[i] > cutoff {
            pvalue[i] = f64::NAN;
            cooks_outlier += 1;
        }
    }
    let (theta, cut, keep) = crate::results::independent_filter(&f.base_mean, &pvalue);
    let kept: Vec<f64> = (0..pvalue.len()).map(|i| if keep[i] { pvalue[i] } else { f64::NAN }).collect();
    let padj = bh(&kept);
    DesignTest { lfc, se, stat, df, df2: Vec::new(), pvalue, padj, cooks_outlier, filter_theta: theta, filter_cutoff: cut }
}

/// Wald test of the linear combination `c` of the coefficients (c·β on the natural-log scale; reported on the log2 scale).
pub fn wald(f: &DesignFit, m: usize, c: &[f64]) -> DesignTest {
    let (n, p) = (f.nz.len(), f.p);
    let ln2 = std::f64::consts::LN_2;
    let (mut lfc, mut se, mut stat, mut pv) = (vec![f64::NAN; n], vec![f64::NAN; n], vec![f64::NAN; n], vec![f64::NAN; n]);
    for i in 0..n {
        if !f.nz[i] {
            continue;
        }
        let cov = &f.cov[i * p * p..(i + 1) * p * p];
        let est: f64 = (0..p).map(|k| c[k] * f.beta[i + n * k]).sum();
        let var: f64 = (0..p).map(|r| c[r] * (0..p).map(|k| cov[r * p + k] * c[k]).sum::<f64>()).sum();
        lfc[i] = est / ln2;
        se[i] = var.sqrt() / ln2;
        stat[i] = est / var.sqrt();
        pv[i] = p_two_sided(stat[i]);
    }
    finish(f, m, lfc, se, stat, 1, pv)
}

/// A null labelling by sign flips (the score bootstrap of Kline & Santos 2012) of a fit's null model `f0` (fitted on `d0`, whose
/// columns are the full model's `keep`): per gene every sample's score (y - mu) / (1 + alpha mu), scaled by 1 / sqrt(1 - h) (its
/// leverage in the null model), takes the sign `eps`; one Newton step on the full model `x` (m x p, column-major) from the null
/// coefficients gives b* = b0 + A^-1 X'(eps s), A = X'WX with the fit's ridge, and A^-1 as its covariance. The result reads as a fit
/// (`wald`, `wald_set`): the null fit's dispersions, Cook's distances and base means, the flipped coefficients (no normalisation).
pub fn flip(f0: &DesignFit, d0: &DesignData, keep: &[usize], x: &[f64], p: usize, eps: &[f64]) -> DesignFit {
    let (n, m, p0) = (d0.n, d0.m, d0.p);
    let mut beta = vec![f64::NAN; n * p];
    let mut cov = vec![f64::NAN; n * p * p];
    for i in 0..n {
        if !f0.nz[i] {
            continue;
        }
        let b0: Vec<f64> = (0..p0).map(|k| f0.beta[i + n * k]).collect();
        let a = f0.dispersion[i];
        let mu: Vec<f64> = (0..m).map(|j| (f0.nf[i + n * j].ln() + (0..p0).map(|k| d0.x[j + m * k] * b0[k]).sum::<f64>()).exp().max(MIN_MU)).collect();
        let w: Vec<f64> = mu.iter().map(|u| u / (1.0 + a * u)).collect();
        let s: Vec<f64> = (0..m).map(|j| (d0.counts[i + n * j] - mu[j]) / (1.0 + a * mu[j])).collect();
        let (Some(a0i), Some(ai)) = (inv_spd(&ridge_cols(util::xtwx(&d0.x, &w, m, p0), &d0.x, m, p0, RIDGE), p0), inv_spd(&ridge_cols(util::xtwx(x, &w, m, p), x, m, p, RIDGE), p)) else { continue };
        let h = |j: usize| w[j] * (0..p0).map(|r| d0.x[j + m * r] * (0..p0).map(|c| a0i[r * p0 + c] * d0.x[j + m * c]).sum::<f64>()).sum::<f64>();
        let e: Vec<f64> = (0..m).map(|j| eps[j] * s[j] / (1.0 - h(j).min(0.99)).sqrt()).collect();
        let g: Vec<f64> = (0..p).map(|k| (0..m).map(|j| x[j + m * k] * e[j]).sum::<f64>()).collect();
        let mut b: Vec<f64> = (0..p).map(|r| (0..p).map(|c| ai[r * p + c] * g[c]).sum::<f64>()).collect();
        for (k, &fk) in keep.iter().enumerate() {
            b[fk] += b0[k];
        }
        for k in 0..p {
            beta[i + n * k] = b[k];
        }
        cov[i * p * p..(i + 1) * p * p].copy_from_slice(&ai);
    }
    DesignFit {
        sf: Vec::new(),
        nf: Vec::new(),
        base_mean: f0.base_mean.clone(),
        disp_gene_est: Vec::new(),
        disp_fit: Vec::new(),
        dispersion: f0.dispersion.clone(),
        trend: f0.trend.clone(),
        prior_var: f0.prior_var,
        prior_extra: f0.prior_extra,
        beta,
        cov,
        conv: f0.conv.clone(),
        max_cooks: f0.max_cooks.clone(),
        nz: f0.nz.clone(),
        p,
        notes: Vec::new(),
    }
}

/// Test of an effect from its estimates in several parts (`cs`: one combination per part, e.g. the effect within every study): per gene
/// the parts' (c·β, variance) on the natural-log scale go to `combine`, which returns per gene (estimate, standard error, p) on that
/// scale (a random-effects mean).
pub fn wald_meta(f: &DesignFit, m: usize, levels: &[&[Vec<f64>]], combine: &dyn Fn(&[Vec<(Vec<f64>, Vec<f64>)>]) -> Vec<Combined>) -> DesignTest {
    let (n, p) = (f.nz.len(), f.p);
    let ln2 = std::f64::consts::LN_2;
    let parts: Vec<Vec<(Vec<f64>, Vec<f64>)>> = (0..n)
        .map(|i| {
            if !f.nz[i] {
                return Vec::new();
            }
            let cov = &f.cov[i * p * p..(i + 1) * p * p];
            levels
                .iter()
                .map(|cs| {
                    let est = cs.iter().map(|c| (0..p).map(|k| c[k] * f.beta[i + n * k]).sum()).collect();
                    let var = cs.iter().flat_map(|c| cs.iter().map(move |d| (0..p).map(|r| c[r] * (0..p).map(|k| cov[r * p + k] * d[k]).sum::<f64>()).sum())).collect();
                    (est, var)
                })
                .collect()
        })
        .collect();
    let r = combine(&parts);
    let lfc = r.iter().map(|x| x.est / ln2).collect();
    let se = r.iter().map(|x| x.se / ln2).collect();
    let stat = r.iter().map(|x| x.stat).collect();
    let df = r.iter().map(|x| x.df).max().unwrap_or(1);
    DesignTest { df2: r.iter().map(|x| x.df2).collect(), ..finish(f, m, lfc, se, stat, df, r.iter().map(|x| x.p).collect()) }
}

/// What `wald_meta` makes of a gene's levels: the effect and its standard error (natural log; NaN where there is none), the statistic,
/// its numerator and denominator degrees of freedom and p
#[derive(Clone, Copy, Debug)]
pub struct Combined {
    pub est: f64,
    pub se: f64,
    pub stat: f64,
    pub df: usize,
    pub df2: f64,
    pub p: f64,
}

/// Wald test that the coefficients `cols` are all zero (chi-square with |cols| degrees of freedom).
pub fn wald_set(f: &DesignFit, m: usize, cols: &[usize]) -> DesignTest {
    let (n, p, q) = (f.nz.len(), f.p, cols.len());
    let chi = ChiSquared::new(q as f64).ok();
    let (mut stat, mut pv) = (vec![f64::NAN; n], vec![f64::NAN; n]);
    for i in 0..n {
        if !f.nz[i] {
            continue;
        }
        let cov = &f.cov[i * p * p..(i + 1) * p * p];
        let b: Vec<f64> = cols.iter().map(|&k| f.beta[i + n * k]).collect();
        let v: Vec<f64> = cols.iter().flat_map(|&r| cols.iter().map(move |&c| cov[r * p + c])).collect();
        if let Some(vi) = inv_spd(&v, q) {
            let s: f64 = (0..q).map(|r| b[r] * (0..q).map(|c| vi[r * q + c] * b[c]).sum::<f64>()).sum();
            stat[i] = s;
            pv[i] = chi.as_ref().map_or(f64::NAN, |d| d.sf(s));
        }
    }
    finish(f, m, vec![f64::NAN; n], vec![f64::NAN; n], stat, q, pv)
}

/// Fitted log2 mean (normalised scale) of the rows `rows` of a design matrix `x` (m×p column-major) for gene `i`.
pub fn fitted_log2(f: &DesignFit, i: usize, x: &[f64], m: usize, rows: &[usize]) -> f64 {
    let (n, p) = (f.nz.len(), f.p);
    let ln2 = std::f64::consts::LN_2;
    rows.iter().map(|&j| (0..p).map(|k| x[j + m * k] * f.beta[i + n * k]).sum::<f64>()).sum::<f64>() / rows.len().max(1) as f64 / ln2
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::Rng;

    /// m×p column-major from rows
    fn cm(rows: &[Vec<f64>]) -> (Vec<f64>, usize, usize) {
        let (m, p) = (rows.len(), rows[0].len());
        let mut x = vec![0.0; m * p];
        for j in 0..m {
            for k in 0..p {
                x[j + m * k] = rows[j][k];
            }
        }
        (x, m, p)
    }

    fn simulate(rows: &[Vec<f64>], eff: &dyn Fn(usize, usize) -> f64, n: usize, seed: u64) -> Vec<f64> {
        let m = rows.len();
        let mut rng = Rng::new(seed);
        let mut c = vec![0.0; n * m];
        for i in 0..n {
            let mean = (rng.unif() * 6.0).exp() * 20.0;
            let alpha = 0.05 + 1.0 / mean;
            for j in 0..m {
                c[i + n * j] = rng.nbinom(mean * (eff(i, j) * std::f64::consts::LN_2).exp(), alpha);
            }
        }
        c
    }

    #[test]
    fn slope_recovers_the_change_over_the_range() {
        // log2 age 0..5 (6 ages x 4), the first 200 of 1200 genes change by 0.4 log2 per unit (2.0 over the range), half up, half
        // down (one direction only would move the size factors)
        let ages: Vec<f64> = (0..24).map(|j| (j / 4) as f64).collect();
        let rows: Vec<Vec<f64>> = ages.iter().map(|&a| vec![1.0, a]).collect();
        let (x, m, p) = cm(&rows);
        let n = 1200;
        let counts = simulate(&rows, &|i, j| if i < 200 { (if i % 2 == 0 { 0.4 } else { -0.4 }) * ages[j] } else { 0.0 }, n, 3);
        let d = DesignData { counts, n, m, x, p, avg_len: None, norm_factors: None };
        let f = fit_design(&d, 2).unwrap();
        // change over the range = c·β with c = (0, 5)
        let t = wald(&f, m, &[0.0, 5.0]);
        let de: Vec<f64> = (0..200).filter(|&i| t.padj[i] < 0.05).map(|i| if i % 2 == 0 { t.lfc[i] } else { -t.lfc[i] }).collect();
        assert!(de.len() > 150, "{}", de.len());
        let mean = de.iter().sum::<f64>() / de.len() as f64;
        assert!((mean - 2.0).abs() < 0.2, "{mean}");
        let fp = (200..n).filter(|&i| t.padj[i] < 0.05).count();
        assert!(fp < 30, "{fp}");
        // the same factors given as a matrix give the same fit
        let g = fit_design(&DesignData { norm_factors: Some(f.nf.clone()), ..d }, 2).unwrap();
        assert!(f.beta.iter().zip(&g.beta).all(|(a, b)| a == b || (a.is_nan() && b.is_nan())));
    }

    #[test]
    fn given_prior_moves_dispersions_to_the_truth() {
        // per-gene dispersions spread around the trend (x 1/4 .. x 4); 3 v 3, so the trend prior cannot follow them and a prior at
        // the truth can
        let rows: Vec<Vec<f64>> = (0..6).map(|j| vec![1.0, (j / 3) as f64]).collect();
        let (x, m, p) = cm(&rows);
        let n = 1500;
        let mut rng = Rng::new(11);
        let (mut counts, mut truth) = (vec![0.0; n * m], vec![0.0; n]);
        for i in 0..n {
            let mean = (rng.unif() * 5.0).exp() * 30.0;
            truth[i] = 0.05 * (4f64).powf(2.0 * rng.unif() - 1.0);
            for j in 0..m {
                counts[i + n * j] = rng.nbinom(mean, truth[i]);
            }
        }
        let d = DesignData { counts, n, m, x, p, avg_len: None, norm_factors: None };
        let err = |f: &DesignFit| util::median(&(0..n).filter(|&i| f.nz[i]).map(|i| (f.dispersion[i] / truth[i]).ln().abs()).collect::<Vec<_>>());
        let trend = fit_design(&d, 2).unwrap();
        let pr: Vec<[f64; 2]> = truth.iter().map(|a| [a.ln(), 0.05]).collect();
        let given = fit_design_prior(&d, 2, Some(&pr)).unwrap();
        assert!(trend.prior_extra.is_nan() && given.prior_extra < 0.1, "{}", given.prior_extra);
        assert!(err(&given) < 0.5 * err(&trend), "given {} trend {}", err(&given), err(&trend));
    }

    #[test]
    fn covariate_removes_a_confounded_group_effect() {
        // group A: 6 in batch 1, 2 in batch 2; group B: 2 in batch 1, 6 in batch 2; batch changes every gene by 1.5 log2, the group
        // nothing
        let batch: Vec<f64> = [vec![0.0; 6], vec![1.0; 2], vec![0.0; 2], vec![1.0; 6]].concat();
        let group: Vec<f64> = [vec![0.0; 8], vec![1.0; 8]].concat();
        let n = 1000;
        let rows_adj: Vec<Vec<f64>> = (0..16).map(|j| vec![1.0, batch[j], group[j]]).collect();
        let rows_naive: Vec<Vec<f64>> = (0..16).map(|j| vec![1.0, group[j]]).collect();
        let counts = simulate(&rows_adj, &|i, j| if i % 2 == 0 { 1.5 * batch[j] } else { -1.5 * batch[j] }, n, 5);
        let (xa, m, pa) = cm(&rows_adj);
        let (xn, _, pn) = cm(&rows_naive);
        let fa = fit_design(&DesignData { counts: counts.clone(), n, m, x: xa, p: pa, avg_len: None, norm_factors: None }, 2).unwrap();
        let fnv = fit_design(&DesignData { counts, n, m, x: xn, p: pn, avg_len: None, norm_factors: None }, 2).unwrap();
        // the naive group effect carries half the batch effect ((6 - 2) / 8 x 1.5 = 0.75 log2, its sign with the gene); adjusted ~0
        let ta = wald(&fa, m, &[0.0, 0.0, 1.0]);
        let tn = wald(&fnv, m, &[0.0, 1.0]);
        let mean_abs = |v: &[f64]| v.iter().filter(|x| x.is_finite()).map(|x| x.abs()).sum::<f64>() / v.iter().filter(|x| x.is_finite()).count() as f64;
        let (adj, naive) = (mean_abs(&ta.lfc), mean_abs(&tn.lfc));
        assert!(adj < 0.25, "adjusted |lfc| {adj}");
        assert!(naive > 0.5, "naive |lfc| {naive}");
        assert!(ta.padj.iter().filter(|&&q| q < 0.05).count() < 50);
    }

    #[test]
    fn block_factor_takes_out_the_pairs() {
        // 6 pairs (blocks) x 2 conditions; block effects large and gene-specific (one shift for all genes is taken out by the
        // normalisation), the first 150 of 1000 genes change by 1 log2 with the condition
        let mut rng = Rng::new(9);
        let n = 1000;
        let blk: Vec<f64> = (0..n * 6).map(|_| rng.normal() * 1.0).collect();
        let rows: Vec<Vec<f64>> = (0..12)
            .map(|j| {
                let (b, c) = (j / 2, (j % 2) as f64);
                let mut r = vec![1.0];
                r.extend((1..6).map(|k| if b == k { 1.0 } else { 0.0 }));
                r.push(c);
                r
            })
            .collect();
        let counts = simulate(&rows, &|i, j| blk[i * 6 + j / 2] + if i < 150 { (j % 2) as f64 } else { 0.0 }, n, 7);
        let (xb, m, pb) = cm(&rows);
        let rows_naive: Vec<Vec<f64>> = (0..12).map(|j| vec![1.0, (j % 2) as f64]).collect();
        let (xn, _, pn) = cm(&rows_naive);
        let fb = fit_design(&DesignData { counts: counts.clone(), n, m, x: xb, p: pb, avg_len: None, norm_factors: None }, 2).unwrap();
        let fnv = fit_design(&DesignData { counts, n, m, x: xn, p: pn, avg_len: None, norm_factors: None }, 2).unwrap();
        let mut c = vec![0.0; pb];
        c[pb - 1] = 1.0;
        let tb = wald(&fb, m, &c);
        let tn = wald(&fnv, m, &[0.0, 1.0]);
        let tp_b = (0..150).filter(|&i| tb.padj[i] < 0.05).count();
        let tp_n = (0..150).filter(|&i| tn.padj[i] < 0.05).count();
        assert!(tp_b > tp_n + 20, "block {tp_b}, naive {tp_n}");
        // the set test of the block coefficients finds the blocks in most genes
        let ts = wald_set(&fb, m, &[1, 2, 3, 4, 5]);
        assert_eq!(ts.df, 5);
        assert!(ts.padj.iter().filter(|&&q| q < 0.05).count() > 500);
    }
}
