//! Numbers and names as SMB writes them: little endian, UTF-16.
use std::io::{self, ErrorKind};

pub trait At {
    fn u16(&self, at: usize) -> u16;
    fn u32(&self, at: usize) -> u32;
    fn u64(&self, at: usize) -> u64;
    /// all of it, from UTF-16
    fn text(&self) -> String;
}

/// (0 beyond the end: every length is checked where it is used)
fn num<const N: usize>(b: &[u8], at: usize) -> [u8; N] {
    std::array::from_fn(|i| b.get(at + i).copied().unwrap_or(0))
}

impl At for [u8] {
    fn u16(&self, at: usize) -> u16 {
        u16::from_le_bytes(num(self, at))
    }
    fn u32(&self, at: usize) -> u32 {
        u32::from_le_bytes(num(self, at))
    }
    fn u64(&self, at: usize) -> u64 {
        u64::from_le_bytes(num(self, at))
    }
    fn text(&self) -> String {
        char::decode_utf16(self.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]]))).map(|c| c.unwrap_or('\u{fffd}')).collect()
    }
}

pub trait Put {
    fn p16(&mut self, x: u16) -> &mut Self;
    fn p32(&mut self, x: u32) -> &mut Self;
    fn p64(&mut self, x: u64) -> &mut Self;
}

impl Put for Vec<u8> {
    fn p16(&mut self, x: u16) -> &mut Self {
        self.extend(x.to_le_bytes());
        self
    }
    fn p32(&mut self, x: u32) -> &mut Self {
        self.extend(x.to_le_bytes());
        self
    }
    fn p64(&mut self, x: u64) -> &mut Self {
        self.extend(x.to_le_bytes());
        self
    }
}

pub fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

/// What Windows does not allow in a name goes over the wire in the private area, as other servers and the client of Linux do it.
const ODD: &str = ":*?\"<>|\\";

pub fn name_out(s: &str) -> Vec<u8> {
    utf16(&s.chars().map(|c| if ODD.contains(c) { char::from_u32(0xf000 + c as u32).unwrap_or(c) } else { c }).collect::<String>())
}

/// A path as the client says it -> `a/b/c`. None: a stream of a file or something else that is no name.
pub fn path_in(b: &[u8]) -> Option<String> {
    let s = b.text();
    if s.contains([':', '*', '?', '"', '<', '>', '|', '/', '\0']) {
        return None;
    }
    let back = |c: char| (c as u32).checked_sub(0xf000).and_then(char::from_u32).filter(|c| ODD.contains(*c)).unwrap_or(c);
    let parts: Vec<String> = s.split('\\').filter(|p| !p.is_empty() && *p != ".").map(|p| p.chars().map(back).collect()).collect();
    (!parts.iter().any(|p| p == "..")).then(|| parts.join("/"))
}

const EPOCH: u64 = 116_444_736_000_000_000;

/// Unix time in ns -> 100 ns since 1601
pub fn time_out(ns: u64) -> u64 {
    ns / 100 + EPOCH
}

pub fn time_in(t: u64) -> Option<u64> {
    (t != 0 && t < i64::MAX as u64).then(|| t.saturating_sub(EPOCH).saturating_mul(100))
}

