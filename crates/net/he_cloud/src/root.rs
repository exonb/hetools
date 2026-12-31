//! The directory while the program runs, and its files one by one.
use crate::ffi::*;
use std::collections::HashSet;
use std::ffi::c_void;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// data is handed over in pieces that begin at a multiple of this
const STEP: u64 = 4096;
/// more than was asked for goes along, up to this
const MORE: u64 = 4 << 20;
const PIECE: u64 = 1 << 20;
const BACKUP: u32 = 0x0200_0000;
const REPARSE: u32 = 0x0020_0000;
const EPOCH: i64 = 116_444_736_000_000_000;

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub name: String,
    pub dir: bool,
    pub size: u64,
    /// ns since 1970
    pub modified: u64,
    pub read_only: bool,
    /// which version it is, up to 256 bytes, never empty
    pub tag: Vec<u8>,
}

/// Where the files are. Paths are `a/b/c`, the directory itself is empty. Called on threads of its own, many at a time; somebody waits
/// for the answer, and gives up after a minute without any.
pub trait Source: Send + Sync + 'static {
    /// Everything in a directory; asked for when somebody looks into it, once, and again after `ask_again`. What is here already stays
    /// as it is.
    fn list(&self, path: &str) -> io::Result<Vec<Item>>;
    /// Hand the bytes from `at` to before `end` of that version to `give`, in pieces.
    fn read(&self, path: &str, tag: &[u8], at: u64, end: u64, give: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> io::Result<()>;
    /// Somebody removes it here: do the same where it is, or say no.
    fn remove(&self, path: &str, dir: bool) -> io::Result<()>;
    /// Somebody moves it; None: out of this directory.
    fn rename(&self, from: &str, to: Option<&str>, dir: bool) -> io::Result<()>;
}

struct Ctx {
    source: Arc<dyn Source>,
    dir: PathBuf,
    /// the directory as callbacks write it: without the drive
    prefix: String,
}

/// Connected as long as it lives.
pub struct Root {
    key: i64,
    _ctx: Arc<Ctx>,
}

pub(crate) fn wide(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain([0]).collect()
}

fn check(hr: Hr) -> io::Result<()> {
    match hr as u32 {
        _ if hr >= 0 => Ok(()),
        e if e >> 16 == 0x8007 => Err(io::Error::from_raw_os_error((e & 0xffff) as i32)),
        e => Err(io::Error::other(format!("0x{e:08x}"))),
    }
}

fn status(e: &io::Error) -> i32 {
    (match e.kind() {
        ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => 0xc000_cf18u32,
        ErrorKind::TimedOut | ErrorKind::ConnectionAborted | ErrorKind::NotConnected => 0xc000_cf11,
        ErrorKind::InvalidData => 0xc000_cf0e,
        ErrorKind::Unsupported => 0xc000_cf0a,
        ErrorKind::ResourceBusy => 0xc000_cf14,
        _ => 0xc000_cf12,
    }) as i32
}

/// Text that ends with 0.
unsafe fn text(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: as the caller says
    let s = unsafe { std::slice::from_raw_parts(p, (0..).take_while(|i| *p.add(*i) != 0).count()) };
    String::from_utf16_lossy(s)
}

/// A request, with what is needed after the callback has returned.
struct Asked {
    ctx: Arc<Ctx>,
    path: String,
    tag: Vec<u8>,
    size: u64,
    keys: (i64, i64, i64),
    flags: u32,
    rest: [i64; 4],
}

impl Ctx {
    /// The part of a path below the directory.
    fn below(&self, p: &str) -> Option<String> {
        let (head, rest) = (p.get(..self.prefix.len())?, p.get(self.prefix.len()..)?);
        (head.to_lowercase() == self.prefix.to_lowercase() && (rest.is_empty() || rest.starts_with('\\'))).then(|| rest.trim_start_matches('\\').replace('\\', "/"))
    }
}

