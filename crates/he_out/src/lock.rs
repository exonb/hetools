//! Files held by another program. On Windows a file open elsewhere (a table in Excel, a virus scanner or search indexer reading a new
//! file, another run) cannot be removed, replaced or sometimes opened: the call fails with a sharing or lock violation. Scanners and
//! indexers let go within moments, so such calls are retried for a few seconds ([`retry`]); what stays locked is reported with a hint
//! ([`hint`]). [`FileLock`] keeps two processes from writing one thing at once (a run's folder, a cache file).
use std::fs::{File, OpenOptions};
use std::io;
use std::path::Path;
use std::time::Duration;

/// Is `e` a lock held by another program (worth waiting for)?
pub fn transient(e: &io::Error) -> bool {
    // Windows: 5 access denied (also a file whose deletion is pending), 32 sharing violation, 33 lock violation; elsewhere a busy
    // file (EBUSY 16, ETXTBSY 26: e.g. a network share): a plain permission error is not waited for
    if cfg!(windows) {
        matches!(e.raw_os_error(), Some(5 | 32 | 33))
    } else {
        matches!(e.raw_os_error(), Some(16 | 26))
    }
}

/// `f`, retried while it fails on a lock (about 3 s in all: 0.05, 0.1, 0.2, 0.4, 0.8, 1.6 s apart).
pub fn retry<T>(mut f: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let mut wait = Duration::from_millis(50);
    for _ in 0..6 {
        match f() {
            Err(e) if transient(&e) => std::thread::sleep(wait),
            r => return r,
        }
        wait *= 2;
    }
    f()
}

/// A hint for the message of a failed file operation.
pub fn hint(e: &io::Error) -> &'static str {
    if transient(e) {
        " (the file is in use by another program, e.g. open in Excel or a viewer: close it)"
    } else {
        ""
    }
}

/// An exclusive lock on a lock file, held until dropped (the lock file itself stays: removing it would race with the next holder).
pub struct FileLock(#[allow(dead_code)] File);

pub enum Got {
    Locked(FileLock),
    /// another process holds it
    Busy,
    /// the file system has no locks (some network mounts): nothing is guarded
    Unsupported,
}

impl FileLock {
    pub fn try_new(path: &Path) -> io::Result<Got> {
        let f = retry(|| OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path))?;
        match f.try_lock() {
            Ok(()) => Ok(Got::Locked(FileLock(f))),
            Err(std::fs::TryLockError::WouldBlock) => Ok(Got::Busy),
            Err(std::fs::TryLockError::Error(e)) if e.kind() == io::ErrorKind::Unsupported => Ok(Got::Unsupported),
            Err(std::fs::TryLockError::Error(e)) => Err(e),
        }
    }
}

/// Raise the number of files this process may hold open to what the system allows. A program that keeps one file open per sample
/// passes the default soft limit (256 on macOS, 1,024 on most Linux systems) with a large collection; Windows has no such limit.
pub fn raise_open_files() {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        #[repr(C)]
        struct Limit {
            cur: u64,
            max: u64,
        }
        extern "C" {
            fn getrlimit(what: i32, l: *mut Limit) -> i32;
            fn setrlimit(what: i32, l: *const Limit) -> i32;
        }
        const NOFILE: i32 = if cfg!(target_os = "macos") { 8 } else { 7 };
        let mut l = Limit { cur: 0, max: 0 };
        // SAFETY: plain calls on an initialised struct of the C layout (64-bit systems)
        if unsafe { getrlimit(NOFILE, &mut l) } != 0 {
            return;
        }
        // macOS reports an unlimited hard limit but may refuse it: then its OPEN_MAX
        for want in [l.max, l.max.min(10_240)] {
            if want <= l.cur || unsafe { setrlimit(NOFILE, &Limit { cur: want, max: l.max }) } == 0 {
                return;
            }
        }
    }
}
