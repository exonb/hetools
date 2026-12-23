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
    for i in 0..p {
        for j in 0..=i {
            let mut s = a[i * p + j];
            for k in 0..j {
                s -= l[i * p + k] * l[j * p + k];
            }
            if i == j {
                if !(s > 1e-300) {
                    return None;
                }
                l[i * p + i] = s.sqrt();
            } else {
                l[i * p + j] = s / l[j * p + j];
            }
        }
    }
    Some(l)
}

/// Solve L Lᵀ x = b.
pub fn chol_solve(l: &[f64], p: usize, b: &[f64]) -> Vec<f64> {
    let mut y = vec![0.0; p];
    for i in 0..p {
        let mut s = b[i];
        for k in 0..i {
            s -= l[i * p + k] * y[k];
        }
        y[i] = s / l[i * p + i];
    }
    let mut x = vec![0.0; p];
    for i in (0..p).rev() {
        let mut s = y[i];
        for k in i + 1..p {
            s -= l[k * p + i] * x[k];
        }
        x[i] = s / l[i * p + i];
    }
    x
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
    let mut a = vec![0.0; p * p];
    let mut b = vec![0.0; p];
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
    (a, b)
}
