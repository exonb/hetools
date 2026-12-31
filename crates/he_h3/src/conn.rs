//! The protocol of one connection, of either side, over the streams of [`he_quic::Conn`], without I/O and without waiting.
use crate::frame::{self, *};
use crate::message::{answer, ask, is_field, is_trailer, priority, NAMED, SILENT};
use crate::qpack;
use crate::sessions::{Sessions, CREDIT};
use crate::types::{code, Limits};
use he_h2::{Ask, Denied, Fields, Priority};
use he_quic::coding::{put, take};
use he_quic::{Broken, Conn, End, Event};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

/// the longest frame that is read on a control stream
const CONTROL_MAX: u64 = 4096;
/// priorities of requests that have not come yet
const EARLY: usize = 32;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    /// before the fields; `true`: something has come, a stream of a session it is not
    Head(bool),
    Body,
    Trailers,
    /// all is read
    Over,
    /// for a fault: nothing more is read
    Broken,
}

/// A stream for a request: at the server what comes is the request, at the client the answer.
struct Request {
    phase: Phase,
    /// the frame that is being read: its kind and what is left of it
    frame: Option<(u64, u64)>,
    /// the length of the body as it was said, and what has come of it
    expects: Option<u64>,
    got: u64,
    /// a WebTransport request that waits for the settings of the client
    parked: Option<Ask>,
    tunnel: bool,
    /// a HEAD: the answer has no body
    bare: bool,
    /// the client waits to be told to send the body
    go_on: bool,
    /// the head of what this side has to say was sent, and its end
    answered: bool,
    ends: bool,
    /// a handler has it, or whoever has asked
    held: bool,
    /// the client has given it up
    lost: bool,
    /// client: the answer has begun
    reply: Option<(u16, Fields)>,
    /// client: the server has not looked at it
    refused: bool,
}

impl Request {
    fn new() -> Request {
        Request {
            phase: Phase::Head(false),
            frame: None,
            expects: None,
            got: 0,
            parked: None,
            tunnel: false,
            bare: false,
            go_on: false,
            answered: false,
            ends: false,
            held: false,
            lost: false,
            reply: None,
            refused: false,
        }
    }
}

/// What has come of an answer.
pub enum Reply {
    Head(u16, Fields),
    Wait,
    /// it can be asked for again elsewhere
    Refused,
    Broken,
}

/// What can be read of a body.
#[derive(Debug, PartialEq, Eq)]
pub enum Pull {
    Some,
    Wait,
    End,
    /// broken off, or never there
    Broken,
}

enum Part {
    Data(usize),
    Fields(Vec<u8>),
    /// longer than allowed
    Large,
    /// it is a stream of this session
    Session(u64),
    Wait,
    End,
    Broken,
}

enum Uni {
    New,
    /// the control stream: whether the settings came, what is left of a frame that means nothing
    Control(bool, u64),
    Encoder,
    Decoder,
}

pub struct State {
    client: bool,
    pub lim: Limits,
    /// the connection is over, or about to be
    pub over: bool,
    /// how it ended
    pub end: Option<End>,
    pub sessions: Sessions,
    /// requests for a handler, in the order they came
    pub ready: Vec<(u64, Ask)>,
    /// threads waiting for these keys have to look again
    pub wake: Vec<u64>,
    control: Option<u64>,
    uni: BTreeMap<u64, Uni>,
    /// the control stream, the encoder's and the decoder's are there
    have: [bool; 3],
    /// those of the other side: datagrams, WebTransport
    settings: Option<(bool, bool)>,
    max_push: u64,
    requests: BTreeMap<u64, Request>,
    early: BTreeMap<u64, Priority>,
    /// streams of sessions that are over, until the client has ended them too
    linger: BTreeSet<u64>,
    /// the first request that has not come yet
    next: u64,
    /// requests from here on are turned away
    leaving: Option<u64>,
    /// what is left of the other side's allowance, and since when
    burst: (f64, Instant),
}

impl State {
    pub fn new(client: bool, lim: Limits) -> State {
        State {
            client,
            lim,
            over: false,
            end: None,
            sessions: Sessions::default(),
            ready: Vec::new(),
            wake: Vec::new(),
            control: None,
            uni: BTreeMap::new(),
            have: [false; 3],
            settings: None,
            max_push: 0,
            requests: BTreeMap::new(),
            early: BTreeMap::new(),
            linger: BTreeSet::new(),
            next: 0,
            leaving: None,
            burst: (lim.burst as f64, Instant::now()),
        }
    }

