//! Cross-study model of a composition change: one row (a disease model) x cell type, several studies (labs), each with its
//! own control group. Per sample y = log2 share relative to the study's own control mean (any scale works: the study
//! intercept absorbs it); per study the case - control difference and its residual variance.
//!
//! Two shrinkages, both Bayesian:
//! - variances: the residual variances of every study with replicates (per cell type and data kind) give a scaled-F prior
//!   (d0, s0², limma `fitFDist`); a study's variance is the posterior (d0 s0² + d s²) / (d0 + d), so a 1 v 1 study (d = 0)
//!   takes the prior variance and can enter the model (sensitivity analysis, `min_n = 1`);
//! - effects: study effects b_s ~ N(beta, tau²), beta ~ N(0, beta_sd²), tau ~ half-normal(tau_scale). tau is integrated on a
//!   grid (exact marginal of the normal-normal model), so the posterior of beta is a normal mixture: mean, central 95 %
//!   interval, P(beta > 0), and every study's shrunk effect. Deterministic, no sampling.
//!
//! Zero shares (below what decon resolves) are left-censored: the E-step replaces them by E[y | y <= bound] under the
//! study's group mean and shrunk dispersion (Tobit), iterated with the robust weights.
//!
//! Leave-one-study-out refits show whether a single lab carries the direction.
use anyhow::{bail, Context, Result};
use he_math::distribution::{ContinuousCDF, Normal};
use he_stats::model::glm::fit_f_dist;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

/// One sample of the input table (row, cls, study, sample, case, y, kind).
#[derive(Clone, Debug)]
pub struct Obs {
    pub row: String,
    pub cls: String,
    pub study: String,
    pub sample: String,
    pub case: bool,
    pub y: f64,
    pub kind: String,
    /// control mean share of this cell type in the study (%; the covariate of the dispersion trend), NaN if not given
    pub ctrl_share: f64,
    /// left-censored: the share was 0 (below what decon resolves), so the true y is <= y
    pub cens: bool,
}

#[derive(Clone, Debug)]
pub struct ModelOpts {
    /// half-normal scale of tau (log2 units); <= 0 = empirical Bayes over every row x cell type with >= 2 studies
    pub tau_scale: f64,
    /// sd of the normal prior of beta
    pub beta_sd: f64,
    /// minimum samples per group for a study to enter (2 = replicated only; 1 = with the 1 v 1 studies)
    pub min_n: usize,
    /// data kinds that enter (e.g. decon; decon + cells)
    pub kinds: Vec<String>,
    /// dispersion prior: true = one prior per data kind over every cell type, its scale trended on log control share
    /// (low-abundance types are noisier); false = one flat prior per cell type and kind
    pub trend: bool,
    /// df of the Student-t residuals (robust to single extreme samples); 0 = normal residuals
    pub nu: f64,
}

impl Default for ModelOpts {
    fn default() -> Self {
        ModelOpts { tau_scale: 0.0, beta_sd: 2.0, min_n: 2, kinds: vec!["decon".into()], trend: true, nu: 4.0 }
    }
}

/// A study's summary after variance shrinkage.
#[derive(Clone, Debug)]
pub struct Study {
    pub row: String,
    pub cls: String,
    pub study: String,
    pub kind: String,
    /// log10 control mean share (%), the dispersion-trend covariate
    pub abund: f64,
    pub n_case: usize,
    pub n_ctrl: usize,
    pub effect: f64,
    /// raw residual variance (NaN without replicates) and its df
    pub s2: f64,
    pub df: f64,
    /// posterior (shrunk) residual variance and the SE of the effect from it
    pub s2_post: f64,
    pub se: f64,
    /// shrunk study effect (posterior mean of b_s); filled by `fit`
    pub shrunk: f64,
    /// samples: (name, case, y used, robust weight 0..1)
    pub samples: Vec<(String, bool, f64, f64)>,
    /// per sample: (observed y, censored); for a censored sample the y used is E[y | y <= observed] (Tobit E-step)
    pub obs: Vec<(f64, bool)>,
}

