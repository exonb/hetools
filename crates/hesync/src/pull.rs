use crate::plan::PART;
use crate::types::{Config, Item, Kind, Plan};
use anyhow::{bail, Context, Result};
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Read, Write};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// What `pull` will copy: New, and Changed only when asked.
pub fn plan_todo(p: &Plan, update: bool) -> Vec<&Item> {
    p.iter().filter(|i| i.kind == Kind::New || (update && i.kind == Kind::Changed)).collect()
}

/// Free bytes of the disk holding `p` (its nearest existing ancestor).
pub fn free_bytes(p: &Path) -> Result<u64> {
    let mut q = p;
    while !q.exists() {
        q = q.parent().context("no existing ancestor")?;
    }
    os_free(q)
}

#[cfg(windows)]
fn os_free(p: &Path) -> Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetDiskFreeSpaceExW(dir: *const u16, avail: *mut u64, total: *mut u64, free: *mut u64) -> i32;
    }
    let w: Vec<u16> = p.as_os_str().encode_wide().chain([0]).collect();
    let (mut a, mut t, mut f) = (0u64, 0u64, 0u64);
    if unsafe { GetDiskFreeSpaceExW(w.as_ptr(), &mut a, &mut t, &mut f) } == 0 {
        bail!("free space of {}: {}", p.display(), std::io::Error::last_os_error());
    }
    Ok(a)
}

#[cfg(not(windows))]
fn os_free(p: &Path) -> Result<u64> {
    let o = std::process::Command::new("df").arg("-Pk").arg(p).output()?;
    let t = String::from_utf8_lossy(&o.stdout);
    let kb: u64 = t.lines().nth(1).and_then(|l| l.split_whitespace().nth(3)).and_then(|v| v.parse().ok()).context("df output")?;
    Ok(kb * 1024)
}

/// `YYYY-MM-DD HH:MM:SS` UTC of a time (days to civil date: H. Hinnant's algorithm)
pub fn time_text(t: SystemTime) -> String {
    let s = t.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) as i64;
    let (days, sec) = (s.div_euclid(86400), s.rem_euclid(86400));
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}", sec / 3600, sec % 3600 / 60, sec % 60)
}

fn log_open(path: &Path) -> Result<he_csv::Writer<File>> {
    if let Some(d) = path.parent() {
        fs::create_dir_all(d)?;
    }
    let fresh = !path.exists();
    let f = OpenOptions::new().create(true).append(true).open(path).with_context(|| format!("{}", path.display()))?;
    let mut w = he_csv::Writer::from_writer(f);
    if fresh {
        w.write_record(["time", "set", "entry", "action", "bytes", "src", "dst"])?;
    }
    Ok(w)
}

/// Byte budget over the whole pull: after each chunk, sleep until the bytes so far fit the rate.
pub struct Pace {
    start: Instant,
    done: u64,
    bytes_s: f64,
}

impl Pace {
    pub fn new(mb_s: f64) -> Pace {
        Pace { start: Instant::now(), done: 0, bytes_s: mb_s * 1e6 }
    }
    fn add(&mut self, n: u64) {
        self.done += n;
        if self.bytes_s > 0.0 {
            let due = Duration::from_secs_f64(self.done as f64 / self.bytes_s);
            if let Some(w) = due.checked_sub(self.start.elapsed()) {
                std::thread::sleep(w);
            }
        }
    }
}

/// chunked copy under the pace; returns the bytes written
fn paced_copy(src: &Path, dst: &Path, pace: &mut Pace) -> Result<u64> {
    let mut r = File::open(src)?;
    let mut w = BufWriter::with_capacity(1 << 22, File::create(dst)?);
    let mut buf = vec![0u8; 1 << 22];
    let mut n = 0u64;
    loop {
        let k = r.read(&mut buf)?;
        if k == 0 {
            break;
        }
        w.write_all(&buf[..k])?;
        n += k as u64;
        pace.add(k as u64);
    }
    w.into_inner().map_err(|e| e.into_error())?.sync_all()?;
    Ok(n)
}

/// src -> dst.hesync-part, checked against the planned size, the source's time set, then renamed over dst.
/// The source is looked at again first: a file that changed since the plan is left for the next run.
fn item_copy(i: &Item, pace: &mut Pace) -> Result<&'static str> {
    let s = i.s.context("no source stat")?;
    let m = fs::metadata(&i.src)?;
    if m.len() != s.bytes || m.modified()? != s.mtime {
        return Ok("skipped: source changed since the plan");
    }
    if let Some(d) = i.dst.parent() {
        fs::create_dir_all(d)?;
    }
    let mut part = i.dst.clone().into_os_string();
    part.push(PART);
    let part = std::path::PathBuf::from(part);
    let r = (|| -> Result<()> {
        let n = paced_copy(&i.src, &part, pace)?;
        if n != s.bytes {
            bail!("copied {n} bytes, expected {}", s.bytes);
        }
        OpenOptions::new().write(true).open(&part)?.set_modified(s.mtime)?;
        fs::rename(&part, &i.dst)?;
        Ok(())
    })();
    if r.is_err() {
        let _ = fs::remove_file(&part);
    }
    r.map(|_| if i.kind == Kind::Changed { "updated" } else { "copied" })
}

/// Copies the planned files; refuses as a whole when the destination would keep less than min_free_gb, or the total exceeds
/// max_gb. Every file done (or failed) is one log row. Returns (files copied, bytes, failures).
pub fn plan_pull(c: &Config, p: &Plan, update: bool, max_gb: Option<f64>, out: &mut impl Write) -> Result<(usize, u64, usize)> {
    let todo = plan_todo(p, update);
    let need: u64 = todo.iter().filter_map(|i| i.s).map(|s| s.bytes).sum();
    let gb = |b: u64| b as f64 / 1e9;
    if let Some(m) = max_gb {
        if gb(need) > m {
            bail!("{:.1} GB to copy, more than --max-gb {m}: nothing done", gb(need));
        }
    }
    let mut roots: Vec<&Path> = c.sets.iter().map(|s| s.dst.as_path()).collect();
    roots.dedup();
    for r in roots {
        let here: u64 = todo.iter().filter(|i| i.dst.starts_with(r)).filter_map(|i| i.s).map(|s| s.bytes).sum();
        let free = free_bytes(r)?;
        if (free as f64 - here as f64) / 1e9 < c.min_free_gb {
            bail!("{}: {:.1} GB free, {:.1} GB to copy, min_free_gb {}: nothing done", r.display(), gb(free), gb(here), c.min_free_gb);
        }
    }
    let mut log = log_open(&c.log)?;
    let mut pace = Pace::new(c.max_mb_s);
    let (mut n, mut bytes, mut bad) = (0, 0, 0);
    for (k, i) in todo.iter().enumerate() {
        let b = i.s.map(|s| s.bytes).unwrap_or(0);
        let r = item_copy(i, &mut pace);
        let act = match &r {
            Ok(a) => a.to_string(),
            Err(e) => format!("failed: {e:#}"),
        };
        match &r {
            Ok("copied") | Ok("updated") => {
                n += 1;
                bytes += b;
            }
            Err(_) => bad += 1,
            _ => {}
        }
        writeln!(out, "[{}/{}] {act} {:.2} GB {}", k + 1, todo.len(), gb(b), i.dst.display())?;
        log.write_record([
            time_text(SystemTime::now()),
            i.set.clone(),
            i.entry.clone(),
            act,
            b.to_string(),
            i.src.display().to_string(),
            i.dst.display().to_string(),
        ])?;
        log.flush()?;
    }
    Ok((n, bytes, bad))
}