    /// The end of the connection.
    pub fn fail(&mut self, c: &mut Conn, code: u64, why: &str) {
        if !self.over {
            self.over = true;
            c.close(Instant::now(), code, why);
        }
    }

    /// Something that costs and carries nothing; false: too much of it.
    fn spend(&mut self, c: &mut Conn) -> bool {
        let now = Instant::now();
        let (left, since) = self.burst;
        let left = (left + now.duration_since(since).as_secs_f64() * self.lim.per_second as f64).min(self.lim.burst as f64) - 1.0;
        self.burst = (left, now);
        if left < 0.0 {
            self.fail(c, code::EXCESSIVE_LOAD, "too much for nothing");
        }
        left >= 0.0
    }

    pub fn event(&mut self, c: &mut Conn, e: &Event) {
        if let Event::Ended(end) = e {
            (self.over, self.end) = (true, Some(end.clone()));
            self.ready.clear();
        }
        if self.over {
            return;
        }
        match *e {
            Event::Ready | Event::Streams(false) => self.begin(c),
            Event::Opened(id) if id & 2 != 0 => drop(self.uni.insert(id, Uni::New)),
            Event::Opened(id) => self.opened(id),
            Event::Readable(id) => self.readable(c, id),
            Event::Stopped(id, _) if self.control == Some(id) => self.fail(c, code::CLOSED_CRITICAL, "the control stream is not wanted"),
            Event::Stopped(id, _) => {
                if self.sessions.has(id) {
                    self.end_session(c, id, 0, String::new());
                } else {
                    self.give_up(c, id);
                }
            }
            Event::Datagram => {
                while let Some(d) = c.recv_datagram() {
                    self.on_datagram(c, &d);
                }
            }
            Event::Through(_) => self.leave_if_idle(c),
            _ => {}
        }
        if self.over {
            self.ready.clear();
        }
    }

    /// The control stream with the settings.
    fn begin(&mut self, c: &mut Conn) {
        if self.control.is_some() {
            return;
        }
        let Some(id) = c.open(false) else { return };
        self.control = Some(id);
        let mut s = vec![setting::FIELDS, self.lim.headers as u64];
        if !self.client && (self.lim.websocket || self.lim.sessions > 0) {
            s.extend([setting::CONNECT, 1]);
        }
        if self.lim.sessions > 0 {
            s.extend([setting::DATAGRAM, 1, setting::DATAGRAM_04, 1, setting::WEBTRANSPORT, 1]);
        }
        let mut o = Vec::new();
        put(&mut o, stream::CONTROL);
        put_ints(&mut o, SETTINGS, &s);
        c.prioritize(id, 0, false);
        let _ = c.push(id, &o);
    }

    fn opened(&mut self, id: u64) {
        self.requests.insert(id, Request::new());
        if !self.client {
            self.next = self.next.max(id + 4);
        }
    }

    fn readable(&mut self, c: &mut Conn, id: u64) {
        if self.uni.contains_key(&id) {
            return self.on_uni(c, id);
        }
        if self.linger.contains(&id) {
            return self.on_linger(c, id);
        }
        if !self.requests.contains_key(&id) {
            return;
        }
        let reset = matches!(c.peek(id), Err(Broken::Reset(_)));
        if reset {
            self.give_up(c, id);
        }
        // (at the client its answer has to come first)
        if self.sessions.has(id) && !(self.client && self.is_early(id)) {
            return self.on_session(c, id);
        }
        if reset {
            let refused = c.peek(id) == Err(Broken::Reset(code::REJECTED));
            match self.requests.get_mut(&id) {
                Some(r) if r.held => (r.phase, r.refused) = (Phase::Broken, refused),
                _ => self.drop_request(c, id, code::CANCELLED),
            }
            return;
        }
        if self.is_early(id) && self.requests.get(&id).is_some_and(|r| r.parked.is_none()) {
            self.on_head(c, id);
        }
    }

    /// The head has not come yet.
    fn is_early(&self, id: u64) -> bool {
        self.requests.get(&id).is_some_and(|r| matches!(r.phase, Phase::Head(_)))
    }