/// Posterior of one row x cell type.
#[derive(Clone, Debug)]
pub struct RowFit {
    pub row: String,
    pub cls: String,
    pub k: usize,
    pub mean: f64,
    pub lo: f64,
    pub hi: f64,
    pub p_pos: f64,
    pub tau_med: f64,
    /// leave-one-study-out: range of the posterior mean and of P(beta > 0); NaN with k < 2
    pub loo_min: f64,
    pub loo_max: f64,
    pub loo_p_min: f64,
    pub loo_p_max: f64,
}

pub fn read_obs(path: &Path) -> Result<Vec<Obs>> {
    let txt = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let mut lines = txt.lines();
    let head: Vec<&str> = lines.next().unwrap_or("").split(',').map(|s| s.trim()).collect();
    let col = |n: &str| head.iter().position(|h| *h == n).ok_or_else(|| anyhow::anyhow!("{}: no column {n}", path.display()));
    let (ir, ic, is, ism, ica, iy, ik) = (col("row")?, col("cls")?, col("study")?, col("sample")?, col("case")?, col("y")?, col("kind")?);
    let ish = head.iter().position(|h| *h == "ctrl_share");
    let icn = head.iter().position(|h| *h == "censored");
    let mut out = vec![];
    for (n, l) in lines.enumerate() {
        if l.trim().is_empty() {
            continue;
        }
        let f: Vec<&str> = l.split(',').collect();
        if f.len() < head.len() {
            bail!("{} line {}: {} fields, header has {}", path.display(), n + 2, f.len(), head.len());
        }
        let y: f64 = f[iy].trim().parse().with_context(|| format!("{} line {}: y", path.display(), n + 2))?;
        if !y.is_finite() {
            continue;
        }
        out.push(Obs {
            row: f[ir].to_string(),
            cls: f[ic].to_string(),
            study: f[is].to_string(),
            sample: f[ism].to_string(),
            case: matches!(f[ica].trim(), "1" | "true" | "True" | "TRUE"),
            y,
            kind: f[ik].to_string(),
            ctrl_share: ish.and_then(|i| f[i].trim().parse().ok()).unwrap_or(f64::NAN),
            cens: icn.map(|i| matches!(f[i].trim(), "1" | "true" | "True" | "TRUE")).unwrap_or(false),
        });
    }
    Ok(out)
}

