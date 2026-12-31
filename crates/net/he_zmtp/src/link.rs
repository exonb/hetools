//! Connections: how they are made and taken, and the two threads of each. The one that made or took it reads, the other writes.
use crate::shake::Conn;
use crate::state::{Link, Order, State};
use crate::types::{Bad, Event, Fail, Kind, Message, Setup};
use crate::unix;
use crate::wire::{Got, Rx, Tx};
use std::collections::HashMap;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const DIAL: Duration = Duration::from_secs(8);
/// Messages are gathered up to this for one go.
const GO: usize = 64 << 10;

pub(crate) struct Inner {
    pub kind: Kind,
    pub setup: Arc<Setup>,
    st: Mutex<All>,
    /// there is something to read / room to send / room to receive / a connection or an endpoint has changed
    pub input: Condvar,
    pub room: Condvar,
    pub taken: Condvar,
    change: Condvar,
}

pub(crate) struct All {
    pub s: State,
    /// every connection, also those not yet up
    pub open: HashMap<u64, TcpStream>,
    pub doors: Vec<Door>,
    pub calls: Vec<(String, u64)>,
}

impl All {
    /// End the connections: all, or those that are not up.
    pub fn hang_up(&self, all: bool) {
        let up = |n: &u64| self.s.pipes.values().any(|p| p.link.as_ref().is_some_and(|l| l.number == *n));
        self.open.iter().filter(|(n, _)| all || !up(n)).for_each(|(_, t)| drop(t.shutdown(Shutdown::Both)));
    }

    /// Forget a pipe and end its connection.
    pub fn end(&mut self, pipe: u64) {
        let n = self.s.pipes.get(&pipe).and_then(|p| p.link.as_ref()).map(|l| l.number);
        self.s.remove(pipe);
        if let Some(t) = n.and_then(|n| self.open.get(&n)) {
            let _ = t.shutdown(Shutdown::Both);
        }
    }
}

pub(crate) fn thread(f: impl FnOnce() + Send + 'static) -> io::Result<()> {
    std::thread::Builder::new().name("zmtp".into()).spawn(f).map(drop)
}

impl Inner {
    pub fn new(kind: Kind, setup: Setup) -> Arc<Inner> {
        let setup = Arc::new(setup);
        let st = All { s: State::new(kind, setup.clone()), open: HashMap::new(), doors: Vec::new(), calls: Vec::new() };
        Arc::new(Inner { kind, setup, st: Mutex::new(st), input: Condvar::new(), room: Condvar::new(), taken: Condvar::new(), change: Condvar::new() })
    }

    pub fn lk(&self) -> MutexGuard<'_, All> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn tell_all(&self) {
        let g = self.lk();
        g.s.pipes.values().filter_map(|p| p.link.as_ref()).for_each(|l| l.wake.notify_all());
        drop(g);
        [&self.input, &self.room, &self.taken, &self.change].iter().for_each(|c| c.notify_all());
    }

    /// Wait until `f` has something, woken by `cv`.
    pub fn until<T>(&self, cv: &Condvar, wait: Option<Duration>, mut f: impl FnMut(&mut State) -> Option<Result<T, Fail>>) -> Result<T, Fail> {
        // (longer than an Instant can hold: for ever)
        let end = wait.and_then(|w| Instant::now().checked_add(w));
        let mut g = self.lk();
        loop {
            if let Some(r) = f(&mut g.s) {
                return r;
            }
            g = match end.map(|e| e.saturating_duration_since(Instant::now())) {
                Some(Duration::ZERO) => return Err(Fail::Late),
                Some(d) => cv.wait_timeout(g, d).unwrap_or_else(|e| e.into_inner()).0,
                None => cv.wait(g).unwrap_or_else(|e| e.into_inner()),
            };
        }
    }

    /// Wait for a change that makes `f` true, or for `end`.
    pub fn rest<'a>(&self, mut g: MutexGuard<'a, All>, end: Option<Instant>, f: impl Fn(&All) -> bool) -> MutexGuard<'a, All> {
        while !f(&g) {
            g = match end.map(|e| e.saturating_duration_since(Instant::now())) {
                Some(Duration::ZERO) => break,
                Some(d) => self.change.wait_timeout(g, d).unwrap_or_else(|e| e.into_inner()).0,
                None => self.change.wait(g).unwrap_or_else(|e| e.into_inner()),
            };
        }
        g
    }

    fn event(&self, e: Event) {
        if let Some(f) = &self.setup.on_event {
            f(e);
        }
    }
}

