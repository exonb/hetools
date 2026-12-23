/// How a finding stands: `Info` records a value (no judgement), `Pass` / `Warn` / `Fail` judge it against its limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Info,
    Pass,
    Warn,
    Fail,
}

impl Level {
    pub fn name(self) -> &'static str {
        match self {
            Level::Info => "info",
            Level::Pass => "pass",
            Level::Warn => "warn",
            Level::Fail => "fail",
        }
    }
}

/// What a finding is about.
#[derive(Clone, Debug)]
pub enum Scope {
    Run,
    Sample(String),
    /// a test (a contrast or a model test)
    Test(String),
    /// a term of a test's model: (test, term)
    Term(String, String),
    /// a fit family of a test: (test, family)
    Family(String, String),
}

impl Scope {
    /// (kind, id) of the table
    pub fn parts(&self) -> (&'static str, String) {
        match self {
            Scope::Run => ("run", String::new()),
            Scope::Sample(s) => ("sample", s.clone()),
            Scope::Test(t) => ("test", t.clone()),
            Scope::Term(t, x) => ("term", format!("{t}/{x}")),
            Scope::Family(t, x) => ("family", format!("{t}/{x}")),
        }
    }
}

/// One check's result. `value` against `limit` gave `level`; `note` says it in words.
#[derive(Clone, Debug)]
pub struct Finding {
    pub stage: &'static str,
    pub scope: Scope,
    pub check: &'static str,
    pub value: f64,
    pub limit: f64,
    pub level: Level,
    pub note: String,
}

/// The stages in run order: sample (per-sample measures), design (before any fit), test (the null of every test), fit (after it)
pub const STAGES: [&str; 4] = ["sample", "design", "test", "fit"];

pub(crate) fn stage_rank(s: &str) -> usize {
    STAGES.iter().position(|x| *x == s).unwrap_or(STAGES.len())
}

/// The thresholds of the checks (the run's `qc_*` keys).
#[derive(Clone, Debug)]
pub struct Policy {
    /// share of a tested column's variation a term of the null model takes up (`check::absorbed`): a warning from here
    pub absorb_warn: f64,
    /// ... a failure from here: adjusting for the term takes away most of the tested effect
    pub absorb_fail: f64,
    /// share of a sample measure's variation the tested factor explains (`check::follows`) for a warning ...
    pub follow_r2: f64,
    /// ... when the tested part of the 3' slope also spans this much (log2 depth from the 5' to the 3' end)
    pub slope_size: f64,
    /// a difference of the clock between the tested groups (`clock::shift`, in units of a daily swing) this large ...
    pub clock_size: f64,
    /// ... is a warning when one shift of the clock explains this share of the clock genes' change
    pub clock_fit: f64,
}

impl Default for Policy {
    fn default() -> Self {
        Policy { absorb_warn: 0.5, absorb_fail: 0.9, follow_r2: 0.5, slope_size: 0.3, clock_size: 0.5, clock_fit: 0.5 }
    }
}
