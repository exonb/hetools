//! What both sides have in common: a connection with its state, and a request as something to read from and to write to.
use crate::conn::{Pull, State};
use crate::serve::Reply;
use crate::sessions::{code_from_wire, CREDIT};
use crate::types::code;
use he_h2::{Ask, Denied};
use he_quic::{App, Broken, Conn, End, Event, Guard, Link, Socket, Wakes};
use std::io::{self, BufRead, Error, ErrorKind, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

/// bytes that a body takes over at once
const PIECE: usize = 1 << 16;
/// what waits for the beginning or the end of the connection
pub const END: u64 = 3 << 62;

pub type Handler = Arc<dyn Fn(Ask, Body, Reply) + Send + Sync>;

/// What lives with a connection.
pub struct Site {
    pub(crate) h3: State,
    /// of a server
    pub(crate) handler: Option<Handler>,
}

impl App for Site {
    fn event(&mut self, c: &mut Conn, e: Event, wakes: &Wakes, link: &Arc<Link<Self>>) {
        self.h3.event(c, &e);
        self.h3.wake.drain(..).for_each(|k| wakes.wake(k));
        match e {
            Event::Streams(_) => wakes.wake(CREDIT),
            Event::Connected => wakes.wake(END),
            _ => {}
        }
        for (id, ask) in std::mem::take(&mut self.h3.ready) {
            let Some(h) = self.handler.clone() else { return };
            let hold = Hold::new(link, id, true);
            let run = move || {
                hold.idle.store(false, Ordering::Release);
                h(ask, Body::new(hold.clone()), Reply::new(hold));
            };
            if std::thread::Builder::new().name("h3 request".into()).spawn(run).is_err() {
                self.h3.fail(c, code::EXCESSIVE_LOAD, "no more threads");
            }
        }
    }
}

/// The connection is over: how that came.
pub(crate) fn gone(h: &State) -> Error {
    let kind = if h.end == Some(End::Silence) { ErrorKind::TimedOut } else { ErrorKind::ConnectionAborted };
    Error::new(kind, h.end.as_ref().map_or("the connection is closed".into(), End::to_string))
}

/// Nothing more comes on a stream: the other side has broken it off, or it was at fault, or the connection is over.
pub(crate) fn lost(h: &State, c: &Conn, id: u64) -> Error {
    match c.peek(id) {
        _ if h.over => gone(h),
        Err(Broken::Reset(code)) => Error::new(ErrorKind::ConnectionReset, format!("the other side has broken off with {code:#x}")),
        _ => Error::new(ErrorKind::ConnectionReset, "the request was given up, or what came for it was malformed"),
    }
}

fn denied(h: &State, d: Denied) -> Error {
    match d {
        Denied::Misuse => Error::new(ErrorKind::InvalidInput, "an answer out of order, or with a field that may not be sent"),
        _ if h.over => gone(h),
        _ => Error::new(ErrorKind::ConnectionReset, "the other side does not want it any more"),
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
    pub fn new(link: &Arc<Link<Site>>, id: u64, idle: bool) -> Arc<Hold> {
        Arc::new(Hold { link: link.clone(), id, idle: AtomicBool::new(idle) })
    }

    /// Works on the connection; threads that wait for what has changed are woken.
    pub fn with<T>(&self, f: impl FnOnce(&mut State, &mut Conn) -> T) -> T {
        with(&mut self.link.lock(), f)
    }

    pub fn attempt<T>(&self, f: impl FnOnce(&mut State, &mut Conn) -> Result<T, Denied>) -> io::Result<T> {
        self.with(|h, c| f(h, c).map_err(|d| denied(h, d)))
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

/// The body of a request or an answer, or what comes out of a tunnel. It ends early with an error, never silently.
pub struct Body {
    hold: Arc<Hold>,
    buf: Vec<u8>,
    at: usize,
}

impl Body {
    pub(crate) fn new(hold: Arc<Hold>) -> Body {
        Body { hold, buf: Vec::new(), at: 0 }
    }

    pub(crate) fn hold(&self) -> &Arc<Hold> {
        &self.hold
    }

    pub fn line(&self) -> Line {
        Line(Arc::downgrade(&self.hold.link))
    }
}

/// The connection that a request came over, to cut it from any thread, also while others wait for something on it.
#[derive(Clone)]
pub struct Line(Weak<Link<Site>>);

impl Line {
    /// Closes the connection at once: all that waits on it gets an error.
    pub fn close(&self) {
        if let Some(l) = self.0.upgrade() {
            with(&mut l.lock(), |h, c| h.fail(c, code::NO_ERROR, ""));
        }
    }
}

impl Drop for Body {
    fn drop(&mut self) {
        self.hold.with(|h, c| h.unread(c, self.hold.id));
    }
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
                    Pull::Wait if g.app.h3.over => return Err(gone(&g.app.h3)),
                    Pull::Broken => return Err(lost(&g.app.h3, &g.conn, *id)),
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

/// Writes a part of a body; waits for room at most as long as the limits allow without any progress.
pub(crate) fn push(hold: &Hold, mut d: &[u8]) -> io::Result<()> {
    let id = hold.id;
    let mut g = hold.link.lock();
    let mut since = Instant::now();
    while !d.is_empty() {
        if g.app.h3.over {
            return Err(gone(&g.app.h3));
        }
        match with(&mut g, |h, c| h.write(c, id, d).map_err(|d| denied(h, d)))? {
            0 => {
                let Some(left) = g.app.h3.lim.stall.checked_sub(since.elapsed()).filter(|t| !t.is_zero()) else {
                    with(&mut g, |h, c| h.reset(c, id, code::CANCELLED));
                    return Err(Error::new(ErrorKind::TimedOut, "the other side takes nothing"));
                };
                g = g.wait(id, Some(left));
            }
            n => (d, since) = (&d[n..], Instant::now()),
        }
    }
    Ok(())
}

/// The body of an answer or of a request: every write is sent as soon as the way allows. Without [`Out::finish`] the other side
/// learns that it broke off.
pub struct Out {
    pub(crate) hold: Arc<Hold>,
    /// of the length that was promised
    pub(crate) left: Option<u64>,
    /// false: the request was a HEAD or so, what is written goes nowhere
    pub(crate) body: bool,
    /// said when it breaks off
    pub(crate) code: u64,
    pub(crate) done: bool,
}

impl Out {
    /// The end of the body; an error if it is not as long as it was said to be.
    pub fn finish(mut self) -> io::Result<()> {
        if self.done {
            return Ok(());
        }
        if self.left.is_some_and(|n| n > 0) {
            return Err(Error::new(ErrorKind::InvalidInput, "a body shorter than its content-length"));
        }
        self.done = true;
        self.hold.attempt(|h, c| h.finish(c, self.hold.id))
    }
}

impl Write for Out {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        if self.body && !b.is_empty() {
            if let Some(n) = &mut self.left {
                *n = n.checked_sub(b.len() as u64).ok_or_else(|| Error::new(ErrorKind::InvalidInput, "a body longer than its content-length"))?;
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
            self.hold.with(|h, c| h.reset(c, self.hold.id, self.code));
        }
    }
}

/// The code of an application out of one that a stream was broken off with.
pub(crate) fn app_code(h: u64) -> String {
    code_from_wire(h).map_or(format!("{h:#x}"), |n| format!("code {n}"))
}

/// Takes leave on all connections of a socket, until the last request there is is through or the time is over.
pub(crate) fn leave(socket: &Socket<Site>, most: Duration) {
    let since = Instant::now();
    socket.shut();
    let links = socket.links();
    links.iter().for_each(|l| with(&mut l.lock(), |h, c| h.leave(c)));
    for l in &links {
        let mut g = l.lock();
        while !g.app.h3.over {
            let Some(left) = most.checked_sub(since.elapsed()).filter(|t| !t.is_zero()) else { return };
            g = g.wait(END, Some(left));
        }
    }
}
