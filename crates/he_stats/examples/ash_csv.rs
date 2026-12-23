//! Adaptive shrinkage of a table of effects (`he_stats::model::ash`), for checks outside a pipeline.
//!
//! usage: ash_csv IN.csv OUT.csv [t] [null_penalty] [empirical_null: 0 | 1]
//!   IN.csv: a header, then rows with `est` and either `se` or `p` (two-sided; the standard error is taken from it), and
//!   optionally `group` (one prior per group). No quoted fields.
//!   OUT.csv: the input columns, then se_used, post_mean, post_sd, lfdr, lfsr, svalue, p_pos, p_big (P(|effect| > t)).
//!   The prior of each group (scale, weight) goes to stderr.
use he_stats::model::ash::{fit_prior, null_scale, posterior, se_from_p, svalues, AshOpts, AshPost};
use std::collections::BTreeMap;
use std::fmt::Write as _;

fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 3 {
        anyhow::bail!("usage: ash_csv IN.csv OUT.csv [t] [null_penalty]");
    }
    let t: f64 = a.get(3).map(|x| x.parse()).transpose()?.unwrap_or(f64::NAN);
    let mut o = AshOpts::default();
    if let Some(x) = a.get(4) {
        o.null_penalty = x.parse()?;
    }
    let txt = std::fs::read_to_string(&a[1])?;
    let mut lines = txt.lines();
    let head = lines.next().unwrap_or("").to_string();
    let cols: Vec<&str> = head.split(',').collect();
    let at = |n: &str| cols.iter().position(|c| *c == n);
    let ie = at("est").ok_or_else(|| anyhow::anyhow!("no column est"))?;
    let (is, ip, ig) = (at("se"), at("p"), at("group"));
    if is.is_none() && ip.is_none() {
        anyhow::bail!("need a column se or p");
    }
    let rows: Vec<Vec<String>> = lines.filter(|l| !l.is_empty()).map(|l| l.split(',').map(String::from).collect()).collect();
    let num = |r: &Vec<String>, i: usize| r.get(i).and_then(|v| v.trim().parse::<f64>().ok()).unwrap_or(f64::NAN);
    let est: Vec<f64> = rows.iter().map(|r| num(r, ie)).collect();
    let mut se: Vec<f64> = rows.iter().zip(&est).map(|(r, &b)| match is {
        Some(i) => num(r, i),
        None => se_from_p(b, num(r, ip.unwrap())),
    }).collect();
    if a.get(5).is_some_and(|x| x == "1") {
        let s0 = null_scale(&est, &se);
        eprintln!("empirical null: z scale {s0:.4} (standard errors multiplied by it)");
        se.iter_mut().for_each(|s| *s *= s0);
    }
    let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, r) in rows.iter().enumerate() {
        groups.entry(ig.map(|g| r[g].clone()).unwrap_or_default()).or_default().push(i);
    }
    let mut post = vec![AshPost::default(); rows.len()];
    for (g, ix) in &groups {
        let (b, s): (Vec<f64>, Vec<f64>) = ix.iter().map(|&i| (est[i], se[i])).unzip();
        let pr = fit_prior(&b, &s, &o);
        eprintln!("group '{g}': {} units, pi0 {:.4}, {} EM iterations; prior (sd: weight) {}", ix.len(), pr.pi0(), pr.iter,
            pr.sd.iter().zip(&pr.w).filter(|(_, w)| **w > 1e-4).map(|(s, w)| format!("{s:.4}: {w:.4}")).collect::<Vec<_>>().join(", "));
        let mut ps: Vec<AshPost> = ix.iter().map(|&i| posterior(est[i], se[i], &pr, t)).collect();
        svalues(&mut ps);
        for (&i, p) in ix.iter().zip(ps) {
            post[i] = p;
        }
    }
    let mut out = String::new();
    let _ = writeln!(out, "{head},se_used,post_mean,post_sd,lfdr,lfsr,svalue,p_pos,p_big");
    for ((r, p), s) in rows.iter().zip(&post).zip(&se) {
        let _ = writeln!(out, "{},{:?},{:?},{:?},{:?},{:?},{:?},{:?},{:?}", r.join(","), s, p.mean, p.sd, p.lfdr, p.lfsr, p.svalue, p.p_pos, p.p_big);
    }
    std::fs::write(&a[2], out)?;
    Ok(())
}
