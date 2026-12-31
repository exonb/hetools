//! Connections on one UDP socket. One thread receives, one keeps the time; whoever changes a connection sends what follows from it.
use crate::conn::Conn;
use crate::endpoint::{Endpoint, Route};
use crate::packet::LONG;
use crate::socket::{Udp, MANY, MOST};
use crate::types::{Config, Event, CID};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, HashMap};
use std::io::{ErrorKind, Result};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::thread::{Builder, JoinHandle};
use std::time::{Duration, Instant};

/// condition variables may wake so much too late: the rest is slept, which is more exact
const LATE: Duration = Duration::from_millis(16);

/// what the system may give at once
const LARGEST: usize = 1 << 16;

/// What works on a connection under its lock.
pub trait App: Send + Sized + 'static {
    /// Something has happened; nothing here may wait. Threads that wait for a stream are woken without this.
    fn event(&mut self, c: &mut Conn, e: Event, wakes: &Wakes, link: &Arc<Link<Self>>);
}

/// A connection that many threads may use.
pub struct Link<A: App> {
    key: u64,
    hub: Weak<Hub<A>>,
    state: Mutex<Inner<A>>,
}

pub struct Inner<A> {
    pub conn: Conn,
    pub app: A,
    pub wakes: Wakes,
    /// a thread is sending: it will see whatever changes
    sending: bool,
    batch: Batch,
    /// when the clock looks after it
    timer: Option<Instant>,
}

/// Datagrams for one call of the system: all of one size, but the last one, which may be shorter.
#[derive(Default)]
struct Batch {
    data: Vec<u8>,
    size: usize,
    to: Option<SocketAddr>,
    /// one that did not fit to the others
    next: Vec<u8>,
    next_to: Option<SocketAddr>,
}

impl Batch {
    /// Takes what is to be sent now; false: nothing.
    fn fill(&mut self, c: &mut Conn, now: Instant) -> bool {
        self.data.clear();
        self.to = None;
        while let Some(to) = self.next_to.take().or_else(|| c.transmit(now, &mut self.next)) {
            let n = self.next.len();
            if self.to.is_none() {
                (self.to, self.size) = (Some(to), n);
            } else if self.to != Some(to) || n > self.size || self.data.len() + n > MOST {
                self.next_to = Some(to);
                break;
            }
            self.data.extend_from_slice(&self.next);
            if n < self.size || self.data.len() == self.size * MANY {
                break;
            }
        }
        self.to.is_some()
    }
}

/// The threads that wait for something: for a stream by its id, for all else by what the application takes for it.
#[derive(Default)]
pub struct Wakes(BTreeMap<u64, Arc<Condvar>>);

impl Wakes {
    pub fn wake(&self, key: u64) {
        if let Some(c) = self.0.get(&key) {
            c.notify_all();
        }
    }

    pub fn wake_all(&self) {
        self.0.values().for_each(|c| c.notify_all());
    }
}

struct Hub<A: App> {
    udp: Udp,
    endpoint: Mutex<Endpoint>,
    links: Mutex<HashMap<u64, Arc<Link<A>>>>,
    timers: Mutex<BinaryHeap<Reverse<(Instant, u64)>>>,
    tick: Condvar,
    shut: AtomicBool,
    make: Box<dyn Fn() -> A + Send + Sync>,
}

/// A UDP socket with its connections. Dropped, it closes them.
pub struct Socket<A: App> {
    hub: Arc<Hub<A>>,
    threads: Vec<JoinHandle<()>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A connection under its lock. When it is let go, what is to be sent is sent.
pub struct Guard<'a, A: App> {
    link: &'a Arc<Link<A>>,
    inner: Option<MutexGuard<'a, Inner<A>>>,
}

impl<A: App> std::ops::Deref for Guard<'_, A> {
    type Target = Inner<A>;
    fn deref(&self) -> &Inner<A> {
        self.inner.as_ref().expect("a lock that is held")
    }
}

impl<A: App> std::ops::DerefMut for Guard<'_, A> {
    fn deref_mut(&mut self) -> &mut Inner<A> {
        self.inner.as_mut().expect("a lock that is held")
    }
}

impl<A: App> Drop for Guard<'_, A> {
    fn drop(&mut self) {
        if let Some(g) = self.inner.take() {
            drop(self.link.pump(g));
        }
    }
}

impl<A: App> Guard<'_, A> {
    /// Waits until `key` is woken or the time is over, or for nothing: the caller looks again at what it waits for. The end of the
    /// connection wakes all.
    #[must_use]
    pub fn wait(mut self, key: u64, most: Option<Duration>) -> Self {
        let Some(g) = self.inner.take() else { return self };
        let (mut g, away) = self.link.pump(g);
        // (while it was sent, something may have happened)
        if !away {
            let c = g.wakes.0.entry(key).or_default().clone();
            g = match most {
                Some(t) => c.wait_timeout(g, t).unwrap_or_else(|e| e.into_inner()).0,
                None => c.wait(g).unwrap_or_else(|e| e.into_inner()),
            };
            // the map and this thread: nobody else waits for it
            if Arc::strong_count(&c) == 2 {
                g.wakes.0.remove(&key);
            }
        }
        self.inner = Some(g);
        self
    }
}