/// Per-study summaries of every (row, cls, study) of the selected kinds. Dispersion prior per (cls, kind) or trended over all
/// cell types of a kind (from the replicated studies of every row); then, with `nu` > 0, a robust refit of every study:
/// Student-t residuals whose scale is the study's shrunk dispersion, so one extreme sample in a group of 3 is down-weighted
/// against the scale borrowed from all studies (its own group sd cannot tell it apart). Prior refitted on the robust
/// variances, then the final robust pass.
pub fn studies(obs: &[Obs], o: &ModelOpts) -> (Vec<Study>, BTreeMap<(String, String), (f64, f64)>) {
    let mut g: BTreeMap<(String, String, String), Vec<&Obs>> = BTreeMap::new();
    for x in obs.iter().filter(|x| o.kinds.contains(&x.kind)) {
        g.entry((x.row.clone(), x.cls.clone(), x.study.clone())).or_default().push(x);
    }
    let mut st = vec![];
    for ((row, cls, study), v) in g {
        let n1 = v.iter().filter(|x| x.case).count();
        if n1 == 0 || n1 == v.len() {
            continue;
        }
        let samples: Vec<(String, bool, f64, f64)> = v.iter().map(|x| (x.sample.clone(), x.case, x.y, 1.0)).collect();
        let obs2: Vec<(f64, bool)> = v.iter().map(|x| (x.y, x.cens)).collect();
        let mut s = Study {
            row,
            cls,
            study,
            kind: v[0].kind.clone(),
            abund: v[0].ctrl_share.max(1e-3).log10(),
            n_case: n1,
            n_ctrl: v.len() - n1,
            effect: f64::NAN,
            s2: f64::NAN,
            df: v.len() as f64 - 2.0,
            s2_post: f64::NAN,
            se: f64::NAN,
            shrunk: f64::NAN,
            samples,
            obs: obs2,
        };
        weighted(&mut s);
        st.push(s);
    }
    let key = |s: &Study| if o.trend { (String::from("*"), s.kind.clone()) } else { (s.cls.clone(), s.kind.clone()) };
    let mut lines = prior_lines(&st, o, &key);
    let iterate = o.nu > 0.0 || st.iter().any(|s| s.obs.iter().any(|x| x.1));
    let passes = if iterate { 2 } else { 0 };
    for pass in 0..=passes {
        for s in st.iter_mut() {
            let (d0, c0, c1) = lines[&key(s)];
            let s0 = (c0 + c1 * if s.abund.is_finite() { s.abund } else { 0.0 }).exp();
            if pass > 0 {
                let nrm = Normal::new(0.0, 1.0).unwrap();
                for _ in 0..100 {
                    let sig2 = post_var(s, d0, s0);
                    let sig = sig2.sqrt();
                    let (m1, m0) = group_means(s);
                    for (x, &(yo, c)) in s.samples.iter_mut().zip(&s.obs) {
                        let m = if x.1 { m1 } else { m0 };
                        if c {
                            // Tobit E-step: E[y | y <= yo] under N(m, sig²); weight 1
                            let a = (yo - m) / sig;
                            let pa = nrm.cdf(a).max(1e-300);
                            let phi = (-0.5 * a * a).exp() / (2.0 * std::f64::consts::PI).sqrt();
                            x.2 = (m - sig * phi / pa).min(yo);
                            x.3 = 1.0;
                        } else if o.nu > 0.0 {
                            let r = yo - m;
                            x.3 = (o.nu + 1.0) / (o.nu + r * r / sig2) / ((o.nu + 1.0) / o.nu);
                        }
                    }
                    weighted(s);
                }
            }
            s.s2_post = post_var(s, d0, s0);
            let (w1, w0) = (s.samples.iter().filter(|x| x.1).map(|x| x.3).sum::<f64>(), s.samples.iter().filter(|x| !x.1).map(|x| x.3).sum::<f64>());
            s.se = (s.s2_post * (1.0 / w1 + 1.0 / w0)).sqrt();
        }
        if pass == 1 {
            lines = prior_lines(&st, o, &key);
        }
    }
    let am_of = |k: &(String, String)| {
        let a: Vec<f64> = st.iter().filter(|s| key(s) == *k && s.abund.is_finite()).map(|s| s.abund).collect();
        if a.is_empty() { 0.0 } else { a.iter().sum::<f64>() / a.len() as f64 }
    };
    let prior = lines.iter().map(|(k, &(d0, c0, c1))| (k.clone(), (d0, (c0 + c1 * am_of(k)).exp()))).collect();
    (st, prior)
}

fn group_means(s: &Study) -> (f64, f64) {
    let m = |c: bool| {
        let (sw, sy) = s.samples.iter().filter(|x| x.1 == c).fold((0.0, 0.0), |a, x| (a.0 + x.3, a.1 + x.3 * x.2));
        sy / sw
    };
    (m(true), m(false))
}

/// effect and residual variance of a study from its current sample weights
fn weighted(s: &mut Study) {
    let (m1, m0) = group_means(s);
    s.effect = m1 - m0;
    let ss: f64 = s.samples.iter().map(|x| x.3 * (x.2 - if x.1 { m1 } else { m0 }).powi(2)).sum();
    let wn: f64 = s.samples.iter().map(|x| x.3).sum();
    let df = wn - 2.0;
    s.s2 = if s.df > 0.0 && df > 0.0 { ss / df } else { f64::NAN };
}

fn post_var(s: &Study, d0: f64, s0: f64) -> f64 {
    if !s0.is_finite() {
        s.s2
    } else if s.df <= 0.0 || !s.s2.is_finite() || d0.is_infinite() {
        s0
    } else {
        (d0 * s0 + s.df * s.s2) / (d0 + s.df)
    }
}