impl Asked {
    unsafe fn new(i: *const CallbackInfo, p: *const CallbackParams) -> Option<Asked> {
        // SAFETY: both are valid during the callback; the context is an `Arc` that `Root` holds until it has been disconnected
        unsafe {
            let (i, p) = (&*i, &*p);
            let ctx = i.context as *const Ctx;
            Arc::increment_strong_count(ctx);
            let ctx = Arc::from_raw(ctx);
            let tag = if i.identity.is_null() { Vec::new() } else { std::slice::from_raw_parts(i.identity, i.identity_len as usize).to_vec() };
            let path = ctx.below(&text(i.path))?;
            Some(Asked { path, ctx, tag, size: i.file_size as u64, keys: (i.connection, i.transfer, i.request), flags: p.flags as u32, rest: p.rest })
        }
    }

    fn say(&self, kind: u32, size: u32, flags: u32, status: i32, [a, b, c]: [i64; 3]) -> io::Result<()> {
        let info = OpInfo { size: size_of::<OpInfo>() as u32, kind, connection: self.keys.0, transfer: self.keys.1, correlation: std::ptr::null(), status: std::ptr::null(), request: self.keys.2 };
        let mut p = OpParams { size, gap: 0, flags, status, a, b, c };
        // SAFETY: both structures are complete, and what they point to outlives the call
        check(unsafe { CfExecute(&info, &mut p) })
    }

    fn data(&self) {
        let (need, len) = (self.rest[0] as u64, self.rest[1] as u64);
        let from = need / STEP * STEP;
        let end = (need + len).max(from + MORE).next_multiple_of(STEP).min(self.size);
        let (mut at, mut hold) = (from, Vec::<u8>::new());
        // (what is over the last whole step waits for more, or for the end)
        let mut pass = |hold: &mut Vec<u8>, last: bool| {
            let n = if last { hold.len() } else { hold.len() / STEP as usize * STEP as usize };
            if n > 0 {
                self.say(TRANSFER_DATA, 40, 0, 0, [hold.as_ptr() as i64, at as i64, n as i64])?;
                at += n as u64;
                hold.drain(..n);
            }
            Ok::<_, io::Error>(())
        };
        let r = self.ctx.source.read(&self.path, &self.tag, from, end, &mut |b| {
            hold.extend(b);
            if hold.len() as u64 >= PIECE { pass(&mut hold, false) } else { Ok(()) }
        });
        let r = r.and_then(|()| pass(&mut hold, true)).and_then(|()| if at == end { Ok(()) } else { Err(ErrorKind::InvalidData.into()) });
        if let Err(e) = r {
            let rest = (need + len).min(self.size).next_multiple_of(STEP).saturating_sub(at).max(STEP);
            let _ = self.say(TRANSFER_DATA, 40, 0, status(&e), [0, at as i64, rest as i64]);
        }
    }

    fn placeholders(&self) {
        match self.ctx.source.list(&self.path) {
            Ok(mut all) => {
                let have: HashSet<String> = here(&at(&self.ctx.dir, &self.path)).into_iter().flatten().map(|h| h.0.to_lowercase()).collect();
                all.retain(|i| !have.contains(&i.name.to_lowercase()));
                let names: Vec<Vec<u16>> = all.iter().map(|i| wide(Path::new(&i.name))).collect();
                let mut c: Vec<Create> = all.iter().zip(&names).map(|(i, n)| create(i, n)).collect();
                let n = c.len();
                // that is all of it: nothing can be created in a directory that is not complete. (The uppermost can not be told to ask again,
                // and nothing is created there.)
                let flags = if self.path.is_empty() { 0 } else { 2 };
                let _ = self.say(TRANSFER_PLACEHOLDERS, 40, flags, 0, [n as i64, if n == 0 { 0 } else { c.as_mut_ptr() as i64 }, n as i64]);
            }
            Err(e) => drop(self.say(TRANSFER_PLACEHOLDERS, 40, 0, status(&e), [0; 3])),
        }
    }

