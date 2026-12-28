//! Cell-type deconvolution of bulk gene counts with a single-cell reference.
//!
//! - [`io`]: the bulk table (`counts.csv` of the deg route), the reference (mkdeg's `<type>/pseudobulk.csv` folder or a
//!   gene x type table), gene lists.
//! - [`prepare`]: the genes both sides share (gene id without version, else a unique symbol), minus the genes that carry
//!   no cell-type signal or differ by protocol (mitochondrial, ribosomal, sex-linked, nuclear-retained lncRNA, a user list),
//!   each side normalised to counts per million over these genes.
//! - [`nnls`]: non-negative least squares on a marker signature (the top genes of every type), one fit per bulk sample.
//! - [`music`]: MuSiC, weighted NNLS on all genes with the cross-subject variance of the reference, cell proportions;
//!   a condition-aware mode drops the genes that change inside cell types between control and the other bulk samples.
//! - [`prism`]: BayesPrism's model computed as InstaPrism does (EM fixed point instead of Gibbs), with the gene-wise
//!   reference update that absorbs protocol differences; also the expression of every type in each bulk sample.
//!
//! The fractions are shares of the bulk RNA (mRNA mass), not of cells: a type with more RNA per cell (cardiomyocytes)
//! weighs more than its cell count. Every fit reports how much of the sample the reference explains (`scale`, `r`,
//! `resid`): a dominant cell type missing from the reference, or a reference from another protocol, shows there first.
//! The methods share [`Prepared`] and [`Decon`]; every sample is fitted in parallel (he_par).
use anyhow::{bail, Result};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

pub mod io;
pub mod model;
pub mod music;
pub mod nnls;
pub mod prism;
pub mod refbin;
pub mod bias;
pub mod gtf;

pub use io::{read_bulk, read_list, read_reference, RefSummary, Reference, Table};
pub use refbin::RefBin;

/// How the genes of the signature are weighted in the least squares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Weight {
    /// every gene by 1 / its mean over the types: relative errors, so a few very high genes do not decide the fit
    Rel,
    /// plain least squares on counts per million
    None,
}

/// The options of a run.
#[derive(Clone, Debug)]
pub struct Opts {
    /// marker genes per type in the signature
    pub markers: usize,
    /// a marker's minimum CPM in its type
    pub min_cpm: f64,
    /// a marker's minimum log2 fold change over the next type (log2(CPM + 1))
    pub min_lfc: f64,
    pub weight: Weight,
    /// keep the protocol-sensitive genes (mitochondrial, ribosomal, sex-linked, nuclear lncRNA)
    pub keep_all_genes: bool,
    /// further genes to drop (ids or symbols)
    pub drop: Vec<String>,
    /// use only these genes as markers (ids or symbols) instead of the automatic choice
    pub marker_list: Vec<String>,
}

impl Default for Opts {
    fn default() -> Self {
        Opts { markers: 50, min_cpm: 10.0, min_lfc: 1.0, weight: Weight::Rel, keep_all_genes: false, drop: vec![], marker_list: vec![] }
    }
}

/// The genes both sides share, cleaned and normalised: `bulk[s][g]`, `refp[t][g]` in counts per million.
#[derive(Clone, Debug)]
pub struct Prepared {
    pub gene_id: Vec<String>,
    pub symbol: Vec<String>,
    pub samples: Vec<String>,
    pub types: Vec<String>,
    pub bulk: Vec<Vec<f64>>,
    pub refp: Vec<Vec<f64>>,
    /// raw counts of the shared genes (bulk[s][g], reference per type summed), for count models
    pub bulk_counts: Vec<Vec<f64>>,
    pub ref_counts: Vec<Vec<f64>>,
    /// per type, per reference sample: the counts of the shared genes, its library size (all genes) and its cells
    pub ref_samples: Vec<Vec<Vec<f64>>>,
    pub ref_umi: Vec<Vec<f64>>,
    pub ref_cells: Vec<Vec<f64>>,
    /// a built-in reference's donor summaries on the shared genes (`ref_samples` then hold one mean CPM profile per type)
    pub ref_summary: Option<RefSummary>,
    /// intron length per shared gene (NaN unknown)
    pub intron: Vec<f64>,
    pub log: Vec<String>,
}

