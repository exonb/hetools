//! BayesPrism-style deconvolution (Chu et al., Nat Cancer 2022), computed the InstaPrism way (Hu & Chikina 2024): the
//! posterior mean of the fractions by a fixed-point (EM) iteration on the multinomial mixture instead of Gibbs sampling.
//!
//! Every read of gene g in bulk sample i comes from a type k with probability θ_ik φ_kg / Σ_l θ_il φ_lg (φ_k = the
//! reference profile of type k). EM: allocate each gene's reads over the types (Z_igk), θ_ik = Σ_g Z_igk / N_i; accelerated
//! with SQUAREM (Varadhan & Roland 2008), every proposal checked against the plain step's likelihood.
//!
//! Reference update (BayesPrism's step for the non-malignant types): the reference and the bulk differ gene-wise by protocol
//! (single-nucleus vs whole tissue, intron-inclusive vs exonic counting, 3' tags vs full length). One log factor γ_g per gene,
//! shared by all types, φ̃_kg ∝ φ_kg e^γ_g, with a normal prior γ_g ~ N(0, σ²), fitted to the reads the first pass gave
//! each type in all samples; then θ again on φ̃. The factor is shared by the types, so it cannot move the fractions by
//! itself: it removes the part of the mismatch every type shares.
//!
//! The Z of the last pass is the expression of every gene inside every type in each bulk sample (`expr/<type>.csv`).
//! The fractions are RNA (read) shares; cell shares with the RNA per cell of the reference.
use crate::{convert, fit_stats, Decon, Kind, Prepared};
use anyhow::Result;

#[derive(Clone, Debug)]
pub struct PrismOpts {
    /// SD of the log gene factor of the reference update (BayesPrism: 2); 0 = no update
    pub sigma: f64,
    pub tol: f64,
    pub max_iter: usize,
    /// keep the per-sample expression of every type
    pub expr: bool,
    /// floor of a reference profile entry (before renormalising)
    pub pseudo: f64,
}

impl Default for PrismOpts {
    fn default() -> Self {
        PrismOpts { sigma: 2.0, tol: 1e-8, max_iter: 5000, expr: false, pseudo: 1e-8 }
    }
}

/// gene-major profile phi[g*k + t], each type summing to 1
pub(crate) fn profile(p: &Prepared, pseudo: f64) -> Vec<f64> {
    let k = p.types.len();
    let ng = p.gene_id.len();
    let mut phi = vec![0.0; ng * k];
    for t in 0..k {
        let tot: f64 = p.ref_counts[t].iter().sum::<f64>().max(1e-300);
        let v: Vec<f64> = p.ref_counts[t].iter().map(|c| (c / tot).max(pseudo)).collect();
        let s: f64 = v.iter().sum();
        for g in 0..ng {
            phi[g * k + t] = v[g] / s;
        }
    }
    phi
}

/// One EM step; returns the new θ and the log-likelihood of the old one.
fn em_step(nz: &[(usize, f64)], phi: &[f64], k: usize, th: &[f64], n: f64) -> (Vec<f64>, f64) {
    let mut acc = vec![0.0; k];
    let mut ll = 0.0;
    for &(g, x) in nz {
        let row = &phi[g * k..(g + 1) * k];
        let den: f64 = row.iter().zip(th).map(|(a, b)| a * b).sum::<f64>().max(1e-300);
        ll += x * den.ln();
        let f = x / den;
        for t in 0..k {
            acc[t] += f * row[t];
        }
    }
    ((0..k).map(|t| th[t] * acc[t] / n).collect(), ll)
}

fn loglik(nz: &[(usize, f64)], phi: &[f64], k: usize, th: &[f64]) -> f64 {
    nz.iter().map(|&(g, x)| x * phi[g * k..(g + 1) * k].iter().zip(th).map(|(a, b)| a * b).sum::<f64>().max(1e-300).ln()).sum()
}

fn project(v: &mut [f64]) {
    for x in v.iter_mut() {
        if !x.is_finite() || *x < 1e-12 {
            *x = 1e-12;
        }
    }
    let s: f64 = v.iter().sum();
    for x in v.iter_mut() {
        *x /= s;
    }
}