    /// The client breaks off a request that was not answered: that costs, once.
    fn give_up(&mut self, c: &mut Conn, id: u64) {
        if !self.client && self.requests.get_mut(&id).is_some_and(|r| !r.ends && !std::mem::replace(&mut r.lost, true)) {
            self.spend(c);
        }
    }

    fn drop_request(&mut self, c: &mut Conn, id: u64, code: u64) {
        self.requests.remove(&id);
        c.release(id, code);
        self.no_session(c, id);
    }

    /// What came early for a session that there will not be.
    fn no_session(&mut self, c: &mut Conn, id: u64) {
        self.sessions.early(id).into_iter().for_each(|s| c.release(s, code::BUFFERED_REJECTED));
    }

    /// Its request is still to come.
    pub(crate) fn may_come(&self, id: u64) -> bool {
        // (the client knows what it has asked for)
        !self.client && (id >= self.next || self.is_early(id) || self.requests.get(&id).is_some_and(|r| r.parked.is_some()))
    }

    // ---- requests

    /// A fault of one request: the connection lives on.
    fn flaw(&mut self, c: &mut Conn, id: u64, code: u64) {
        let Some(r) = self.requests.get_mut(&id) else { return };
        r.phase = Phase::Broken;
        self.wake.push(id);
        if r.held {
            r.ends = true;
            c.reset(id, code);
            c.stop(id, code);
        } else {
            self.drop_request(c, id, code);
        }
    }

    /// The next part of a request stream. Whole frames of fields, pieces of data; what means nothing is passed over.
    fn part(&mut self, c: &mut Conn, id: u64) -> Part {
        let theirs = (id & 1 == 0) != self.client;
        loop {
            let Some(r) = self.requests.get_mut(&id) else { return Part::Broken };
            let Ok((d, ends)) = c.peek(id) else { return Part::Broken };
            let (used, part) = match r.frame {
                None => match frame::next(d, ends) {
                    Next::Wait => return Part::Wait,
                    Next::End => return Part::End,
                    Next::Cut => {
                        self.fail(c, code::FRAME, "a stream ends within a frame");
                        return Part::Broken;
                    }
                    Next::Frame(SESSION_BIDI, session, n) if theirs && r.phase == Phase::Head(false) && self.lim.sessions > 0 => (n, Some(Part::Session(session))),
                    Next::Frame(..) if self.client && theirs => {
                        self.fail(c, code::STREAM_CREATION, "a request of a server");
                        return Part::Broken;
                    }
                    Next::Frame(PUSH_PROMISE, ..) if self.client => {
                        self.fail(c, code::ID, "a push that was not allowed");
                        return Part::Broken;
                    }
                    Next::Frame(kind, len, n) => {
                        let good = match kind {
                            DATA => r.phase == Phase::Body,
                            HEADERS => matches!(r.phase, Phase::Head(_)) || r.phase == Phase::Body && !r.tunnel,
                            _ => !is_known(kind),
                        };
                        if !good {
                            self.fail(c, code::FRAME_UNEXPECTED, "a frame out of place");
                            return Part::Broken;
                        }
                        if r.phase == Phase::Head(false) {
                            r.phase = Phase::Head(true);
                        }
                        r.frame = (len > 0 || kind == HEADERS).then_some((kind, len));
                        (n, (kind == HEADERS && len > self.lim.headers as u64).then_some(Part::Large))
                    }
                },
                Some((kind, left)) => {
                    let n = left.min(d.len() as u64) as usize;
                    if ends && (n as u64) < left {
                        self.fail(c, code::FRAME, "a stream ends within a frame");
                        return Part::Broken;
                    }
                    match kind {
                        HEADERS if (n as u64) < left => return Part::Wait,
                        HEADERS => {
                            r.frame = None;
                            (n, Some(Part::Fields(d[..n].to_vec())))
                        }
                        _ if n == 0 => return Part::Wait,
                        DATA => return Part::Data(n),
                        _ => {
                            r.frame = Some((kind, left - n as u64)).filter(|f| f.1 > 0);
                            (n, None)
                        }
                    }
                }
            };
            c.consume(id, used);
            if let Some(p) = part {
                return p;
            }
        }
    }