impl Prepared {
    /// mean library size per cell of every type (UMI / cells over its reference samples), None when the cells are unknown
    pub fn cell_size(&self) -> Option<Vec<f64>> {
        if let Some(s) = &self.ref_summary {
            return s.cell_size.iter().all(|x| x.is_finite() && *x > 0.0).then(|| s.cell_size.clone());
        }
        let s: Vec<f64> = (0..self.types.len())
            .map(|t| {
                let v: Vec<f64> = self.ref_umi[t].iter().zip(&self.ref_cells[t]).filter(|(u, c)| c.is_finite() && **c > 0.0 && u.is_finite()).map(|(u, c)| u / c).collect();
                if v.is_empty() {
                    f64::NAN
                } else {
                    v.iter().sum::<f64>() / v.len() as f64
                }
            })
            .collect();
        s.iter().all(|x| x.is_finite() && *x > 0.0).then_some(s)
    }
}

fn strip_version(id: &str) -> &str {
    match id.split_once('.') {
        Some((a, b)) if !a.is_empty() && b.chars().all(|c| c.is_ascii_digit()) => a,
        _ => id,
    }
}

/// Genes whose bulk / single-cell levels depend on the protocol more than on the cell type (BayesPrism drops the same
/// classes): mitochondrial, ribosomal proteins, sex-linked (the samples' sex, not the cell type), nuclear-retained lncRNA
/// (high in single-nucleus data); haemoglobins (the blood in the tissue, a cell type no heart reference holds, otherwise
/// given to whichever type expresses a trace of them).
fn protocol_gene(sym: &str) -> bool {
    let s = sym.to_ascii_uppercase();
    if s.starts_with("MT-") || s.starts_with("MRPL") || s.starts_with("MRPS") {
        return true;
    }
    let ribo = |p: &str| s.strip_prefix(p).is_some_and(|r| r.chars().next().is_some_and(|c| c.is_ascii_digit() || c == 'A' || c == 'P'));
    if ribo("RPL") || ribo("RPS") {
        return true;
    }
    matches!(
        s.as_str(),
        "HBA1" | "HBA2" | "HBB" | "HBD" | "HBG1" | "HBG2" | "HBE1" | "HBZ" | "HBM" | "HBQ1" | "HBA-A1" | "HBA-A2" | "HBA-X" | "HBB-BS"
            | "HBB-BT" | "HBB-B1" | "HBB-B2" | "HBB-Y" | "HBB-BH1" | "HBQ1A" | "HBQ1B" | "HBE2" | "HBG" | "XIST" | "TSIX" | "UTY" | "DDX3Y" | "EIF2S3Y" | "KDM5D" | "RPS4Y1" | "ZFY" | "USP9Y" | "NLGN4Y" | "EIF1AY" | "MALAT1" | "NEAT1" | "MEG3" | "KCNQ1OT1"
    )
}

fn cpm(v: &[f64]) -> Vec<f64> {
    let tot: f64 = v.iter().sum::<f64>().max(1e-300);
    v.iter().map(|x| 1e6 * x / tot).collect()
}

