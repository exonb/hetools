//! What deg reads from a Wald test beyond its point-null p: TREAT (McCarthy & Smyth 2009: the null |log2 fold| <= log2 `treat`),
//! the adaptive-shrinkage posterior of the log2 fold change (he_stats `ash`: the effects of all genes share one prior), and the local
//! fdr of the TREAT p from label permutations (he_fdr: every permutation is the same fit and test with the labels moved; the p of all
//! genes are pooled per p bin, lfdr = mean permuted / real; clfdr: the same given how the gene itself does under the permutations). The permutations make the call robust to what the NB model gets wrong
//! (dispersions, dependent genes, outlying samples); the point-null p and its BH stay in the table as they were.
use he_fdr::{Curve, Rule, Unit};
use he_stats::model::ash;
use crate::write::Dest;
use he_rec::{Row, B01};

/// Where a test's null comes from: label permutations (their units and how they were drawn), the empirical null of its own TREAT p (a
/// test no relabelling keeps the null of: an interaction, `he_stats::model::perm::exchangeable`; `he_fdr::empirical`), or none (calls
/// at TREAT padj).
pub enum Null {
    Perm(Vec<Vec<Unit>>, Curve),
    Empirical,
    None,
}

impl From<Option<(Vec<Vec<Unit>>, Curve)>> for Null {
    fn from(o: Option<(Vec<Vec<Unit>>, Curve)>) -> Null {
        o.map_or(Null::None, |(u, c)| Null::Perm(u, c))
    }
}

/// clfdr of the permutations at which a gene is called
pub const CALL_LFDR: f64 = 0.1;
/// TREAT BH at which a gene is called when there are no permutations
pub const CALL_PADJ: f64 = 0.05;

/// The TREAT p of the genes the point test has a p for (Wald on `df2` denominator degrees of freedom per gene,
/// empty = the normal; `fold` <= 1 leaves the point-null p), and their BH over the
/// genes the point test adjusted (its independent filter and Cook's flag).
pub fn treat(lfc: &[f64], se: &[f64], df2: &[f64], p: &[f64], padj: &[f64], fold: f64) -> (Vec<f64>, Vec<f64>) {
    let tau = if fold > 1.0 { fold.log2() } else { 0.0 };
    let pt: Vec<f64> = (0..p.len())
        .map(|i| {
            if !p[i].is_finite() || tau <= 0.0 || !se[i].is_finite() {
                return p[i];
            }
            let o = he_stats::model::fit::TestOut { est: lfc[i], se: se[i], df2: df2.get(i).copied().unwrap_or(f64::INFINITY), ..Default::default() };
            o.treat_p(tau).unwrap_or(f64::NAN)
        })
        .collect();
    let kept: Vec<f64> = pt.iter().zip(padj).map(|(p, q)| if q.is_finite() { *p } else { f64::NAN }).collect();
    let q = he_stats::stats::bh(&kept);
    (pt, q)
}

/// The units of a test for the curve: score = the TREAT p, its BH as the test's own q
pub fn units(pt: &[f64], qt: &[f64], lfc: &[f64]) -> Vec<Unit> {
    (0..pt.len()).map(|i| Unit::new(pt[i], qt[i], if lfc[i].is_finite() { lfc[i] } else { 0.0 }, 0.0, 0.0)).collect()
}

/// The columns deg adds to a test.
#[derive(Default)]
pub struct Post {
    pub p_treat: Vec<f64>,
    pub padj_treat: Vec<f64>,
    /// posterior mean of the log2 fold change, local false sign rate, P(|log2 fold| > log2 treat); NaN without a standard error
    pub lfc_post: Vec<f64>,
    pub lfsr: Vec<f64>,
    pub p_big: Vec<f64>,
    /// local fdr of the TREAT p from the permutations; NaN without them
    pub lfdr: Vec<f64>,
    /// the lfdr given the gene's own stability under the permutations (`he_fdr::cond`): what ranks and calls the genes
    pub clfdr: Vec<f64>,
    /// the clfdr before its limit at 1, and its level where no gene changes (`he_fdr::Lfdr::open`)
    pub clfdr_raw: Vec<f64>,
    pub clfdr_top: Vec<f64>,
    pub call: Vec<bool>,
}

/// The columns of `Post` in a table (after the test's own): TREAT p and BH, posterior mean log2 fold change, local false sign rate,
/// P(|log2 fold| > log2 treat), lfdr of the permutations, the same given the gene's stability (clfdr), that before its limit at 1 and its level where no gene changes, call (clfdr below the cut; 1 / 0)
pub const NAMES: [&str; 10] = ["pvalue_treat", "padj_treat", "lfc_post", "lfsr", "post_fold", "lfdr", "clfdr", "clfdr_raw", "clfdr_top", "call"];

/// row `i` of `Post`'s columns, as the cells of `row` ([`NAMES`])
pub fn put(row: &mut Row, p: &Post, i: usize) {
    for v in [p.p_treat[i], p.padj_treat[i], p.lfc_post[i], p.lfsr[i], p.p_big[i], p.lfdr[i], p.clfdr[i], p.clfdr_raw[i], p.clfdr_top[i]] {
        row.cell(&crate::write::na(v));
    }
    row.cell(&B01(p.call[i]));
}