    fn on_head(&mut self, c: &mut Conn, id: u64) {
        match self.part(c, id) {
            Part::Session(session) => {
                self.requests.remove(&id);
                self.join(c, session, id);
            }
            Part::Large if self.client => self.flaw(c, id, code::EXCESSIVE_LOAD),
            Part::Large => self.refuse(c, id, 431),
            Part::Fields(b) if self.client => self.on_answer(c, id, &b),
            Part::Fields(b) => {
                if self.leaving.is_some_and(|l| id >= l) || self.requests.values().filter(|r| r.held).count() >= self.lim.streams as usize {
                    return self.flaw(c, id, code::REJECTED);
                }
                match qpack::decode(&b, self.lim.headers as usize) {
                    Err(_) => self.fail(c, code::DECOMPRESSION, "fields that can not be read"),
                    Ok(None) => self.refuse(c, id, 431),
                    Ok(Some(f)) => match ask(&f, self.lim.websocket || self.lim.sessions > 0) {
                        None => self.flaw(c, id, code::MESSAGE),
                        // (a proxy this is not)
                        Some((a, _)) if a.head.method == "CONNECT" && !a.tunnel => self.refuse(c, id, 501),
                        Some((a, expects)) => self.on_ask(c, id, a, expects),
                    },
                }
            }
            Part::End => self.flaw(c, id, code::INCOMPLETE),
            Part::Data(_) | Part::Wait | Part::Broken => {}
        }
    }

    fn on_answer(&mut self, c: &mut Conn, id: u64, b: &[u8]) {
        let Some(r) = self.requests.get_mut(&id) else { return };
        match qpack::decode(b, self.lim.headers as usize).map(|f| f.map(|f| answer(&f, r.bare))) {
            Err(_) => self.fail(c, code::DECOMPRESSION, "fields that can not be read"),
            Ok(None) => self.flaw(c, id, code::EXCESSIVE_LOAD),
            Ok(Some(None | Some((101, ..)))) => self.flaw(c, id, code::MESSAGE),
            // others may come before the one that counts
            Ok(Some(Some((100..200, ..)))) => self.on_head(c, id),
            Ok(Some(Some((status, fields, expects)))) => {
                (r.phase, r.reply) = (Phase::Body, Some((status, fields)));
                r.tunnel &= (200..300).contains(&status);
                r.expects = expects.filter(|_| !r.tunnel);
                if r.tunnel {
                    self.sessions.confirm(id);
                    self.on_session(c, id);
                }
            }
        }
    }

    // ---- requests of this side

    /// Whether a new request may be made; Some(false): not now.
    pub fn may_ask(&self) -> Option<bool> {
        (!self.over && self.leaving.is_none()).then_some(self.control.is_some())
    }

    /// The server's settings, once they are there: whether it can have sessions.
    pub fn has_sessions(&self, c: &Conn) -> Option<bool> {
        self.settings.map(|(datagrams, sessions)| datagrams && sessions && c.datagram_max().is_some())
    }

    /// Sends the head of a request; None: the server allows no more streams for now.
    pub fn request(&mut self, c: &mut Conn, fields: &[(&str, &str)], ends: bool) -> Option<u64> {
        let id = c.open(true)?;
        let tunnel = fields.iter().any(|f| f.0 == ":protocol");
        let r = Request { answered: true, ends, held: true, tunnel, bare: fields.contains(&(":method", "HEAD")), ..Request::new() };
        self.requests.insert(id, r);
        if tunnel {
            self.sessions.add(id);
        }
        let p = fields.iter().find(|f| f.0 == "priority").map_or(SILENT, |f| priority(f.1, NAMED));
        c.prioritize(id, p.urgency, p.incremental);
        put_fields(c, id, fields.iter().copied());
        if ends {
            let _ = c.finish(id);
        }
        c.keep_alive(true);
        Some(id)
    }

    pub fn reply(&mut self, id: u64) -> Reply {
        let Some(r) = self.requests.get_mut(&id) else { return Reply::Broken };
        match r.reply.take() {
            Some((status, fields)) => Reply::Head(status, fields),
            None if r.refused => Reply::Refused,
            None if matches!(r.phase, Phase::Head(_)) && !self.over => Reply::Wait,
            None => Reply::Broken,
        }
    }