/// Match, clean and normalise.
pub fn prepare(bulk: &Table, r: &Reference, o: &Opts) -> Result<Prepared> {
    let mut log = Vec::new();
    // reference genes by id (no version) and by unique symbol
    let mut by_id: HashMap<&str, usize> = HashMap::new();
    for (i, g) in r.gene_id.iter().enumerate() {
        by_id.insert(strip_version(g), i);
    }
    let mut sym_n: HashMap<String, usize> = HashMap::new();
    for s in &r.symbol {
        *sym_n.entry(s.to_ascii_uppercase()).or_default() += 1;
    }
    let by_sym: HashMap<String, usize> = r.symbol.iter().enumerate().filter(|(_, s)| sym_n[&s.to_ascii_uppercase()] == 1).map(|(i, s)| (s.to_ascii_uppercase(), i)).collect();
    let drop: std::collections::HashSet<String> = o.drop.iter().map(|x| strip_version(x).to_ascii_uppercase()).collect();
    let profiles: Vec<Vec<f64>> = (0..r.types.len()).map(|t| r.profile(t)).collect();
    let (mut n_id, mut n_sym, mut n_proto, mut n_user, mut n_zero) = (0, 0, 0, 0, 0);
    let mut used_ref = vec![false; r.gene_id.len()];
    let mut pairs: Vec<(usize, usize)> = Vec::new(); // (bulk gene, ref gene)
    for g in 0..bulk.gene_id.len() {
        let id = strip_version(&bulk.gene_id[g]);
        let hit = match by_id.get(id) {
            Some(&i) => {
                n_id += 1;
                Some(i)
            }
            None => by_sym.get(&bulk.symbol[g].to_ascii_uppercase()).copied().inspect(|_| n_sym += 1),
        };
        let Some(i) = hit else { continue };
        if used_ref[i] {
            continue;
        }
        if !o.keep_all_genes && (protocol_gene(&bulk.symbol[g]) || protocol_gene(&r.symbol[i])) {
            n_proto += 1;
            continue;
        }
        if drop.contains(&id.to_ascii_uppercase()) || drop.contains(&bulk.symbol[g].to_ascii_uppercase()) {
            n_user += 1;
            continue;
        }
        let in_ref = profiles.iter().any(|p| p[i] > 0.0);
        let in_bulk = bulk.data.iter().any(|c| c[g] > 0.0);
        if !in_ref || !in_bulk {
            n_zero += 1;
            continue;
        }
        used_ref[i] = true;
        pairs.push((g, i));
    }
    log.push(format!(
        "genes: bulk {}, reference {}; matched {} by id + {} by symbol; dropped {} protocol genes, {} listed, {} without counts on one side; kept {}",
        bulk.gene_id.len(),
        r.gene_id.len(),
        n_id,
        n_sym,
        n_proto,
        n_user,
        n_zero,
        pairs.len()
    ));
    if pairs.len() < 200 {
        bail!("only {} genes shared by the bulk and the reference (check the gene ids: same species and annotation?)", pairs.len());
    }
    let bulk_counts: Vec<Vec<f64>> = bulk.data.iter().map(|c| pairs.iter().map(|&(g, _)| c[g]).collect()).collect();
    let ref_counts: Vec<Vec<f64>> = profiles.iter().map(|p| pairs.iter().map(|&(_, i)| p[i]).collect()).collect();
    if let Some(s) = &r.summary {
        let per: Vec<String> = r.types.iter().zip(&s.donors).map(|(t, d)| format!("{t} {d}")).collect();
        log.push(format!("built-in reference, condition {}: donors per type: {}", s.condition, per.join(", ")));
    }
    let ref_samples: Vec<Vec<Vec<f64>>> = r.samples.iter().map(|ss| ss.iter().map(|s| pairs.iter().map(|&(_, i)| s[i]).collect()).collect()).collect();
    Ok(Prepared {
        ref_samples,
        ref_umi: r.umi.clone(),
        ref_cells: r.cells.clone(),
        intron: pairs.iter().map(|&(_, i)| r.intron.get(i).copied().unwrap_or(f64::NAN)).collect(),
        ref_summary: r.summary.as_ref().map(|s| RefSummary {
            var: s.var.iter().map(|v| pairs.iter().map(|&(_, i)| v[i]).collect()).collect(),
            donors: s.donors.clone(),
            cell_size: s.cell_size.clone(),
            condition: s.condition.clone(),
        }),
        gene_id: pairs.iter().map(|&(g, _)| bulk.gene_id[g].clone()).collect(),
        symbol: pairs.iter().map(|&(g, _)| bulk.symbol[g].clone()).collect(),
        samples: bulk.cols.clone(),
        types: r.types.clone(),
        bulk: bulk_counts.iter().map(|v| cpm(v)).collect(),
        refp: ref_counts.iter().map(|v| cpm(v)).collect(),
        bulk_counts,
        ref_counts,
        log,
    })
}

