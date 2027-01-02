//! An append-only log for data that must not be lost, kept twice: `NAME.EXT` and `NAME.mirror.EXT`. A record is one line of text (JSON,
//! say) without line breaks; in the file it is `HW1 <number> <crc32c> <text>`, the checksum covers `<number> <text>`. A damaged line
//! costs that record only, and the other copy supplies it; any text editor can read what is left of a file.
//!
//! [`Twin::append`] returns once both copies are on the disk. Nothing written is changed, and nothing is cleaned up by itself. A log may
//! be written anew with fewer records ([`Twin::anew`], [`Twin::replace`]): these keep their numbers, and before them stands a line with
//! the number 0: how often that was done, up to which number records were left out, how many of those stayed, and a text of the caller's.
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Error, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Place of a record in the file: where its line begins, and its length.
pub type Place = (u64, u32);

pub struct Twin {
    paths: [PathBuf; 2],
    files: [File; 2],
    len: u64,
    next: u64,
    /// how often it was written anew
    turn: u64,
    broken: bool,
    _lock: File,
}

/// A record read back.
pub struct Line<'a> {
    pub seq: u64,
    pub text: &'a str,
    pub at: Place,
}

/// A log as it will be when it is written anew.
pub struct Anew {
    data: String,
    next: u64,
    turn: u64,
    /// of its records, in order
    pub places: Vec<Place>,
}

/// The line 0: turn, last number, records kept, text of the caller.
fn top(text: &str) -> Option<(u64, u64, usize, &str)> {
    let mut p = text.splitn(4, ' ');
    Some((p.next()?.parse().ok()?, p.next()?.parse().ok()?, p.next()?.parse().ok()?, p.next()?))
}

/// The good lines of a log as [`Twin::whole`] gives it, without the line 0.
pub fn lines(data: &[u8]) -> Vec<Line<'_>> {
    scan(data).0.into_iter().filter(|l| l.seq > 0).collect()
}

/// What the check of one copy found.
#[derive(Default, Debug)]
pub struct Health {
    pub records: usize,
    /// numbers of the damaged lines
    pub bad: Vec<usize>,
    /// an unfinished last line
    pub torn: bool,
}

fn err<T>(kind: ErrorKind, why: impl Into<String>) -> io::Result<T> {
    Err(Error::new(kind, why.into()))
}

/// The two files of the log `main`.
fn both(main: &Path) -> [PathBuf; 2] {
    let end = main.extension().map_or(String::new(), |e| format!(".{}", e.to_string_lossy()));
    let stem = main.file_stem().unwrap_or_default().to_string_lossy();
    [main.to_path_buf(), main.with_file_name(format!("{stem}.mirror{end}"))]
}

fn frame(seq: u64, text: &str) -> String {
    let crc = he_hash::crc32c(format!("{seq} {text}").as_bytes());
    format!("HW1 {seq} {crc:08x} {text}\n")
}

fn unframe(line: &[u8]) -> Option<(u64, &str)> {
    let rest = std::str::from_utf8(line).ok()?.strip_prefix("HW1 ")?;
    let (seq, rest) = rest.split_once(' ')?;
    let (crc, text) = rest.split_once(' ')?;
    let good = u32::from_str_radix(crc, 16).ok()? == he_hash::crc32c(format!("{seq} {text}").as_bytes());
    good.then_some((seq.parse().ok()?, text))
}

/// The good lines of a copy, and its health.
fn scan(data: &[u8]) -> (Vec<Line<'_>>, Health) {
    let (mut out, mut h, mut at, mut n) = (Vec::new(), Health::default(), 0usize, 0);
    while at < data.len() {
        n += 1;
        let Some(end) = data[at..].iter().position(|&b| b == b'\n').map(|i| at + i) else {
            h.torn = true;
            break;
        };
        match unframe(&data[at..end]) {
            Some((seq, text)) => out.push(Line { seq, text, at: (at as u64, (end - at) as u32) }),
            None => h.bad.push(n),
        }
        at = end + 1;
    }
    h.records = out.len();
    (out, h)
}

