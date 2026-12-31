//! An SMB 2.1 server for one user of this computer. What it shows is anything that is [`Files`]; the system mounts it as a drive:
//!
//! ```text
//! Windows 11 (24H2 on)   net use N: \\127.0.0.1\NAME /tcpport:PORT /user:USER PASSWORD
//! Linux                  mount -t cifs //127.0.0.1/NAME DIR -o port=PORT,username=USER,password=..,vers=2.1,uid=..
//! ```
//! Every message is signed (HMAC-SHA256); nothing is encrypted, so it belongs on the loopback address. Requests are answered side by
//! side, so slow files may be read far ahead. The client keeps what it has read of a file that is open for reading only and is told
//! when somebody writes to it through this server; changes made elsewhere it sees when it opens the file again.
//!
//! Not there: named pipes (so no list of shares), locks between programs (granted, not kept), alternate streams, permissions as Windows
//! has them, handles that outlive the connection.
//!
//! Written from the published specifications (MS-SMB2, MS-FSCC, MS-NLMP).
mod info;
mod ntlm;
mod server;
#[cfg(test)]
mod tests;
mod wire;

pub use server::{serve, Door};

use std::io;
use std::sync::Arc;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Meta {
    pub dir: bool,
    pub size: u64,
    /// ns since 1970
    pub modified: u64,
    pub read_only: bool,
}

/// A tree of files. Paths are `a/b/c`, the root is empty; the kinds of the errors are what the client is told.
pub trait Files: Send + Sync + 'static {
    fn meta(&self, path: &str) -> io::Result<Meta>;
    fn list(&self, path: &str) -> io::Result<Vec<(String, Meta)>>;
    fn open(&self, path: &str, write: bool) -> io::Result<Arc<dyn Open>>;
    /// Make an empty file or a directory that is not there yet.
    fn create(&self, path: &str, dir: bool) -> io::Result<()>;
    fn rename(&self, from: &str, to: &str, replace: bool) -> io::Result<()>;
    /// A file, or an empty directory.
    fn remove(&self, path: &str, dir: bool) -> io::Result<()>;
    fn touch(&self, path: &str, modified: u64) -> io::Result<()>;
    /// Bytes in all, and free.
    fn room(&self, path: &str) -> io::Result<(u64, u64)>;
    /// May anything be changed below here?
    fn writable(&self, path: &str) -> bool;
}

/// A file that is open; used by many threads at once.
pub trait Open: Send + Sync {
    /// How much there was: less than asked for only at the end.
    fn read(&self, at: u64, b: &mut [u8]) -> io::Result<usize>;
    /// It may still be on its way when this returns: `sync` tells whether it arrived.
    fn write(&self, at: u64, b: &[u8]) -> io::Result<()>;
    fn resize(&self, size: u64) -> io::Result<()>;
    fn sync(&self) -> io::Result<()>;
}
