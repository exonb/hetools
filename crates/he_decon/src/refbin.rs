//! The built-in reference file (`.hdref`): a single-cell reference reduced to what the methods use, small enough to keep
//! in git. Per condition (normal, dcm, ...) and cell type: the mean expression over the reference samples (donors) in
//! counts per million of the type's library, its standard deviation between donors (MuSiC's weights), the donors, the
//! nuclei and the mean library size per nucleus (RNA per cell: cell shares).
//!
//! File: 8-byte magic, then he_bin columns as they are (little-endian, 8-byte aligned; reading is a few memory copies):
//! the mean and the donor SD of every gene as f32 columns, no rounding beyond float32, no compression. Version 5 adds the
//! intron length of every gene (from the GTF at build time; the covariate of the protocol bias, see `bias`).
use crate::io::Reference;
use anyhow::{anyhow, bail, Context, Result};
use he_bin::{Dec, Enc};
use std::collections::HashMap;
use std::path::Path;

const MAGIC: &[u8; 8] = b"HEDREF\0\x05";
/// version 4: the same without intron lengths
const MAGIC4: &[u8; 8] = b"HEDREF\0\x04";

/// One cell type of one condition.
#[derive(Clone, Debug)]
pub struct RefType {
    pub name: String,
    pub condition: String,
    pub donors: usize,
    pub cells: f64,
    /// mean library size per nucleus
    pub umi_per_cell: f64,
    /// mean CPM per gene
    pub mean: Vec<f64>,
    /// SD of the CPM between donors (0 with one donor)
    pub sd: Vec<f64>,
}

/// A built-in reference.
#[derive(Clone, Debug, Default)]
pub struct RefBin {
    pub name: String,
    pub species: String,
    /// where it comes from: title, DOI, accession, license, the columns used
    pub source: String,
    pub gene_id: Vec<String>,
    pub symbol: Vec<String>,
    /// intron length per gene (bp; NaN unknown)
    pub intron: Vec<f64>,
    pub types: Vec<RefType>,
}

fn f32s(v: &[f64]) -> Vec<f32> {
    v.iter().map(|&x| x as f32).collect()
}

fn f64s(v: Vec<f32>) -> Vec<f64> {
    v.into_iter().map(f64::from).collect()
}

