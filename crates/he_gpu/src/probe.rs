//! A kernel's first run on a device, in a child process (DESIGN.md, Failing safely): a driver that crashes on a module takes
//! the child with it, not the program. The child is this executable; a constructor serves the trial before `main`. Passed
//! trials are remembered in files that count only when they are exactly what would be written now.

use crate::lane::Ctx;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::*};
use std::time::Duration;

const ENV: &str = "HE_GPU_PROBE";
/// the protocol's version, as the variable's value and at the head of both messages
const TOKEN: &str = "trial-1";
const MAGIC: u32 = 0x6865_7031;
/// the child gives up after this long; the parent a little later
const CHILD_S: u64 = 30;
pub const GIVE_UP_S: f64 = 40.0;

/// A buffer of the trial: its first words' contents, its size, and whether its words come back.
pub struct Bind {
    pub up: Vec<u32>,
    pub words: usize,
    pub down: bool,
}

/// `groups` 0: the module is only compiled.
pub struct Job {
    pub spirv: Vec<u32>,
    pub n: u32,
    pub groups: u32,
    pub binds: Vec<Bind>,
}

static HOOKED: AtomicBool = AtomicBool::new(false);

extern "C" fn before_main() {
    HOOKED.store(true, Relaxed);
    if std::env::var_os(ENV).is_some_and(|v| v == TOKEN) {
        os::quiet();
        // a thread of its own: the compiler of a driver may need more stack than the main thread of a program has
        let r = std::thread::Builder::new().stack_size(16 << 20).spawn(serve).map(|t| t.join());
        os::leave(if matches!(r, Ok(Ok(Ok(())))) { 0 } else { 1 });
    }
}

#[cfg(any(windows, target_os = "linux"))]
#[used]
#[cfg_attr(windows, link_section = ".CRT$XCU")]
#[cfg_attr(target_os = "linux", link_section = ".init_array")]
static BEFORE_MAIN: extern "C" fn() = before_main;
#[cfg(not(any(windows, target_os = "linux")))]
static BEFORE_MAIN: extern "C" fn() = before_main;

/// Whether a child of this executable would serve a trial: anything else would run the program a second time.
pub fn able() -> bool {
    // the reference also keeps the constructor in the link
    std::hint::black_box(&BEFORE_MAIN);
    HOOKED.load(Relaxed) && std::env::var_os(ENV).is_none() && os::in_executable(before_main as *const std::ffi::c_void)
}

fn as_bytes(w: &[u32]) -> &[u8] {
    crate::types::bytes(w)
}

fn read_words(r: &mut impl Read, n: usize) -> std::io::Result<Vec<u32>> {
    let mut v = vec![0u32; n];
    // SAFETY: the words' own bytes; any bit pattern is a u32
    r.read_exact(unsafe { std::slice::from_raw_parts_mut(v.as_mut_ptr() as *mut u8, n * 4) })?;
    Ok(v)
}

/// The child: one job from stdin, its results to stdout ([MAGIC, 0], the words of the `down` buffers; or [MAGIC, length], a
/// message).
fn serve() -> Result<(), String> {
    let io = |e: std::io::Error| e.to_string();
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(CHILD_S));
        os::leave(4)
    });
    let mut inp = std::io::stdin().lock();
    let h = read_words(&mut inp, 5).map_err(io)?;
    if h[0] != MAGIC {
        return Err("not a trial".into());
    }
    let (n, groups) = (h[3], h[4]);
    let shape = read_words(&mut inp, h[2] as usize * 3).map_err(io)?;
    let spirv = read_words(&mut inp, h[1] as usize).map_err(io)?;
    let mut binds = Vec::new();
    for s in shape.chunks_exact(3) {
        binds.push(Bind { up: read_words(&mut inp, s[0] as usize).map_err(io)?, words: s[1] as usize, down: s[2] != 0 });
    }
    drop(inp);
    // the parent keeps the pipe open while it waits: its end is the parent's
    std::thread::spawn(|| {
        let _ = std::io::stdin().read(&mut [0]);
        os::leave(3)
    });
    let r = Ctx::new(&std::env::var("HE_GPU").unwrap_or_default()).and_then(|mut c| c.trial(&Job { spirv, n, groups, binds }));
    let mut out = std::io::stdout().lock();
    match &r {
        Ok(bufs) => {
            out.write_all(as_bytes(&[MAGIC, 0])).map_err(io)?;
            for b in bufs {
                out.write_all(as_bytes(b)).map_err(io)?;
            }
        }
        Err(e) => {
            out.write_all(as_bytes(&[MAGIC, e.len().max(1) as u32])).map_err(io)?;
            out.write_all(if e.is_empty() { b"?" } else { e.as_bytes() }).map_err(io)?;
        }
    }
    out.flush().map_err(io)
}