// ---------------------------------------------------------------- endpoints

fn parts(at: &str) -> io::Result<(&str, &str)> {
    let bad = |w: &str| io::Error::new(ErrorKind::InvalidInput, format!("{at}: {w}"));
    match at.split_once("://") {
        Some(("tcp", a)) => match a.rsplit_once(':') {
            Some((h, p)) if !h.is_empty() && (p == "*" || p.parse::<u16>().is_ok()) => Ok(("tcp", a)),
            _ => Err(bad("tcp://HOST:PORT is expected")),
        },
        Some(("ipc", p)) if !p.is_empty() && !p.starts_with('@') => Ok(("ipc", p)),
        _ => Err(bad("only tcp://HOST:PORT and ipc://PATH are known")),
    }
}

/// Can this be called?
pub(crate) fn check(at: &str) -> io::Result<()> {
    match parts(at)? {
        ("tcp", a) if a.starts_with('*') || a.ends_with(":*") => Err(io::Error::new(ErrorKind::InvalidInput, format!("{at}: `*` can not be called"))),
        _ => Ok(()),
    }
}

fn dial(at: &str) -> io::Result<TcpStream> {
    match parts(at)? {
        ("ipc", p) => unix::connect(p),
        (_, a) => {
            let mut last = io::Error::new(ErrorKind::NotFound, format!("{at}: no address"));
            for a in a.to_socket_addrs()? {
                match TcpStream::connect_timeout(&a, DIAL) {
                    // (a port of this computer that nobody listens at can be given to the caller itself)
                    Ok(t) if t.local_addr().ok() == t.peer_addr().ok() => last = ErrorKind::ConnectionRefused.into(),
                    Ok(t) => {
                        let _ = t.set_nodelay(true);
                        return Ok(t);
                    }
                    Err(e) => last = e,
                }
            }
            Err(last)
        }
    }
}

/// Takes connections until it is closed.
pub(crate) struct Door {
    pub at: String,
    stop: Arc<AtomicBool>,
    wake: Box<dyn Fn() + Send>,
    thread: JoinHandle<()>,
}

impl Door {
    pub fn open(inner: &Arc<Inner>, at: &str) -> io::Result<Door> {
        let stop = Arc::new(AtomicBool::new(false));
        type Next = Box<dyn FnMut() -> io::Result<(TcpStream, String)> + Send>;
        // (a call of our own wakes the one who waits for callers)
        let (at, mut next, wake): (String, Next, Box<dyn Fn() + Send>) = match parts(at)? {
            ("ipc", p) => {
                let (l, p) = (unix::Listener::bind(p)?, p.to_string());
                let at = format!("ipc://{p}");
                let from = at.clone();
                (at, Box::new(move || Ok((l.accept()?, from.clone()))), Box::new(move || drop(unix::connect(&p))))
            }
            (_, a) => {
                let (h, p) = a.rsplit_once(':').unwrap_or((a, "*"));
                let l = TcpListener::bind(format!("{}:{}", if h == "*" { "0.0.0.0" } else { h }, if p == "*" { "0" } else { p }))?;
                let at = l.local_addr()?;
                let near = match at {
                    a if !a.ip().is_unspecified() => a,
                    SocketAddr::V4(a) => ([127, 0, 0, 1], a.port()).into(),
                    SocketAddr::V6(a) => ([0, 0, 0, 0, 0, 0, 0, 1u16], a.port()).into(),
                };
                let next = move || {
                    let (t, a) = l.accept()?;
                    let _ = t.set_nodelay(true);
                    Ok((t, format!("tcp://{a}")))
                };
                (format!("tcp://{at}"), Box::new(next), Box::new(move || drop(TcpStream::connect_timeout(&near, Duration::from_secs(1)))))
            }
        };
        let (i, s) = (inner.clone(), stop.clone());
        let thread = std::thread::Builder::new().name("zmtp".into()).spawn(move || loop {
            let t = next();
            if s.load(SeqCst) {
                return;
            }
            match t {
                Ok((t, from)) => {
                    let i = i.clone();
                    let _ = thread(move || drop(serve(&i, t, &from, None, &[])));
                }
                // (no more handles, for instance: not again at once)
                Err(_) => drop(i.rest(i.lk(), Some(Instant::now() + Duration::from_millis(100)), |_| s.load(SeqCst))),
            }
        })?;
        Ok(Door { at, stop, wake, thread })
    }

