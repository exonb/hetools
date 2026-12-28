//! Per-unit fits and tests (devdoc/SPEC_MODEL.md §2–4): binomial events (QL or beta-binomial) and
//! Dirichlet-multinomial units, with PSI-scale effect sizes.
use super::dm;
use super::glm::{self, Fit};
use super::spec::{Dm, ModelSpec, Set, TestKind, TestSpec, Var};
use crate::stats::{bh, chisq_sf};
use super::spec::Term;
use anyhow::{bail, Result};

/// What the effect size of a test is. [M-4]
#[derive(Clone, Debug)]
pub enum Effect {
    /// average PSI change per unit of `var` (fitted at max minus min, divided by the range);
    /// `by` = factor whose levels get their own slope
    Slope { var: String, lo: f64, hi: f64, by: Option<String> },
    /// slope in the last level of `by` minus slope in its reference level
    SlopeDiff { var: String, lo: f64, hi: f64, by: String },
    /// marginal means of every level; effect = max − min
    Levels { factor: String },
    /// marginal mean of a minus b
    Contrast { factor: String, a: usize, b: usize },
    /// interaction of two factors: the difference of differences of the fitted cell means (PSI). For every level i > 0 of `a` and
    /// j > 0 of `b`: (m[i][j] - m[i][0]) - (m[0][j] - m[0][0]); effect = the one of largest size, signed (2 x 2: the only one)
    Interaction { a: String, b: String, na: usize, nb: usize },
    /// `random:` test of `factor` (level a minus b) within every level of `by`: the random-effects mean of the levels' differences
    /// (`meta`); the alt matrices are the cells (level k of `by`, a) and (k, b) in turn
    Meta { factor: String, a: usize, b: usize, by: String },
    /// `random:` test of anything else (a slope, a curve, a factor of more levels, an interaction): the largest change of the PSI along
    /// the random-effects mean of the tested columns, signed (`meta::Set::ends`)
    MetaSet,
    /// coefficient only (polynomial terms, mixed sets)
    Coef,
}

/// Matrices of one test, shared by all units.
#[derive(Clone)]
pub struct TestPlan {
    pub spec: TestSpec,
    pub full: Dm,
    pub red: Dm,
    /// Wald contrast vector on the full model (Coef / Contrast tests, or a single dropped column)
    pub wald: Option<Vec<f64>>,
    pub use_wald: bool,
    /// full-model columns removed by a `drop` test (multi-df Wald, M-3c2)
    pub drop_cols: Vec<usize>,
    pub effect: Effect,
    /// override matrices: Slope/SlopeDiff -> [lo, hi]; Levels -> one per level; Contrast -> [a, b]
    pub alt: Vec<Dm>,
    /// rows of every level of `by` (slopes per level)
    pub by_rows: Vec<(String, Vec<usize>)>,
    pub levels: Vec<String>,
    pub range: f64,
    /// Levels effects of an ordered factor: level indices in dose order and their positions [M-4g]
    pub level_order: Vec<usize>,
    pub level_x: Vec<f64>,
    /// `random:` tests: what every level of the random factor estimates of the tested effects (empty without `random:`)
    pub meta: super::meta::Set,
    /// a null labelling by sign flips (`perm::model_flips`): the sign of every sample's score; fitting with it is `flip_core`
    pub flip: Option<Vec<f64>>,
}

fn num_range(s: &ModelSpec, v: &str) -> (f64, f64) {
    match s.vars.get(v) {
        Some(Var::Num { v }) => v.iter().fold((f64::MAX, f64::MIN), |a, &x| (a.0.min(x), a.1.max(x))),
        _ => (0.0, 1.0),
    }
}

fn factor_levels(s: &ModelSpec, f: &str) -> Vec<String> {
    match s.vars.get(f) {
        Some(Var::Factor { levels, .. }) => levels.clone(),
        _ => vec![],
    }
}

/// First factor that forms an interaction with `v` in the formula.
fn by_factor(s: &ModelSpec, t: &TestSpec, v: &str) -> Option<String> {
    t.formula.terms.iter().filter(|x| x.0.len() == 2 && x.0.contains(&v.to_string())).flat_map(|x| x.0.iter()).find(|x| *x != v && s.vars.get(*x).map(|y| y.is_factor()).unwrap_or(false)).cloned()
}

pub fn plan(s: &ModelSpec, t: &TestSpec) -> Result<TestPlan> {
    if let Some(r) = &t.random {
        return meta_plan(s, t, r);
    }
    let full = s.matrix(&t.formula, None)?;
    let mut drop_cols: Vec<usize> = Vec::new();
    let (red, wald, use_wald) = match &t.kind {
        TestKind::Drop(d) => {
            let cols: Vec<usize> = d.iter().flat_map(|x| full.cols_of(x).cloned().unwrap_or_default()).collect();
            let w = if cols.len() == 1 {
                let mut c = vec![0.0; full.p];
                c[cols[0]] = 1.0;
                Some(c)
            } else {
                None
            };
            drop_cols = cols.clone();
            (full.drop_cols(&cols), w, false)
        }
        TestKind::Coef(c) => {
            let col = full.cols_of(c).unwrap()[0];
            let mut w = vec![0.0; full.p];
            w[col] = 1.0;
            (full.drop_cols(&[col]), Some(w), true)
        }
        TestKind::Contrast(f, a, b) => {
            let lv = factor_levels(s, f);
            let col = |l: &String| -> Option<usize> { full.cols.iter().position(|c| *c == format!("{}{}", f, l)) };
            let (ca, cb) = (col(a), col(b));
            let mut w = vec![0.0; full.p];
            if let Some(i) = ca {
                w[i] += 1.0;
            }
            if let Some(i) = cb {
                w[i] -= 1.0;
            }
            // reduced model for the DM LRT: the two levels as one [M-3g]
            let red = match (ca, cb) {
                (Some(x), Some(y)) => full.merge_cols(Some(x), y),
                (None, Some(y)) => full.drop_cols(&[y]),
                (Some(x), None) => full.drop_cols(&[x]),
                _ => unreachable!("levels {:?}", lv),
            };
            (red, Some(w), true)
        }
    };
    // effect
    let dropped: Vec<Vec<String>> = match &t.kind {
        TestKind::Drop(d) => d.iter().map(|x| x.split(':').map(|y| y.to_string()).collect()).collect(),
        TestKind::Coef(c) => vec![c.split(':').map(|y| y.to_string()).collect()],
        TestKind::Contrast(..) => vec![],
    };
    let is_num = |v: &str| matches!(s.vars.get(v), Some(Var::Num { .. }));
    let is_fac = |v: &str| matches!(s.vars.get(v), Some(Var::Factor { .. }));
    let effect = match &t.kind {
        TestKind::Contrast(f, a, b) => {
            let lv = factor_levels(s, f);
            Effect::Contrast { factor: f.clone(), a: lv.iter().position(|x| x == a).unwrap(), b: lv.iter().position(|x| x == b).unwrap() }
        }
        _ => {
            let nums: Vec<String> = dropped.iter().flatten().filter(|v| is_num(v)).cloned().collect();
            let common_num = nums.first().filter(|v| dropped.iter().all(|t| t.contains(v))).cloned();
            if dropped.len() == 1 && dropped[0].len() == 1 && is_fac(&dropped[0][0]) {
                Effect::Levels { factor: dropped[0][0].clone() }
            } else if dropped.len() == 1 && dropped[0].len() == 2 && dropped[0].iter().all(|v| is_fac(v)) {
                let (a, b) = (dropped[0][0].clone(), dropped[0][1].clone());
                let (na, nb) = (factor_levels(s, &a).len(), factor_levels(s, &b).len());
                Effect::Interaction { a, b, na, nb }
            } else if dropped.len() == 1 && dropped[0].len() == 2 && nums.len() == 1 && dropped[0].iter().any(|v| is_fac(v)) {
                let v = nums[0].clone();
                let f = dropped[0].iter().find(|x| is_fac(x)).unwrap().clone();
                let (lo, hi) = num_range(s, &v);
                Effect::SlopeDiff { var: v, lo, hi, by: f }
            } else if let Some(v) = common_num {
                let (lo, hi) = num_range(s, &v);
                Effect::Slope { by: by_factor(s, t, &v), var: v, lo, hi }
            } else {
                Effect::Coef
            }
        }
    };
    let mut alt = Vec::new();
    let mut by_rows = Vec::new();
    let mut levels = Vec::new();
    let mut range = f64::NAN;
    let slope = match &effect {
        Effect::Slope { var, lo, hi, by } => Some((var.clone(), *lo, *hi, by.clone())),
        Effect::SlopeDiff { var, lo, hi, by } => Some((var.clone(), *lo, *hi, Some(by.clone()))),
        _ => None,
    };
    match &effect {
        Effect::Slope { .. } | Effect::SlopeDiff { .. } => {
            let (var, lo, hi, byf) = slope.unwrap();
            alt.push(s.matrix(&t.formula, Some(Set::Num(&var, lo)))?);
            alt.push(s.matrix(&t.formula, Some(Set::Num(&var, hi)))?);
            range = hi - lo;
            if let Some(f) = byf {
                if let Some(Var::Factor { levels: lv, idx }) = s.vars.get(&f) {
                    for (l, name) in lv.iter().enumerate() {
                        by_rows.push((name.clone(), (0..s.n()).filter(|&i| idx[i] == l).collect()));
                    }
                }
            }
        }
        Effect::Levels { factor } => {
            levels = factor_levels(s, factor);
            for l in 0..levels.len() {
                alt.push(s.matrix(&t.formula, Some(Set::Level(factor, l)))?);
            }
        }
        Effect::Contrast { factor, a, b } => {
            levels = factor_levels(s, factor);
            alt.push(s.matrix(&t.formula, Some(Set::Level(factor, *a)))?);
            alt.push(s.matrix(&t.formula, Some(Set::Level(factor, *b)))?);
        }
        Effect::Interaction { a, b, na, nb } => {
            // cells row-major: level i of a, level j of b at alt[i * nb + j]; `levels` names them a.b
            let (la, lb) = (factor_levels(s, a), factor_levels(s, b));
            for i in 0..*na {
                for j in 0..*nb {
                    alt.push(s.matrix(&t.formula, Some(Set::Cell(a, i, b, j)))?);
                    levels.push(format!("{}.{}", la[i], lb[j]));
                }
            }
        }
        _ => {}
    }
    let (mut level_order, mut level_x) = (Vec::new(), Vec::new());
    if let Effect::Levels { factor } = &effect {
        if s.order_var.is_some() {
            level_order = super::spec::level_order(s, factor);
            if let (Some(Var::Num { v }), Some(Var::Factor { idx, .. })) = (s.order_var.as_ref().and_then(|o| s.vars.get(o)), s.vars.get(factor)) {
                level_x = level_order
                    .iter()
                    .map(|&l| {
                        let xs: Vec<f64> = (0..idx.len()).filter(|&i| idx[i] == l).map(|i| v[i]).collect();
                        xs.iter().sum::<f64>() / xs.len().max(1) as f64
                    })
                    .collect();
            }
        }
    }
    Ok(TestPlan { spec: t.clone(), full, red, wald, use_wald, drop_cols, effect, alt, by_rows, levels, range, level_order, level_x, meta: Default::default(), flip: None })
}