impl RefBin {
    /// Build from one mkdeg-layout folder per condition (`<cond>/<type>/pseudobulk.csv` + `samples.csv`). Genes kept: mean
    /// CPM > 0 and >= `min_cpm` in at least one type of one condition (0 = every gene with any counts).
    pub fn build(name: &str, species: &str, source: &str, conds: &[(String, std::path::PathBuf)], min_cpm: f64, introns: Option<&HashMap<String, f64>>) -> Result<RefBin> {
        let mut gene_id: Vec<String> = Vec::new();
        let mut symbol: Vec<String> = Vec::new();
        let mut index: HashMap<String, usize> = HashMap::new();
        let mut types = Vec::new();
        for (cond, dir) in conds {
            let r = crate::io::read_reference(dir, &[], None).with_context(|| format!("condition {cond}"))?;
            if gene_id.is_empty() {
                gene_id = r.gene_id.clone();
                symbol = r.symbol.clone();
                index = gene_id.iter().enumerate().map(|(i, g)| (g.clone(), i)).collect();
            }
            let map: Vec<Option<usize>> = r.gene_id.iter().map(|g| index.get(g).copied()).collect();
            for t in 0..r.types.len() {
                let ng = gene_id.len();
                let cpms: Vec<Vec<f64>> = r.samples[t]
                    .iter()
                    .zip(&r.umi[t])
                    .filter(|(_, &u)| u > 0.0)
                    .map(|(s, &u)| {
                        let mut v = vec![0.0; ng];
                        for (g, c) in s.iter().enumerate() {
                            if let Some(i) = map[g] {
                                v[i] = 1e6 * c / u;
                            }
                        }
                        v
                    })
                    .collect();
                let n = cpms.len();
                if n == 0 {
                    continue;
                }
                let mean: Vec<f64> = (0..ng).map(|g| cpms.iter().map(|v| v[g]).sum::<f64>() / n as f64).collect();
                let sd: Vec<f64> = (0..ng)
                    .map(|g| if n < 2 { 0.0 } else { (cpms.iter().map(|v| (v[g] - mean[g]).powi(2)).sum::<f64>() / (n - 1) as f64).sqrt() })
                    .collect();
                let cells: f64 = r.cells[t].iter().filter(|c| c.is_finite()).sum();
                let per: Vec<f64> = r.umi[t].iter().zip(&r.cells[t]).filter(|(u, c)| c.is_finite() && **c > 0.0 && **u > 0.0).map(|(u, c)| u / c).collect();
                let umi_per_cell = if per.is_empty() { f64::NAN } else { per.iter().sum::<f64>() / per.len() as f64 };
                types.push(RefType { name: r.types[t].clone(), condition: cond.clone(), donors: n, cells, umi_per_cell, mean, sd });
            }
        }
        if types.is_empty() {
            bail!("no cell type in {:?}", conds.iter().map(|c| &c.1).collect::<Vec<_>>());
        }
        // genes expressed somewhere
        let keep: Vec<usize> = (0..gene_id.len()).filter(|&g| types.iter().any(|t| t.mean[g] > 0.0 && t.mean[g] >= min_cpm)).collect();
        let pick = |v: &[f64]| -> Vec<f64> { keep.iter().map(|&g| v[g]).collect() };
        for t in types.iter_mut() {
            t.mean = pick(&t.mean);
            t.sd = pick(&t.sd);
        }
        Ok(RefBin {
            name: name.into(),
            species: species.into(),
            source: source.into(),
            intron: keep.iter().map(|&g| introns.and_then(|m| m.get(gene_id[g].split('.').next().unwrap_or(&gene_id[g])).copied()).unwrap_or(f64::NAN)).collect(),
            gene_id: keep.iter().map(|&g| gene_id[g].clone()).collect(),
            symbol: keep.iter().map(|&g| symbol[g].clone()).collect(),
            types,
        })
    }

    pub fn write(&self, path: &Path) -> Result<()> {
        let mut e = Enc::new();
        e.str(&self.name).str(&self.species).str(&self.source).str(&self.gene_id.join("\n")).str(&self.symbol.join("\n"));
        e.f32s(&f32s(&self.intron)).u64(self.types.len() as u64);
        for t in &self.types {
            e.str(&t.name).str(&t.condition).u64(t.donors as u64).f64(t.cells).f64(t.umi_per_cell);
            e.f32s(&f32s(&t.mean)).f32s(&f32s(&t.sd));
        }
        let mut out = MAGIC.to_vec();
        out.extend(e.into_bytes());
        std::fs::write(path, out).with_context(|| format!("write {}", path.display()))
    }

    pub fn read(path: &Path) -> Result<RefBin> {
        let b = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
        let v5 = b.len() >= 8 && &b[..8] == MAGIC;
        if !v5 && (b.len() < 8 || &b[..8] != MAGIC4) {
            bail!("{}: not a he_decon reference (.hdref)", path.display());
        }
        let mut d = Dec::new(&b[8..]);
        let name = d.str()?;
        let species = d.str()?;
        let source = d.str()?;
        let gene_id: Vec<String> = d.str()?.split('\n').map(String::from).collect();
        let symbol: Vec<String> = d.str()?.split('\n').map(String::from).collect();
        let intron = if v5 { f64s(d.f32s()?) } else { vec![f64::NAN; gene_id.len()] };
        let n = d.u64()? as usize;
        let mut types = Vec::with_capacity(n);
        for _ in 0..n {
            let name = d.str()?;
            let condition = d.str()?;
            let donors = d.u64()? as usize;
            let cells = d.f64()?;
            let umi_per_cell = d.f64()?;
            let mean = f64s(d.f32s()?);
            let sd = f64s(d.f32s()?);
            if mean.len() != gene_id.len() || sd.len() != gene_id.len() {
                return Err(anyhow!("{}: type {name}: {} values for {} genes", path.display(), mean.len(), gene_id.len()));
            }
            types.push(RefType { name, condition, donors, cells, umi_per_cell, mean, sd });
        }
        Ok(RefBin { name, species, source, gene_id, symbol, intron, types })
    }

