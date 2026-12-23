//! The 10x feature-barcode matrix (`filtered_feature_bc_matrix.h5`, `raw_feature_bc_matrix.h5`): Cell Ranger >= 3 /
//! Space Ranger (`matrix/` with `features/{id,name,feature_type}`) and Cell Ranger 2 (`<genome>/` with `genes`,
//! `gene_names`). Counts are stored by barcode (CSC: `indptr` over barcodes, `indices` = feature rows).
use crate::write::{Col, H5Out, Type};
use crate::H5;
use anyhow::{bail, Context, Result};
use std::path::Path;

/// A 10x matrix, sparse by barcode.
#[derive(Clone, Debug, Default)]
pub struct Matrix {
    pub barcodes: Vec<String>,
    pub feature_id: Vec<String>,
    pub feature_name: Vec<String>,
    /// "Gene Expression", "Antibody Capture", ... (all "Gene Expression" in the Cell Ranger 2 layout)
    pub feature_type: Vec<String>,
    /// barcode b holds entries indptr[b]..indptr[b+1]
    pub indptr: Vec<usize>,
    /// feature row of each entry
    pub indices: Vec<u32>,
    pub data: Vec<f64>,
}

impl Matrix {
    /// The (feature, count) entries of barcode `b`.
    pub fn column(&self, b: usize) -> impl Iterator<Item = (usize, f64)> + '_ {
        let (s, e) = (self.indptr[b], self.indptr[b + 1]);
        self.indices[s..e].iter().zip(&self.data[s..e]).map(|(&i, &v)| (i as usize, v))
    }
}

/// Read a 10x `.h5` matrix.
pub fn read(path: &Path) -> Result<Matrix> {
    let h = H5::open(path)?;
    let (g, ids, names, types) = if h.exists("matrix") {
        let ids = h.read("matrix/features/id")?.strs()?;
        let names = h.read("matrix/features/name")?.strs()?;
        let types = if h.exists("matrix/features/feature_type") { h.read("matrix/features/feature_type")?.strs()? } else { vec!["Gene Expression".into(); ids.len()] };
        ("matrix".to_string(), ids, names, types)
    } else {
        let groups = h.list("")?;
        let Some(g) = groups.into_iter().find(|g| h.exists(&format!("{g}/genes"))) else { bail!("{}: not a 10x matrix (no matrix/ group)", path.display()) };
        let ids = h.read(&format!("{g}/genes"))?.strs()?;
        let names = h.read(&format!("{g}/gene_names"))?.strs()?;
        let n = ids.len();
        (g, ids, names, vec!["Gene Expression".into(); n])
    };
    let barcodes = h.read(&format!("{g}/barcodes"))?.strs()?;
    let shape = h.read(&format!("{g}/shape"))?.ints()?;
    let indptr: Vec<usize> = h.read(&format!("{g}/indptr"))?.ints()?.into_iter().map(|x| x as usize).collect();
    let indices: Vec<u32> = h.read(&format!("{g}/indices"))?.ints()?.into_iter().map(|x| x as u32).collect();
    let data = h.read(&format!("{g}/data"))?.floats()?;
    if shape.len() != 2 || shape[0] as usize != ids.len() || shape[1] as usize != barcodes.len() {
        bail!("{}: shape {:?} vs {} features x {} barcodes", path.display(), shape, ids.len(), barcodes.len());
    }
    let m = Matrix { barcodes, feature_id: ids, feature_name: names, feature_type: types, indptr, indices, data };
    check(&m).with_context(|| path.display().to_string())?;
    Ok(m)
}

/// Whether the parts of a matrix fit each other.
pub(crate) fn check(m: &Matrix) -> Result<()> {
    let (nb, nf, n) = (m.barcodes.len(), m.feature_id.len(), m.data.len());
    if m.indptr.len() != nb + 1 || m.indptr[0] != 0 || m.indptr[nb] != n || m.indices.len() != n || m.indptr.windows(2).any(|w| w[0] > w[1]) {
        bail!("inconsistent sparse matrix ({nb} barcodes, indptr {}, indices {}, data {n})", m.indptr.len(), m.indices.len());
    }
    if m.feature_name.len() != nf || m.feature_type.len() != nf {
        bail!("{nf} feature ids, {} names, {} types", m.feature_name.len(), m.feature_type.len());
    }
    if m.indices.iter().any(|&i| i as usize >= nf) {
        bail!("a feature index beyond {nf} features");
    }
    Ok(())
}

/// Write the Cell Ranger >= 3 layout (scanpy `read_10x_h5`, Seurat `Read10X_h5`); the counts must be integers.
pub fn write(path: &Path, m: &Matrix, genome: &str) -> Result<()> {
    check(m).with_context(|| path.display().to_string())?;
    if let Some(v) = m.data.iter().find(|v| v.fract() != 0.0 || v.abs() > i32::MAX as f64) {
        bail!("{}: {v} is not a 32-bit integer count", path.display());
    }
    let mut o = H5Out::create(path)?;
    o.attr("filetype", "matrix");
    o.put("matrix/barcodes", Col::Str(&m.barcodes))?;
    let long = Type::Int { size: 8, signed: true };
    o.put_with("matrix/data", Type::Int { size: 4, signed: true }, m.data.len(), |r, b| m.data[r].iter().for_each(|&x| b.extend_from_slice(&(x as i32).to_le_bytes())))?;
    o.put_with("matrix/indices", long, m.indices.len(), |r, b| m.indices[r].iter().for_each(|&x| b.extend_from_slice(&(x as i64).to_le_bytes())))?;
    o.put_with("matrix/indptr", long, m.indptr.len(), |r, b| m.indptr[r].iter().for_each(|&x| b.extend_from_slice(&(x as i64).to_le_bytes())))?;
    o.put("matrix/shape", Col::I32(&[m.feature_id.len() as i32, m.barcodes.len() as i32]))?;
    o.put("matrix/features/_all_tag_keys", Col::Str(&["genome".into()]))?;
    o.put("matrix/features/feature_type", Col::Str(&m.feature_type))?;
    o.put("matrix/features/genome", Col::Str(&vec![genome.to_string(); m.feature_id.len()]))?;
    o.put("matrix/features/id", Col::Str(&m.feature_id))?;
    o.put("matrix/features/name", Col::Str(&m.feature_name))?;
    o.finish()
}
