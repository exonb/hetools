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
//! State genes: a gene whose bulk level the fitted mixture misses by more than `state_fold` (log2), with enough reads, is a cell
//! state or a cell type the reference does not hold (a fetal program, a tumour, a metabolic switch). Left in, its reads go to
//! whichever type carries a trace of it and move that type's share. A gene missed so in at least `state_share` of the samples
//! (at least one) is the set's: dropped from every sample (the same genes for all, so groups stay comparable) and the fit
//! repeated until no gene is left out; their reads beyond the mixture's prediction are reported per sample as `unexplained`.
//! A gene only a few samples miss stays: dropping it from all for one outlier lets the dropped set grow with the number of
//! samples until the fit is hollow (540 mixed bulk samples: half the genes gone); what a sample alone misses is its own state,
//! reported as `own_state`. The fractions are those of the explained reads.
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
    /// drop the genes the fit misses by more than this (log2, fit v observed) in some sample; 0 = keep every gene
    pub state_fold: f64,
    /// reads (observed or fitted) a sample needs for its miss to count
    pub state_reads: f64,
    /// a gene is the set's state gene when at least this share of the samples (at least one) miss it
    pub state_share: f64,
}

impl Default for PrismOpts {
    fn default() -> Self {
        PrismOpts { sigma: 2.0, tol: 1e-8, max_iter: 5000, expr: false, pseudo: 1e-8, state_fold: 3.0, state_reads: 20.0, state_share: 0.05 }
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

/// The log-likelihoods of two θ in one pass over the genes
fn loglik2(nz: &[(usize, f64)], phi: &[f64], k: usize, a: &[f64], b: &[f64]) -> (f64, f64) {
    let (mut la, mut lb) = (0.0, 0.0);
    for &(g, x) in nz {
        let row = &phi[g * k..(g + 1) * k];
        let (mut da, mut db) = (0.0, 0.0);
        for t in 0..k {
            da += row[t] * a[t];
            db += row[t] * b[t];
        }
        la += x * da.max(1e-300).ln();
        lb += x * db.max(1e-300).ln();
    }
    (la, lb)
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
            let (lp, l2) = loglik2(nz, phi, k, &p1, &t2);
            if lp >= l2 {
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

/// The profile without the dropped genes, every type renormalised.
fn restrict(phi: &[f64], keep: &[bool], k: usize) -> Vec<f64> {
    let mut out = phi.to_vec();
    for (g, &on) in keep.iter().enumerate() {
        if !on {
            out[g * k..(g + 1) * k].iter_mut().for_each(|x| *x = 0.0);
        }
    }
    for t in 0..k {
        let s: f64 = (0..keep.len()).map(|g| out[g * k + t]).sum::<f64>().max(1e-300);
        (0..keep.len()).for_each(|g| out[g * k + t] /= s);
    }
    out
}

/// One fit on the kept genes: θ (first pass from `start`, reference update, second pass) and the updated profile. The likelihood
/// is concave in θ, so the start (the previous round's θ when genes were dropped) changes the number of steps, not the optimum.
fn fit(p: &Prepared, nzs: &[Vec<(usize, f64)>], phi0: &[f64], k: usize, start: &[Vec<f64>], o: &PrismOpts, log: &mut Vec<String>) -> (Vec<Vec<f64>>, Vec<f64>) {
    let ng = p.gene_id.len();
    let th: Vec<Vec<f64>> = he_par::map_range(nzs.len(), |i| theta(&nzs[i], phi0, k, &start[i], o));
    if o.sigma <= 0.0 {
        return (th, phi0.to_vec());
    }
    let zs = he_par::map_pieces(nzs.len(), |r| r.map(|i| allocate(&nzs[i], phi0, k, &th[i], ng)).reduce(add_alloc).unwrap_or_else(|| vec![vec![0.0; ng]; k]))
        .into_iter()
        .fold(vec![vec![0.0; ng]; k], add_alloc);
    let (phi, gam) = update(phi0, &zs, k, ng, o.sigma);
    let mut sg: Vec<f64> = gam.iter().map(|x| x.abs()).collect();
    sg.sort_by(f64::total_cmp);
    log.push(format!(
        "prism: reference updated per gene (sigma {}): |log factor| median {:.2}, 90% {:.2}, max {:.2}",
        o.sigma,
        sg[sg.len() / 2],
        sg[sg.len() * 9 / 10],
        sg[sg.len() - 1]
    ));
    let th = he_par::map_range(nzs.len(), |i| theta(&nzs[i], &phi, k, &th[i], o));
    (th, phi)
}

/// Fractions of every bulk sample (and with `o.expr` the expression inside every type).
pub fn run(p: &Prepared, o: &PrismOpts) -> Result<Decon> {
    let k = p.types.len();
    let ng = p.gene_id.len();
    let base = profile(p, o.pseudo);
    let mut keep = vec![true; ng];
    let mut dropped: Vec<(usize, f64)> = Vec::new();
    let mut log = p.log.clone();
    log.push(format!("prism: {} genes, {} samples, EM fixed point (SQUAREM)", ng, p.samples.len()));
    let mut start = vec![vec![1.0 / k as f64; k]; p.samples.len()];
    let (th, phi, nzs) = loop {
        let nzs: Vec<Vec<(usize, f64)>> =
            p.bulk_counts.iter().map(|c| c.iter().enumerate().filter(|&(g, &x)| x > 0.0 && keep[g]).map(|(g, &x)| (g, x)).collect()).collect();
        let (th, phi) = fit(p, &nzs, &restrict(&base, &keep, k), k, &start, o, &mut log);
        if o.state_fold <= 0.0 || dropped.len() > ng / 2 {
            break (th, phi, nzs);
        }
        // every kept gene: the samples that miss it by more than the fold, and the worst miss (the samples' kept reads summed once)
        let tot: Vec<f64> = nzs.iter().map(|nz| nz.iter().map(|v| v.1).sum()).collect();
        let need = ((o.state_share * nzs.len() as f64).ceil() as usize).max(1);
        let miss: Vec<(usize, f64)> = he_par::map_range(ng, |g| {
            if !keep[g] {
                return (0, 0.0);
            }
            let row = &phi[g * k..(g + 1) * k];
            (0..nzs.len()).fold((0, 0.0_f64), |(n, w), i| {
                let f = tot[i] * row.iter().zip(&th[i]).map(|(a, b)| a * b).sum::<f64>();
                let x = p.bulk_counts[i][g];
                let m = if x.max(f) < o.state_reads { 0.0 } else { ((x + 1.0) / (f + 1.0)).log2().abs() };
                (n + (m > o.state_fold) as usize, w.max(m))
            })
        });
        let new: Vec<(usize, f64)> = miss.iter().enumerate().filter(|(_, m)| m.0 >= need).map(|(g, m)| (g, m.1)).collect();
        if new.is_empty() {
            break (th, phi, nzs);
        }
        log.push(format!("prism: {} state genes the fit misses by more than 2^{} in at least {need} samples left out, refit", new.len(), o.state_fold));
        for &(g, _) in &new {
            keep[g] = false;
        }
        dropped.extend(new);
        start = th;
    };
    let stats: Vec<(f64, f64)> = he_par::map_range(nzs.len(), |i| {
            let (nz, t) = (&nzs[i], &th[i]);
            let n: f64 = nz.iter().map(|v| v.1).sum();
            let (fit, x): (Vec<f64>, Vec<f64>) =
                (0..ng).filter(|&g| keep[g]).map(|g| (n * (0..k).map(|u| phi[g * k + u] * t[u]).sum::<f64>(), p.bulk_counts[i][g])).unzip();
            fit_stats(&fit, &x)
        });
    // a sample's unexplained reads: what its dropped genes hold beyond what the fitted mixture predicts from the reference
    // (a protocol difference of these genes is in every sample alike: compare samples, not the absolute level)
    let unexplained: Vec<f64> = (0..nzs.len())
        .map(|i| {
            let c = &p.bulk_counts[i];
            let tot: f64 = c.iter().sum::<f64>().max(1e-300);
            dropped.iter().map(|&(g, _)| (c[g] - tot * base[g * k..(g + 1) * k].iter().zip(&th[i]).map(|(a, b)| a * b).sum::<f64>()).max(0.0)).sum::<f64>() / tot
        })
        .collect();
    // a sample's own states: the reads beyond the fit on kept genes it misses by more than the fold
    let own_state: Vec<f64> = he_par::map_range(nzs.len(), |i| {
        let c = &p.bulk_counts[i];
        let n: f64 = nzs[i].iter().map(|v| v.1).sum::<f64>().max(1e-300);
        (0..ng)
            .filter(|&g| keep[g])
            .map(|g| {
                let f = n * phi[g * k..(g + 1) * k].iter().zip(&th[i]).map(|(a, b)| a * b).sum::<f64>();
                let m = if c[g].max(f) < o.state_reads { 0.0 } else { ((c[g] + 1.0) / (f + 1.0)).log2().abs() };
                if m > o.state_fold { (c[g] - f).max(0.0) } else { 0.0 }
            })
            .sum::<f64>()
            / n
    });
    if !dropped.is_empty() {
        let mut u = unexplained.clone();
        u.sort_by(f64::total_cmp);
        log.push(format!("prism: {} state genes left out, unexplained reads per sample {:.3}..{:.3}", dropped.len(), u[0], u[u.len() - 1]));
    }
    let expr = o.expr.then(|| {
        let per: Vec<Vec<Vec<f64>>> = he_par::map_range(nzs.len(), |i| allocate(&nzs[i], &phi, k, &th[i], ng));
        // [sample][type][gene] -> [type][sample][gene]
        (0..k).map(|t| per.iter().map(|s| s[t].clone()).collect()).collect()
    });
    dropped.sort_by(|a, b| b.1.total_cmp(&a.1));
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
        unstable: dropped,
        unexplained,
        own_state,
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
