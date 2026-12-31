//! A connection over a pair of blocking halves. The caller's thread reads, every request has a thread of its own, and one more
//! writes what belongs to no request. A body is written by the thread that has it, out of its own memory, when [`Conn::turn`]
//! names its stream: so nothing is copied, and with one stream at work no thread waits for another.
use crate::conn::Conn;
use crate::types::{Ask, Code, Denied, Event, Fields, Limits, Turn};
use he_http::Answer;
use std::collections::BTreeMap;
use std::io::{self, BufRead, Error, ErrorKind, IoSlice, Read, Write};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// bodies up to this are written together with what goes before them
const SMALL: usize = 4096;
const INPUT: usize = 1 << 16;

type Writer = Box<dyn Write + Send>;

struct Slot {
    /// received and not yet taken
    body: Vec<u8>,
    ended: bool,
    reset: Option<Code>,
    wake: Arc<Condvar>,
}

struct State {
    conn: Conn,
    slots: BTreeMap<u32, Slot>,
    /// given out and not yet written
    turn: Option<Turn>,
    /// what is to be written before the body of the turn
    head: Vec<u8>,
    /// away while a turn is written; none for ever once the connection is over
    w: Option<Writer>,
    closed: bool,
}

struct Link {
    state: Mutex<State>,
    control: Condvar,
    stall: Duration,
}

fn gone() -> Error {
    Error::new(ErrorKind::ConnectionAborted, "the connection is closed")
}

fn denied(d: Denied) -> Error {
    match d {
        Denied::Gone => ErrorKind::ConnectionReset.into(),
        Denied::Misuse => Error::new(ErrorKind::InvalidInput, "an answer out of order, or with a field that may not be sent"),
    }
}

impl State {
    /// Gives out the next turn, if none is on.
    fn kick(&mut self, link: &Link) {
        if self.turn.is_none() && !self.closed {
            self.turn = self.conn.turn(&mut self.head);
            match self.turn {
                Some(Turn::Data { id, .. }) => self.wake(id),
                Some(Turn::Control) => link.control.notify_all(),
                None if self.conn.over() => link.control.notify_all(),
                None => {}
            }
        }
    }

    fn wake(&self, id: u32) {
        if let Some(s) = self.slots.get(&id) {
            s.wake.notify_all();
        }
    }

    fn close(&mut self, link: &Link) {
        self.closed = true;
        self.w = None;
        self.slots.values().for_each(|s| s.wake.notify_all());
        link.control.notify_all();
    }

    /// The stream still lives for whoever answers it.
    fn alive(&self, id: u32) -> io::Result<()> {
        match self.slots.get(&id) {
            _ if self.closed || self.conn.failed().is_some() => Err(gone()),
            Some(s) if s.reset.is_none() => Ok(()),
            _ => Err(Error::new(ErrorKind::ConnectionReset, "the request was given up")),
        }
    }
}

impl Link {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Writes the turn that is on, which is the caller's, and gives out the next.
    fn write<'a>(&'a self, mut s: MutexGuard<'a, State>, body: &[u8]) -> MutexGuard<'a, State> {
        let (mut head, w) = (std::mem::take(&mut s.head), s.w.take());
        drop(s);
        let done = w.map(|mut w| write_both(&mut w, &mut head, body).map(|()| w));
        head.clear();
        let mut s = self.lock();
        (s.head, s.turn) = (head, None);
        match done {
            Some(Ok(w)) if !s.closed => s.w = Some(w),
            _ => s.close(self),
        }
        s.kick(self);
        s
    }

    /// Offers `data` and returns when it is written.
    fn push(&self, id: u32, data: &[u8], ends: bool) -> io::Result<()> {
        let mut s = self.lock();
        s.alive(id)?;
        s.conn.offer(id, data.len(), ends).map_err(denied)?;
        self.flow(s, id, data)
    }

    fn flow<'a>(&'a self, mut s: MutexGuard<'a, State>, id: u32, data: &[u8]) -> io::Result<()> {
        let Some(wake) = s.slots.get(&id).map(|x| x.wake.clone()) else { return Err(gone()) };
        let (mut at, mut since) = (0, Instant::now());
        s.kick(self);
        loop {
            match s.turn {
                Some(Turn::Data { id: i, len, .. }) if i == id && !s.closed => {
                    s = self.write(s, &data[at..at + len]);
                    (at, since) = (at + len, Instant::now());
                }
                _ => {
                    s.alive(id)?;
                    if !s.conn.waits(id) {
                        return Ok(());
                    }
                    let Some(left) = self.stall.checked_sub(since.elapsed()) else {
                        s.conn.reset(id, Code::Cancel);
                        s.kick(self);
                        return Err(Error::new(ErrorKind::TimedOut, "the client takes nothing"));
                    };
                    s = wake.wait_timeout(s, left).unwrap_or_else(|e| e.into_inner()).0;
                }
            }
        }
    }

    /// The thread for what is no stream's; it ends with the connection.
    fn control(&self) {
        let mut s = self.lock();
        while !s.closed {
            if s.turn == Some(Turn::Control) {
                s = self.write(s, &[]);
            } else if s.turn.is_none() && s.conn.over() {
                s.close(self);
            } else {
                s = self.control.wait(s).unwrap_or_else(|e| e.into_inner());
            }
        }
    }
}

