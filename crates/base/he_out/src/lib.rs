//! A result folder shared by several programs: each program keeps a ledger of the files and folders it wrote,
//! `<dir>/.<program>_run`, one line per output: `step <TAB> fingerprint <TAB> relative path`. The fingerprint is the program's identity
//! of the step's inputs and settings.
//!
//! - `start(step, fp)`: the step runs now: its outputs of the last run are removed first (also those it will not write again).
//! - `settle(step, fp)`: the step does not run now: its outputs stay when they came from the same inputs (`fp`), else they are removed
//!   (results of other inputs would be read as this run's).
//! - `add(step, fp, path)`: an output of the step (file or folder) joins the ledger; `finish` writes it.
//!
//! Files no program listed (another program's, the user's, a cache) are never touched.
//!
//! Locked files: a file another program holds open (a table open in Excel, a virus scanner, a second run) cannot be removed or
//! replaced on Windows. Every removal and replacement is retried for a few seconds ([`lock::retry`]); an output that still cannot be
//! removed is reported and kept in the ledger as pending (`~pending`), so a later run removes it, and the run goes on. Two runs of one
//! program on one folder are refused (`.<program>_run.lock`); different programs share a folder.
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub mod lock;

/// step of the outputs that could not be removed (a later run removes them)
const PENDING: &str = "~pending";

#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    step: String,
    fp: u64,
    rel: String,
}

pub struct Ledger {
    dir: PathBuf,
    path: PathBuf,
    /// one run of the program on the folder at a time (held until the ledger is dropped)
    _guard: Option<lock::FileLock>,
    old: Mutex<Vec<Entry>>,
    new: Mutex<Vec<Entry>>,
}

fn read(path: &Path) -> Vec<Entry> {
    let Ok(t) = std::fs::read_to_string(path) else { return Vec::new() };
    t.lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| {
            let mut f = l.splitn(3, '\t');
            let (s, h, r) = (f.next()?, f.next()?, f.next()?);
            Some(Entry { step: s.to_string(), fp: u64::from_str_radix(h, 16).ok()?, rel: r.to_string() })
        })
        .collect()
}

/// A path relative to the folder, `/` separated; None outside the folder.
fn rel_of(dir: &Path, p: &Path) -> Option<String> {
    let r = p.strip_prefix(dir).ok()?;
    let s = r.to_string_lossy().replace('\\', "/");
    (!s.is_empty() && !s.split('/').any(|c| c == "..")).then_some(s)
}

/// Remove an output (retried while it is locked). Err: still there.
fn remove(dir: &Path, rel: &str) -> std::io::Result<()> {
    let p = dir.join(rel);
    if p.is_dir() {
        lock::retry(|| match std::fs::remove_dir_all(&p) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            r => r,
        })
    } else if p.exists() {
        lock::retry(|| match std::fs::remove_file(&p) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            r => r,
        })
    } else {
        Ok(())
    }
}

impl Ledger {
    /// The ledger of `program` in `dir` (written when the run finishes). Refused while another run of the program writes the folder.
    /// Outputs a former run could not remove (locked then) are removed now where possible.
    pub fn open(dir: &Path, program: &str) -> Result<Ledger> {
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        let guard = match lock::FileLock::try_new(&dir.join(format!(".{program}_run.lock")))? {
            lock::Got::Locked(g) => Some(g),
            lock::Got::Busy => anyhow::bail!("another {program} run is writing {} (it holds .{program}_run.lock); wait for it or use another output folder", dir.display()),
            lock::Got::Unsupported => {
                eprintln!("  [{program}] {}: the file system does not lock files; make sure no other {program} run writes this folder", dir.display());
                None
            }
        };
        let path = dir.join(format!(".{program}_run"));
        let mut old = read(&path);
        old.retain(|e| e.step != PENDING || remove(dir, &e.rel).is_err());
        Ok(Ledger { dir: dir.to_path_buf(), _guard: guard, old: Mutex::new(old), path, new: Mutex::new(Vec::new()) })
    }

    /// Remove `e`; a locked output is reported and kept as pending (removed by a later run).
    fn drop_output(&self, e: &Entry) {
        if let Err(err) = remove(&self.dir, &e.rel) {
            eprintln!(
                "  warning: cannot remove {} ({err}){}; it is left as it is and removed by a later run",
                self.dir.join(&e.rel).display(),
                lock::hint(&err)
            );
            self.new.lock().unwrap_or_else(|e| e.into_inner()).push(Entry { step: PENDING.to_string(), fp: 0, rel: e.rel.clone() });
        }
    }

    /// The step runs now: remove what it wrote in the last run.
    pub fn start(&self, step: &str) -> Result<()> {
        let mut old = self.old.lock().unwrap_or_else(|e| e.into_inner());
        for e in old.iter().filter(|e| e.step == step) {
            self.drop_output(e);
        }
        old.retain(|e| e.step != step);
        Ok(())
    }

    /// The step does not run now: keep its outputs of the last run when they came from inputs `fp` (None: remove them).
    pub fn settle(&self, step: &str, fp: Option<u64>) -> Result<()> {
        let mut old = self.old.lock().unwrap_or_else(|e| e.into_inner());
        let mut keep = Vec::new();
        for e in old.iter().filter(|e| e.step == step) {
            if Some(e.fp) == fp {
                keep.push(e.clone());
            } else {
                self.drop_output(e);
            }
        }
        old.retain(|e| e.step != step);
        self.new.lock().unwrap_or_else(|e| e.into_inner()).extend(keep);
        Ok(())
    }