fn read(path: &Path) -> io::Result<Vec<u8>> {
    match fs::read(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        r => r,
    }
}

/// Write a whole file so that a crash leaves the old one or the new one.
pub fn write_whole(path: &Path, data: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    let mut f = File::create(&tmp)?;
    f.write_all(data)?;
    f.sync_all()?;
    drop(f);
    fs::rename(&tmp, path)?;
    sync_dir(path.parent());
    Ok(())
}

/// The name of a new file is safe only once its folder is (Unix; Windows has no such call).
fn sync_dir(dir: Option<&Path>) {
    if cfg!(unix) {
        if let Some(d) = dir.and_then(|d| File::open(d).ok()) {
            let _ = d.sync_all();
        }
    }
}

/// Check both copies without changing anything.
pub fn check(main: &Path) -> io::Result<Vec<(PathBuf, Health)>> {
    both(main).into_iter().map(|p| read(&p).map(|d| (p, scan(&d).1))).collect()
}

impl Twin {
    /// Open or create the log `main`, mend each copy from the other and hand every record to `each`, in order; first, with the number 0,
    /// the text given to [`Twin::anew`] the last time. One process at a time may have it (`.lock` in its folder). What was mended or is
    /// lost is told on stderr.
    pub fn open(main: &Path, each: impl FnMut(Line)) -> io::Result<Twin> {
        let dir = main.parent().unwrap_or(Path::new("."));
        fs::create_dir_all(dir)?;
        let lock = OpenOptions::new().create(true).truncate(false).write(true).open(dir.join(".lock"))?;
        if lock.try_lock().is_err() {
            return err(ErrorKind::ResourceBusy, format!("{}: in use by another process", dir.display()));
        }
        let paths = both(main);
        let data = [read(&paths[0])?, read(&paths[1])?];
        let scans = [scan(&data[0]), scan(&data[1])];
        // where writing it anew was cut short the second copy is still the old one; (None: that line is damaged, the other copy knows)
        let turns = scans.iter().map(|(l, h)| match l.first().filter(|l| l.seq == 0).and_then(|l| top(l.text)) {
            Some(t) => Some(t.0),
            None if h.bad.first() == Some(&1) => None,
            None => Some(0),
        });
        let turns: Vec<Option<u64>> = turns.collect();
        let turn = turns.iter().flatten().max().copied().unwrap_or(0);
        let mut all: BTreeMap<u64, &str> = BTreeMap::new();
        for l in scans.iter().zip(&turns).filter(|(_, t)| t.is_none_or(|t| t == turn)).flat_map(|(s, _)| &s.0) {
            // the first copy wins should both hold a number with different content
            all.entry(l.seq).or_insert(l.text);
        }
        let whole: String = all.iter().map(|(&s, t)| frame(s, t)).collect();
        for ((path, d), (_, h)) in paths.iter().zip(&data).zip(&scans) {
            if d == whole.as_bytes() && path.exists() {
                continue;
            }
            if !h.bad.is_empty() {
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
                let keep = path.with_extension(format!("bad-{now}"));
                fs::write(&keep, d)?;
                eprintln!("{}: damaged lines {:?}, kept as {}", path.display(), h.bad, keep.display());
            }
            write_whole(path, whole.as_bytes())?;
            if !d.is_empty() {
                eprintln!("{}: mended, {} records", path.display(), all.len());
            }
        }
        let head = all.get(&0).and_then(|t| top(t));
        let (upto, kept) = head.map_or((0, 0), |h| (h.1, h.2));
        let next = all.last_key_value().map_or(1, |(s, _)| s + 1).max(upto + 1);
        let lost = ((next - 1 - upto) as usize + kept).saturating_sub(all.range(1..).count());
        if lost > 0 {
            eprintln!("{}: WARNING: {lost} records are damaged in both copies and lost", main.display());
        }
        scan(whole.as_bytes()).0.into_iter().filter_map(|l| if l.seq > 0 { Some(l) } else { Some(Line { text: top(l.text)?.3, ..l }) }).for_each(each);
        Ok(Twin { files: opened(&paths)?, paths, len: whole.len() as u64, next, turn, broken: false, _lock: lock })
    }