/// A `random: r` test. Two levels of a factor (a contrast, or a two-level factor) that every level of `r` holds: `meta_two`; anything
/// else: `meta_any`.
fn meta_plan(s: &ModelSpec, t: &TestSpec, r: &str) -> Result<TestPlan> {
    let Some(Var::Factor { idx: ri, levels: rl }) = s.vars.get(r) else { bail!("model.tests.{}: random {r} is not a factor", t.name) };
    let sides = match &t.kind {
        TestKind::Contrast(f, a, b) => Some((f, a.clone(), b.clone())),
        TestKind::Drop(d) if d.len() == 1 => match factor_levels(s, &d[0]).as_slice() {
            [b, a] => Some((&d[0], a.clone(), b.clone())),
            _ => None,
        },
        _ => None,
    };
    if let Some((f, a, b)) = &sides {
        if let Some(Var::Factor { idx: fi, levels: lv }) = s.vars.get(*f) {
            let whole = [a, b].iter().all(|x| (0..rl.len()).all(|k| (0..s.n()).any(|i| ri[i] == k && lv[fi[i]] == **x)));
            if whole {
                return meta_two(s, t, r);
            }
        }
    }
    meta_any(s, t, r)
}

/// The columns of `x` (each n long) independent of the ones before them, by modified Gram-Schmidt; `basis`: the orthonormal basis so
/// far, extended
pub(super) fn independent(cols: &[Vec<f64>], basis: &mut Vec<Vec<f64>>) -> Vec<bool> {
    cols.iter()
        .map(|c| {
            let len = |v: &[f64]| v.iter().map(|a| a * a).sum::<f64>().sqrt();
            let v = residual(c, basis);
            let keep = len(&v) > 1e-7 * len(c).max(1e-12);
            if keep {
                let l = len(&v);
                basis.push(v.iter().map(|a| a / l).collect());
            }
            keep
        })
        .collect()
}

/// `c` less its projection on the orthonormal `basis` (twice, for the rounding)
pub(super) fn residual(c: &[f64], basis: &[Vec<f64>]) -> Vec<f64> {
    let mut v = c.to_vec();
    for _ in 0..2 {
        for b in basis {
            let d: f64 = v.iter().zip(b).map(|(a, b)| a * b).sum();
            v.iter_mut().zip(b).for_each(|(a, b)| *a -= d * b);
        }
    }
    v
}

/// The reduced row echelon form of the row space of the rows `m` (each q long): the combinations of the q effects they determine
fn row_space(mut m: Vec<Vec<f64>>, q: usize) -> Vec<f64> {
    let tol = 1e-6 * m.iter().flatten().fold(0.0f64, |a, x| a.max(x.abs()));
    let mut row = 0;
    for c in 0..q {
        let Some(p) = (row..m.len()).max_by(|&a, &b| m[a][c].abs().total_cmp(&m[b][c].abs())).filter(|&p| m[p][c].abs() > tol) else { continue };
        m.swap(row, p);
        let d = m[row][c];
        m[row].iter_mut().for_each(|x| *x /= d);
        let top = m[row].clone();
        for (_, r) in m.iter_mut().enumerate().filter(|(i, _)| *i != row) {
            let f = r[c];
            r.iter_mut().zip(&top).for_each(|(x, t)| *x -= f * t);
        }
        row += 1;
        if row == m.len() {
            break;
        }
    }
    m.truncate(row);
    m.concat()
}

/// A `random: r` test of any terms. The full model gives every term that holds a tested variable its own coefficients in each level
/// of `r` (the tested ones, and the untested ones they rest on: the slope under a bend), next to the terms that do not; what a level
/// then determines of the tested columns, given everything else, is its part (`meta::Level`). A level with two ages has no part in a
/// bend, one without a factor's third level none in that level. The null model is the full one without the tested columns.
fn meta_any(s: &ModelSpec, t: &TestSpec, r: &str) -> Result<TestPlan> {
    let Some(Var::Factor { idx: ri, levels: rl }) = s.vars.get(r) else { bail!("model.tests.{}: random {r} is not a factor", t.name) };
    let d = s.matrix(&t.formula, None)?;
    let n = d.n;
    // the tested columns (n x q)
    let col = |c: usize| -> Vec<f64> { (0..n).map(|i| d.x[i * d.p + c]).collect() };
    let terms: Vec<String> = match &t.kind {
        TestKind::Drop(v) => v.clone(),
        TestKind::Coef(c) => vec![c.clone()],
        TestKind::Contrast(f, ..) => vec![f.clone()],
    };
    let base = |v: &str| match s.vars.get(v) {
        Some(Var::Poly { base, .. }) => base.clone(),
        _ => v.to_string(),
    };
    let vars: Vec<String> = terms.iter().flat_map(|x| x.split(':')).map(base).collect();
    if vars.iter().any(|v| v == r) {
        bail!("model.tests.{}: random {r} is one of the tested variables", t.name);
    }
    if !t.formula.terms.iter().any(|x| x.0.len() == 1 && x.0[0] == r) {
        bail!("model.tests.{}: random {r} must be a term of the formula (every level its own mean)", t.name);
    }
    let tested: Vec<usize> = terms.iter().flat_map(|x| d.cols_of(x).cloned().unwrap_or_default()).collect();
    let mut c: Vec<Vec<f64>> = tested.iter().map(|&k| col(k)).collect();
    let mut own: Vec<(String, Vec<f64>)> = Vec::new();
    if let TestKind::Contrast(f, a, b) = &t.kind {
        // level a against b: every other level of the factor keeps its own mean
        let lv = factor_levels(s, f);
        let Some(Var::Factor { idx, .. }) = s.vars.get(f) else { bail!("model.tests.{}: {f} is not a factor", t.name) };
        let of = |l: &String| -> Vec<f64> { idx.iter().map(|&i| if lv[i] == *l { 1.0 } else { 0.0 }).collect() };
        c = vec![of(a)];
        own.extend(lv.iter().filter(|l| *l != a && *l != b).map(|l| (format!("{f}{l}"), of(l))));
    }
    let q = c.len();
    // one effect in the unit of its whole range over the samples
    if q == 1 {
        let (lo, hi) = c[0].iter().fold((f64::MAX, f64::MIN), |a, &x| (a.0.min(x), a.1.max(x)));
        let w = hi - lo;
        c[0].iter_mut().for_each(|x| *x /= w);
    }
    let inside = |v: &[f64], k: usize| -> Vec<f64> { (0..n).map(|i| if ri[i] == k { v[i] } else { 0.0 }).collect() };
    let mut names = vec!["(Intercept)".to_string()];
    let mut nuis = vec![vec![1.0; n]];
    for x in &t.formula.terms {
        let l = x.label();
        let holds = x.0.iter().any(|v| vars.contains(&base(v)));
        let kept: Vec<usize> = d.cols_of(&l).cloned().unwrap_or_default().into_iter().filter(|k| !tested.contains(k)).collect();
        if !holds {
            kept.iter().for_each(|&k| {
                names.push(d.cols[k].clone());
                nuis.push(col(k));
            });
        } else if !x.0.iter().any(|v| v == r) {
            // (a term that already crosses the tested ones with `r` is what the levels' own coefficients are)
            kept.iter().for_each(|&k| own.push((d.cols[k].clone(), col(k))));
        }
    }
    for (k, l) in rl.iter().enumerate() {
        for (nm, v) in &own {
            names.push(format!("{r}{l}:{nm}"));
            nuis.push(inside(v, k));
        }
    }
    let mut basis = Vec::new();
    let keep = independent(&nuis, &mut basis);
    let mut cols: Vec<Vec<f64>> = nuis.into_iter().zip(&keep).filter(|(_, k)| **k).map(|(c, _)| c).collect();
    let mut names: Vec<String> = names.into_iter().zip(&keep).filter(|(_, k)| **k).map(|(c, _)| c).collect();
    let p0 = cols.len();
    // per level: the tested columns inside it, given the untested ones and the other levels'
    let parts: Vec<Vec<Vec<f64>>> = (0..rl.len()).map(|k| c.iter().map(|v| inside(v, k)).collect()).collect();
    let mut levels: Vec<(String, Vec<f64>, usize)> = Vec::new();
    for (k, l) in rl.iter().enumerate() {
        let mut b = basis.clone();
        for (j, p) in parts.iter().enumerate() {
            if j != k {
                independent(p, &mut b);
            }
        }
        let res: Vec<Vec<f64>> = parts[k].iter().map(|v| residual(v, &b)).collect();
        // a column that is nothing but rounding next to what it was
        let len = |v: &[f64]| v.iter().map(|a| a * a).sum::<f64>().sqrt();
        let res: Vec<Vec<f64>> = res.into_iter().zip(&parts[k]).map(|(v, o)| if len(&v) > 1e-6 * len(o).max(1e-12) { v } else { vec![0.0; n] }).collect();
        let lk = row_space((0..n).filter(|&i| ri[i] == k).map(|i| res.iter().map(|v| v[i]).collect()).collect(), q);
        let m = lk.len() / q;
        if m == 0 {
            continue;
        }
        // the design column of combination g_a = l_a b: C L'(L L')^-1
        let llt: Vec<f64> = (0..m * m).map(|x| (0..q).map(|j| lk[x / m * q + j] * lk[x % m * q + j]).sum()).collect();
        let li = super::linalg::cholesky(&llt, m).map(|l| super::linalg::chol_inv(&l, m)).ok_or_else(|| anyhow::anyhow!("model.tests.{}: {r} {l}: singular", t.name))?;
        for a in 0..m {
            let g: Vec<f64> = (0..q).map(|j| (0..m).map(|b| lk[b * q + j] * li[b * m + a]).sum()).collect();
            cols.push((0..n).map(|i| (0..q).map(|j| parts[k][j][i] * g[j]).sum()).collect());
            names.push(format!("{r}{l}:effect{}", a + 1));
        }
        levels.push((l.clone(), lk, m));
    }
    let total: usize = levels.iter().map(|x| x.2).sum();
    if levels.len() < 2 || total <= q {
        bail!("model.tests.{}: random {r}: {} of its {} levels can estimate the effect; at least two are needed", t.name, levels.len(), rl.len());
    }
    if row_space(levels.iter().flat_map(|x| x.1.chunks(q).map(|v| v.to_vec())).collect(), q).len() < q * q {
        bail!("model.tests.{}: random {r}: its levels together do not determine the tested effect", t.name);
    }
    let p = cols.len();
    let x: Vec<f64> = (0..n * p).map(|i| cols[i % p][i / p]).collect();
    let rk = super::linalg::rank(&x, n, p);
    if rk < p || n <= p {
        bail!("model.tests.{}: random {r}: too few samples ({n}) for its {p} coefficients (rank {rk})", t.name);
    }
    let full = Dm { n, p, x, cols: names, term_cols: Vec::new() };
    let drop_cols: Vec<usize> = (p0..p).collect();
    let mut at = p0;
    let levels: Vec<super::meta::Level> = levels
        .into_iter()
        .map(|(name, l, m)| {
            let cs = (at..at + m).map(|k| (0..p).map(|j| (j == k) as u8 as f64).collect()).collect();
            at += m;
            super::meta::Level { name, cs, l }
        })
        .collect();
    // tau² alike for every difference of two levels of a factor; independent for other columns
    let factor = terms.len() == 1 && matches!(s.vars.get(&terms[0]), Some(Var::Factor { .. }));
    let t0 = (0..q * q).map(|x| if x / q == x % q { 1.0 } else if factor { 0.5 } else { 0.0 }).collect();
    let mean: Vec<f64> = c.iter().map(|v| v.iter().sum::<f64>() / n as f64).collect();
    let mut curve: Vec<Vec<f64>> = (0..n).map(|i| c.iter().zip(&mean).map(|(v, m)| v[i] - m).collect()).collect();
    curve.sort_by(|a, b| a.iter().zip(b).map(|(x, y)| x.total_cmp(y)).find(|o| o.is_ne()).unwrap_or(std::cmp::Ordering::Equal));
    curve.dedup();
    let signed = vars.iter().any(|v| matches!(s.vars.get(v), Some(Var::Num { .. })));
    let meta = super::meta::Set { q, levels, t0, curve: curve.concat(), signed };
    let wald = (q == 1).then(|| (0..p).map(|j| meta.levels.iter().map(|l| l.cs[0][j]).sum::<f64>() / meta.levels.len() as f64).collect());
    Ok(TestPlan { spec: t.clone(), red: full.drop_cols(&drop_cols), full, wald, use_wald: q == 1, drop_cols, effect: Effect::MetaSet, alt: Vec::new(), by_rows: Vec::new(), levels: Vec::new(), range: f64::NAN, level_order: Vec::new(), level_x: Vec::new(), meta, flip: None })
}

