//! Hidden factors of a design model (`hidden:` of the model or of one test; off by default): sample-level influences nobody
//! wrote down (a batch, tissue composition, RNA quality) that shift many units together, estimated from the data and added to the formula as numeric covariates.
//!
//! They are the shared directions of what the known design leaves over: every unit (a PSI on the logit scale, a gene or cell on the log
//! scale) is regressed on the union of the columns of all the model's tests (with a `random:` test's own coefficients per level), so no
//! tested effect, nor its difference between studies, can become a factor. The residuals are scaled to one spread per unit (its own,
//! drawn half way to the median unit's), winsorised at 3, and their sample x sample cross-product gives the factors (its leading
//! eigenvectors). `auto` keeps the leading ones whose share exceeds the largest share of the same residuals under random signs
//! (parallel analysis by sign flips): every value keeps its size, so a sample or a unit noisier than the others is no factor by itself (shuffling
//! would spread its noise and call it one). Neighbouring units, often of one gene and sharing reads, get the same signs.
//!
//! The factors are orthogonal to the known design: they take shared noise out of the tests, they do not move an estimate much, and
//! they cannot tell a hidden variable that follows the tested one from the effect itself. A `random:` factor is another thing: it is
//! known, and it is the effect, not the level, that differs between its levels.
//!
//! The factors come from the data the tests use, so the residual degrees of freedom overstate what is left; the tests' lfdr rests on
//! null labellings that carry the same factors (`perm::null_choice`).
use super::spec::{Dm, ModelSpec, Term, Var};
use super::{fit, linalg};
use anyhow::{bail, Result};

/// `hidden: auto`
pub const AUTO: usize = usize::MAX;
/// most units the estimate reads (evenly spaced over those given)
const MAX_UNITS: usize = 20_000;
/// null draws of the parallel analysis
const FLIPS: usize = 20;
/// consecutive units given the same signs
const BLOCK: usize = 8;

pub struct Hidden {
    /// scores of every factor over the samples (mean 0, variance 1)
    pub scores: Vec<Vec<f64>>,
    /// share of the residual variation of each
    pub share: Vec<f64>,
    pub units: usize,
}

/// Orthonormal basis (n long each) of the columns every test of the model uses
fn known(spec: &ModelSpec) -> Result<Vec<Vec<f64>>> {
    let mut basis = Vec::new();
    let mut add = |d: &Dm| {
        let cols: Vec<Vec<f64>> = (0..d.p).map(|k| (0..d.n).map(|i| d.x[i * d.p + k]).collect()).collect();
        fit::independent(&cols, &mut basis);
    };
    add(&spec.matrix(&spec.formula, None)?);
    for t in &spec.tests {
        add(&fit::plan(spec, t)?.full);
    }
    Ok(basis)
}

/// Sample x sample cross-product of the rows of `r` (units x n), its part within the known design taken out, eigenvalues as shares
fn directions(r: &[f64], n: usize, basis: &[Vec<f64>]) -> (Vec<f64>, Vec<Vec<f64>>) {
    let chunks: Vec<&[f64]> = r.chunks(n * 256).collect();
    let g = he_par::map(&chunks, |c| {
        let mut g = vec![0.0; n * n];
        for v in c.chunks(n) {
            for i in 0..n {
                for j in 0..=i {
                    g[i * n + j] += v[i] * v[j];
                }
            }
        }
        g
    });
    let mut a = vec![0.0; n * n];
    for g in g {
        a.iter_mut().zip(g).for_each(|(a, x)| *a += x);
    }
    for i in 0..n {
        for j in 0..i {
            a[j * n + i] = a[i * n + j];
        }
    }
    // (I - H) A (I - H): rows, then columns
    for _ in 0..2 {
        let rows: Vec<Vec<f64>> = a.chunks(n).map(|v| fit::residual(v, basis)).collect();
        a = (0..n * n).map(|x| rows[x % n][x / n]).collect();
    }
    let tot: f64 = (0..n).map(|i| a[i * n + i]).sum::<f64>().max(1e-300);
    let (val, vec) = linalg::eigen_sym(a, n);
    (val.iter().map(|v| v / tot).collect(), vec)
}

