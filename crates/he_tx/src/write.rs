//! The output tables (flat in the output folder, one set per contrast): `<contrast>.csv` (the model test), `<contrast>_low.csv`
//! (the low-sample reading), `<contrast>_deg.csv` (gene DEG). Values are formatted here only, row by row.
use crate::low::LowRun;
use crate::{unit_id, GeneDeg, Tx, Unit, UnitTest};
use std::io::{self, Write};

fn num(w: &mut impl Write, v: f64) -> io::Result<()> {
    if v.is_finite() {
        write!(w, "{}", v)
    } else {
        w.write_all(b"NA")
    }
}

fn regs(w: &mut impl Write, r: &[(u32, u32)]) -> io::Result<()> {
    for (k, (a, b)) in r.iter().enumerate() {
        write!(w, "{}{}-{}", if k > 0 { ";" } else { "" }, a, b)?;
    }
    Ok(())
}

fn head(w: &mut impl Write, g: &[&Tx], u: &Unit) -> io::Result<()> {
    write!(w, "{},{},{},{},{},", unit_id(g, u), g[0].gene_id, g[0].gene, g[0].chrom, g[0].strand as char)?;
    regs(w, &u.regs)?;
    write!(w, ",{},{}", u.label, u.inc.len())
}

/// the model test of a contrast
pub fn tests(w: &mut impl Write, genes: &[(String, Vec<&Tx>)], units: &[Unit], res: &[UnitTest]) -> io::Result<()> {
    writeln!(w, "unit,gene_id,gene,chrom,strand,regions_0b,label,n_tx,inc_a,exc_a,inc_b,exc_b,psi_a,psi_b,dpsi,pvalue,padj,min_reads")?;
    for r in res {
        let u = &units[r.unit];
        head(w, &genes[u.gene].1, u)?;
        for v in [r.inc_a, r.exc_a, r.inc_b, r.exc_b, r.psi_a, r.psi_b, r.dpsi, r.p, r.q, r.min_reads] {
            w.write_all(b",")?;
            num(w, v)?;
        }
        w.write_all(b"\n")?;
    }
    Ok(())
}

/// the low-sample reading of a contrast
pub fn low(w: &mut impl Write, genes: &[(String, Vec<&Tx>)], units: &[Unit], r: &LowRun) -> io::Result<()> {
    writeln!(w, "unit,gene_id,gene,chrom,strand,regions_0b,label,n_tx,reads_a,reads_b,inc,psi_a,psi_b,dpsi,cons,lfdr,min_reads")?;
    for x in &r.units {
        let u = &units[x.unit];
        head(w, &genes[u.gene].1, u)?;
        for v in [x.reads_a, x.reads_b, x.inc, x.psi_a, x.psi_b, x.dpsi, x.cons, x.lfdr.unwrap_or(f64::NAN), x.min_reads] {
            w.write_all(b",")?;
            num(w, v)?;
        }
        w.write_all(b"\n")?;
    }
    Ok(())
}

/// gene DEG of a contrast
pub fn deg(w: &mut impl Write, v: &[GeneDeg]) -> io::Result<()> {
    writeln!(w, "gene_id,gene,baseMean,log2FoldChange,lfcSE,pvalue,padj")?;
    for d in v {
        write!(w, "{},{}", d.gene_id, d.gene)?;
        for x in [d.base_mean, d.lfc, d.lfc_se, d.p, d.padj] {
            w.write_all(b",")?;
            num(w, x)?;
        }
        w.write_all(b"\n")?;
    }
    Ok(())
}
