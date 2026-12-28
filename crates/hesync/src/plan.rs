use crate::types::{Config, Item, Kind, Plan, Set, Stat};
use anyhow::{bail, Context, Result};
use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// suffix of a copy in progress (never listed, never taken for a data file)
pub const PART: &str = ".hesync-part";
/// clock tolerance between the share and the local disk (SMB keeps 100 ns, FAT-like shares 2 s)
const SLACK: Duration = Duration::from_secs(2);

/// Reads the list; relative paths of the file are taken from its folder.
pub fn config_read(path: &Path) -> Result<Config> {
    let text = he_yml::read_text(path)?;
    let mut c: Config = he_yml::from_str(&text).with_context(|| format!("{}", path.display()))?;
    let base = path.parent().unwrap_or(Path::new("."));
    if c.log.is_relative() {
        c.log = base.join(&c.log);
    }
    for s in &mut c.sets {
        if s.src.is_relative() || s.dst.is_relative() {
            bail!("set {}: src and dst must be absolute", s.name);
        }
        for k in s.dirs.keys().chain(s.files.keys()) {
            if Path::new(k).is_absolute() || k.split(['/', '\\']).any(|p| p == "..") {
                bail!("set {}: '{k}' must stay inside the root", s.name);
            }
        }
    }
    Ok(c)
}

/// `*` matches any run of characters; nothing else is special. An empty pattern matches every name.
pub fn glob(pat: &str, name: &str) -> bool {
    if pat.is_empty() {
        return true;
    }
    let (p, n) = (pat.as_bytes(), name.as_bytes());
    let (mut i, mut j, mut star, mut mark) = (0, 0, usize::MAX, 0);
    while j < n.len() {
        if i < p.len() && p[i] == b'*' {
            star = i;
            mark = j;
            i += 1;
        } else if i < p.len() && p[i] == n[j] {
            i += 1;
            j += 1;
        } else if star != usize::MAX {
            i = star + 1;
            mark += 1;
            j = mark;
        } else {
            return false;
        }
    }
    p[i..].iter().all(|&c| c == b'*')
}

fn stat(p: &Path) -> Result<Option<Stat>> {
    match fs::metadata(p) {
        Ok(m) if m.is_file() => Ok(Some(Stat { bytes: m.len(), mtime: m.modified()? })),
        Ok(_) => bail!("{} is not a file", p.display()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("{}", p.display())),
    }
}

/// Files directly in a folder whose names match; None when the folder does not exist. Any other read error stops the plan:
/// a share that answers badly must not look like an empty folder.
fn list(dir: &Path, pat: &str) -> Result<Option<BTreeMap<String, Stat>>> {
    let rd = match fs::read_dir(dir) {
        Ok(r) => r,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("{}", dir.display())),
    };
    let mut out = BTreeMap::new();
    for e in rd {
        let e = e.with_context(|| format!("{}", dir.display()))?;
        let name = e.file_name().to_string_lossy().into_owned();
        if name.ends_with(PART) || !glob(pat, &name) {
            continue;
        }
        let m = e.metadata()?;
        if m.is_file() {
            out.insert(name, Stat { bytes: m.len(), mtime: m.modified()? });
        }
    }
    Ok(Some(out))
}

fn kind(s: Option<Stat>, d: Option<Stat>, settled: SystemTime) -> Kind {
    match (s, d) {
        (None, None) => Kind::SrcMissing,
        (None, Some(_)) => Kind::LocalOnly,
        (Some(s), d) => {
            let base = match d {
                None => Kind::New,
                Some(d) if s.bytes != d.bytes || s.mtime > d.mtime + SLACK => Kind::Changed,
                Some(_) => return Kind::Same,
            };
            if s.mtime > settled {
                Kind::Unsettled
            } else {
                base
            }
        }
    }
}

fn set_plan(s: &Set, settled: SystemTime, out: &mut Plan) -> Result<()> {
    let item = |entry: &str, src: PathBuf, dst: PathBuf, sv: Option<Stat>, dv: Option<Stat>| Item {
        set: s.name.clone(),
        entry: entry.to_string(),
        kind: kind(sv, dv, settled),
        src,
        dst,
        s: sv,
        d: dv,
    };
    for (sk, dk) in &s.dirs {
        let (sd, dd) = (s.src.join(sk), s.dst.join(dk));
        let Some(src) = list(&sd, &s.glob)? else {
            out.push(Item { kind: Kind::SrcMissing, ..item(sk, sd, dd, None, None) });
            continue;
        };
        let dst = list(&dd, &s.glob)?.unwrap_or_default();
        let names: std::collections::BTreeSet<&String> = src.keys().chain(dst.keys()).collect();
        for n in names {
            out.push(item(sk, sd.join(n), dd.join(n), src.get(n).copied(), dst.get(n).copied()));
        }
    }
    for (sk, dk) in &s.files {
        let (sp, dp) = (s.src.join(sk), s.dst.join(dk));
        let sv = stat(&sp)?;
        let it = item(sk, sp, dp.clone(), sv, stat(&dp)?);
        // a single listed file missing at the source is SrcMissing even when a local copy exists
        out.push(if sv.is_none() { Item { kind: Kind::SrcMissing, ..it } } else { it });
    }
    Ok(())
}

/// Everything the list names, compared side by side. Reads only.
pub fn config_plan(c: &Config, only: Option<&str>) -> Result<Plan> {
    let settled = SystemTime::now() - Duration::from_secs_f64(c.settle_min * 60.0);
    let mut out = Vec::new();
    for s in c.sets.iter().filter(|s| only.is_none_or(|o| o == s.name)) {
        set_plan(s, settled, &mut out)?;
    }
    if let Some(o) = only {
        if !c.sets.iter().any(|s| s.name == o) {
            bail!("no set named '{o}'");
        }
    }
    Ok(out)
}
