//! Differential expression of the design model (`model:` block): every test of the block on the model samples, fitted by the
//! negative-binomial GLM with the design matrix of the test's formula (`he_nbglm::design`: covariates, blocks, numeric variables,
//! interactions), one fit per formula shared by its tests. The test is the one the model plan names: a contrast or a single
//! coefficient -> Wald test of that combination; a dropped term of one column -> Wald test of the column; of several columns ->
//! multi-degree-of-freedom Wald test (chi-square).
//!
//! Output `<out>/<test>.csv` (`out` = the deg folder's `model/`): gene_id, gene_symbol, baseMean, log2FoldChange, lfcSE, stat, df,
//! pvalue, padj, effect. log2FoldChange by `effect`:
//!   contrast      the fitted log2 ratio of the two levels (marginal over the other variables)
//!   slope_range   the change over the whole range of the numeric variable (fitted at its maximum minus at its minimum)
//!   slope_diff    that change in the last level of the interacting factor minus in its reference level
//!   levels        two levels: the second minus the reference; levels_range: more levels, the largest minus the smallest level mean
//!   random        `random:` tests: the random-effects mean over the levels of the random factor, as the change over the whole range of
//!                 the tested variables (a bend: + a U, - an inverted U)
//!   interaction   the difference of differences of the fitted cell means of largest size (2 x 2: the only one)
//!   group_range   a test without a single effect (a polynomial component, a set of terms): the largest minus the smallest fitted
//!                 log2 mean of the design groups (unsigned)
//! lfcSE is given for the effects that are one linear combination of the coefficients (contrast, slope_range, slope_diff, two levels).
//! Then the columns of `post` (TREAT, posterior, lfdr of the permutations): the permutations of a test move the samples within the
//! strata of the formula's untested factors (`he_stats::model::perm`, as for splicing tests), each fitted and tested as the
//! real labels; the curves go to `<out>/fdr_curve`.
use crate::write::{na, Dest};
use crate::{post, Cfg, Genes};
use anyhow::Result;
use he_nbglm::design::{self, DesignData, DesignFit};
use he_stats::model::fit::{self as mfit, Effect};
use he_stats::model::{meta, perm};
use he_stats::model::spec::{Dm, ModelSpec, TestKind, TestSpec};
use std::collections::HashMap;

/// Counts of the model samples over the tested genes: n x m (column-major), n = `keep.len()`
pub struct ModelCounts<'a> {
    pub genes: &'a Genes,
    /// gene index of every row
    pub keep: &'a [usize],
    pub counts: Vec<f64>,
    pub avg_len: Option<Vec<f64>>,
}

/// Column-major copy of a row-major design matrix
fn col_major(d: &Dm) -> Vec<f64> {
    let mut x = vec![0.0; d.n * d.p];
    for j in 0..d.n {
        for k in 0..d.p {
            x[j + d.n * k] = d.x[j * d.p + k];
        }
    }
    x
}

/// Mean row of a design matrix over `rows` (all rows when None)
fn mean_row(d: &Dm, rows: Option<&[usize]>) -> Vec<f64> {
    let all: Vec<usize> = (0..d.n).collect();
    let r = rows.unwrap_or(&all);
    (0..d.p).map(|k| r.iter().map(|&j| d.x[j * d.p + k]).sum::<f64>() / r.len().max(1) as f64).collect()
}

fn sub(a: &[f64], b: &[f64]) -> Vec<f64> {
    a.iter().zip(b).map(|(x, y)| x - y).collect()
}

/// c·β and its standard error on the log2 scale for gene i
fn lin(f: &DesignFit, i: usize, c: &[f64]) -> (f64, f64) {
    let (n, p) = (f.nz.len(), f.p);
    let ln2 = std::f64::consts::LN_2;
    let cov = &f.cov[i * p * p..(i + 1) * p * p];
    let est: f64 = (0..p).map(|k| c[k] * f.beta[i + n * k]).sum();
    let var: f64 = (0..p).map(|r| c[r] * (0..p).map(|k| cov[r * p + k] * c[k]).sum::<f64>()).sum();
    (est / ln2, var.sqrt() / ln2)
}

