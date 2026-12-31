//! The server: every request gets a thread of its own. The handler interface is that of `he_h2`.
use crate::conn::{Pull, State};
use crate::sessions::code_from_wire;
use crate::session::Session;
use crate::types::{code, Limits};
use he_h2::{Ask, Denied, Fields};
use he_http::Answer;
use he_quic::{App, Conn, Event, Guard, Link, Socket, Wakes};
use std::io::{self, BufRead, Error, ErrorKind, Read, Write};
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// bytes that a body takes over at once
const PIECE: usize = 1 << 16;
/// the end of the connection wakes all; nothing else wakes this
const END: u64 = 3 << 62;

type Handler = Arc<dyn Fn(Ask, Body, Reply) + Send + Sync>;

/// What lives with a connection.
pub struct Site {
    pub(crate) h3: State,
    handler: Handler,
}

impl App for Site {
    fn event(&mut self, c: &mut Conn, e: Event, wakes: &Wakes, link: &Arc<Link<Self>>) {
        self.h3.event(c, &e);
        self.h3.wake.drain(..).for_each(|k| wakes.wake(k));
        if let Event::Streams(_) = e {
            wakes.wake(crate::sessions::CREDIT);
        }
        for (id, ask) in std::mem::take(&mut self.h3.ready) {
            let (h, hold) = (self.handler.clone(), Arc::new(Hold { link: link.clone(), id, idle: AtomicBool::new(true) }));
            let run = move || {
                hold.idle.store(false, Ordering::Release);
                h(ask, Body { hold: hold.clone(), buf: Vec::new(), at: 0 }, Reply(Some(hold)));
            };
            if std::thread::Builder::new().name("h3 request".into()).spawn(run).is_err() {
                self.h3.fail(c, code::EXCESSIVE_LOAD, "no more threads");
            }
        }
    }
}

pub(crate) fn gone() -> Error {
    Error::new(ErrorKind::ConnectionAborted, "the connection is closed")
}

pub(crate) fn denied(d: Denied) -> Error {
    match d {
        Denied::Gone => Error::new(ErrorKind::ConnectionReset, "the request was given up"),
        Denied::Misuse => Error::new(ErrorKind::InvalidInput, "an answer out of order, or with a field that may not be sent"),
    }
}

/// What the two ends of a stream share; the stream is let go with the last of them.
pub(crate) struct Hold {
    pub link: Arc<Link<Site>>,
    pub id: u64,
    /// its thread has not begun; if there is none to be had, this is dropped under the lock
    idle: AtomicBool,
}

impl Hold {
    /// Works on the connection; threads that wait for what has changed are woken.
    pub fn with<T>(&self, f: impl FnOnce(&mut State, &mut Conn) -> T) -> T {
        with(&mut self.link.lock(), f)
    }
}

pub(crate) fn with<T>(g: &mut Guard<Site>, f: impl FnOnce(&mut State, &mut Conn) -> T) -> T {
    let g = &mut **g;
    let t = f(&mut g.app.h3, &mut g.conn);
    g.app.h3.wake.drain(..).for_each(|k| g.wakes.wake(k));
    t
}

impl Drop for Hold {
    fn drop(&mut self) {
        if !*self.idle.get_mut() {
            self.with(|h, c| h.release(c, self.id));
        }
    }
}

/// The body of a request, or what comes out of a tunnel. It ends early with an error, never silently.
pub struct Body {
    hold: Arc<Hold>,
    buf: Vec<u8>,
    at: usize,
}

impl BufRead for Body {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.at == self.buf.len() {
            let Hold { link, id, .. } = &*self.hold;
            self.buf.clear();
            self.at = 0;
            let mut g = link.lock();
            loop {
                let buf = &mut self.buf;
                let got = with(&mut g, |h, c| {
                    if h.sessions.has(*id) {
                        return Pull::End;
                    }
                    h.go_on(c, *id);
                    // several small frames in one go
                    let mut got = h.pull(c, *id, buf);
                    while got == Pull::Some && buf.len() < PIECE {
                        if h.pull(c, *id, buf) != Pull::Some {
                            break;
                        }
                        got = Pull::Some;
                    }
                    got
                });
                match got {
                    Pull::Some | Pull::End => break,
                    _ if g.app.h3.over => return Err(gone()),
                    Pull::Broken => return Err(denied(Denied::Gone)),
                    Pull::Wait => g = g.wait(*id, None),
                }
            }
        }
        Ok(&self.buf[self.at..])
    }

    fn consume(&mut self, n: usize) {
        self.at = (self.at + n).min(self.buf.len());
    }
}

