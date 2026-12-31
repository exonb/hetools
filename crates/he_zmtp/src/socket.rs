//! A socket as its user sees it: any thread may use it.
use crate::link::{self, Door, Inner};
use crate::types::{Fail, Kind, Message, Setup};
use std::io;
use std::net::{Shutdown, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub struct Socket(Arc<Inner>);

fn bad(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, why)
}

impl Socket {
    /// An error: something in `setup` can not be said to the other side.
    pub fn new(kind: Kind, setup: Setup) -> io::Result<Socket> {
        if setup.identity.len() > 255 || setup.identity.first() == Some(&0) {
            return Err(bad("an identity has at most 255 bytes, the first not 0"));
        }
        if let crate::Auth::Plain { user, password } = &setup.auth {
            if user.len().max(password.len()) > 255 {
                return Err(bad("name and password have at most 255 bytes"));
            }
        }
        let name = |k: &str| (1..256).contains(&k.len()) && k.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_.+".contains(&c));
        if !setup.properties.iter().all(|(k, _)| name(k)) || setup.properties.iter().map(|(k, v)| k.len() + v.len() + 5).sum::<usize>() > 32 << 10 {
            return Err(bad("the name of a property has 1 to 255 of A-Z a-z 0-9 - _ . +; all together have at most 32 KB"));
        }
        Ok(Socket(Inner::new(kind, setup)))
    }

    pub fn kind(&self) -> Kind {
        self.0.kind
    }

    /// Take connections at `tcp://ADDRESS:PORT` (`*`: any) or `ipc://PATH`. Gives the endpoint with the port in it.
    pub fn bind(&self, at: &str) -> io::Result<String> {
        let door = Door::open(&self.0, at)?;
        let at = door.at.clone();
        let mut g = self.0.lk();
        if g.s.closing {
            drop(g);
            door.close();
            return Err(io::ErrorKind::NotConnected.into());
        }
        g.doors.push(door);
        Ok(at)
    }

    /// Call `tcp://HOST:PORT` or `ipc://PATH`, now and whenever the connection is lost.
    pub fn connect(&self, to: &str) -> io::Result<()> {
        link::check(to)?;
        let mut g = self.0.lk();
        if g.s.closing {
            return Err(io::ErrorKind::NotConnected.into());
        }
        let pipe = g.s.call().map_err(|e| io::Error::new(io::ErrorKind::AlreadyExists, e))?;
        g.calls.push((to.into(), pipe));
        drop(g);
        let (inner, to) = (self.0.clone(), to.to_string());
        link::thread(move || link::call(&inner, &to, pipe)).inspect_err(|_| self.0.lk().s.remove(pipe))?;
        self.0.room.notify_all();
        Ok(())
    }

    /// End a `bind` (its connections stay) or a `connect` (what waits for it is dropped). False: there is none.
    pub fn leave(&self, at: &str) -> bool {
        let mut g = self.0.lk();
        if let Some(i) = g.doors.iter().position(|d| d.at == at) {
            let d = g.doors.remove(i);
            drop(g);
            d.close();
            return true;
        }
        let Some(i) = g.calls.iter().position(|c| c.0 == at) else { return false };
        let pipe = g.calls.remove(i).1;
        g.end(pipe);
        drop(g);
        self.0.tell_all();
        true
    }

    /// Take a connection somebody else has accepted. `begin`: what has been read of it already; nothing, when it was only looked at
    /// (`peek`). A first byte of 0xFF is how ZMTP starts.
    pub fn adopt(&self, stream: TcpStream, begin: &[u8]) -> io::Result<()> {
        let at = stream.peer_addr().map_or_else(|_| "ipc".into(), |a| format!("tcp://{a}"));
        stream.set_nonblocking(false)?;
        let _ = stream.set_nodelay(true);
        let (inner, begin) = (self.0.clone(), begin.to_vec());
        link::thread(move || drop(link::serve(&inner, stream, &at, None, &begin)))
    }