/// Two levels of a factor within every level of `r` (a contrast, or a two-level factor: level 2 minus the reference): the full model takes `r:factor`; per level k
/// of `r` the Wald vector of the effect inside it (the design row of the cell (k, a) minus that of (k, b)) and the two cells as alt
/// matrices. Every level of `r` must hold both sides.
fn meta_two(s: &ModelSpec, t: &TestSpec, r: &str) -> Result<TestPlan> {
    let (f, a, b) = match &t.kind {
        TestKind::Contrast(f, a, b) => {
            let lv = factor_levels(s, f);
            let at = |x: &String| lv.iter().position(|y| y == x).ok_or_else(|| anyhow::anyhow!("model.tests.{}: {f} has no level {x}", t.name));
            (f.clone(), at(a)?, at(b)?)
        }
        TestKind::Drop(d) if d.len() == 1 && factor_levels(s, &d[0]).len() == 2 => (d[0].clone(), 1, 0),
        _ => bail!("model.tests.{}: random takes a contrast or one two-level factor", t.name),
    };
    let rl = factor_levels(s, r);
    let idx = |v: &str| match s.vars.get(v) {
        Some(Var::Factor { idx, .. }) => Some(idx.clone()),
        _ => None,
    };
    let (Some(ri), Some(fi)) = (idx(r), idx(&f)) else { bail!("model.tests.{}: random {r} is not a factor", t.name) };
    let mut formula = t.formula.clone();
    if !formula.terms.iter().any(|x| x.0.len() == 2 && x.0.iter().any(|v| v == r) && x.0.contains(&f)) {
        formula.terms.push(Term(vec![r.to_string(), f.clone()]));
    }
    let full = s.matrix(&formula, None)?;
    let lv = factor_levels(s, &f);
    let (mut meta, mut alt, mut levels) = (Vec::new(), Vec::new(), Vec::new());
    for (k, name) in rl.iter().enumerate() {
        for l in [a, b] {
            if !(0..s.n()).any(|i| ri[i] == k && fi[i] == l) {
                bail!("model.tests.{}: {r} {name} has no sample of {f} {}", t.name, lv[l]);
            }
        }
        let ca = s.matrix(&formula, Some(Set::Cell(r, k, &f, a)))?;
        let cb = s.matrix(&formula, Some(Set::Cell(r, k, &f, b)))?;
        meta.push(super::meta::Level { name: name.clone(), cs: vec![ca.row(0).iter().zip(cb.row(0)).map(|(x, y)| x - y).collect()], l: vec![1.0] });
        levels.push(format!("{name}.{}", lv[a]));
        levels.push(format!("{name}.{}", lv[b]));
        alt.push(ca);
        alt.push(cb);
    }
    let k = meta.len() as f64;
    let wald = Some((0..full.p).map(|j| meta.iter().map(|l| l.cs[0][j]).sum::<f64>() / k).collect::<Vec<f64>>());
    let spec = TestSpec { formula, ..t.clone() };
    let tested: Vec<usize> = wald.iter().flatten().enumerate().filter(|(_, w)| **w != 0.0).map(|(j, _)| j).collect();
    let red = full.drop_cols(&tested);
    let meta = super::meta::Set { q: 1, levels: meta, t0: vec![1.0], curve: Vec::new(), signed: true };
    Ok(TestPlan { spec, red, full, wald, use_wald: true, drop_cols: Vec::new(), effect: Effect::Meta { factor: f, a, b, by: r.to_string() }, alt, by_rows: Vec::new(), levels, range: f64::NAN, level_order: Vec::new(), level_x: Vec::new(), meta, flip: None })
}

fn mean_rows(v: &[f64], rows: Option<&[usize]>) -> f64 {
    match rows {
        Some(r) => r.iter().map(|&i| v[i]).sum::<f64>() / r.len().max(1) as f64,
        None => v.iter().sum::<f64>() / v.len().max(1) as f64,
    }
}

/// PSI-scale effects from a predictor `pred(dm) -> per-row value`.
fn effects<F: Fn(&Dm) -> Vec<f64>>(tp: &TestPlan, pred: F) -> (f64, Vec<f64>) {
    match &tp.effect {
        Effect::Slope { .. } | Effect::SlopeDiff { .. } => {
            let lo = pred(&tp.alt[0]);
            let hi = pred(&tp.alt[1]);
            let diff: Vec<f64> = hi.iter().zip(&lo).map(|(a, b)| a - b).collect();
            let per: Vec<f64> = tp.by_rows.iter().map(|(_, r)| mean_rows(&diff, Some(r)) / tp.range).collect();
            let eff = match &tp.effect {
                Effect::SlopeDiff { .. } => per.last().copied().unwrap_or(f64::NAN) - per.first().copied().unwrap_or(f64::NAN),
                _ => mean_rows(&diff, None) / tp.range,
            };
            (eff, per)
        }
        Effect::Levels { .. } => {
            let mm: Vec<f64> = tp.alt.iter().map(|d| mean_rows(&pred(d), None)).collect();
            // two levels: signed (level 2 − reference); more: range
            if mm.len() == 2 {
                return (mm[1] - mm[0], mm);
            }
            let (lo, hi) = mm.iter().fold((f64::MAX, f64::MIN), |a, &x| (a.0.min(x), a.1.max(x)));
            (hi - lo, mm)
        }
        Effect::Contrast { .. } => {
            let a = mean_rows(&pred(&tp.alt[0]), None);
            let b = mean_rows(&pred(&tp.alt[1]), None);
            (a - b, vec![a, b])
        }
        Effect::Meta { .. } => {
            // the levels' cells in turn; the effect is replaced by the random-effects mean (`meta_out`)
            let m: Vec<f64> = tp.alt.iter().map(|d| mean_rows(&pred(d), None)).collect();
            let k = (m.len() / 2).max(1);
            ((0..m.len() / 2).map(|i| m[2 * i] - m[2 * i + 1]).sum::<f64>() / k as f64, m)
        }
        Effect::MetaSet => {
            // the mean linear predictor of the samples: the effect's curve is laid about it (`meta_out`)
            let eta: Vec<f64> = pred(&tp.full).iter().map(|p| { let p = p.clamp(1e-9, 1.0 - 1e-9); (p / (1.0 - p)).ln() }).collect();
            (f64::NAN, vec![mean_rows(&eta, None)])
        }
        Effect::Interaction { na, nb, .. } => {
            let m: Vec<f64> = tp.alt.iter().map(|d| mean_rows(&pred(d), None)).collect();
            let at = |i: usize, j: usize| m[i * nb + j];
            let mut best = f64::NAN;
            for i in 1..*na {
                for j in 1..*nb {
                    let dd = (at(i, j) - at(i, 0)) - (at(0, j) - at(0, 0));
                    if best.is_nan() || dd.abs() > best.abs() {
                        best = dd;
                    }
                }
            }
            (best, m)
        }
        Effect::Coef => (f64::NAN, vec![]),
    }
}

// ---------------------------------------------------------------------------------------------
// binomial events

/// One event: per-sample inclusion / skipping reads (model sample order) and the length offset.
#[derive(Clone, Debug)]
pub struct BinUnit {
    pub ijc: Vec<f64>,
    pub sjc: Vec<f64>,
    /// ln(IncFormLen / SkipFormLen)
    pub off: f64,
    /// (IncFormLen, SkipFormLen)
    pub lens: (i64, i64),
}

impl BinUnit {
    pub fn tot(&self) -> Vec<f64> {
        self.ijc.iter().zip(&self.sjc).map(|(a, b)| a + b).collect()
    }
    /// Length-normalised PSI per sample (NaN without reads).
    pub fn psi(&self) -> Vec<f64> {
        self.psi_pc(0.0)
    }
    /// Length-normalised PSI per sample with `pc` reads added to the inclusion and to the skipping count of every sample (reporting only);
    /// `pc` = 0 is `psi`.
    pub fn psi_pc(&self, pc: f64) -> Vec<f64> {
        let li = self.off.exp();
        self.ijc
            .iter()
            .zip(&self.sjc)
            .map(|(&i, &s)| {
                let a = (i + pc) / li;
                let s = s + pc;
                if a + s > 0.0 {
                    a / (a + s)
                } else {
                    f64::NAN
                }
            })
            .collect()
    }
    /// the unit as a borrowed view
    pub fn bin(&self) -> Bin<'_> {
        Bin { ijc: &self.ijc, sjc: &self.sjc, off: self.off, lens: self.lens }
    }
}

/// One unit as the tests read it: its samples' inclusion / skipping reads, borrowed from a [`BinUnit`] or a row of a [`UnitBlock`].
#[derive(Clone, Copy, Debug)]
pub struct Bin<'a> {
    pub ijc: &'a [f64],
    pub sjc: &'a [f64],
    pub off: f64,
    pub lens: (i64, i64),
}

impl Bin<'_> {
    pub fn tot(&self) -> Vec<f64> {
        self.ijc.iter().zip(self.sjc).map(|(a, b)| a + b).collect()
    }
    /// `BinUnit::psi_pc`
    pub fn psi_pc(&self, pc: f64) -> Vec<f64> {
        let li = self.off.exp();
        self.ijc.iter().zip(self.sjc).map(|(&i, &s)| {
            let (a, s) = ((i + pc) / li, s + pc);
            if a + s > 0.0 { a / (a + s) } else { f64::NAN }
        }).collect()
    }
    /// owned copy
    pub fn to_unit(&self) -> BinUnit {
        BinUnit { ijc: self.ijc.to_vec(), sjc: self.sjc.to_vec(), off: self.off, lens: self.lens }
    }
}