/// Factor on every sample's residuals that gives them the spread of its own noise D before the design was taken out: the D with
/// diag((I - H) D (I - H)) = the residuals' own sums of squares `a` (a noisy sample leaks into those it shares a mean with, and is
/// itself shrunk). Multiplicative updates, never negative.
fn noise_scale(a: &[f64], basis: &[Vec<f64>]) -> Vec<f64> {
    let n = a.len();
    let m2: Vec<f64> = (0..n * n).map(|x| ((x / n == x % n) as u8 as f64 - basis.iter().map(|b| b[x / n] * b[x % n]).sum::<f64>()).powi(2)).collect();
    let mut d = a.to_vec();
    for _ in 0..200 {
        let fit: Vec<f64> = m2.chunks(n).map(|m| m.iter().zip(&d).map(|(m, d)| m * d).sum()).collect();
        d.iter_mut().zip(a.iter().zip(&fit)).for_each(|(d, (a, f))| *d *= if *f > 1e-300 { a / f } else { 1.0 });
    }
    d.iter().zip(a).map(|(d, a)| if *a > 0.0 { (d / a).sqrt() } else { 1.0 }).collect()
}

/// The hidden factors of `z` (units x samples, row-major; units with a missing value are left out): `k` of them, or `AUTO`; at most a
/// quarter of the samples' residual degrees of freedom
pub fn estimate(spec: &ModelSpec, z: &[f64], k: usize) -> Result<Hidden> {
    let n = spec.n();
    let basis = known(spec)?;
    let most = n.saturating_sub(basis.len()) / 4;
    if k != AUTO && k > most {
        bail!("model: hidden {k}: at most {most} ({n} samples, {} known coefficients)", basis.len());
    }
    let full: Vec<&[f64]> = z.chunks(n).filter(|v| v.iter().all(|x| x.is_finite())).collect();
    let step = full.len().div_ceil(MAX_UNITS).max(1);
    let used: Vec<&[f64]> = full.into_iter().step_by(step).collect();
    if most == 0 || used.len() < 10 * n {
        return Ok(Hidden { scores: Vec::new(), share: Vec::new(), units: used.len() });
    }
    let df = (n - basis.len()) as f64;
    let res: Vec<Vec<f64>> = he_par::map(&used, |v| fit::residual(v, &basis));
    let sd: Vec<f64> = res.iter().map(|v| (v.iter().map(|x| x * x).sum::<f64>() / df).sqrt()).collect();
    let mut s = sd.clone();
    s.sort_by(f64::total_cmp);
    let med = s[s.len() / 2].max(1e-9);
    let mut r: Vec<f64> = res.iter().zip(&sd).flat_map(|(v, s)| v.iter().map(move |x| (x / (0.5 * (s + med))).clamp(-3.0, 3.0))).collect();
    let (val, vec) = directions(&r, n, &basis);
    let take = if k != AUTO {
        k
    } else {
        // the largest share under random signs: the bar for every rank (a noisy sample that leads there may come second here)
        let mut a = vec![0.0; n];
        r.chunks(n).for_each(|v| a.iter_mut().zip(v).for_each(|(a, x)| *a += x * x));
        let scale = noise_scale(&a, &basis);
        r.chunks_mut(n).for_each(|v| v.iter_mut().zip(&scale).for_each(|(x, s)| *x *= s));
        let mut top = 0.0f64;
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        for _ in 0..FLIPS {
            for block in r.chunks_mut(n * BLOCK) {
                for i in 0..n {
                    if i % 64 == 0 {
                        seed ^= seed << 13;
                        seed ^= seed >> 7;
                        seed ^= seed << 17;
                    }
                    if seed >> (i % 64) & 1 == 1 {
                        block.iter_mut().skip(i).step_by(n).for_each(|x| *x = -*x);
                    }
                }
            }
            let (v, _) = directions(&r, n, &basis);
            top = top.max(v[0]);
        }
        val.iter().take(most).take_while(|v| **v > top).count()
    };
    let scores = vec.into_iter().take(take).map(|v| v.iter().map(|x| x * (n as f64).sqrt()).collect()).collect();
    Ok(Hidden { scores, share: val.into_iter().take(take).collect(), units: used.len() })
}