impl Read for Body {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let n = self.fill_buf()?.read(b)?;
        self.consume(n);
        Ok(n)
    }
}

/// The answer that is still to be given; dropped without one, it is a 500.
pub struct Reply(Option<Arc<Hold>>);

impl Reply {
    /// The whole answer, as over HTTP/1.1; returns when all of it is on its way or waits for it in the buffer of the connection.
    pub fn send(mut self, a: &Answer) -> io::Result<()> {
        let hold = self.0.take().ok_or_else(gone)?;
        let fields = head_fields(a.mime, Some(a.body.len() as u64), &format!("Cache-Control: no-store\r\n{}", a.head));
        if hold.with(|h, c| h.respond(c, hold.id, a.status, &fields, a.body.is_empty())).map_err(denied)? {
            push(&hold, &a.body)?;
            hold.with(|h, c| h.finish(c, hold.id)).map_err(denied)?;
        }
        Ok(())
    }

    /// The head of an answer whose body follows piece by piece, with the arguments of `he_http::begin`: `more` are further
    /// lines, each closed by CRLF. `len` None: the length is not known.
    pub fn begin(self, status: u16, mime: &str, len: Option<u64>, more: &str) -> io::Result<Out> {
        self.start(status, head_fields(mime, len, more), len, false)
    }

    /// Accepts a tunnel, with the subprotocol chosen for a WebSocket: from now on its bytes go through [`Body`] and [`Out`].
    pub fn accept(self, protocol: Option<&str>) -> io::Result<Out> {
        self.start(200, protocol.map(|p| ("sec-websocket-protocol".into(), p.into())).into_iter().collect(), None, true)
    }

    fn start(mut self, status: u16, fields: Fields, left: Option<u64>, tunnel: bool) -> io::Result<Out> {
        let hold = self.0.take().ok_or_else(gone)?;
        let body = hold.with(|h, c| {
            // (a session is accepted in another way)
            let session = h.sessions.has(hold.id) && (200..300).contains(&status);
            if session { Err(Denied::Misuse) } else { h.respond(c, hold.id, status, &fields, false) }
        });
        let body = match body {
            Err(Denied::Misuse) => {
                self.0 = Some(hold);
                return Err(denied(Denied::Misuse));
            }
            b => b.map_err(denied)?,
        };
        Ok(Out { hold, left: left.filter(|_| body), body, tunnel, done: !body })
    }

    /// Accepts a WebTransport session: a request with `head.header("upgrade") == "webtransport"`. Look at its `origin` before: a
    /// browser lets any page ask.
    pub fn webtransport(mut self) -> io::Result<Session> {
        let hold = self.0.take().ok_or_else(gone)?;
        match hold.with(|h, c| h.accept_session(c, hold.id)) {
            Ok(()) => Ok(Session::new(hold)),
            Err(d) => {
                self.0 = Some(hold);
                Err(denied(d))
            }
        }
    }
}

impl Drop for Reply {
    fn drop(&mut self) {
        if let Some(hold) = self.0.take() {
            // (it may be gone already)
            let _ = hold.with(|h, c| h.respond(c, hold.id, 500, &Vec::new(), true));
        }
    }
}

fn head_fields(mime: &str, len: Option<u64>, more: &str) -> Fields {
    let mut f: Fields = vec![("content-type".into(), mime.into())];
    f.extend(len.map(|n| ("content-length".into(), n.to_string())));
    f.push(("x-content-type-options".into(), "nosniff".into()));
    f.extend(more.split("\r\n").filter(|l| !l.is_empty()).map(|l| l.split_once(':').unwrap_or((l, ""))).map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string())));
    f
}

