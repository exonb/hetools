//! The permutations of a design-model test, shared by every lane that tests the model (splicing, gene expression): the samples
//! relabelled within the strata of the formula's untested factors, balanced and distinct, the untested numeric covariates travelling
//! with their samples.
use super::fit::{self, TestPlan};
use super::spec::{ModelSpec, TestKind, TestSpec, Var};
use anyhow::Result;

/// The variable a formula variable stands for (`poly(x, k)` -> `x`)
fn base_of(spec: &ModelSpec, v: &str) -> String {
    match spec.vars.get(v) {
        Some(Var::Poly { base, .. }) => base.clone(),
        _ => v.to_string(),
    }
}

/// Can the samples of test `t` be relabelled under its null? The null model is the formula without the tested terms (a
/// contrast: without nothing but the two levels made one); the tested variables may be shuffled when no term of it holds one of them.
/// Not so for an interaction (its main effects stay) nor for a main effect an interaction holds: such a test takes its lfdr from an
/// empirical null of its own p values (`he_fdr::empirical`).
pub fn exchangeable(spec: &ModelSpec, t: &TestSpec) -> bool {
    let (tested, _) = test_strata(spec, t);
    let tested_terms: Vec<String> = match &t.kind {
        TestKind::Drop(ts) => ts.clone(),
        TestKind::Coef(c) => vec![c.clone()],
        TestKind::Contrast(f, _, _) => vec![f.clone()],
    };
    t.formula.terms.iter().filter(|x| !tested_terms.contains(&x.label())).all(|x| x.0.iter().all(|v| !tested.contains(&base_of(spec, v))))
}

/// Where the null of a test comes from, in this order: its samples relabelled (`exchangeable`, and no numeric covariate in its null
/// model: a relabelling would change how the tested labels go with it); else its null model's per-sample scores flipped
/// (`model_flips`, `fit::flip_core`: the null model keeps every term but the tested ones, covariates and main effects stay, each sample
/// keeps its own variance), when the full model leaves at least `MIN_FLIP_DF` residual df; else an empirical null of the test's own p
/// (`he_fdr::empirical`). A contrast cannot be flipped (its null model merges two levels): it is relabelled, covariates or not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NullKind {
    Relabel,
    Flip,
    Empirical,
}

/// Least residual df of the full model for sign flips (fewer leave the flipped scores too few independent directions)
pub const MIN_FLIP_DF: usize = 6;

pub fn null_kind(spec: &ModelSpec, t: &TestSpec) -> NullKind {
    null_choice(spec, t).0
}

/// `null_kind` and why, for the log
pub fn null_choice(spec: &ModelSpec, t: &TestSpec) -> (NullKind, String) {
    let contrast = matches!(t.kind, TestKind::Contrast(..));
    let (tested, _) = test_strata(spec, t);
    let covariate = spec.vars.iter().any(|(k, v)| matches!(v, Var::Num { .. }) && !tested.contains(k) && t.formula.terms.iter().any(|x| x.0.iter().any(|y| base_of(spec, y) == *k)));
    let df = spec.matrix(&t.formula, None).map_or(0, |d| spec.n().saturating_sub(d.p));
    let flip = !contrast && df >= MIN_FLIP_DF;
    match (exchangeable(spec, t), covariate, flip) {
        (true, false, _) => (NullKind::Relabel, "relabelled: no other term of the null model holds the tested variables".into()),
        (true, true, true) => (NullKind::Flip, "sign flips: the null model has a numeric covariate a relabelling would part from the tested labels".into()),
        (true, true, false) => (NullKind::Relabel, "relabelled, with a numeric covariate travelling with the samples (no flip applies)".into()),
        (false, _, true) => (NullKind::Flip, format!("sign flips of the null model's scores: the null model holds the tested variables ({df} residual df)")),
        (false, _, false) => (NullKind::Empirical, format!("empirical null: the null model holds the tested variables and no flip applies ({}{df} residual df)", if contrast { "a contrast; " } else { "" })),
    }
}

/// `nflip` sign flips of the `n` samples' scores (Rademacher), distinct and none the real data: a flip and its negation give the same
/// test (the first sample keeps its sign), and the identity is left out. Also how many there are (2^(n-1) - 1).
pub fn model_flips(n: usize, nflip: usize, seed: u64) -> (Vec<Vec<f64>>, usize) {
    let avail = if n >= 64 { usize::MAX } else { (1usize << (n - 1)).saturating_sub(1) };
    let mut rng = Rng(seed ^ 0xF11B_5EED);
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for _ in 0..nflip.max(1) * 50 {
        if out.len() >= nflip.min(avail) {
            break;
        }
        let bits: Vec<bool> = (0..n).map(|i| i > 0 && rng.below(2) == 1).collect();
        if bits.iter().all(|b| !b) || !seen.insert(bits.clone()) {
            continue;
        }
        out.push(bits.iter().map(|&b| if b { -1.0 } else { 1.0 }).collect());
    }
    (out, avail)
}