    /// What the log becomes when of its records only `recs` stay (numbers as they are, going up), and `head` stands before them.
    pub fn anew(&self, head: &str, recs: &[(u64, String)]) -> io::Result<Anew> {
        if head.contains('\n') || recs.iter().any(|r| r.1.contains('\n')) || !recs.windows(2).all(|w| w[0].0 < w[1].0) || recs.last().is_some_and(|r| r.0 >= self.next) || recs.first().is_some_and(|r| r.0 == 0) {
            return err(ErrorKind::InvalidInput, "records with a line break or out of order");
        }
        let mut data = frame(0, &format!("{} {} {} {head}", self.turn + 1, self.next - 1, recs.len()));
        let places = recs.iter().map(|(seq, text)| {
            let (line, at) = (frame(*seq, text), data.len() as u64);
            data.push_str(&line);
            (at, line.len() as u32 - 1)
        });
        let places = places.collect();
        Ok(Anew { data, next: self.next, turn: self.turn + 1, places })
    }

    /// Put it in the place of the log. After an error the log is what it was, or cannot be written until it is opened again, which
    /// brings the new one.
    pub fn replace(&mut self, new: Anew) -> io::Result<()> {
        if self.broken || new.next != self.next || new.turn != self.turn + 1 {
            return err(ErrorKind::InvalidInput, "the log has gone on meanwhile");
        }
        // (Windows does not replace a file that is open)
        self.files = [self._lock.try_clone()?, self._lock.try_clone()?];
        let first = write_whole(&self.paths[0], new.data.as_bytes());
        let both = if first.is_ok() { write_whole(&self.paths[1], new.data.as_bytes()) } else { Ok(()) };
        self.broken = true;
        self.files = opened(&self.paths)?;
        self.broken = both.is_err();
        first.and(both)?;
        (self.len, self.turn) = (new.data.len() as u64, new.turn);
        Ok(())
    }

    /// The number the next record will have.
    pub fn next(&self) -> u64 {
        self.next
    }

    /// Append records; when this returns Ok they are on the disk, twice. Gives number and place of each.
    pub fn append(&mut self, recs: &[String]) -> io::Result<Vec<(u64, Place)>> {
        if self.broken {
            return err(ErrorKind::ReadOnlyFilesystem, "the log could not be written earlier: read-only until restarted");
        }
        if recs.iter().any(|r| r.contains('\n')) {
            return err(ErrorKind::InvalidInput, "a record with a line break");
        }
        let (mut buf, mut out) = (String::new(), Vec::with_capacity(recs.len()));
        for (i, r) in recs.iter().enumerate() {
            let seq = self.next + i as u64;
            let line = frame(seq, r);
            out.push((seq, (self.len + buf.len() as u64, line.len() as u32 - 1)));
            buf.push_str(&line);
        }
        let len = self.len;
        let wrote = self.files.iter_mut().try_for_each(|f| {
            f.seek(SeekFrom::Start(len))?;
            f.write_all(buf.as_bytes())?;
            f.sync_data()
        });
        if let Err(e) = wrote {
            // back to the state before, or no more writing
            self.broken = self.files.iter_mut().any(|f| f.set_len(len).and_then(|()| f.sync_data()).is_err());
            return err(e.kind(), format!("not saved: {e}"));
        }
        self.len += buf.len() as u64;
        self.next += recs.len() as u64;
        Ok(out)
    }

    /// The whole log, from a copy that is good.
    pub fn whole(&mut self) -> io::Result<Vec<u8>> {
        for f in &mut self.files {
            let mut b = Vec::with_capacity(self.len as usize);
            f.seek(SeekFrom::Start(0))?;
            f.take(self.len).read_to_end(&mut b)?;
            let h = scan(&b).1;
            if b.len() as u64 == self.len && h.bad.is_empty() && !h.torn {
                return Ok(b);
            }
        }
        err(ErrorKind::InvalidData, "both copies of the log are damaged; restart to mend them")
    }