fn write_both(w: &mut Writer, head: &mut Vec<u8>, mut body: &[u8]) -> io::Result<()> {
    if body.len() <= SMALL {
        head.extend_from_slice(body);
        body = &[];
    }
    let mut all = [IoSlice::new(head), IoSlice::new(body)];
    let mut all = if body.is_empty() { &mut all[..1] } else { &mut all[..] };
    while !all.is_empty() {
        match w.write_vectored(all) {
            Ok(0) => return Err(ErrorKind::WriteZero.into()),
            Ok(n) => IoSlice::advance_slices(&mut all, n),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    w.flush()
}

/// What the two ends of a stream share; the stream is let go with the last of them.
struct Hold {
    link: Arc<Link>,
    id: u32,
}

impl Drop for Hold {
    fn drop(&mut self) {
        let mut s = self.link.lock();
        if let Some(slot) = s.slots.remove(&self.id) {
            s.conn.consumed(self.id, slot.body.len());
        }
        s.conn.release(self.id);
        s.kick(&self.link);
    }
}

/// The body of a request, or what comes out of a tunnel. It ends early with an error, never silently.
pub struct Body {
    hold: Arc<Hold>,
    buf: Vec<u8>,
    at: usize,
    /// the client waits to be told to send it
    expected: bool,
}

impl BufRead for Body {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.at == self.buf.len() {
            let Hold { link, id } = &*self.hold;
            self.buf.clear();
            self.at = 0;
            let mut s = link.lock();
            if std::mem::take(&mut self.expected) {
                s.conn.go_on(*id);
                s.kick(link);
            }
            loop {
                let st = &mut *s;
                let slot = st.slots.get_mut(id).ok_or_else(gone)?;
                if !slot.body.is_empty() {
                    std::mem::swap(&mut slot.body, &mut self.buf);
                    st.conn.consumed(*id, self.buf.len());
                    st.kick(link);
                    break;
                }
                if slot.ended {
                    break;
                }
                let wake = slot.wake.clone();
                s.alive(*id)?;
                s = wake.wait(s).unwrap_or_else(|e| e.into_inner());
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
    /// The whole answer, as over HTTP/1.1; returns when it is written.
    pub fn send(mut self, a: &Answer) -> io::Result<()> {
        let Some(hold) = self.0.take() else { return Err(gone()) };
        let (link, id) = (&hold.link, hold.id);
        let fields = head_fields(a.mime, Some(a.body.len() as u64), &format!("Cache-Control: no-store\r\n{}", a.head));
        let mut s = link.lock();
        s.alive(id)?;
        let body = s.conn.respond(id, a.status, fields, a.body.is_empty()).map_err(denied)?;
        if body {
            s.conn.offer(id, a.body.len(), true).map_err(denied)?;
        }
        link.flow(s, id, if body { &a.body } else { &[] })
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
        let Some(hold) = self.0.take() else { return Err(gone()) };
        let mut s = hold.link.lock();
        s.alive(hold.id)?;
        let body = s.conn.respond(hold.id, status, fields, false).map_err(denied)?;
        s.kick(&hold.link);
        drop(s);
        Ok(Out { hold, left: left.filter(|_| body), body, tunnel, done: !body })
    }
}

impl Drop for Reply {
    fn drop(&mut self) {
        if let Some(hold) = self.0.take() {
            let mut s = hold.link.lock();
            // (it may be gone already)
            let _ = s.conn.respond(hold.id, 500, Vec::new(), true);
            s.kick(&hold.link);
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

/// The body of an answer: every write is sent at once and returns when it is written. Without [`Out::finish`] the client learns
/// that the answer broke off.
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
        self.hold.link.push(self.hold.id, &[], true)
    }
}

impl Write for Out {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        if self.body && !b.is_empty() {
            if let Some(n) = &mut self.left {
                *n = n.checked_sub(b.len() as u64).ok_or_else(|| Error::new(ErrorKind::InvalidInput, "an answer longer than its content-length"))?;
            }
            self.hold.link.push(self.hold.id, b, false)?;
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
            let mut s = self.hold.link.lock();
            s.conn.reset(self.hold.id, if self.tunnel { Code::Cancel } else { Code::Internal });
            s.kick(&self.hold.link);
        }
    }
}

/// Answers a connection until it is over: `handler` gets every request in a thread of its own; what it is given may outlive it
/// (an event stream handed to someone else, a tunnel with a thread for either direction).
///
/// `r` may give up waiting (`TimedOut` / `WouldBlock`, as a socket with a read timeout): then a client without open requests is
/// taken leave of, another one is asked for a sign of life, and the second time in a row ends the connection. A write timeout
/// belongs on `w`, which is dropped at the end; to close the socket is the caller's.
pub fn serve<H>(mut r: impl Read, w: impl Write + Send + 'static, limits: Limits, handler: H) -> io::Result<()>
where
    H: Fn(Ask, Body, Reply) + Send + Sync + 'static,
{
    let state = State { conn: Conn::new(limits), slots: BTreeMap::new(), turn: None, head: Vec::new(), w: Some(Box::new(w)), closed: false };
    let link = Arc::new(Link { state: Mutex::new(state), control: Condvar::new(), stall: limits.stall });
    let handler = Arc::new(handler);
    let l = link.clone();
    let control = std::thread::Builder::new().name("h2 control".into()).spawn(move || l.control())?;
    link.lock().kick(&link);
    let end = read(&mut r, &link, &handler);
    let mut s = link.lock();
    if s.conn.failed().is_none() && !s.conn.over() {
        s.close(&link);
    }
    let failed = s.conn.failed();
    s.slots.values().for_each(|x| x.wake.notify_all());
    s.kick(&link);
    drop(s);
    let _ = control.join();
    match failed {
        Some(code) => Err(Error::new(ErrorKind::InvalidData, format!("HTTP/2: {code:?}"))),
        None => end,
    }
}

/// Until the connection is over, or the client gone.
fn read<H>(r: &mut impl Read, link: &Arc<Link>, handler: &Arc<H>) -> io::Result<()>
where
    H: Fn(Ask, Body, Reply) + Send + Sync + 'static,
{
    let (mut buf, mut have, mut quiet) = (vec![0; INPUT], 0, false);
    loop {
        match r.read(&mut buf[have..]) {
            Ok(0) => return Ok(()),
            Ok(n) => (have, quiet) = (have + n, false),
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {
                if quiet {
                    return Ok(());
                }
                quiet = true;
                let mut s = link.lock();
                if s.conn.idle() { s.conn.leave() } else { s.conn.ping() }
                s.kick(link);
                continue;
            }
            Err(e) => return Err(e),
        }
        let (used, asked, over) = take(link, &buf[..have]);
        buf.copy_within(used..have, 0);
        have -= used;
        for (ask, body, reply) in asked {
            let h = handler.clone();
            // (no thread to be had: the reply is dropped, which is a 500)
            let _ = std::thread::Builder::new().name("h2 request".into()).spawn(move || h(ask, body, reply));
        }
        if over {
            return Ok(());
        }
    }
}

type Asked = Vec<(Ask, Body, Reply)>;

fn take(link: &Arc<Link>, b: &[u8]) -> (usize, Asked, bool) {
    let mut asked = Vec::new();
    let mut guard = link.lock();
    let s = &mut *guard;
    let (used, events) = s.conn.receive(b, Instant::now());
    for e in events {
        match e {
            Event::Request { id, ask, ends } => {
                s.slots.insert(id, Slot { body: Vec::new(), ended: ends, reset: None, wake: Arc::new(Condvar::new()) });
                let hold = Arc::new(Hold { link: link.clone(), id });
                let expected = !ends && ask.head.header("expect").eq_ignore_ascii_case("100-continue");
                asked.push((ask, Body { hold: hold.clone(), buf: Vec::new(), at: 0, expected }, Reply(Some(hold))));
            }
            Event::Data { id, data, ends } => match s.slots.get_mut(&id) {
                Some(slot) => {
                    slot.body.extend_from_slice(data);
                    slot.ended = ends;
                    slot.wake.notify_all();
                }
                None => s.conn.consumed(id, data.len()),
            },
            Event::Reset { id, code } => {
                if let Some(slot) = s.slots.get_mut(&id) {
                    slot.reset = Some(code);
                    slot.wake.notify_all();
                }
            }
        }
    }
    s.kick(link);
    let over = s.closed || s.conn.over();
    (used, asked, over)
}