/// (d0, intercept, slope) of ln s0² per prior key
fn prior_lines(st: &[Study], o: &ModelOpts, key: &dyn Fn(&Study) -> (String, String)) -> BTreeMap<(String, String), (f64, f64, f64)> {
    let mut keys: Vec<(String, String)> = st.iter().map(key).collect();
    keys.sort();
    keys.dedup();
    let mut lines = BTreeMap::new();
    for k in keys {
        let ix: Vec<usize> = (0..st.len()).filter(|&i| key(&st[i]) == k && st[i].df > 0.0 && st[i].s2.is_finite()).collect();
        let (x, d): (Vec<f64>, Vec<f64>) = ix.iter().map(|&i| (st[i].s2, st[i].df)).unzip();
        let a: Vec<f64> = ix.iter().map(|&i| st[i].abund).collect();
        let line = if ix.len() < 2 {
            (f64::NAN, f64::NAN, 0.0)
        } else if o.trend && ix.len() >= 6 && a.iter().all(|v| v.is_finite()) {
            trend_prior(&x, &d, &a)
        } else {
            let (d0, s0) = fit_f_dist(&x, &d);
            (d0, s0.ln(), 0.0)
        };
        lines.insert(k, line);
    }
    lines
}

/// Scaled-F prior with a log-linear trend of the scale on `a`: z = ln s² - digamma(d/2) + ln(d/2) is regressed on a
/// (unbiased for ln s0²); d0 from the residual variance beyond the sampling variance trigamma(d/2) (limma `fitFDist`).
fn trend_prior(x: &[f64], d: &[f64], a: &[f64]) -> (f64, f64, f64) {
    use he_stats::model::glm::{trigamma, trigamma_inv};
    use he_math::function::gamma::digamma;
    let z: Vec<f64> = x.iter().zip(d).map(|(v, d)| v.max(1e-12).ln() - digamma(d / 2.0) + (d / 2.0).ln()).collect();
    let n = z.len() as f64;
    let (am, zm) = (a.iter().sum::<f64>() / n, z.iter().sum::<f64>() / n);
    let sxx: f64 = a.iter().map(|v| (v - am).powi(2)).sum();
    let slope = if sxx > 0.0 { a.iter().zip(&z).map(|(v, w)| (v - am) * (w - zm)).sum::<f64>() / sxx } else { 0.0 };
    let icpt = zm - slope * am;
    let res: Vec<f64> = a.iter().zip(&z).map(|(v, w)| w - icpt - slope * v).collect();
    let evar = res.iter().map(|r| r * r).sum::<f64>() / (n - 2.0) - d.iter().map(|d| trigamma(d / 2.0)).sum::<f64>() / n;
    let d0 = if evar > 0.0 { 2.0 * trigamma_inv(evar) } else { f64::INFINITY };
    let corr = if d0.is_finite() { digamma(d0 / 2.0) - (d0 / 2.0).ln() } else { 0.0 };
    (d0, icpt + corr, slope)
}

