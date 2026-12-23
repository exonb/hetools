//! The tables: a gene x column count matrix (CSV or TSV: gene id, optional gene symbol, numeric columns), the bulk counts
//! (`counts.csv` of the deg route: gene_id, gene_symbol, one column per sample) and the single-cell reference: a folder of
//! `<type>/pseudobulk.csv` (mkdeg: one column per sample) or one table with a column per cell type.
use anyhow::{bail, Context, Result};
use std::fs;
use std::path::Path;

/// A gene x column count matrix; `data[c][g]`.
#[derive(Clone, Debug, Default)]
pub struct Table {
    pub gene_id: Vec<String>,
    pub symbol: Vec<String>,
    pub cols: Vec<String>,
    pub data: Vec<Vec<f64>>,
}

/// Split one line on `sep`, with double-quoted fields ("" inside a quoted field = one quote).
fn split(line: &str, sep: char) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut q = false;
    let mut it = line.chars().peekable();
    while let Some(c) = it.next() {
        if q {
            if c == '"' {
                if it.peek() == Some(&'"') {
                    cur.push('"');
                    it.next();
                } else {
                    q = false;
                }
            } else {
                cur.push(c);
            }
        } else if c == '"' {
            q = true;
        } else if c == sep {
            out.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    out.push(cur);
    out
}

fn is_id(h: &str) -> bool {
    matches!(h.to_ascii_lowercase().as_str(), "gene_id" | "geneid" | "id" | "ensembl" | "ensembl_id" | "gene")
}

fn is_symbol(h: &str) -> bool {
    matches!(h.to_ascii_lowercase().as_str(), "gene_symbol" | "symbol" | "gene_name" | "name" | "gene")
}

/// Read a count table. The first column is the gene id; a second text column named like a symbol (gene, gene_symbol,
/// symbol, gene_name) is the symbol, else the symbol is the id. Every other column must be numeric (empty / NA = 0).
pub fn read_table(path: &Path) -> Result<Table> {
    let txt = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let mut lines = txt.lines().filter(|l| !l.trim().is_empty());
    let head = lines.next().with_context(|| format!("{}: empty", path.display()))?;
    let sep = if head.contains('\t') { '\t' } else { ',' };
    let h = split(head.trim_end_matches('\r'), sep);
    if h.len() < 2 || !is_id(&h[0]) && h[0].parse::<f64>().is_ok() {
        bail!("{}: the first column must be the gene id (header {:?})", path.display(), h.first());
    }
    let first = if h.len() > 2 && is_symbol(&h[1]) { 2 } else { 1 };
    let mut t = Table { cols: h[first..].to_vec(), data: vec![Vec::new(); h.len() - first], ..Default::default() };
    for (ln, l) in lines.enumerate() {
        let f = split(l.trim_end_matches('\r'), sep);
        if f.len() != h.len() {
            bail!("{} line {}: {} fields, the header has {}", path.display(), ln + 2, f.len(), h.len());
        }
        t.gene_id.push(f[0].clone());
        t.symbol.push(if first == 2 { f[1].clone() } else { f[0].clone() });
        for (c, v) in f[first..].iter().enumerate() {
            let v = v.trim();
            let x = if v.is_empty() || v.eq_ignore_ascii_case("na") { 0.0 } else { v.parse::<f64>().with_context(|| format!("{} line {}: {v:?} is not a number", path.display(), ln + 2))? };
            t.data[c].push(x);
        }
    }
    Ok(t)
}

/// The single-cell reference: per cell type, the pseudobulk counts of each reference sample (one column per sample;
/// a plain type table has one column per type).
#[derive(Clone, Debug, Default)]
pub struct Reference {
    pub gene_id: Vec<String>,
    pub symbol: Vec<String>,
    pub types: Vec<String>,
    /// per type: per sample, the counts of every gene
    pub samples: Vec<Vec<Vec<f64>>>,
    /// per type: per sample, the cells pooled (NaN when unknown: a plain type table)
    pub cells: Vec<Vec<f64>>,
    /// per type: per sample, the library size (all genes of the sample's pseudobulk)
    pub umi: Vec<Vec<f64>>,
    /// a built-in reference (`.hdref`) holds one mean profile per type (in `samples`, CPM) and these summaries
    pub summary: Option<RefSummary>,
    /// intron length per gene (bp; NaN unknown), from the `.hdref` or a GTF: the covariate of the protocol bias
    pub intron: Vec<f64>,
}

impl Reference {
    /// Fill the intron lengths from a GTF's (by gene id without version).
    pub fn set_introns(&mut self, by_id: &std::collections::HashMap<String, f64>) {
        self.intron = self.gene_id.iter().map(|g| by_id.get(g.split('.').next().unwrap_or(g)).copied().unwrap_or(f64::NAN)).collect();
    }
}

/// What a built-in reference keeps of its donors.
#[derive(Clone, Debug, Default)]
pub struct RefSummary {
    /// per type: the variance of the CPM between donors, every gene
    pub var: Vec<Vec<f64>>,
    pub donors: Vec<usize>,
    /// per type: mean library size per nucleus
    pub cell_size: Vec<f64>,
    pub condition: String,
}

/// mkdeg's `samples.csv` beside a `pseudobulk.csv`: cells and UMI of each pseudobulk column
fn read_cells(dir: &Path, cols: &[String]) -> (Vec<f64>, Vec<f64>) {
    let mut cells = vec![f64::NAN; cols.len()];
    let mut umi = vec![f64::NAN; cols.len()];
    let Ok(txt) = fs::read_to_string(dir.join("samples.csv")) else { return (cells, umi) };
    let mut lines = txt.lines();
    let Some(h) = lines.next() else { return (cells, umi) };
    let h = split(h, ',');
    let at = |n: &str| h.iter().position(|x| x == n);
    let (Some(is), Some(ic), Some(iu)) = (at("sample"), at("cells"), at("umi")) else { return (cells, umi) };
    for l in lines {
        let f = split(l, ',');
        if let Some(c) = f.get(is).and_then(|s| cols.iter().position(|x| x == s)) {
            cells[c] = f.get(ic).and_then(|v| v.parse().ok()).unwrap_or(f64::NAN);
            umi[c] = f.get(iu).and_then(|v| v.parse().ok()).unwrap_or(f64::NAN);
        }
    }
    (cells, umi)
}

impl Reference {
    /// summed counts of a type over its samples
    pub fn profile(&self, t: usize) -> Vec<f64> {
        let mut v = vec![0.0; self.gene_id.len()];
        for s in &self.samples[t] {
            for (a, b) in v.iter_mut().zip(s) {
                *a += b;
            }
        }
        v
    }
}

/// Read a reference: a built-in `.hdref` (its condition `cond`, default the only one or `normal`), a folder of
/// `<type>/pseudobulk.csv` (mkdeg's output; types `unassigned` / `Other` and folders without the table are skipped), or one
/// table whose columns are the cell types. `types` keeps only these (in order).
pub fn read_reference(path: &Path, types: &[String], cond: Option<&str>) -> Result<Reference> {
    if path.extension().is_some_and(|e| e == "hdref") {
        return crate::refbin::RefBin::read(path)?.reference(cond, types);
    }
    if cond.is_some() {
        bail!("{}: a condition is only chosen in a built-in reference (.hdref)", path.display());
    }
    let mut r = Reference::default();
    if path.is_dir() {
        let mut dirs: Vec<_> = fs::read_dir(path)?.flatten().filter(|e| e.path().join("pseudobulk.csv").is_file()).collect();
        dirs.sort_by_key(|e| e.file_name());
        let mut index: Option<std::collections::HashMap<String, usize>> = None;
        for e in dirs {
            let name = e.file_name().to_string_lossy().into_owned();
            if matches!(name.as_str(), "unassigned" | "Other") || !types.is_empty() && !types.contains(&name) {
                continue;
            }
            let t = read_table(&e.path().join("pseudobulk.csv"))?;
            if t.cols.is_empty() {
                continue;
            }
            // align on the first type's genes (mkdeg writes every type with the same genes)
            let ix = index.get_or_insert_with(|| {
                r.gene_id = t.gene_id.clone();
                r.symbol = t.symbol.clone();
                r.gene_id.iter().enumerate().map(|(i, g)| (g.clone(), i)).collect()
            });
            let mut cols = vec![vec![0.0; r.gene_id.len()]; t.cols.len()];
            for (g, id) in t.gene_id.iter().enumerate() {
                if let Some(&i) = ix.get(id) {
                    for (c, col) in cols.iter_mut().enumerate() {
                        col[i] = t.data[c][g];
                    }
                }
            }
            let (cells, mut umi) = read_cells(&e.path(), &t.cols);
            for (u, col) in umi.iter_mut().zip(&cols) {
                if !u.is_finite() {
                    *u = col.iter().sum();
                }
            }
            r.types.push(name);
            r.samples.push(cols);
            r.cells.push(cells);
            r.umi.push(umi);
        }
    } else {
        let t = read_table(path)?;
        r.gene_id = t.gene_id;
        r.symbol = t.symbol;
        for (c, name) in t.cols.into_iter().enumerate() {
            if types.is_empty() || types.contains(&name) {
                r.types.push(name);
                r.umi.push(vec![t.data[c].iter().sum()]);
                r.cells.push(vec![f64::NAN]);
                r.samples.push(vec![t.data[c].clone()]);
            }
        }
    }
    if r.types.len() < 2 {
        bail!("{}: the reference needs at least two cell types, found {:?}", path.display(), r.types);
    }
    if !types.is_empty() {
        let miss: Vec<&String> = types.iter().filter(|t| !r.types.contains(t)).collect();
        if !miss.is_empty() {
            bail!("{}: no cell type {:?} (types: {:?})", path.display(), miss, r.types);
        }
        // the order asked for
        let idx: Vec<usize> = types.iter().map(|t| r.types.iter().position(|x| x == t).unwrap()).collect();
        fn pick<T: Clone>(v: &[T], idx: &[usize]) -> Vec<T> {
            idx.iter().map(|&i| v[i].clone()).collect()
        }
        r.types = pick(&r.types, &idx);
        r.samples = pick(&r.samples, &idx);
        r.cells = pick(&r.cells, &idx);
        r.umi = pick(&r.umi, &idx);
    }
    Ok(r)
}

/// A text file, gzip-compressed when it ends in `.gz`.
fn read_text(path: &Path) -> Result<String> {
    let b = fs::read(path).with_context(|| format!("read {}", path.display()))?;
    if path.extension().is_some_and(|e| e == "gz") {
        let b = he_zip::gunzip(&b).with_context(|| format!("gunzip {}", path.display()))?;
        String::from_utf8(b).with_context(|| format!("{}: not UTF-8", path.display()))
    } else {
        String::from_utf8(b).with_context(|| format!("{}: not UTF-8", path.display()))
    }
}

/// `dir/<name>` or `dir/<name>.gz`, whichever exists.
fn find_gz(dir: &Path, name: &str) -> Option<std::path::PathBuf> {
    [dir.join(name), dir.join(format!("{name}.gz"))].into_iter().find(|p| p.is_file())
}

/// A 10x matrix folder (`matrix.mtx`, `features.tsv` or `genes.tsv`, `barcodes.tsv`, plain or `.gz`): every barcode
/// (a spot or a cell) becomes a column. Only "Gene Expression" features when the features name their type.
pub fn read_10x(dir: &Path) -> Result<Table> {
    let mtx = find_gz(dir, "matrix.mtx").with_context(|| format!("{}: no matrix.mtx", dir.display()))?;
    let feat = find_gz(dir, "features.tsv").or_else(|| find_gz(dir, "genes.tsv")).with_context(|| format!("{}: no features.tsv", dir.display()))?;
    let bc = find_gz(dir, "barcodes.tsv").with_context(|| format!("{}: no barcodes.tsv", dir.display()))?;
    let feats: Vec<Vec<String>> = read_text(&feat)?.lines().filter(|l| !l.is_empty()).map(|l| l.split('\t').map(String::from).collect()).collect();
    let cols: Vec<String> = read_text(&bc)?.lines().filter(|l| !l.is_empty()).map(String::from).collect();
    let keep: Vec<Option<usize>> = {
        let mut n = 0;
        feats
            .iter()
            .map(|f| {
                if f.get(2).is_some_and(|t| t != "Gene Expression") {
                    None
                } else {
                    n += 1;
                    Some(n - 1)
                }
            })
            .collect()
    };
    let ng = keep.iter().flatten().count();
    let mut t = Table { cols, data: vec![], ..Default::default() };
    for (f, k) in feats.iter().zip(&keep) {
        if k.is_some() {
            t.gene_id.push(f[0].clone());
            t.symbol.push(f.get(1).cloned().unwrap_or_else(|| f[0].clone()));
        }
    }
    t.data = vec![vec![0.0; ng]; t.cols.len()];
    let txt = read_text(&mtx)?;
    let mut lines = txt.lines().filter(|l| !l.starts_with('%'));
    let size: Vec<usize> = lines.next().unwrap_or("").split_whitespace().filter_map(|x| x.parse().ok()).collect();
    if size.len() != 3 || size[0] != feats.len() || size[1] != t.cols.len() {
        bail!("{}: size line {:?} does not match {} features x {} barcodes", mtx.display(), size, feats.len(), t.cols.len());
    }
    for l in lines {
        let mut it = l.split_whitespace();
        let (Some(i), Some(j), Some(v)) = (it.next(), it.next(), it.next()) else { continue };
        let (i, j): (usize, usize) = (i.parse()?, j.parse()?);
        if let Some(g) = keep.get(i - 1).copied().flatten() {
            t.data[j - 1][g] = v.parse::<f64>()?;
        }
    }
    Ok(t)
}

/// A 10x `.h5` matrix (he_h5): every barcode (spot / cell) a column, "Gene Expression" features only.
pub fn read_10x_h5(path: &Path) -> Result<Table> {
    let m = he_h5::tenx::read(path)?;
    let mut row = vec![None; m.feature_id.len()];
    let mut t = Table { cols: m.barcodes.clone(), ..Default::default() };
    for (i, ty) in m.feature_type.iter().enumerate() {
        if ty == "Gene Expression" {
            row[i] = Some(t.gene_id.len());
            t.gene_id.push(m.feature_id[i].clone());
            t.symbol.push(m.feature_name[i].clone());
        }
    }
    let ng = t.gene_id.len();
    t.data = (0..m.barcodes.len())
        .map(|b| {
            let mut v = vec![0.0; ng];
            for (i, x) in m.column(b) {
                if let Some(g) = row[i] {
                    v[g] = x;
                }
            }
            v
        })
        .collect();
    Ok(t)
}

/// The bulk counts: a `counts.csv` table, a 10x matrix (`.h5`, or a folder with `matrix.mtx`; spots / cells as samples),
/// or a result folder holding `deg/counts.csv` (or `counts.csv`).
pub fn read_bulk(path: &Path) -> Result<Table> {
    if path.extension().is_some_and(|e| e == "h5") {
        return read_10x_h5(path);
    }
    if path.is_dir() && find_gz(path, "matrix.mtx").is_some() {
        return read_10x(path);
    }
    let f = if path.is_dir() {
        [path.join("deg").join("counts.csv"), path.join("counts.csv")].into_iter().find(|p| p.is_file()).with_context(|| format!("{}: no deg/counts.csv", path.display()))?
    } else {
        path.to_path_buf()
    };
    read_table(&f)
}

/// A list of gene ids or symbols, one per line (blank lines and `#` comments skipped).
pub fn read_list(path: &Path) -> Result<Vec<String>> {
    Ok(fs::read_to_string(path)
        .with_context(|| format!("read {}", path.display()))?
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(String::from)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::split;

    #[test]
    fn splits_quoted_fields() {
        assert_eq!(split(r#"a,"b,c","d""e",1"#, ','), vec!["a", "b,c", "d\"e", "1"]);
    }
}
