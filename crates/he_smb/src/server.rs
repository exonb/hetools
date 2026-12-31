//! Connections, sessions, open files; one request at a time per thread, as many threads as there are requests under way.
use crate::info;
use crate::ntlm::{hint, Login, Step};
use crate::wire::{fits, path_in, status, status_of, time_in, time_out, At, Put};
use crate::{Files, Meta, Open};
use he_hash::sha256::hmac_sha256;
use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::{Duration, SystemTime};

/// one read, one write, one listing
const MOST: u32 = 1 << 20;
const HEAD: usize = 64;
/// threads that wait for more
const SPARE: usize = 4;
const THREADS: usize = 64;
const DIALECT: u16 = 0x210;
/// larger reads and writes than 64 KB
const CAPS: u32 = 4;
/// signatures: possible and necessary
const MODE: u16 = 3;

mod cmd {
    pub const NEGOTIATE: u16 = 0;
    pub const SESSION_SETUP: u16 = 1;
    pub const LOGOFF: u16 = 2;
    pub const TREE_CONNECT: u16 = 3;
    pub const TREE_DISCONNECT: u16 = 4;
    pub const CREATE: u16 = 5;
    pub const CLOSE: u16 = 6;
    pub const FLUSH: u16 = 7;
    pub const READ: u16 = 8;
    pub const WRITE: u16 = 9;
    pub const LOCK: u16 = 10;
    pub const IOCTL: u16 = 11;
    pub const CANCEL: u16 = 12;
    pub const ECHO: u16 = 13;
    pub const QUERY_DIRECTORY: u16 = 14;
    pub const CHANGE_NOTIFY: u16 = 15;
    pub const QUERY_INFO: u16 = 16;
    pub const SET_INFO: u16 = 17;
    pub const OPLOCK_BREAK: u16 = 18;
}

const ASYNC: u32 = 2;
const RELATED: u32 = 4;
const SIGNED: u32 = 8;

/// Who may come in, and what there is to see.
pub struct Door {
    pub user: String,
    pub password: String,
    pub files: Arc<dyn Files>,
    /// name of a share -> the directory it shows, if there is such a share
    pub shares: Box<dyn Fn(&str) -> Option<String> + Send + Sync>,
}

/// Serve those who connect, on threads of their own, for as long as the program runs.
pub fn serve(l: TcpListener, door: Door) {
    let mut guid = [0; 16];
    guid.copy_from_slice(&secret()[..16]);
    let hub = Arc::new(Hub { door, guid, conns: Mutex::default(), count: AtomicU64::new(1) });
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(s) = s else {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            };
            let hub = hub.clone();
            std::thread::spawn(move || {
                if let Ok(c) = Conn::new(s, hub.clone()) {
                    lk(&hub.conns).push(Arc::downgrade(&c));
                    let _ = c.run();
                    c.end();
                }
            });
        }
    });
}

fn lk<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Bytes that nobody can guess: the keys of the hash maps of the standard library come from the system.
fn secret() -> [u8; 32] {
    use std::hash::{BuildHasher, Hasher};
    let mut b = [0u8; 32];
    for (i, b) in b.chunks_exact_mut(8).enumerate() {
        let mut h = std::hash::RandomState::new().build_hasher();
        h.write_usize(i);
        b.copy_from_slice(&h.finish().to_le_bytes());
    }
    hmac_sha256(&b, &now().to_le_bytes())
}

fn now() -> u64 {
    time_out(SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64))
}

struct Hub {
    door: Door,
    guid: [u8; 16],
    conns: Mutex<Vec<Weak<Conn>>>,
    count: AtomicU64,
}

/// somebody waits for a change in a directory
struct Watch {
    session: u64,
    message: u64,
    id: u64,
    file: u64,
    dir: String,
    below: bool,
}

struct Handle {
    path: Mutex<String>,
    tree: u32,
    dir: bool,
    write: bool,
    /// opened when it is first read or written
    file: Mutex<Option<Arc<dyn Open>>>,
    /// size as this handle has made it
    size: Mutex<Option<u64>>,
    /// time to be set when it is closed
    stamp: Mutex<Option<u64>>,
    leaving: AtomicBool,
    /// the client keeps what it reads
    kept: AtomicBool,
    list: Mutex<Option<Listing>>,
}

struct Listing {
    all: Vec<(String, Meta)>,
    at: usize,
}

