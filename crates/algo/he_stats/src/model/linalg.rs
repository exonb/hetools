//! Small dense linear algebra for the per-unit GLMs (p is a handful of columns).

/// Numerical rank of a row-major n x p matrix (modified Gram-Schmidt on the columns).
pub fn rank(x: &[f64], n: usize, p: usize) -> usize {
    let mut q: Vec<Vec<f64>> = Vec::new();
    for c in 0..p {
        let mut v: Vec<f64> = (0..n).map(|i| x[i * p + c]).collect();
        let norm0 = v.iter().map(|a| a * a).sum::<f64>().sqrt();
        for b in &q {
            let d: f64 = v.iter().zip(b).map(|(a, b)| a * b).sum();
            for (a, bb) in v.iter_mut().zip(b) {
                *a -= d * bb;
            }
        }
        let norm = v.iter().map(|a| a * a).sum::<f64>().sqrt();
        if norm > 1e-9 * norm0.max(1.0) {
            q.push(v.iter().map(|a| a / norm).collect());
        }
    }
    q.len()
}

/// Cholesky factor (lower, row-major p x p) of a symmetric positive definite matrix.
pub fn cholesky(a: &[f64], p: usize) -> Option<Vec<f64>> {
    let mut l = vec![0.0; p * p];
    cholesky_into(a, p, &mut l).then_some(l)
}

/// `cholesky` into `l` (p x p, overwritten); false: not positive definite.
pub fn cholesky_into(a: &[f64], p: usize, l: &mut [f64]) -> bool {
    l[..p * p].fill(0.0);
    for i in 0..p {
        for j in 0..=i {
            let mut s = a[i * p + j];
            for k in 0..j {
                s -= l[i * p + k] * l[j * p + k];
            }
            if i == j {
                if !(s > 1e-300) {
                    return false;
                }
                l[i * p + i] = s.sqrt();
            } else {
                l[i * p + j] = s / l[j * p + j];
            }
        }
    }
    true
}

/// Solve L Lᵀ x = b.
pub fn chol_solve(l: &[f64], p: usize, b: &[f64]) -> Vec<f64> {
    let (mut y, mut x) = (vec![0.0; p], vec![0.0; p]);
    chol_solve_into(l, p, b, &mut y, &mut x);
    x
}

/// `chol_solve` into `x` (`y`: scratch of p).
pub fn chol_solve_into(l: &[f64], p: usize, b: &[f64], y: &mut [f64], x: &mut [f64]) {
    for i in 0..p {
        let mut s = b[i];
        for k in 0..i {
            s -= l[i * p + k] * y[k];
        }
        y[i] = s / l[i * p + i];
    }
    for i in (0..p).rev() {
        let mut s = y[i];
        for k in i + 1..p {
            s -= l[k * p + i] * x[k];
        }
        x[i] = s / l[i * p + i];
    }
}

/// Inverse from the Cholesky factor.
pub fn chol_inv(l: &[f64], p: usize) -> Vec<f64> {
    let mut inv = vec![0.0; p * p];
    for c in 0..p {
        let mut e = vec![0.0; p];
        e[c] = 1.0;
        let x = chol_solve(l, p, &e);
        for r in 0..p {
            inv[r * p + c] = x[r];
        }
    }
    inv
}

/// Xᵀ W X (+ ridge on the diagonal except the intercept column 0) and Xᵀ W z.
pub fn weighted_normal(x: &[f64], n: usize, p: usize, w: &[f64], z: &[f64], ridge: f64) -> (Vec<f64>, Vec<f64>) {
    let (mut a, mut b) = (vec![0.0; p * p], vec![0.0; p]);
    weighted_normal_into(x, n, p, w, z, ridge, &mut a, &mut b);
    (a, b)
}

/// `weighted_normal` into `a` (p x p) and `b` (p), both overwritten.
#[allow(clippy::too_many_arguments)]
pub fn weighted_normal_into(x: &[f64], n: usize, p: usize, w: &[f64], z: &[f64], ridge: f64, a: &mut [f64], b: &mut [f64]) {
    a[..p * p].fill(0.0);
    b[..p].fill(0.0);
    for i in 0..n {
        if w[i] <= 0.0 {
            continue;
        }
        let r = &x[i * p..(i + 1) * p];
        for j in 0..p {
            let wj = w[i] * r[j];
            b[j] += wj * z[i];
            for k in 0..=j {
                a[j * p + k] += wj * r[k];
            }
        }
    }
    for j in 0..p {
        for k in 0..j {
            a[k * p + j] = a[j * p + k];
        }
    }
    for j in 1..p {
        a[j * p + j] += ridge;
    }
}

/// Eigenvalues (largest first) and unit eigenvectors of a symmetric n x n matrix (cyclic Jacobi rotations)
pub fn eigen_sym(mut a: Vec<f64>, n: usize) -> (Vec<f64>, Vec<Vec<f64>>) {
    let mut v = vec![0.0; n * n];
    for i in 0..n {
        v[i * n + i] = 1.0;
    }
    let size: f64 = a.iter().map(|x| x * x).sum();
    for _ in 0..60 {
        let off: f64 = (0..n * n).filter(|x| x / n != x % n).map(|x| a[x] * a[x]).sum();
        if off <= 1e-18 * size {
            break;
        }
        for p in 0..n {
            for q in p + 1..n {
                let g = a[p * n + q];
                if g.abs() < 1e-300 {
                    continue;
                }
                let h = (a[q * n + q] - a[p * n + p]) / (2.0 * g);
                let t = if h >= 0.0 { 1.0 } else { -1.0 } / (h.abs() + (h * h + 1.0).sqrt());
                let c = 1.0 / (t * t + 1.0).sqrt();
                let s = t * c;
                for k in 0..n {
                    let (x, y) = (a[k * n + p], a[k * n + q]);
                    (a[k * n + p], a[k * n + q]) = (c * x - s * y, s * x + c * y);
                }
                for k in 0..n {
                    let (x, y) = (a[p * n + k], a[q * n + k]);
                    (a[p * n + k], a[q * n + k]) = (c * x - s * y, s * x + c * y);
                }
                // the eigenvectors are the rows of v
                for k in 0..n {
                    let (x, y) = (v[p * n + k], v[q * n + k]);
                    (v[p * n + k], v[q * n + k]) = (c * x - s * y, s * x + c * y);
                }
            }
        }
    }
    let mut ix: Vec<usize> = (0..n).collect();
    ix.sort_by(|&i, &j| a[j * n + j].total_cmp(&a[i * n + i]));
    (ix.iter().map(|&i| a[i * n + i]).collect(), ix.iter().map(|&i| v[i * n..(i + 1) * n].to_vec()).collect())
}
