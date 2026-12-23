//! The raw counts of an AnnData file (`.h5ad`, cells x genes) as a [`Matrix`]: `layers/counts`, else `raw/X`, else `X`, the
//! first that is sparse (CSR or CSC) and holds only integers.
use crate::tenx::{check, Matrix};
use crate::H5;
use anyhow::{anyhow, bail, Context, Result};
use std::path::Path;

/// var columns with gene symbols / with ids (scanpy keeps the ids there when the index holds the symbols)
const SYMBOLS: [&str; 5] = ["feature_name", "gene_symbols", "gene_symbol", "gene_name", "gene_names"];
const IDS: [&str; 2] = ["gene_ids", "gene_id"];

/// Read the counts of an `.h5ad` file.
pub fn read(path: &Path) -> Result<Matrix> {
    let h = H5::open(path)?;
    let mut why = Vec::new();
    for (x, var) in [("layers/counts", "var"), ("raw/X", "raw/var"), ("X", "var")] {
        if !h.has(x)? {
            continue;
        }
        let by_cell = match h.attr(x, "encoding-type")?.or(h.attr(x, "h5sparse_format")?).map(|a| a.strs()).transpose()?.unwrap_or_default().first().map(String::as_str) {
            Some("csr_matrix" | "csr") => true,
            Some("csc_matrix" | "csc") => false,
            _ => {
                why.push(format!("{x} is not a sparse matrix"));
                continue;
            }
        };
        let data = h.read(&format!("{x}/data"))?.floats()?;
        if let Some(v) = data.iter().find(|v| v.fract() != 0.0 || **v < 0.0) {
            why.push(format!("{x} holds {v}, not counts"));
            continue;
        }
        let indptr: Vec<usize> = h.read(&format!("{x}/indptr"))?.ints()?.into_iter().map(|v| v as usize).collect();
        let indices: Vec<u32> = h.read(&format!("{x}/indices"))?.ints()?.into_iter().map(|v| v as u32).collect();
        let barcodes = index(&h, "obs")?;
        let names = index(&h, var)?;
        let (indptr, indices, data) = if by_cell { (indptr, indices, data) } else { transpose(&indptr, &indices, &data, names.len(), barcodes.len()).with_context(|| format!("{}: {x}", path.display()))? };
        let ids = first(&h, var, &IDS)?.unwrap_or_else(|| names.clone());
        let mut symbols = first(&h, var, &SYMBOLS)?.unwrap_or(names);
        // a missing symbol: the id
        symbols.iter_mut().zip(&ids).filter(|(s, _)| s.is_empty()).for_each(|(s, id)| s.clone_from(id));
        let types = first(&h, var, &["feature_types"])?.unwrap_or_else(|| vec!["Gene Expression".into(); ids.len()]);
        let m = Matrix { barcodes, feature_id: ids, feature_name: symbols, feature_type: types, indptr, indices, data };
        check(&m).with_context(|| format!("{}: {x}", path.display()))?;
        return Ok(m);
    }
    if why.is_empty() {
        bail!("{}: not an .h5ad file (no layers/counts, raw/X or X)", path.display());
    }
    bail!("{}: no raw counts: {}", path.display(), why.join("; "))
}

/// The row names of a data frame.
fn index(h: &H5, frame: &str) -> Result<Vec<String>> {
    let name = match h.attr(frame, "_index")? {
        Some(a) => a.strs()?.into_iter().next(),
        None => None,
    };
    for n in name.iter().map(String::as_str).chain(["_index", "index"]) {
        if let Some(v) = column(h, frame, n)? {
            return Ok(v);
        }
    }
    bail!("{}: {frame} has no index", h.path.display())
}

fn first(h: &H5, frame: &str, names: &[&str]) -> Result<Option<Vec<String>>> {
    for n in names {
        if let Some(v) = column(h, frame, n)? {
            return Ok(Some(v));
        }
    }
    Ok(None)
}

/// A string column in any of AnnData's encodings; missing values are "".
fn column(h: &H5, frame: &str, name: &str) -> Result<Option<Vec<String>>> {
    let p = format!("{frame}/{name}");
    if !h.has(&p)? {
        return Ok(None);
    }
    let pick = |codes: Vec<i64>, cats: Vec<String>| codes.into_iter().map(|c| usize::try_from(c).ok().and_then(|c| cats.get(c)).cloned().unwrap_or_default()).collect();
    if h.has(&format!("{p}/codes"))? {
        let cats = column(h, &p, "categories")?.ok_or_else(|| anyhow!("{}: {p} has no categories", h.path.display()))?;
        return Ok(Some(pick(h.read(&format!("{p}/codes"))?.ints()?, cats)));
    }
    if h.has(&format!("{p}/values"))? {
        let mut v = h.read(&format!("{p}/values"))?.strs()?;
        if h.has(&format!("{p}/mask"))? {
            v.iter_mut().zip(h.read(&format!("{p}/mask"))?.ints()?).filter(|(_, m)| *m != 0).for_each(|(s, _)| s.clear());
        }
        return Ok(Some(v));
    }
    let v = h.read(&p)?;
    // AnnData 0.7: codes in the column, categories beside
    let old = format!("{frame}/__categories");
    if h.has(&format!("{old}/{name}"))? {
        let cats = column(h, &old, name)?.unwrap_or_default();
        return Ok(Some(pick(v.ints()?, cats)));
    }
    v.strs().map(Some).with_context(|| format!("{}: {p}", h.path.display()))
}

/// By gene -> by cell.
fn transpose(ptr: &[usize], cells: &[u32], data: &[f64], genes: usize, n: usize) -> Result<(Vec<usize>, Vec<u32>, Vec<f64>)> {
    if ptr.len() != genes + 1 || ptr[genes] != data.len() || cells.len() != data.len() || ptr.windows(2).any(|w| w[0] > w[1]) || cells.iter().any(|&c| c as usize >= n) {
        bail!("inconsistent sparse matrix ({genes} genes x {n} cells, indptr {}, indices {}, data {})", ptr.len(), cells.len(), data.len());
    }
    let mut indptr = vec![0usize; n + 1];
    cells.iter().for_each(|&c| indptr[c as usize + 1] += 1);
    (0..n).for_each(|c| indptr[c + 1] += indptr[c]);
    let mut next = indptr.clone();
    let (mut indices, mut out) = (vec![0u32; data.len()], vec![0f64; data.len()]);
    for g in 0..genes {
        for k in ptr[g]..ptr[g + 1] {
            let at = &mut next[cells[k] as usize];
            indices[*at] = g as u32;
            out[*at] = data[k];
            *at += 1;
        }
    }
    Ok((indptr, indices, out))
}