/// The marker genes (indices into the prepared genes) and the type each one marks.
pub fn markers(p: &Prepared, o: &Opts) -> Result<Vec<(usize, usize)>> {
    let k = p.types.len();
    let ng = p.gene_id.len();
    let l2 = |x: f64| (x + 1.0).log2();
    let mut out: Vec<(usize, usize)> = Vec::new();
    if !o.marker_list.is_empty() {
        let want: std::collections::HashSet<String> = o.marker_list.iter().map(|x| strip_version(x).to_ascii_uppercase()).collect();
        for g in 0..ng {
            if want.contains(&strip_version(&p.gene_id[g]).to_ascii_uppercase()) || want.contains(&p.symbol[g].to_ascii_uppercase()) {
                let t = (0..k).max_by(|&a, &b| p.refp[a][g].total_cmp(&p.refp[b][g])).unwrap();
                out.push((g, t));
            }
        }
        if out.len() < k {
            bail!("only {} of the listed markers are among the shared genes", out.len());
        }
        return Ok(out);
    }
    let mut thin = Vec::new();
    for t in 0..k {
        let mut cand: Vec<(f64, usize)> = (0..ng)
            .filter(|&g| p.refp[t][g] >= o.min_cpm)
            .map(|g| {
                let next = (0..k).filter(|&u| u != t).map(|u| p.refp[u][g]).fold(0.0_f64, f64::max);
                (l2(p.refp[t][g]) - l2(next), g)
            })
            .filter(|&(lfc, _)| lfc >= o.min_lfc)
            .collect();
        cand.sort_by(|a, b| b.0.total_cmp(&a.0));
        if cand.len() < 5 {
            thin.push(format!("{} ({})", p.types[t], cand.len()));
        }
        out.extend(cand.into_iter().take(o.markers).map(|(_, g)| (g, t)));
    }
    if !thin.is_empty() {
        bail!("cell types with fewer than 5 marker genes (CPM >= {}, log2 fold >= {} over every other type): {}; merge them or lower --min-lfc", o.min_cpm, o.min_lfc, thin.join(", "));
    }
    Ok(out)
}


/// What a fraction counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// share of the bulk RNA (reads)
    Rna,
    /// share of the cells (RNA share / the type's RNA per cell)
    Cells,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Rna => "rna",
            Kind::Cells => "cells",
        }
    }
}

/// The fractions of every bulk sample.
#[derive(Clone, Debug)]
pub struct Decon {
    pub method: &'static str,
    pub samples: Vec<String>,
    pub types: Vec<String>,
    /// frac[s][t], summing to 1, of kind `kind`
    pub frac: Vec<Vec<f64>>,
    pub kind: Kind,
    /// the same fractions in the other kind, when the cells per type are known
    pub alt: Option<Vec<Vec<f64>>>,
    /// the fitted sum before normalising, where the method has one (NNLS: ~1 when the reference covers the bulk; much
    /// below = RNA the reference lacks); NaN otherwise
    pub scale: Vec<f64>,
    /// Pearson correlation of fitted and observed levels (log scale over the genes used)
    pub r: Vec<f64>,
    /// share of the RNA of the genes used that the fit misplaces (sum |fit - obs| / sum obs, 0..2)
    pub resid: Vec<f64>,
    /// marker genes (index, type) where the method uses a signature
    pub markers: Vec<(usize, usize)>,
    /// genes dropped by the condition-aware fit (music) or as state genes the reference cannot explain (prism): (index, score)
    pub unstable: Vec<(usize, f64)>,
    /// share of every sample's reads on the dropped state genes (prism), NaN where the method has none
    pub unexplained: Vec<f64>,
    /// share of every sample's reads beyond the fit on kept genes only this sample (or too few samples to drop them) misses by more
    /// than the state fold: its own states (an infiltrate, a sampling site), marked, not dropped (prism); NaN otherwise
    pub own_state: Vec<f64>,
    /// per type, per sample: the counts of every prepared gene the fit gives to the type (prism)
    pub expr: Option<Vec<Vec<Vec<f64>>>>,
    pub log: Vec<String>,
}

