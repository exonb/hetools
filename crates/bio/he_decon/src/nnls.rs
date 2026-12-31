//! Non-negative least squares, min ||A x - b|| subject to x >= 0 (Lawson & Hanson 1974, active set), on the normal
//! equations: the deconvolution systems have many rows (genes) and few columns (cell types), so G = AᵀA (k x k) and
//! h = Aᵀb are formed once and every step is a k x k solve.
use he_stats::model::linalg::{chol_solve, cholesky};

/// Solve on the Gram form: `g` = AᵀA (row-major k x k), `h` = Aᵀb. Returns x >= 0.
pub fn nnls_gram(g: &[f64], h: &[f64], k: usize) -> Vec<f64> {
    let scale = (0..k).map(|i| g[i * k + i]).fold(0.0_f64, f64::max).max(1e-300);
    let tol = 1e-12 * scale;
    let mut x = vec![0.0; k];
    let mut passive = vec![false; k];
    let grad = |x: &[f64]| -> Vec<f64> { (0..k).map(|i| h[i] - (0..k).map(|j| g[i * k + j] * x[j]).sum::<f64>()).collect() };
    for _outer in 0..3 * k + 10 {
        let w = grad(&x);
        // the most violated constraint among the active (zero) variables
        let Some(j) = (0..k).filter(|&i| !passive[i] && w[i] > tol).max_by(|&a, &b| w[a].total_cmp(&w[b])) else { break };
        passive[j] = true;
        for _inner in 0..3 * k + 10 {
            let z = solve_passive(g, h, k, &passive);
            if (0..k).all(|i| !passive[i] || z[i] > 0.0) {
                x = z;
                break;
            }
            // step back to the boundary: the largest step keeping every passive variable >= 0
            let mut alpha = 1.0_f64;
            for i in 0..k {
                if passive[i] && z[i] <= 0.0 {
                    let d = x[i] - z[i];
                    if d > 0.0 {
                        alpha = alpha.min(x[i] / d);
                    }
                }
            }
            for i in 0..k {
                if passive[i] {
                    x[i] += alpha * (z[i] - x[i]);
                    if x[i] <= 1e-15 * scale.sqrt() {
                        x[i] = 0.0;
                        passive[i] = false;
                    }
                }
            }
        }
    }
    x.iter().map(|&v| v.max(0.0)).collect()
}

/// Unconstrained solve on the passive set (zeros elsewhere); a tiny ridge when the passive columns are collinear.
fn solve_passive(g: &[f64], h: &[f64], k: usize, passive: &[bool]) -> Vec<f64> {
    let idx: Vec<usize> = (0..k).filter(|&i| passive[i]).collect();
    let p = idx.len();
    let mut out = vec![0.0; k];
    if p == 0 {
        return out;
    }
    let mut a: Vec<f64> = (0..p * p).map(|t| g[idx[t / p] * k + idx[t % p]]).collect();
    let b: Vec<f64> = idx.iter().map(|&i| h[i]).collect();
    let diag_max = (0..p).map(|i| a[i * p + i]).fold(0.0_f64, f64::max).max(1e-300);
    let mut ridge = 0.0;
    let l = loop {
        if let Some(l) = cholesky(&a, p) {
            break l;
        }
        ridge = if ridge == 0.0 { 1e-12 * diag_max } else { ridge * 100.0 };
        for i in 0..p {
            a[i * p + i] += ridge;
        }
    };
    for (z, &i) in chol_solve(&l, p, &b).into_iter().zip(&idx) {
        out[i] = z;
    }
    out
}

/// AᵀA and Aᵀb of a row-major n x k matrix `a` with row weights `w` (each row scaled by w).
pub fn gram(a: &[f64], n: usize, k: usize, w: &[f64], b: &[f64]) -> (Vec<f64>, Vec<f64>) {
    let mut g = vec![0.0; k * k];
    let mut h = vec![0.0; k];
    for r in 0..n {
        let ww = w[r] * w[r];
        let row = &a[r * k..(r + 1) * k];
        for i in 0..k {
            let ai = row[i] * ww;
            if ai == 0.0 {
                continue;
            }
            h[i] += ai * b[r];
            for j in 0..k {
                g[i * k + j] += ai * row[j];
            }
        }
    }
    (g, h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovers_a_nonnegative_mix() {
        // 3 types, 6 genes, b = A [0.6, 0, 0.4]
        let a = [5.0, 0.1, 0.2, 0.3, 4.0, 0.1, 0.2, 0.2, 6.0, 1.0, 1.0, 0.5, 0.1, 3.0, 0.3, 2.0, 0.1, 1.0];
        let truth = [0.6, 0.0, 0.4];
        let b: Vec<f64> = (0..6).map(|r| (0..3).map(|c| a[r * 3 + c] * truth[c]).sum()).collect();
        let (g, h) = gram(&a, 6, 3, &[1.0; 6], &b);
        let x = nnls_gram(&g, &h, 3);
        for (u, v) in x.iter().zip(truth) {
            assert!((u - v).abs() < 1e-9, "{x:?}");
        }
    }

    #[test]
    fn clamps_a_negative_least_squares_solution() {
        // the unconstrained solution of this system has a negative second coordinate
        let a = [1.0, 1.0, 1.0, 2.0, 1.0, 3.0];
        let b = [2.0, 1.0, 0.0];
        let (g, h) = gram(&a, 3, 2, &[1.0; 3], &b);
        let x = nnls_gram(&g, &h, 2);
        assert!(x.iter().all(|&v| v >= 0.0));
        assert_eq!(x[1], 0.0);
        // with x1 = 0 the best x0 is the mean of b
        assert!((x[0] - 1.0).abs() < 1e-9, "{x:?}");
    }
}