    fn settle(&self, kind: u32, r: io::Result<()>) {
        let _ = self.say(kind, 16, 0, r.map_or_else(|e| status(&e), |()| 0), [0; 3]);
    }
}

fn meta(i: &Item) -> FsMeta {
    let t = i.modified as i64 / 100 + EPOCH;
    let attributes = match (i.dir, i.read_only) {
        (true, _) => 0x10,
        (_, true) => 0x1,
        _ => 0x80,
    };
    FsMeta { created: t, accessed: t, written: t, changed: t, attributes, size: i.size as i64 }
}

fn create(i: &Item, name: &[u16]) -> Create {
    // MARK_IN_SYNC
    Create { name: name.as_ptr(), meta: meta(i), identity: i.tag.as_ptr(), identity_len: i.tag.len() as u32, flags: 2, result: 0, usn: 0 }
}

unsafe fn later(i: *const CallbackInfo, p: *const CallbackParams, f: impl FnOnce(Asked) + Send + 'static) {
    // SAFETY: as in `Asked::new`
    if let Some(a) = unsafe { Asked::new(i, p) } {
        std::thread::spawn(move || f(a));
    }
}

unsafe extern "system" fn on_data(i: *const CallbackInfo, p: *const CallbackParams) {
    // SAFETY: called by the system with what it promises
    unsafe { later(i, p, |a| a.data()) }
}

unsafe extern "system" fn on_list(i: *const CallbackInfo, p: *const CallbackParams) {
    // SAFETY: as above
    unsafe { later(i, p, |a| a.placeholders()) }
}

unsafe extern "system" fn on_delete(i: *const CallbackInfo, p: *const CallbackParams) {
    // SAFETY: as above
    unsafe { later(i, p, |a| a.settle(ACK_DELETE, if a.flags & 2 != 0 { Ok(()) } else { a.ctx.source.remove(&a.path, a.flags & 1 != 0) })) }
}

unsafe extern "system" fn on_rename(i: *const CallbackInfo, p: *const CallbackParams) {
    // SAFETY: the target is a text that ends with 0, valid during the callback
    unsafe {
        let to = text((*p).rest[0] as *const u16);
        later(i, p, move |a| {
            let to = a.ctx.below(&to).filter(|_| a.flags & 4 != 0);
            // (into this directory: nothing of ours yet)
            let r = if a.flags & 2 == 0 { Ok(()) } else { a.ctx.source.rename(&a.path, to.as_deref(), a.flags & 1 != 0) };
            a.settle(ACK_RENAME, r);
        })
    }
}

impl Root {
    /// `dir`: registered, on a disk with NTFS.
    pub fn connect(dir: &Path, source: Arc<dyn Source>) -> io::Result<Root> {
        // SAFETY: only what this process sees of such files changes: all of it
        unsafe { RtlSetProcessPlaceholderCompatibilityMode(2) };
        let full = dir.to_string_lossy();
        let prefix = full.split_once(':').map_or(&*full, |x| x.1).trim_end_matches('\\').to_string();
        let ctx = Arc::new(Ctx { source, dir: dir.into(), prefix });
        let one = |kind, f| Registration { kind, f: Some(f) };
        let table = [one(FETCH_DATA, on_data as Callback), one(FETCH_PLACEHOLDERS, on_list), one(NOTIFY_DELETE, on_delete), one(NOTIFY_RENAME, on_rename), Registration { kind: NONE, f: None }];
        let mut key = 0;
        // SAFETY: the table ends as it should; the context lives in the `Root` until it is disconnected. With full paths.
        check(unsafe { CfConnectSyncRoot(wide(dir).as_ptr(), table.as_ptr(), Arc::as_ptr(&ctx) as *const c_void, 4, &mut key) })?;
        Ok(Root { key, _ctx: ctx })
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        // SAFETY: connected by us; returns when no callback runs any more
        unsafe { CfDisconnectSyncRoot(self.key) };
    }
}

// ---------------------------------------------------------------- one file