/// Writes a part of a body; waits for room at most as long as the limits allow without any progress.
fn push(hold: &Hold, mut d: &[u8]) -> io::Result<()> {
    let id = hold.id;
    let mut g = hold.link.lock();
    let mut since = Instant::now();
    while !d.is_empty() {
        if g.app.h3.over {
            return Err(gone());
        }
        match with(&mut g, |h, c| h.write(c, id, d)).map_err(denied)? {
            0 => {
                let Some(left) = g.app.h3.lim.stall.checked_sub(since.elapsed()).filter(|t| !t.is_zero()) else {
                    with(&mut g, |h, c| h.reset(c, id, code::CANCELLED));
                    return Err(Error::new(ErrorKind::TimedOut, "the client takes nothing"));
                };
                g = g.wait(id, Some(left));
            }
            n => (d, since) = (&d[n..], Instant::now()),
        }
    }
    Ok(())
}

/// The body of an answer: every write is sent as soon as the way allows. Without [`Out::finish`] the client learns that the answer
/// broke off.
pub struct Out {
    hold: Arc<Hold>,
    left: Option<u64>,
    /// false: the request was a HEAD or so, what is written goes nowhere
    body: bool,
    tunnel: bool,
    done: bool,
}

impl Out {
    /// The end of the answer; an error if it is not as long as it was said to be.
    pub fn finish(mut self) -> io::Result<()> {
        if self.done {
            return Ok(());
        }
        if self.left.is_some_and(|n| n > 0) {
            return Err(Error::new(ErrorKind::InvalidInput, "an answer shorter than its content-length"));
        }
        self.done = true;
        self.hold.with(|h, c| h.finish(c, self.hold.id)).map_err(denied)
    }
}

impl Write for Out {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        if self.body && !b.is_empty() {
            if let Some(n) = &mut self.left {
                *n = n.checked_sub(b.len() as u64).ok_or_else(|| Error::new(ErrorKind::InvalidInput, "an answer longer than its content-length"))?;
            }
            push(&self.hold, b)?;
        }
        Ok(b.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for Out {
    fn drop(&mut self) {
        if !self.done {
            let code = if self.tunnel { code::CANCELLED } else { code::INTERNAL };
            self.hold.with(|h, c| h.reset(c, self.hold.id, code));
        }
    }
}

/// An HTTP/3 server on a UDP socket. Dropped, it closes all connections at once.
pub struct Server {
    socket: Socket<Site>,
}

impl Server {
    /// `tls`: the identity, with `h3` among its protocols ([`crate::ALPN`]). `reset_key`: secret bytes that stay the same when the
    /// program starts again, so that clients of the last run learn at once that it is gone. `handler` gets every request in a thread
    /// of its own; what it is given may outlive it.
    pub fn new(udp: UdpSocket, tls: Arc<he_tls::Server>, reset_key: Option<[u8; 32]>, lim: Limits, handler: impl Fn(Ask, Body, Reply) + Send + Sync + 'static) -> io::Result<Server> {
        if !tls.alpn.iter().any(|a| a == crate::ALPN) {
            return Err(Error::new(ErrorKind::InvalidInput, "the identity does not speak h3"));
        }
        let handler: Handler = Arc::new(handler);
        let make = move || Site { h3: State::new(lim), handler: handler.clone() };
        Ok(Server { socket: Socket::new(udp, lim.quic(), Some(tls), reset_key, make)? })
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.socket.local_addr()
    }

    /// Connections there are.
    pub fn connections(&self) -> usize {
        self.socket.links().len()
    }

    /// Takes leave: no new connections and requests; returns when the last answer has arrived, or the time is over.
    pub fn leave(self, most: Duration) {
        let since = Instant::now();
        self.socket.shut();
        let links = self.socket.links();
        links.iter().for_each(|l| with(&mut l.lock(), |h, c| h.leave(c)));
        for l in &links {
            let mut g = l.lock();
            while !g.app.h3.over {
                let Some(left) = most.checked_sub(since.elapsed()).filter(|t| !t.is_zero()) else { return };
                g = g.wait(END, Some(left));
            }
        }
    }
}

/// The code of an application out of one that a stream was broken off with.
pub(crate) fn app_code(h: u64) -> String {
    code_from_wire(h).map_or(format!("{h:#x}"), |n| format!("code {n}"))
}
