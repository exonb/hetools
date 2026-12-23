//! HVB3 bundles (`.hvb`): the binary result of a run, or the data of a report, in one file. Tables are typed columns; a column
//! written from `he_rec` keeps the text format of its cells, so the text of a table is made only when it is exported ([`rec`]).
//! States are `he_rec` binary records whose arrays ([`Arr`]) are read back in place.
//!
//! ```text
//! 0        magic "HVB3", u32 version (1)
//! 8 ..     blobs, raw little-endian arrays, each at an offset that is a multiple of 8
//! ..       manifest (binary, FORMAT.md), 8-aligned
//! end-16   u64 manifest offset, u32 manifest length, magic "HVB3"
//! ```
//!
//! A mapped file starts on a page boundary, so every blob can be viewed as `&[T]` in place ([`Reader::col`]). The writer
//! streams: each column goes to the file as it is given, the manifest last. Sections group tables, bins and texts for partial
//! recompute; [`Writer::copy_section`] copies them from an old bundle without decoding.
//!
//! ```no_run
//! # fn main() -> he_hvb::Result<()> {
//! let mut w = he_hvb::Writer::create("out.hvb", he_hvb::Kind::Run, "program", "1.0")?;
//! w.section("union/c1").fingerprint = 7;
//! let mut t = w.table("fused", Some("union/c1"))?;
//! t.strs("gene", &["A", "B"])?;
//! t.col("dpsi", &[0.125f32, -0.5])?.dp(3);
//! t.nlog10p("lfdr", &[0.01, f64::NAN])?;
//! w.finish()?;
//! let r = he_hvb::Reader::open("out.hvb")?;
//! let d: &[f32] = r.col("fused", "dpsi")?;
//! # Ok(()) }
//! ```
mod manifest;
mod map;
mod pick;
mod arr;
pub mod rec;
mod pod;
mod read;
mod types;
mod write;

pub use manifest::{decode as decode_manifest, encode as encode_manifest};
pub use pick::{grid_dp, pick_fixed, pick_int, pick_num, Pick};
pub use arr::{col as arr_col, Arr};
pub use pod::Pod;
pub use read::{Codes, Col, Dict, Q16, Reader, SectionView, TableView, Utf8};
pub use types::*;
pub use write::{unix_now, ColSpec, Section, TableWriter, Writer};

pub const MAGIC: &[u8; 4] = b"HVB3";
/// 2: the column record holds the cells' text format (88 bytes)
pub const VERSION: u32 = 2;

#[derive(Debug)]
pub struct Error(String);

impl Error {
    pub fn new(s: impl Into<String>) -> Error {
        Error(format!("hvb: {}", s.into()))
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Error {
        Error::new(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// missing nlog10p code
pub const NLOG10P_NA: u16 = u16::MAX;

/// p value -> nlog10p code (round(1000 * -log10 p); 0 and below -> 65534, NaN -> missing)
pub fn nlog10p_code(p: f64) -> u16 {
    if p.is_nan() {
        NLOG10P_NA
    } else if p <= 0.0 {
        65534
    } else {
        (-1000.0 * p.log10()).round().clamp(0.0, 65534.0) as u16
    }
}

/// nlog10p code -> p value (NaN when missing)
pub fn nlog10p_value(c: u16) -> f64 {
    if c == NLOG10P_NA {
        f64::NAN
    } else {
        10f64.powf(-(c as f64) / 1000.0)
    }
}

/// unix seconds -> `YYYY-MM-DDTHH:MM:SSZ`
pub fn utc(s: u64) -> String {
    let s = s as i64;
    let (days, sec) = (s.div_euclid(86400), s.rem_euclid(86400));
    // days since 1970-01-01 -> civil date (H. Hinnant)
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", sec / 3600, sec / 60 % 60, sec % 60)
}

#[cfg(test)]
mod tests;