/// What the effect of a test is: one linear combination, or a per-gene function of the coefficients
enum Eff {
    Linear(&'static str, Vec<f64>),
    /// combinations whose largest minus smallest value is the effect (unsigned)
    Range(&'static str, Vec<Vec<f64>>),
    /// interaction: cell combinations (row-major na x nb)
    Inter(Vec<Vec<f64>>, usize, usize),
    /// `random:` test: the random-effects mean of the test itself (its change along the tested variables)
    Meta,
}

fn effect_of(spec: &ModelSpec, tp: &mfit::TestPlan) -> Eff {
    match &tp.effect {
        Effect::Slope { .. } => Eff::Linear("slope_range", sub(&mean_row(&tp.alt[1], None), &mean_row(&tp.alt[0], None))),
        Effect::SlopeDiff { .. } => {
            let d = |rows: &[usize]| sub(&mean_row(&tp.alt[1], Some(rows)), &mean_row(&tp.alt[0], Some(rows)));
            let (first, last) = (&tp.by_rows.first().unwrap().1, &tp.by_rows.last().unwrap().1);
            Eff::Linear("slope_diff", sub(&d(last), &d(first)))
        }
        Effect::Contrast { .. } => Eff::Linear("contrast", sub(&mean_row(&tp.alt[0], None), &mean_row(&tp.alt[1], None))),
        Effect::Levels { .. } if tp.alt.len() == 2 => Eff::Linear("levels", sub(&mean_row(&tp.alt[1], None), &mean_row(&tp.alt[0], None))),
        Effect::Levels { .. } => Eff::Range("levels_range", tp.alt.iter().map(|d| mean_row(d, None)).collect()),
        Effect::Interaction { na, nb, .. } => Eff::Inter(tp.alt.iter().map(|d| mean_row(d, None)).collect(), *na, *nb),
        Effect::Meta { .. } | Effect::MetaSet => Eff::Meta,
        Effect::Coef => {
            let rows: Vec<Vec<usize>> = spec.groups.iter().map(|g| (0..spec.n()).filter(|&i| &spec.sample_group[i] == g).collect()).collect();
            Eff::Range("group_range", rows.iter().filter(|r| !r.is_empty()).map(|r| mean_row(&tp.full, Some(r))).collect())
        }
    }
}

/// The test of a plan on a fit (Wald of the plan's combination, or of its dropped columns)
fn test_of(ts: &TestSpec, tp: &mfit::TestPlan, f: &DesignFit, m: usize) -> design::DesignTest {
    if !tp.meta.is_empty() {
        return meta_test(tp, f, m);
    }
    match &ts.kind {
        TestKind::Drop(_) if tp.drop_cols.len() > 1 => design::wald_set(f, m, &tp.drop_cols),
        TestKind::Drop(_) => {
            let mut c = vec![0.0; tp.full.p];
            c[tp.drop_cols[0]] = 1.0;
            design::wald(f, m, &c)
        }
        _ => design::wald(f, m, tp.wald.as_ref().expect("a Wald vector for a coefficient or contrast test")),
    }
}

/// A `random:` test of a fit: the levels' effects -> their random-effects mean
fn meta_test(tp: &mfit::TestPlan, f: &DesignFit, m: usize) -> design::DesignTest {
    meta_wald(&tp.meta, f, m)
}

/// The random-effects test of a fit over the levels of `set` (deg's and the grid's)
pub fn meta_wald(set: &meta::Set, f: &DesignFit, m: usize) -> design::DesignTest {
    let levels: Vec<&[Vec<f64>]> = set.levels.iter().map(|l| l.cs.as_slice()).collect();
    design::wald_meta(f, m, &levels, &|u| meta::combine_set(set, u).0.iter().map(|x| design::Combined { est: x.change(set), se: x.se, stat: x.stat, df: set.q, df2: x.df2, p: x.p }).collect())
}

/// The null tests of a model test: its permutations within strata, each fitted and tested as the real labels -> TREAT units, and the
/// permutations as a curve's header. None without permutations.
fn model_nulls(spec: &ModelSpec, ts: &TestSpec, tp: &mfit::TestPlan, mc: &ModelCounts, cfg: &Cfg, threads: usize) -> Result<Option<(Vec<Vec<he_fdr::Unit>>, he_fdr::Curve)>> {
    if cfg.perm == 0 {
        return Ok(None);
    }
    let (n, m) = (mc.keep.len(), spec.n());
    if perm::null_kind(spec, ts) == perm::NullKind::Flip {
        // the null model fitted once; every flip one step from it (`design::flip`)
        let (flips, n_available) = perm::model_flips(m, cfg.perm, cfg.seed);
        let d0 = DesignData { counts: mc.counts.clone(), n, m, x: col_major(&tp.red), p: tp.red.p, avg_len: mc.avg_len.clone(), norm_factors: None };
        let f0 = design::fit_design(&d0, threads)?;
        let tested = tp.tested_cols();
        let keep: Vec<usize> = (0..tp.full.p).filter(|k| !tested.contains(k)).collect();
        let x = col_major(&tp.full);
        let units = he_fdr::window(&flips, he_fdr::side(), |e| {
            let t = test_of(ts, tp, &design::flip(&f0, &d0, &keep, &x, tp.full.p, e), m);
            let (pt, qt) = post::treat(&t.lfc, &t.se, &t.df2, &t.pvalue, &t.padj, cfg.treat);
            post::units(&pt, &qt, &t.lfc)
        });
        return Ok(Some((units, he_fdr::Curve { n_perm: flips.len(), n_available, balanced: true, even: true, ..Default::default() })));
    }
    let (perms, n_available, balanced) = perm::model_perms(spec, ts, cfg.perm, cfg.seed);
    if perms.is_empty() {
        return Ok(None);
    }
    let (tested, _) = perm::test_strata(spec, ts);
    let table = he_nbglm::CountGrid::new(&mc.counts, n, m, threads);
    let units = he_fdr::window(&perms, he_fdr::side(), |pm| -> Result<Vec<he_fdr::Unit>> {
        let tq = perm::permuted_plan(spec, ts, tp, &tested, pm)?;
        let d = DesignData { counts: mc.counts.clone(), n, m, x: col_major(&tq.full), p: tq.full.p, avg_len: mc.avg_len.clone(), norm_factors: None };
        let t = test_of(ts, &tq, &design::fit_design_on(&d, Some(&table), threads, None)?, m);
        let (pt, qt) = post::treat(&t.lfc, &t.se, &t.df2, &t.pvalue, &t.padj, cfg.treat);
        Ok(post::units(&pt, &qt, &t.lfc))
    })
    .into_iter()
    .collect::<Result<Vec<_>>>()?;
    Ok(Some((units, he_fdr::Curve { n_perm: perms.len(), n_available, balanced, even: balanced, splits: perms, ..Default::default() })))
}

/// The genes as the hidden factors read them: log2 counts per million (the well expressed ones: 10 reads a sample on average)
fn hidden_scale(spec: &ModelSpec, mc: &ModelCounts) -> Vec<f64> {
    if !spec.hidden() {
        return Vec::new();
    }
    let (n, m) = (mc.keep.len(), spec.n());
    let lib: Vec<f64> = (0..m).map(|j| mc.counts[j * n..(j + 1) * n].iter().sum::<f64>().max(1.0) / 1e6).collect();
    (0..n).filter(|i| (0..m).map(|j| mc.counts[i + n * j]).sum::<f64>() >= 10.0 * m as f64).flat_map(|i| (0..m).map(|j| ((mc.counts[i + n * j] + 0.5) / lib[j]).log2()).collect::<Vec<_>>()).collect()
}

/// Every test of the model block -> `model/<test>.csv` of `dest`. A fit is dropped once no later test uses its formula.
pub fn run(spec: &ModelSpec, mc: &ModelCounts, dest: &impl Dest, cfg: &Cfg, threads: usize, say: &dyn Fn(&str)) -> Result<()> {
    let (spec, note) = he_stats::model::hidden::add(spec, &hidden_scale(spec, mc), "gene expression")?;
    let spec = &spec;
    if let Some(n) = note {
        say(&n);
    }
    let m = spec.n();
    let n = mc.keep.len();
    let plans: Vec<Option<mfit::TestPlan>> = spec
        .tests
        .iter()
        .map(|ts| match mfit::plan(spec, ts) {
            Ok(t) => Some(t),
            Err(e) => {
                say(&format!("model {}: skipped ({:#})", ts.name, e));
                None
            }
        })
        .collect();
    let keys: Vec<Option<String>> = spec.tests.iter().zip(&plans).map(|(ts, tp)| tp.as_ref().map(|tp| format!("{}|{}", ts.formula.text(), tp.full.cols.join(",")))).collect();
    let mut fits: HashMap<String, DesignFit> = HashMap::new();
    for (ti, ts) in spec.tests.iter().enumerate() {
        let (Some(tp), Some(key)) = (&plans[ti], &keys[ti]) else { continue };
        if !fits.contains_key(key) {
            let d = DesignData { counts: mc.counts.clone(), n, m, x: col_major(&tp.full), p: tp.full.p, avg_len: mc.avg_len.clone(), norm_factors: None };
            match design::fit_design(&d, threads) {
                Ok(f) => {
                    say(&format!("model fit {}: {} coefficients, {} samples; trend {}; prior variance {:.4}", ts.formula.text(), tp.full.p, m, f.trend, f.prior_var));
                    for note in &f.notes {
                        say(&format!("NOTE {}", note));
                    }
                    fits.insert(key.clone(), f);
                }
                Err(e) => {
                    say(&format!("model {}: skipped ({:#})", ts.name, e));
                    continue;
                }
            }
        }
        let f = &fits[key];
        let p = tp.full.p;
        let t = test_of(ts, tp, f, m);
        let (pt, qt) = post::treat(&t.lfc, &t.se, &t.df2, &t.pvalue, &t.padj, cfg.treat);
        let null = if cfg.perm > 0 && perm::null_kind(spec, ts) == perm::NullKind::Empirical { post::Null::Empirical } else { model_nulls(spec, ts, tp, mc, cfg, threads)?.into() };
        let (po, note) = post::post(&ts.name, &t.lfc, &t.se, pt, qt, cfg.treat, null, &spec.samples, dest, "model/fdr_curve")?;
        let eff = effect_of(spec, tp);
        let kind = match &eff {
            Eff::Linear(k, _) | Eff::Range(k, _) => *k,
            Eff::Inter(..) => "interaction",
            Eff::Meta => "random",
        };
        let ln2 = std::f64::consts::LN_2;
        let mut head: Vec<&str> = vec!["gene_id", "gene_symbol", "baseMean", "log2FoldChange", "lfcSE", "stat", "df", "pvalue", "padj", "effect"];
        head.extend(post::NAMES);
        let rel = format!("model/{}.csv", ts.name);
        let mut w = he_rec::table::Writer::to_names(dest.table(&rel)?, &head)?;
        let mut lfcs = Vec::with_capacity(n);
        for (i, &gi) in mc.keep.iter().enumerate() {
            let (lfc, se) = if !f.nz[i] {
                (f64::NAN, f64::NAN)
            } else {
                match &eff {
                    Eff::Linear(_, c) => lin(f, i, c),
                    Eff::Range(_, cs) => {
                        let v: Vec<f64> = cs.iter().map(|c| lin(f, i, c).0).collect();
                        (v.iter().cloned().fold(f64::MIN, f64::max) - v.iter().cloned().fold(f64::MAX, f64::min), f64::NAN)
                    }
                    Eff::Meta => (t.lfc[i], t.se[i]),
                    Eff::Inter(cs, na, nb) => {
                        let at = |a: usize, b: usize| (0..p).map(|k| cs[a * nb + b][k] * f.beta[i + n * k]).sum::<f64>() / ln2;
                        let mut best = f64::NAN;
                        for a in 1..*na {
                            for b in 1..*nb {
                                let dd = (at(a, b) - at(a, 0)) - (at(0, b) - at(0, 0));
                                if best.is_nan() || dd.abs() > best.abs() {
                                    best = dd;
                                }
                            }
                        }
                        (best, f64::NAN)
                    }
                }
            };
            lfcs.push(lfc);
            w.row_by(|row| {
                row.cell(&mc.genes.id[gi]).cell(&mc.genes.sym[gi]).cell(&f.base_mean[i]);
                for v in [lfc, se, t.stat[i]] {
                    row.cell(&na(v));
                }
                row.cell(&t.df);
                for v in [t.pvalue[i], t.padj[i]] {
                    row.cell(&na(v));
                }
                row.cell(kind);
                post::put(row, &po, i);
            })?;
        }
        w.into_inner()?;
        let ids: Vec<&str> = mc.keep.iter().map(|&gi| &mc.genes.id[gi]).collect();
        dest.tested(crate::write::Test::Model(ts.name.clone()), &ids, &lfcs, &t.padj);
        let sig = t.padj.iter().filter(|&&q| q < 0.05).count();
        say(&format!(
            "model {}: padj < 0.05: {} genes ({}, {} df); Cook's outliers {}; independent filtering keeps baseMean >= {:.3}",
            ts.name, sig, kind, t.df, t.cooks_outlier, t.filter_cutoff
        ));
        say(&format!("model {}: {}", ts.name, note));
        // the fit of this formula is not needed by a later test: release it
        if !keys[ti + 1..].iter().any(|k| k.as_ref() == Some(key)) {
            fits.remove(key);
        }
    }
    Ok(())
}
