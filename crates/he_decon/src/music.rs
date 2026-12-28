//! MuSiC (Wang et al., Nat Commun 2019), implemented from the paper: every reference sample (subject) gives its own
//! relative profile of each cell type; the basis is their mean, the cross-subject variance of each gene and type says how
//! far a bulk sample's cells may stray from it. Per bulk sample, a weighted NNLS on all shared genes,
//!
//! ```text
//!     y_g ≈ Σ_k a_k S_k x_gk,     weight_g = 1 / (ν + r_g² + Σ_k a_k² S_k² σ²_gk),
//! ```
//!
//! iterated until the proportions stop moving; S_k = RNA per cell of type k (UMI / cells of the reference), so the
//! normalised a are cell proportions. Genes that vary between subjects (and the genes the fit misses) weigh little.
//!
//! Condition-aware mode (the idea of MuSiC2, Fan et al. 2022: a healthy reference for diseased bulk): the genes whose
//! expression inside a cell type changes with the condition break the reference. Each round fits every sample, estimates
//! per gene the expression of every type in the control and in the other samples (NNLS of the gene over the samples on
//! their fitted mixtures), and drops the genes with the largest abundance-weighted cell-type change; until the proportions
//! settle.
use crate::{convert, fit_stats, nnls, Decon, Kind, Prepared};
use anyhow::{bail, Result};

#[derive(Clone, Debug)]
pub struct MusicOpts {
    /// variance floor (CPM²): no gene weighs more than 1 / ν. MuSiC's ν = 1e-4 is set on relative abundance x 100;
    /// on CPM (1e4 times that scale) the same floor is 1e-4 · (1e4)² = 1e4. A small floor lets the thousands of
    /// low-expressed genes, where single-nucleus and bulk differ most, decide the fit.
    pub nu: f64,
    /// stop when the proportions move less than this (sum of absolute changes)
    pub eps: f64,
    pub max_iter: usize,
    /// condition-aware mode: true for the control (reference-like) bulk samples
    pub ctrl: Option<Vec<bool>>,
    /// share of the remaining genes dropped per round
    pub drop_share: f64,
    pub max_rounds: usize,
    /// never keep fewer than this share of the genes
    pub min_keep: f64,
}

impl Default for MusicOpts {
    fn default() -> Self {
        MusicOpts { nu: 1e4, eps: 1e-4, max_iter: 1000, ctrl: None, drop_share: 0.05, max_rounds: 10, min_keep: 0.5 }
    }
}

/// The basis on the prepared genes: x[g*k + t] (CPM of the type's library), s2[g*k + t] = S_t² σ²_gt, cell size S.
struct Basis {
    x: Vec<f64>,
    s2: Vec<f64>,
    size: Vec<f64>,
    cells_known: bool,
    subjects: Vec<usize>,
}

fn basis(p: &Prepared) -> Basis {
    let k = p.types.len();
    let ng = p.gene_id.len();
    let (size, cells_known) = match p.cell_size() {
        Some(s) => {
            // relative sizes (the mean type = 1): only the ratios matter
            let m = s.iter().sum::<f64>() / k as f64;
            (s.iter().map(|v| v / m).collect(), true)
        }
        None => (vec![1.0; k], false),
    };
    let mut x = vec![0.0; ng * k];
    let mut s2 = vec![0.0; ng * k];
    let mut subjects = vec![0; k];
    if let Some(sm) = &p.ref_summary {
        // a built-in reference: the donors' mean profile (CPM) and variance as stored
        for t in 0..k {
            subjects[t] = sm.donors[t];
            for g in 0..ng {
                x[g * k + t] = 1e6 * p.ref_samples[t][0][g] / p.ref_umi[t][0];
                s2[g * k + t] = sm.var[t][g] * size[t] * size[t];
            }
        }
        return Basis { x, s2, size, cells_known, subjects };
    }
    for t in 0..k {
        let profs: Vec<Vec<f64>> = p.ref_samples[t]
            .iter()
            .zip(&p.ref_umi[t])
            .filter(|(_, &u)| u > 0.0)
            .map(|(s, &u)| s.iter().map(|c| 1e6 * c / u).collect())
            .collect();
        subjects[t] = profs.len();
        let n = profs.len().max(1) as f64;
        for g in 0..ng {
            let m = profs.iter().map(|v| v[g]).sum::<f64>() / n;
            x[g * k + t] = m;
            if profs.len() > 1 {
                let var = profs.iter().map(|v| (v[g] - m) * (v[g] - m)).sum::<f64>() / (n - 1.0);
                s2[g * k + t] = var * size[t] * size[t];
            }
        }
    }
    Basis { x, s2, size, cells_known, subjects }
}

