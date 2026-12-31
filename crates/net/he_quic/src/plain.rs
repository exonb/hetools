//! Streams as `Read` and `Write`, for programs that have no protocol of their own above QUIC.
use crate::conn::Conn;
use crate::drive::{App, Guard, Link, Wakes};
use crate::types::{Broken, End, Event, Refused};
use std::collections::VecDeque;
use std::io::{Error, ErrorKind, Read, Result, Write};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// what threads wait for that is no stream
const STREAMS: u64 = u64::MAX;
const DATAGRAMS: u64 = u64::MAX - 1;
const CREDIT: u64 = u64::MAX - 2;

/// Keeps the streams that the other side has opened until somebody takes them.
#[derive(Default)]
pub struct Plain {
    arrived: VecDeque<u64>,
    connected: bool,
    ended: Option<End>,
    /// where a server's connections go once they are made
    news: Option<mpsc::Sender<Session>>,
}

impl Plain {
    /// For a server: every connection is sent to `news`. A client uses `Plain::default`.
    pub fn telling(news: mpsc::Sender<Session>) -> Plain {
        Plain { news: Some(news), ..Plain::default() }
    }
}

impl App for Plain {
    fn event(&mut self, c: &mut Conn, e: Event, wakes: &Wakes, link: &Arc<Link<Self>>) {
        let key = match e {
            Event::Opened(id) => {
                self.arrived.push_back(id);
                STREAMS
            }
            Event::Connected => {
                self.connected = true;
                if self.news.take().is_some_and(|n| n.send(Session(link.clone())).is_err()) {
                    c.close(Instant::now(), 0, "nobody takes it");
                }
                STREAMS
            }
            Event::Streams(_) => CREDIT,
            Event::Datagram => DATAGRAMS,
            Event::Ended(end) => {
                self.ended = Some(end);
                return;
            }
            _ => return,
        };
        wakes.wake(key);
    }
}

/// A connection; clones are the same one.
#[derive(Clone)]
pub struct Session(pub Arc<Link<Plain>>);

fn gone(end: &End) -> Error {
    Error::new(ErrorKind::ConnectionAborted, end.to_string())
}

fn broken(b: Broken) -> Error {
    match b {
        Broken::Gone => Error::new(ErrorKind::NotConnected, "the stream is no more"),
        Broken::Reset(c) => Error::new(ErrorKind::ConnectionReset, format!("the stream was broken off with {c:#x}")),
        Broken::Stopped(c) => Error::new(ErrorKind::BrokenPipe, format!("the stream is not wanted any more: {c:#x}")),
    }
}

impl Session {
    /// Waits for `f` to give something; an error once the connection is over.
    fn until<T>(&self, key: u64, mut f: impl FnMut(&mut Guard<Plain>) -> Option<T>) -> Result<T> {
        let mut g = self.0.lock();
        loop {
            if let Some(t) = f(&mut g) {
                return Ok(t);
            }
            if let Some(e) = &g.app.ended {
                return Err(gone(e));
            }
            g = g.wait(key, None);
        }
    }

    /// Returns once the handshake is over.
    pub fn connected(&self) -> Result<()> {
        self.until(STREAMS, |g| g.app.connected.then_some(()))
    }

    /// The next stream that the other side opens; without a sender if it is one way.
    pub fn accept(&self) -> Result<(Option<Sender>, Receiver)> {
        let id = self.until(STREAMS, |g| g.app.arrived.pop_front())?;
        let h = Arc::new(Hold { link: self.0.clone(), id });
        Ok(((id & 2 == 0).then(|| Sender(h.clone())), Receiver(h)))
    }

    pub fn open(&self) -> Result<(Sender, Receiver)> {
        let id = self.until(CREDIT, |g| g.conn.open(true))?;
        let h = Arc::new(Hold { link: self.0.clone(), id });
        Ok((Sender(h.clone()), Receiver(h)))
    }

    /// A stream one way.
    pub fn open_uni(&self) -> Result<Sender> {
        let id = self.until(CREDIT, |g| g.conn.open(false))?;
        Ok(Sender(Arc::new(Hold { link: self.0.clone(), id })))
    }

    pub fn send_datagram(&self, d: Vec<u8>) -> std::result::Result<(), Refused> {
        self.0.lock().conn.send_datagram(d)
    }

    pub fn recv_datagram(&self) -> Result<Vec<u8>> {
        self.until(DATAGRAMS, |g| g.conn.recv_datagram())
    }

    pub fn close(&self, code: u64, reason: &str) {
        self.0.lock().conn.close(Instant::now(), code, reason);
    }

    /// Waits for the end of the connection, at most so long.
    pub fn ended(&self, most: Duration) -> Option<End> {
        let since = Instant::now();
        let mut g = self.0.lock();
        while g.app.ended.is_none() {
            let Some(left) = most.checked_sub(since.elapsed()).filter(|t| !t.is_zero()) else { break };
            g = g.wait(STREAMS, Some(left));
        }
        g.app.ended.clone()
    }
}

/// What the two halves of a stream share.
struct Hold {
    link: Arc<Link<Plain>>,
    id: u64,
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.link.lock().conn.release(self.id, 0);
    }
}

/// The sending half. Dropped without [`Sender::finish`], the stream is broken off.
pub struct Sender(Arc<Hold>);

/// The receiving half. Dropped before the end, the other side is asked to stop.
pub struct Receiver(Arc<Hold>);

impl Sender {
    pub fn id(&self) -> u64 {
        self.0.id
    }

    pub fn finish(self) -> Result<()> {
        self.0.link.lock().conn.finish(self.0.id).map_err(broken)
    }

    pub fn reset(self, code: u64) {
        self.0.link.lock().conn.reset(self.0.id, code);
    }
}

impl Drop for Sender {
    fn drop(&mut self) {
        // (nothing if the end was said)
        let mut g = self.0.link.lock();
        if g.conn.room(self.0.id).is_ok() {
            g.conn.reset(self.0.id, 0);
        }
    }
}

impl Write for Sender {
    fn write(&mut self, b: &[u8]) -> Result<usize> {
        let Hold { link, id } = &*self.0;
        let mut g = link.lock();
        loop {
            if let Some(e) = &g.app.ended {
                return Err(gone(e));
            }
            match g.conn.write(*id, b).map_err(broken)? {
                0 if !b.is_empty() => g = g.wait(*id, None),
                n => return Ok(n),
            }
        }
    }

    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

impl Receiver {
    pub fn id(&self) -> u64 {
        self.0.id
    }

    pub fn stop(self, code: u64) {
        self.0.link.lock().conn.stop(self.0.id, code);
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        self.0.link.lock().conn.stop(self.0.id, 0);
    }
}

impl Read for Receiver {
    fn read(&mut self, b: &mut [u8]) -> Result<usize> {
        let Hold { link, id } = &*self.0;
        let mut g = link.lock();
        loop {
            if let Some(n) = g.conn.read(*id, b).ok().flatten() {
                return Ok(n);
            }
            if let Some(e) = &g.app.ended {
                return Err(gone(e));
            }
            g.conn.peek(*id).map_err(broken)?;
            g = g.wait(*id, None);
        }
    }
}
