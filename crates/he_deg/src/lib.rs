//! Differential expression of a gene count matrix, shared by several programs. The counts come from the caller
//! (hesjc counts them from the `.sjc` scans, or a count table is read with [`Counts::from_file`]); the caller owns them and decides
//! when they are released: every function here borrows the matrix and returns its results.
//!
//! - [`plan`]: the samples of the design's groups (levels, the control of the first contrast as the reference level).
//! - [`prefilter`]: standard chromosomes, excluded genes, rowSums >= prefilter.
//! - [`pos_fix`]: the samples' 3' bias out of every tested gene (normalisation factors next to the transcript lengths).
//! - [`contrasts`]: the NB GLM Wald test of every contrast (one shared fit of the levels; a group inside another group fitted alone).
//! - [`model::run`]: the tests of a multi-group design model.
//! - [`post`]: TREAT, the posterior of the fold changes and the lfdr of label permutations of every test (contrast or model).
//! - [`write`]: the tables as rows into the sinks of a [`write::Dest`] (flat: counts.csv, <contrast>.csv; the model tests in model/<test>.csv).
use anyhow::{anyhow, Context, Result};
use he_hash::StrCol;
use he_stats::model::spec::ModelSpec;
use std::collections::HashSet;
use std::path::Path;

pub mod model;
pub mod post;
pub mod write;

/// The genes of a count matrix (columns of strings, no allocation per gene).
#[derive(Clone, Debug, Default)]
pub struct Genes {
    pub id: StrCol,
    pub sym: StrCol,
    /// chromosome of every gene; empty when unknown (a count table)
    pub chrom: StrCol,
    /// log10 of the exonic length of every gene (NaN: unknown); empty when unknown
    pub log_len: Vec<f32>,
}

impl Genes {
    pub fn n(&self) -> usize {
        self.id.len()
    }
}

/// n genes x m samples, column-major (`c[i + n * j]`), integer counts.
#[derive(Clone, Debug, Default)]
pub struct Counts {
    pub genes: Genes,
    pub samples: Vec<String>,
    pub c: Vec<u32>,
    /// average transcript length per gene and sample (normalisation offsets), n x m column-major
    pub len: Option<Vec<f32>>,
}

impl Counts {
    pub fn n(&self) -> usize {
        self.genes.n()
    }
    pub fn m(&self) -> usize {
        self.samples.len()
    }
    #[inline]
    pub fn get(&self, i: usize, j: usize) -> f64 {
        self.c[i + self.n() * j] as f64
    }
    /// bytes held by the matrix
    pub fn heap_bytes(&self) -> usize {
        4 * self.c.capacity() + self.len.as_ref().map_or(0, |l| 4 * l.capacity()) + self.genes.id.heap_bytes() + self.genes.sym.heap_bytes() + self.genes.chrom.heap_bytes()
    }

    /// A count table: `gene_id[,gene_symbol],<samples>` (comma, or tab for .tsv / .txt), the columns of `samples`.
    pub fn from_file(path: &Path, samples: &[String]) -> Result<Counts> {
        let t = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        let sep = if path.extension().is_some_and(|e| e == "tsv" || e == "txt") { '\t' } else { ',' };
        let strip = |s: &str| s.trim().trim_matches('"').to_string();
        let mut lines = t.lines();
        let head: Vec<String> = lines.next().ok_or_else(|| anyhow!("{}: empty", path.display()))?.split(sep).map(strip).collect();
        let cols: Vec<usize> = samples.iter().map(|s| head.iter().position(|h| h == s).ok_or_else(|| anyhow!("{}: no column {}", path.display(), s))).collect::<Result<_>>()?;
        let sym_col = head.iter().position(|h| h == "gene_symbol");
        let (mut id, mut sym) = (StrCol::new(), StrCol::new());
        let mut rows: Vec<u32> = Vec::new();
        for l in lines.filter(|l| !l.is_empty()) {
            let f: Vec<&str> = l.split(sep).collect();
            id.push(f[0].trim().trim_matches('"'));
            sym.push(sym_col.map_or("", |c| f[c].trim().trim_matches('"')));
            for &c in &cols {
                let v: f64 = f[c].trim().parse().map_err(|e| anyhow!("{}: {}", path.display(), e))?;
                rows.push(v.round_ties_even().max(0.0) as u32);
            }
        }
        let (n, m) = (id.len(), samples.len());
        let mut c = vec![0u32; n * m];
        for i in 0..n {
            for j in 0..m {
                c[i + n * j] = rows[i * m + j];
            }
        }
        Ok(Counts { genes: Genes { id, sym, chrom: StrCol::new(), log_len: Vec::new() }, samples: samples.to_vec(), c, len: None })
    }
}