impl<A: App> Link<A> {
    pub fn lock(self: &Arc<Self>) -> Guard<'_, A> {
        Guard { link: self, inner: Some(lock(&self.state)) }
    }

    /// Tells what has happened, sends what is to be sent, sets the timer. Whether the lock was given away in between.
    fn pump<'a>(self: &'a Arc<Self>, mut g: MutexGuard<'a, Inner<A>>) -> (MutexGuard<'a, Inner<A>>, bool) {
        let mut away = false;
        let Some(hub) = self.hub.upgrade() else { return (g, away) };
        loop {
            while let Some(e) = g.conn.event() {
                let inner = &mut *g;
                match &e {
                    Event::Readable(id) | Event::Writable(id) | Event::Stopped(id, _) => inner.wakes.wake(*id),
                    Event::Ended(_) => inner.wakes.wake_all(),
                    _ => {}
                }
                inner.app.event(&mut inner.conn, e, &inner.wakes, self);
            }
            if g.sending {
                return (g, away);
            }
            let i = &mut *g;
            if !i.batch.fill(&mut i.conn, Instant::now()) {
                if i.conn.window.flight == 0 {
                    // (one that rests keeps no memory for it)
                    i.batch = Batch::default();
                }
                break;
            }
            let b = std::mem::take(&mut i.batch);
            i.sending = true;
            drop(g);
            if let Some(to) = b.to {
                hub.udp.send(&b.data, b.size, to);
            }
            g = lock(&self.state);
            (g.batch, g.sending, away) = (b, false, true);
        }
        if g.conn.is_over() {
            hub.remove(self.key);
        } else if let Some(t) = g.conn.timer(Instant::now()).filter(|t| g.timer.is_none_or(|old| *t < old)) {
            g.timer = Some(t);
            hub.schedule(t, self.key);
        }
        (g, away)
    }
}

impl<A: App> Hub<A> {
    fn link(&self, key: u64) -> Option<Arc<Link<A>>> {
        lock(&self.links).get(&key).cloned()
    }

    fn remove(&self, key: u64) {
        lock(&self.links).remove(&key);
        lock(&self.endpoint).forget(key);
    }

    fn schedule(&self, t: Instant, key: u64) {
        let mut all = lock(&self.timers);
        let first = all.peek().is_none_or(|Reverse((f, _))| t < *f);
        all.push(Reverse((t, key)));
        if first {
            self.tick.notify_all();
        }
    }

    fn add(self: &Arc<Self>, key: u64, conn: Conn) -> Arc<Link<A>> {
        let inner = Inner { conn, app: (self.make)(), wakes: Wakes::default(), sending: false, batch: Batch::default(), timer: None };
        let link = Arc::new(Link { key, hub: Arc::downgrade(self), state: Mutex::new(inner) });
        lock(&self.links).insert(key, link.clone());
        link
    }

    /// The connection a datagram is for.
    fn find(self: &Arc<Self>, now: Instant, from: SocketAddr, d: &[u8]) -> Option<Arc<Link<A>>> {
        let route = lock(&self.endpoint).route(now, from, d);
        match route {
            Route::To(key) => self.link(key),
            Route::New(key, conn) => Some(self.add(key, *conn)),
            Route::Answer(a) => {
                self.udp.send(&a, a.len(), from);
                None
            }
            Route::Nothing => None,
        }
    }

