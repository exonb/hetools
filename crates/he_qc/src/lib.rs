//! Quality checks of a run. A check is a pure function of what a stage already holds (a design matrix, one number per sample, a
//! fitted null) and returns `Finding`s; the thresholds that judge a value are in `Policy`, nowhere else; what to do about a finding
//! is the stage's own decision. Findings go to one process-wide collector (`report`), so a stage reports without carrying a handle,
//! and the run writes them once at its end (`drain`, `csv`).
pub mod check;
pub mod clock;
mod ls;
pub mod types;

pub use types::{Finding, Level, Policy, Scope};

use std::sync::Mutex;

static SINK: Mutex<Vec<Finding>> = Mutex::new(Vec::new());

fn sink() -> std::sync::MutexGuard<'static, Vec<Finding>> {
    SINK.lock().unwrap_or_else(|e| e.into_inner())
}

/// A finding to the run's collector.
pub fn report(f: Finding) {
    sink().push(f);
}

pub fn report_all(fs: impl IntoIterator<Item = Finding>) {
    sink().extend(fs);
}

/// Every finding reported so far, in stage order (the collector is left empty).
pub fn drain() -> Vec<Finding> {
    let mut v = std::mem::take(&mut *sink());
    v.sort_by_key(|f| types::stage_rank(f.stage));
    v
}

/// The findings as a CSV table: stage, scope, id, check, value, limit, level, note.
pub fn csv(fs: &[Finding]) -> String {
    let q = |s: &str| if s.contains([',', '"', '\n']) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s.to_string() };
    let num = |x: f64| if x.is_finite() { format!("{:.4}", x) } else { String::new() };
    let mut out = String::from("stage,scope,id,check,value,limit,level,note\n");
    for f in fs {
        let (sk, id) = f.scope.parts();
        out += &format!("{},{},{},{},{},{},{},{}\n", f.stage, sk, q(&id), f.check, num(f.value), num(f.limit), f.level.name(), q(&f.note));
    }
    out
}
