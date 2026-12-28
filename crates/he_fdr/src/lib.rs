//! FDR reference curves by label permutation, shared by several programs. A program hands in its methods as test
//! handlers (`(g1, g2, null) -> tested units`, global sample indices); this crate chooses the permutations, runs the handlers over
//! the real contrast and every permutation, computes the curves and writes their tables.
//!
//! - [`out`]: the tables as columns, filed by the program ([`out::Sink`]); text only for a file ([`out::Files`]).
//! - [`curve`]: splits, curves, tables (`<label>`, `_recommend`, `_permutations`, `_rawp`, `_topn`, `_nullhist`, `_lfdr`, `_units`, svg).
//! - [`posterior`]: the local fdr of every unit's score from the permutations (P(real) = 1 - lfdr); a curve holds its own (`Curve::lfdr`).
//! - [`cond`]: the clfdr: that posterior given the unit's own stability under the permutations; it ranks and calls the units.
//! - [`kinds`]: the names of the unit types (the false calls are counted per type too: `<label>_by_type.csv`).
//! - [`locate`]: an optional table of places (the exact region of each unit) (their best ones are written with the place).
//! - [`run_contrast`]: the scheduler of one contrast.
use anyhow::Result;

pub mod cond;
pub mod curve;
pub mod labels;
pub mod kinds;
pub mod locate;
pub mod out;
pub mod posterior;
pub mod empirical;

pub use curve::{choose_splits, curve_of, curves_of, kept_corr, nlp_bin, rules, splits_of, strata_perms, sum_curve, write_both, Curve, CurveRow, Rule, Unit, ALPHAS, NLP_BIN, NLP_BINS};
pub use cond::{stratify, Pos, Stability, POS_NONE};
pub use posterior::Lfdr;

/// The permutations of the curves.
#[derive(Clone, Debug)]
pub struct Params {
    /// permutations of the contrast's sample labels, 0 = off
    pub perm: usize,
    /// seed of the permutation choice
    pub seed: u64,
}

impl Default for Params {
    fn default() -> Self {
        Params { perm: 0, seed: 1 }
    }
}

/// A method's test of two groups (global sample indices); `null` = a permuted contrast.
pub type Handler<'a> = dyn Fn(&[usize], &[usize], bool) -> Result<Vec<Unit>> + Sync + 'a;

/// One method of a contrast.
pub struct Method<'a> {
    pub name: &'a str,
    pub test: &'a Handler<'a>,
}

/// The tested units of the real contrast and of every permutation of one method (`side` permutations at a time).
pub fn run_units(m: &Method, cols: &[usize], n1: usize, splits: &Curve) -> Result<(Vec<Unit>, Vec<Vec<Unit>>)> {
    let side = side();
    let groups = |s: &[usize]| -> (Vec<usize>, Vec<usize>) {
        let g1: Vec<usize> = s.iter().map(|&j| cols[j]).collect();
        let g2: Vec<usize> = (0..cols.len()).filter(|j| !s.contains(j)).map(|j| cols[j]).collect();
        (g1, g2)
    };
    let real = (m.test)(&cols[..n1], &cols[n1..], false)?;
    let null = window(&splits.splits, side, |s| {
        let (g1, g2) = groups(s);
        (m.test)(&g1, &g2, true)
    })
    .into_iter()
    .collect::<Result<Vec<_>>>()?;
    Ok((real, null))
}

/// The curves of the methods of one contrast: `cols` = the contrast samples (experiment first, `n1` of them), `splits` = the
/// permutations (`splits_of`, positions in `cols`). The real test and the permutations of every method run as tasks, `side` at a time
/// (each handler is parallel inside; all at once would hold every permutation's working set).
/// Returns the curves of both rules per method, in the order of `methods`; `out` = where they are written (None: not written).
#[allow(clippy::too_many_arguments)]
pub fn run_contrast(
    methods: &[Method],
    cols: &[usize],
    n1: usize,
    splits: &Curve,
    min_dpsi: f64,
    out: Option<(&dyn crate::out::Sink, &str, &[String])>,
) -> Result<Vec<[Curve; 2]>> {
    let mut curves = Vec::with_capacity(methods.len());
    for m in methods {
        let (real, null) = run_units(m, cols, n1, splits)?;
        let c = curves_of(&real, &null, splits, min_dpsi);
        if let Some((sink, contrast, samples)) = out {
            write_both(sink, contrast, m.name, &c, samples, min_dpsi)?;
        }
        curves.push(c);
    }
    Ok(curves)
}

/// A test whose units fall into several families, each with a curve of its own (the evidence kinds of one test, or two readings of
/// one test: per row and per merged event). One test per split gives the units of every family.
pub struct Families<'a> {
    /// one name per family (the curve labels)
    pub names: &'a [&'a str],
    /// `(g1, g2, null)` -> the units of every family, in the order of `names`
    pub test: &'a (dyn Fn(&[usize], &[usize], bool) -> Result<Vec<Vec<Unit>>> + Sync + 'a),
}

/// The tested units of the real contrast and of every permutation of `f` (per family; per permutation, per family): `side` splits at a time
/// (1 for a test that holds a large working set).
pub fn run_families(f: &Families, cols: &[usize], n1: usize, splits: &Curve, side: usize) -> Result<(Vec<Vec<Unit>>, Vec<Vec<Vec<Unit>>>)> {
    let one = |g1: &[usize], g2: &[usize], null: bool| -> Result<Vec<Vec<Unit>>> {
        let v = (f.test)(g1, g2, null)?;
        anyhow::ensure!(v.len() == f.names.len(), "a test of {} families returned {}", f.names.len(), v.len());
        Ok(v)
    };
    let real = one(&cols[..n1], &cols[n1..], false)?;
    let null = window(&splits.splits, side, |s| {
        let g1: Vec<usize> = s.iter().map(|&j| cols[j]).collect();
        let g2: Vec<usize> = (0..cols.len()).filter(|j| !s.contains(j)).map(|j| cols[j]).collect();
        one(&g1, &g2, true)
    })
    .into_iter()
    .collect::<Result<Vec<_>>>()?;
    Ok((real, null))
}

/// `f` of every item, at most `side` at a time, in order: each of `side` lanes takes the next item as soon as its last one is done
/// (no batch waits for its slowest test; each test is parallel inside, so `side` bounds the working sets held at once).
pub fn window<T: Sync, R: Send>(items: &[T], side: usize, f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let next = AtomicUsize::new(0);
    let out: Vec<std::sync::Mutex<Option<R>>> = items.iter().map(|_| std::sync::Mutex::new(None)).collect();
    he_par::for_range(side.clamp(1, items.len().max(1)), |_| loop {
        let i = next.fetch_add(1, Ordering::Relaxed);
        if i >= items.len() {
            break;
        }
        let r = f(&items[i]);
        *out[i].lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
    });
    out.into_iter().map(|m| m.into_inner().unwrap_or_else(|e| e.into_inner()).expect("every item is done")).collect()
}

/// Splits side by side for a test that is parallel inside (each holds its own working set).
pub fn side() -> usize {
    (he_par::width() / 2).clamp(2, 12)
}