    /// Datagrams that came together: those in a row for one connection are taken under one lock and answered once.
    fn take<'a>(self: &Arc<Self>, all: impl Iterator<Item = (SocketAddr, &'a mut [u8])>) {
        let (now, mut all) = (Instant::now(), all.peekable());
        while let Some((from, d)) = all.next() {
            let Some(link) = self.find(now, from, d) else { continue };
            // (what begins like this one goes the same way)
            let head: Option<[u8; 1 + CID]> = d.first_chunk().copied().filter(|h| h[0] & LONG == 0);
            let mut g = link.lock();
            g.conn.receive(now, from, d);
            while let Some((from, d)) = all.next_if(|(_, d)| head.is_some_and(|h| d.first().is_some_and(|b| b & LONG == 0) && d.get(1..=CID) == Some(&h[1..]))) {
                g.conn.receive(now, from, d);
            }
            if g.conn.has_news() {
                lock(&self.endpoint).track(link.key, &mut g.conn);
            }
        }
    }

    fn receive(self: Arc<Self>) {
        let (mut buf, mut parts) = (vec![0; 4 * LARGEST], Vec::new());
        while !self.shut.load(Ordering::Acquire) {
            parts.clear();
            let mut used = 0;
            while parts.is_empty() || parts.len() < MANY && buf.len() - used >= LARGEST && self.udp.more() {
                match self.udp.receive(&mut buf[used..]) {
                    Ok((n, size, from)) => {
                        parts.push((n, size, from));
                        used += n;
                    }
                    // others are about datagrams that went somewhere, which is known by silence
                    Err(e) if matches!(e.kind(), ErrorKind::InvalidInput | ErrorKind::NotConnected | ErrorKind::PermissionDenied) => return,
                    Err(_) => break,
                }
            }
            let mut rest = &mut buf[..used];
            self.take(parts.drain(..).flat_map(|(n, size, from)| {
                let (d, r) = std::mem::take(&mut rest).split_at_mut(n);
                rest = r;
                d.chunks_mut(size.max(1)).map(move |d| (from, d))
            }));
        }
    }

    fn clock(self: Arc<Self>) {
        let mut all = lock(&self.timers);
        while !self.shut.load(Ordering::Acquire) {
            let now = Instant::now();
            let wait = all.peek().map(|Reverse((t, _))| t.saturating_duration_since(now));
            match wait {
                None => all = self.tick.wait(all).unwrap_or_else(|e| e.into_inner()),
                Some(w) if w > LATE + Duration::from_millis(1) => all = self.tick.wait_timeout(all, w - LATE).unwrap_or_else(|e| e.into_inner()).0,
                Some(w) if !w.is_zero() => {
                    drop(all);
                    std::thread::sleep(w.min(Duration::from_millis(1)));
                    all = lock(&self.timers);
                }
                Some(_) => {
                    let Some(Reverse((_, key))) = all.pop() else { continue };
                    drop(all);
                    if let Some(link) = self.link(key) {
                        let mut g = link.lock();
                        g.timer = None;
                        g.conn.timeout(Instant::now());
                    }
                    all = lock(&self.timers);
                }
            }
        }
    }
}

impl<A: App> Socket<A> {
    /// `tls`: to accept connections; without it only [`Socket::connect`] makes them. `reset_key`: see [`Endpoint::new`]. `make` gives
    /// the application of every connection.
    pub fn new(udp: UdpSocket, mut lim: Config, tls: Option<Arc<he_tls::Server>>, reset_key: Option<[u8; 32]>, make: impl Fn() -> A + Send + Sync + 'static) -> Result<Socket<A>> {
        udp.set_nonblocking(false)?;
        // (only so that a socket which nobody can wake is let go some time)
        udp.set_read_timeout(Some(Duration::from_secs(5)))?;
        let udp = Udp::new(udp);
        if !udp.whole {
            lim.mtu = crate::packet::LEAST;
        }
        let hub = Arc::new(Hub {
            udp,
            endpoint: Mutex::new(Endpoint::new(lim, tls, reset_key, Instant::now())),
            links: Mutex::new(HashMap::new()),
            timers: Mutex::new(BinaryHeap::new()),
            tick: Condvar::new(),
            shut: AtomicBool::new(false),
            make: Box::new(make),
        });
        let (a, b) = (hub.clone(), hub.clone());
        let mut s = Socket { hub, threads: Vec::new() };
        s.threads.push(Builder::new().name("quic receive".into()).spawn(move || a.receive())?);
        s.threads.push(Builder::new().name("quic clock".into()).spawn(move || b.clock())?);
        Ok(s)
    }

    pub fn local_addr(&self) -> Result<SocketAddr> {
        self.hub.udp.socket.local_addr()
    }

    /// Begins a connection; [`Event::Connected`] or [`Event::Ended`] will tell. `token`: see [`Conn::connect`].
    pub fn connect(&self, tls: &he_tls::Client, peer: SocketAddr, token: Vec<u8>) -> Arc<Link<A>> {
        let (key, conn) = lock(&self.hub.endpoint).connect(tls, peer, token, Instant::now());
        let link = self.hub.add(key, *conn);
        drop(link.lock());
        link
    }

    /// The connections there are.
    pub fn links(&self) -> Vec<Arc<Link<A>>> {
        lock(&self.hub.links).values().cloned().collect()
    }

    /// Refuses new connections from now on.
    pub fn shut(&self) {
        lock(&self.hub.endpoint).shut();
    }

    /// Closes all connections with a code of the application.
    pub fn close(&self, code: u64, reason: &str) {
        self.shut();
        for l in self.links() {
            l.lock().conn.close(Instant::now(), code, reason);
        }
    }
}

impl<A: App> Drop for Socket<A> {
    fn drop(&mut self) {
        self.close(0, "");
        self.hub.shut.store(true, Ordering::Release);
        // (under the lock, so that the clock does not miss it)
        drop(lock(&self.hub.timers));
        self.hub.tick.notify_all();
        if let Ok(mut a) = self.local_addr() {
            match a {
                SocketAddr::V4(_) if a.ip().is_unspecified() => a.set_ip(Ipv4Addr::LOCALHOST.into()),
                SocketAddr::V6(_) if a.ip().is_unspecified() => a.set_ip(Ipv6Addr::LOCALHOST.into()),
                _ => {}
            }
            // wakes the thread that receives
            let _ = self.hub.udp.socket.send_to(&[], a);
        }
        for t in self.threads.drain(..) {
            if t.thread().id() != std::thread::current().id() {
                let _ = t.join();
            }
        }
        lock(&self.hub.links).clear();
    }
}
