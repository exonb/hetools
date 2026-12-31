//! WebTransport for handlers: a session, its streams and datagrams.
use crate::conn::State;
use crate::serve::{app_code, denied, gone, with, Hold, Site};
use crate::sessions::{arrivals, code_to_wire, datagrams, CREDIT};
use he_h2::Denied;
use he_quic::{Broken, Conn, Link, Refused};
use std::io::{Error, ErrorKind, Read, Result, Write};
use std::sync::Arc;
use std::time::Duration;

/// A WebTransport session; clones are the same one. With the last of them it ends, as with [`Session::close`] and code 0.
#[derive(Clone)]
pub struct Session(Arc<Hold>);

fn broken(b: Broken) -> Error {
    match b {
        Broken::Gone => Error::new(ErrorKind::NotConnected, "the stream is no more"),
        Broken::Reset(c) => Error::new(ErrorKind::ConnectionReset, format!("the stream was broken off: {}", app_code(c))),
        Broken::Stopped(c) => Error::new(ErrorKind::BrokenPipe, format!("the stream is not wanted any more: {}", app_code(c))),
    }
}

impl Session {
    pub(crate) fn new(hold: Arc<Hold>) -> Session {
        Session(hold)
    }

    /// Waits for `f` to give something; an error once the session is over.
    fn until<T>(&self, key: u64, mut f: impl FnMut(&mut State, &mut Conn) -> Option<T>) -> Result<T> {
        let mut g = self.0.link.lock();
        loop {
            if let Some(t) = with(&mut g, &mut f) {
                return Ok(t);
            }
            if let Some((code, why)) = g.app.h3.sessions.end(self.0.id) {
                return Err(Error::new(ErrorKind::ConnectionAborted, format!("the session is over: {code} {why:?}")));
            }
            if g.app.h3.over {
                return Err(gone());
            }
            g = g.wait(key, None);
        }
    }

    fn halves(&self, id: u64) -> (SendStream, RecvStream) {
        let half = Arc::new(Half { link: self.0.link.clone(), session: self.0.id, id });
        (SendStream(half.clone()), RecvStream(half))
    }

    /// The next stream both ways that the client opens.
    pub fn accept(&self) -> Result<(SendStream, RecvStream)> {
        let s = self.0.id;
        self.until(arrivals(s), |h, _| h.sessions.accept(s, false)).map(|id| self.halves(id))
    }

    /// The next stream one way.
    pub fn accept_uni(&self) -> Result<RecvStream> {
        let s = self.0.id;
        let id = self.until(arrivals(s), |h, _| h.sessions.accept(s, true))?;
        Ok(RecvStream(Arc::new(Half { link: self.0.link.clone(), session: s, id })))
    }

    /// Opens a stream; waits until the client allows one more.
    pub fn open(&self) -> Result<(SendStream, RecvStream)> {
        self.until(CREDIT, |h, c| h.open(c, self.0.id, false)).map(|id| self.halves(id))
    }

    pub fn open_uni(&self) -> Result<SendStream> {
        let id = self.until(CREDIT, |h, c| h.open(c, self.0.id, true))?;
        Ok(SendStream(Arc::new(Half { link: self.0.link.clone(), session: self.0.id, id })))
    }

    /// Sends a datagram, which may get lost on the way or when too many wait.
    pub fn send_datagram(&self, d: &[u8]) -> std::result::Result<(), Refused> {
        self.0.with(|h, c| h.send_datagram(c, self.0.id, d))
    }

    /// The longest one that can be sent now.
    pub fn datagram_max(&self) -> usize {
        self.0.with(|h, c| h.datagram_max(c, self.0.id))
    }

    pub fn recv_datagram(&self) -> Result<Vec<u8>> {
        self.until(datagrams(self.0.id), |h, _| h.sessions.datagram(self.0.id))
    }

    /// Ends the session and all its streams, with a message of at most 1024 bytes.
    pub fn close(&self, code: u32, why: &str) {
        self.0.with(|h, c| h.close_session(c, self.0.id, code, why));
    }

    /// Waits for the end of the session; None: the connection was lost.
    pub fn ended(&self) -> Option<(u32, String)> {
        let s = self.0.id;
        self.until(arrivals(s), |h, _| h.sessions.end(s).cloned()).ok()
    }

    /// The round trip of the connection.
    pub fn rtt(&self) -> Duration {
        self.0.with(|_, c| c.rtt())
    }
}

/// What the halves of a stream share.
struct Half {
    link: Arc<Link<Site>>,
    session: u64,
    id: u64,
}

impl Half {
    fn with<T>(&self, f: impl FnOnce(&mut Conn) -> T) -> T {
        with(&mut self.link.lock(), |_, c| f(c))
    }
}

impl Drop for Half {
    fn drop(&mut self) {
        with(&mut self.link.lock(), |h, c| {
            h.sessions.forget(self.session, self.id);
            c.release(self.id, code_to_wire(0));
        });
    }
}

/// The sending half. Dropped without [`SendStream::finish`], the stream is broken off with code 0.
pub struct SendStream(Arc<Half>);

impl SendStream {
    pub fn finish(self) -> Result<()> {
        self.0.with(|c| c.finish(self.0.id)).map_err(broken)
    }

    pub fn reset(self, code: u8) {
        self.0.with(|c| c.reset(self.0.id, code_to_wire(code)));
    }

    /// 0 to 7, the most urgent first; 3 if nothing is said. `shared`: takes turns with others of the same urgency.
    pub fn prioritize(&self, urgency: u8, shared: bool) {
        self.0.with(|c| c.prioritize(self.0.id, urgency.min(7), shared));
    }
}

impl Drop for SendStream {
    fn drop(&mut self) {
        self.0.with(|c| {
            // (nothing if the end was said)
            if c.room(self.0.id).is_ok() {
                c.reset(self.0.id, code_to_wire(0));
            }
        });
    }
}

impl Write for SendStream {
    fn write(&mut self, b: &[u8]) -> Result<usize> {
        let Half { link, id, .. } = &*self.0;
        let mut g = link.lock();
        loop {
            if g.app.h3.over {
                return Err(gone());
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

/// The receiving half. Dropped before the end, the client is asked to stop.
pub struct RecvStream(Arc<Half>);

impl RecvStream {
    pub fn stop(self, code: u8) {
        self.0.with(|c| c.stop(self.0.id, code_to_wire(code)));
    }
}

impl Drop for RecvStream {
    fn drop(&mut self) {
        self.0.with(|c| c.stop(self.0.id, code_to_wire(0)));
    }
}

impl Read for RecvStream {
    fn read(&mut self, b: &mut [u8]) -> Result<usize> {
        let Half { link, id, .. } = &*self.0;
        let mut g = link.lock();
        loop {
            match g.conn.read(*id, b) {
                Ok(Some(n)) => return Ok(n),
                _ if g.app.h3.over => return Err(gone()),
                Err(Broken::Gone) => return Err(denied(Denied::Gone)),
                Err(e) => return Err(broken(e)),
                Ok(None) => g = g.wait(*id, None),
            }
        }
    }
}