/// Posterior of beta (and the shrunk study effects) for one set of studies.
fn posterior(e: &[f64], se: &[f64], o: &ModelOpts, scale: f64) -> (f64, f64, f64, f64, f64, Vec<f64>, f64) {
    const NG: usize = 600;
    let tmax = 6.0 * scale;
    let b2 = o.beta_sd * o.beta_sd;
    let mut lw = Vec::with_capacity(NG);
    let mut comp = Vec::with_capacity(NG); // (tau, m, P)
    for g in 0..NG {
        let tau = tmax * (g as f64 + 0.5) / NG as f64;
        let w: Vec<f64> = se.iter().map(|s| 1.0 / (s * s + tau * tau)).collect();
        let p = w.iter().sum::<f64>() + 1.0 / b2;
        let m = w.iter().zip(e).map(|(w, y)| w * y).sum::<f64>() / p;
        let ll = w.iter().map(|w| 0.5 * w.ln()).sum::<f64>() - 0.5 * w.iter().zip(e).map(|(w, y)| w * y * y).sum::<f64>() + 0.5 * p * m * m - 0.5 * p.ln();
        let lp = -0.5 * (tau / scale).powi(2) - scale.ln();
        lw.push(ll + lp);
        comp.push((tau, m, p));
    }
    let mx = lw.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    let mut w: Vec<f64> = lw.iter().map(|l| (l - mx).exp()).collect();
    let z: f64 = w.iter().sum();
    let logml = mx + (z * tmax / NG as f64).ln();
    w.iter_mut().for_each(|x| *x /= z);
    let nrm = Normal::new(0.0, 1.0).unwrap();
    let cdf = |x: f64| comp.iter().zip(&w).map(|(&(_, m, p), w)| w * nrm.cdf((x - m) * p.sqrt())).sum::<f64>();
    let mean = comp.iter().zip(&w).map(|(&(_, m, _), w)| w * m).sum::<f64>();
    let q = |pr: f64| {
        let (mut a, mut b) = (mean - 20.0, mean + 20.0);
        for _ in 0..200 {
            let c = 0.5 * (a + b);
            if cdf(c) < pr { a = c } else { b = c }
        }
        0.5 * (a + b)
    };
    let p_pos = 1.0 - cdf(0.0);
    let mut acc = 0.0;
    let mut tau_med = comp[NG - 1].0;
    for (c, w) in comp.iter().zip(&w) {
        acc += w;
        if acc >= 0.5 {
            tau_med = c.0;
            break;
        }
    }
    let shrunk = e
        .iter()
        .zip(se)
        .map(|(y, s)| {
            comp.iter()
                .zip(&w)
                .map(|(&(tau, m, _), w)| {
                    let (a, b) = (1.0 / (s * s), 1.0 / (tau * tau));
                    w * (a * y + b * m) / (a + b)
                })
                .sum::<f64>()
        })
        .collect();
    (mean, q(0.025), q(0.975), p_pos, tau_med, shrunk, logml)
}

/// Empirical-Bayes scale of the half-normal tau prior: maximises the summed log marginal likelihood of every row x cell
/// type with >= 2 studies (log grid 0.02 - 2).
pub fn tau_scale_eb(sets: &[(Vec<f64>, Vec<f64>)], o: &ModelOpts) -> f64 {
    let mut best = (f64::NEG_INFINITY, 0.5);
    for i in 0..60 {
        let sc = 0.02 * 100f64.powf(i as f64 / 59.0);
        let l: f64 = sets.iter().map(|(e, se)| posterior(e, se, o, sc).6).sum();
        if l > best.0 {
            best = (l, sc);
        }
    }
    best.1
}

/// Fit every row x cell type with at least one eligible study; fills `shrunk` of the studies.
pub fn fit(st: &mut [Study], o: &ModelOpts) -> (Vec<RowFit>, f64) {
    let mut keys: Vec<(String, String)> = st.iter().map(|s| (s.row.clone(), s.cls.clone())).collect();
    keys.dedup();
    keys.sort();
    keys.dedup();
    let elig = |s: &Study| s.n_case.min(s.n_ctrl) >= o.min_n && s.se.is_finite() && s.se > 0.0;
    let scale = if o.tau_scale > 0.0 {
        o.tau_scale
    } else {
        let sets: Vec<(Vec<f64>, Vec<f64>)> = keys
            .iter()
            .map(|(r, c)| {
                let v: Vec<&Study> = st.iter().filter(|s| &s.row == r && &s.cls == c && elig(s)).collect();
                (v.iter().map(|s| s.effect).collect(), v.iter().map(|s| s.se).collect())
            })
            .filter(|(e, _): &(Vec<f64>, Vec<f64>)| e.len() >= 2)
            .collect();
        if sets.is_empty() { 0.5 } else { tau_scale_eb(&sets, o) }
    };
    let mut out = vec![];
    for (row, cls) in keys {
        let idx: Vec<usize> = (0..st.len())
            .filter(|&i| st[i].row == row && st[i].cls == cls && elig(&st[i]))
            .collect();
        if idx.is_empty() {
            continue;
        }
        let e: Vec<f64> = idx.iter().map(|&i| st[i].effect).collect();
        let se: Vec<f64> = idx.iter().map(|&i| st[i].se).collect();
        let (mean, lo, hi, p_pos, tau_med, shrunk, _) = posterior(&e, &se, o, scale);
        for (j, &i) in idx.iter().enumerate() {
            st[i].shrunk = shrunk[j];
        }
        let (mut lmin, mut lmax, mut pmin, mut pmax) = (f64::NAN, f64::NAN, f64::NAN, f64::NAN);
        if idx.len() >= 2 {
            let (mut a, mut b, mut c, mut d) = (f64::INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::NEG_INFINITY);
            for drop in 0..idx.len() {
                let e2: Vec<f64> = (0..idx.len()).filter(|&j| j != drop).map(|j| e[j]).collect();
                let s2: Vec<f64> = (0..idx.len()).filter(|&j| j != drop).map(|j| se[j]).collect();
                let r = posterior(&e2, &s2, o, scale);
                a = a.min(r.0);
                b = b.max(r.0);
                c = c.min(r.3);
                d = d.max(r.3);
            }
            (lmin, lmax, pmin, pmax) = (a, b, c, d);
        }
        out.push(RowFit { row, cls, k: idx.len(), mean, lo, hi, p_pos, tau_med, loo_min: lmin, loo_max: lmax, loo_p_min: pmin, loo_p_max: pmax });
    }
    (out, scale)
}