/// The real test's TREAT p and BH (`treat`), the null tests' units (one per permutation) and how they were drawn -> the columns, and
/// the curve's tables into `dest` under `dir/<name>` (`<name>` = the test). `fold`: the TREAT fold (the size of P(|lfc| > t) too).
#[allow(clippy::too_many_arguments)]
pub fn post(name: &str, lfc: &[f64], se: &[f64], pt: Vec<f64>, qt: Vec<f64>, fold: f64, null: Null, samples: &[String], dest: &impl Dest, dir: &str) -> anyhow::Result<(Post, String)> {
    let n = lfc.len();
    let t = if fold > 1.0 { fold.log2() } else { f64::NAN };
    let has_se = se.iter().any(|s| s.is_finite());
    let (lfc_post, lfsr, p_big, ash_note) = if has_se {
        let (g, ps) = ash::ash(lfc, se, t, &ash::AshOpts::default());
        let ok = |i: usize| lfc[i].is_finite() && se[i].is_finite();
        let pick = |f: &dyn Fn(&ash::AshPost) -> f64| (0..n).map(|i| if ok(i) { f(&ps[i]) } else { f64::NAN }).collect::<Vec<f64>>();
        let note = format!("ash: null weight {:.3}, lfsr < 0.05: {}", g.pi0(), (0..n).filter(|&i| ok(i) && ps[i].lfsr < 0.05).count());
        (pick(&|p| p.mean), pick(&|p| p.lfsr), pick(&|p| p.p_big), note)
    } else {
        (vec![f64::NAN; n], vec![f64::NAN; n], vec![f64::NAN; n], "ash: no standard error (no single effect)".to_string())
    };
    let mut real = units(&pt, &qt, lfc);
    let (mut clfdr_raw, mut clfdr_top) = (vec![f64::NAN; n], vec![f64::NAN; n]);
    let (lfdr, clfdr, perm_note) = match null {
        Null::Perm(mut null, splits) if !null.is_empty() => {
            he_fdr::stratify(&mut real, &mut null, Rule::All, splits.even, &splits.kappa, Default::default(), |_| true);
            let c = he_fdr::curve_of(&real, &null, &splits, Rule::Own);
            dest.curve(dir, name, &c, samples)?;
            let l = c.lfdr.as_deref();
            let v: Vec<f64> = pt.iter().map(|&p| l.map_or(f64::NAN, |l| l.at(p))).collect();
            let cv: Vec<f64> = real.iter().zip(&pt).map(|(u, p)| l.filter(|_| p.is_finite()).map_or(f64::NAN, |l| l.of_unit(u))).collect();
            if let Some(l) = l {
                for (i, u) in real.iter().enumerate().filter(|&(i, _)| pt[i].is_finite()) {
                    [clfdr_raw[i], clfdr_top[i]] = l.open(u.rank_value(), u.pos);
                }
            }
            let note = format!(
                "{} permutations ({} available{}), clfdr < {}: {}",
                null.len(),
                splits.n_available,
                if splits.balanced { "" } else { ", not exactly balanced: low sensitivity" },
                CALL_LFDR,
                cv.iter().filter(|&&x| x < CALL_LFDR).count()
            );
            (v, cv, note)
        }
        Null::Empirical => match he_fdr::empirical::lfdr(&real) {
            Ok((l, nl)) => {
                let v: Vec<f64> = pt.iter().map(|&p| l.at(p)).collect();
                let note = format!("empirical null (no relabelling keeps the null) sigma0 {:.3} pi0 {:.3} ({} genes, {} in the bulk), lfdr < {}: {}", nl.sigma0, nl.pi0, nl.n, nl.bulk, CALL_LFDR, v.iter().filter(|&&x| x < CALL_LFDR).count());
                (v.clone(), v, note)
            }
            Err(e) => (vec![f64::NAN; n], vec![f64::NAN; n], format!("empirical null not fitted ({e}): calls at TREAT padj")),
        },
        _ => (vec![f64::NAN; n], vec![f64::NAN; n], "no permutations: calls at TREAT padj".to_string()),
    };
    let perm = lfdr.iter().any(|x| x.is_finite());
    let call: Vec<bool> = (0..n).map(|i| if perm { clfdr[i] < CALL_LFDR } else { qt[i] < CALL_PADJ }).collect();
    let note = format!(
        "TREAT |log2 fold| > {:.3}: padj < {}: {}; {}; {}; called {}",
        if t.is_finite() { t } else { 0.0 },
        CALL_PADJ,
        qt.iter().filter(|&&q| q < CALL_PADJ).count(),
        ash_note,
        perm_note,
        call.iter().filter(|&&c| c).count()
    );
    Ok((Post { p_treat: pt, padj_treat: qt, lfc_post, lfsr, p_big, lfdr, clfdr, clfdr_raw, clfdr_top, call }, note))
}