/// The units of a test, by index: what the binomial tests take.
pub trait Units: Sync {
    fn n(&self) -> usize;
    fn bin(&self, i: usize) -> Bin<'_>;
}

impl Units for [BinUnit] {
    fn n(&self) -> usize {
        self.len()
    }
    fn bin(&self, i: usize) -> Bin<'_> {
        self[i].bin()
    }
}

impl Units for Vec<BinUnit> {
    fn n(&self) -> usize {
        self.len()
    }
    fn bin(&self, i: usize) -> Bin<'_> {
        self[i].bin()
    }
}

/// Units of one width in one block, unit-major: unit i's samples are `ijc[i * w .. (i + 1) * w]`. Built once per test from the run's
/// reads and read by every fit and permutation in place (a fit family is a [`Pick`] of it, not a copy).
#[derive(Clone, Debug, Default)]
pub struct UnitBlock {
    pub w: usize,
    pub ijc: Vec<f64>,
    pub sjc: Vec<f64>,
    pub off: Vec<f64>,
    pub lens: Vec<(i64, i64)>,
}

impl UnitBlock {
    pub fn new(w: usize, cap: usize) -> UnitBlock {
        UnitBlock { w, ijc: Vec::with_capacity(w * cap), sjc: Vec::with_capacity(w * cap), off: Vec::with_capacity(cap), lens: Vec::with_capacity(cap) }
    }
    pub fn len(&self) -> usize {
        self.off.len()
    }
    pub fn is_empty(&self) -> bool {
        self.off.is_empty()
    }
    /// add a unit from its samples' reads (`ijc.len()` = `w`)
    pub fn push(&mut self, ijc: impl IntoIterator<Item = f64>, sjc: impl IntoIterator<Item = f64>, off: f64, lens: (i64, i64)) {
        let n = self.ijc.len();
        self.ijc.extend(ijc);
        self.sjc.extend(sjc);
        debug_assert!(self.ijc.len() == n + self.w && self.sjc.len() == n + self.w);
        self.off.push(off);
        self.lens.push(lens);
    }
    /// unit i's reads, mutable (a correction in place)
    pub fn reads_mut(&mut self, i: usize) -> (&mut [f64], &mut [f64]) {
        let r = i * self.w..(i + 1) * self.w;
        (&mut self.ijc[r.clone()], &mut self.sjc[r])
    }
    /// the block of the units `idx` on the columns `cols` (positions in this block's samples)
    pub fn select(&self, idx: &[u32], cols: &[usize]) -> UnitBlock {
        let mut b = UnitBlock::new(cols.len(), idx.len());
        for &k in idx {
            let u = self.bin(k as usize);
            b.push(cols.iter().map(|&c| u.ijc[c]), cols.iter().map(|&c| u.sjc[c]), u.off, u.lens);
        }
        b
    }
}

impl Units for UnitBlock {
    fn n(&self) -> usize {
        self.off.len()
    }
    fn bin(&self, i: usize) -> Bin<'_> {
        let r = i * self.w..(i + 1) * self.w;
        Bin { ijc: &self.ijc[r.clone()], sjc: &self.sjc[r], off: self.off[i], lens: self.lens[i] }
    }
}

/// Some units of another set, by index: a fit family of a block without copying it.
pub struct Pick<'a, U: Units + ?Sized> {
    pub of: &'a U,
    pub idx: &'a [u32],
}

impl<U: Units + ?Sized> Units for Pick<'_, U> {
    fn n(&self) -> usize {
        self.idx.len()
    }
    fn bin(&self, i: usize) -> Bin<'_> {
        self.of.bin(self.idx[i] as usize)
    }
}

/// Raw statistics of one event in one test, before the moderation.
#[derive(Clone, Debug, Default)]
pub struct BinRaw {
    pub ok: bool,
    pub dd: f64,
    pub ddf: f64,
    pub phi: f64,
    pub df: f64,
    pub est: f64,
    pub var_unscaled: f64,
    pub effect: f64,
    pub per: Vec<f64>,
    /// beta-binomial: logit ρ estimate (full model) and log mean total
    pub lrho: f64,
    pub lmean: f64,
    /// beta-binomial LR statistic (filled in the second pass)
    pub lr: f64,
    /// moment ρ of the binomial full fit [M-3j]
    pub rho_mom: f64,
    /// Pearson residuals of the full fit per sample (quasi-likelihood path; NaN without reads)
    pub resid: Vec<f64>,
    /// `random:` tests: the estimates and their unscaled covariance within every level
    pub meta: Vec<super::meta::Part>,
}

#[derive(Clone, Debug, Default)]
pub struct TestOut {
    pub est: f64,
    pub se: f64,
    pub effect: f64,
    pub per: Vec<f64>,
    pub stat: f64,
    pub df1: f64,
    pub df2: f64,
    pub p: f64,
    pub padj: f64,
    pub disp: f64,
    pub disp_post: f64,
    /// [M-3k] case / control ratio of the groups' moderated dispersions (`group` of `test_bin_ql_prior`); NaN without it
    pub disp_ratio: f64,
}

impl TestOut {
    /// TREAT p (McCarthy & Smyth 2009) of the null |est| <= tau on the scale of the coefficient (a bin test: the log odds ratio), with the
    /// Wald standard error `se` on `df2` residual degrees of freedom: P(T > (|est| - tau) / se) + P(T > (|est| + tau) / se). A p < 0.5 needs
    /// |est| > tau. None without a one-df coefficient (no Wald contrast) or tau <= 0.
    pub fn treat_p(&self, tau: f64) -> Option<f64> {
        if !(tau > 0.0 && self.est.is_finite() && self.se.is_finite() && self.se > 0.0 && self.df2 > 0.0) {
            return None;
        }
        let d = self.est.abs();
        let upper = |x: f64| {
            let p2 = glm::t_p(x, self.df2);
            if x >= 0.0 { p2 / 2.0 } else { 1.0 - p2 / 2.0 }
        };
        Some((upper((d - tau) / self.se) + upper((d + tau) / self.se)).min(1.0))
    }
}

pub struct TestResult {
    pub name: String,
    pub out: Vec<TestOut>,
    pub d0: f64,
    pub s0: f64,
}

fn wald_parts(f: &Fit, c: &[f64], p: usize) -> (f64, f64) {
    let est: f64 = c.iter().zip(&f.beta).map(|(a, b)| a * b).sum();
    let mut v = 0.0;
    for i in 0..p {
        for j in 0..p {
            v += c[i] * f.cov[i * p + j] * c[j];
        }
    }
    (est, v)
}

/// The parts of a `random:` test in a fit: per level its combinations of the coefficients and their covariance
fn meta_parts(tp: &TestPlan, beta: &[f64], cov: &[f64]) -> Vec<super::meta::Part> {
    let p = tp.full.p;
    tp.meta
        .levels
        .iter()
        .map(|l| {
            let e = l.cs.iter().map(|c| c.iter().zip(beta).map(|(a, b)| a * b).sum()).collect();
            let v = l
                .cs
                .iter()
                .flat_map(|c| {
                    l.cs.iter().map(move |d| {
                        let mut v = 0.0;
                        for i in 0..p {
                            for j in 0..p {
                                v += c[i] * cov[i * p + j] * d[j];
                            }
                        }
                        v
                    })
                })
                .collect();
            (e, v)
        })
        .collect()
}

/// Multi-df Wald statistic `β_Sᵀ (V_SS)⁻¹ β_S` on the unscaled covariance of the full fit. [M-3c2]
fn wald_set(f: &glm::Fit, s: &[usize], p: usize) -> f64 {
    let q = s.len();
    let mut v = vec![0.0; q * q];
    for (a, &i) in s.iter().enumerate() {
        for (b, &j) in s.iter().enumerate() {
            v[a * q + b] = f.cov[i * p + j];
        }
    }
    let b: Vec<f64> = s.iter().map(|&i| f.beta[i]).collect();
    match super::linalg::cholesky(&v, q) {
        Some(l) => {
            let x = super::linalg::chol_solve(&l, q, &b);
            b.iter().zip(&x).map(|(a, c)| a * c).sum()
        }
        None => f64::NAN,
    }
}

/// `bb`: exact beta-binomial likelihood at `rho` [M-3i]; otherwise quasi-likelihood with the
/// Williams variance at `rho` (rho = 0: binomial) [M-3a, M-3j].
fn bin_raw(u: Bin<'_>, tp: &TestPlan, rho: f64, bb: bool, drop_wald: bool) -> BinRaw {
    bin_raw_w(u, tp, rho, bb, drop_wald, None)
}

/// `bin_raw` with prior weights of the samples (quasi-likelihood path only).
fn bin_raw_w(u: Bin<'_>, tp: &TestPlan, rho: f64, bb: bool, drop_wald: bool, pw: Option<&[f64]>) -> BinRaw {
    let m = u.tot();
    let pc = glm::pseudo();
    let (yv, m): (Vec<f64>, Vec<f64>) = if pc > 0.0 {
        (u.ijc.iter().zip(&m).map(|(&y, &t)| if t > 0.0 { y + pc } else { y }).collect(), m.iter().map(|&t| if t > 0.0 { t + 2.0 * pc } else { t }).collect())
    } else {
        (u.ijc.to_vec(), m)
    };
    let f1 = if bb { glm::bb_fit(&yv, &m, u.off, &tp.full, rho) } else { glm::irls_w(&yv, &m, u.off, &tp.full, rho, pw) };
    let Some(f1) = f1 else { return BinRaw::default() };
    let (est, v) = tp.wald.as_ref().map(|c| wald_parts(&f1, c, tp.full.p)).unwrap_or((f64::NAN, f64::NAN));
    let (dd, lr) = if tp.use_wald {
        (f64::NAN, f64::NAN)
    } else if drop_wald && !bb && !tp.drop_cols.is_empty() {
        (wald_set(&f1, &tp.drop_cols, tp.full.p), f64::NAN)
    } else {
        let f0 = if bb { glm::bb_fit(&yv, &m, u.off, &tp.red, rho) } else { glm::irls_w(&yv, &m, u.off, &tp.red, rho, pw) };
        match f0 {
            Some(f0) => (f0.dev - f1.dev, 2.0 * (f1.loglik - f0.loglik)),
            None => (f64::NAN, f64::NAN),
        }
    };
    let (effect, per) = effects(tp, |d| glm::fitted_psi(d, &f1.beta));
    let lmean = (m.iter().sum::<f64>() / m.len() as f64).max(1e-3).ln();
    let resid = if bb { Vec::new() } else { glm::pearson_resid(&yv, &m, u.off, &tp.full, rho, &f1.beta) };
    BinRaw { ok: true, dd, ddf: (tp.full.p - tp.red.p) as f64, phi: f1.pearson / f1.df, df: f1.df, est, var_unscaled: v, effect, per, lrho: f64::NAN, lmean, lr, rho_mom: f1.rho_mom, resid, meta: meta_parts(tp, &f1.beta, &f1.cov) }
}