/// The model with the hidden factors its tests ask for (`TestSpec::hidden`) estimated from `z` (`estimate`): covariates hidden1,
/// hidden2, ... of those tests' formulas only (a test without them, next to one with them, shows what they do), and a line for the
/// log. The model as it is when none asks.
pub fn add(spec: &ModelSpec, z: &[f64], what: &str) -> Result<(ModelSpec, Option<String>)> {
    let auto = spec.tests.iter().any(|t| t.hidden == AUTO);
    let most = spec.tests.iter().filter(|t| t.hidden != AUTO).map(|t| t.hidden).max().unwrap_or(0);
    if !spec.hidden() {
        return Ok((spec.clone(), None));
    }
    // the factors are nested: the largest number asked for serves every test
    let found = auto.then(|| estimate(spec, z, AUTO)).transpose()?;
    let n_auto = found.as_ref().map_or(0, |h| h.scores.len());
    let h = match found {
        Some(h) if most <= n_auto => h,
        _ => estimate(spec, z, most)?,
    };
    let mut s = spec.clone();
    for (i, v) in h.scores.iter().enumerate() {
        let name = format!("hidden{}", i + 1);
        s.vars.insert(name.clone(), Var::Num { v: v.clone() });
        for t in s.tests.iter_mut().filter(|t| i < if t.hidden == AUTO { n_auto } else { t.hidden }) {
            t.formula.terms.push(Term(vec![name.clone()]));
        }
    }
    let far = |v: &Vec<f64>| {
        let i = (0..v.len()).max_by(|&a, &b| v[a].abs().total_cmp(&v[b].abs())).unwrap_or(0);
        format!("largest in {} ({:+.1} sd)", spec.samples[i], v[i])
    };
    let each: Vec<String> = h.scores.iter().zip(&h.share).enumerate().map(|(i, (v, s))| format!("hidden{} {:.1} %, {}", i + 1, 100.0 * s, far(v))).collect();
    let list = if each.is_empty() { "none beyond chance".to_string() } else { each.join("; ") };
    Ok((s, Some(format!("hidden factors of the {what} ({} units, share of the variation the design leaves): {list}", h.units))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// a batch nobody named is found and nothing more; the tested groups are not
    #[test]
    fn finds_the_batch() {
        let n = 24;
        let mut vars = BTreeMap::new();
        vars.insert("g".to_string(), Var::Factor { levels: vec!["a".into(), "b".into()], idx: (0..n).map(|i| i % 2).collect() });
        let formula = super::super::spec::parse_formula("~ g", &mut vars).unwrap();
        let spec = ModelSpec {
            proj: String::new(),
            samples: (0..n).map(|i| i.to_string()).collect(),
            sample_group: vec!["x".into(); n],
            groups: vec!["x".into()],
            vars,
            formula,
            tests: Vec::new(),
            order_var: None,
            level_var: None,
            compat: None,
            alpha: None,
        };
        let mut seed = 7u64;
        let mut u = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as f64 / (1u64 << 53) as f64 - 0.5
        };
        let batch = |i: usize| if i % 8 < 4 { 1.0 } else { -1.0 };
        let z: Vec<f64> = (0..2000).flat_map(|_| { let (b, g) = (u(), 3.0 * u()); (0..n).map(|i| b * batch(i) + g * (i % 2) as f64 + u() + u()).collect::<Vec<_>>() }).collect();
        let h = estimate(&spec, &z, AUTO).unwrap();
        assert_eq!(h.scores.len(), 1);
        let r: f64 = h.scores[0].iter().enumerate().map(|(i, x)| x * batch(i)).sum::<f64>() / n as f64;
        assert!(r.abs() > 0.95, "{r}");
    }
}