/// One contrast of a design: name, case samples, control samples (indices into the design's samples).
#[derive(Clone, Copy, Debug)]
pub struct ContrastRef<'a> {
    pub name: &'a str,
    pub g1: &'a [usize],
    pub g2: &'a [usize],
}

/// The design as deg reads it.
#[derive(Clone, Debug)]
pub struct DesignView<'a> {
    pub samples: &'a [String],
    /// groups (name, sample indices)
    pub groups: &'a [(String, Vec<usize>)],
    pub contrasts: Vec<ContrastRef<'a>>,
    pub model: Option<&'a ModelSpec>,
}

/// The samples of a run: the group samples (levels of the shared fit) first, then the model samples in no group.
#[derive(Clone, Debug, Default)]
pub struct Plan {
    /// levels of the shared fit; the control of the first contrast is the reference level
    pub levels: Vec<String>,
    /// design sample index of every group sample, and its level
    pub cols: Vec<usize>,
    pub group: Vec<usize>,
    /// every counted column (group samples, then the model samples in no group): design sample indices
    pub count_cols: Vec<usize>,
    /// a note for the log (groups that are no level of the shared fit)
    pub note: Option<String>,
}

impl Plan {
    /// names of the group samples (the first `cols.len()` counted columns)
    pub fn samples(&self, d: &DesignView) -> Vec<String> {
        self.cols.iter().map(|&j| d.samples[j].clone()).collect()
    }
    /// names of every counted column
    pub fn count_samples(&self, d: &DesignView) -> Vec<String> {
        self.count_cols.iter().map(|&j| d.samples[j].clone()).collect()
    }
}

/// The sample plan of a design.
pub fn plan(d: &DesignView) -> Plan {
    let mut levels: Vec<String> = d.groups.iter().map(|g| g.0.clone()).collect();
    if let Some(c) = d.contrasts.first() {
        let ctrl = d.groups.iter().find(|g| g.1 == c.g2).map(|g| g.0.clone());
        if let Some(k) = ctrl.and_then(|c| levels.iter().position(|l| *l == c)) {
            let l = levels.remove(k);
            levels.insert(0, l);
        }
    }
    // samples of the groups, in design order; a sample in no group (model-only) is left out
    let (mut cols, mut group) = (Vec::new(), Vec::new());
    for si in 0..d.samples.len() {
        if let Some(gi) = d.groups.iter().find(|g| g.1.contains(&si)).and_then(|g| levels.iter().position(|l| *l == g.0)) {
            cols.push(si);
            group.push(gi);
        }
    }
    // a group whose samples all belong to an earlier group (a balanced subset) takes no sample in the shared fit: it is no level of
    // it (an empty level stops the fit); its contrasts are fitted on their own two groups
    let mut note = None;
    let used: HashSet<usize> = group.iter().copied().collect();
    let keep_l: Vec<usize> = (0..levels.len()).filter(|l| used.contains(l)).collect();
    if keep_l.len() < levels.len() {
        let empty: Vec<String> = (0..levels.len()).filter(|l| !used.contains(l)).map(|l| levels[l].clone()).collect();
        note = Some(format!("groups inside other groups (no level of the shared fit, their contrasts fitted alone): {}", empty.join(", ")));
        let new_of: Vec<Option<usize>> = (0..levels.len()).map(|l| keep_l.iter().position(|&x| x == l)).collect();
        group = group.iter().map(|&g| new_of[g].unwrap()).collect();
        levels = keep_l.iter().map(|&l| levels[l].clone()).collect();
    }
    // the samples of the design model that are in no group are counted too (after the group samples: the pairwise fits use the
    // first columns only)
    let model_cols: Vec<usize> = d.model.map_or(Vec::new(), |sp| sp.samples.iter().filter_map(|s| d.samples.iter().position(|x| x == s)).collect());
    let count_cols: Vec<usize> = cols.iter().copied().chain(model_cols.into_iter().filter(|j| !cols.contains(j))).collect();
    Plan { levels, cols, group, count_cols, note }
}