/// RNA shares <-> cell shares with the RNA per cell of every type.
pub fn convert(frac: &[Vec<f64>], size: &[f64], to: Kind) -> Vec<Vec<f64>> {
    frac.iter()
        .map(|f| {
            let v: Vec<f64> = f.iter().zip(size).map(|(x, s)| if to == Kind::Cells { x / s } else { x * s }).collect();
            let t: f64 = v.iter().sum();
            v.iter().map(|x| if t > 0.0 { x / t } else { f64::NAN }).collect()
        })
        .collect()
}

/// Fit statistics of one sample: Pearson r of log1p levels and the misplaced share (both on the same scale).
pub fn fit_stats(fit: &[f64], obs: &[f64]) -> (f64, f64) {
    let lf: Vec<f64> = fit.iter().map(|x| x.max(0.0).ln_1p()).collect();
    let lo: Vec<f64> = obs.iter().map(|x| x.max(0.0).ln_1p()).collect();
    let tot: f64 = obs.iter().sum::<f64>().max(1e-300);
    let mis: f64 = fit.iter().zip(obs).map(|(f, o)| (f - o).abs()).sum::<f64>();
    (pearson(&lf, &lo), mis / tot)
}

/// NNLS on the marker signature, one fit per sample.
pub fn run_nnls(p: &Prepared, o: &Opts) -> Result<Decon> {
    let mk = markers(p, o)?;
    let k = p.types.len();
    let n = mk.len();
    let a: Vec<f64> = mk.iter().flat_map(|&(g, _)| (0..k).map(move |t| p.refp[t][g])).collect();
    let w: Vec<f64> = mk
        .iter()
        .map(|&(g, _)| match o.weight {
            Weight::Rel => 1.0 / ((0..k).map(|t| p.refp[t][g]).sum::<f64>() / k as f64).max(1e-6),
            Weight::None => 1.0,
        })
        .collect();
    let fits: Vec<(Vec<f64>, f64, f64, f64)> = he_par::map(&p.bulk, |y| {
            let b: Vec<f64> = mk.iter().map(|&(g, _)| y[g]).collect();
            let (g, h) = nnls::gram(&a, n, k, &w, &b);
            let x = nnls::nnls_gram(&g, &h, k);
            let fit: Vec<f64> = (0..n).map(|r| (0..k).map(|t| a[r * k + t] * x[t]).sum::<f64>()).collect();
            let (r, mis) = fit_stats(&fit, &b);
            let s: f64 = x.iter().sum();
            let frac = if s > 0.0 { x.iter().map(|v| v / s).collect() } else { vec![f64::NAN; k] };
            (frac, s, r, mis)
        });
    let mut log = p.log.clone();
    let per: Vec<String> = (0..k).map(|t| format!("{} {}", p.types[t], mk.iter().filter(|m| m.1 == t).count())).collect();
    log.push(format!("nnls: {} marker genes ({})", n, per.join(", ")));
    let frac: Vec<Vec<f64>> = fits.iter().map(|f| f.0.clone()).collect();
    Ok(Decon {
        method: "nnls",
        samples: p.samples.clone(),
        types: p.types.clone(),
        alt: p.cell_size().map(|s| convert(&frac, &s, Kind::Cells)),
        frac,
        kind: Kind::Rna,
        scale: fits.iter().map(|f| f.1).collect(),
        r: fits.iter().map(|f| f.2).collect(),
        resid: fits.iter().map(|f| f.3).collect(),
        markers: mk,
        unstable: vec![],
        unexplained: vec![f64::NAN; p.samples.len()],
        own_state: vec![f64::NAN; p.samples.len()],
        expr: None,
        log,
    })
}