#[derive(Clone, Debug, PartialEq)]
pub struct State {
    /// None: an ordinary file that the program has not taken yet
    pub tag: Option<Vec<u8>>,
    pub in_sync: bool,
    /// all of it is on this disk
    pub whole: bool,
    /// it is to stay here, whatever happens
    pub pinned: bool,
    /// its room is wanted back
    pub unpinned: bool,
}

/// `a/b/c` below the directory.
pub fn at(dir: &Path, path: &str) -> PathBuf {
    path.split('/').filter(|n| !n.is_empty()).fold(dir.to_path_buf(), |p, n| p.join(n))
}

/// What is on this disk of a directory: name, whether a directory. Nobody is asked for more.
pub fn here(dir: &Path) -> io::Result<Vec<(String, bool)>> {
    // SAFETY: plain numbers
    let mut f: Found = unsafe { std::mem::zeroed() };
    // names only; large fetches, on disk only
    // SAFETY: a text that ends with 0 and room for one entry
    let h = unsafe { FindFirstFileExW(wide(&dir.join("*")).as_ptr(), 1, &mut f, 0, std::ptr::null(), 2 | 4) };
    if h as isize == -1 {
        return Err(io::Error::last_os_error());
    }
    let mut all = Vec::new();
    loop {
        let n = f.name.iter().position(|c| *c == 0).unwrap_or(f.name.len());
        if let Some(n) = String::from_utf16(&f.name[..n]).ok().filter(|n| n != "." && n != "..") {
            all.push((n, f.attributes & 0x10 != 0));
        }
        // SAFETY: a search of ours that is open
        if unsafe { FindNextFileW(h, &mut f) } == 0 {
            break;
        }
    }
    // SAFETY: as above, and not used any more
    unsafe { FindClose(h) };
    Ok(all)
}

/// The next one who looks into this directory of ours is to see what is new there.
pub fn ask_again(p: &Path) -> io::Result<()> {
    if fs::symlink_metadata(p)?.file_attributes() & 0x40_0000 != 0 {
        return Ok(());
    }
    let f = directory(p)?;
    // SAFETY: an open handle; nothing else is changed
    check(unsafe { CfUpdatePlaceholder(f.as_raw_handle() as Handle, std::ptr::null(), std::ptr::null(), 0, std::ptr::null(), 0, 8, std::ptr::null_mut(), std::ptr::null_mut()) })
}

/// Everyone is denied to create files (2) and directories (4), in this directory alone.
const CLOSED: [u8; 20] = [1, 0, 20, 0, 6, 0, 0, 0, 1, 1, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0];