pub mod status {
    pub const PENDING: u32 = 0x103;
    pub const NOTIFY_CLEANUP: u32 = 0x10b;
    pub const NOTIFY_ENUM_DIR: u32 = 0x10c;
    pub const BUFFER_OVERFLOW: u32 = 0x8000_0005;
    pub const NO_MORE_FILES: u32 = 0x8000_0006;
    pub const INFO_LENGTH_MISMATCH: u32 = 0xc000_0004;
    pub const INVALID_PARAMETER: u32 = 0xc000_000d;
    pub const NO_SUCH_FILE: u32 = 0xc000_000f;
    pub const INVALID_DEVICE_REQUEST: u32 = 0xc000_0010;
    pub const END_OF_FILE: u32 = 0xc000_0011;
    pub const MORE_PROCESSING: u32 = 0xc000_0016;
    pub const ACCESS_DENIED: u32 = 0xc000_0022;
    pub const BUFFER_TOO_SMALL: u32 = 0xc000_0023;
    pub const NAME_INVALID: u32 = 0xc000_0033;
    pub const NAME_NOT_FOUND: u32 = 0xc000_0034;
    pub const NAME_COLLISION: u32 = 0xc000_0035;
    pub const PATH_NOT_FOUND: u32 = 0xc000_003a;
    pub const LOGON_FAILURE: u32 = 0xc000_006d;
    pub const DISK_FULL: u32 = 0xc000_007f;
    pub const WRITE_PROTECTED: u32 = 0xc000_00a2;
    pub const IO_TIMEOUT: u32 = 0xc000_00b5;
    pub const IS_A_DIRECTORY: u32 = 0xc000_00ba;
    pub const NOT_SUPPORTED: u32 = 0xc000_00bb;
    pub const TREE_DELETED: u32 = 0xc000_00c9;
    pub const BAD_NETWORK_NAME: u32 = 0xc000_00cc;
    pub const NOT_EMPTY: u32 = 0xc000_0101;
    pub const NOT_A_DIRECTORY: u32 = 0xc000_0103;
    pub const CANCELLED: u32 = 0xc000_0120;
    pub const FILE_CLOSED: u32 = 0xc000_0128;
    pub const IO_DEVICE_ERROR: u32 = 0xc000_0185;
    pub const USER_SESSION_DELETED: u32 = 0xc000_0203;
    pub const NOT_FOUND: u32 = 0xc000_0225;
}

pub fn status_of(e: &io::Error) -> u32 {
    match e.kind() {
        ErrorKind::NotFound => status::NAME_NOT_FOUND,
        ErrorKind::AlreadyExists => status::NAME_COLLISION,
        ErrorKind::PermissionDenied => status::ACCESS_DENIED,
        ErrorKind::ReadOnlyFilesystem => status::WRITE_PROTECTED,
        ErrorKind::DirectoryNotEmpty => status::NOT_EMPTY,
        ErrorKind::IsADirectory => status::IS_A_DIRECTORY,
        ErrorKind::NotADirectory => status::NOT_A_DIRECTORY,
        ErrorKind::StorageFull => status::DISK_FULL,
        ErrorKind::TimedOut => status::IO_TIMEOUT,
        ErrorKind::InvalidInput | ErrorKind::InvalidFilename => status::INVALID_PARAMETER,
        ErrorKind::Unsupported => status::NOT_SUPPORTED,
        _ => status::IO_DEVICE_ERROR,
    }
}

/// Does `name` fit a pattern of a listing? `*` and `?`, and what Windows makes of the old ones: `<` any up to the last dot, `>` one or
/// none, `"` a dot or the end.
pub fn fits(pattern: &str, name: &str) -> bool {
    fn go(p: &[char], n: &[char]) -> bool {
        match (p.first(), n.first()) {
            (None, None) => true,
            (Some('*'), _) | (Some('<'), _) => go(&p[1..], n) || !n.is_empty() && go(p, &n[1..]),
            (Some('"'), None) | (Some('>'), None) => go(&p[1..], n),
            (Some('"'), Some('.')) => go(&p[1..], &n[1..]),
            (Some('>'), Some(c)) => if *c == '.' { go(&p[1..], n) } else { go(&p[1..], &n[1..]) },
            (Some('?'), Some(_)) => go(&p[1..], &n[1..]),
            (Some(a), Some(b)) => a.to_lowercase().eq(b.to_lowercase()) && go(&p[1..], &n[1..]),
            _ => false,
        }
    }
    if matches!(pattern, "" | "*" | "*.*") {
        return true;
    }
    go(&pattern.chars().collect::<Vec<_>>(), &name.chars().collect::<Vec<_>>())
}