    /// `wait`: how long there may be no room, or nobody to send to; None: for ever. After an error the message has not been sent:
    /// keep a clone (it shares the bytes) to try again.
    ///
    /// XSUB: a single part that starts with byte 1 or 0 subscribes to, or no more to, what follows.
    pub fn send(&self, m: impl Into<Message>, wait: Option<Duration>) -> Result<(), Fail> {
        let mut m = m.into();
        let r = self.0.until(&self.0.room, wait, |s| s.send(&mut m));
        if self.0.kind == Kind::XSub {
            self.0.input.notify_all();
        }
        r
    }

    /// The next message. `wait`: None: for ever; zero: only what is there.
    ///
    /// ROUTER: the first part says who sent it. XPUB: byte 1 or 0 and a prefix: the first peer wants this, or the last no more.
    pub fn recv(&self, wait: Option<Duration>) -> Result<Message, Fail> {
        let r = self.0.until(&self.0.input, wait, |s| s.take());
        self.0.taken.notify_all();
        r
    }

    /// SUB, XSUB: also take what starts with `prefix`; empty: everything.
    pub fn subscribe(&self, prefix: impl AsRef<[u8]>) -> Result<(), Fail> {
        self.subscription(true, prefix.as_ref()).map(|_| ())
    }

    /// Take back one `subscribe`; false: there was none.
    pub fn unsubscribe(&self, prefix: impl AsRef<[u8]>) -> Result<bool, Fail> {
        self.subscription(false, prefix.as_ref())
    }

    fn subscription(&self, on: bool, prefix: &[u8]) -> Result<bool, Fail> {
        if !matches!(self.0.kind, Kind::Sub | Kind::XSub) {
            return Err(Fail::Kind);
        }
        Ok(self.0.lk().s.subscribe(on, prefix))
    }

    /// REQ: ask no more for the answer (after `Late`, for instance), so that the next question can be sent. The connection is ended,
    /// and made again if it is ours, so that a late answer is not taken for another's.
    pub fn abandon(&self) {
        let mut g = self.0.lk();
        if let Some(t) = g.s.abandon().and_then(|n| g.open.get(&n)) {
            let _ = t.shutdown(Shutdown::Both);
        }
    }

    /// Peers that are connected.
    pub fn peers(&self) -> usize {
        self.0.lk().s.pipes.values().filter(|p| p.link.is_some()).count()
    }

    /// Messages that wait to be read.
    pub fn waiting(&self) -> usize {
        self.0.lk().s.unread()
    }

    /// Messages lost so far for want of room (PUB, XPUB, SUB, XSUB, ROUTER) or of a receiver (ROUTER, REP).
    pub fn dropped(&self) -> u64 {
        self.0.lk().s.dropped
    }

    /// Go on sending what waits for up to `linger` (None: for ever), then end everything. Gives how many messages were left over.
    pub fn close(self, linger: Option<Duration>) -> usize {
        self.end(linger)
    }

    /// End everything now, also under those who wait in `send` or `recv`.
    pub fn stop(&self) {
        self.end(Some(Duration::ZERO));
    }

    fn end(&self, linger: Option<Duration>) -> usize {
        let i = &*self.0;
        let end = linger.map(|l| Instant::now() + l);
        let mut g = i.lk();
        if g.s.closing {
            return 0;
        }
        g.s.closing = true;
        let doors = std::mem::take(&mut g.doors);
        drop(g);
        i.tell_all();
        doors.into_iter().for_each(Door::close);
        let mut g = i.rest(i.lk(), end, |g| g.s.waiting() == 0);
        let left = g.s.pipes.values().map(|p| p.out.q.len()).sum();
        // the writers say that this was all, the other sides hang up, and only then the sockets go: ended with something unread, a
        // socket would take back what it has sent
        g.s.closed = true;
        g.hang_up(linger.is_some_and(|l| l.is_zero()));
        drop(g);
        i.tell_all();
        let soon = Instant::now() + Duration::from_secs(1);
        let g = i.rest(i.lk(), Some(end.map_or(soon, |e| e.min(soon))), |g| g.open.is_empty());
        g.hang_up(true);
        left
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        self.end(Some(self.0.setup.linger));
    }
}