/// Quasi-likelihood path: raw fits, then F / t tests with the moderated dispersion. [M-3a..e]
/// `bbql`: first a binomial pass for the moment ρ and its depth trend, then the Williams-variance
/// fits at the trended ρ; the moderated dispersion keeps the floor of 1. [M-3j]
/// `moderate` false: no empirical-Bayes moderation, every event keeps its own dispersion (with the floor) and residual df (control experiment).
pub fn test_bin_ql<U: Units + ?Sized>(units: &U, tp: &TestPlan, trend: bool, bbql: bool, drop_wald: bool, moderate: bool) -> TestResult {
    test_bin_ql_pool(units, tp, trend, bbql, drop_wald, moderate, None)
}

/// `test_bin_ql` whose priors (the ρ̃(a) trend of bbql and the empirical-Bayes dispersion prior) are estimated on the units with
/// `pool[i]` only; every unit is tested under them (PLAN_geneset GS-3). `None` = every unit (= `test_bin_ql`, same numbers).
pub fn test_bin_ql_pool<U: Units + ?Sized>(units: &U, tp: &TestPlan, trend: bool, bbql: bool, drop_wald: bool, moderate: bool, pool: Option<&[bool]>) -> TestResult {
    test_bin_ql_pool_tol(units, tp, trend, bbql, drop_wald, moderate, pool, 0.0)
}

/// `test_bin_ql` with the dispersion tolerance `disp_tol` in [0, 1] (`arbiter_disp_tol`): the moderated dispersion becomes phi' = phi^(1 - tol) (phi >= 1), i.e. the
/// excess dispersion of an event over the floor is trusted by the share 1 - tol; 0 = unchanged, 1 = the variance of the depth trend of rho only.
pub fn test_bin_ql_tol<U: Units + ?Sized>(units: &U, tp: &TestPlan, trend: bool, bbql: bool, drop_wald: bool, moderate: bool, disp_tol: f64) -> TestResult {
    test_bin_ql_pool_tol(units, tp, trend, bbql, drop_wald, moderate, None, disp_tol)
}

pub fn test_bin_ql_pool_tol<U: Units + ?Sized>(units: &U, tp: &TestPlan, trend: bool, bbql: bool, drop_wald: bool, moderate: bool, pool: Option<&[bool]>, disp_tol: f64) -> TestResult {
    ql_core(units, tp, trend, bbql, drop_wald, moderate, pool, disp_tol, false)
}

/// `test_bin_ql_tol` (`robust`: `test_bin_ql_robust`) with every unit's natural spread from outside the data in the bbql rho
/// (`prior_rho[i]`: the unit's intra-class correlation in a baseline library of healthy samples, NaN: none). The depth trend of rho
/// stays; a unit with a baseline value takes trend + w (its baseline rho - the baseline's own depth trend): a site steadier than
/// others of its depth in the baseline gets a smaller variance here, a site that spreads more a larger one. w is the slope of the
/// units' own rho (moment, about the trend) on the baseline's (about its trend): how far this data set bears the baseline out (0 = the
/// depth trend only). The rest is unchanged (the empirical-Bayes dispersion, the tests). `None` = `test_bin_ql_tol` /
/// `test_bin_ql_robust`, same numbers.
#[allow(clippy::too_many_arguments)]
///
/// `group` [M-3k]: on a two-group plan each group gets its own dispersion about that rho, so that a group may spread more or less than
/// the other at a unit (both ways): per unit and group phi_g = the group's Pearson / (k_g - 1) at the unit's rho; per group the
/// empirical-Bayes prior over the units (`glm::squeeze`: the group's own overall level and how far units part from it); the unit is
/// fitted again with the samples weighted by 1 / their group's moderated phi_g (relative: mean 1 over its samples with reads). The rest of the test is unchanged (the dispersion of
/// the weighted fit moderated as before, the same tests). A group that spreads more at a unit weighs less there (a few people do not
/// make a shift), one that spreads less weighs more. `TestOut::disp_ratio` = phi_case / phi_control (moderated).
#[allow(clippy::too_many_arguments)]
pub fn test_bin_ql_prior<U: Units + ?Sized>(units: &U, tp: &TestPlan, trend: bool, bbql: bool, drop_wald: bool, moderate: bool, disp_tol: f64, robust: bool, prior_rho: Option<&[f64]>, group: bool) -> TestResult {
    ql_core_rho(units, tp, trend, bbql, drop_wald, moderate, None, disp_tol, robust, prior_rho, group)
}

/// `test_bin_ql_tol` with robust weights of the samples (`super::robust`): after the moderated fit, the Pearson residuals of every
/// sample in every unit, scaled by the unit's moderated dispersion, give one t distribution (ν and scale by maximum likelihood over all
/// units: clean data give ν = ∞ and nothing changes); a sample whose residual lies beyond the scale gets the weight
/// (ν + 1) / (ν + z²) (< 1) in that unit only, the units are fitted again with these weights (residual df = Σ weights − p) and the
/// dispersion is moderated and tested as before. An outlying sample of one unit no longer pulls its effect nor inflates its dispersion.
pub fn test_bin_ql_robust<U: Units + ?Sized>(units: &U, tp: &TestPlan, trend: bool, bbql: bool, drop_wald: bool, moderate: bool, disp_tol: f64) -> TestResult {
    ql_core(units, tp, trend, bbql, drop_wald, moderate, None, disp_tol, true)
}