    pub fn close(self) {
        self.stop.store(true, SeqCst);
        (self.wake)();
        let _ = self.thread.join();
    }
}

/// The thread of an endpoint of `connect`.
pub(crate) fn call(inner: &Arc<Inner>, at: &str, pipe: u64) {
    let first = inner.setup.retry.0;
    let mut pause = first;
    // (closing, a call still goes on for what waits to be sent)
    let over = |g: &All| g.s.closed || g.s.pipes.get(&pipe).is_none_or(|p| g.s.closing && p.out.q.is_empty());
    loop {
        if over(&inner.lk()) {
            return;
        }
        let began = Instant::now();
        match dial(at) {
            Err(e) => inner.event(Event::Failed { at: at.into(), why: Bad::Io(e.to_string()) }),
            Ok(t) => match serve(inner, t, at, Some(pipe), &[]) {
                // (one that is up and ended at once was not wanted: PAIR has a peer, a ROUTER knows our name)
                Ok(()) if began.elapsed() > pause => pause = first,
                Err(Bad::Refused(_)) => {
                    let mut g = inner.lk();
                    g.end(pipe);
                    g.calls.retain(|c| c.1 != pipe);
                    drop(g);
                    return inner.tell_all();
                }
                _ => {}
            },
        }
        // between one and one and a half pauses, so that many do not come at the same time
        let chance = std::hash::BuildHasher::hash_one(&std::hash::RandomState::new(), 0) % 512;
        let end = Instant::now() + pause.mul_f64(1.0 + chance as f64 / 1024.0);
        drop(inner.rest(inner.lk(), Some(end), over));
        pause = (pause * 2).min(inner.setup.retry.1);
    }
}

// ---------------------------------------------------------------- a connection

fn failed(e: io::Error) -> Bad {
    match e.kind() {
        ErrorKind::WouldBlock | ErrorKind::TimedOut => Bad::Silent,
        ErrorKind::UnexpectedEof => Bad::Io("the other side ended the connection".into()),
        _ => Bad::Io(e.to_string()),
    }
}

fn write(t: &mut TcpStream, tx: &mut Tx) -> Result<(), Bad> {
    tx.take().iter().try_for_each(|p| t.write_all(p)).map_err(failed)
}