    // ---- requests of the client

    fn on_ask(&mut self, c: &mut Conn, id: u64, a: Ask, expects: Option<u64>) {
        let Some(r) = self.requests.get_mut(&id) else { return };
        let session = a.tunnel && a.head.header("upgrade") == "webtransport";
        if a.tunnel && !session && !self.lim.websocket || session && self.lim.sessions == 0 {
            return self.refuse(c, id, 501);
        }
        r.phase = Phase::Body;
        (r.expects, r.tunnel, r.bare) = (expects, a.tunnel, a.head.method == "HEAD");
        r.go_on = a.head.header("expect").eq_ignore_ascii_case("100-continue");
        let said = a.head.header("priority");
        let p = self.early.remove(&id).unwrap_or(if said.is_empty() { SILENT } else { priority(said, NAMED) });
        c.prioritize(id, p.urgency, p.incremental);
        if session {
            r.parked = Some(a);
            return self.unpark(c, id);
        }
        r.held = true;
        self.ready.push((id, a));
        c.keep_alive(true);
        self.no_session(c, id);
    }

    /// A WebTransport request goes on when the client has said what it can.
    fn unpark(&mut self, c: &mut Conn, id: u64) {
        let Some((datagrams, sessions)) = self.settings else { return };
        let Some(r) = self.requests.get_mut(&id) else { return };
        let Some(a) = r.parked.take() else { return };
        if !datagrams || !sessions || c.datagram_max().is_none() {
            return self.flaw(c, id, code::MESSAGE);
        }
        if self.sessions.len() >= self.lim.sessions as usize {
            return self.refuse(c, id, 429);
        }
        r.held = true;
        self.sessions.add(id);
        self.ready.push((id, a));
        c.keep_alive(true);
    }

    /// An answer without a handler.
    fn refuse(&mut self, c: &mut Conn, id: u64, status: u16) {
        let Some(r) = self.requests.get_mut(&id) else { return };
        (r.phase, r.answered, r.ends) = (Phase::Over, true, true);
        put_status(c, id, status, &[]);
        let _ = c.finish(id);
        c.stop(id, code::NO_ERROR);
        self.drop_request(c, id, code::NO_ERROR);
    }

    /// More of the body of a request, appended to `to`.
    pub fn pull(&mut self, c: &mut Conn, id: u64, to: &mut Vec<u8>) -> Pull {
        loop {
            match self.requests.get(&id).map_or(Phase::Broken, |r| r.phase) {
                Phase::Over => return Pull::End,
                Phase::Broken => return Pull::Broken,
                _ => {}
            }
            let part = self.part(c, id);
            let Some(r) = self.requests.get_mut(&id) else { return Pull::Broken };
            match part {
                Part::Data(n) => {
                    let Ok((d, _)) = c.peek(id) else { return Pull::Broken };
                    to.extend_from_slice(&d[..n]);
                    c.consume(id, n);
                    r.frame = r.frame.map(|(k, left)| (k, left - n as u64)).filter(|f| f.1 > 0);
                    r.got += n as u64;
                    if r.expects.is_some_and(|e| r.got > e) {
                        self.flaw(c, id, code::MESSAGE);
                        return Pull::Broken;
                    }
                    return Pull::Some;
                }
                Part::Fields(b) => match qpack::decode(&b, self.lim.headers as usize) {
                    Err(_) => {
                        self.fail(c, code::DECOMPRESSION, "fields that can not be read");
                        return Pull::Broken;
                    }
                    Ok(Some(f)) if is_trailer(&f) => r.phase = Phase::Trailers,
                    Ok(_) => {
                        self.flaw(c, id, code::MESSAGE);
                        return Pull::Broken;
                    }
                },
                Part::End if r.expects.is_some_and(|e| r.got != e) => {
                    self.flaw(c, id, code::MESSAGE);
                    return Pull::Broken;
                }
                Part::End => {
                    r.phase = Phase::Over;
                    return Pull::End;
                }
                Part::Wait => return Pull::Wait,
                Part::Large | Part::Session(_) => {
                    self.flaw(c, id, code::MESSAGE);
                    return Pull::Broken;
                }
                Part::Broken => return Pull::Broken,
            }
        }
    }