/// The pre-filter and the tests.
#[derive(Clone, Debug)]
pub struct Cfg {
    /// genes need rowSums(counts) over the group samples >= this
    pub prefilter: f64,
    /// only genes of the standard chromosomes (1..n, X, Y)
    pub std_chroms: bool,
    /// gene ids left out (without version)
    pub exclude: Vec<String>,
    /// TREAT fold: the null |fold change| <= this (<= 1: the point null)
    pub treat: f64,
    /// label permutations of every test (0 = none) and their seed
    pub perm: usize,
    pub seed: u64,
}

impl Default for Cfg {
    fn default() -> Self {
        Cfg { prefilter: 10.0, std_chroms: true, exclude: Vec::new(), treat: 1.1, perm: 20, seed: 1 }
    }
}

/// The genes tested (indices into the counts) and the note of the log. `m`: the group samples (first columns).
pub fn prefilter(k: &Counts, m: usize, cfg: &Cfg) -> (Vec<usize>, String) {
    let n_all = k.n();
    let is_std = |c: &str| {
        let b = c.strip_prefix("chr").unwrap_or(c);
        !b.is_empty() && (b.chars().all(|x| x.is_ascii_digit()) || b == "X" || b == "Y")
    };
    let exclude: HashSet<&str> = cfg.exclude.iter().map(|s| s.split('.').next().unwrap()).collect();
    let (mut n_chr, mut n_exc, mut n_low) = (0, 0, 0);
    let keep: Vec<usize> = (0..n_all)
        .filter(|&i| {
            if cfg.std_chroms && !k.genes.chrom.is_empty() && !is_std(&k.genes.chrom[i]) {
                n_chr += 1;
                return false;
            }
            if exclude.contains(k.genes.id[i].split('.').next().unwrap()) {
                n_exc += 1;
                return false;
            }
            if (0..m).map(|j| k.get(i, j)).sum::<f64>() < cfg.prefilter {
                n_low += 1;
                return false;
            }
            true
        })
        .collect();
    let note = format!("preDEG: {} of {} genes tested ({} off the standard chromosomes, {} excluded, {} with rowSums < {})", keep.len(), n_all, n_chr, n_exc, n_low, cfg.prefilter);
    (keep, note)
}

/// The samples' 3' bias out of every tested gene: its own slope on the samples' position-model bias `a` (one per counted column: the
/// shape's effect on a whole gene, `PosShape::count_bias`), as a per-gene, per-sample normalisation factor multiplied into `k.len`;
/// only a's deviation from its group's mean is taken out. b~ = the gene's slope of ln((count + 0.5) / size factor)
/// on a inside the groups (weights count + 0.5), shrunk towards the trend of the slopes on the gene's exonic length
/// (`k.genes.log_len`). `group`: level of the first `group.len()` columns; the others are groups of their own.
pub fn pos_fix(k: &mut Counts, keep: &[usize], a: &[f64], group: &[usize], say: &dyn Fn(&str)) {
    let (n_all, m_all) = (k.n(), k.m());
    let c = &k.c;
    let at = |i: usize, j: usize| c[i + n_all * j] as f64;
    // size factors: median of ratios over the tested genes counted in every sample
    let mut lr: Vec<Vec<f64>> = vec![Vec::new(); m_all];
    for &i in keep {
        if (0..m_all).all(|j| at(i, j) > 0.0) {
            let g = (0..m_all).map(|j| at(i, j).ln()).sum::<f64>() / m_all as f64;
            for (j, v) in lr.iter_mut().enumerate() {
                v.push(at(i, j).ln() - g);
            }
        }
    }
    let lsf: Vec<f64> = lr
        .iter_mut()
        .map(|v| {
            v.sort_by(|x, y| x.total_cmp(y));
            if v.is_empty() { 0.0 } else { v[v.len() / 2] }
        })
        .collect();
    let gid = he_stats::posfix::group_ids(&(0..m_all).map(|j| group.get(j).copied()).collect::<Vec<_>>());
    let ng = gid.iter().copied().max().map_or(0, |g| g + 1);
    let fits: Vec<(f64, f64)> = he_par::map(keep, |&i| {
            let y: Vec<f64> = (0..m_all).map(|j| (at(i, j) + 0.5).ln() - lsf[j]).collect();
            let w: Vec<f64> = (0..m_all).map(|j| at(i, j) + 0.5).collect();
            he_stats::posfix::slope(&y, &w, a, &gid, ng)
        });
    let len: Vec<f64> = keep.iter().map(|&i| k.genes.log_len.get(i).map_or(f64::NAN, |&x| x as f64)).collect();
    let s = he_stats::posfix::shrink(&fits, a, &gid, Some(&len), "genes");
    say(&s.note);
    // only the bias that differs inside a group is taken out: a group's own shift stays (`PosShape::within_groups`)
    let mut gm = vec![(0.0, 0usize); ng];
    for j in 0..m_all {
        gm[gid[j]] = (gm[gid[j]].0 + a[j], gm[gid[j]].1 + 1);
    }
    let dev: Vec<f64> = (0..m_all).map(|j| a[j] - gm[gid[j]].0 / gm[gid[j]].1 as f64).collect();
    let l = k.len.get_or_insert_with(|| vec![1.0; n_all * m_all]);
    for (t, &i) in keep.iter().enumerate() {
        if s.b[t] != 0.0 {
            for j in 0..m_all {
                l[i + n_all * j] *= (s.b[t] * dev[j]).exp() as f32;
            }
        }
    }
}

