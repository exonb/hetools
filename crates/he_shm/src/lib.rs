//! Memory shared by two programs of one computer. One makes it and gives the other its ticket, in whatever way they talk. It has no
//! name that could stay behind: it is gone with the last program that uses it, however that ends.
//!
//! Windows: a section of the page file under a random name (both programs in the same logon session). Linux: `memfd_create`, opened
//! through `/proc` (both programs of the same user, the maker still running). Elsewhere: an error of the kind `Unsupported`.
//!
//! Whoever has the ticket can read and write everything in it: it is for programs that trust each other.
use std::io;

/// Memory that others may see. It never moves; who writes where and when is for its users to agree upon.
pub struct Shared {
    at: *mut u8,
    len: usize,
    ticket: String,
    _sys: sys::Held,
}

// SAFETY: only an address and handles that any thread may use; access to the bytes is unsafe at its place
unsafe impl Send for Shared {}
// SAFETY: as above
unsafe impl Sync for Shared {}

impl Shared {
    /// Filled with zeros.
    pub fn new(len: usize) -> io::Result<Shared> {
        let (at, _sys, ticket) = sys::make(len)?;
        Ok(Shared { at, len, ticket, _sys })
    }

    /// What another program has made; `len` as it says.
    pub fn open(ticket: &str, len: usize) -> io::Result<Shared> {
        let (at, _sys) = sys::open(ticket, len)?;
        Ok(Shared { at, len, ticket: ticket.into(), _sys })
    }

    pub fn ticket(&self) -> &str {
        &self.ticket
    }

    pub fn as_ptr(&self) -> *mut u8 {
        self.at
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        sys::unmap(self.at, self.len);
    }
}

#[cfg(any(windows, target_os = "linux"))]
fn strange() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "not a ticket for shared memory")
}

#[cfg(windows)]
mod sys {
    use std::ffi::c_void;
    use std::io;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

    pub type Held = OwnedHandle;
    const NAME: &str = "Local\\he-";
    const READ_WRITE: u32 = 6;

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateFileMappingW(file: isize, attr: *const c_void, protect: u32, high: u32, low: u32, name: *const u16) -> *mut c_void;
        fn OpenFileMappingW(access: u32, inherit: i32, name: *const u16) -> *mut c_void;
        fn MapViewOfFile(map: *mut c_void, access: u32, high: u32, low: u32, len: usize) -> *mut u8;
        fn UnmapViewOfFile(at: *const u8) -> i32;
    }

    fn view(map: *mut c_void, len: usize) -> io::Result<(*mut u8, Held)> {
        if map.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a handle just made, owned by nobody else
        let h = unsafe { OwnedHandle::from_raw_handle(map) };
        // SAFETY: a live section; more than it has is refused
        let p = unsafe { MapViewOfFile(h.as_raw_handle(), READ_WRITE, 0, 0, len) };
        if p.is_null() { Err(io::Error::last_os_error()) } else { Ok((p, h)) }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    pub fn make(len: usize) -> io::Result<(*mut u8, Held, String)> {
        let name = format!("{NAME}{:032x}", u128::from_le_bytes(he_crypt::random()));
        // SAFETY: the name ends with a zero; -1: memory, not a file; 4: to be read and written
        let map = unsafe { CreateFileMappingW(-1, std::ptr::null(), 4, (len as u64 >> 32) as u32, len as u32, wide(&name).as_ptr()) };
        view(map, len).map(|(p, h)| (p, h, name))
    }

    pub fn open(ticket: &str, len: usize) -> io::Result<(*mut u8, Held)> {
        if len == 0 || !ticket.strip_prefix(NAME).is_some_and(|x| x.bytes().all(|b| b.is_ascii_hexdigit())) {
            return Err(super::strange());
        }
        // SAFETY: the name ends with a zero
        view(unsafe { OpenFileMappingW(READ_WRITE, 0, wide(ticket).as_ptr()) }, len)
    }

    pub fn unmap(at: *mut u8, _: usize) {
        // SAFETY: mapped by `view`, released once
        unsafe { UnmapViewOfFile(at) };
    }
}

#[cfg(target_os = "linux")]
mod sys {
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd};

    pub type Held = File;

    extern "C" {
        fn memfd_create(name: *const std::ffi::c_char, flags: u32) -> i32;
        fn mmap(at: *mut u8, len: usize, protect: i32, flags: i32, fd: i32, from: i64) -> *mut u8;
        fn munmap(at: *mut u8, len: usize) -> i32;
    }

    fn view(f: &File, len: usize) -> io::Result<*mut u8> {
        // SAFETY: a live file of at least that length; 3: read and write, 1: shared
        let p = unsafe { mmap(std::ptr::null_mut(), len, 3, 1, f.as_raw_fd(), 0) };
        if p as isize == -1 { Err(io::Error::last_os_error()) } else { Ok(p) }
    }

    pub fn make(len: usize) -> io::Result<(*mut u8, Held, String)> {
        // SAFETY: the name ends with a zero; 1: closed on exec
        let fd = unsafe { memfd_create(c"he".as_ptr(), 1) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a descriptor just made, owned by nobody else
        let f = unsafe { File::from_raw_fd(fd) };
        f.set_len(len as u64)?;
        Ok((view(&f, len)?, f, format!("/proc/{}/fd/{fd}", std::process::id())))
    }

    pub fn open(ticket: &str, len: usize) -> io::Result<(*mut u8, Held)> {
        let number = |x: &str| !x.is_empty() && x.bytes().all(|b| b.is_ascii_digit());
        if !ticket.strip_prefix("/proc/").and_then(|x| x.split_once("/fd/")).is_some_and(|(a, b)| number(a) && number(b)) {
            return Err(super::strange());
        }
        let f = OpenOptions::new().read(true).write(true).open(ticket)?;
        // (reading beyond the end of the file would kill the program)
        if len == 0 || f.metadata()?.len() < len as u64 {
            return Err(super::strange());
        }
        Ok((view(&f, len)?, f))
    }

    pub fn unmap(at: *mut u8, len: usize) {
        // SAFETY: mapped by `view`, released once
        unsafe { munmap(at, len) };
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod sys {
    use std::io;
    pub type Held = ();
    pub fn make(_: usize) -> io::Result<(*mut u8, Held, String)> {
        Err(io::ErrorKind::Unsupported.into())
    }
    pub fn open(_: &str, _: usize) -> io::Result<(*mut u8, Held)> {
        Err(io::ErrorKind::Unsupported.into())
    }
    pub fn unmap(_: *mut u8, _: usize) {}
}
