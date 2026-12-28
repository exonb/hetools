use he_yml::Yml;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::SystemTime;

/// The list of what the local disk should hold (`hesync.yml`). Relative paths are taken from the file's folder.
#[derive(Yml, Clone, Debug)]
#[rec(strict)]
pub struct Config {
    /// actions log (CSV, appended)
    pub log: PathBuf,
    /// a pull that would leave less free space on the destination does nothing
    pub min_free_gb: f64,
    /// source files changed within this many minutes are still being written: skipped
    pub settle_min: f64,
    /// read rate cap of a pull in MB/s (the share is shared with other work); 0 = no cap
    pub max_mb_s: f64,
    pub sets: Vec<Set>,
}

impl Default for Config {
    fn default() -> Config {
        Config { log: PathBuf::from("_sync/log.csv"), min_free_gb: 30.0, settle_min: 10.0, max_mb_s: 25.0, sets: Vec::new() }
    }
}

/// One source root mirrored into one destination root.
#[derive(Yml, Clone, Debug, Default)]
#[rec(strict)]
pub struct Set {
    #[rec(required)]
    pub name: String,
    #[rec(required)]
    pub src: PathBuf,
    #[rec(required)]
    pub dst: PathBuf,
    /// file names taken from each `dirs` folder (`*` wildcards; empty = every file)
    pub glob: String,
    /// source folder -> destination folder, both relative to the roots; the files directly inside (not below)
    pub dirs: BTreeMap<String, String>,
    /// source file -> destination file, relative to the roots
    pub files: BTreeMap<String, String>,
}

/// A file as seen on one side.
#[derive(Clone, Copy, Debug)]
pub struct Stat {
    pub bytes: u64,
    pub mtime: SystemTime,
}

/// What a pair of paths needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// source only: copied by `pull`
    New,
    /// both, the source differs (other size, or later): copied by `pull --update`
    Changed,
    /// both, the same
    Same,
    /// source still being written (changed within settle_min): left for a later run
    Unsettled,
    /// destination only (gone or renamed at the source): reported, never deleted
    LocalOnly,
    /// a listed source file or folder that does not exist
    SrcMissing,
}

#[derive(Clone, Debug)]
pub struct Item {
    pub set: String,
    /// the `dirs` / `files` key it came from
    pub entry: String,
    pub kind: Kind,
    pub src: PathBuf,
    pub dst: PathBuf,
    pub s: Option<Stat>,
    pub d: Option<Stat>,
}

pub type Plan = Vec<Item>;
