//! The deg tables, as rows into a `he_rec` table sink (the values are formatted by their cells), and where a run puts them
//! ([`Dest`]; [`Files`]: the files of a folder).
use crate::{ContrastDeg, Counts, SharedFit};
use anyhow::{Context, Result};
use he_rec::table::{CsvSink, Format, Sink, Writer};
use he_rec::{Fix, Na, Row};
use std::path::Path;

/// Where the tables of a run go: one table sink per file (`rel`: `counts.csv`, `<contrast>.csv`, `model/<test>.csv` ...), and the
/// curves of the permutations of a test. A program that keeps its tables in a store gives its own sink; [`Files`] writes csv files.
pub trait Dest {
    type S: Sink<Out = ()>;
    /// the table `rel`, comma separated
    fn table(&self, rel: &str) -> Result<Self::S>;
    /// the curve tables and figure of the test `name` of the permutations (`dir`: `fdr_curve`, or `model/fdr_curve`)
    fn curve(&self, dir: &str, name: &str, c: &he_fdr::Curve, samples: &[String]) -> Result<()>;
    /// the table of the test `t` is written: the fold change and padj of its genes (`ids`, `lfc`, `padj` in the table's order)
    fn tested(&self, _t: Test, _ids: &[&str], _lfc: &[f64], _padj: &[f64]) {}
}

/// A test of a run: a contrast, or a test of the model block, by name.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Test {
    Contrast(String),
    Model(String),
}

/// The tables as csv files of a folder: `<out>/<rel>`, the curves in `<out>/<dir>/<test>/`.
pub struct Files<'a>(pub &'a Path);

impl Dest for Files<'_> {
    type S = FileSink;
    fn table(&self, rel: &str) -> Result<FileSink> {
        file_sink(&self.0.join(rel))
    }
    fn curve(&self, dir: &str, name: &str, c: &he_fdr::Curve, samples: &[String]) -> Result<()> {
        let dir = self.0.join(dir).join(name);
        std::fs::create_dir_all(&dir)?;
        he_fdr::curve::write(&he_fdr::out::Files(&dir), name, "deg", c, samples, he_fdr::Rule::Own)
    }
}

/// A csv file written by a table writer.
pub struct FileSink(CsvSink<std::io::BufWriter<std::fs::File>>);

/// the csv file `path` (its folder made) as a table sink
pub fn file_sink(path: &Path) -> Result<FileSink> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).with_context(|| format!("create {}", d.display()))?;
    }
    let f = std::fs::File::create(path).with_context(|| format!("create {}", path.display()))?;
    Ok(FileSink(CsvSink::new(std::io::BufWriter::with_capacity(1 << 20, f), Format::Csv)))
}

impl Sink for FileSink {
    type Out = ();
    fn columns(&self) -> bool {
        false
    }
    fn header(&mut self, names: &[&str]) -> he_rec::Result<()> {
        self.0.header(names)
    }
    fn row(&mut self, row: &Row) -> he_rec::Result<()> {
        self.0.row(row)
    }
    fn finish(self, cols: Vec<he_rec::Column>) -> he_rec::Result<()> {
        use std::io::Write;
        self.0.finish(cols)?.flush().map_err(he_rec::Error::from)
    }
}

/// a number of a table; NaN as NA
pub fn na(v: f64) -> Na<f64> {
    Na((!v.is_nan()).then_some(v))
}

fn names(first: &[&str], rest: impl IntoIterator<Item = impl AsRef<str>>) -> Vec<String> {
    first.iter().map(|s| s.to_string()).chain(rest.into_iter().map(|s| s.as_ref().to_string())).collect()
}

/// counts: gene_id, gene_symbol, one column per counted sample
pub fn counts_to<S: Sink>(s: S, k: &Counts) -> Result<S::Out> {
    let mut w = Writer::to_names(s, &names(&["gene_id", "gene_symbol"], &k.samples))?;
    let n = k.n();
    for i in 0..n {
        w.row_by(|r| {
            r.cell(&k.genes.id[i]).cell(&k.genes.sym[i]);
            for j in 0..k.m() {
                r.cell(&k.c[i + n * j]);
            }
        })?;
    }
    Ok(w.into_inner()?)
}