    /// Tells a client that waits for it to send the body.
    pub fn go_on(&mut self, c: &mut Conn, id: u64) {
        if let Some(r) = self.requests.get_mut(&id).filter(|r| !r.answered && !r.ends) {
            if std::mem::take(&mut r.go_on) {
                put_status(c, id, 100, &[]);
            }
        }
    }

    /// The head of the answer. true: a body follows; `ends`: there is none.
    pub fn respond(&mut self, c: &mut Conn, id: u64, status: u16, fields: &Fields, ends: bool) -> Result<bool, Denied> {
        let r = self.requests.get_mut(&id).filter(|_| !self.over).ok_or(Denied::Gone)?;
        if r.answered || !(200..1000).contains(&status) || !fields.iter().all(|(n, v)| is_field(n.as_bytes(), v.as_bytes())) {
            return Err(Denied::Misuse);
        }
        c.room(id).map_err(|_| Denied::Gone)?;
        if let Some((_, p)) = fields.iter().find(|f| f.0 == "priority") {
            let p = priority(p, NAMED);
            c.prioritize(id, p.urgency, p.incremental);
        }
        r.answered = true;
        r.ends = ends || r.bare || matches!(status, 204 | 304);
        put_status(c, id, status, fields);
        if r.ends {
            let _ = c.finish(id);
        }
        Ok(!r.ends)
    }

    /// Takes the next piece of a body, as much as there is room for. 0: none now, the stream will be woken.
    pub fn write(&mut self, c: &mut Conn, id: u64, d: &[u8]) -> Result<usize, Denied> {
        // with less room it is better to wait than to cut the body into crumbs
        const LEAST: usize = 1200;
        let r = self.requests.get(&id).filter(|_| !self.over).ok_or(Denied::Gone)?;
        if !r.answered || r.ends && c.room(id).is_ok() {
            return Err(Denied::Misuse);
        }
        let room = c.room(id).map_err(|_| Denied::Gone)?;
        if room < d.len().min(LEAST) + 9 {
            c.await_room(id);
            return Ok(0);
        }
        let n = d.len().min(room - 9);
        put_data(c, id, &d[..n]);
        Ok(n)
    }

    pub fn finish(&mut self, c: &mut Conn, id: u64) -> Result<(), Denied> {
        let r = self.requests.get_mut(&id).filter(|_| !self.over).ok_or(Denied::Gone)?;
        r.ends = true;
        c.finish(id).map_err(|_| Denied::Gone)
    }

    /// What this side sends breaks off.
    pub fn reset(&mut self, c: &mut Conn, id: u64, code: u64) {
        if let Some(r) = self.requests.get_mut(&id) {
            r.ends = true;
            c.reset(id, code);
        }
    }

    /// Nobody will read any more: a client says so at once, and before the answer has begun gives up all of it.
    pub fn unread(&mut self, c: &mut Conn, id: u64) {
        if self.client {
            c.stop(id, code::CANCELLED);
            if self.is_early(id) {
                self.reset(c, id, code::CANCELLED);
            }
        }
    }

    /// Whoever had the request is done with it.
    pub fn release(&mut self, c: &mut Conn, id: u64) {
        self.end_session(c, id, 0, String::new());
        // (a body that nobody wants is no fault of the client)
        let codes = if self.client { [code::CANCELLED; 2] } else { [code::NO_ERROR, code::INTERNAL] };
        if self.sessions.remove(id) {
            // (a browser that is asked to stop here takes that for an error)
            self.requests.remove(&id);
            self.linger.insert(id);
            self.on_linger(c, id);
        } else {
            c.stop(id, codes[0]);
            self.drop_request(c, id, codes[1]);
        }
        c.keep_alive(self.requests.values().any(|r| r.held));
        self.leave_if_idle(c);
    }

    fn on_linger(&mut self, c: &mut Conn, id: u64) {
        if let Ok((d, false)) = c.peek(id) {
            let n = d.len();
            return c.consume(id, n);
        }
        self.linger.remove(&id);
        c.release(id, code::NO_ERROR);
    }

    // ---- the end

    /// Tells the other side that there will be no more requests; the connection ends after the last one that is there.
    pub fn leave(&mut self, c: &mut Conn) {
        if self.leaving.is_some() || self.over {
            return;
        }
        // (of a client it names a push, and there is none)
        self.leaving = Some(self.next);
        if let Some(id) = self.control {
            let mut o = Vec::new();
            put_ints(&mut o, GOAWAY, &[self.next]);
            let _ = c.push(id, &o);
        }
        self.leave_if_idle(c);
    }