fn read(t: &mut TcpStream, rx: &mut Rx) -> Result<(), Bad> {
    loop {
        match t.read(rx.space()) {
            Ok(0) => return Err(failed(ErrorKind::UnexpectedEof.into())),
            Ok(n) => {
                rx.filled(n);
                return Ok(());
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(failed(e)),
        }
    }
}

/// All of a connection, from the greeting to its end. An error: it was never up. `pipe`: we called.
pub(crate) fn serve(inner: &Arc<Inner>, t: TcpStream, at: &str, pipe: Option<u64>, begin: &[u8]) -> Result<(), Bad> {
    let r = enter(inner, &t, pipe.is_some()).and_then(|number| {
        let r = shake(inner, &t, pipe.is_none(), begin).and_then(|c| live(inner, &t, at, number, pipe, c));
        let _ = t.shutdown(Shutdown::Both);
        inner.lk().open.remove(&number);
        inner.change.notify_all();
        r
    });
    match &r {
        Err(Bad::Refused(why)) => inner.event(Event::Refused { at: at.into(), why: why.clone() }),
        Err(why) => inner.event(Event::Failed { at: at.into(), why: why.clone() }),
        Ok(()) => {}
    }
    r
}

fn enter(inner: &Inner, t: &TcpStream, ours: bool) -> Result<u64, Bad> {
    let copy = t.try_clone().map_err(failed)?;
    let mut g = inner.lk();
    if g.s.closed || g.s.closing && !ours {
        return Err(Bad::Closed);
    }
    if !ours && g.open.len() + g.s.left() >= inner.setup.peers {
        return Err(Bad::Full);
    }
    let n = g.s.number();
    g.open.insert(n, copy);
    Ok(n)
}

fn shake(inner: &Inner, t: &TcpStream, called: bool, mut begin: &[u8]) -> Result<Conn, Bad> {
    let end = Instant::now() + inner.setup.greeting;
    let mut t = t.try_clone().map_err(failed)?;
    let mut c = Conn::new(inner.kind, inner.setup.clone(), called);
    let mut r = Ok(None);
    loop {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(Bad::Silent);
        }
        t.set_write_timeout(Some(left)).and_then(|_| t.set_read_timeout(Some(left))).map_err(failed)?;
        // (our last word is said by the writer, once the socket has taken this peer: one that is turned away has not lost a message)
        if matches!(r, Ok(Some(_))) {
            break;
        }
        write(&mut t, &mut c.tx)?;
        r?;
        if begin.is_empty() {
            read(&mut t, &mut c.rx)?;
        } else {
            let s = c.rx.space();
            let n = s.len().min(begin.len());
            s[..n].copy_from_slice(&begin[..n]);
            c.rx.filled(n);
            begin = &begin[n..];
        }
        r = c.step();
    }
    t.set_write_timeout(None).and_then(|_| t.set_read_timeout(None)).map_err(failed)?;
    Ok(c)
}

fn live(inner: &Arc<Inner>, t: &TcpStream, at: &str, number: u64, pipe: Option<u64>, mut c: Conn) -> Result<(), Bad> {
    let (mut inn, out) = (t.try_clone().map_err(failed)?, t.try_clone().map_err(failed)?);
    let Some(peer) = c.step()? else { return Err(Bad::Broken("not ready")) };
    let Conn { mut rx, tx, .. } = c;
    let mut g = inner.lk();
    let (id, old) = g.s.up(number, pipe, &peer)?;
    if let Some(o) = old.and_then(|o| g.open.get(&o)) {
        let _ = o.shutdown(Shutdown::Both);
        inner.taken.notify_all();
    }
    let wake = g.s.at(id, number).and_then(|p| p.link.as_ref()).map(|l| l.wake.clone()).unwrap_or_default();
    drop(g);
    let beat = inner.setup.beat.filter(|_| peer.minor > 0);
    let writer = {
        let (i, wake) = (inner.clone(), wake.clone());
        std::thread::Builder::new().name("zmtp".into()).spawn(move || send(&i, out, tx, id, number, &wake, beat))
    };
    let why = match &writer {
        Ok(_) => {
            inner.event(Event::Up { at: at.into(), peer });
            inner.room.notify_all();
            take(inner, &mut inn, &mut rx, id, number, beat.map(|b| b * 3))
        }
        Err(e) => Bad::Io(e.to_string()),
    };
    let _ = t.shutdown(Shutdown::Both);
    let mut g = inner.lk();
    g.s.down(id, number);
    wake.notify_all();
    let closed = g.s.closed;
    drop(g);
    inner.input.notify_all();
    inner.change.notify_all();
    if let Ok(w) = writer {
        let _ = w.join();
    }
    inner.event(Event::Down { at: at.into(), why: if closed { Bad::Closed } else { why } });
    Ok(())
}

