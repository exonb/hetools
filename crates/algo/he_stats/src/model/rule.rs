//! The rules of the two-group bin test that several bin tests share: which units are testable, the null of the
//! test (dPSI = 0, or TREAT on the log odds ratio) and the |dPSI| limit of a call (fixed, adapted to the depth of the unit, or none under
//! TREAT, whose test holds the change itself).
use super::fit::{Bin, BinUnit, TestOut};

#[derive(Clone, Copy, Debug)]
pub struct BinRule {
    /// mean reads (inclusion + exclusion) per sample of a testable unit
    pub min_mean: f64,
    /// share of the samples with both inclusion and exclusion reads
    pub min_both: f64,
    /// fixed |dPSI| limit (and the limit when the depth gives none)
    pub min_dpsi: f64,
    /// z of the depth-adapted limit; <= 0: the fixed limit
    pub depth_z: f64,
    /// TREAT limit on the |log odds ratio| (ln of a fold change of the inclusion / exclusion ratio); 0 = the point null dPSI = 0. With a
    /// limit the p of a test is its TREAT p (`null_p`) and a call has no |dPSI| limit (`dpsi_limit` = 0)
    pub treat: f64,
}

/// The TREAT limit of a fold change `v` of the inclusion / exclusion ratio (> 1, e.g. "1.2" -> ln 1.2); "off" / "" / "0" = 0 (point null).
pub fn treat_limit(v: &str) -> anyhow::Result<f64> {
    match v.trim().to_ascii_lowercase().as_str() {
        "" | "off" | "0" | "false" | "no" => Ok(0.0),
        x => match x.parse::<f64>() {
            Ok(r) if r > 1.0 && r.is_finite() => Ok(r.ln()),
            _ => anyhow::bail!("treat: off, or a fold change of the inclusion / exclusion ratio > 1 (e.g. 1.2); got '{v}'"),
        },
    }
}

/// The p of a test under the null of the rule: its TREAT p with a limit (`TestOut::treat_p`), else its own p (also for a test without a
/// one-df coefficient).
pub fn null_p(o: &TestOut, r: &BinRule) -> f64 {
    o.treat_p(r.treat).unwrap_or(o.p)
}

/// Is the unit testable: reads at all, `min_mean` per sample, both forms seen in `min_both` of the samples.
pub fn testable(u: &BinUnit, r: &BinRule) -> bool {
    testable_bin(u.bin(), r)
}

/// `testable` of a borrowed unit
pub fn testable_bin(u: Bin<'_>, r: &BinRule) -> bool {
    let n = u.ijc.len() as f64;
    let tot: f64 = u.ijc.iter().zip(u.sjc).map(|(a, b)| a + b).sum();
    let both = u.ijc.iter().zip(u.sjc).filter(|(a, b)| **a > 0.0 && **b > 0.0).count() as f64;
    tot > 0.0 && tot / n >= r.min_mean && both >= n * r.min_both
}

/// Least |dPSI| of a depth-adapted limit: a deep unit resolves changes of a tenth of a percent, which no reading takes for a change of
/// splicing.
pub const DPSI_FLOOR: f64 = 0.01;

/// The |dPSI| limit of a call from the dPSI the unit's depth resolves at z = 1.96 (`dpsi_res`): the change counting noise does not
/// produce at `depth_z`, at least `DPSI_FLOOR`; `min_dpsi` without depth adaptation or when the depth gives none. 0 under TREAT
/// (`treat` > 0): the test itself holds the change (a TREAT p < 0.5 needs |log odds ratio| > the limit), no |dPSI| limit on top.
pub fn dpsi_limit(dpsi_res: f64, r: &BinRule) -> f64 {
    if r.treat > 0.0 {
        return 0.0;
    }
    if r.depth_z <= 0.0 {
        return r.min_dpsi;
    }
    let x = dpsi_res * r.depth_z / 1.96;
    if x.is_finite() { x.max(DPSI_FLOOR) } else { r.min_dpsi }
}