    pub fn conditions(&self) -> Vec<String> {
        let mut c: Vec<String> = Vec::new();
        for t in &self.types {
            if !c.contains(&t.condition) {
                c.push(t.condition.clone());
            }
        }
        c
    }

    /// A summary: conditions, types with donors and nuclei.
    pub fn info(&self) -> String {
        let nl = self.intron.iter().filter(|x| x.is_finite()).count();
        let mut s = format!("{} ({}), {} genes ({nl} with an intron length)\n{}\n", self.name, self.species, self.gene_id.len(), self.source);
        for c in self.conditions() {
            s.push_str(&format!("condition {c}:\n"));
            for t in self.types.iter().filter(|t| t.condition == c) {
                s.push_str(&format!("  {:<32} donors {:>3}  nuclei {:>8.0}  UMI/nucleus {:>7.0}\n", t.name, t.donors, t.cells, t.umi_per_cell));
            }
        }
        s
    }

    /// The reference of one condition (`None`: the only one, else `normal`), as the methods read it.
    pub fn reference(&self, cond: Option<&str>, types: &[String]) -> Result<Reference> {
        let conds = self.conditions();
        let c = match cond {
            Some(c) => {
                if !conds.iter().any(|x| x == c) {
                    bail!("{}: no condition {c} (conditions: {})", self.name, conds.join(", "));
                }
                c.to_string()
            }
            None if conds.len() == 1 => conds[0].clone(),
            None if conds.iter().any(|x| x == "normal") => "normal".into(),
            None => bail!("{}: choose a condition with --ref-cond ({})", self.name, conds.join(", ")),
        };
        let mut sel: Vec<&RefType> = self.types.iter().filter(|t| t.condition == c).collect();
        if !types.is_empty() {
            let miss: Vec<&String> = types.iter().filter(|n| !sel.iter().any(|t| &&t.name == n)).collect();
            if !miss.is_empty() {
                bail!("{}: condition {c} has no cell type {:?}", self.name, miss);
            }
            sel = types.iter().map(|n| *sel.iter().find(|t| &t.name == n).unwrap()).collect();
        }
        if sel.len() < 2 {
            bail!("{}: condition {c} has fewer than two cell types", self.name);
        }
        Ok(Reference {
            gene_id: self.gene_id.clone(),
            symbol: self.symbol.clone(),
            types: sel.iter().map(|t| t.name.clone()).collect(),
            samples: sel.iter().map(|t| vec![t.mean.clone()]).collect(),
            cells: sel.iter().map(|t| vec![t.cells]).collect(),
            umi: sel.iter().map(|_| vec![1e6]).collect(),
            intron: self.intron.clone(),
            summary: Some(crate::io::RefSummary {
                var: sel.iter().map(|t| t.sd.iter().map(|s| s * s).collect()).collect(),
                donors: sel.iter().map(|t| t.donors).collect(),
                cell_size: sel.iter().map(|t| t.umi_per_cell).collect(),
                condition: c,
            }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_round_trip_float32() {
        let v = [0.0, 0.5, 3.141_592_7, 120.25, 5e4, 9e5, 1e-7];
        let mut e = Enc::new();
        e.f32s(&f32s(&v));
        let b = e.into_bytes();
        let back = f64s(Dec::new(&b).f32s().unwrap());
        for (x, y) in v.iter().zip(back) {
            assert_eq!(*x as f32, y as f32);
        }
    }
}
