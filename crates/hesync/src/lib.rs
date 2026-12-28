//! One-way, list-driven mirror of data files from a slow share to a local disk.
//!
//! A YAML list ([`Config`]) names, per set, a source root and a destination root, the folders (`dirs`, the files directly inside
//! whose names match `glob`) and single files (`files`) wanted locally. [`config_plan`] compares both sides and reads only.
//! [`plan_pull`] copies what is new (and, when asked, what changed at the source): each file goes to a `.hesync-part` copy,
//! its size is checked, the source's modification time set, then it is renamed into place. Nothing is ever deleted or
//! written at the source; files present only locally are reported. A pull that would leave less than `min_free_gb` free, or
//! copy more than `--max-gb`, does nothing. Every copy is a row of the CSV log.
mod plan;
mod pull;
mod types;

pub use plan::{config_plan, config_read, glob, PART};
pub use pull::{free_bytes, plan_pull, plan_todo, time_text};
pub use types::{Config, Item, Kind, Plan, Set, Stat};

use std::collections::BTreeMap;
use std::fmt::Write;

/// One line per listed folder or file that is not fully the same on both sides (all of them with `all`), then the files
/// present only locally, and the totals.
pub fn plan_text(p: &Plan, all: bool) -> String {
    #[derive(Default)]
    struct Row {
        n: [usize; 6],
        bytes: u64,
    }
    let mut rows: BTreeMap<(&str, &str), Row> = BTreeMap::new();
    for i in p {
        let r = rows.entry((&i.set, &i.entry)).or_default();
        r.n[i.kind as usize] += 1;
        if matches!(i.kind, Kind::New | Kind::Changed) {
            r.bytes += i.s.map(|s| s.bytes).unwrap_or(0);
        }
    }
    let mut o = String::new();
    let _ = writeln!(o, "set\tentry\tnew\tchanged\tsame\tunsettled\tlocal_only\tsrc_missing\tGB_to_copy");
    for ((s, e), r) in &rows {
        if all || r.n[Kind::Same as usize] != r.n.iter().sum::<usize>() {
            let n = r.n;
            let _ = writeln!(o, "{s}\t{e}\t{}\t{}\t{}\t{}\t{}\t{}\t{:.2}", n[0], n[1], n[2], n[3], n[4], n[5], r.bytes as f64 / 1e9);
        }
    }
    let local: Vec<&Item> = p.iter().filter(|i| i.kind == Kind::LocalOnly).collect();
    if !local.is_empty() {
        let _ = writeln!(o, "\nonly local (gone or renamed at the source; not deleted):");
        for i in &local {
            let _ = writeln!(o, "  {}", i.dst.display());
        }
    }
    let gb = |k: Kind| p.iter().filter(|i| i.kind == k).filter_map(|i| i.s).map(|s| s.bytes).sum::<u64>() as f64 / 1e9;
    let cnt = |k: Kind| p.iter().filter(|i| i.kind == k).count();
    let _ = writeln!(
        o,
        "\n{} new ({:.2} GB, `pull`), {} changed ({:.2} GB, `pull --update`), {} same, {} unsettled, {} only local, {} listed but missing at the source",
        cnt(Kind::New),
        gb(Kind::New),
        cnt(Kind::Changed),
        gb(Kind::Changed),
        cnt(Kind::Same),
        cnt(Kind::Unsettled),
        cnt(Kind::LocalOnly),
        cnt(Kind::SrcMissing)
    );
    o
}

#[cfg(test)]
mod tests;