/// The columns `cols` of the tested genes `keep` as an f64 matrix (n_keep x cols, column-major), for the fit.
fn pick(v: &[f64], n_all: usize, keep: &[usize], cols: &[usize]) -> Vec<f64> {
    let n = keep.len();
    let mut o = vec![0.0; n * cols.len()];
    for (jj, &j) in cols.iter().enumerate() {
        for (t, &i) in keep.iter().enumerate() {
            o[t + n * jj] = v[i + n_all * j];
        }
    }
    o
}

/// counts and lengths of the tested genes in `cols` (counted-column positions)
pub fn data_of(k: &Counts, keep: &[usize], cols: &[usize]) -> (Vec<f64>, Option<Vec<f64>>) {
    let n_all = k.n();
    let n = keep.len();
    let mut c = vec![0.0; n * cols.len()];
    for (jj, &j) in cols.iter().enumerate() {
        for (t, &i) in keep.iter().enumerate() {
            c[t + n * jj] = k.c[i + n_all * j] as f64;
        }
    }
    let len = k.len.as_ref().map(|l| {
        let mut o = vec![0.0; n * cols.len()];
        for (jj, &j) in cols.iter().enumerate() {
            for (t, &i) in keep.iter().enumerate() {
                o[t + n * jj] = l[i + n_all * j] as f64;
            }
        }
        o
    });
    (c, len)
}

/// The test of one contrast over the tested genes.
pub struct ContrastDeg {
    pub name: String,
    pub base_mean: Vec<f64>,
    pub res: he_nbglm::Res,
    pub post: post::Post,
    /// fitted on the contrast's two groups alone (a group inside another group)
    pub alone: bool,
}

/// The null tests of a contrast: the balanced splits of its `n1` case + `n2` control samples (he_fdr), each tested by `test` (the
/// positions of the permuted case group among the contrast's samples, case first) as the real one -> TREAT units. None without
/// permutations.
fn contrast_nulls(cfg: &Cfg, n1: usize, n2: usize, test: &(dyn Fn(&[usize]) -> Result<he_nbglm::Res> + Sync)) -> Result<Option<(Vec<Vec<he_fdr::Unit>>, he_fdr::Curve)>> {
    if cfg.perm == 0 {
        return Ok(None);
    }
    let splits = he_fdr::splits_of(n1, n2, &he_fdr::Params { perm: cfg.perm, seed: cfg.seed });
    if splits.splits.is_empty() {
        return Ok(None);
    }
    let units = he_fdr::window(&splits.splits, he_fdr::side(), |s| -> Result<Vec<he_fdr::Unit>> {
        let r = test(s)?;
        let (pt, qt) = post::treat(&r.lfc, &r.se, &[], &r.pvalue, &r.padj, cfg.treat);
        Ok(post::units(&pt, &qt, &r.lfc))
    })
    .into_iter()
    .collect::<Result<Vec<_>>>()?;
    Ok(Some((units, splits)))
}

/// `data` with other levels (the counts copied: a fit owns its data)
fn relabel(data: &he_nbglm::Data, group: Vec<usize>) -> he_nbglm::Data {
    he_nbglm::Data { counts: data.counts.clone(), n: data.n, m: data.m, group, levels: data.levels.clone(), avg_len: data.avg_len.clone() }
}

/// The shared fit of the levels and its development outputs.
pub struct SharedFit {
    pub data: he_nbglm::Data,
    pub fit: he_nbglm::Fit,
}

