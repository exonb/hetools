//! Random bytes from the operating system.

/// Fill with random bytes; panics if the system gives none.
#[cfg(windows)]
pub fn fill(b: &mut [u8]) {
    #[link(name = "bcryptprimitives", kind = "raw-dylib")]
    extern "system" {
        fn ProcessPrng(data: *mut u8, len: usize) -> i32;
    }
    // SAFETY: writes exactly `len` bytes
    assert!(unsafe { ProcessPrng(b.as_mut_ptr(), b.len()) } != 0, "the system gives random numbers");
}

/// Fill with random bytes; panics if the system gives none.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn fill(mut b: &mut [u8]) {
    extern "C" {
        fn getrandom(data: *mut u8, len: usize, flags: u32) -> isize;
    }
    while !b.is_empty() {
        // SAFETY: writes at most `len` bytes
        match unsafe { getrandom(b.as_mut_ptr(), b.len(), 0) } {
            n if n > 0 => b = &mut b[n as usize..],
            _ => {
                let e = std::io::Error::last_os_error();
                assert!(e.kind() == std::io::ErrorKind::Interrupted, "the system gives random numbers: {e}");
            }
        }
    }
}

/// Fill with random bytes; panics if the system gives none.
#[cfg(target_os = "macos")]
pub fn fill(b: &mut [u8]) {
    extern "C" {
        fn getentropy(data: *mut u8, len: usize) -> i32;
    }
    for b in b.chunks_mut(256) {
        // SAFETY: writes exactly `len` bytes, 256 at most are allowed
        assert!(unsafe { getentropy(b.as_mut_ptr(), b.len()) } == 0, "the system gives random numbers");
    }
}

/// Fill with random bytes: those of the host, which has to give `he.random(address, length)` (`crypto.getRandomValues`).
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub fn fill(b: &mut [u8]) {
    #[link(wasm_import_module = "he")]
    extern "C" {
        fn random(data: *mut u8, len: usize);
    }
    // SAFETY: the host writes exactly `len` bytes
    unsafe { random(b.as_mut_ptr(), b.len()) }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "android", target_os = "macos", all(target_arch = "wasm32", target_os = "unknown"))))]
compile_error!("he_crypt: no source of random bytes for this system");

pub fn random<const N: usize>() -> [u8; N] {
    let mut b = [0; N];
    fill(&mut b);
    b
}