/// One bulk sample: the coefficients a (cell proportions up to scale) on the genes `rows`.
fn fit_one(b: &Basis, k: usize, rows: &[usize], y: &[f64], o: &MusicOpts) -> Vec<f64> {
    let n = rows.len();
    let d: Vec<f64> = rows.iter().flat_map(|&g| (0..k).map(move |t| b.x[g * k + t] * b.size[t])).collect();
    let yy: Vec<f64> = rows.iter().map(|&g| y[g]).collect();
    let (gm, h) = nnls::gram(&d, n, k, &vec![1.0; n], &yy);
    let mut a = nnls::nnls_gram(&gm, &h, k);
    let norm = |a: &[f64]| -> Vec<f64> {
        let s: f64 = a.iter().sum();
        a.iter().map(|v| if s > 0.0 { v / s } else { 0.0 }).collect()
    };
    let mut w = vec![0.0; n];
    for _ in 0..o.max_iter {
        for (r, &g) in rows.iter().enumerate() {
            let fit: f64 = (0..k).map(|t| d[r * k + t] * a[t]).sum();
            let res = yy[r] - fit;
            let v: f64 = o.nu + res * res + (0..k).map(|t| a[t] * a[t] * b.s2[g * k + t]).sum::<f64>();
            w[r] = 1.0 / v.sqrt();
        }
        let (gm, h) = nnls::gram(&d, n, k, &w, &yy);
        let a2 = nnls::nnls_gram(&gm, &h, k);
        let moved: f64 = norm(&a).iter().zip(norm(&a2)).map(|(u, v)| (u - v).abs()).sum();
        a = a2;
        if moved < o.eps {
            break;
        }
    }
    a
}