fn f(x: f64) -> String {
    if x.is_finite() { format!("{x:.4}") } else { String::new() }
}

/// rows.csv, studies.csv, prior.csv in `dir`.
pub fn write(dir: &Path, rows: &[RowFit], st: &[Study], prior: &BTreeMap<(String, String), (f64, f64)>, o: &ModelOpts, scale: f64) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let mut s = String::from("row,cls,studies,beta_mean,beta_lo,beta_hi,p_pos,tau_median,loo_mean_min,loo_mean_max,loo_p_pos_min,loo_p_pos_max\n");
    for r in rows {
        let _ = writeln!(s, "{},{},{},{},{},{},{},{},{},{},{},{}", r.row, r.cls, r.k, f(r.mean), f(r.lo), f(r.hi), f(r.p_pos), f(r.tau_med), f(r.loo_min), f(r.loo_max), f(r.loo_p_min), f(r.loo_p_max));
    }
    std::fs::write(dir.join("rows.csv"), s)?;
    let mut s = String::from("row,cls,study,kind,log10_ctrl_share,n_case,n_ctrl,used,effect,var_raw,df,var_post,se,shrunk\n");
    let mut w = String::from("row,cls,study,sample,case,y,weight\n");
    for x in st {
        let used = x.n_case.min(x.n_ctrl) >= o.min_n && x.shrunk.is_finite();
        let _ = writeln!(s, "{},{},{},{},{},{},{},{},{},{},{},{},{},{}", x.row, x.cls, x.study, x.kind, f(x.abund), x.n_case, x.n_ctrl, used as u8, f(x.effect), f(x.s2), x.df, f(x.s2_post), f(x.se), f(x.shrunk));
        for ((n, c, y, wt), (yo, cn)) in x.samples.iter().zip(&x.obs) {
            let _ = writeln!(w, "{},{},{},{},{},{},{},{},{}", x.row, x.cls, x.study, n, *c as u8, f(*yo), *cn as u8, f(*y), f(*wt));
        }
    }
    std::fs::write(dir.join("samples.csv"), w)?;
    std::fs::write(dir.join("studies.csv"), s)?;
    let mut s = format!(
        "# tau ~ half-normal({scale:.4}{}), beta ~ N(0, {}^2), min_n {}, kinds {}, dispersion prior {}, residuals {}\ncls,kind,d0,s0sq_at_mean_abundance\n",
        if o.tau_scale > 0.0 { "" } else { ", empirical Bayes" },
        o.beta_sd,
        o.min_n,
        o.kinds.join("+"),
        if o.trend { "trended on log control share (all cell types)" } else { "flat per cell type" },
        if o.nu > 0.0 { format!("Student-t, nu {}; zero shares left-censored (Tobit)", o.nu) } else { "normal; zero shares left-censored (Tobit)".into() }
    );
    for ((c, k), (d0, s0)) in prior {
        let _ = writeln!(s, "{c},{k},{},{}", if d0.is_infinite() { "inf".into() } else { f(*d0) }, f(*s0));
    }
    std::fs::write(dir.join("prior.csv"), s)?;
    Ok(())
}
