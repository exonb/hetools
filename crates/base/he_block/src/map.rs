//! Read-only memory map of a whole file, by the OS calls themselves (no binding crate).
use std::fs::File;
use std::io;

pub struct Map {
    ptr: *const u8,
    len: usize,
    #[cfg(windows)]
    handle: *mut std::ffi::c_void,
}

// SAFETY: the mapping is read-only and lives until drop
unsafe impl Send for Map {}
unsafe impl Sync for Map {}

impl Map {
    pub fn bytes(&self) -> &[u8] {
        // SAFETY: ptr maps len readable bytes until drop
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}

impl std::ops::Deref for Map {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        self.bytes()
    }
}

impl AsRef<[u8]> for Map {
    fn as_ref(&self) -> &[u8] {
        self.bytes()
    }
}

#[cfg(unix)]
mod sys {
    use std::ffi::c_void;
    pub const PROT_READ: i32 = 1;
    pub const MAP_PRIVATE: i32 = 2;
    extern "C" {
        pub fn mmap(addr: *mut c_void, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> *mut c_void;
        pub fn munmap(addr: *mut c_void, len: usize) -> i32;
    }
}

#[cfg(unix)]
impl Map {
    pub fn new(f: &File) -> io::Result<Map> {
        use std::os::unix::io::AsRawFd;
        let len = usize::try_from(f.metadata()?.len()).map_err(|_| io::Error::other("file too large to map"))?;
        if len == 0 {
            return Err(io::Error::other("empty file"));
        }
        // SAFETY: a fresh private read-only mapping of an open descriptor
        let p = unsafe { sys::mmap(std::ptr::null_mut(), len, sys::PROT_READ, sys::MAP_PRIVATE, f.as_raw_fd(), 0) };
        if p as isize == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(Map { ptr: p as *const u8, len })
    }
}

#[cfg(unix)]
impl Drop for Map {
    fn drop(&mut self) {
        // SAFETY: unmaps exactly what new mapped
        unsafe { sys::munmap(self.ptr as *mut _, self.len) };
    }
}

#[cfg(windows)]
mod sys {
    use std::ffi::c_void;
    pub const PAGE_READONLY: u32 = 0x02;
    pub const FILE_MAP_READ: u32 = 0x04;
    #[link(name = "kernel32")]
    extern "system" {
        pub fn CreateFileMappingW(file: *mut c_void, attrs: *mut c_void, protect: u32, size_hi: u32, size_lo: u32, name: *const u16) -> *mut c_void;
        pub fn MapViewOfFile(map: *mut c_void, access: u32, off_hi: u32, off_lo: u32, bytes: usize) -> *mut c_void;
        pub fn UnmapViewOfFile(addr: *const c_void) -> i32;
        pub fn CloseHandle(h: *mut c_void) -> i32;
    }
}

#[cfg(windows)]
impl Map {
    pub fn new(f: &File) -> io::Result<Map> {
        use std::os::windows::io::AsRawHandle;
        let len = usize::try_from(f.metadata()?.len()).map_err(|_| io::Error::other("file too large to map"))?;
        if len == 0 {
            return Err(io::Error::other("empty file"));
        }
        // SAFETY: a read-only mapping object over an open file handle, then one view of all of it
        unsafe {
            let h = sys::CreateFileMappingW(f.as_raw_handle() as *mut _, std::ptr::null_mut(), sys::PAGE_READONLY, 0, 0, std::ptr::null());
            if h.is_null() {
                return Err(io::Error::last_os_error());
            }
            let p = sys::MapViewOfFile(h, sys::FILE_MAP_READ, 0, 0, 0);
            if p.is_null() {
                let e = io::Error::last_os_error();
                sys::CloseHandle(h);
                return Err(e);
            }
            Ok(Map { ptr: p as *const u8, len, handle: h })
        }
    }
}

#[cfg(windows)]
impl Drop for Map {
    fn drop(&mut self) {
        // SAFETY: the view and the mapping object of new
        unsafe {
            sys::UnmapViewOfFile(self.ptr as *const _);
            sys::CloseHandle(self.handle);
        }
    }
}

#[cfg(not(any(windows, unix)))]
impl Map {
    /// There are no files to map here.
    pub fn new(_: &File) -> io::Result<Map> {
        Err(io::ErrorKind::Unsupported.into())
    }
}