    fn leave_if_idle(&mut self, c: &mut Conn) {
        if self.leaving.is_some() && !self.requests.values().any(|r| r.held) && c.are_through() {
            self.fail(c, code::NO_ERROR, "");
        }
    }

    // ---- streams one way

    fn on_uni(&mut self, c: &mut Conn, id: u64) {
        while !self.over {
            let Some(u) = self.uni.get_mut(&id) else { return };
            let Ok((d, ends)) = c.peek(id) else {
                if !matches!(u, Uni::New) {
                    return self.fail(c, code::CLOSED_CRITICAL, "a stream that has to stay was broken off");
                }
                self.uni.remove(&id);
                return c.release(id, 0);
            };
            let mut b = d;
            let used = match u {
                Uni::New => {
                    let Some(kind) = take(&mut b) else {
                        if ends {
                            self.uni.remove(&id);
                            c.release(id, 0);
                        }
                        return;
                    };
                    if kind == stream::SESSION && self.lim.sessions > 0 {
                        let Some(session) = take(&mut b) else {
                            if ends {
                                self.fail(c, code::FRAME, "a stream ends within its head");
                            }
                            return;
                        };
                        let n = d.len() - b.len();
                        self.uni.remove(&id);
                        c.consume(id, n);
                        return self.join(c, session, id);
                    }
                    let place = match kind {
                        stream::CONTROL => 0,
                        stream::ENCODER => 1,
                        stream::DECODER => 2,
                        stream::PUSH if self.client => return self.fail(c, code::ID, "a push that was not allowed"),
                        stream::PUSH => return self.fail(c, code::STREAM_CREATION, "a client that pushes"),
                        _ => {
                            self.uni.remove(&id);
                            return c.release(id, code::STREAM_CREATION);
                        }
                    };
                    if std::mem::replace(&mut self.have[place], true) {
                        return self.fail(c, code::STREAM_CREATION, "a stream that is there already");
                    }
                    *u = [Uni::Control(false, 0), Uni::Encoder, Uni::Decoder].into_iter().nth(place).unwrap_or(Uni::New);
                    d.len() - b.len()
                }
                _ if ends => return self.fail(c, code::CLOSED_CRITICAL, "a stream that has to stay has ended"),
                Uni::Encoder => match qpack::encoder(d) {
                    Some(n) => n,
                    None => return self.fail(c, code::ENCODER_STREAM, "entries for a table that there is not"),
                },
                Uni::Decoder => match qpack::decoder(d) {
                    Some(n) => n,
                    None => return self.fail(c, code::DECODER_STREAM, "about a table that there is not"),
                },
                Uni::Control(_, skip) if *skip > 0 => {
                    let n = (*skip).min(d.len() as u64);
                    *skip -= n;
                    n as usize
                }
                Uni::Control(settled, skip) => {
                    let Next::Frame(kind, len, n) = frame::next(d, false) else { return };
                    if !*settled && kind != SETTINGS {
                        return self.fail(c, code::MISSING_SETTINGS, "no settings");
                    }
                    if !is_known(kind) {
                        *skip = len;
                        n
                    } else if len > CONTROL_MAX {
                        return self.fail(c, code::EXCESSIVE_LOAD, "a long control frame");
                    } else {
                        let Some(p) = d.get(n..n + len as usize) else { return };
                        let p = p.to_vec();
                        c.consume(id, n + p.len());
                        if let Err((code, why)) = self.on_control(c, kind, &p) {
                            return self.fail(c, code, why);
                        }
                        continue;
                    }
                }
            };
            if used == 0 {
                return;
            }
            c.consume(id, used);
        }
    }