/// Run `job` in a child: the words of its `down` buffers, or what went wrong.
pub fn run(job: &Job) -> Result<Vec<Vec<u32>>, String> {
    let mut cmd = Command::new(os::executable()?);
    cmd.env(ENV, TOKEN).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    os::no_window(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| format!("no child process: {e}"))?;
    let (mut to, from) = (child.stdin.take(), child.stdout.take());
    let talk = || -> std::io::Result<Result<Vec<Vec<u32>>, String>> {
        let none = || std::io::Error::other("no pipe");
        let to = to.as_mut().ok_or_else(none)?;
        let mut from = from.ok_or_else(none)?;
        to.write_all(as_bytes(&[MAGIC, job.spirv.len() as u32, job.binds.len() as u32, job.n, job.groups]))?;
        for b in &job.binds {
            to.write_all(as_bytes(&[b.up.len() as u32, b.words as u32, b.down as u32]))?;
        }
        to.write_all(as_bytes(&job.spirv))?;
        for b in &job.binds {
            to.write_all(as_bytes(&b.up))?;
        }
        to.flush()?;
        let h = read_words(&mut from, 2)?;
        if h[0] != MAGIC {
            return Ok(Err("the child process is not one of he_gpu".into()));
        }
        if h[1] != 0 {
            let mut m = Vec::new();
            from.take(h[1].min(4096) as u64).read_to_end(&mut m)?;
            return Ok(Err(String::from_utf8_lossy(&m).into_owned()));
        }
        if job.groups == 0 {
            return Ok(Ok(Vec::new()));
        }
        Ok(Ok(job.binds.iter().filter(|b| b.down).map(|b| read_words(&mut from, b.words)).collect::<std::io::Result<_>>()?))
    };
    let r = talk();
    drop(to);
    let end = child.wait();
    r.unwrap_or_else(|_| {
        Err(match end {
            Ok(s) if s.code() == Some(4) => "the driver hung on it in a trial".to_string(),
            Ok(s) => format!("the driver crashed on it in a trial ({s})"),
            Err(e) => format!("its trial was lost: {e}"),
        })
    })
}

// ---- passed trials ----

fn fnv(b: &[u8], seed: u64) -> u64 {
    b.iter().fold(seed ^ 0xcbf2_9ce4_8422_2325, |h, &x| (h ^ x as u64).wrapping_mul(0x100_0000_01b3))
}

/// What the file of a passed trial says: everything the verdict depends on.
pub fn record(device: &str, name: &str, spirv: &[u32]) -> String {
    let b = as_bytes(spirv);
    format!("he_gpu {TOKEN}\n{device}\n{name} {} words {:016x}{:016x}\npassed\n", spirv.len(), fnv(b, 0), fnv(b, 0x9e37_79b9_7f4a_7c15))
}

fn file(rec: &str) -> Option<PathBuf> {
    let dir = match std::env::var_os("HE_GPU_CACHE") {
        Some(d) if d.is_empty() || d == "off" || d == "0" => return None,
        Some(d) => PathBuf::from(d),
        None => {
            let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
            let base = if cfg!(windows) { var("LOCALAPPDATA") } else { var("XDG_CACHE_HOME").or_else(|| var("HOME").map(|h| h.join(".cache"))) };
            base?.join("he_gpu")
        }
    };
    Some(dir.join(format!("{:016x}", fnv(rec.as_bytes(), 0))))
}

pub fn passed(rec: &str) -> bool {
    file(rec).and_then(|f| std::fs::read(f).ok()).is_some_and(|b| b == rec.as_bytes())
}