/// The shared fit of the group samples (first `plan.cols.len()` counted columns) over the tested genes.
pub fn shared_fit(k: &Counts, p: &Plan, keep: &[usize], threads: usize) -> Result<SharedFit> {
    let m = p.cols.len();
    let cols: Vec<usize> = (0..m).collect();
    let (counts, avg_len) = data_of(k, keep, &cols);
    let data = he_nbglm::Data { counts, n: keep.len(), m, group: p.group.clone(), levels: p.levels.clone(), avg_len };
    let fit = he_nbglm::fit(&data, threads)?;
    Ok(SharedFit { data, fit })
}

/// The Wald test of every contrast: a level of the shared fit whose samples are exactly the contrast group, else the contrast's two
/// groups fitted alone (the same genes). A contrast whose samples are in no group is skipped (noted). Every permutation of a contrast
/// moves the labels among its own samples and fits as the real test does (the shared fit, or the two groups alone); the curves of the
/// permutations go to `dest` (`fdr_curve/<contrast>`).
pub fn contrasts(d: &DesignView, p: &Plan, sf: &SharedFit, cfg: &Cfg, dest: &impl write::Dest, threads: usize, say: &dyn Fn(&str)) -> Result<Vec<ContrastDeg>> {
    let (data, fit) = (&sf.data, &sf.fit);
    let n = data.n;
    let mut out = Vec::new();
    for c in &d.contrasts {
        let lv = |idx: &[usize]| -> Option<usize> {
            let l = d.groups.iter().find(|g| g.1 == idx).and_then(|g| p.levels.iter().position(|l| *l == g.0))?;
            let mine: Vec<usize> = p.cols.iter().zip(&data.group).filter(|x| *x.1 == l).map(|x| *x.0).collect();
            let mut want = idx.to_vec();
            want.sort_unstable();
            (mine == want).then_some(l)
        };
        let names: Vec<String> = c.g1.iter().chain(c.g2).map(|&j| d.samples[j].clone()).collect();
        let finish = |res: he_nbglm::Res, base_mean: Vec<f64>, alone: bool, null: Option<(Vec<Vec<he_fdr::Unit>>, he_fdr::Curve)>| -> Result<ContrastDeg> {
            let (pt, qt) = post::treat(&res.lfc, &res.se, &[], &res.pvalue, &res.padj, cfg.treat);
            let (post, note) = post::post(c.name, &res.lfc, &res.se, pt, qt, cfg.treat, null.into(), &names, dest, "fdr_curve")?;
            say(&format!("{}: {}", c.name, note));
            Ok(ContrastDeg { name: c.name.to_string(), base_mean, res, post, alone })
        };
        match (lv(c.g1), lv(c.g2)) {
            (Some(la), Some(lb)) => {
                // the contrast's samples among the shared fit's columns, case first
                let at = |si: &usize| p.cols.iter().position(|x| x == si).expect("a level sample is a column");
                let cols: Vec<usize> = c.g1.iter().chain(c.g2).map(at).collect();
                let test = |s: &[usize]| -> Result<he_nbglm::Res> {
                    let mut g = data.group.clone();
                    for (k, &j) in cols.iter().enumerate() {
                        g[j] = if s.contains(&k) { la } else { lb };
                    }
                    let dp = relabel(data, g);
                    Ok(he_nbglm::results(&dp, &he_nbglm::fit(&dp, threads)?, la, lb))
                };
                let null = contrast_nulls(cfg, c.g1.len(), c.g2.len(), &test)?;
                out.push(finish(he_nbglm::results(data, fit, la, lb), fit.base_mean.clone(), false, null)?);
            }
            _ => {
                let pos = |si: &usize| p.cols.iter().position(|x| x == si);
                let (Some(p1), Some(p2)) = (c.g1.iter().map(pos).collect::<Option<Vec<usize>>>(), c.g2.iter().map(pos).collect::<Option<Vec<usize>>>()) else {
                    say(&format!("{}: skipped (its samples are not in the groups of the design)", c.name));
                    continue;
                };
                let js: Vec<usize> = p2.iter().chain(&p1).copied().collect();
                let mm = js.len();
                let all: Vec<usize> = (0..n).collect();
                let names = |g: &[usize]| d.groups.iter().find(|x| x.1 == g).map(|x| x.0.clone()).unwrap_or_default();
                let sub = he_nbglm::Data {
                    counts: pick(&data.counts, n, &all, &js),
                    n,
                    m: mm,
                    group: (0..mm).map(|jj| usize::from(jj >= p2.len())).collect(),
                    levels: vec![names(c.g2), names(c.g1)],
                    avg_len: data.avg_len.as_deref().map(|v| pick(v, n, &all, &js)),
                };
                let f = he_nbglm::fit(&sub, threads)?;
                say(&format!("{}: fitted on its own {} + {} samples (a group inside another group)", c.name, p1.len(), p2.len()));
                let r = he_nbglm::results(&sub, &f, 1, 0);
                // `sub` holds the control first: split position k (case first) is column (k + n2) % mm
                let n2 = p2.len();
                let test = |s: &[usize]| -> Result<he_nbglm::Res> {
                    let mut g = vec![0usize; mm];
                    for &k in s {
                        g[(k + n2) % mm] = 1;
                    }
                    let dp = relabel(&sub, g);
                    Ok(he_nbglm::results(&dp, &he_nbglm::fit(&dp, threads)?, 1, 0))
                };
                let null = contrast_nulls(cfg, p1.len(), n2, &test)?;
                out.push(finish(r, f.base_mean, true, null)?);
            }
        }
    }
    Ok(out)
}