/// MuSiC on every bulk sample (the condition-aware rounds when `mo.ctrl` is given).
pub fn run(p: &Prepared, mo: &MusicOpts) -> Result<Decon> {
    let k = p.types.len();
    let ng = p.gene_id.len();
    let b = basis(p);
    let mut log = p.log.clone();
    log.push(format!(
        "music: reference samples per type: {}",
        (0..k).map(|t| format!("{} {}", p.types[t], b.subjects[t])).collect::<Vec<_>>().join(", ")
    ));
    if b.subjects.iter().all(|&n| n < 2) {
        log.push("music: one reference sample per type: no cross-subject variance, the weights come from the residuals only".into());
    }
    if !b.cells_known {
        log.push("music: cells per type unknown (no mkdeg samples.csv): fractions are RNA shares, not cell shares".into());
    }
    let mut keep: Vec<bool> = (0..ng).map(|g| (0..k).any(|t| b.x[g * k + t] > 0.0)).collect();
    let mut unstable: Vec<(usize, f64)> = Vec::new();
    let fit_all = |keep: &[bool]| -> Vec<Vec<f64>> {
        let rows: Vec<usize> = (0..ng).filter(|&g| keep[g]).collect();
        he_par::map(&p.bulk, |y| fit_one(&b, k, &rows, y, mo))
    };
    let shares = |a: &[Vec<f64>]| -> Vec<Vec<f64>> {
        a.iter()
            .map(|v| {
                let s: f64 = v.iter().sum();
                v.iter().map(|x| if s > 0.0 { x / s } else { f64::NAN }).collect()
            })
            .collect()
    };
    let mut a = fit_all(&keep);
    if let Some(ctrl) = &mo.ctrl {
        if ctrl.len() != p.samples.len() {
            bail!("music: {} control flags for {} samples", ctrl.len(), p.samples.len());
        }
        let nc = ctrl.iter().filter(|&&c| c).count();
        let nx = ctrl.len() - nc;
        if nc < 2 || nx < 2 {
            bail!("music: the condition-aware fit needs at least 2 control and 2 other samples ({nc} / {nx})");
        }
        let n_all = keep.iter().filter(|&&x| x).count();
        for round in 0..mo.max_rounds {
            let kept = keep.iter().filter(|&&x| x).count();
            let n_drop = ((kept as f64 * mo.drop_share) as usize).min(kept.saturating_sub((n_all as f64 * mo.min_keep) as usize));
            if n_drop == 0 {
                break;
            }
            // mean RNA share of every type: a change in a type with little RNA cannot move the bulk much
            let rna: Vec<f64> = (0..k).map(|t| a.iter().map(|v| v[t] * b.size[t] / v.iter().zip(&b.size).map(|(x, s)| x * s).sum::<f64>().max(1e-300)).sum::<f64>() / a.len() as f64).collect();
            // per group, the design of the samples: their fitted mixtures a_it S_t
            let design = |want: bool| -> (Vec<usize>, Vec<f64>) {
                let idx: Vec<usize> = (0..ctrl.len()).filter(|&i| ctrl[i] == want).collect();
                let d = idx.iter().flat_map(|&i| (0..k).map(|t| a[i][t] * b.size[t]).collect::<Vec<_>>()).collect();
                (idx, d)
            };
            let (ic, dc) = design(true);
            let (ix, dx) = design(false);
            let (gc, _) = nnls::gram(&dc, ic.len(), k, &vec![1.0; ic.len()], &vec![0.0; ic.len()]);
            let (gx, _) = nnls::gram(&dx, ix.len(), k, &vec![1.0; ix.len()], &vec![0.0; ix.len()]);
            let at = |d: &[f64], idx: &[usize], g: usize| -> Vec<f64> {
                (0..k).map(|t| idx.iter().enumerate().map(|(r, &i)| d[r * k + t] * p.bulk[i][g]).sum()).collect()
            };
            let kept_g: Vec<usize> = (0..ng).filter(|&g| keep[g]).collect();
            let mut score: Vec<(f64, usize)> = he_par::map(&kept_g, |&g| {
                    let mc = nnls::nnls_gram(&gc, &at(&dc, &ic, g), k);
                    let mx = nnls::nnls_gram(&gx, &at(&dx, &ix, g), k);
                    let s = (0..k).map(|t| rna[t] * ((mx[t] + 1.0) / (mc[t] + 1.0)).log2().abs()).fold(0.0_f64, f64::max);
                    (s, g)
                });
            score.sort_by(|u, v| v.0.total_cmp(&u.0));
            for &(s, g) in score.iter().take(n_drop) {
                keep[g] = false;
                unstable.push((g, s));
            }
            let a2 = fit_all(&keep);
            let moved = shares(&a).iter().zip(shares(&a2)).map(|(u, v)| u.iter().zip(&v).map(|(x, y)| (x - y).abs()).sum::<f64>()).sum::<f64>() / a.len() as f64;
            a = a2;
            log.push(format!("music condition-aware round {}: dropped {} genes ({} kept), proportions moved {:.4}", round + 1, n_drop, kept - n_drop, moved));
            if moved < 1e-3 {
                break;
            }
        }
    }
    let rows: Vec<usize> = (0..ng).filter(|&g| keep[g]).collect();
    let stats: Vec<(f64, f64)> = p
        .bulk
        .iter()
        .zip(&a)
        .map(|(y, av)| {
            let fit: Vec<f64> = rows.iter().map(|&g| (0..k).map(|t| b.x[g * k + t] * b.size[t] * av[t]).sum()).collect();
            let obs: Vec<f64> = rows.iter().map(|&g| y[g]).collect();
            fit_stats(&fit, &obs)
        })
        .collect();
    log.push(format!("music: {} genes in the final fit", rows.len()));
    let frac = shares(&a);
    let kind = if b.cells_known { Kind::Cells } else { Kind::Rna };
    Ok(Decon {
        method: "music",
        samples: p.samples.clone(),
        types: p.types.clone(),
        alt: b.cells_known.then(|| convert(&frac, &b.size, Kind::Rna)),
        frac,
        kind,
        // the fitted RNA level relative to the bulk (Σ a_k S_k; ~1 when the reference covers the bulk), as NNLS's scale
        scale: a.iter().map(|v| v.iter().zip(&b.size).map(|(x, s)| x * s).sum()).collect(),
        r: stats.iter().map(|s| s.0).collect(),
        resid: stats.iter().map(|s| s.1).collect(),
        markers: vec![],
        unstable,
        unexplained: vec![f64::NAN; p.samples.len()],
        own_state: vec![f64::NAN; p.samples.len()],
        expr: None,
        log,
    })
}