/// The reading thread. Gives why it ends.
fn take(inner: &Inner, t: &mut TcpStream, rx: &mut Rx, id: u64, number: u64, silence: Option<Duration>) -> Bad {
    let mut patience = silence;
    let mut run = || loop {
        while let Some(got) = rx.next()? {
            match got {
                Got::Message(m) => deliver(inner, id, number, m)?,
                Got::Subscribe(p) => told(inner, id, number, true, &p)?,
                Got::Cancel(p) => told(inner, id, number, false, &p)?,
                Got::Ping { ttl, context } => {
                    if ttl > 0 {
                        let ttl = Duration::from_millis(100 * ttl as u64);
                        patience = Some(silence.map_or(ttl, |s| s.min(ttl)));
                    }
                    inner.lk().s.pinged(id, number, context);
                }
                Got::Pong(_) => {}
                Got::Error(why) => return Err(Bad::Refused(why)),
            }
        }
        if t.read_timeout().map_err(failed)? != patience {
            t.set_read_timeout(patience).map_err(failed)?;
        }
        read(t, rx)?;
    };
    let r: Result<(), Bad> = run();
    r.err().unwrap_or(Bad::Closed)
}

fn told(inner: &Inner, id: u64, number: u64, on: bool, prefix: &[u8]) -> Result<(), Bad> {
    inner.lk().s.subscribed(id, number, on, prefix)?;
    inner.input.notify_all();
    Ok(())
}

/// Hand a message in, waiting for room: the other side then has to wait as well.
fn deliver(inner: &Inner, id: u64, number: u64, m: Message) -> Result<(), Bad> {
    let mut g = inner.lk();
    let mut m = g.s.arrived(id, number, m)?;
    while let Some(back) = m {
        g = inner.taken.wait(g).unwrap_or_else(|e| e.into_inner());
        m = g.s.arrived(id, number, back)?;
    }
    drop(g);
    inner.input.notify_all();
    Ok(())
}

/// The writing thread.
fn send(inner: &Inner, mut t: TcpStream, mut tx: Tx, id: u64, number: u64, wake: &Condvar, beat: Option<Duration>) {
    let mut due = beat.map(|b| Instant::now() + b);
    let mut go = Vec::new();
    loop {
        go.drain(..).for_each(|m: Arc<Message>| tx.message(&m));
        // (the reader finds the end by itself: what came before it is still to be read)
        if write(&mut t, &mut tx).is_err() {
            return;
        }
        let mut g = inner.lk();
        loop {
            let closed = g.s.closed;
            let Some(p) = g.s.at(id, number) else { return };
            let Some(l) = p.link.as_mut() else { return };
            if std::mem::take(&mut l.busy) {
                inner.change.notify_all();
            }
            if State::stuck(l) {
                let _ = t.shutdown(Shutdown::Both);
                return;
            }
            for o in l.orders.drain(..) {
                match o {
                    Order::Subscribe(on, p) => tx.subscribe(on, &p),
                    Order::Pong(p) => tx.pong(&p),
                }
                l.busy = true;
            }
            l.pongs = 0;
            let mut n = 0;
            while n < GO {
                let Some(m) = p.out.pop() else { break };
                n += m.weight();
                go.push(m);
            }
            if let Some(l) = p.link.as_mut().filter(|_| !go.is_empty()) {
                l.busy = true;
            }
            let now = Instant::now();
            if let Some((b, d)) = beat.zip(due).filter(|x| x.1 <= now) {
                // (tenths of a second)
                tx.ping((3 * b.as_millis() / 100).clamp(1, u16::MAX as u128) as u16, b"");
                due = Some(now.max(d) + b);
                break;
            }
            if p.link.as_ref().is_some_and(|l| l.busy) {
                break;
            }
            if closed {
                let _ = t.shutdown(Shutdown::Write);
                return;
            }
            g = match due {
                Some(d) => wake.wait_timeout(g, d - now).unwrap_or_else(|e| e.into_inner()).0,
                None => wake.wait(g).unwrap_or_else(|e| e.into_inner()),
            };
        }
        drop(g);
        if !go.is_empty() {
            inner.room.notify_all();
        }
    }
}

const _: fn() = || {
    fn sync<T: Send + Sync>() {}
    sync::<crate::Socket>();
    sync::<Link>();
};
