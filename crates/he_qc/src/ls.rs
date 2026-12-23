//! Least squares on a few columns of a small design (n samples): an orthonormal basis by modified Gram-Schmidt, dependent
//! columns dropped.

/// Orthonormal basis of the columns `cols` of the row-major `x` (n x p).
pub fn basis(x: &[f64], n: usize, p: usize, cols: &[usize]) -> Vec<Vec<f64>> {
    let mut q: Vec<Vec<f64>> = Vec::with_capacity(cols.len());
    for &c in cols {
        let mut v: Vec<f64> = (0..n).map(|i| x[i * p + c]).collect();
        let n0 = norm(&v);
        for b in &q {
            let d = dot(b, &v);
            v.iter_mut().zip(b).for_each(|(a, b)| *a -= d * b);
        }
        let n1 = norm(&v);
        if n1 > 1e-9 * n0.max(1.0) {
            v.iter_mut().for_each(|a| *a /= n1);
            q.push(v);
        }
    }
    q
}

/// The fitted values of `y` on the basis `q`.
pub fn fitted(y: &[f64], q: &[Vec<f64>]) -> Vec<f64> {
    let mut f = vec![0.0; y.len()];
    for b in q {
        let d = dot(b, y);
        f.iter_mut().zip(b).for_each(|(a, b)| *a += d * b);
    }
    f
}

/// The residual sum of squares of `y` on the basis `q`.
pub fn rss(y: &[f64], q: &[Vec<f64>]) -> f64 {
    let f = fitted(y, q);
    y.iter().zip(&f).map(|(a, b)| (a - b) * (a - b)).sum()
}

pub fn dot(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

fn norm(a: &[f64]) -> f64 {
    dot(a, a).sqrt()
}