    /// An output of a step (a file or a folder inside the result folder).
    pub fn add(&self, step: &str, fp: u64, path: &Path) {
        if let Some(rel) = rel_of(&self.dir, path) {
            let mut n = self.new.lock().unwrap_or_else(|e| e.into_inner());
            let e = Entry { step: step.to_string(), fp, rel };
            if !n.contains(&e) {
                n.push(e);
            }
        }
    }

    /// Write the ledger: the outputs of this run and the kept ones (steps neither started nor settled keep their old lines). A pending
    /// output written again by this run is this run's. Written to a temporary file and moved in place (retried while locked).
    pub fn finish(&self) -> Result<()> {
        let old = self.old.lock().unwrap_or_else(|e| e.into_inner());
        let new = self.new.lock().unwrap_or_else(|e| e.into_inner());
        let written = |rel: &str| new.iter().any(|e| e.step != PENDING && e.rel == rel);
        let mut t = String::from("# step\tinputs\tpath (written by this program; it clears only these)\n");
        for e in old.iter().chain(new.iter()).filter(|e| e.step != PENDING || !written(&e.rel)) {
            t.push_str(&format!("{}\t{:016x}\t{}\n", e.step, e.fp, e.rel));
        }
        let tmp = self.path.with_extension(format!("tmp{}", std::process::id()));
        std::fs::write(&tmp, t).with_context(|| format!("write {}", tmp.display()))?;
        lock::retry(|| std::fs::rename(&tmp, &self.path)).map_err(|e| anyhow::anyhow!("write {}: {e}{}", self.path.display(), lock::hint(&e)))
    }
}

/// The files of a folder with their modification times. Caches are left out (they stay over runs and check their own inputs): hidden
/// entries and names starting with `_` or `.`, the binary caches `*.hbc` and the FDR curves `fdr_curve/`.
#[derive(Default)]
pub struct Snapshot(std::collections::BTreeMap<PathBuf, std::time::SystemTime>);

pub fn snapshot(dir: &Path) -> Snapshot {
    fn walk(d: &Path, m: &mut std::collections::BTreeMap<PathBuf, std::time::SystemTime>) {
        let Ok(rd) = std::fs::read_dir(d) else { return };
        for e in rd.flatten() {
            let n = e.file_name();
            let n = n.to_string_lossy();
            if n.starts_with('_') || n.starts_with('.') || n.ends_with(".hbc") || n == "fdr_curve" {
                continue;
            }
            let p = e.path();
            match e.file_type() {
                Ok(t) if t.is_dir() => walk(&p, m),
                Ok(_) => {
                    if let Ok(t) = e.metadata().and_then(|x| x.modified()) {
                        m.insert(p, t);
                    }
                }
                Err(_) => {}
            }
        }
    }
    let mut m = std::collections::BTreeMap::new();
    walk(dir, &mut m);
    Snapshot(m)
}

impl Ledger {
    /// The files of the folder that are new or changed since `before`: the outputs of the step that ran in between.
    pub fn add_changed(&self, step: &str, fp: u64, before: &Snapshot) -> usize {
        let now = snapshot(&self.dir);
        let mut n = 0;
        for (p, t) in &now.0 {
            if before.0.get(p) != Some(t) {
                self.add(step, fp, p);
                n += 1;
            }
        }
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_settle_keep() {
        let d = std::env::temp_dir().join(format!("he_out_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sub")).unwrap();
        for f in ["a.csv", "b.csv", "c.csv", "sub/x", "user.txt"] {
            std::fs::write(d.join(f), "1").unwrap();
        }
        let l = Ledger::open(&d, "p").unwrap();
        assert!(Ledger::open(&d, "p").is_err(), "a second run of the program on the folder is refused");
        assert!(Ledger::open(&d, "q").is_ok(), "another program shares the folder");
        l.add("s1", 1, &d.join("a.csv"));
        l.add("s2", 2, &d.join("b.csv"));
        l.add("s3", 3, &d.join("sub"));
        l.finish().unwrap();
        drop(l);
        let l = Ledger::open(&d, "p").unwrap();
        l.start("s1").unwrap();
        l.settle("s2", Some(2)).unwrap();
        l.settle("s3", Some(9)).unwrap();
        l.finish().unwrap();
        assert!(!d.join("a.csv").exists() && d.join("b.csv").exists() && !d.join("sub").exists() && d.join("user.txt").exists() && d.join("c.csv").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// a file held without sharing (as Excel holds an open table): the run goes on, the file is pending and removed by a later run
    #[cfg(windows)]
    #[test]
    fn locked_output_is_pending_then_removed() {
        use std::os::windows::fs::OpenOptionsExt;
        let d = std::env::temp_dir().join(format!("he_out_lock_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("t.csv"), "1").unwrap();
        let l = Ledger::open(&d, "p").unwrap();
        l.add("s", 1, &d.join("t.csv"));
        l.finish().unwrap();
        drop(l);
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(d.join("t.csv")).unwrap();
        let l = Ledger::open(&d, "p").unwrap();
        l.start("s").unwrap();
        l.finish().unwrap();
        drop(l);
        assert!(d.join("t.csv").exists());
        assert!(std::fs::read_to_string(d.join(".p_run")).unwrap().contains(PENDING));
        drop(held);
        let l = Ledger::open(&d, "p").unwrap();
        l.finish().unwrap();
        assert!(!d.join("t.csv").exists());
        assert!(!std::fs::read_to_string(d.join(".p_run")).unwrap().contains(PENDING));
        drop(l);
        let _ = std::fs::remove_dir_all(&d);
    }
}
