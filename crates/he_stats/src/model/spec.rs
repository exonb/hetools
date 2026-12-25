//! Model specification: `model:` / `trend:` blocks of proj.yml -> variables, formulas, tests and
//! design matrices (devdoc/SPEC_MODEL.md §1).
use anyhow::{anyhow, bail, Context, Result};
use he_yml::{Mapping, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

/// One model variable, values per model sample.
#[derive(Clone, Debug)]
pub enum Var {
    /// levels[0] = reference; idx = level index per sample
    Factor { levels: Vec<String>, idx: Vec<usize> },
    Num { v: Vec<f64> },
    /// orthogonal polynomial column k of numeric variable `base` (R `poly(x, deg)`: three-term
    /// recurrence with `alpha`, `norm2`) [M-1a]
    Poly { base: String, k: usize, alpha: Vec<f64>, norm2: Vec<f64> },
}

impl Var {
    pub fn is_factor(&self) -> bool {
        matches!(self, Var::Factor { .. })
    }
}

/// One term: the variables it multiplies (main effect = one variable).
#[derive(Clone, Debug, PartialEq)]
pub struct Term(pub Vec<String>);

impl Term {
    pub fn label(&self) -> String {
        self.0.join(":")
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Formula {
    pub terms: Vec<Term>,
}

impl Formula {
    pub fn text(&self) -> String {
        if self.terms.is_empty() {
            "~ 1".into()
        } else {
            format!("~ {}", self.terms.iter().map(|t| t.label()).collect::<Vec<_>>().join(" + "))
        }
    }
    pub fn without(&self, drop: &[String]) -> Formula {
        Formula { terms: self.terms.iter().filter(|t| !drop.contains(&t.label())).cloned().collect() }
    }
    pub fn vars(&self) -> Vec<String> {
        let mut v: Vec<String> = Vec::new();
        for t in &self.terms {
            for x in &t.0 {
                if !v.contains(x) {
                    v.push(x.clone());
                }
            }
        }
        v
    }
}

#[derive(Clone, Debug)]
pub enum TestKind {
    /// LRT / QL-F: drop these terms [M-1d]
    Drop(Vec<String>),
    /// Wald test of a single-column term
    Coef(String),
    /// two levels of one factor (factor, a, b): a − b
    Contrast(String, String, String),
}

#[derive(Clone, Debug)]
pub struct TestSpec {
    pub name: String,
    pub formula: Formula,
    pub kind: TestKind,
    /// `random: <factor>`, for any test: the effect within every level of the factor (independent studies), tested as their
    /// random-effects mean (`model::meta`)
    pub random: Option<String>,
    /// `hidden:` of the test, else the model's: hidden factors in its formula (`model::hidden`), 0 = off
    pub hidden: usize,
}

/// What the `trend:` translation needs for the pipe-trend compatible tables [M-1f].
#[derive(Clone, Debug)]
pub struct TrendCompat {
    pub name: String,
    pub scale: String,
    pub per: String,
    /// covariate factor of the interaction test (first categorical covariate, two levels)
    pub inter_cov: Option<String>,
    pub raw_value: Vec<f64>,
}

#[derive(Clone, Debug)]
pub struct ModelSpec {
    pub proj: String,
    pub samples: Vec<String>,
    /// proj.yml group of every model sample
    pub sample_group: Vec<String>,
    /// group names in display order
    pub groups: Vec<String>,
    pub vars: BTreeMap<String, Var>,
    pub formula: Formula,
    pub tests: Vec<TestSpec>,
    /// numeric variable that orders the levels (shape, Spearman); `level` factor of it
    pub order_var: Option<String>,
    pub level_var: Option<String>,
    pub compat: Option<TrendCompat>,
    /// FDR level of the model tests in the fused tables (`model: alpha:`); `None` = the fusion default (0.05)
    pub alpha: Option<f64>,
}

/// Design matrix (row-major n x p) with column names and the columns of every term.
#[derive(Clone, Debug)]
pub struct Dm {
    pub n: usize,
    pub p: usize,
    pub x: Vec<f64>,
    pub cols: Vec<String>,
    /// term label -> column indices
    pub term_cols: Vec<(String, Vec<usize>)>,
}

impl Dm {
    pub fn row(&self, i: usize) -> &[f64] {
        &self.x[i * self.p..(i + 1) * self.p]
    }
    pub fn cols_of(&self, term: &str) -> Option<&Vec<usize>> {
        self.term_cols.iter().find(|t| t.0 == term).map(|t| &t.1)
    }
    /// Copy without the given columns.
    pub fn drop_cols(&self, cols: &[usize]) -> Dm {
        let keep: Vec<usize> = (0..self.p).filter(|c| !cols.contains(c)).collect();
        let mut x = Vec::with_capacity(self.n * keep.len());
        for i in 0..self.n {
            for &c in &keep {
                x.push(self.x[i * self.p + c]);
            }
        }
        let remap = |c: usize| keep.iter().position(|&k| k == c);
        let term_cols = self.term_cols.iter().map(|(t, cs)| (t.clone(), cs.iter().filter_map(|&c| remap(c)).collect())).collect();
        Dm { n: self.n, p: keep.len(), x, cols: keep.iter().map(|&c| self.cols[c].clone()).collect(), term_cols }
    }
    /// Column `b` merged into column `a` (two levels treated as one) and removed. [M-3g]
    pub fn merge_cols(&self, a: Option<usize>, b: usize) -> Dm {
        let mut d = self.clone();
        if let Some(a) = a {
            for i in 0..d.n {
                d.x[i * d.p + a] += d.x[i * d.p + b];
            }
        }
        d.drop_cols(&[b])
    }
}

/// Override of one variable on every row (effect sizes, marginal means).
#[derive(Clone, Copy, Debug)]
pub enum Set<'a> {
    Num(&'a str, f64),
    Level(&'a str, usize),
    /// two factors at once (a cell of an interaction)
    Cell(&'a str, usize, &'a str, usize),
}

impl ModelSpec {
    pub fn n(&self) -> usize {
        self.samples.len()
    }

    /// does any test take hidden factors
    pub fn hidden(&self) -> bool {
        self.tests.iter().any(|t| t.hidden > 0)
    }

    /// The model on the samples `keep` (positions in `samples`): factors keep the levels still present (in their order; the first
    /// present level becomes the reference), numeric variables their values; a polynomial keeps the basis of the full samples. Tests
    /// whose formula no longer has full rank are left out. No stability refits of its own.
    pub fn subset(&self, keep: &[usize]) -> Result<ModelSpec> {
        let mut vars = BTreeMap::new();
        for (k, v) in &self.vars {
            let nv = match v {
                Var::Factor { levels, idx } => {
                    let present: Vec<usize> = (0..levels.len()).filter(|l| keep.iter().any(|&i| idx[i] == *l)).collect();
                    Var::Factor { levels: present.iter().map(|&l| levels[l].clone()).collect(), idx: keep.iter().map(|&i| present.iter().position(|&l| l == idx[i]).unwrap()).collect() }
                }
                Var::Num { v } => Var::Num { v: keep.iter().map(|&i| v[i]).collect() },
                p => p.clone(),
            };
            vars.insert(k.clone(), nv);
        }
        let mut s = ModelSpec {
            proj: self.proj.clone(),
            samples: keep.iter().map(|&i| self.samples[i].clone()).collect(),
            sample_group: keep.iter().map(|&i| self.sample_group[i].clone()).collect(),
            groups: Vec::new(),
            vars,
            formula: self.formula.clone(),
            tests: Vec::new(),
            order_var: self.order_var.clone(),
            level_var: self.level_var.clone(),
            compat: None,
            alpha: self.alpha,
        };
        s.tests = self.tests.iter().filter(|t| s.check_rank(&t.formula).is_ok()).cloned().collect();
        s.groups = group_order(&s);
        Ok(s)
    }

    fn value(&self, name: &str, i: usize, set: Option<Set>) -> Result<VarVal> {
        if let Some(s) = set {
            match s {
                Set::Num(n, v) if n == name => return Ok(VarVal::Num(v)),
                Set::Level(n, l) if n == name => return Ok(VarVal::Level(l)),
                Set::Cell(a, la, _, _) if a == name => return Ok(VarVal::Level(la)),
                Set::Cell(_, _, b, lb) if b == name => return Ok(VarVal::Level(lb)),
                _ => {}
            }
        }
        match self.vars.get(name).ok_or_else(|| anyhow!("unknown model variable '{}'", name))? {
            Var::Factor { idx, .. } => Ok(VarVal::Level(idx[i])),
            Var::Num { v } => Ok(VarVal::Num(v[i])),
            Var::Poly { base, k, alpha, norm2 } => {
                let x = match self.value(base, i, set)? {
                    VarVal::Num(x) => x,
                    _ => bail!("poly() of a factor"),
                };
                Ok(VarVal::Num(poly_eval(x, *k, alpha, norm2)))
            }
        }
    }

    /// Design matrix of `f` with treatment coding [M-1b]; `set` overrides one variable on all rows.
    pub fn matrix(&self, f: &Formula, set: Option<Set>) -> Result<Dm> {
        let n = self.n();
        let mut cols: Vec<String> = vec!["(Intercept)".into()];
        let mut data: Vec<Vec<f64>> = vec![vec![1.0; n]];
        let mut term_cols = Vec::new();
        for t in &f.terms {
            // per variable: (name suffix, values)
            let mut parts: Vec<(String, Vec<f64>)> = vec![(String::new(), vec![1.0; n])];
            for vn in &t.0 {
                let var = self.vars.get(vn).ok_or_else(|| anyhow!("formula uses unknown variable '{}'", vn))?;
                let mut sub: Vec<(String, Vec<f64>)> = Vec::new();
                match var {
                    Var::Factor { levels, .. } => {
                        for (l, ln) in levels.iter().enumerate().skip(1) {
                            let mut v = vec![0.0; n];
                            for (i, x) in v.iter_mut().enumerate() {
                                if let VarVal::Level(k) = self.value(vn, i, set)? {
                                    *x = (k == l) as u8 as f64;
                                }
                            }
                            sub.push((format!("{}{}", vn, ln), v));
                        }
                    }
                    _ => {
                        let mut v = vec![0.0; n];
                        for (i, x) in v.iter_mut().enumerate() {
                            if let VarVal::Num(a) = self.value(vn, i, set)? {
                                *x = a;
                            }
                        }
                        sub.push((vn.clone(), v));
                    }
                }
                let mut next = Vec::new();
                for (pn, pv) in &parts {
                    for (sn, sv) in &sub {
                        let name = if pn.is_empty() { sn.clone() } else { format!("{}:{}", pn, sn) };
                        next.push((name, pv.iter().zip(sv).map(|(a, b)| a * b).collect()));
                    }
                }
                parts = next;
            }
            let mut idx = Vec::new();
            for (pn, pv) in parts {
                idx.push(cols.len());
                cols.push(pn);
                data.push(pv);
            }
            term_cols.push((t.label(), idx));
        }
        let p = cols.len();
        let mut x = vec![0.0; n * p];
        for (c, col) in data.iter().enumerate() {
            for i in 0..n {
                x[i * p + c] = col[i];
            }
        }
        Ok(Dm { n, p, x, cols, term_cols })
    }

    /// Full-rank check of a formula on the model samples. [M-1e]
    pub fn check_rank(&self, f: &Formula) -> Result<()> {
        let d = self.matrix(f, None)?;
        let r = super::linalg::rank(&d.x, d.n, d.p);
        if r < d.p {
            bail!("model formula '{}' is not of full rank ({} of {} columns; columns: {}): some variables are confounded", f.text(), r, d.p, d.cols.join(", "));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
enum VarVal {
    Num(f64),
    Level(usize),
}

// ---------------------------------------------------------------------------------------------
// parsing

/// `~ a + b + a:b`, `a*b`, `poly(x,2)`, `1` [M-1a]. Returns the terms; poly() variables are
/// created in `vars` on the fly.
pub fn parse_formula(s: &str, vars: &mut BTreeMap<String, Var>) -> Result<Formula> {
    let body = s.trim().strip_prefix('~').ok_or_else(|| anyhow!("formula '{}' must start with ~", s))?;
    let mut terms: Vec<Term> = Vec::new();
    let push = |t: Term, terms: &mut Vec<Term>| {
        if !terms.contains(&t) {
            terms.push(t);
        }
    };
    for piece in split_plus(body) {
        let piece = piece.trim();
        if piece.is_empty() || piece == "1" {
            continue;
        }
        if piece == "0" || piece.starts_with('-') {
            bail!("formula '{}': removing the intercept is not supported", s);
        }
        let factors: Vec<&str> = piece.split('*').map(|x| x.trim()).collect();
        let atoms: Vec<Vec<Term>> = factors.iter().map(|f| atom_terms(f, vars)).collect::<Result<_>>()?;
        if factors.len() == 1 {
            for t in atoms.into_iter().next().unwrap() {
                push(t, &mut terms);
            }
            continue;
        }
        // a*b*c: every non-empty subset, lower order first
        let k = atoms.len();
        let mut subsets: Vec<Vec<usize>> = (1..(1u32 << k)).map(|m| (0..k).filter(|i| m >> i & 1 == 1).collect()).collect();
        subsets.sort_by_key(|v| v.len());
        for sset in subsets {
            let mut acc: Vec<Term> = vec![Term(vec![])];
            for &i in &sset {
                let mut next = Vec::new();
                for a in &acc {
                    for t in &atoms[i] {
                        let mut v = a.0.clone();
                        v.extend(t.0.iter().cloned());
                        next.push(Term(v));
                    }
                }
                acc = next;
            }
            for t in acc {
                push(t, &mut terms);
            }
        }
    }
    Ok(Formula { terms })
}

fn split_plus(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0;
    let mut cur = String::new();
    for ch in s.chars() {
        match ch {
            '(' => depth += 1,
            ')' => depth -= 1,
            '+' if depth == 0 => {
                out.push(std::mem::take(&mut cur));
                continue;
            }
            _ => {}
        }
        cur.push(ch);
    }
    out.push(cur);
    out
}

/// One atom: a variable, an `a:b` interaction or `poly(x,2)` (two terms).
fn atom_terms(a: &str, vars: &mut BTreeMap<String, Var>) -> Result<Vec<Term>> {
    if let Some(inner) = a.strip_prefix("poly(").and_then(|x| x.strip_suffix(')')) {
        let (base, deg) = inner.split_once(',').ok_or_else(|| anyhow!("poly() needs (x, 2)"))?;
        let base = base.trim().to_string();
        let deg: usize = deg.trim().parse().map_err(|_| anyhow!("poly({}, k): k must be an integer", base))?;
        let v = match vars.get(&base) {
            Some(Var::Num { v }) => v.clone(),
            _ => bail!("poly({}): '{}' must be a numeric variable", base, base),
        };
        let (alpha, norm2) = poly_basis(&v, deg)?;
        let mut out = Vec::new();
        for k in 1..=deg {
            let name = format!("poly({},{}){}", base, deg, k);
            vars.insert(name.clone(), Var::Poly { base: base.clone(), k, alpha: alpha.clone(), norm2: norm2.clone() });
            out.push(Term(vec![name]));
        }
        return Ok(out);
    }
    let names: Vec<String> = a.split(':').map(|x| x.trim().to_string()).collect();
    for nm in &names {
        if !vars.contains_key(nm) {
            bail!("formula uses unknown variable '{}' (declare it under model.factors / model.numeric)", nm);
        }
    }
    Ok(vec![Term(names)])
}

/// R `poly` recurrence on the data: Z_0 = 1, Z_1 = x − α_0,
/// Z_{k+1} = (x − α_k) Z_k − (n_k / n_{k−1}) Z_{k−1}; column k = Z_k / √n_k (n_k = Σ Z_k²).
/// Returns (alpha[0..deg], norm2[0..=deg]).
fn poly_basis(x: &[f64], deg: usize) -> Result<(Vec<f64>, Vec<f64>)> {
    let mut u: Vec<f64> = x.to_vec();
    u.sort_by(|a, b| a.partial_cmp(b).unwrap());
    u.dedup();
    if deg == 0 || deg >= u.len() {
        bail!("poly(x, {}): needs 1 <= degree < number of distinct values ({})", deg, u.len());
    }
    let n = x.len();
    let mut alpha = Vec::new();
    let mut norm2 = vec![n as f64];
    let mut z_prev = vec![0.0; n];
    let mut z = vec![1.0; n];
    for k in 0..deg {
        let a = x.iter().zip(&z).map(|(xi, zi)| xi * zi * zi).sum::<f64>() / norm2[k];
        alpha.push(a);
        let ratio = if k == 0 { 0.0 } else { norm2[k] / norm2[k - 1] };
        let next: Vec<f64> = (0..n).map(|i| (x[i] - a) * z[i] - ratio * z_prev[i]).collect();
        let nn: f64 = next.iter().map(|v| v * v).sum();
        if nn < 1e-12 * n as f64 {
            bail!("poly(x, {}): degenerate basis", deg);
        }
        norm2.push(nn);
        z_prev = std::mem::replace(&mut z, next);
    }
    Ok((alpha, norm2))
}

/// `poly_basis` for callers outside the parser (None when degenerate).
pub fn poly_basis_pub(x: &[f64], deg: usize) -> Option<(Vec<f64>, Vec<f64>)> {
    poly_basis(x, deg).ok()
}

/// Column k (≥ 1) of the basis at value x.
pub fn poly_eval(x: f64, k: usize, alpha: &[f64], norm2: &[f64]) -> f64 {
    let mut zp = 0.0;
    let mut z = 1.0;
    for j in 0..k {
        let ratio = if j == 0 { 0.0 } else { norm2[j] / norm2[j - 1] };
        let next = (x - alpha[j]) * z - ratio * zp;
        zp = z;
        z = next;
    }
    z / norm2[k].sqrt()
}

// ---------------------------------------------------------------------------------------------
// proj.yml -> ModelSpec

/// Per proj group: name, samples, extra attributes (level, sex, ...).
pub struct GroupAttr {
    pub name: String,
    pub samples: Vec<String>,
    pub attrs: BTreeMap<String, String>,
}

fn yaml_str(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn get<'a>(m: &'a Mapping, k: &str) -> Option<&'a Value> {
    m.get(Value::String(k.into()))
}

fn str_list(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::Sequence(s)) => s.iter().filter_map(yaml_str).collect(),
        Some(Value::String(s)) => s.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect(),
        _ => vec![],
    }
}

/// Optional per-sample table (csv or tsv): column -> values by sample.
struct SampleTable {
    rows: BTreeMap<String, BTreeMap<String, String>>,
}

impl SampleTable {
    fn read(path: &Path, id_col: Option<&str>) -> Result<SampleTable> {
        let t = fs::read_to_string(path).with_context(|| format!("read sample table {}", path.display()))?;
        let sep = if path.extension().map(|e| e == "tsv" || e == "txt").unwrap_or(false) { '\t' } else { ',' };
        let mut lines = t.lines().filter(|l| !l.trim().is_empty());
        let head: Vec<String> = lines.next().ok_or_else(|| anyhow!("empty sample table"))?.split(sep).map(|x| x.trim().trim_matches('"').to_string()).collect();
        let idc = match id_col {
            Some(c) => head.iter().position(|h| h == c).ok_or_else(|| anyhow!("sample table lacks id column '{}'", c))?,
            None => 0,
        };
        let mut rows = BTreeMap::new();
        for l in lines {
            let f: Vec<String> = l.split(sep).map(|x| x.trim().trim_matches('"').to_string()).collect();
            let mut r = BTreeMap::new();
            for (h, v) in head.iter().zip(f.iter()) {
                r.insert(h.clone(), v.clone());
            }
            rows.insert(f.get(idc).cloned().unwrap_or_default(), r);
        }
        Ok(SampleTable { rows })
    }
}

/// Look up attribute `key` of a sample: sample table column, else group attribute, `group` = group name.
fn attr_of(key: &str, sample: &str, g: &GroupAttr, tab: Option<&SampleTable>) -> Option<String> {
    if let Some(t) = tab {
        if let Some(v) = t.rows.get(sample).and_then(|r| r.get(key)) {
            return Some(v.clone());
        }
    }
    if key == "group" {
        return Some(g.name.clone());
    }
    g.attrs.get(key).cloned()
}

fn scale_values(raw: &[f64], scale: &str) -> Result<Vec<f64>> {
    Ok(match scale {
        "identity" | "" => raw.to_vec(),
        "log2" => {
            if raw.iter().any(|&v| v <= 0.0) {
                bail!("scale log2 needs positive values");
            }
            raw.iter().map(|v| v.log2()).collect()
        }
        "linear" => {
            let (lo, hi) = raw.iter().fold((f64::MAX, f64::MIN), |a, &v| (a.0.min(v), a.1.max(v)));
            raw.iter().map(|v| (v - lo) / (hi - lo)).collect()
        }
        "rank" => {
            let mut u: Vec<f64> = raw.to_vec();
            u.sort_by(|a, b| a.partial_cmp(b).unwrap());
            u.dedup();
            raw.iter().map(|v| u.iter().position(|x| x == v).unwrap() as f64).collect()
        }
        s => bail!("unknown scale '{}' (identity|log2|linear|rank)", s),
    })
}

fn zscore(v: &mut [f64], name: &str) -> Result<()> {
    let n = v.len() as f64;
    let m = v.iter().sum::<f64>() / n;
    let sd = (v.iter().map(|x| (x - m).powi(2)).sum::<f64>() / (n - 1.0)).sqrt();
    if !(sd > 0.0) {
        bail!("numeric variable '{}' is constant over the model samples", name);
    }
    for x in v.iter_mut() {
        *x = (*x - m) / sd;
    }
    Ok(())
}

/// Model samples: (sample, group index) of the groups listed (or all groups).
fn model_samples(groups: &[GroupAttr], only: &[String]) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    for (gi, g) in groups.iter().enumerate() {
        if only.is_empty() || only.contains(&g.name) {
            for s in &g.samples {
                if !out.iter().any(|(x, _): &(String, usize)| x == s) {
                    out.push((s.clone(), gi));
                }
            }
        }
    }
    out
}

/// `hidden:` of a model block or of one of its tests: off, auto or a number; None when absent
fn hidden_of(m: &Mapping) -> Result<Option<usize>> {
    match get(m, "hidden").and_then(yaml_str).as_deref() {
        None => Ok(None),
        Some("false" | "off" | "no" | "none") => Ok(Some(0)),
        Some("auto" | "true" | "on" | "yes") => Ok(Some(super::hidden::AUTO)),
        Some(x) => x.parse().map(Some).map_err(|_| anyhow!("model: hidden is off, auto (on) or a number of factors, got '{}'", x)),
    }
}

/// `model:` block. [M-1]
/// Keys of the `model:` block; any other key is an error (a misspelt or retired key must not be ignored silently).
pub const MODEL_KEYS: &[&str] = &["sample_table", "sample_id_col", "groups", "factors", "numeric", "formula", "tests", "order", "alpha", "hidden"];

pub fn from_model_block(proj: &str, m: &Mapping, groups: &[GroupAttr], ctrl: &[String], base_dir: &Path) -> Result<ModelSpec> {
    for k in m.keys() {
        let k = yaml_str(k).unwrap_or_default();
        if !MODEL_KEYS.contains(&k.as_str()) {
            bail!("model: unknown key '{}' (keys: {})", k, MODEL_KEYS.join(", "));
        }
    }
    let tab = match get(m, "sample_table").and_then(yaml_str) {
        Some(p) => Some(SampleTable::read(&base_dir.join(p), get(m, "sample_id_col").and_then(yaml_str).as_deref())?),
        None => None,
    };
    let ss = model_samples(groups, &str_list(get(m, "groups")));
    if ss.is_empty() {
        bail!("model: no samples");
    }
    let mut vars: BTreeMap<String, Var> = BTreeMap::new();
    let lookup = |key: &str| -> Result<Vec<String>> {
        ss.iter()
            .map(|(s, gi)| attr_of(key, s, &groups[*gi], tab.as_ref()).ok_or_else(|| anyhow!("model: sample {} has no value for '{}' (sample table or groups[].{})", s, key, key)))
            .collect()
    };
    if let Some(Value::Mapping(fs)) = get(m, "factors") {
        for (k, v) in fs {
            let name = yaml_str(k).ok_or_else(|| anyhow!("model.factors: bad key"))?;
            let o = v.as_mapping().cloned().unwrap_or_default();
            let from = get(&o, "from").and_then(yaml_str).unwrap_or_else(|| name.clone());
            let vals = lookup(&from)?;
            let mut levels: Vec<String> = str_list(get(&o, "levels"));
            if levels.is_empty() {
                for x in &vals {
                    if !levels.contains(x) {
                        levels.push(x.clone());
                    }
                }
            }
            let rf = get(&o, "ref").and_then(yaml_str).or_else(|| levels.iter().find(|l| ctrl.contains(l)).cloned());
            if let Some(r) = rf {
                let p = levels.iter().position(|l| *l == r).ok_or_else(|| anyhow!("model.factors.{}: ref '{}' is not a level", name, r))?;
                let l = levels.remove(p);
                levels.insert(0, l);
            }
            let idx = vals
                .iter()
                .map(|x| levels.iter().position(|l| l == x).ok_or_else(|| anyhow!("model.factors.{}: value '{}' not among levels", name, x)))
                .collect::<Result<Vec<_>>>()?;
            if levels.len() < 2 {
                bail!("model.factors.{}: needs at least two levels in the model samples", name);
            }
            vars.insert(name, Var::Factor { levels, idx });
        }
    }
    if let Some(Value::Mapping(ns)) = get(m, "numeric") {
        for (k, v) in ns {
            let name = yaml_str(k).ok_or_else(|| anyhow!("model.numeric: bad key"))?;
            let o = v.as_mapping().cloned().unwrap_or_default();
            let from = get(&o, "from").and_then(yaml_str).unwrap_or_else(|| name.clone());
            let vals = lookup(&from)?;
            let map = get(&o, "values").and_then(|x| x.as_mapping()).cloned();
            let raw = vals
                .iter()
                .map(|x| {
                    let s = match &map {
                        Some(mm) => get(mm, x).and_then(yaml_str).ok_or_else(|| anyhow!("model.numeric.{}: no value for '{}'", name, x))?,
                        None => x.clone(),
                    };
                    s.parse::<f64>().map_err(|_| anyhow!("model.numeric.{}: '{}' is not a number", name, s))
                })
                .collect::<Result<Vec<f64>>>()?;
            let mut v = scale_values(&raw, &get(&o, "scale").and_then(yaml_str).unwrap_or_else(|| "identity".into()))?;
            if get(&o, "zscore").and_then(|x| x.as_bool()).unwrap_or(false) {
                zscore(&mut v, &name)?;
            }
            vars.insert(name, Var::Num { v });
        }
    }
    let order_var = get(m, "order").and_then(yaml_str);
    let alpha: Option<f64> = match get(m, "alpha").and_then(yaml_str) {
        Some(a) => {
            let v: f64 = a.parse().map_err(|_| anyhow!("model: alpha '{}' is not a number", a))?;
            if !(v > 0.0 && v <= 1.0) {
                bail!("model: alpha must be in (0, 1], got {}", v);
            }
            Some(v)
        }
        None => None,
    };
    let ftxt = get(m, "formula").and_then(yaml_str).ok_or_else(|| anyhow!("model: formula is required"))?;
    let formula = parse_formula(&ftxt, &mut vars)?;
    let hidden_all = hidden_of(m)?.unwrap_or(0);
    let mut tests = Vec::new();
    match get(m, "tests") {
        Some(Value::Sequence(ts)) => {
            for t in ts {
                let o = t.as_mapping().ok_or_else(|| anyhow!("model.tests: entries are maps"))?;
                let name = get(o, "name").and_then(yaml_str).ok_or_else(|| anyhow!("model.tests: name is required"))?;
                // shorthands [M-1i]: formula = ~ covariates + <term>
                let covs = str_list(get(o, "covariates"));
                let random = get(o, "random").and_then(yaml_str);
                let hidden = hidden_of(o)?.unwrap_or(hidden_all);
                let short_formula = |term: &str, vars: &mut BTreeMap<String, Var>| -> Result<Formula> {
                    match get(o, "formula").and_then(yaml_str) {
                        Some(x) => parse_formula(&x, vars),
                        None => {
                            let mut parts = covs.clone();
                            parts.push(term.to_string());
                            parse_formula(&format!("~ {}", parts.join(" + ")), vars)
                        }
                    }
                };
                if let Some(f) = get(o, "steps").and_then(yaml_str) {
                    let levels = ordered_levels(&vars, &f, order_var.as_deref())?;
                    let form = short_formula(&f, &mut vars)?;
                    for w in levels.windows(2) {
                        tests.push(TestSpec { name: format!("{}_{}_v_{}", name, w[1], w[0]), formula: form.clone(), kind: TestKind::Contrast(f.clone(), w[1].clone(), w[0].clone()), random: random.clone(), hidden });
                    }
                    continue;
                }
                if let Some(x) = get(o, "poly").and_then(yaml_str) {
                    let deg: usize = get(o, "degree").and_then(yaml_str).and_then(|d| d.parse().ok()).unwrap_or(2);
                    let form = short_formula(&format!("poly({},{})", x, deg), &mut vars)?;
                    for k in 1..=deg {
                        tests.push(TestSpec { name: format!("{}_{}", name, k), formula: form.clone(), kind: TestKind::Drop(vec![format!("poly({},{}){}", x, deg, k)]), random: random.clone(), hidden });
                    }
                    continue;
                }
                let f = match get(o, "formula").and_then(yaml_str) {
                    Some(x) => parse_formula(&x, &mut vars)?,
                    None => formula.clone(),
                };
                // `test: <terms>`: the terms to test (the fit with them against the fit without); `drop:` is the older name
                let kind = if let Some(d) = get(o, "test").or_else(|| get(o, "drop")) {
                    TestKind::Drop(str_list(Some(d)))
                } else if let Some(c) = get(o, "coef").and_then(yaml_str) {
                    TestKind::Coef(c)
                } else if let Some(c) = get(o, "contrast") {
                    let v = str_list(Some(c));
                    if v.len() != 3 {
                        bail!("model.tests.{}: contrast is [factor, level_a, level_b]", name);
                    }
                    TestKind::Contrast(v[0].clone(), v[1].clone(), v[2].clone())
                } else {
                    bail!("model.tests.{}: give test, coef or contrast", name);
                };
                tests.push(TestSpec { name, formula: f, kind, random, hidden });
            }
        }
        _ => {
            // default: one test per highest-order term
            for t in &formula.terms {
                let top = !formula.terms.iter().any(|u| u != t && t.0.iter().all(|x| u.0.contains(x)));
                if top {
                    tests.push(TestSpec { name: t.label().replace(':', "_x_"), formula: formula.clone(), kind: TestKind::Drop(vec![t.label()]), random: None, hidden: hidden_all });
                }
            }
        }
    }
    let mut spec = ModelSpec {
        proj: proj.to_string(),
        samples: ss.iter().map(|x| x.0.clone()).collect(),
        sample_group: ss.iter().map(|x| groups[x.1].name.clone()).collect(),
        groups: Vec::new(),
        vars,
        formula,
        tests,
        order_var,
        level_var: None,
        compat: None,
        alpha,
    };
    spec.groups = group_order(&spec);
    validate(&spec)?;
    Ok(spec)
}

/// `trend:` block of pipe-trend, translated to the four pipe-trend tests. [M-1f]
pub fn from_trend_block(proj: &str, t: &Mapping, groups: &[GroupAttr], base_dir: &Path) -> Result<ModelSpec> {
    let values = get(t, "values").and_then(|x| x.as_mapping()).ok_or_else(|| anyhow!("trend: values is required"))?;
    let val: BTreeMap<String, f64> = values
        .iter()
        .map(|(k, v)| {
            let k = yaml_str(k).unwrap_or_default();
            let x = yaml_str(v).and_then(|s| s.parse::<f64>().ok()).ok_or_else(|| anyhow!("trend.values.{}: not a number", k))?;
            Ok((k, x))
        })
        .collect::<Result<_>>()?;
    let covs = str_list(get(t, "covariates"));
    let covs_num = str_list(get(t, "covariates_num"));
    let level_key = if covs.is_empty() { "group" } else { "level" };
    let tab = match get(t, "sample_table").and_then(yaml_str) {
        Some(p) => Some(SampleTable::read(&base_dir.join(p), get(t, "sample_id_col").and_then(yaml_str).as_deref())?),
        None => None,
    };
    let mut ss: Vec<(String, usize)> = Vec::new();
    for (gi, g) in groups.iter().enumerate() {
        let lv = attr_of(level_key, "", g, None);
        if lv.as_ref().map(|l| val.contains_key(l)).unwrap_or(false) {
            for s in &g.samples {
                ss.push((s.clone(), gi));
            }
        }
    }
    if ss.is_empty() {
        bail!("trend: no group matches trend.values (covariate mode needs groups[].level)");
    }
    let level: Vec<String> = ss.iter().map(|(_, gi)| attr_of(level_key, "", &groups[*gi], None).unwrap()).collect();
    let raw: Vec<f64> = level.iter().map(|l| val[l]).collect();
    let mut lv: Vec<f64> = raw.clone();
    lv.sort_by(|a, b| a.partial_cmp(b).unwrap());
    lv.dedup();
    let scale = get(t, "scale").and_then(yaml_str).unwrap_or_else(|| if lv.iter().all(|&v| v > 0.0) { "log2".into() } else { "linear".into() });
    let per = match scale.as_str() {
        "log2" => "doubling of the value",
        "linear" => "full range (max - min)",
        _ => "step between neighbouring levels",
    }
    .to_string();
    let mut vars: BTreeMap<String, Var> = BTreeMap::new();
    vars.insert("x".into(), Var::Num { v: scale_values(&raw, &scale)? });
    // level factor in value order (lowest first)
    let mut lvl_names: Vec<String> = val.keys().filter(|k| level.contains(k)).cloned().collect();
    lvl_names.sort_by(|a, b| val[a].partial_cmp(&val[b]).unwrap());
    vars.insert("group".into(), Var::Factor { idx: level.iter().map(|l| lvl_names.iter().position(|x| x == l).unwrap()).collect(), levels: lvl_names });
    for c in &covs {
        let vals: Vec<String> = ss.iter().map(|(_, gi)| groups[*gi].attrs.get(c).cloned().ok_or_else(|| anyhow!("covariate mode: group {} lacks '{}'", groups[*gi].name, c))).collect::<Result<_>>()?;
        // levels in order of appearance in proj.yml groups (first = reference), as pipe-trend
        let mut levels: Vec<String> = Vec::new();
        for g in groups {
            if let Some(v) = g.attrs.get(c) {
                if vals.contains(v) && !levels.contains(v) {
                    levels.push(v.clone());
                }
            }
        }
        vars.insert(c.clone(), Var::Factor { idx: vals.iter().map(|v| levels.iter().position(|l| l == v).unwrap()).collect(), levels });
    }
    for c in &covs_num {
        let tb = tab.as_ref().ok_or_else(|| anyhow!("trend.covariates_num needs trend.sample_table"))?;
        let mut v = ss
            .iter()
            .map(|(s, _)| tb.rows.get(s).and_then(|r| r.get(c)).and_then(|x| x.parse::<f64>().ok()).ok_or_else(|| anyhow!("covariate {}: missing / non-numeric for sample {}", c, s)))
            .collect::<Result<Vec<f64>>>()?;
        zscore(&mut v, c)?;
        vars.insert(c.clone(), Var::Num { v });
    }
    let all_cov: Vec<String> = covs.iter().chain(covs_num.iter()).cloned().collect();
    let f = |rhs: &str, vars: &mut BTreeMap<String, Var>| -> Result<Formula> {
        let mut parts = all_cov.clone();
        if !rhs.is_empty() {
            parts.push(rhs.into());
        }
        parse_formula(&format!("~ {}", if parts.is_empty() { "1".into() } else { parts.join(" + ") }), vars)
    };
    // `random: <covariate>`: the trend, the levels and the bend as random-effects means over its levels (studies)
    let random = get(t, "random").and_then(yaml_str);
    let hidden = hidden_of(t)?.unwrap_or(0);
    let lin = f("x", &mut vars)?;
    let mut tests = vec![TestSpec { name: "trend".into(), formula: lin.clone(), kind: TestKind::Drop(vec!["x".into()]), random: random.clone(), hidden }];
    tests.push(TestSpec { name: "lrt".into(), formula: f("group", &mut vars)?, kind: TestKind::Drop(vec!["group".into()]), random: random.clone(), hidden });
    if lv.len() >= 3 {
        tests.push(TestSpec { name: "curv".into(), formula: f("poly(x,2)", &mut vars)?, kind: TestKind::Drop(vec!["poly(x,2)2".into()]), random: random.clone(), hidden });
    }
    let inter_cov = covs.first().filter(|c| matches!(vars.get(*c), Some(Var::Factor { levels, .. }) if levels.len() == 2)).cloned();
    if let Some(c) = &inter_cov {
        tests.push(TestSpec { name: "inter".into(), formula: f(&format!("x + {}:x", c), &mut vars)?, kind: TestKind::Drop(vec![format!("{}:x", c)]), random: None, hidden });
    }
    let mut spec = ModelSpec {
        proj: proj.to_string(),
        samples: ss.iter().map(|x| x.0.clone()).collect(),
        sample_group: ss.iter().map(|x| groups[x.1].name.clone()).collect(),
        groups: Vec::new(),
        vars,
        formula: lin,
        tests,
        order_var: Some("x".into()),
        level_var: Some("group".into()),
        compat: Some(TrendCompat { name: get(t, "name").and_then(yaml_str).unwrap_or_else(|| "trend".into()), scale, per, inter_cov, raw_value: raw }),
        alpha: None,
    };
    spec.groups = group_order(&spec);
    validate(&spec)?;
    Ok(spec)
}

/// Levels of factor `f`, sorted by the mean of the ordering variable in each level (if any).
fn ordered_levels(vars: &BTreeMap<String, Var>, f: &str, order: Option<&str>) -> Result<Vec<String>> {
    let (levels, idx) = match vars.get(f) {
        Some(Var::Factor { levels, idx }) => (levels.clone(), idx.clone()),
        _ => bail!("steps: '{}' is not a factor", f),
    };
    let Some(Var::Num { v }) = order.and_then(|o| vars.get(o)) else { return Ok(levels) };
    let mut key: Vec<(f64, String)> = levels
        .iter()
        .enumerate()
        .map(|(l, name)| {
            let xs: Vec<f64> = (0..idx.len()).filter(|&i| idx[i] == l).map(|i| v[i]).collect();
            (xs.iter().sum::<f64>() / xs.len().max(1) as f64, name.clone())
        })
        .collect();
    key.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    Ok(key.into_iter().map(|k| k.1).collect())
}

/// Level order of a factor for shapes (public view of `ordered_levels`).
pub fn level_order(s: &ModelSpec, f: &str) -> Vec<usize> {
    let names = ordered_levels(&s.vars, f, s.order_var.as_deref()).unwrap_or_default();
    match s.vars.get(f) {
        Some(Var::Factor { levels, .. }) => names.iter().filter_map(|n| levels.iter().position(|l| l == n)).collect(),
        _ => vec![],
    }
}

/// Groups ordered by the ordering variable (dose), then by appearance.
fn group_order(s: &ModelSpec) -> Vec<String> {
    let mut g: Vec<(f64, usize, String)> = Vec::new();
    for (i, name) in s.sample_group.iter().enumerate() {
        if g.iter().any(|x| &x.2 == name) {
            continue;
        }
        let key = match s.order_var.as_ref().and_then(|v| s.vars.get(v)) {
            Some(Var::Num { v }) => v[i],
            _ => 0.0,
        };
        g.push((key, g.len(), name.clone()));
    }
    g.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap().then(a.1.cmp(&b.1)));
    g.into_iter().map(|x| x.2).collect()
}

fn validate(s: &ModelSpec) -> Result<()> {
    if let Some(o) = &s.order_var {
        if !matches!(s.vars.get(o), Some(Var::Num { .. })) {
            bail!("model.order: '{}' must be a numeric variable", o);
        }
    }
    for t in &s.tests {
        s.check_rank(&t.formula).with_context(|| format!("model test '{}'", t.name))?;
        let labels: Vec<String> = t.formula.terms.iter().map(|x| x.label()).collect();
        match &t.kind {
            TestKind::Drop(d) => {
                if d.is_empty() {
                    bail!("model test '{}': drop list is empty", t.name);
                }
                for x in d {
                    if !labels.contains(x) {
                        bail!("model test '{}': dropped term '{}' is not in its formula {}", t.name, x, t.formula.text());
                    }
                }
            }
            TestKind::Coef(c) => {
                let d = s.matrix(&t.formula, None)?;
                match d.cols_of(c) {
                    Some(cs) if cs.len() == 1 => {}
                    _ => bail!("model test '{}': coef '{}' must be a single-column term of {}", t.name, c, t.formula.text()),
                }
            }
            TestKind::Contrast(f, a, b) => {
                match s.vars.get(f) {
                    Some(Var::Factor { levels, .. }) => {
                        for l in [a, b] {
                            if !levels.contains(l) {
                                bail!("model test '{}': '{}' is not a level of {}", t.name, l, f);
                            }
                        }
                    }
                    _ => bail!("model test '{}': '{}' is not a factor", t.name, f),
                }
                if !labels.contains(f) {
                    bail!("model test '{}': factor '{}' is not a main effect of {}", t.name, f, t.formula.text());
                }
                if t.formula.terms.iter().any(|x| x.0.len() > 1 && x.0.contains(f)) {
                    bail!("model test '{}': contrast of '{}' with an interaction involving it is ambiguous; use drop", t.name, f);
                }
            }
        }
        if t.random.is_some() {
            super::fit::plan(s, t)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poly_orthonormal_like_r() {
        // R: poly(1:4, 3) columns: [-0.6708204, -0.2236068, 0.2236068, 0.6708204], [0.5, -0.5, -0.5, 0.5], [-0.2236068, 0.6708204, -0.6708204, 0.2236068]
        let x = [1.0, 2.0, 3.0, 4.0];
        let (a, n2) = poly_basis(&x, 3).unwrap();
        let col = |k: usize| x.iter().map(|&v| poly_eval(v, k, &a, &n2)).collect::<Vec<f64>>();
        let r = [[-0.6708204, -0.2236068, 0.2236068, 0.6708204], [0.5, -0.5, -0.5, 0.5], [-0.2236068, 0.6708204, -0.6708204, 0.2236068]];
        for k in 1..=3 {
            for (u, v) in col(k).iter().zip(r[k - 1].iter()) {
                assert!((u - v).abs() < 1e-6, "degree {}: {} vs {}", k, u, v);
            }
        }
    }
}

impl Dm {
    /// The rows reordered: new row j = row `src[j]`.
    pub fn rows_by(&self, src: &[usize]) -> Dm {
        let x = src.iter().flat_map(|&i| self.row(i).iter().copied()).collect();
        Dm { n: src.len(), p: self.p, x, cols: self.cols.clone(), term_cols: self.term_cols.clone() }
    }
}