/// The variables a test tests (`poly(x, k)` columns map to `x`) and the stratum of every model sample for its permutations: the levels
/// of the formula's factors it does not test. A contrast relabels only the samples of its two levels (the others keep their labels:
/// each its own stratum). Numeric variables it does not test make no strata (each sample has its own value, so no sample could move):
/// they travel with the samples' counts instead (`carry_numeric`).
pub fn test_strata(spec: &ModelSpec, t: &TestSpec) -> (Vec<String>, Vec<u64>) {
    let base = |v: &str| base_of(spec, v);
    let names = |term: &str| term.split(':').map(base).collect::<Vec<_>>();
    let mut tested: Vec<String> = match &t.kind {
        TestKind::Drop(ts) => ts.iter().flat_map(|x| names(x)).collect(),
        TestKind::Coef(c) => names(c),
        TestKind::Contrast(f, _, _) => vec![f.clone()],
    };
    tested.sort();
    tested.dedup();
    let mut keys = vec![0u64; spec.n()];
    let mut seen = std::collections::BTreeSet::new();
    for v in t.formula.terms.iter().flat_map(|x| x.0.iter().map(|v| base(v))) {
        if tested.contains(&v) || !seen.insert(v.clone()) {
            continue;
        }
        let Some(Var::Factor { idx, .. }) = spec.vars.get(&v) else { continue };
        for (k, &x) in keys.iter_mut().zip(idx) {
            *k = k.wrapping_mul(0x100000001B3).wrapping_add(x as u64 ^ 0xcbf29ce484222325);
        }
    }
    // a contrast: the samples of its other levels stay where they are
    if let TestKind::Contrast(f, a, b) = &t.kind {
        if let Some(Var::Factor { idx, levels, .. }) = spec.vars.get(f) {
            let at = |l: &String| levels.iter().position(|x| x == l);
            let (ia, ib) = (at(a), at(b));
            for (i, k) in keys.iter_mut().enumerate() {
                if Some(idx[i]) != ia && Some(idx[i]) != ib {
                    *k = u64::MAX - i as u64;
                }
            }
        }
    }
    (tested, keys)
}

/// The model of one permutation when the formula has numeric variables the test does not test: each takes the values of the samples
/// whose counts move (`perm[i]` -> position i), so a sample keeps its own covariates and only the tested labels change; `None` when
/// there are none (the real plan serves every permutation).
pub fn carry_numeric(spec: &ModelSpec, ts: &TestSpec, tested: &[String], perm: &[usize]) -> Result<Option<TestPlan>> {
    let carried: Vec<String> = spec.vars.iter().filter(|(k, v)| matches!(v, Var::Num { .. }) && !tested.contains(k)).map(|(k, _)| k.clone()).collect();
    if carried.is_empty() {
        return Ok(None);
    }
    let mut sp = spec.clone();
    for k in &carried {
        if let Some(Var::Num { v }) = sp.vars.get_mut(k) {
            let old = v.clone();
            for (i, &j) in perm.iter().enumerate() {
                v[i] = old[j];
            }
        }
    }
    Ok(Some(fit::plan(&sp, ts)?))
}

/// The plan of a test under one permutation (`perm[i]` = the sample whose counts take position i): the carried covariates moved
/// (`carry_numeric`), then the rows permuted, so fitting the real counts with it is fitting the permuted experiment.
pub fn permuted_plan(spec: &ModelSpec, ts: &TestSpec, tp: &TestPlan, tested: &[String], perm: &[usize]) -> Result<TestPlan> {
    Ok(carry_numeric(spec, ts, tested, perm)?.unwrap_or_else(|| tp.clone()).permuted(perm))
}