#[derive(Default)]
struct Books {
    logins: HashMap<u64, Login>,
    keys: HashMap<u64, [u8; 16]>,
    /// by number: directory it shows; None: the pipes, of which there are none
    trees: HashMap<u32, Option<String>>,
    open: HashMap<u64, Arc<Handle>>,
    watches: Vec<Watch>,
}

struct Conn {
    hub: Arc<Hub>,
    from: TcpStream,
    to: Mutex<TcpStream>,
    books: Mutex<Books>,
    work: Mutex<(VecDeque<Vec<u8>>, usize, usize, bool)>,
    more: Condvar,
}

/// What belongs to the request before in the same message.
#[derive(Default)]
struct Chain {
    session: u64,
    tree: u32,
    file: u64,
    failed: u32,
    /// it was done, but
    but: u32,
}

type Reply = Result<Vec<u8>, u32>;

/// Head of an answer to the request `h`.
fn head(h: &[u8], status: u32, session: u64, tree: u32) -> Vec<u8> {
    let mut o = b"\xfeSMB".to_vec();
    let credits = h.u16(14).clamp(1, 512);
    o.p16(64).p16(h.u16(6)).p32(status).p16(h.u16(12)).p16(credits).p32(1 | h.u32(16) & RELATED).p32(0);
    o.p64(h.u64(24)).p32(0xfeff).p32(tree).p64(session);
    o.resize(HEAD, 0);
    o
}

fn sign(m: &mut [u8], key: &[u8; 16]) {
    let f = m.u32(16) | SIGNED;
    m[16..20].copy_from_slice(&f.to_le_bytes());
    m[48..64].fill(0);
    let s = hmac_sha256(key, m);
    m[48..64].copy_from_slice(&s[..16]);
}

fn signed(m: &[u8], key: &[u8; 16]) -> bool {
    let mut b = m.to_vec();
    b[48..64].fill(0);
    let s = hmac_sha256(key, &b);
    m.u32(16) & SIGNED != 0 && s[..16].iter().zip(&m[48..64]).fold(0, |a, (x, y)| a | (x ^ y)) == 0
}

/// `n` bytes at `at` of the message.
fn part(m: &[u8], at: usize, n: usize) -> Result<&[u8], u32> {
    m.get(at..at.saturating_add(n)).ok_or(status::INVALID_PARAMETER)
}

/// An answer of the common shape: where the data are, how many, data.
fn data(d: &[u8]) -> Vec<u8> {
    let mut o = Vec::with_capacity(8 + d.len());
    o.p16(9).p16(HEAD as u16 + 8).p32(d.len() as u32).extend(d);
    o
}

fn failure() -> Vec<u8> {
    vec![9, 0, 0, 0, 0, 0, 0, 0, 0]
}

fn parent(p: &str) -> &str {
    p.rsplit_once('/').map_or("", |x| x.0)
}

fn join(a: &str, b: &str) -> String {
    if a.is_empty() || b.is_empty() { format!("{a}{b}") } else { format!("{a}/{b}") }
}

impl Handle {
    fn path(&self) -> String {
        lk(&self.path).clone()
    }

    fn file(&self, files: &dyn Files) -> io::Result<Arc<dyn Open>> {
        let mut g = lk(&self.file);
        if let Some(f) = &*g {
            return Ok(f.clone());
        }
        let f = files.open(&self.path(), self.write)?;
        *g = Some(f.clone());
        Ok(f)
    }

    fn meta(&self, files: &dyn Files) -> io::Result<Meta> {
        let mut m = files.meta(&self.path())?;
        m.size = lk(&self.size).unwrap_or(m.size);
        m.modified = lk(&self.stamp).unwrap_or(m.modified);
        Ok(m)
    }
}

impl Hub {
    /// Something at `path` has changed: tell those who watch, and those who keep what they have read of it (other than `by`).
    fn changed(&self, path: &str, by: Option<&Arc<Handle>>) {
        let conns: Vec<_> = {
            let mut g = lk(&self.conns);
            g.retain(|c| c.strong_count() > 0);
            g.iter().filter_map(Weak::upgrade).collect()
        };
        for c in conns {
            let (mut seen, mut stale) = (Vec::new(), Vec::new());
            {
                let mut b = lk(&c.books);
                let dir = parent(path);
                let hit = |w: &Watch| w.dir == dir || w.below && (w.dir.is_empty() || dir.strip_prefix(&w.dir).is_some_and(|r| r.starts_with('/')));
                if by.is_none() {
                    let (a, z) = std::mem::take(&mut b.watches).into_iter().partition(hit);
                    (seen, b.watches) = (a, z);
                }
                for (id, h) in &b.open {
                    if by.is_none_or(|x| !Arc::ptr_eq(x, h)) && h.kept.load(Relaxed) && *lk(&h.path) == path {
                        h.kept.store(false, Relaxed);
                        stale.push(*id);
                    }
                }
            }
            for id in stale {
                let mut o = b"\xfeSMB".to_vec();
                o.p16(64).p16(0).p32(0).p16(cmd::OPLOCK_BREAK).p16(0).p32(1).p32(0).p64(u64::MAX);
                o.resize(HEAD, 0);
                o.p16(24).p16(0).p32(0).p64(id).p64(id);
                let _ = c.send(&o);
            }
            for w in seen {
                c.told(&w, status::NOTIFY_ENUM_DIR);
            }
        }
    }
}

