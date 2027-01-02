//! Zip files: written without compression into any sink, as they come; read from memory, stored or deflated. No zip64 (4 GB, 65534
//! files).
use crate::backend::bad;
use crate::{crc32, inflate_max};
use std::borrow::Cow;
use std::io::{self, Write};

/// Date and time as DOS had them, from seconds since 1970, UTC; 1980 to 2107.
fn dos(t: i64) -> (u16, u16) {
    let t = t.clamp(315_532_800, 4_354_819_199);
    let (days, s) = (t / 86400 + 719_468, t % 86400);
    // years that begin in March, in eras of 400
    let (era, d) = (days / 146_097, days % 146_097);
    let y = (d - d / 1460 + d / 36524 - d / 146_096) / 365;
    let n = d - (365 * y + y / 4 - y / 100);
    let m = (5 * n + 2) / 153;
    let (day, month) = (n - (153 * m + 2) / 5 + 1, if m < 10 { m + 3 } else { m - 9 });
    let year = era * 400 + y + i64::from(month < 3);
    (((year - 1980) << 9 | month << 5 | day) as u16, ((s / 3600) << 11 | (s / 60 % 60) << 5 | (s % 60) / 2) as u16)
}

pub struct Writer<W: Write> {
    w: W,
    at: u64,
    dir: Vec<u8>,
    n: u16,
}

impl<W: Write> Writer<W> {
    pub fn new(w: W) -> Writer<W> {
        Writer { w, at: 0, dir: Vec::new(), n: 0 }
    }

    /// One file; `time` in seconds since 1970. An error when the limits are reached: nothing was written then.
    pub fn add(&mut self, name: &str, time: i64, data: &[u8]) -> io::Result<()> {
        let end = self.at + data.len() as u64 + name.len() as u64 + 30;
        if end + self.dir.len() as u64 + (1 << 20) > u64::from(u32::MAX) || self.n == u16::MAX - 1 {
            return Err(io::Error::new(io::ErrorKind::FileTooLarge, "more than a zip can hold (4 GB, 65534 files)"));
        }
        let (d, t) = dos(time);
        // needs 2.0, names in UTF-8, stored
        let mut same = Vec::with_capacity(26);
        [20u16, 0x800, 0, t, d].iter().for_each(|x| same.extend(x.to_le_bytes()));
        [crc32(data), data.len() as u32, data.len() as u32].iter().for_each(|x| same.extend(x.to_le_bytes()));
        same.extend((name.len() as u16).to_le_bytes());
        same.extend([0, 0]);
        self.w.write_all(b"PK\x03\x04")?;
        self.w.write_all(&same)?;
        self.w.write_all(name.as_bytes())?;
        self.w.write_all(data)?;
        self.dir.extend(b"PK\x01\x02\x14\x00");
        self.dir.extend(&same);
        // no comment, first disk, no attributes
        self.dir.extend([0; 10]);
        self.dir.extend((self.at as u32).to_le_bytes());
        self.dir.extend(name.as_bytes());
        self.at = end;
        self.n += 1;
        Ok(())
    }

    /// The directory; without it there is no zip.
    pub fn finish(mut self) -> io::Result<W> {
        self.w.write_all(&self.dir)?;
        let mut e = b"PK\x05\x06\0\0\0\0".to_vec();
        [self.n, self.n].iter().for_each(|x| e.extend(x.to_le_bytes()));
        [self.dir.len() as u32, self.at as u32].iter().for_each(|x| e.extend(x.to_le_bytes()));
        e.extend([0, 0]);
        self.w.write_all(&e)?;
        self.w.flush()?;
        Ok(self.w)
    }
}

pub struct Entry<'a> {
    pub name: String,
    pub size: usize,
    method: u16,
    crc: u32,
    data: &'a [u8],
}

impl Entry<'_> {
    /// Its content, checked; never more than `size`.
    pub fn bytes(&self) -> io::Result<Cow<'_, [u8]>> {
        let b = match self.method {
            0 => Some(Cow::Borrowed(self.data)),
            8 => inflate_max(self.data, self.size).ok().map(Cow::Owned),
            _ => None,
        };
        b.filter(|b| b.len() == self.size && crc32(b) == self.crc).ok_or_else(|| bad(format!("{} in the zip is damaged, or packed in a way that is not known", self.name)))
    }
}

/// The files of a zip, by its directory.
pub fn read(z: &[u8]) -> io::Result<Vec<Entry<'_>>> {
    directory(z).ok_or_else(|| bad("not a zip file, or damaged"))
}

fn directory(z: &[u8]) -> Option<Vec<Entry<'_>>> {
    let two = |at: usize| Some(u16::from_le_bytes(z.get(at..at + 2)?.try_into().ok()?));
    let four = |at: usize| Some(u32::from_le_bytes(z.get(at..at + 4)?.try_into().ok()?));
    let from = z.len().saturating_sub(22 + 65535);
    let end = from + z[from..].windows(4).rposition(|w| w == b"PK\x05\x06")?;
    let mut at = four(end + 16)? as usize;
    let mut v = Vec::new();
    for _ in 0..two(end + 10)? {
        if z.get(at..at + 4)? != b"PK\x01\x02" {
            return None;
        }
        let (packed, size, head) = (four(at + 20)? as usize, four(at + 24)? as usize, four(at + 42)? as usize);
        let name = String::from_utf8_lossy(z.get(at + 46..at + 46 + two(at + 28)? as usize)?).replace('\\', "/");
        // the lengths of its own head may differ
        let body = head + 30 + two(head + 26)? as usize + two(head + 28)? as usize;
        let data = z.get(body..body.checked_add(packed)?)?;
        if !name.ends_with('/') {
            v.push(Entry { name, size, method: two(at + 10)?, crc: four(at + 16)?, data });
        }
        at += 46 + two(at + 28)? as usize + two(at + 30)? as usize + two(at + 32)? as usize;
    }
    Some(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round() {
        // 2026-12-31 08:00:00, and the second before a leap day
        assert_eq!(dos(1_798_704_000), (46 << 9 | 12 << 5 | 31, 8 << 11));
        assert_eq!(dos(1_709_164_799), (44 << 9 | 2 << 5 | 28, 23 << 11 | 59 << 5 | 29));
        let mut w = Writer::new(Vec::new());
        w.add("pages/中文.txt", 1_798_704_000, "内容".as_bytes()).unwrap();
        w.add("b", 0, b"").unwrap();
        let z = w.finish().unwrap();
        let v = read(&z).unwrap();
        assert_eq!((v.len(), v[0].name.as_str(), &*v[0].bytes().unwrap()), (2, "pages/中文.txt", "内容".as_bytes()));
        // cut or changed anywhere: refused, never a panic
        for i in 0..z.len() {
            let _ = read(&z[..i]);
            let mut d = z.clone();
            d[i] ^= 0xff;
            if let Ok(v) = read(&d) {
                v.iter().for_each(|e| drop(e.bytes()));
            }
        }
    }
}