/// θ of one sample by SQUAREM-accelerated EM, from `start`.
pub(crate) fn theta(nz: &[(usize, f64)], phi: &[f64], k: usize, start: &[f64], o: &PrismOpts) -> Vec<f64> {
    let n: f64 = nz.iter().map(|x| x.1).sum::<f64>().max(1e-300);
    let mut th = start.to_vec();
    let mut evals = 0;
    while evals < o.max_iter {
        let (t1, _) = em_step(nz, phi, k, &th, n);
        let (t2, _) = em_step(nz, phi, k, &t1, n);
        evals += 2;
        let r: Vec<f64> = t1.iter().zip(&th).map(|(a, b)| a - b).collect();
        let v: Vec<f64> = t2.iter().zip(&t1).zip(&r).map(|((a, b), c)| a - b - c).collect();
        let (rn, vn) = (r.iter().map(|x| x * x).sum::<f64>().sqrt(), v.iter().map(|x| x * x).sum::<f64>().sqrt());
        let mut next = t2.clone();
        if vn > 0.0 {
            let alpha = -(rn / vn).max(1.0);
            let mut prop: Vec<f64> = th.iter().zip(&r).zip(&v).map(|((t, r), v)| t - 2.0 * alpha * r + alpha * alpha * v).collect();
            project(&mut prop);
            // a stabilising EM step from the proposal, kept only if it beats the plain double step
            let (p1, _) = em_step(nz, phi, k, &prop, n);
            evals += 1;
            if loglik(nz, phi, k, &p1) >= loglik(nz, phi, k, &t2) {
                next = p1;
            }
        }
        let moved = next.iter().zip(&th).map(|(a, b)| (a - b).abs()).fold(0.0_f64, f64::max);
        th = next;
        if moved < o.tol {
            // a small step is not the optimum when an extrapolation parked a type at the floor: there the EM update is
            // multiplicative (θ_t · m_t) and crawls. Optimality (KKT): the multiplier m_t = 1 for θ_t > 0, m_t <= 1 for
            // θ_t = 0. A type at the floor with m_t > 1 is put back in and the iteration goes on.
            let (t1, _) = em_step(nz, phi, k, &th, n);
            let mut revived = false;
            for t in 0..k {
                let m = t1[t] / th[t].max(1e-300);
                if th[t] < 1e-6 && m > 1.0 + 1e-4 {
                    th[t] = 1e-4;
                    revived = true;
                }
            }
            if !revived {
                break;
            }
            project(&mut th);
        }
    }
    th
}

/// The reads of each gene given to every type: z[t][g].
fn allocate(nz: &[(usize, f64)], phi: &[f64], k: usize, th: &[f64], ng: usize) -> Vec<Vec<f64>> {
    let mut z = vec![vec![0.0; ng]; k];
    for &(g, x) in nz {
        let row = &phi[g * k..(g + 1) * k];
        let den: f64 = row.iter().zip(th).map(|(a, b)| a * b).sum::<f64>().max(1e-300);
        for t in 0..k {
            z[t][g] = x * row[t] * th[t] / den;
        }
    }
    z
}

/// The gene factors γ from the reads per gene and type summed over the samples (zs[t][g]), and the updated profile.
fn update(phi: &[f64], zs: &[Vec<f64>], k: usize, ng: usize, sigma: f64) -> (Vec<f64>, Vec<f64>) {
    let s2 = sigma * sigma;
    let a: Vec<f64> = (0..ng).map(|g| (0..k).map(|t| zs[t][g]).sum()).collect();
    let tt: Vec<f64> = (0..k).map(|t| zs[t].iter().sum()).collect();
    let mut gam = vec![0.0_f64; ng];
    let mut norm = vec![1.0; k];
    for _ in 0..50 {
        let b: Vec<f64> = (0..ng).map(|g| (0..k).map(|t| tt[t] * phi[g * k + t] / norm[t]).sum()).collect();
        let moved = he_par::map_owned(gam.iter_mut().enumerate().collect(), |(g, y): (usize, &mut f64)| {
                // A - e^γ B - γ/σ² = 0: decreasing in γ, one root; Newton with a step cap
                let old = *y;
                for _ in 0..60 {
                    let e = y.exp() * b[g];
                    let f = a[g] - e - *y / s2;
                    let step = (f / (e + 1.0 / s2)).clamp(-5.0, 5.0);
                    *y += step;
                    if step.abs() < 1e-10 {
                        break;
                    }
                }
                (*y - old).abs()
            })
            .into_iter()
            .fold(0.0, f64::max);
        for t in 0..k {
            norm[t] = (0..ng).map(|g| phi[g * k + t] * gam[g].exp()).sum();
        }
        if moved < 1e-7 {
            break;
        }
    }
    let mut out = vec![0.0; ng * k];
    for g in 0..ng {
        for t in 0..k {
            out[g * k + t] = phi[g * k + t] * gam[g].exp() / norm[t];
        }
    }
    (out, gam)
}