/// The whole run on counts the caller holds: plan, pre-filter, (3' bias fix), shared fit, contrasts, model tests; tables into `dest`
/// (`counts.csv`, `<contrast>.csv` flat; model tests as `model/<test>.csv`). `slopes`: the samples' position-model slopes of the counted
/// columns for the 3' bias fix. `dev`: also the development outputs (avg_len.csv, fit_samples.csv, fit_genes.csv).
#[allow(clippy::too_many_arguments)]
pub fn run<D: write::Dest>(d: &DesignView, p: &Plan, k: &mut Counts, cfg: &Cfg, slopes: Option<&[f64]>, dest: &D, threads: usize, dev: bool, say: &dyn Fn(&str)) -> Result<()> {
    let m = p.cols.len();
    if let Some(n) = &p.note {
        say(n);
    }
    write::counts_to(dest.table("counts.csv")?, k)?;
    if dev {
        // the lengths as counted (before the 3' bias fix)
        if let Some(l) = &k.len {
            write::avg_len_to(dest.table("avg_len.csv")?, k, l)?;
        }
    }
    if d.contrasts.is_empty() && d.model.is_none() {
        say("no contrast in the design: counts only");
        return Ok(());
    }
    let (keep, note) = prefilter(k, m, cfg);
    say(&note);
    match slopes {
        Some(a) => pos_fix(k, &keep, a, &p.group, say),
        None => say("3' bias fix of the genes: none"),
    }
    if let Some(spec) = d.model {
        let count_samples = p.count_samples(d);
        let pos: Vec<usize> = spec.samples.iter().map(|s| count_samples.iter().position(|x| x == s).expect("model sample counted")).collect();
        let (counts, avg_len) = data_of(k, &keep, &pos);
        let mc = model::ModelCounts { genes: &k.genes, keep: &keep, counts, avg_len };
        model::run(spec, &mc, dest, cfg, threads, say)?;
    }
    if d.contrasts.is_empty() {
        return Ok(());
    }
    let sf = shared_fit(k, p, &keep, threads)?;
    say(&format!(
        "he_nbglm fit{}: size factors {:?}; trend {}; prior variance {:.4}",
        if sf.data.avg_len.is_some() { " (normalization factors with transcript lengths)" } else { "" },
        sf.fit.sf.iter().map(|s| (s * 1000.0).round() / 1000.0).collect::<Vec<_>>(),
        sf.fit.trend,
        sf.fit.prior_var
    ));
    for n in &sf.fit.notes {
        say(&format!("NOTE {}", n));
    }
    if dev {
        write::fit_samples_to(dest.table("fit_samples.csv")?, &p.samples(d), &p.levels, &sf)?;
        write::fit_genes_to(dest.table("fit_genes.csv")?, k, &keep, &sf)?;
    }
    for c in contrasts(d, p, &sf, cfg, dest, threads, say)? {
        write::contrast_to(dest.table(&format!("{}.csv", c.name))?, k, &keep, &c)?;
        let ids: Vec<&str> = keep.iter().map(|&i| &k.genes.id[i]).collect();
        dest.tested(write::Test::Contrast(c.name.clone()), &ids, &c.res.lfc, &c.res.padj);
        let sig = c.res.padj.iter().filter(|&&q| q < 0.05).count();
        say(&format!(
            "{}: padj < 0.05: {} genes; Cook's outliers {}; independent filtering keeps baseMean >= {:.3} (theta {:.3})",
            c.name, sig, c.res.cooks_outlier, c.res.filter_cutoff, c.res.filter_theta
        ));
    }
    Ok(())
}