/// Whether something can be created in this directory. What a [`Source`] lists appears all the same.
pub fn close(p: &Path, closed: bool) -> io::Result<()> {
    const DACL: u32 = 4;
    let f = OpenOptions::new().access_mode(0x6_0080).custom_flags(BACKUP | REPARSE).open(p)?;
    let h = f.as_raw_handle() as Handle;
    let (mut old, mut need) = (vec![0u8; 1024], 0);
    // SAFETY: an open handle, and room of the length that is said
    while unsafe { GetKernelObjectSecurity(h, DACL, old.as_mut_ptr(), old.len() as u32, &mut need) } == 0 {
        if need as usize <= old.len() {
            return Err(io::Error::last_os_error());
        }
        old.resize(need as usize, 0);
    }
    // the list: 8 bytes of head (length at 2, count at 4), then the entries, those that deny first
    let two = |b: &[u8], i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
    let from = u32::from_le_bytes([old[16], old[17], old[18], old[19]]) as usize;
    if from == 0 {
        return Err(ErrorKind::Unsupported.into());
    }
    let list = &old[from..from + two(&old, from + 2) as usize];
    let (count, rest) = (two(list, 4), &list[8..]);
    let (count, list) = match (rest.strip_prefix(&CLOSED[..]), closed) {
        (Some(_), true) | (None, false) => return Ok(()),
        (Some(r), false) => (count - 1, r.to_vec()),
        (None, true) => (count + 1, [&CLOSED[..], rest].concat()),
    };
    // it is in one piece, has a list, and as before what comes from above
    let control = 0x8004 | if two(&old, 2) & 0x400 != 0 { 0x500 } else { 0 } | two(&old, 2) & 0x1000;
    let mut new = vec![1, 0];
    new.extend(control.to_le_bytes());
    new.extend([0; 12]);
    new.extend(20u32.to_le_bytes());
    new.extend([old[from], 0]);
    new.extend((list.len() as u16 + 8).to_le_bytes());
    new.extend(count.to_le_bytes());
    new.extend([0; 2]);
    new.extend(list);
    // SAFETY: an open handle, and a complete description in one piece
    if unsafe { SetKernelObjectSecurity(h, DACL, new.as_ptr()) } == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// To change what the system knows about it (WRITE_DAC), whoever else has it open.
fn directory(p: &Path) -> io::Result<File> {
    OpenOptions::new().access_mode(0x4_0080).custom_flags(BACKUP | REPARSE).open(p)
}

fn look(p: &Path) -> io::Result<File> {
    OpenOptions::new().access_mode(0x80).custom_flags(BACKUP | REPARSE).open(p)
}

pub fn state(p: &Path) -> io::Result<State> {
    let f = look(p)?;
    let a = f.metadata()?.file_attributes();
    // SAFETY: plain numbers
    let mut b: Basic = unsafe { std::mem::zeroed() };
    let mut used = 0;
    // SAFETY: an open handle, and a structure of the length that is said
    let hr = unsafe { CfGetPlaceholderInfo(f.as_raw_handle() as Handle, 0, (&raw mut b).cast(), size_of::<Basic>() as u32, &mut used) };
    let tag = match hr as u32 {
        // not a cloud file
        0x8007_0178 => None,
        _ => {
            check(hr)?;
            Some(b.identity[..(b.identity_len as usize).min(b.identity.len())].to_vec())
        }
    };
    Ok(State { in_sync: tag.is_some() && b.in_sync == 1, tag, whole: a & 0x40_1000 == 0, pinned: a & 0x8_0000 != 0, unpinned: a & 0x10_0000 != 0 })
}

/// A file that nobody else has open, or the error that somebody has.
struct Alone(Handle);

impl Alone {
    fn open(p: &Path) -> io::Result<Alone> {
        let mut h = std::ptr::null_mut();
        // exclusive, to write
        // SAFETY: a text that ends with 0, and room for a handle
        check(unsafe { CfOpenFileWithOplock(wide(p).as_ptr(), 3, &mut h) })?;
        Ok(Alone(h))
    }
}

impl Drop for Alone {
    fn drop(&mut self) {
        // SAFETY: opened by us
        unsafe { CfCloseHandle(self.0) };
    }
}

/// What a file looked like when it was brought away.
pub fn stamp(p: &Path) -> io::Result<(u64, u64)> {
    let m = fs::symlink_metadata(p)?;
    Ok((m.len(), m.last_write_time()))
}

fn unchanged(p: &Path, was: Option<(u64, u64)>) -> io::Result<()> {
    if was.is_none_or(|w| stamp(p).is_ok_and(|s| s == w)) { Ok(()) } else { Err(io::Error::new(ErrorKind::ResourceBusy, "it was changed meanwhile")) }
}

/// It is now there as it is here, as the version `tag`; `was`: only if it still looks like that. An ordinary file or directory becomes one
/// of ours.
pub fn mark(p: &Path, tag: &[u8], was: Option<(u64, u64)>) -> io::Result<()> {
    let known = state(p)?.tag.is_some();
    if p.is_dir() && !known {
        let f = directory(p)?;
        // SAFETY: an open handle and a tag of that length; no other pointer is needed
        return check(unsafe { CfConvertToPlaceholder(f.as_raw_handle() as Handle, tag.as_ptr(), tag.len() as u32, 1 | 4, std::ptr::null_mut(), std::ptr::null_mut()) });
    }
    let h = Alone::open(p)?;
    unchanged(p, was)?;
    // SAFETY: an open handle and a tag of that length; no other pointer is needed
    check(unsafe {
        if known {
            CfUpdatePlaceholder(h.0, std::ptr::null(), tag.as_ptr(), tag.len() as u32, std::ptr::null(), 0, 2, std::ptr::null_mut(), std::ptr::null_mut())
        } else {
            CfConvertToPlaceholder(h.0, tag.as_ptr(), tag.len() as u32, 1, std::ptr::null_mut(), std::ptr::null_mut())
        }
    })
}

/// There is another version of it elsewhere: what is here goes, and is fetched when it is wanted. Only if nothing was changed here; or,
/// with `was`, if it was, but looks like that still (the program has brought it to safety).
pub fn update(p: &Path, new: &Item, was: Option<(u64, u64)>) -> io::Result<()> {
    let h = Alone::open(p)?;
    unchanged(p, was)?;
    let m = meta(new);
    if was.is_some() {
        // (what was changed can not be given back before it counts as brought away)
        // SAFETY: as below
        check(unsafe { CfUpdatePlaceholder(h.0, std::ptr::null(), new.tag.as_ptr(), new.tag.len() as u32, std::ptr::null(), 0, 2, std::ptr::null_mut(), std::ptr::null_mut()) })?;
    }
    // verify in sync, mark in sync, and give all of it back
    let flags = 1 | 2 | if new.dir { 0 } else { 4 };
    // SAFETY: an open handle, a structure and a tag of that length
    check(unsafe { CfUpdatePlaceholder(h.0, &m, new.tag.as_ptr(), new.tag.len() as u32, std::ptr::null(), 0, flags, std::ptr::null_mut(), std::ptr::null_mut()) })
}

/// Fetch all of it now.
pub fn fetch(p: &Path) -> io::Result<()> {
    let f = OpenOptions::new().read(true).custom_flags(REPARSE).open(p)?;
    // SAFETY: an open handle; -1: to the end
    check(unsafe { CfHydratePlaceholder(f.as_raw_handle() as Handle, 0, -1, 0, std::ptr::null_mut()) })
}

/// Free its room; refused when it has been changed here and not brought away.
pub fn give_back(p: &Path) -> io::Result<()> {
    let h = Alone::open(p)?;
    // SAFETY: as above
    check(unsafe { CfDehydratePlaceholder(h.0, 0, -1, 0, std::ptr::null_mut()) })
}

/// Tell `f` what has changed below `dir`, as `a/b/c`, until it returns false; None: too much at once, look at everything. Files that
/// were removed are among them.
pub fn watch(dir: &Path, mut f: impl FnMut(Option<&str>) -> bool) -> io::Result<()> {
    let d = OpenOptions::new().access_mode(1).custom_flags(BACKUP).open(dir)?;
    let mut b = vec![0u32; 16 << 10];
    loop {
        let mut n = 0;
        // names, attributes, size, last write
        // SAFETY: an open directory and a buffer of that length, aligned as wanted
        let ok = unsafe { ReadDirectoryChangesW(d.as_raw_handle() as Handle, b.as_mut_ptr().cast(), (b.len() * 4) as u32, 1, 0x1f, &mut n, std::ptr::null_mut(), std::ptr::null()) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        if n == 0 {
            if !f(None) {
                return Ok(());
            }
            continue;
        }
        let mut at = 0;
        loop {
            // next (bytes), what, length of the name (bytes), name
            let (next, len) = (b[at] as usize, b[at + 2] as usize / 2);
            let name: Vec<u16> = (0..len).map(|i| (b[at + 3 + i / 2] >> (16 * (i % 2))) as u16).collect();
            if !f(Some(&PathBuf::from(std::ffi::OsString::from_wide(&name)).to_string_lossy().replace('\\', "/"))) {
                return Ok(());
            }
            if next == 0 {
                break;
            }
            at += next / 4;
        }
    }
}