/// avg_len: the average transcript length per gene and sample
pub fn avg_len_to<S: Sink>(s: S, k: &Counts, l: &[f32]) -> Result<S::Out> {
    let mut w = Writer::to_names(s, &names(&["gene_id"], &k.samples))?;
    let n = k.n();
    for i in 0..n {
        w.row_by(|r| {
            r.cell(&k.genes.id[i]);
            for j in 0..k.m() {
                r.cell(&Fix::<3>(l[i + n * j] as f64));
            }
        })?;
    }
    Ok(w.into_inner()?)
}

/// a contrast: gene_id, gene_symbol, baseMean, log2FoldChange, lfcSE, stat, pvalue, padj, then `post::NAMES`
pub fn contrast_to<S: Sink>(s: S, k: &Counts, keep: &[usize], c: &ContrastDeg) -> Result<S::Out> {
    let mut w = Writer::to_names(s, &names(&["gene_id", "gene_symbol", "baseMean", "log2FoldChange", "lfcSE", "stat", "pvalue", "padj"], crate::post::NAMES))?;
    let r = &c.res;
    for (t, &i) in keep.iter().enumerate() {
        w.row_by(|row| {
            row.cell(&k.genes.id[i]).cell(&k.genes.sym[i]).cell(&c.base_mean[t]);
            for v in [r.lfc[t], r.se[t], r.stat[t], r.pvalue[t], r.padj[t]] {
                row.cell(&na(v));
            }
            crate::post::put(row, &c.post, t);
        })?;
    }
    Ok(w.into_inner()?)
}

/// the size factors of the shared fit (development output)
pub fn fit_samples_to<S: Sink>(s: S, samples: &[String], levels: &[String], sf: &SharedFit) -> Result<S::Out> {
    let (data, fit) = (&sf.data, &sf.fit);
    let mut w = Writer::to_names(s, &["sample", "group", "size_factor"])?;
    for j in 0..data.m {
        w.row(&(samples[j].as_str(), levels[data.group[j]].as_str(), fit.sf[j]))?;
    }
    Ok(w.into_inner()?)
}

/// dispersions, convergence and Cook's of the shared fit (development output)
pub fn fit_genes_to<S: Sink>(s: S, k: &Counts, keep: &[usize], sf: &SharedFit) -> Result<S::Out> {
    let fit = &sf.fit;
    let mut w = Writer::to_names(s, &["gene_id", "gene_symbol", "baseMean", "dispGeneEst", "dispFit", "dispersion", "dispOutlier", "betaConv", "maxCooks"])?;
    for (t, &i) in keep.iter().enumerate() {
        w.row_by(|r| {
            r.cell(&k.genes.id[i]).cell(&k.genes.sym[i]).cell(&fit.base_mean[t]);
            for v in [fit.disp_gene_est[t], fit.disp_fit[t], fit.dispersion[t]] {
                r.cell(&na(v));
            }
            r.cell(&(fit.disp_outlier[t] as u8)).cell(&(fit.beta_conv[t] as u8)).cell(&na(fit.max_cooks[t]));
        })?;
    }
    Ok(w.into_inner()?)
}

/// counts.csv at `path`
pub fn counts(path: &Path, k: &Counts) -> Result<()> {
    counts_to(file_sink(path)?, k)
}

/// avg_len.csv at `path`
pub fn avg_len(path: &Path, k: &Counts, l: &[f32]) -> Result<()> {
    avg_len_to(file_sink(path)?, k, l)
}

/// <contrast>.csv at `path`
pub fn contrast(path: &Path, k: &Counts, keep: &[usize], c: &ContrastDeg) -> Result<()> {
    contrast_to(file_sink(path)?, k, keep, c)
}

/// development outputs of the shared fit: fit_samples.csv, fit_genes.csv
pub fn fit(out: &Path, k: &Counts, keep: &[usize], samples: &[String], levels: &[String], sf: &SharedFit) -> Result<()> {
    fit_samples_to(file_sink(&out.join("fit_samples.csv"))?, samples, levels, sf)?;
    fit_genes_to(file_sink(&out.join("fit_genes.csv"))?, k, keep, sf)
}