pub fn remember(rec: &str) {
    if let Some(f) = file(rec) {
        let _ = f.parent().map(std::fs::create_dir_all);
        let _ = std::fs::write(f, rec);
    }
}

pub fn forget(rec: &str) {
    if let Some(f) = file(rec) {
        let _ = std::fs::remove_file(f);
    }
}

#[cfg(windows)]
mod os {
    use std::ffi::{c_char, c_void};
    use std::os::windows::process::CommandExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn SetErrorMode(mode: u32) -> u32;
        fn GetCurrentProcess() -> *mut c_void;
        fn TerminateProcess(p: *mut c_void, code: u32) -> i32;
        fn GetModuleHandleA(name: *const c_char) -> *mut c_void;
        fn GetModuleHandleExA(flags: u32, at: *const c_void, out: *mut *mut c_void) -> i32;
    }
    /// no message box when the driver crashes
    pub fn quiet() {
        // SAFETY: SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX
        unsafe { SetErrorMode(0x8003) };
    }
    /// end now, without the exit handlers of the driver
    pub fn leave(code: i32) -> ! {
        // SAFETY: this process's own pseudo handle
        unsafe { TerminateProcess(GetCurrentProcess(), code as u32) };
        std::process::abort()
    }
    pub fn in_executable(f: *const c_void) -> bool {
        let mut m = std::ptr::null_mut();
        // SAFETY: FROM_ADDRESS | UNCHANGED_REFCOUNT with an address of this module
        unsafe { GetModuleHandleExA(6, f, &mut m) != 0 && m == GetModuleHandleA(std::ptr::null()) }
    }
    pub fn executable() -> Result<std::path::PathBuf, String> {
        std::env::current_exe().map_err(|e| e.to_string())
    }
    /// CREATE_NO_WINDOW, ABOVE_NORMAL_PRIORITY_CLASS: a short job the lane waits for, beside pools that fill every core
    pub fn no_window(c: &mut std::process::Command) {
        c.creation_flags(0x0800_0000 | 0x8000);
    }
}

#[cfg(target_os = "linux")]
mod os {
    use std::ffi::{c_char, c_int, c_ulong, c_void};
    #[repr(C)]
    struct DlInfo {
        fname: *const c_char,
        fbase: *mut c_void,
        sname: *const c_char,
        saddr: *mut c_void,
    }
    #[link(name = "dl")]
    extern "C" {
        fn dladdr(at: *const c_void, out: *mut DlInfo) -> c_int;
        fn getauxval(t: c_ulong) -> c_ulong;
        fn _exit(code: c_int) -> !;
    }
    pub fn quiet() {}
    /// end now, without the exit handlers of the driver
    pub fn leave(code: i32) -> ! {
        // SAFETY: the C library's own
        unsafe { _exit(code) }
    }
    pub fn in_executable(f: *const c_void) -> bool {
        let base = |at: *const c_void| {
            let mut i = DlInfo { fname: std::ptr::null(), fbase: std::ptr::null_mut(), sname: std::ptr::null(), saddr: std::ptr::null_mut() };
            // SAFETY: any address may be asked for; the structure outlives the call
            (unsafe { dladdr(at, &mut i) } != 0 && !i.fbase.is_null()).then_some(i.fbase)
        };
        // SAFETY: AT_PHDR = 3: the program headers of the executable, inside its image
        let exe = unsafe { getauxval(3) } as *const c_void;
        base(f).is_some_and(|b| base(exe) == Some(b))
    }
    /// the running image, also when its file has been replaced since
    pub fn executable() -> Result<std::path::PathBuf, String> {
        Ok("/proc/self/exe".into())
    }
    pub fn no_window(_: &mut std::process::Command) {}
}

#[cfg(not(any(windows, target_os = "linux")))]
mod os {
    pub fn quiet() {}
    pub fn leave(code: i32) -> ! {
        std::process::exit(code)
    }
    pub fn in_executable(_: *const std::ffi::c_void) -> bool {
        false
    }
    pub fn executable() -> Result<std::path::PathBuf, String> {
        Err("no trials on this system".into())
    }
    pub fn no_window(_: &mut std::process::Command) {}
}
