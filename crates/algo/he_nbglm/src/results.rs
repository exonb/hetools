//! Wald test of a two-level contrast, Cook's-distance flagging, and independent filtering on the mean of normalised counts
//! (Love et al. 2014, "Methods: Wald test", "Automatic independent filtering"; Bourgon, Gentleman & Huber 2010).

use he_math::distribution::{ContinuousCDF, FisherSnedecor};

use crate::util::{bh, p_two_sided, quantile_sorted};
use crate::{Data, Fit, Res};

/// Nominal FDR at which the filter threshold is chosen.
pub const FILTER_ALPHA: f64 = 0.1;
const FILTER_STEPS: usize = 50;

/// Contrast vector for level `a` versus level `b` in the intercept + indicator parametrisation (level 0 = reference).
fn contrast(a: usize, b: usize, p: usize) -> Vec<f64> {
    let mut c = vec![0.0; p];
    if a > 0 {
        c[a] += 1.0;
    }
    if b > 0 {
        c[b] -= 1.0;
    }
    c
}

/// Threshold on the filter statistic that maximises the discoveries, robust to noise: the rejection counts over a quantile grid
/// are smoothed with a running mean, and the first threshold whose count comes within one residual standard deviation of the
/// smoothed maximum is taken. Returns (quantile, threshold value, kept rows).
pub(crate) fn independent_filter(stat: &[f64], p: &[f64]) -> (f64, f64, Vec<bool>) {
    let n = stat.len();
    let mut sorted: Vec<f64> = stat.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let lower = stat.iter().filter(|&&s| s == 0.0).count() as f64 / n.max(1) as f64;
    let upper = if lower < 0.95 { 0.95 } else { 1.0 };
    let thetas: Vec<f64> = (0..FILTER_STEPS).map(|k| lower + (upper - lower) * k as f64 / (FILTER_STEPS - 1) as f64).collect();
    let cuts: Vec<f64> = thetas.iter().map(|&t| quantile_sorted(&sorted, t)).collect();
    let rejections: Vec<f64> = cuts
        .iter()
        .map(|&cut| {
            let sub: Vec<f64> = (0..n).map(|i| if stat[i] >= cut { p[i] } else { f64::NAN }).collect();
            bh(&sub).iter().filter(|&&q| q < FILTER_ALPHA).count() as f64
        })
        .collect();
    let best = if rejections.iter().all(|&r| r == 0.0) {
        0
    } else {
        let k = rejections.len();
        let smooth: Vec<f64> = (0..k)
            .map(|i| {
                let (a, b) = (i.saturating_sub(2), (i + 2).min(k - 1));
                rejections[a..=b].iter().sum::<f64>() / (b - a + 1) as f64
            })
            .collect();
        let resid: Vec<f64> = (0..k).map(|i| rejections[i] - smooth[i]).collect();
        let rm = resid.iter().sum::<f64>() / k as f64;
        let sd = (resid.iter().map(|r| (r - rm).powi(2)).sum::<f64>() / (k - 1) as f64).sqrt();
        let target = smooth.iter().cloned().fold(f64::NEG_INFINITY, f64::max) - sd;
        (0..k).find(|&i| rejections[i] > target).unwrap_or(0)
    };
    let cut = cuts[best];
    (thetas[best], cut, stat.iter().map(|&s| s >= cut).collect())
}

pub fn results(d: &Data, f: &Fit, a: usize, b: usize) -> Res {
    let (n, p) = (d.n, f.p);
    let c = contrast(a, b, p);
    let ln2 = std::f64::consts::LN_2;
    let cutoff = if d.m > p { FisherSnedecor::new(p as f64, (d.m - p) as f64).map(|fd| fd.inverse_cdf(0.99)).unwrap_or(f64::INFINITY) } else { f64::INFINITY };
    let mut lfc = vec![f64::NAN; n];
    let mut se = vec![f64::NAN; n];
    let mut stat = vec![f64::NAN; n];
    let mut pvalue = vec![f64::NAN; n];
    let mut cooks_outlier = 0;
    for i in 0..n {
        if !f.nz[i] {
            continue;
        }
        let beta: Vec<f64> = (0..p).map(|k| f.beta[i + n * k] * ln2).collect();
        let cov = &f.cov[i * p * p..(i + 1) * p * p];
        let est: f64 = (0..p).map(|k| c[k] * beta[k]).sum();
        let var: f64 = (0..p).map(|r| c[r] * (0..p).map(|k| cov[r * p + k] * c[k]).sum::<f64>()).sum();
        lfc[i] = est / ln2;
        se[i] = var.sqrt() / ln2;
        stat[i] = est / var.sqrt();
        pvalue[i] = p_two_sided(stat[i]);
        if f.max_cooks[i] > cutoff {
            pvalue[i] = f64::NAN;
            cooks_outlier += 1;
        }
    }
    let (theta, cut, keep) = independent_filter(&f.base_mean, &pvalue);
    let kept: Vec<f64> = (0..n).map(|i| if keep[i] { pvalue[i] } else { f64::NAN }).collect();
    let padj = bh(&kept);
    Res { lfc, se, stat, pvalue, padj, cooks_outlier, filter_theta: theta, filter_cutoff: cut }
}
