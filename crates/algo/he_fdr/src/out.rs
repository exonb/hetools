//! The tables of the curves and of the region labels as columns. A program files them in its own binary store (a [`Sink`] writing
//! [`Table::hvb`]); text is made only where a table leaves as a file ([`Files`], [`Table::csv`]).
use crate::curve::{Curve, CurveRow};
use anyhow::Result;
use std::path::Path;

/// A column of a table.
pub enum Col {
    /// numbers (NaN: missing)
    Num(Vec<f64>),
    /// integers
    Int(Vec<i64>),
    /// yes / no
    Flag(Vec<bool>),
    /// text (a dictionary in a binary store)
    Str(Vec<String>),
    /// a list of integers per row: row i = `v[off[i]..off[i + 1]]`
    List { off: Vec<u32>, v: Vec<i64> },
}

/// A table: named columns of one length.
#[derive(Default)]
pub struct Table {
    pub cols: Vec<(String, Col)>,
}

impl Table {
    pub fn num(&mut self, name: impl Into<String>, v: Vec<f64>) -> &mut Self {
        self.cols.push((name.into(), Col::Num(v)));
        self
    }
    pub fn int(&mut self, name: impl Into<String>, v: Vec<i64>) -> &mut Self {
        self.cols.push((name.into(), Col::Int(v)));
        self
    }
    pub fn flag(&mut self, name: impl Into<String>, v: Vec<bool>) -> &mut Self {
        self.cols.push((name.into(), Col::Flag(v)));
        self
    }
    pub fn str(&mut self, name: impl Into<String>, v: Vec<String>) -> &mut Self {
        self.cols.push((name.into(), Col::Str(v)));
        self
    }
    pub fn list(&mut self, name: impl Into<String>, off: Vec<u32>, v: Vec<i64>) -> &mut Self {
        self.cols.push((name.into(), Col::List { off, v }));
        self
    }

    /// the columns into a table writer of a binary store
    pub fn hvb(&self, w: &mut he_hvb::TableWriter<'_>) -> he_hvb::Result<()> {
        for (n, c) in &self.cols {
            match c {
                Col::Num(v) => w.num(n, v)?.na("NA"),
                Col::Int(v) => w.int(n, v)?,
                Col::Flag(v) => w.bool(n, v)?,
                Col::Str(v) => w.strs(n, v)?,
                Col::List { off, v } => w.csr(n, off, v)?,
            };
        }
        Ok(())
    }

    /// The text of the table: comma separated, a missing number as `NA`, a list joined by `;`.
    pub fn csv(&self) -> String {
        use std::fmt::Write;
        let n = self.cols.first().map_or(0, |(_, c)| match c {
            Col::Num(v) => v.len(),
            Col::Int(v) => v.len(),
            Col::Flag(v) => v.len(),
            Col::Str(v) => v.len(),
            Col::List { off, .. } => off.len().saturating_sub(1),
        });
        let mut s = String::with_capacity(64 * (n + 1));
        s.push_str(&self.cols.iter().map(|c| quote(&c.0)).collect::<Vec<_>>().join(","));
        s.push('\n');
        for i in 0..n {
            for (k, (_, c)) in self.cols.iter().enumerate() {
                if k > 0 {
                    s.push(',');
                }
                let _ = match c {
                    Col::Num(v) if v[i].is_finite() => write!(s, "{}", v[i]),
                    Col::Num(_) => write!(s, "NA"),
                    Col::Int(v) => write!(s, "{}", v[i]),
                    Col::Flag(v) => write!(s, "{}", v[i]),
                    Col::Str(v) => write!(s, "{}", quote(&v[i])),
                    Col::List { off, v } => write!(s, "{}", v[off[i] as usize..off[i + 1] as usize].iter().map(|x| x.to_string()).collect::<Vec<_>>().join(";")),
                };
            }
            s.push('\n');
        }
        s
    }
}

fn quote(x: &str) -> String {
    if x.contains([',', '"', '\n']) { format!("\"{}\"", x.replace('"', "\"\"")) } else { x.to_string() }
}

/// Where the tables of a contrast go (one sink per contrast folder): `name` = the table's name in it (`<label>`, `<label>_lfdr`,
/// `region_labels` ...).
pub trait Sink {
    fn table(&self, name: &str, t: &Table) -> Result<()>;
    /// The figure `name` of the curve `c`, whose rows are the table `<label>` (`name` = `<label>_curve`): a store keeps what the
    /// drawing needs besides the table ([`Figure`]) and draws it ([`crate::curve::svg`]) when it exports.
    fn figure(&self, name: &str, c: &Curve, title: &str) -> Result<()>;
}

/// What the figure of a curve needs besides the rows of its table (alpha, real_calls, fdr_est, fdr_hi).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Figure {
    pub n_perm: usize,
    pub n_available: usize,
    pub balanced: bool,
}

impl Figure {
    pub fn of(c: &Curve) -> Figure {
        Figure { n_perm: c.n_perm, n_available: c.n_available, balanced: c.balanced }
    }
    /// the figure of the table rows `rows` (alpha, real_calls, fdr_est, fdr_hi)
    pub fn svg(&self, rows: &[(f64, usize, f64, f64)], title: &str) -> String {
        let rows = rows.iter().map(|&(alpha, real_calls, fdr_est, fdr_hi)| CurveRow { alpha, real_calls, fdr_est, fdr_hi, ..Default::default() }).collect();
        crate::curve::svg(&Curve { rows, n_perm: self.n_perm, n_available: self.n_available, balanced: self.balanced, ..Default::default() }, title)
    }
}

/// The tables as files of a folder: `<name>.csv`, `<name>.svg` (drawn here).
pub struct Files<'a>(pub &'a Path);

impl Sink for Files<'_> {
    fn table(&self, name: &str, t: &Table) -> Result<()> {
        std::fs::create_dir_all(self.0)?;
        std::fs::write(self.0.join(format!("{name}.csv")), t.csv())?;
        Ok(())
    }
    fn figure(&self, name: &str, c: &Curve, title: &str) -> Result<()> {
        std::fs::create_dir_all(self.0)?;
        std::fs::write(self.0.join(format!("{name}.svg")), crate::curve::svg(c, title))?;
        Ok(())
    }
}