impl Conn {
    fn new(s: TcpStream, hub: Arc<Hub>) -> io::Result<Arc<Conn>> {
        s.set_nodelay(true)?;
        Ok(Arc::new(Conn { hub, to: Mutex::new(s.try_clone()?), from: s, books: Mutex::default(), work: Mutex::default(), more: Condvar::new() }))
    }

    fn send(&self, m: &[u8]) -> io::Result<()> {
        let mut o = Vec::with_capacity(m.len() + 4);
        o.extend((m.len() as u32).to_be_bytes());
        o.extend(m);
        lk(&self.to).write_all(&o)
    }

    fn run(self: &Arc<Self>) -> io::Result<()> {
        let mut r = io::BufReader::with_capacity(256 << 10, &self.from);
        let mut n = [0; 4];
        loop {
            r.read_exact(&mut n)?;
            let len = u32::from_be_bytes(n) as usize;
            if !(32..=MOST as usize + (64 << 10)).contains(&len) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let mut m = vec![0; len];
            r.read_exact(&mut m)?;
            if m.starts_with(b"\xffSMB") {
                // (an old greeting: go on with SMB 2)
                if m[4] != 0x72 {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                let mut o = head(&[0; HEAD], 0, 0, 0);
                o.extend(self.greeting(0x2ff));
                self.send(&o)?;
                continue;
            }
            if !m.starts_with(b"\xfeSMB") || len < HEAD + 2 {
                return Err(io::ErrorKind::InvalidData.into());
            }
            // (who somebody is has to be settled before what he wants)
            if m.u16(12) <= cmd::TREE_DISCONNECT || m.u16(12) == cmd::CANCEL { self.message(m)? } else { self.later(m) }
        }
    }

    fn later(self: &Arc<Self>, m: Vec<u8>) {
        let mut g = lk(&self.work);
        g.0.push_back(m);
        if g.1 >= g.0.len() || g.2 >= THREADS {
            return self.more.notify_one();
        }
        g.2 += 1;
        drop(g);
        let me = self.clone();
        std::thread::spawn(move || loop {
            let mut g = lk(&me.work);
            let m = loop {
                if let Some(m) = g.0.pop_front() {
                    break m;
                }
                if g.3 || g.1 >= SPARE {
                    g.2 -= 1;
                    return;
                }
                g.1 += 1;
                g = me.more.wait(g).unwrap_or_else(|e| e.into_inner());
                g.1 -= 1;
            };
            drop(g);
            if me.message(m).is_err() {
                let _ = me.from.shutdown(Shutdown::Both);
            }
        });
    }

    fn end(&self) {
        let _ = self.from.shutdown(Shutdown::Both);
        lk(&self.work).3 = true;
        self.more.notify_all();
        let open: Vec<_> = std::mem::take(&mut lk(&self.books).open).into_values().collect();
        open.iter().for_each(|h| drop(self.close(h)));
    }

    /// One or several requests that came together, answered together.
    fn message(self: &Arc<Self>, m: Vec<u8>) -> io::Result<()> {
        let (mut all, mut chain) = (Vec::new(), Chain::default());
        let mut rest = &m[..];
        loop {
            let next = rest.u32(20) as usize;
            if rest.len() < HEAD + 2 || !rest.starts_with(b"\xfeSMB") || next != 0 && (next < HEAD || next % 8 != 0 || next >= rest.len()) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let one = if next == 0 { rest } else { &rest[..next] };
            if let Some(mut o) = self.request(one, &mut chain) {
                if next != 0 {
                    o.resize(o.len().next_multiple_of(8), 0);
                    let n = o.len() as u32;
                    o[20..24].copy_from_slice(&n.to_le_bytes());
                }
                if let Some(k) = lk(&self.books).keys.get(&o.u64(40)) {
                    sign(&mut o, k);
                }
                all.extend(o);
            }
            if next == 0 {
                break;
            }
            rest = &rest[next..];
        }
        if all.is_empty() { Ok(()) } else { self.send(&all) }
    }

    fn request(self: &Arc<Self>, m: &[u8], chain: &mut Chain) -> Option<Vec<u8>> {
        let (what, related) = (m.u16(12), m.u32(16) & RELATED != 0);
        if !related {
            *chain = Chain { session: m.u64(40), tree: m.u32(36), file: u64::MAX, ..Chain::default() };
        }
        let key = lk(&self.books).keys.get(&chain.session).copied();
        if what == cmd::CANCEL {
            if key.is_some_and(|k| signed(m, &k)) {
                let mut b = lk(&self.books);
                let hit = |w: &Watch| if m.u32(16) & ASYNC != 0 { w.id == m.u64(32) } else { w.message == m.u64(24) };
                let (gone, stay) = std::mem::take(&mut b.watches).into_iter().partition(hit);
                b.watches = stay;
                drop(b);
                let gone: Vec<Watch> = gone;
                gone.iter().for_each(|w| self.told(w, status::CANCELLED));
            }
            return None;
        }
        let r = match what {
            cmd::NEGOTIATE => self.negotiate(m),
            cmd::SESSION_SETUP => {
                let (id, status, body) = self.login(m);
                let mut o = head(m, status, id, 0);
                o.extend(body);
                return Some(o);
            }
            _ => match key {
                None => Err(status::USER_SESSION_DELETED),
                Some(k) if !signed(m, &k) => Err(status::ACCESS_DENIED),
                _ if related && chain.failed != 0 => Err(chain.failed),
                Some(_) => self.answer(what, m, chain),
            },
        };
        let (status, body) = match r {
            Ok(b) => (std::mem::take(&mut chain.but), b),
            Err(s) => (s, failure()),
        };
        let (status, body) = if status == 0 && body.is_empty() { (status::PENDING, failure()) } else { (status, body) };
        chain.failed = if status >= 0xc000_0000 { status } else { 0 };
        let mut o = head(m, status, chain.session, chain.tree);
        if status == status::PENDING {
            let id = lk(&self.books).watches.iter().find(|w| w.message == m.u64(24)).map_or(0, |w| w.id);
            o[16..20].copy_from_slice(&(1 | ASYNC).to_le_bytes());
            o[32..40].copy_from_slice(&id.to_le_bytes());
        }
        o.extend(body);
        Some(o)
    }

    fn answer(self: &Arc<Self>, what: u16, m: &[u8], c: &mut Chain) -> Reply {
        let b = &m[HEAD..];
        let short = vec![4, 0, 0, 0];
        match what {
            cmd::LOGOFF => {
                let mut g = lk(&self.books);
                let open: Vec<_> = std::mem::take(&mut g.open).into_values().collect();
                g.trees.clear();
                drop(g);
                open.iter().for_each(|h| drop(self.close(h)));
                Ok(short)
            }
            cmd::ECHO => Ok(short),
            cmd::TREE_CONNECT => {
                let p = part(m, b.u16(4) as usize, b.u16(6) as usize)?.text();
                let name = p.rsplit('\\').next().unwrap_or_default();
                let pipes = name.eq_ignore_ascii_case("IPC$");
                let root = if pipes { None } else { Some((self.hub.door.shares)(name).ok_or(status::BAD_NETWORK_NAME)?) };
                c.tree = self.hub.count.fetch_add(1, Relaxed) as u32;
                lk(&self.books).trees.insert(c.tree, root);
                let mut o = Vec::new();
                o.p16(16).extend([1 + pipes as u8, 0]);
                o.p32(0x30).p32(0).p32(0x1f_01ff);
                Ok(o)
            }
            cmd::TREE_DISCONNECT => {
                let mut g = lk(&self.books);
                g.trees.remove(&c.tree);
                let gone: Vec<u64> = g.open.iter().filter(|x| x.1.tree == c.tree).map(|x| *x.0).collect();
                let gone: Vec<_> = gone.iter().filter_map(|i| g.open.remove(i)).collect();
                drop(g);
                gone.iter().for_each(|h| drop(self.close(h)));
                Ok(short)
            }
            cmd::IOCTL => self.control(m),
            _ => {
                let root = lk(&self.books).trees.get(&c.tree).cloned().ok_or(status::TREE_DELETED)?;
                match (what, root) {
                    (cmd::CREATE, None) => Err(status::NAME_NOT_FOUND),
                    (_, None) => Err(status::NOT_SUPPORTED),
                    (cmd::CREATE, Some(root)) => self.create(m, &root, c),
                    _ => self.with_file(what, m, c),
                }
            }
        }
    }

    // ---------------------------------------------------------------- hello and login

    fn greeting(&self, dialect: u16) -> Vec<u8> {
        let (mut o, h) = (Vec::new(), hint());
        o.p16(65).p16(MODE).p16(dialect).p16(0).extend(self.hub.guid);
        o.p32(CAPS).p32(MOST).p32(MOST).p32(MOST).p64(now()).p64(0).p16(HEAD as u16 + 64).p16(h.len() as u16).p32(0).extend(h);
        o
    }

    fn negotiate(&self, m: &[u8]) -> Reply {
        let b = &m[HEAD..];
        let has = (0..b.u16(2) as usize).any(|i| b.u16(36 + 2 * i) == DIALECT);
        if has { Ok(self.greeting(DIALECT)) } else { Err(status::NOT_SUPPORTED) }
    }

    fn login(&self, m: &[u8]) -> (u64, u32, Vec<u8>) {
        let (b, door) = (&m[HEAD..], &self.hub.door);
        let mut id = m.u64(40);
        let Ok(token) = part(m, b.u16(12) as usize, b.u16(14) as usize) else { return (id, status::INVALID_PARAMETER, failure()) };
        let mut g = lk(&self.books);
        if id == 0 || !g.logins.contains_key(&id) && !g.keys.contains_key(&id) {
            if id != 0 {
                return (id, status::USER_SESSION_DELETED, failure());
            }
            id = u64::from_le_bytes(std::array::from_fn(|i| secret()[i])) | 1;
        }
        let mut challenge = [0; 8];
        challenge.copy_from_slice(&secret()[..8]);
        let l = g.logins.entry(id).or_insert_with(|| Login::new(challenge));
        let body = |t: Vec<u8>| {
            let mut o = Vec::new();
            o.p16(9).p16(0).p16(HEAD as u16 + 8).p16(t.len() as u16).extend(t);
            o
        };
        match l.step(token, &door.user, &door.password, now()) {
            Step::More(t) => (id, status::MORE_PROCESSING, body(t)),
            Step::In(t, key) => {
                g.logins.remove(&id);
                // (a session that logs in again keeps its first key)
                g.keys.entry(id).or_insert(key);
                (id, 0, body(t))
            }
            Step::No => {
                g.logins.remove(&id);
                (id, status::LOGON_FAILURE, failure())
            }
        }
    }

    fn control(&self, m: &[u8]) -> Reply {
        let b = &m[HEAD..];
        let out = match b.u32(4) {
            // what the greeting really said, under a signature
            0x0014_0204 => {
                let mut o = Vec::new();
                o.p32(CAPS).extend(self.hub.guid);
                o.p16(MODE).p16(DIALECT);
                o
            }
            // names of other servers, network cards
            0x0006_0194 | 0x0006_01b0 => return Err(status::NOT_FOUND),
            0x0014_01fc => return Err(status::NOT_SUPPORTED),
            _ => return Err(status::INVALID_DEVICE_REQUEST),
        };
        let mut o = Vec::new();
        o.p16(49).p16(0).p32(b.u32(4)).extend(&b[8..24]);
        o.p32(HEAD as u32 + 48).p32(0).p32(HEAD as u32 + 48).p32(out.len() as u32).p32(0).p32(0).extend(out);
        Ok(o)
    }

    // ---------------------------------------------------------------- files

    fn create(&self, m: &[u8], root: &str, c: &mut Chain) -> Reply {
        let b = &m[HEAD..];
        let (oplock, access, how, options) = (b[3], b.u32(24), b.u32(36), b.u32(40));
        let name = path_in(part(m, b.u16(44) as usize, b.u16(46) as usize)?).ok_or(status::NAME_INVALID)?;
        let (path, files) = (join(root, &name), &*self.hub.door.files);
        // write, append, everything
        let write = access & (0x2 | 0x4 | 0x4000_0000 | 0x1000_0000) != 0;
        let gone = options & 0x1000 != 0;
        if !files.writable(&path) && (write || gone || access & 0x1_0000 != 0) {
            return Err(status::ACCESS_DENIED);
        }
        let there = match files.meta(&path) {
            Ok(m) => Some(m),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(status_of(&e)),
        };
        let (dir, no_dir) = (options & 1 != 0, options & 0x40 != 0);
        let (mut size, mut action) = (None, 1);
        let meta = match (there, how) {
            (Some(_), 2) => return Err(status::NAME_COLLISION),
            (Some(m), _) if m.dir && no_dir => return Err(status::IS_A_DIRECTORY),
            (Some(m), _) if !m.dir && dir => return Err(status::NOT_A_DIRECTORY),
            (Some(m), 0 | 4 | 5) if !m.dir => {
                files.open(&path, true).and_then(|f| f.resize(0).and_then(|()| f.sync())).map_err(|e| status_of(&e))?;
                self.hub.changed(&path, None);
                (size, action) = (Some(0), 3);
                Meta { size: 0, ..m }
            }
            (Some(m), _) => m,
            (None, 0 | 2 | 3 | 5) => {
                files.create(&path, dir).map_err(|e| self.missing(&path, &e))?;
                self.hub.changed(&path, None);
                action = 2;
                files.meta(&path).map_err(|e| status_of(&e))?
            }
            (None, _) => return Err(self.missing(&path, &io::ErrorKind::NotFound.into())),
        };
        // (shared, for reading; a writer keeps nothing back)
        let keeps = !meta.dir && !write && oplock != 0;
        let id = self.hub.count.fetch_add(1, Relaxed);
        let h = Handle {
            path: Mutex::new(path), tree: c.tree, dir: meta.dir, write: write && !meta.dir, file: Mutex::default(), size: Mutex::new(size),
            stamp: Mutex::default(), leaving: AtomicBool::new(gone), kept: AtomicBool::new(keeps), list: Mutex::default(),
        };
        lk(&self.books).open.insert(id, Arc::new(h));
        c.file = id;
        let mut o = Vec::new();
        o.p16(89).extend([keeps as u8, 0]);
        o.p32(action);
        info::times(&mut o, &meta);
        o.p64(meta.size.next_multiple_of(4096)).p64(meta.size).p32(info::attributes(&meta)).p32(0).p64(id).p64(id).p32(0).p32(0);
        Ok(o)
    }

    /// The file is not there, or not even its directory: programs want to know which.
    fn missing(&self, path: &str, e: &io::Error) -> u32 {
        let up = parent(path);
        let lost = e.kind() == io::ErrorKind::NotFound && !up.is_empty() && self.hub.door.files.meta(up).is_err_and(|e| e.kind() == io::ErrorKind::NotFound);
        if lost { status::PATH_NOT_FOUND } else { status_of(e) }
    }

    /// Finish what a handle has begun. The first thing that went wrong counts.
    fn close(&self, h: &Arc<Handle>) -> io::Result<()> {
        let (files, path) = (&*self.hub.door.files, h.path());
        let f = lk(&h.file).take();
        let mut r = match &f {
            Some(f) if h.write => f.sync(),
            _ => Ok(()),
        };
        drop(f);
        if h.leaving.load(Relaxed) {
            r = files.remove(&path, h.dir);
        } else if let Some(t) = lk(&h.stamp).take() {
            r = r.and(files.touch(&path, t));
        }
        if h.write || h.leaving.load(Relaxed) {
            self.hub.changed(&path, None);
        }
        r
    }

    fn with_file(self: &Arc<Self>, what: u16, m: &[u8], c: &mut Chain) -> Reply {
        let (b, files) = (&m[HEAD..], &*self.hub.door.files);
        let at = match what {
            cmd::READ | cmd::WRITE | cmd::SET_INFO => 16,
            cmd::QUERY_INFO => 24,
            _ => 8,
        };
        let id = match b.u64(at + 8) {
            u64::MAX => c.file,
            id => id,
        };
        c.file = id;
        let h = lk(&self.books).open.get(&id).cloned().ok_or(status::FILE_CLOSED)?;
        let bad = |e: io::Error| status_of(&e);
        match what {
            cmd::CLOSE => {
                let mut g = lk(&self.books);
                g.open.remove(&id);
                let (gone, stay): (Vec<Watch>, _) = std::mem::take(&mut g.watches).into_iter().partition(|w| w.file == id);
                g.watches = stay;
                drop(g);
                gone.iter().for_each(|w| self.told(w, status::NOTIFY_CLEANUP));
                self.close(&h).map_err(bad)?;
                let known = if b.u16(2) & 1 != 0 { h.meta(files).ok() } else { None };
                let mut o = Vec::new();
                o.p16(60).p16(known.is_some() as u16).p32(0);
                match known {
                    Some(m) => {
                        info::times(&mut o, &m);
                        o.p64(m.size.next_multiple_of(4096)).p64(m.size).p32(info::attributes(&m));
                    }
                    None => o.resize(60, 0),
                }
                Ok(o)
            }
            cmd::FLUSH => {
                if h.write {
                    h.file(files).and_then(|f| f.sync()).map_err(bad)?;
                }
                Ok(vec![4, 0, 0, 0])
            }
            cmd::LOCK => Ok(vec![4, 0, 0, 0]),
            cmd::READ => {
                if h.dir {
                    return Err(status::INVALID_DEVICE_REQUEST);
                }
                let n = b.u32(4).min(MOST) as usize;
                let mut o = Vec::with_capacity(16 + n);
                o.p16(17).p16(HEAD as u16 + 16).p32(0).p32(0).p32(0);
                o.resize(16 + n, 0);
                let got = h.file(files).and_then(|f| f.read(b.u64(8), &mut o[16..])).map_err(bad)?;
                if got == 0 && n > 0 || got < b.u32(32) as usize {
                    return Err(status::END_OF_FILE);
                }
                o.truncate(16 + got);
                o[4..8].copy_from_slice(&(got as u32).to_le_bytes());
                Ok(o)
            }
            cmd::WRITE => {
                if !h.write {
                    return Err(status::ACCESS_DENIED);
                }
                let (n, at) = (b.u32(4), b.u64(8));
                let d = part(m, b.u16(2) as usize, n as usize)?;
                let f = h.file(files).map_err(bad)?;
                let known = *lk(&h.size);
                let size = match known {
                    Some(s) => s,
                    None => h.meta(files).map_err(bad)?.size,
                };
                // (all ones: at the end)
                let at = if at == u64::MAX { size } else { at };
                f.write(at, d).map_err(bad)?;
                let mut g = lk(&h.size);
                *g = Some(g.unwrap_or(size).max(at + n as u64));
                drop(g);
                self.hub.changed(&h.path(), Some(&h));
                let mut o = Vec::new();
                o.p16(17).p16(0).p32(n).p32(0).p32(0);
                Ok(o)
            }
            cmd::QUERY_DIRECTORY => self.listing(m, &h),
            cmd::CHANGE_NOTIFY => {
                if !h.dir {
                    return Err(status::INVALID_PARAMETER);
                }
                let n = self.hub.count.fetch_add(1, Relaxed);
                lk(&self.books).watches.push(Watch { session: c.session, message: m.u64(24), id: n, file: id, dir: h.path(), below: b.u16(2) & 1 != 0 });
                Ok(Vec::new())
            }
            cmd::QUERY_INFO => self.query(b, &h, c),
            cmd::SET_INFO => {
                self.set(b[2], b[3], part(m, b.u16(8) as usize, b.u32(4) as usize)?, &h)?;
                Ok(vec![2, 0])
            }
            _ => Err(status::NOT_SUPPORTED),
        }
    }

    /// The end of a wait.
    fn told(&self, w: &Watch, status: u32) {
        let mut o = b"\xfeSMB".to_vec();
        o.p16(64).p16(0).p32(status).p16(cmd::CHANGE_NOTIFY).p16(0).p32(1 | ASYNC).p32(0).p64(w.message).p64(w.id).p64(w.session);
        o.resize(HEAD, 0);
        o.extend(if status >= 0xc000_0000 { failure() } else { data(&[]) });
        if let Some(k) = lk(&self.books).keys.get(&w.session) {
            sign(&mut o, k);
        }
        let _ = self.send(&o);
    }

    fn listing(&self, m: &[u8], h: &Handle) -> Reply {
        let b = &m[HEAD..];
        if !h.dir {
            return Err(status::INVALID_PARAMETER);
        }
        let (class, flags, most, dir) = (b[2], b[3], b.u32(28).min(MOST) as usize, h.path());
        let mut g = lk(&h.list);
        let first = g.is_none() || flags & 0x11 != 0;
        if first {
            let pattern = part(m, b.u16(24) as usize, b.u16(26) as usize)?.text();
            let mut all = self.hub.door.files.list(&dir).map_err(|e| status_of(&e))?;
            let own = Meta { dir: true, ..Meta::default() };
            all.splice(0..0, [(".".to_string(), own.clone()), ("..".to_string(), own)]);
            all.retain(|x| fits(&pattern, &x.0));
            *g = Some(Listing { all, at: 0 });
        }
        let Some(l) = g.as_mut() else { return Err(status::INVALID_PARAMETER) };
        if l.at >= l.all.len() {
            return Err(if first { status::NO_SUCH_FILE } else { status::NO_MORE_FILES });
        }
        let (mut o, mut last) = (Vec::new(), 0);
        while let Some((name, m)) = l.all.get(l.at) {
            let e = info::entry(class, name, &join(&dir, name), m).ok_or(status::INVALID_PARAMETER)?;
            let at = o.len().next_multiple_of(8);
            if at + e.len() > most {
                break;
            }
            if at > 0 {
                o.resize(at, 0);
                let n = (at - last) as u32;
                o[last..last + 4].copy_from_slice(&n.to_le_bytes());
            }
            last = at;
            o.extend(e);
            l.at += 1;
            if flags & 2 != 0 {
                break;
            }
        }
        if o.is_empty() { Err(status::INFO_LENGTH_MISMATCH) } else { Ok(data(&o)) }
    }

    fn query(&self, b: &[u8], h: &Handle, c: &mut Chain) -> Reply {
        let (files, most) = (&*self.hub.door.files, b.u32(4) as usize);
        let path = h.path();
        let mut o = match b[2] {
            1 => info::file(b[3], &h.meta(files).map_err(|e| status_of(&e))?, &path, h.leaving.load(Relaxed)),
            2 => {
                let room = if matches!(b[3], 3 | 7) { files.room(&path).map_err(|e| status_of(&e))? } else { (0, 0) };
                let name = lk(&self.books).trees.get(&h.tree).cloned().flatten().filter(|n| !n.is_empty()).unwrap_or_else(|| self.hub.door.user.clone());
                info::disk(b[3], &name, room)
            }
            3 => Some(info::security()),
            _ => None,
        }
        .ok_or(status::NOT_SUPPORTED)?;
        if o.len() > most {
            // (a name at the end may be cut, nothing else)
            if b[2] == 3 || !(b[2] == 1 && b[3] == 18 && most >= 100 || b[2] == 2 && b[3] == 1 && most >= 18) {
                return Err(if b[2] == 3 { status::BUFFER_TOO_SMALL } else { status::INFO_LENGTH_MISMATCH });
            }
            o.truncate(most);
            c.but = status::BUFFER_OVERFLOW;
        }
        Ok(data(&o))
    }

    fn set(&self, kind: u8, class: u8, d: &[u8], h: &Arc<Handle>) -> Result<(), u32> {
        let (files, path) = (&*self.hub.door.files, h.path());
        let bad = |e: io::Error| status_of(&e);
        if kind == 3 {
            return Ok(());
        }
        if kind != 1 {
            return Err(status::NOT_SUPPORTED);
        }
        if !files.writable(&path) {
            return Err(status::ACCESS_DENIED);
        }
        match class {
            4 => {
                if let Some(t) = time_in(d.u64(16)) {
                    *lk(&h.stamp) = Some(t);
                }
            }
            10 => {
                let name = path_in(part(d, 20, d.u32(16) as usize)?).ok_or(status::NAME_INVALID)?;
                let root = lk(&self.books).trees.get(&h.tree).cloned().flatten().ok_or(status::TREE_DELETED)?;
                let to = join(&root, &name);
                // (what is still on its way goes to the old name)
                let f = lk(&h.file).take();
                if let Some(f) = f.filter(|_| h.write) {
                    f.sync().map_err(bad)?;
                }
                files.rename(&path, &to, d.first() == Some(&1)).map_err(bad)?;
                let below = format!("{path}/");
                for h in lk(&self.books).open.values() {
                    let mut p = lk(&h.path);
                    if *p == path {
                        p.clone_from(&to);
                    } else if let Some(r) = p.strip_prefix(&below) {
                        *p = join(&to, r);
                    }
                }
                self.hub.changed(&path, None);
                self.hub.changed(&to, None);
            }
            13 | 64 => {
                let leave = d.first().is_some_and(|x| x & 1 != 0);
                if leave && h.dir && !files.list(&path).map_err(bad)?.is_empty() {
                    return Err(status::NOT_EMPTY);
                }
                h.leaving.store(leave, Relaxed);
            }
            // room set aside
            19 => {}
            20 => {
                if !h.write {
                    return Err(status::ACCESS_DENIED);
                }
                h.file(files).and_then(|f| f.resize(d.u64(0))).map_err(bad)?;
                *lk(&h.size) = Some(d.u64(0));
                self.hub.changed(&path, Some(h));
            }
            _ => return Err(status::NOT_SUPPORTED),
        }
        Ok(())
    }
}