pub(crate) fn pearson(a: &[f64], b: &[f64]) -> f64 {
    let n = a.len() as f64;
    let (ma, mb) = (a.iter().sum::<f64>() / n, b.iter().sum::<f64>() / n);
    let (mut sab, mut saa, mut sbb) = (0.0, 0.0, 0.0);
    for (x, y) in a.iter().zip(b) {
        sab += (x - ma) * (y - mb);
        saa += (x - ma) * (x - ma);
        sbb += (y - mb) * (y - mb);
    }
    sab / (saa * sbb).sqrt().max(1e-300)
}

fn num(v: f64, prec: usize) -> String {
    if v.is_finite() {
        format!("{v:.prec$}")
    } else {
        "NA".into()
    }
}

fn frac_table(d: &Decon, f: &[Vec<f64>]) -> String {
    let mut s = format!("sample,{},scale,r,resid,unexplained,own_state\n", d.types.join(","));
    for i in 0..d.samples.len() {
        let v: Vec<String> = f[i].iter().map(|x| num(*x, 5)).collect();
        let _ = writeln!(s, "{},{},{},{},{},{},{}", d.samples[i], v.join(","), num(d.scale[i], 4), num(d.r[i], 4), num(d.resid[i], 4), num(d.unexplained[i], 4), num(d.own_state[i], 4));
    }
    s
}

/// Write into `out`: `fractions.csv` (sample, one column per type, scale, r, resid, unexplained; the method's own kind, see log.txt)
/// and, with the cells per type known, `fractions_rna.csv` / `fractions_cells.csv` (both kinds); `signature.csv` (marker
/// genes: gene_id, gene_symbol, marked type, CPM per type), `unstable_genes.csv` (genes left out by the condition-aware
/// fit or as state genes), `expr/<type>.csv` (the counts of every gene the fit gives to the type in each sample), `log.txt`.
pub fn write(d: &Decon, p: &Prepared, out: &Path) -> Result<()> {
    fs::create_dir_all(out)?;
    fs::write(out.join("fractions.csv"), frac_table(d, &d.frac))?;
    if let Some(alt) = &d.alt {
        fs::write(out.join(format!("fractions_{}.csv", d.kind.name())), frac_table(d, &d.frac))?;
        let other = if d.kind == Kind::Rna { Kind::Cells } else { Kind::Rna };
        fs::write(out.join(format!("fractions_{}.csv", other.name())), frac_table(d, alt))?;
    }
    if !d.markers.is_empty() {
        let mut s = format!("gene_id,gene_symbol,marks,{}\n", d.types.join(","));
        for &(g, t) in &d.markers {
            let v: Vec<String> = (0..d.types.len()).map(|u| format!("{:.2}", p.refp[u][g])).collect();
            let _ = writeln!(s, "{},{},{},{}", p.gene_id[g], p.symbol[g], d.types[t], v.join(","));
        }
        fs::write(out.join("signature.csv"), s)?;
    }
    if !d.unstable.is_empty() {
        let mut s = String::from("gene_id,gene_symbol,change\n");
        for &(g, c) in &d.unstable {
            let _ = writeln!(s, "{},{},{:.4}", p.gene_id[g], p.symbol[g], c);
        }
        fs::write(out.join("unstable_genes.csv"), s)?;
    }
    if let Some(ex) = &d.expr {
        let dir = out.join("expr");
        fs::create_dir_all(&dir)?;
        for (t, name) in d.types.iter().enumerate() {
            let mut s = format!("gene_id,gene_symbol,{}\n", d.samples.join(","));
            for g in 0..p.gene_id.len() {
                let v: Vec<String> = (0..d.samples.len()).map(|i| format!("{:.2}", ex[t][i][g])).collect();
                let _ = writeln!(s, "{},{},{}", p.gene_id[g], p.symbol[g], v.join(","));
            }
            let safe: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || "-_.".contains(c) { c } else { '_' }).collect();
            fs::write(dir.join(format!("{safe}.csv")), s)?;
        }
    }
    let mut log = d.log.clone();
    log.push(format!("method {}: fractions.csv = shares of {}", d.method, if d.kind == Kind::Rna { "the bulk RNA" } else { "the cells" }));
    fs::write(out.join("log.txt"), log.join("\n") + "\n")?;
    Ok(())
}