fn moderated(raw: &[BinRaw], trend: bool, moderate: bool, pool: Option<&[bool]>, floor: f64) -> (Vec<f64>, f64, f64) {
    let phi: Vec<f64> = raw.iter().map(|r| if r.ok && r.df > 0.0 { r.phi.max(1e-8) } else { f64::NAN }).collect();
    let df: Vec<f64> = raw.iter().map(|r| if r.ok { r.df } else { 0.0 }).collect();
    if !moderate {
        (phi.iter().map(|&v| if v.is_finite() { v.max(floor) } else { f64::NAN }).collect(), 0.0, 1.0)
    } else if trend {
        let a: Vec<f64> = raw.iter().map(|r| r.lmean).collect();
        match pool {
            None => glm::squeeze_trend(&phi, &df, &a, floor),
            Some(m) => glm::squeeze_trend_pool(&phi, &df, &a, floor, m),
        }
    } else {
        match pool {
            None => glm::squeeze(&phi, &df, floor),
            Some(m) => glm::squeeze_pool(&phi, &df, floor, m),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn ql_core<U: Units + ?Sized>(units: &U, tp: &TestPlan, trend: bool, bbql: bool, drop_wald: bool, moderate: bool, pool: Option<&[bool]>, disp_tol: f64, robust: bool) -> TestResult {
    ql_core_rho(units, tp, trend, bbql, drop_wald, moderate, pool, disp_tol, robust, None, false)
}

/// bbql rho with the baseline (`test_bin_ql_prior`): trend + w (baseline rho - the baseline's depth trend), at least 0; w is the least-
/// squares slope of the units' own moment rho about the trend on the baseline's rho about its trend, both unclipped (the noise of a
/// small group's own rho does not bias a slope; clipping it at 0 would). `HE_PRIOR_W` sets w. Units without a value keep the trend.
fn rho_with_prior(raw: &[BinRaw], trend_rho: &[f64], base: &[f64], ok: &dyn Fn(usize) -> bool) -> Vec<f64> {
    let a: Vec<f64> = (0..raw.len()).map(|i| if raw[i].ok && base[i].is_finite() && ok(i) { raw[i].lmean } else { f64::NAN }).collect();
    let b: Vec<f64> = (0..raw.len()).map(|i| if a[i].is_finite() { base[i] } else { f64::NAN }).collect();
    let kb = glm::bin_median_trend(&a, &b);
    if kb.is_empty() {
        return trend_rho.to_vec();
    }
    let x = |i: usize| base[i] - glm::interp(&kb, raw[i].lmean);
    let (mut sx, mut sy, mut sxx, mut sxy, mut n) = (0.0f64, 0.0f64, 0.0f64, 0.0f64, 0.0f64);
    for i in 0..raw.len() {
        if a[i].is_finite() && raw[i].rho_mom.is_finite() {
            let (xv, yv) = (x(i), raw[i].rho_mom - trend_rho[i]);
            sx += xv;
            sy += yv;
            sxx += xv * xv;
            sxy += xv * yv;
            n += 1.0;
        }
    }
    let vx = sxx - sx * sx / n.max(1.0);
    let fitted = if n > 100.0 && vx > 0.0 { ((sxy - sx * sy / n) / vx).clamp(0.0, 1.5) } else { 0.0 };
    let w = std::env::var("HE_PRIOR_W").ok().and_then(|v| v.parse::<f64>().ok()).unwrap_or(fitted);
    if std::env::var_os("HE_PRIOR_LOG").is_some() {
        eprintln!("prior rho: {} of {} units, w fitted {:.3}, used {:.3}", n as usize, raw.len(), fitted, w);
    }
    (0..raw.len()).map(|i| if a[i].is_finite() { (trend_rho[i] + w * x(i)).clamp(0.0, 0.99) } else { trend_rho[i] }).collect()
}

#[allow(clippy::too_many_arguments)]
fn ql_core_rho<U: Units + ?Sized>(units: &U, tp: &TestPlan, trend: bool, bbql: bool, drop_wald: bool, moderate: bool, pool: Option<&[bool]>, disp_tol: f64, robust: bool, prior_rho: Option<&[f64]>, group: bool) -> TestResult {
    if let Some(eps) = &tp.flip {
        return flip_core(units, tp, eps, trend, bbql, moderate);
    }
    let in_pool = |i: usize| pool.map_or(true, |m| m[i]);
    let mut raw: Vec<BinRaw> = he_par::map_range(units.n(), |i| bin_raw(units.bin(i), tp, 0.0, false, drop_wald));
    let mut rho = vec![0.0; units.n()];
    if bbql {
        let a: Vec<f64> = raw.iter().enumerate().map(|(i, r)| if r.ok && in_pool(i) { r.lmean } else { f64::NAN }).collect();
        let rh: Vec<f64> = raw.iter().enumerate().map(|(i, r)| if r.ok && in_pool(i) { r.rho_mom } else { f64::NAN }).collect();
        let k = glm::bin_median_trend(&a, &rh);
        rho = raw.iter().map(|r| if r.ok { glm::interp(&k, r.lmean).clamp(0.0, 0.99) } else { 0.0 }).collect();
        if let Some(pr) = prior_rho {
            rho = rho_with_prior(&raw, &rho, pr, &in_pool);
        }
        if std::env::var_os("HE_SHRINK_LOG").is_some() {
            let mut v: Vec<f64> = (0..raw.len()).filter(|&i| raw[i].ok).map(|i| rho[i]).collect();
            v.sort_by(f64::total_cmp);
            let q = |f: f64| v.get(((v.len().max(1) - 1) as f64 * f) as usize).copied().unwrap_or(f64::NAN);
            let knots: Vec<String> = k.iter().map(|(x, y)| format!("{x:.1}:{y:.4}")).collect();
            eprintln!("bbql rho: {} units, rho q10 {:.4} median {:.4} q90 {:.4}; trend (lmean:rho) {}", v.len(), q(0.1), q(0.5), q(0.9), knots.join(" "));
        }
        raw = he_par::map_range(units.n(), |i| if raw[i].ok { bin_raw(units.bin(i), tp, rho[i], false, drop_wald) } else { BinRaw::default() });
    }
    let ratio: Option<Vec<f64>> = if group && !robust { group_weights(units, tp, &mut raw, &rho, drop_wald) } else { None };
    let floor = 1.0; // [M-3j ④] also under bbql: sparse events otherwise get φ ≪ 1 and anti-conservative tests
    let (mut post, mut d0, mut s0) = moderated(&raw, trend, moderate, pool, floor);
    if let Some(dir) = std::env::var_os("HE_SHRINK_DUMP") {
        // one file per test: the units' own dispersion, its df, mean level, bbql rho and the moderated dispersion
        let path = std::path::Path::new(&dir).join(format!("shrink_{}_{}.tsv", raw.len(), std::process::id()));
        let mut s = String::from("phi\tdf\tlmean\trho\tpost\n");
        for (i, r) in raw.iter().enumerate().filter(|(_, r)| r.ok) {
            s.push_str(&format!("{}\t{}\t{}\t{}\t{}\n", r.phi, r.df, r.lmean, rho[i], post[i]));
        }
        let _ = std::fs::write(path, s);
    }
    if robust {
        // residuals scaled by the moderated dispersion, pooled over the units: one t distribution
        let z: Vec<f64> = raw
            .iter()
            .zip(&post)
            .enumerate()
            .filter(|(i, (r, p))| r.ok && p.is_finite() && in_pool(*i))
            .flat_map(|(_, (r, p))| r.resid.iter().map(move |e| e / p.sqrt()))
            .filter(|v| v.is_finite())
            .collect();
        let t = super::robust::t_fit(&z);
        if std::env::var_os("HE_ROBUST_LOG").is_some() {
            eprintln!("robust: {} residuals, nu {:.2}, scale {:.3}", z.len(), t.nu, t.scale);
        }
        if t.nu.is_finite() {
            raw = he_par::map_range(units.n(), |i| {
                    let (u, r, p, rh) = (units.bin(i), &raw[i], post[i], rho[i]);
                    if !r.ok || !p.is_finite() {
                        return r.clone();
                    }
                    let w: Vec<f64> = r.resid.iter().map(|e| if e.is_finite() { t.weight(e / p.sqrt()) } else { 1.0 }).collect();
                    if w.iter().all(|&x| x >= 1.0) {
                        return r.clone();
                    }
                    bin_raw_w(u, tp, rh, false, drop_wald, Some(&w))
                });
            (post, d0, s0) = moderated(&raw, trend, moderate, pool, floor);
        }
    }
    if std::env::var_os("HE_SHRINK_LOG").is_some() {
        let n = raw.iter().filter(|r| r.ok).count();
        eprintln!("shrink: {n} of {} units, prior df d0 {d0:.3}, prior dispersion s0 {s0:.4}, then dispersion^(1 - {disp_tol})", raw.len());
    }
    let post: Vec<f64> = if disp_tol > 0.0 { post.iter().map(|&v| if v.is_finite() { v.max(floor).powf(1.0 - disp_tol.clamp(0.0, 1.0)) } else { v }).collect() } else { post };
    let mut out: Vec<TestOut> = he_par::map_range(raw.len(), |i| {
            let r = &raw[i];
            if !r.ok || !post[i].is_finite() {
                return TestOut { p: f64::NAN, ..Default::default() };
            }
            let df2 = r.df + d0;
            let se = (post[i] * r.var_unscaled).sqrt();
            let (stat, df1, p) = if tp.use_wald {
                let t = r.est / se;
                (t, 1.0, glm::t_p(t, df2))
            } else {
                let f = r.dd.max(0.0) / (r.ddf * post[i]);
                (f, r.ddf, glm::f_sf(f, r.ddf, df2))
            };
            TestOut { est: r.est, se, effect: r.effect, per: r.per.clone(), stat, df1, df2, p, padj: f64::NAN, disp: r.phi, disp_post: post[i], disp_ratio: f64::NAN }
        });
    if let Some(r) = ratio {
        for (o, x) in out.iter_mut().zip(r) {
            o.disp_ratio = x;
        }
    }
    if !tp.meta.is_empty() {
        meta_out(tp, &mut out, &raw, &post);
    }
    fill_padj(&mut out);
    TestResult { name: tp.spec.name.clone(), out, d0, s0 }
}

/// A null labelling by sign flips (the score bootstrap of Kline & Santos 2012), for a test no relabelling keeps the null of: per unit
/// the null model (`red`: every term but the tested ones) is fitted as the test's own fit is (bbql rho on its depth trend, the
/// dispersion moderated over the units, floor 1); every sample's score (y - m p) / (1 + rho (m - 1)), scaled by 1 / sqrt(1 - h) (its
/// leverage in the null model), takes the sign `eps`; one Newton step from the null fit on the full model gives the flipped
/// coefficients b* = b0 + A^-1 X'(eps s) (A = X'WX). The test then reads b* as it reads a fit: the Wald (TREAT) or F of the tested
/// columns at the moderated dispersion, the effect from the fitted cells at b*. Main effects stay in b0; each sample keeps its own
/// variance; no unit is fitted again per flip but its null model.
fn flip_core<U: Units + ?Sized>(units: &U, tp: &TestPlan, eps: &[f64], trend: bool, bbql: bool, moderate: bool) -> TestResult {
    let (full, red) = (&tp.full, &tp.red);
    let tested = tp.tested_cols();
    let keep: Vec<usize> = (0..full.p).filter(|k| !tested.contains(k)).collect();
    let pc = glm::pseudo();
    let data = |u: Bin<'_>| -> (Vec<f64>, Vec<f64>) {
        let m = u.tot();
        if pc > 0.0 {
            (u.ijc.iter().zip(&m).map(|(&y, &t)| if t > 0.0 { y + pc } else { y }).collect(), m.iter().map(|&t| if t > 0.0 { t + 2.0 * pc } else { t }).collect())
        } else {
            (u.ijc.to_vec(), m)
        }
    };
    let lmean = |m: &[f64]| (m.iter().sum::<f64>() / m.len() as f64).max(1e-3).ln();
    // the null fits: binomial for the rho trend, then at each unit's rho
    let f0: Vec<Option<Fit>> = he_par::map_range(units.n(), |i| {
        let u = units.bin(i);
        let (y, m) = data(u);
        glm::irls_w(&y, &m, u.off, red, 0.0, None)
    });
    let mut rho = vec![0.0; units.n()];
    let mut fits = f0;
    if bbql {
        let a: Vec<f64> = (0..units.n()).map(|i| units.bin(i)).zip(&fits).map(|(u, f)| if f.is_some() { lmean(&u.tot()) } else { f64::NAN }).collect();
        let rh: Vec<f64> = fits.iter().map(|f| f.as_ref().map_or(f64::NAN, |f| f.rho_mom)).collect();
        let k = glm::bin_median_trend(&a, &rh);
        rho = a.iter().map(|&x| if x.is_finite() { glm::interp(&k, x).clamp(0.0, 0.99) } else { 0.0 }).collect();
        fits = he_par::map_range(units.n(), |i| {
            let (y, m) = data(units.bin(i));
            glm::irls_w(&y, &m, units.bin(i).off, red, rho[i], None)
        });
    }
    let raw: Vec<BinRaw> = (0..units.n()).map(|i| units.bin(i)).zip(&fits).map(|(u, f)| match f {
        Some(f) if f.df > 0.0 => BinRaw { ok: true, phi: f.pearson / f.df, df: f.df - (full.p - red.p) as f64, lmean: lmean(&u.tot()), ..Default::default() },
        _ => BinRaw::default(),
    }).collect();
    let (post, d0, s0) = moderated(&raw, trend, moderate, None, 1.0);
    let q = tested.len();
    let meta = !tp.meta.is_empty();
    let none = || (TestOut { p: f64::NAN, ..Default::default() }, BinRaw::default());
    let res: Vec<(TestOut, BinRaw)> = he_par::map_range(units.n(), |i| {
        let (Some(f), r) = (&fits[i], &raw[i]) else { return none() };
        if !r.ok || !post[i].is_finite() || r.df <= 0.0 {
            return none();
        }
        let (y, m) = data(units.bin(i));
        let n = m.len();
        let v = |j: usize| 1.0 + rho[i] * (m[j] - 1.0).max(0.0);
        let pr: Vec<f64> = (0..n).map(|j| 1.0 / (1.0 + (-(red.row(j).iter().zip(&f.beta).map(|(a, b)| a * b).sum::<f64>() + units.bin(i).off)).exp())).collect();
        let w: Vec<f64> = (0..n).map(|j| m[j] * pr[j] * (1.0 - pr[j]) / v(j)).collect();
        let s: Vec<f64> = (0..n).map(|j| (y[j] - m[j] * pr[j]) / v(j)).collect();
        let xtwx = |d: &Dm| -> Vec<f64> {
            let p = d.p;
            let mut a = vec![0.0; p * p];
            for j in 0..n {
                let x = d.row(j);
                for r in 0..p {
                    for c in 0..p {
                        a[r * p + c] += w[j] * x[r] * x[c];
                    }
                }
            }
            a
        };
        let inv = |a: &[f64], p: usize| super::linalg::cholesky(a, p).map(|l| super::linalg::chol_inv(&l, p));
        let (Some(a0i), Some(ai)) = (inv(&xtwx(red), red.p), inv(&xtwx(full), full.p)) else { return none() };
        let quad = |ainv: &[f64], x: &[f64], p: usize| (0..p).map(|r| x[r] * (0..p).map(|c| ainv[r * p + c] * x[c]).sum::<f64>()).sum::<f64>();
        // the flipped, leverage-scaled scores, one Newton step on the full model
        let g: Vec<f64> = (0..full.p)
            .map(|k| (0..n).map(|j| full.row(j)[k] * eps[j] * s[j] / (1.0 - (w[j] * quad(&a0i, red.row(j), red.p)).min(0.99)).sqrt()).sum::<f64>())
            .collect();
        let mut b: Vec<f64> = (0..full.p).map(|r| (0..full.p).map(|c| ai[r * full.p + c] * g[c]).sum::<f64>()).collect();
        for (k, &fk) in keep.iter().enumerate() {
            b[fk] += f.beta[k];
        }
        let df2 = r.df + d0;
        let (effect, per) = effects(tp, |d| glm::fitted_psi(d, &b));
        let (est, var) = tp.wald.as_ref().map_or((f64::NAN, f64::NAN), |c| (c.iter().zip(&b).map(|(x, y)| x * y).sum::<f64>(), quad(&ai, c, full.p)));
        if meta {
            // the parts of the flipped coefficients; their mean below (`meta_out`)
            let o = TestOut { effect, per: per.clone(), disp: r.phi, disp_post: post[i], disp_ratio: f64::NAN, padj: f64::NAN, ..Default::default() };
            return (o, BinRaw { ok: true, per, meta: meta_parts(tp, &b, &ai), ..Default::default() });
        }
        let se = (post[i] * var).sqrt();
        let (stat, df1, p) = if q == 1 && est.is_finite() {
            let t = est / se;
            (t, 1.0, glm::t_p(t, df2))
        } else {
            // the tested columns' Wald F
            let bt: Vec<f64> = tested.iter().map(|&k| b[k]).collect();
            let vt: Vec<f64> = tested.iter().flat_map(|&r| tested.iter().map(move |&c| (r, c))).map(|(r, c)| ai[r * full.p + c]).collect();
            match super::linalg::cholesky(&vt, q).map(|l| super::linalg::chol_inv(&l, q)) {
                Some(vi) => {
                    let fstat = quad(&vi, &bt, q) / (q as f64 * post[i]);
                    (fstat, q as f64, glm::f_sf(fstat, q as f64, df2))
                }
                None => (f64::NAN, q as f64, f64::NAN),
            }
        };
        (TestOut { est, se, effect, per, stat, df1, df2, p, padj: f64::NAN, disp: r.phi, disp_post: post[i], disp_ratio: f64::NAN }, BinRaw::default())
    });
    let (mut out, parts): (Vec<TestOut>, Vec<BinRaw>) = res.into_iter().unzip();
    if meta {
        meta_out(tp, &mut out, &parts, &post);
    }
    fill_padj(&mut out);
    TestResult { name: tp.spec.name.clone(), out, d0, s0 }
}

/// The two fitted sides of a test's effect (dpsi_pct = the effect over the larger): a two-level comparison or a `random:`
/// test its case and control ([a, b]; a two-level factor: level 2, reference); a factor of more levels or an interaction the highest
/// and the lowest fitted level or cell; NaN otherwise.
pub fn sides(tp: &TestPlan, per: &[f64]) -> (f64, f64) {
    match &tp.effect {
        Effect::Contrast { .. } | Effect::Meta { .. } | Effect::MetaSet if per.len() == 2 => (per[0], per[1]),
        Effect::Levels { .. } if per.len() == 2 => (per[1], per[0]),
        Effect::Levels { .. } | Effect::Interaction { .. } if per.len() > 2 => {
            let f = per.iter().copied().filter(|x| x.is_finite());
            (f.clone().fold(f64::NAN, f64::max), f.fold(f64::NAN, f64::min))
        }
        _ => (f64::NAN, f64::NAN),
    }
}

/// `random:` tests: per unit the levels' effects at the moderated dispersion -> their random-effects mean (`meta::combine_set`). The
/// fitted sides (`per`: a, b): two levels of a factor, the levels' cells under the same weights; else the ends of the mean effect's
/// curve about the unit's mean PSI (`meta::Set::ends`).
fn meta_out(tp: &TestPlan, out: &mut [TestOut], raw: &[BinRaw], post: &[f64]) {
    let parts: Vec<Vec<super::meta::Part>> = raw.iter().zip(post).map(|(r, &p)| if r.ok && p.is_finite() { r.meta.iter().map(|(e, v)| (e.clone(), v.iter().map(|v| v * p).collect())).collect() } else { Vec::new() }).collect();
    let (m, _) = super::meta::combine_set(&tp.meta, &parts);
    for ((o, r), m) in out.iter_mut().zip(raw).zip(m) {
        if m.beta.is_empty() {
            o.p = f64::NAN;
            continue;
        }
        let (a, b) = if let Effect::MetaSet = tp.effect {
            let (hi, lo) = tp.meta.ends(&m.beta);
            let psi = |d: f64| 1.0 / (1.0 + (-(r.per[0] + d)).exp());
            (psi(hi), psi(lo))
        } else {
            let side = |off: usize| m.w.iter().enumerate().map(|(k, w)| if *w > 0.0 { w * r.per[2 * k + off] } else { 0.0 }).sum::<f64>();
            (side(0), side(1))
        };
        let est = if tp.meta.q == 1 { m.beta[0] } else { f64::NAN };
        (o.est, o.se, o.stat, o.df1, o.df2, o.p, o.effect, o.per) = (est, m.se, m.stat, m.df1, m.df2, m.p, a - b, vec![a, b]);
    }
}

/// [M-3k] Each group its own dispersion (`test_bin_ql_prior` `group`): phi_g per unit and group at the unit's rho, moderated per group
/// over the units, then every unit fitted again with its samples weighted by 1 / their group's phi; returns phi_case / phi_control per
/// unit. None unless the plan is two groups.
fn group_weights<U: Units + ?Sized>(units: &U, tp: &TestPlan, raw: &mut Vec<BinRaw>, rho: &[f64], drop_wald: bool) -> Option<Vec<f64>> {
    if tp.full.p != 2 {
        return None;
    }
    let case: Vec<bool> = (0..tp.full.n).map(|i| tp.full.row(i)[1] > 0.5).collect();
    let pc = glm::pseudo();
    // phi and df of each group per unit
    let ph: Vec<[(f64, f64); 2]> = he_par::map_range(units.n(), |i| {
            let (u, r, rt) = (units.bin(i), &raw[i], rho[i]);
            let mut out = [(f64::NAN, 0.0); 2];
            if !r.ok {
                return out;
            }
            let t = u.tot();
            for (g, want) in [(0usize, true), (1usize, false)] {
                let (mut sy, mut sm, mut k) = (0.0, 0.0, 0usize);
                for i in 0..t.len() {
                    if case[i] == want && t[i] > 0.0 {
                        sy += u.ijc[i] + pc;
                        sm += t[i] + 2.0 * pc;
                        k += 1;
                    }
                }
                if k < 2 || sy <= 0.0 || sy >= sm {
                    continue;
                }
                let p = sy / sm;
                let mut x2 = 0.0;
                for i in 0..t.len() {
                    if case[i] == want && t[i] > 0.0 {
                        let (y, m) = (u.ijc[i] + pc, t[i] + 2.0 * pc);
                        x2 += (y - m * p).powi(2) / (m * p * (1.0 - p) * (1.0 + rt * (m - 1.0)));
                    }
                }
                out[g] = (x2 / (k - 1) as f64, (k - 1) as f64);
            }
            out
        });
    let mut post = [Vec::new(), Vec::new()];
    for g in 0..2 {
        let x: Vec<f64> = ph.iter().map(|v| v[g].0).collect();
        let d: Vec<f64> = ph.iter().map(|v| v[g].1).collect();
        let (p, d0, s0) = glm::squeeze(&x, &d, 1e-3);
        if std::env::var_os("HE_PRIOR_LOG").is_some() {
            eprintln!("group dispersion: {} prior level {:.3}, d0 {:.2}", if g == 0 { "case" } else { "control" }, s0, d0);
        }
        // a unit without its own phi in a group takes the group's prior level
        post[g] = p.iter().map(|&v| if v.is_finite() { v } else { s0.max(1e-3) }).collect();
    }
    let refit: Vec<BinRaw> = he_par::map_range(units.n(), |k| {
            let u = units.bin(k);
            if !raw[k].ok {
                return raw[k].clone();
            }
            // relative weights (mean 1 over the samples with reads): the groups' balance; the overall level stays with the dispersion
            // the fit estimates, and the residual df with the samples
            let t = u.tot();
            let mut w: Vec<f64> = case.iter().map(|&c| 1.0 / post[if c { 0 } else { 1 }][k]).collect();
            let used: Vec<usize> = (0..w.len()).filter(|&i| t[i] > 0.0).collect();
            let mw = used.iter().map(|&i| w[i]).sum::<f64>() / used.len().max(1) as f64;
            if mw > 0.0 {
                for x in w.iter_mut() {
                    *x /= mw;
                }
            }
            let r = bin_raw_w(u, tp, rho[k], false, drop_wald, Some(&w));
            if r.ok { r } else { raw[k].clone() }
        });
    *raw = refit;
    Some((0..units.n()).map(|k| post[0][k] / post[1][k]).collect())
}

/// Beta-binomial path: ρ per event, trended normal prior on logit ρ, MAP ρ̃, then LRT / Wald. [M-3i]
pub fn test_bin_bb<U: Units + ?Sized>(units: &U, tp: &TestPlan) -> TestResult {
    let lr_hat: Vec<f64> = he_par::map_range(units.n(), |i| { let u = units.bin(i); glm::bb_rho(u.ijc, &u.tot(), u.off, &tp.full, None) });
    let lmean: Vec<f64> = (0..units.n()).map(|i| { let u = units.bin(i); (u.tot().iter().sum::<f64>() / u.ijc.len() as f64).max(1e-3).ln() }).collect();
    let (trend, var) = prior_trend(&lmean, &lr_hat);
    let out_raw: Vec<(BinRaw, f64)> = he_par::map_range(units.n(), |i| {
            let u = units.bin(i);
            let t = glm::bb_rho(u.ijc, &u.tot(), u.off, &tp.full, Some((trend(lmean[i]), var)));
            let rho = 1.0 / (1.0 + (-t).exp());
            (bin_raw(u, tp, rho, true, false), t)
        });
    let mut out: Vec<TestOut> = he_par::map_range(out_raw.len(), |i| {
            let (r, t) = &out_raw[i];
            if !r.ok {
                return TestOut { p: f64::NAN, ..Default::default() };
            }
            let se = r.var_unscaled.sqrt();
            let (stat, df1, p) = if tp.use_wald {
                let z = r.est / se;
                (z, 1.0, glm::t_p(z, f64::INFINITY))
            } else {
                let lr = r.lr.max(0.0);
                (lr, r.ddf, chisq_sf(lr, r.ddf))
            };
            TestOut { est: r.est, se, effect: r.effect, per: r.per.clone(), stat, df1, df2: f64::INFINITY, p, padj: f64::NAN, disp: 1.0 / (1.0 + (-lr_hat[i]).exp()), disp_post: 1.0 / (1.0 + (-t).exp()), disp_ratio: f64::NAN }
        });
    fill_padj(&mut out);
    TestResult { name: tp.spec.name.clone(), out, d0: f64::NAN, s0: var }
}

/// Trend of logit ρ̂ on log mean reads: medians in quantile bins, linearly interpolated; prior
/// variance = (1.4826·MAD of the residuals)², at least 0.25.
fn prior_trend(x: &[f64], y: &[f64]) -> (impl Fn(f64) -> f64, f64) {
    let mut idx: Vec<usize> = (0..x.len()).filter(|&i| x[i].is_finite() && y[i].is_finite()).collect();
    idx.sort_by(|&a, &b| x[a].partial_cmp(&x[b]).unwrap());
    let nb = (idx.len() / 200).clamp(1, 20);
    let mut knots: Vec<(f64, f64)> = Vec::new();
    for b in 0..nb {
        let s = &idx[b * idx.len() / nb..(b + 1) * idx.len() / nb];
        if s.is_empty() {
            continue;
        }
        knots.push((med(&s.iter().map(|&i| x[i]).collect::<Vec<_>>()), med(&s.iter().map(|&i| y[i]).collect::<Vec<_>>())));
    }
    if knots.is_empty() {
        knots.push((0.0, -4.0));
    }
    let k2 = knots.clone();
    let f = move |v: f64| -> f64 {
        if v <= k2[0].0 {
            return k2[0].1;
        }
        for w in k2.windows(2) {
            if v <= w[1].0 {
                let t = (v - w[0].0) / (w[1].0 - w[0].0).max(1e-12);
                return w[0].1 + t * (w[1].1 - w[0].1);
            }
        }
        k2.last().unwrap().1
    };
    let res: Vec<f64> = idx.iter().map(|&i| y[i] - f(x[i])).collect();
    let m = med(&res);
    let mad = med(&res.iter().map(|r| (r - m).abs()).collect::<Vec<_>>()) * 1.4826;
    (f, (mad * mad).max(0.25))
}

fn med(v: &[f64]) -> f64 {
    let mut s: Vec<f64> = v.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap());
    if s.is_empty() {
        return f64::NAN;
    }
    if s.len() % 2 == 1 {
        s[s.len() / 2]
    } else {
        0.5 * (s[s.len() / 2 - 1] + s[s.len() / 2])
    }
}

fn fill_padj(out: &mut [TestOut]) {
    let ix: Vec<usize> = (0..out.len()).filter(|&i| out[i].p.is_finite()).collect();
    let adj = bh(&ix.iter().map(|&i| out[i].p).collect::<Vec<_>>());
    for (k, &i) in ix.iter().enumerate() {
        out[i].padj = adj[k];
    }
}


// ---------------------------------------------------------------------------------------------
// Dirichlet-multinomial units

/// Rows = model samples, columns = junctions.
pub type DmUnit = Vec<Vec<f64>>;

/// LRT of one DM unit; effect = signed largest |change| of a junction share, `per` = that
/// junction's per-level values; `est` carries the junction index. [M-3f, M-4f]
pub fn test_dm(units: &[DmUnit], tp: &TestPlan) -> TestResult {
    let mut out: Vec<TestOut> = he_par::map(units, |y| {
            let k = y[0].len();
            let f1 = dm::fit(y, &tp.full);
            let f0 = dm::fit(y, &tp.red);
            let lr = (2.0 * (f1.obj - f0.obj)).max(0.0);
            let df = ((k - 1) * (tp.full.p - tp.red.p)) as f64;
            // per junction effects
            let mut best = (f64::NAN, 0usize, vec![]);
            for c in 0..k {
                let (e, per) = effects(tp, |d| dm::shares(d, &f1).iter().map(|r| r[c]).collect());
                if best.0.is_nan() || e.abs() > best.0.abs() {
                    best = (e, c, per);
                }
            }
            TestOut { est: best.1 as f64, se: f64::NAN, effect: best.0, per: best.2, stat: lr, df1: df, df2: f64::INFINITY, p: chisq_sf(lr, df), padj: f64::NAN, disp: f64::NAN, disp_post: f64::NAN, disp_ratio: f64::NAN }
        });
    fill_padj(&mut out);
    TestResult { name: tp.spec.name.clone(), out, d0: f64::NAN, s0: f64::NAN }
}

/// The depth trend of the DM precision over a test space: per unit ln of its mean reads per sample and the ln precision of its fit
/// under the reduced model; equal-count bins of depth (at most 10), the median precision of each, linearly interpolated (flat beyond
/// the ends); the spread = 1.4826 x the MAD of the residuals (floor 0.25). Returns (bin centres, bin medians, spread).
fn precision_trend(depth: &[f64], lp: &[f64]) -> (Vec<f64>, Vec<f64>, f64) {
    let mut ix: Vec<usize> = (0..depth.len()).filter(|&i| depth[i].is_finite() && lp[i].is_finite()).collect();
    if ix.is_empty() {
        return (vec![0.0], vec![0.0], 1.0);
    }
    ix.sort_by(|&a, &b| depth[a].total_cmp(&depth[b]));
    let med = |v: &mut Vec<f64>| -> f64 {
        v.sort_by(|a, b| a.total_cmp(b));
        let n = v.len();
        if n % 2 == 1 { v[n / 2] } else { 0.5 * (v[n / 2 - 1] + v[n / 2]) }
    };
    let nb = (ix.len() / 200).clamp(1, 10);
    let (mut xs, mut ys) = (Vec::new(), Vec::new());
    for b in 0..nb {
        let part = &ix[b * ix.len() / nb..(b + 1) * ix.len() / nb];
        xs.push(med(&mut part.iter().map(|&i| depth[i]).collect()));
        ys.push(med(&mut part.iter().map(|&i| lp[i]).collect()));
    }
    let tr = (xs.clone(), ys.clone(), 0.0);
    let mut res: Vec<f64> = ix.iter().map(|&i| (lp[i] - trend_at(&tr, depth[i])).abs()).collect();
    let sd = (1.4826 * med(&mut res)).max(0.25);
    (xs, ys, sd)
}

fn trend_at(t: &(Vec<f64>, Vec<f64>, f64), x: f64) -> f64 {
    let (xs, ys, _) = t;
    if !x.is_finite() || x <= xs[0] {
        return ys[0];
    }
    for i in 1..xs.len() {
        if x <= xs[i] {
            let w = if xs[i] > xs[i - 1] { (x - xs[i - 1]) / (xs[i] - xs[i - 1]) } else { 1.0 };
            return ys[i - 1] + w * (ys[i] - ys[i - 1]);
        }
    }
    *ys.last().unwrap()
}

/// The label-free part of `test_dm_eb` (the precision prior of every unit and its fit under the reduced model): the reduced model of
/// a two-group test has no group term, so neither depends on the labels, and the permutations of a test reuse it (`test_dm_eb_with`).
pub struct DmEbPrep {
    /// per unit: the prior of its ln precision (mean, sd)
    pub prior: Vec<(f64, f64)>,
    /// per unit: the objective of its reduced fit with that prior
    pub obj0: Vec<f64>,
}

/// The precision prior of the units (depth trend of their reduced fits, `precision_trend`) and their reduced fits under it.
pub fn dm_eb_prepare(units: &[DmUnit], tp: &TestPlan) -> DmEbPrep {
    let depth: Vec<f64> = units.iter().map(|y| (y.iter().flatten().sum::<f64>() / y.len().max(1) as f64).ln()).collect();
    let lp: Vec<f64> = he_par::map(units, |y| dm::ln_precision(&dm::fit(y, &tp.red)));
    let tr = precision_trend(&depth, &lp);
    let prior: Vec<(f64, f64)> = depth.iter().map(|&d| (trend_at(&tr, d), tr.2)).collect();
    let obj0 = he_par::map_range(units.len(), |i| dm::fit_with(&units[i], &tp.red, Some(prior[i])).obj);
    DmEbPrep { prior, obj0 }
}

/// LRT of DM units with an empirical-Bayes precision: the precision of every unit is drawn towards the depth trend of the precisions of
/// all the units of the test (`precision_trend`, from fits under the reduced model), as the dispersion of the binomial tests is
/// moderated over its family. The units are one test space (the space left after the point tests, say): the prior is theirs.
pub fn test_dm_eb(units: &[DmUnit], tp: &TestPlan) -> TestResult {
    let prep = dm_eb_prepare(units, tp);
    test_dm_eb_with(units, tp, &prep)
}

/// `test_dm_eb` with its label-free part given (`dm_eb_prepare` of the same units, in any order of the samples): one fit per unit.
pub fn test_dm_eb_with(units: &[DmUnit], tp: &TestPlan, prep: &DmEbPrep) -> TestResult {
    let mut out: Vec<TestOut> = he_par::map_range(units.len(), |i| {
            let y = &units[i];
            let k = y[0].len();
            let f1 = dm::fit_with(y, &tp.full, Some(prep.prior[i]));
            let lr = (2.0 * (f1.obj - prep.obj0[i])).max(0.0);
            let df = ((k - 1) * (tp.full.p - tp.red.p)) as f64;
            let mut best = (f64::NAN, 0usize, vec![]);
            for c in 0..k {
                let (e, per) = effects(tp, |d| dm::shares(d, &f1).iter().map(|r| r[c]).collect());
                if best.0.is_nan() || e.abs() > best.0.abs() {
                    best = (e, c, per);
                }
            }
            TestOut { est: best.1 as f64, se: f64::NAN, effect: best.0, per: best.2, stat: lr, df1: df, df2: f64::INFINITY, p: chisq_sf(lr, df), padj: f64::NAN, disp: f64::NAN, disp_post: f64::NAN, disp_ratio: f64::NAN }
        });
    fill_padj(&mut out);
    TestResult { name: tp.spec.name.clone(), out, d0: f64::NAN, s0: prep.prior.first().map_or(f64::NAN, |x| x.1) }
}

/// Two-group design `~ group` (ctrl = reference) and its exp - ctrl contrast plan: the first `n_exp` samples are the case group,
/// the next `n_ctrl` the control (the native test of the fusion, a transcript-piece test).
pub fn two_group_plan(n_exp: usize, n_ctrl: usize) -> Result<TestPlan> {
    let (exp, ctrl) = ("exp".to_string(), "ctrl".to_string());
    let mut vars: std::collections::BTreeMap<String, Var> = std::collections::BTreeMap::new();
    let idx: Vec<usize> = (0..n_exp).map(|_| 1).chain((0..n_ctrl).map(|_| 0)).collect();
    vars.insert("group".into(), Var::Factor { levels: vec![ctrl.clone(), exp.clone()], idx });
    let formula = super::spec::parse_formula("~ group", &mut vars)?;
    let samples: Vec<String> = (0..n_exp + n_ctrl).map(|i| format!("s{}", i)).collect();
    let sample_group: Vec<String> = (0..n_exp).map(|_| exp.clone()).chain((0..n_ctrl).map(|_| ctrl.clone())).collect();
    let t = TestSpec { name: "arbiter".into(), formula: formula.clone(), kind: TestKind::Contrast("group".into(), exp.clone(), ctrl.clone()), random: None, hidden: 0 };
    let spec = ModelSpec {
        proj: "arbiter".into(),
        samples,
        sample_group,
        groups: vec![ctrl, exp],
        vars,
        formula,
        tests: vec![t.clone()],
        order_var: None,
        level_var: None,
        compat: None,
        alpha: None,
    };
    plan(&spec, &t)
}

impl TestPlan {
    /// The same test as a null labelling by the sign flips `eps` of the samples' scores
    pub fn flipped(&self, eps: &[f64]) -> TestPlan {
        TestPlan { flip: Some(eps.to_vec()), ..self.clone() }
    }

    /// The columns of `full` a test drops (its null model is `red`): the dropped terms', or the coefficient's
    pub fn tested_cols(&self) -> Vec<usize> {
        if !self.drop_cols.is_empty() {
            return self.drop_cols.clone();
        }
        self.wald.as_ref().map_or(Vec::new(), |w| (0..w.len()).filter(|&k| w[k] != 0.0).collect())
    }

    /// The same test with its samples permuted: `perm[i]` = the sample that takes row i. Fitting the units with this plan equals fitting
    /// the units with their columns permuted by `perm` under the original plan, without touching the units.
    pub fn permuted(&self, perm: &[usize]) -> TestPlan {
        let mut src = vec![0; perm.len()];
        for (i, &j) in perm.iter().enumerate() {
            src[j] = i;
        }
        TestPlan {
            full: self.full.rows_by(&src),
            red: self.red.rows_by(&src),
            alt: self.alt.iter().map(|d| d.rows_by(&src)).collect(),
            by_rows: self.by_rows.iter().map(|(l, r)| (l.clone(), r.iter().map(|&i| perm[i]).collect())).collect(),
            ..self.clone()
        }
    }
}