    fn on_control(&mut self, c: &mut Conn, kind: u64, p: &[u8]) -> Result<(), (u64, &'static str)> {
        let mut b = p;
        let mut one = || take(&mut b).filter(|_| b.is_empty()).ok_or((code::FRAME, "a frame of a wrong length"));
        match kind {
            SETTINGS => {
                if self.settings.is_some() {
                    return Err((code::FRAME_UNEXPECTED, "settings again"));
                }
                self.settings = Some(settings(p)?);
                if let Some(u) = self.uni.values_mut().find(|u| matches!(u, Uni::Control(..))) {
                    *u = Uni::Control(true, 0);
                }
                let parked: Vec<u64> = self.requests.iter().filter(|r| r.1.parked.is_some()).map(|r| *r.0).collect();
                parked.into_iter().for_each(|id| self.unpark(c, id));
                self.wake.push(CREDIT);
                return Ok(());
            }
            GOAWAY if self.client => {
                let id = one()?;
                if id & 3 != 0 || self.leaving.is_some_and(|l| id > l) {
                    return Err((code::ID, "no request, or a later one than before"));
                }
                self.leaving = Some(id);
                let late: Vec<u64> = self.requests.range(id..).filter(|r| r.0 & 1 == 0).map(|r| *r.0).collect();
                for id in late {
                    self.end_session(c, id, 0, String::new());
                    if let Some(r) = self.requests.get_mut(&id) {
                        r.refused = matches!(r.phase, Phase::Head(_));
                        self.flaw(c, id, code::CANCELLED);
                    }
                }
                self.wake.push(CREDIT);
            }
            GOAWAY => {
                one()?;
            }
            MAX_PUSH if !self.client => {
                let n = one()?;
                if n < self.max_push {
                    return Err((code::ID, "fewer pushes than before"));
                }
                self.max_push = n;
            }
            CANCEL_PUSH | PRIORITY_PUSH => return Err((code::ID, "a push that never was")),
            PRIORITY if !self.client => {
                let id = take(&mut b).ok_or((code::FRAME, "a frame of a wrong length"))?;
                if id & 3 != 0 {
                    return Err((code::ID, "a priority for what is no request"));
                }
                let p = std::str::from_utf8(b).map_or(NAMED, |f| priority(f, NAMED));
                if id >= self.next {
                    if self.early.len() < EARLY || self.early.contains_key(&id) {
                        self.early.insert(id, p);
                    }
                } else if self.requests.get(&id).is_some_and(|r| matches!(r.phase, Phase::Head(_))) {
                    self.early.insert(id, p);
                } else if self.requests.contains_key(&id) {
                    c.prioritize(id, p.urgency, p.incremental);
                }
            }
            _ => return Err((code::FRAME_UNEXPECTED, "a frame out of place")),
        }
        self.spend(c);
        Ok(())
    }
}

/// Settings, as far as they matter: whether datagrams are taken, whether the other side knows WebTransport.
fn settings(mut b: &[u8]) -> Result<(bool, bool), (u64, &'static str)> {
    let mut all = BTreeMap::new();
    while !b.is_empty() {
        let (Some(id), Some(v)) = (take(&mut b), take(&mut b)) else { return Err((code::FRAME, "settings that are cut off")) };
        let binary = matches!(id, setting::CONNECT | setting::DATAGRAM | setting::DATAGRAM_04 | setting::WEBTRANSPORT);
        if matches!(id, 2..=5) || binary && v > 1 || all.insert(id, v).is_some() {
            return Err((code::SETTINGS, "a setting that may not be"));
        }
    }
    let on = |id| all.get(&id) == Some(&1);
    Ok((on(setting::DATAGRAM) || on(setting::DATAGRAM_04), on(setting::WEBTRANSPORT)))
}

fn put_status(c: &mut Conn, id: u64, status: u16, fields: &[(String, String)]) {
    put_fields(c, id, [(":status", &*status.to_string())].into_iter().chain(fields.iter().map(|f| (&*f.0, &*f.1))));
}

fn put_fields<'a>(c: &mut Conn, id: u64, fields: impl Iterator<Item = (&'a str, &'a str)>) {
    let (mut block, mut o) = (Vec::new(), Vec::new());
    qpack::encode(fields, &mut block);
    put_frame(&mut o, HEADERS, &block);
    // (if the stream is dead the next step will tell)
    let _ = c.push(id, &o);
}

pub fn put_data(c: &mut Conn, id: u64, d: &[u8]) {
    let mut o = Vec::with_capacity(9);
    put(&mut o, DATA);
    put(&mut o, d.len() as u64);
    let _ = c.push(id, &o);
    let _ = c.push(id, d);
}