/// Fractions of every bulk sample (and with `o.expr` the expression inside every type).
pub fn run(p: &Prepared, o: &PrismOpts) -> Result<Decon> {
    let k = p.types.len();
    let ng = p.gene_id.len();
    let mut phi = profile(p, o.pseudo);
    let nzs: Vec<Vec<(usize, f64)>> = p.bulk_counts.iter().map(|c| c.iter().enumerate().filter(|(_, &x)| x > 0.0).map(|(g, &x)| (g, x)).collect()).collect();
    let flat = vec![1.0 / k as f64; k];
    let mut th: Vec<Vec<f64>> = he_par::map(&nzs, |nz| theta(nz, &phi, k, &flat, o));
    let mut log = p.log.clone();
    log.push(format!("prism: {} genes, {} samples, EM fixed point (SQUAREM)", ng, p.samples.len()));
    if o.sigma > 0.0 {
        let zs = he_par::map_pieces(nzs.len(), |r| r.map(|i| allocate(&nzs[i], &phi, k, &th[i], ng)).reduce(add_alloc).unwrap_or_else(|| vec![vec![0.0; ng]; k]))
            .into_iter()
            .fold(vec![vec![0.0; ng]; k], add_alloc);
        let (phi2, gam) = update(&phi, &zs, k, ng, o.sigma);
        let mut sg: Vec<f64> = gam.iter().map(|x| x.abs()).collect();
        sg.sort_by(f64::total_cmp);
        log.push(format!(
            "prism: reference updated per gene (sigma {}): |log factor| median {:.2}, 90% {:.2}, max {:.2}",
            o.sigma,
            sg[sg.len() / 2],
            sg[sg.len() * 9 / 10],
            sg[sg.len() - 1]
        ));
        phi = phi2;
        th = he_par::map_range(nzs.len(), |i| theta(&nzs[i], &phi, k, &th[i], o));
    }
    let stats: Vec<(f64, f64)> = he_par::map_range(nzs.len(), |i| {
            let (nz, t, x) = (&nzs[i], &th[i], &p.bulk_counts[i]);
            let n: f64 = nz.iter().map(|v| v.1).sum();
            let fit: Vec<f64> = (0..ng).map(|g| n * (0..k).map(|u| phi[g * k + u] * t[u]).sum::<f64>()).collect();
            fit_stats(&fit, x)
        });
    let expr = o.expr.then(|| {
        let per: Vec<Vec<Vec<f64>>> = he_par::map_range(nzs.len(), |i| allocate(&nzs[i], &phi, k, &th[i], ng));
        // [sample][type][gene] -> [type][sample][gene]
        (0..k).map(|t| per.iter().map(|s| s[t].clone()).collect()).collect()
    });
    Ok(Decon {
        method: "prism",
        samples: p.samples.clone(),
        types: p.types.clone(),
        alt: p.cell_size().map(|s| convert(&th, &s, Kind::Cells)),
        frac: th,
        kind: Kind::Rna,
        scale: vec![f64::NAN; p.samples.len()],
        r: stats.iter().map(|s| s.0).collect(),
        resid: stats.iter().map(|s| s.1).collect(),
        markers: vec![],
        unstable: vec![],
        expr,
        log,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn em_recovers_the_mix_of_two_profiles() {
        // 2 types over 4 genes; bulk = 1000 reads from 0.3 / 0.7
        let phi = [0.4, 0.1, 0.4, 0.1, 0.1, 0.4, 0.1, 0.4];
        let truth = [0.3, 0.7];
        let nz: Vec<(usize, f64)> = (0..4).map(|g| (g, 1000.0 * (phi[g * 2] * truth[0] + phi[g * 2 + 1] * truth[1]))).collect();
        let th = theta(&nz, &phi, 2, &[0.5, 0.5], &PrismOpts::default());
        assert!((th[0] - 0.3).abs() < 1e-6 && (th[1] - 0.7).abs() < 1e-6, "{th:?}");
    }
}

/// Two allocations summed (type x gene).
fn add_alloc(mut a: Vec<Vec<f64>>, b: Vec<Vec<f64>>) -> Vec<Vec<f64>> {
    for (x, y) in a.iter_mut().zip(b) {
        for (u, v) in x.iter_mut().zip(y) {
            *u += v;
        }
    }
    a
}