    /// The text of a record, checked again; from the second copy if the first went bad meanwhile.
    pub fn read(&mut self, at: Place) -> io::Result<String> {
        for f in &mut self.files {
            let mut b = vec![0; at.1 as usize];
            if f.seek(SeekFrom::Start(at.0)).and_then(|_| f.read_exact(&mut b)).is_ok() {
                if let Some((_, t)) = unframe(&b) {
                    return Ok(t.to_string());
                }
            }
        }
        err(ErrorKind::InvalidData, "this record is damaged in both copies")
    }
}

fn opened(paths: &[PathBuf; 2]) -> io::Result<[File; 2]> {
    let open = |p: &PathBuf| OpenOptions::new().read(true).write(true).open(p);
    Ok([open(&paths[0])?, open(&paths[1])?])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn records(main: &Path) -> Vec<(u64, String)> {
        let mut v = Vec::new();
        Twin::open(main, |l| v.push((l.seq, l.text.to_string()))).unwrap();
        v
    }

    /// Damage of every kind that one copy can take is mended from the other.
    #[test]
    fn mends() {
        let dir = std::env::temp_dir().join(format!("he_twin_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let main = dir.join("x.log");
        let mut log = Twin::open(&main, |_| {}).unwrap();
        assert!(Twin::open(&main, |_| {}).is_err() && log.append(&["a\nb".into()]).is_err());
        let at = log.append(&(0..5).map(|i| format!("{{\"n\":{i}}}")).collect::<Vec<_>>()).unwrap();
        assert_eq!((log.read(at[3].1).unwrap().as_str(), log.next()), ("{\"n\":3}", 6));
        drop(log);
        let want = records(&main);
        assert_eq!(want.len(), 5);
        let (a, b) = (main.clone(), dir.join("x.mirror.log"));
        let good = fs::read(&a).unwrap();
        // a flipped byte in one copy, another one in the other
        for (p, i) in [(&a, 20), (&b, good.len() - 8)] {
            let mut d = good.clone();
            d[i] ^= 0x15;
            fs::write(p, d).unwrap();
        }
        assert_eq!(records(&main), want);
        assert_eq!(fs::read(&a).unwrap(), good);
        // one copy gone, one cut in the middle of a line
        fs::remove_file(&b).unwrap();
        fs::write(&a, &good[..good.len() - 5]).unwrap();
        assert_eq!(records(&main), want[..4]);
        assert_eq!(fs::read(&a).unwrap(), fs::read(&b).unwrap());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Fewer records under their numbers; if it was cut short between the two copies, the new one counts.
    #[test]
    fn is_written_anew() {
        let dir = std::env::temp_dir().join(format!("he_twin_anew_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (main, mirror) = (dir.join("x.log"), dir.join("x.mirror.log"));
        let mut log = Twin::open(&main, |_| {}).unwrap();
        log.append(&["a", "b", "c", "d"].map(String::from)).unwrap();
        let old = fs::read(&mirror).unwrap();
        let new = log.anew("head of it", &[(2, "b".into()), (3, "C".into())]).unwrap();
        let at = new.places[1];
        log.replace(new).unwrap();
        assert_eq!(log.read(at).unwrap(), "C");
        assert_eq!(log.append(&["e".into()]).unwrap()[0].0, 5);
        drop(log);
        let want = [(0, "head of it"), (2, "b"), (3, "C"), (5, "e")].map(|(n, t)| (n, t.to_string()));
        assert_eq!(records(&main), want);
        fs::write(&mirror, old).unwrap();
        assert_eq!(records(&main), want);
        // the line 0 damaged in one copy
        let mut d = fs::read(&main).unwrap();
        d[8] ^= 1;
        fs::write(&main, d).unwrap();
        assert_eq!(records(&main), want);
        fs::remove_dir_all(&dir).unwrap();
    }
}