/// The permutations of a test, balanced and distinct. Balanced: inside every stratum (the values of the formula's variables the test does
/// not test) the samples of each real cell (the values of the tested variables) are dealt evenly over the permuted cells, so each
/// permuted cell holds the same share of every real cell and keeps no trace of the real effect (as the balanced splits of the
/// contrasts' curves; a random shuffle would often leave most of a real group together and count real changes as false ones). Distinct:
/// the labels each sample gets (`perm[i]` = the sample whose counts take position i, so sample perm[i] gets the labels of position i),
/// each factor's levels renamed in order of first appearance, differ from every other permutation and from the real labels (the same
/// key is the same fit and p: the same split, or a tested factor's levels exchanged as a whole). Returns the permutations, how many
/// distinct ones `nperm` x 50 draws found, and whether every stratum divides evenly.
pub fn model_perms(spec: &ModelSpec, t: &TestSpec, nperm: usize, seed: u64) -> (Vec<Vec<usize>>, usize, bool) {
    let (tested, strata) = test_strata(spec, t);
    let n = spec.n();
    let lab = |v: &str, i: usize| -> u64 {
        match spec.vars.get(v) {
            Some(Var::Factor { idx, .. }) => idx[i] as u64,
            Some(Var::Num { v }) => v[i].to_bits(),
            _ => 0,
        }
    };
    let key = |perm: &[usize]| -> Vec<u64> {
        let mut k = vec![0u64; n * tested.len()];
        for (f, v) in tested.iter().enumerate() {
            let mut l = vec![0u64; n];
            for (i, &j) in perm.iter().enumerate() {
                l[j] = lab(v, i);
            }
            if matches!(spec.vars.get(v), Some(Var::Factor { .. })) {
                let mut first: Vec<u64> = Vec::new();
                for x in l.iter_mut() {
                    let r = first.iter().position(|y| y == x).unwrap_or_else(|| {
                        first.push(*x);
                        first.len() - 1
                    });
                    *x = r as u64;
                }
            }
            k[f * n..(f + 1) * n].copy_from_slice(&l);
        }
        k
    };
    // the cells of every stratum: stratum -> real cell (tested labels) -> its samples
    let cell_of = |i: usize| -> Vec<u64> { tested.iter().map(|v| lab(v, i)).collect() };
    let mut st: std::collections::BTreeMap<u64, std::collections::BTreeMap<Vec<u64>, Vec<usize>>> = Default::default();
    for i in 0..n {
        st.entry(strata[i]).or_default().entry(cell_of(i)).or_default().push(i);
    }
    // a stratum of one sample (a contrast's other levels) stays as it is
    let even = st.values().filter(|cells| cells.values().map(|c| c.len()).sum::<usize>() > 1).all(|cells| {
        let l = cells.len();
        l > 1 && cells.values().all(|c| c.len() % l == 0)
    });
    let mut rng = Rng(seed ^ 0x6D0D_E1F0);
    let draw = |rng: &mut Rng| -> Vec<usize> {
        let mut perm: Vec<usize> = (0..n).collect();
        for cells in st.values() {
            let slots: Vec<&Vec<usize>> = cells.values().collect();
            let l = slots.len();
            // every real cell shuffled and dealt round-robin over the permuted cells (from a random first one)
            let mut got: Vec<Vec<usize>> = vec![Vec::new(); l];
            for c in cells.values() {
                let mut v = c.clone();
                rng.shuffle(&mut v);
                let off = rng.below(l);
                for (k, s) in v.into_iter().enumerate() {
                    got[(k + off) % l].push(s);
                }
            }
            // a permuted cell's positions take the samples dealt to it (sizes match when the cells are equal; else the rest is
            // spread over the cells with room)
            let mut spare: Vec<usize> = Vec::new();
            for (k, pos) in slots.iter().enumerate() {
                while got[k].len() > pos.len() {
                    spare.push(got[k].pop().unwrap());
                }
            }
            for (k, pos) in slots.iter().enumerate() {
                while got[k].len() < pos.len() {
                    got[k].push(spare.pop().expect("as many samples as positions"));
                }
                rng.shuffle(&mut got[k]);
                for (&i, &s) in pos.iter().zip(&got[k]) {
                    perm[i] = s;
                }
            }
        }
        perm
    };
    let mut seen = std::collections::HashSet::new();
    seen.insert(key(&(0..n).collect::<Vec<_>>()));
    let mut out = Vec::new();
    let mut found = 0usize;
    for _ in 0..nperm.max(1) * 50 {
        let pm = draw(&mut rng);
        if seen.insert(key(&pm)) {
            found += 1;
            if out.len() < nperm {
                out.push(pm);
            }
        }
    }
    (out, found, even)
}

/// splitmix64: the draws of the model permutations
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
    fn shuffle<T>(&mut self, v: &mut [T]) {
        for i in (1..v.len()).rev() {
            let j = self.below(i + 1);
            v.swap(i, j);
        }
    }
}
