//! The state of a connection: bytes in, events and bytes out (RFC 9113, 5 and 6).
use crate::frame::*;
use crate::hpack::{keep, Decoder, Encoder, Keep};
use crate::message::{answer, ask, call, is_field, is_trailer, priority, NAMED, SILENT};
use crate::types::{Call, Code, Denied, Event, Fields, Limits, Priority, Turn};
use std::collections::VecDeque;
use std::time::Instant;

const TABLE: usize = 4096;
const WINDOW: i64 = 65535;
/// frames that one field block may take: far more than the largest one needs
const PARTS: u32 = 64;
/// control bytes that may wait for someone who does not read
const OUT_MAX: usize = 1 << 16;
/// of so many turns one goes to the stream that has waited longest, whatever its urgency
const ALMS: u64 = 16;
/// the ping whose echo tells that the client knows of our going away
const LEAVING: [u8; 8] = *b"leaving\0";

struct Stream {
    id: u32,
    /// not closed
    open: bool,
    /// whoever answers it, or has asked, has not let go of it
    held: bool,
    /// the other side may still send
    receiving: bool,
    /// its request or answer is there: what follows is the body
    heard: bool,
    /// bytes its content-length still promises
    left: Option<u64>,
    recv: i64,
    owed: i64,
    send: i64,
    /// for a HEAD: the answer has no body
    bare: bool,
    tunnel: bool,
    go_on: bool,
    /// an answer or a request that waits for its turn
    head: Option<Fields>,
    answered: bool,
    offered: usize,
    ends: bool,
    /// everything is sent
    done: bool,
    priority: Priority,
    /// when it had its last turn, or came; those that go one after the other have it together
    served: u64,
}

impl Stream {
    fn new(id: u32, recv: u32, send: i64, clock: u64) -> Stream {
        Stream {
            id,
            open: true,
            held: false,
            receiving: true,
            heard: true,
            left: None,
            recv: recv as i64,
            owed: 0,
            send,
            bare: false,
            tunnel: false,
            go_on: false,
            head: None,
            answered: false,
            offered: 0,
            ends: false,
            done: false,
            priority: SILENT,
            served: clock,
        }
    }

    fn ready(&self, window: i64) -> bool {
        self.open && self.answered && self.head.is_none() && !self.done && if self.offered > 0 { self.send > 0 && window > 0 } else { self.ends }
    }
}

struct Block {
    id: u32,
    ends: bool,
    parts: u32,
    bytes: Vec<u8>,
}

/// What a stream is to the frames that come in for it.
enum Standing {
    Idle,
    Open(usize),
    /// closed by us, perhaps unknown to the client yet
    Ours,
    Closed {
        known: bool,
    },
}

pub struct Conn {
    lim: Limits,
    client: bool,
    prefaced: bool,
    settled: bool,
    /// streams that the server allows its client
    most: usize,
    dec: Decoder,
    enc: Encoder,
    block: Option<Block>,
    /// in the order of their ids
    streams: Vec<Stream>,
    /// the last closed ones; true: by us
    closed: VecDeque<(u32, bool)>,
    last: u32,
    /// streams beyond are not answered any more
    accept: u32,
    /// priorities of streams that are still to come
    early: Vec<(u32, Priority)>,
    /// the first window of a stream towards the other side
    window: i64,
    send: i64,
    recv: i64,
    owed: i64,
    out: Vec<u8>,
    calm: f64,
    at: Option<Instant>,
    clock: u64,
    failed: Option<Code>,
    leaving: bool,
    parted: Option<Code>,
    /// streams whose end went out with their head
    whole: Vec<u32>,
}

impl Conn {
    /// The server's side.
    pub fn new(lim: Limits) -> Conn {
        Conn::start(lim, false)
    }

    /// The client's side.
    pub fn client(lim: Limits) -> Conn {
        Conn::start(lim, true)
    }

    fn start(mut lim: Limits, client: bool) -> Conn {
        let window = |n: u32| n.clamp(WINDOW as u32, WINDOW_MAX as u32);
        (lim.stream_window, lim.conn_window) = (window(lim.stream_window), window(lim.conn_window));
        let mut out = Vec::new();
        let both = [(INITIAL_WINDOW_SIZE, lim.stream_window), (MAX_HEADER_LIST_SIZE, lim.headers), (NO_RFC7540_PRIORITIES, 1)];
        if client {
            out.extend_from_slice(PREFACE);
            put_settings(&mut out, &[&[(ENABLE_PUSH, 0)][..], &both].concat());
        } else {
            let tunnels = [(ENABLE_CONNECT_PROTOCOL, 1)];
            put_settings(&mut out, &[&[(MAX_CONCURRENT_STREAMS, lim.streams)][..], &both, &tunnels[..lim.websocket as usize]].concat());
        }
        let recv = lim.conn_window as i64;
        if recv > WINDOW {
            put_window(&mut out, 0, recv - WINDOW);
        }
        Conn {
            lim,
            client,
            prefaced: client,
            settled: false,
            // until the server has said how many
            most: 1,
            dec: Decoder::new(TABLE),
            enc: Encoder::new(TABLE),
            block: None,
            streams: Vec::new(),
            closed: VecDeque::new(),
            last: 0,
            accept: ID_MAX,
            early: Vec::new(),
            window: WINDOW,
            send: WINDOW,
            recv,
            owed: 0,
            out,
            calm: lim.burst as f64,
            at: None,
            clock: 0,
            failed: None,
            leaving: false,
            parted: None,
            whole: Vec::new(),
        }
    }

    /// Reads the whole frames at the start of `b`, which are the connection's next bytes; how many they are (the caller keeps
    /// the rest, less than a frame of 16393 bytes) and what they mean. `now` only measures how much the other side demands.
    pub fn receive<'a>(&mut self, b: &'a [u8], now: Instant) -> (usize, Vec<Event<'a>>) {
        let (mut at, mut ev) = (0, Vec::new());
        let since = self.at.replace(now).map_or(0.0, |t| now.saturating_duration_since(t).as_secs_f64());
        self.calm = (self.calm + since * self.lim.per_second as f64).min(self.lim.burst as f64);
        if !self.prefaced && self.failed.is_none() {
            let n = b.len().min(PREFACE.len());
            if b[..n] != PREFACE[..n] {
                self.fail(Code::Protocol);
            } else if n < PREFACE.len() {
                return (0, ev);
            }
            (self.prefaced, at) = (true, n);
        }
        while self.failed.is_none() {
            match Frame::read(&b[at..]) {
                Ok(None) => return (at, ev),
                Ok(Some(f)) => {
                    at += 9 + f.payload.len();
                    if let Err(code) = self.frame(f, &mut ev) {
                        self.fail(code);
                    } else if self.out.len() > OUT_MAX {
                        self.fail(Code::Calm);
                    }
                }
                Err(code) => self.fail(code),
            }
        }
        (b.len(), ev)
    }

    fn frame<'a>(&mut self, f: Frame<'a>, ev: &mut Vec<Event<'a>>) -> Result<(), Code> {
        let whole = f.id == 0;
        if self.block.as_ref().is_some_and(|b| f.kind != CONTINUATION || f.id != b.id) || !self.settled && (f.kind != SETTINGS || f.has(ACK)) {
            return Err(Code::Protocol);
        }
        match f.kind {
            DATA | HEADERS | PRIORITY | RST_STREAM | CONTINUATION if whole => Err(Code::Protocol),
            SETTINGS | PING | GOAWAY | PRIORITY_UPDATE if !whole => Err(Code::Protocol),
            PRIORITY_UPDATE if self.client => Err(Code::Protocol),
            DATA => self.data(f, ev),
            HEADERS => {
                if f.id % 2 == 0 {
                    return Err(Code::Protocol);
                }
                let b = f.unpadded()?;
                // (the priorities of RFC 7540 are not used)
                let b = if f.has(WITH_PRIORITY) { b.get(5..).ok_or(Code::FrameSize)? } else { b };
                if f.has(END_HEADERS) {
                    return self.fields(f.id, f.has(END_STREAM), b, ev);
                }
                self.block = Some(Block { id: f.id, ends: f.has(END_STREAM), parts: 1, bytes: b.to_vec() });
                self.fits()
            }
            CONTINUATION => {
                let b = self.block.as_mut().ok_or(Code::Protocol)?;
                b.parts += 1;
                b.bytes.extend_from_slice(f.payload);
                self.fits()?;
                match self.block.take_if(|_| f.has(END_HEADERS)) {
                    Some(b) => self.fields(b.id, b.ends, &b.bytes, ev),
                    None => Ok(()),
                }
            }
            PRIORITY => {
                self.spend(1)?;
                match (f.exactly(5), self.standing(f.id)) {
                    (Err(code), Standing::Open(_)) => self.reset_stream(f.id, code, ev),
                    (Err(code), _) => Err(code),
                    _ => Ok(()),
                }
            }
            RST_STREAM => {
                let code = Code::from(be32(f.exactly(4)?));
                match self.standing(f.id) {
                    Standing::Idle => return Err(Code::Protocol),
                    Standing::Open(i) => {
                        ev.push(Event::Reset { id: f.id, code });
                        self.close(i, false);
                    }
                    _ => {}
                }
                self.spend(1)
            }
            SETTINGS => self.settings(f),
            PUSH_PROMISE => Err(Code::Protocol),
            PING => {
                let p = f.exactly(8)?;
                if !f.has(ACK) {
                    put_frame(&mut self.out, PING, ACK, 0, p);
                } else if p == LEAVING && self.leaving && !self.client && self.accept == ID_MAX {
                    self.accept = self.last;
                    self.go_away(Code::None);
                }
                self.spend(1)
            }
            GOAWAY => {
                if f.payload.len() < 8 {
                    return Err(Code::FrameSize);
                }
                self.parted = Some(Code::from(be32(&f.payload[4..])));
                if self.client {
                    // what the server has not looked at may be asked again elsewhere
                    let last = be32(f.payload) & ID_MAX;
                    let lost: Vec<u32> = self.streams.iter().filter(|s| s.open && s.id > last).map(|s| s.id).collect();
                    for id in lost {
                        if let Standing::Open(i) = self.standing(id) {
                            ev.push(Event::Reset { id, code: Code::Refused });
                            self.close(i, false);
                        }
                    }
                }
                self.spend(1)
            }
            WINDOW_UPDATE => self.window(f, ev),
            PRIORITY_UPDATE => self.update(f),
            _ => self.spend(1),
        }
    }

    fn fits(&self) -> Result<(), Code> {
        let fits = |b: &Block| b.parts <= PARTS && b.bytes.len() <= self.lim.headers as usize;
        if self.block.as_ref().is_none_or(fits) { Ok(()) } else { Err(Code::Calm) }
    }

    fn data<'a>(&mut self, f: Frame<'a>, ev: &mut Vec<Event<'a>>) -> Result<(), Code> {
        let (n, data, ends) = (f.payload.len() as i64, f.unpadded()?, f.has(END_STREAM));
        let standing = self.standing(f.id);
        if matches!(standing, Standing::Idle) {
            return Err(Code::Protocol);
        }
        if n > self.recv {
            return Err(Code::FlowControl);
        }
        self.recv -= n;
        if data.is_empty() && !ends {
            self.spend(1)?;
        }
        let i = match standing {
            Standing::Open(i) => i,
            s => {
                self.credit(n);
                if let Standing::Closed { .. } = s {
                    self.refuse(f.id, Code::StreamClosed);
                }
                // (the rest of an upload that was not wanted is no offence)
                return self.spend((n < 1024) as u32);
            }
        };
        let s = &mut self.streams[i];
        let len = data.len() as u64;
        let bad = if !s.receiving {
            Some(Code::StreamClosed)
        } else if n > s.recv {
            Some(Code::FlowControl)
        } else if !s.heard || s.left.is_some_and(|l| len > l || ends && len < l) {
            Some(Code::Protocol)
        } else {
            None
        };
        if let Some(code) = bad {
            self.credit(n);
            return self.reset_stream(f.id, code, ev);
        }
        s.recv -= n;
        s.left = s.left.map(|l| l - len);
        s.receiving = !ends;
        if n > len as i64 {
            self.consumed(f.id, n as usize - data.len());
        }
        if ends || !data.is_empty() {
            ev.push(Event::Data { id: f.id, data, ends });
        }
        self.settle(f.id);
        Ok(())
    }

    fn fields(&mut self, id: u32, ends: bool, block: &[u8], ev: &mut Vec<Event>) -> Result<(), Code> {
        let (mut all, mut size, max) = (Vec::new(), 0, self.lim.headers as usize);
        let each = |n: &[u8], v: &[u8]| {
            size += n.len() + v.len() + 32;
            if size <= max {
                all.push((n.to_vec(), v.to_vec()));
            }
        };
        // also when nobody wants them: the table must stay that of the other side
        self.dec.decode(block, each).map_err(|_| Code::Compression)?;
        match self.standing(id) {
            Standing::Ours => self.spend(1),
            Standing::Closed { known } => Err(if known { Code::StreamClosed } else { Code::Protocol }),
            Standing::Open(i) => {
                let s = &mut self.streams[i];
                if !s.receiving {
                    return self.reset_stream(id, Code::StreamClosed, ev);
                }
                if !s.heard {
                    return self.heard(i, ends, (size <= max).then_some(&all[..]), ev);
                }
                if !ends || s.tunnel || s.left.is_some_and(|l| l > 0) || !is_trailer(&all) {
                    return self.reset_stream(id, Code::Protocol, ev);
                }
                s.receiving = false;
                ev.push(Event::Data { id, data: &[], ends });
                self.settle(id);
                Ok(())
            }
            Standing::Idle if self.client => Err(Code::Protocol),
            Standing::Idle => {
                self.last = id;
                let early = self.early.iter().find(|e| e.0 == id).map(|e| e.1);
                self.early.retain(|e| e.0 > id);
                if self.streams.len() >= self.lim.streams as usize {
                    self.refuse(id, Code::Refused);
                    return self.spend(1);
                }
                let mut s = Stream { receiving: !ends, ..Stream::new(id, self.lim.stream_window, self.window, self.clock) };
                let refuse = |status| (true, Some(vec![(":status".to_string(), String::from(status))]));
                if size > max {
                    (s.answered, s.head) = refuse("431");
                } else {
                    let Some((ask, left)) = ask(&all, self.lim.websocket).filter(|(_, l)| !ends || l.unwrap_or(0) == 0) else {
                        self.refuse(id, Code::Protocol);
                        return self.spend(1);
                    };
                    let sent = ask.head.headers.get("priority").map(|p| priority(p, NAMED));
                    (s.left, s.bare, s.tunnel) = (left, ask.head.method == "HEAD", ask.tunnel);
                    s.priority = early.or(sent).unwrap_or(SILENT);
                    s.priority.incremental |= ask.tunnel;
                    if ask.head.method == "CONNECT" && !ask.tunnel {
                        // no proxy
                        (s.answered, s.head) = refuse("501");
                    } else {
                        s.held = true;
                        ev.push(Event::Request { id, ask, ends });
                    }
                }
                s.ends = s.head.is_some();
                self.streams.push(s);
                Ok(())
            }
        }
    }

    /// The head of an answer; `all` None: too long.
    fn heard(&mut self, i: usize, ends: bool, all: Option<&[(Vec<u8>, Vec<u8>)]>, ev: &mut Vec<Event>) -> Result<(), Code> {
        let s = &mut self.streams[i];
        let id = s.id;
        let Some(all) = all else { return self.reset_stream(id, Code::Calm, ev) };
        match answer(all, s.bare) {
            Some((status, ..)) if status < 200 && status != 101 && !ends => self.spend(1),
            Some((status, headers, left)) if status >= 200 && (!ends || left.unwrap_or(0) == 0 || s.bare) => {
                (s.heard, s.left, s.receiving) = (true, left, !ends);
                ev.push(Event::Answer { id, status, headers, ends });
                self.settle(id);
                Ok(())
            }
            _ => self.reset_stream(id, Code::Protocol, ev),
        }
    }

    fn settings(&mut self, f: Frame) -> Result<(), Code> {
        if f.has(ACK) {
            f.exactly(0)?;
            return self.spend(1);
        }
        if f.payload.len() % 6 != 0 {
            return Err(Code::FrameSize);
        }
        if !std::mem::replace(&mut self.settled, true) {
            self.most = usize::MAX;
        }
        for s in f.payload.chunks_exact(6) {
            let v = be32(&s[2..]);
            match u16::from_be_bytes([s[0], s[1]]) {
                HEADER_TABLE_SIZE => self.enc.resize(TABLE.min(v as usize)),
                ENABLE_PUSH if self.client && v > 0 => return Err(Code::Protocol),
                ENABLE_PUSH | NO_RFC7540_PRIORITIES if v > 1 => return Err(Code::Protocol),
                MAX_CONCURRENT_STREAMS => self.most = v as usize,
                INITIAL_WINDOW_SIZE => {
                    let more = v as i64 - self.window;
                    self.window += more;
                    self.streams.iter_mut().for_each(|s| s.send += more);
                    if v as i64 > WINDOW_MAX || self.streams.iter().any(|s| s.open && s.send > WINDOW_MAX) {
                        return Err(Code::FlowControl);
                    }
                }
                MAX_FRAME_SIZE if !(1 << 14..1 << 24).contains(&v) => return Err(Code::Protocol),
                _ => {}
            }
        }
        put_frame(&mut self.out, SETTINGS, ACK, 0, &[]);
        self.spend(1 + f.payload.len() as u32 / 64)
    }

    fn window(&mut self, f: Frame, ev: &mut Vec<Event>) -> Result<(), Code> {
        let more = (be32(f.exactly(4)?) & ID_MAX) as i64;
        if more < 1024 {
            self.spend(1)?;
        }
        if f.id == 0 {
            self.send += more;
            return match more {
                0 => Err(Code::Protocol),
                _ if self.send > WINDOW_MAX => Err(Code::FlowControl),
                _ => Ok(()),
            };
        }
        match self.standing(f.id) {
            Standing::Idle => Err(Code::Protocol),
            Standing::Open(i) => {
                let s = &mut self.streams[i];
                s.send += more;
                match more {
                    0 => self.reset_stream(f.id, Code::Protocol, ev),
                    _ if s.send > WINDOW_MAX => self.reset_stream(f.id, Code::FlowControl, ev),
                    _ => Ok(()),
                }
            }
            _ => Ok(()),
        }
    }

    /// PRIORITY_UPDATE (RFC 9218, 7.1)
    fn update(&mut self, f: Frame) -> Result<(), Code> {
        let (id, field) = f.payload.split_at_checked(4).ok_or(Code::FrameSize)?;
        let id = be32(id) & ID_MAX;
        if id % 2 == 0 {
            return Err(Code::Protocol);
        }
        let p = priority(&String::from_utf8_lossy(field), NAMED);
        match self.standing(id) {
            Standing::Open(i) => {
                let s = &mut self.streams[i];
                s.priority = Priority { incremental: p.incremental || s.tunnel, ..p };
            }
            Standing::Idle => match self.early.iter().position(|e| e.0 == id) {
                Some(i) => self.early[i].1 = p,
                None if self.early.len() + self.streams.iter().filter(|s| s.open).count() >= self.lim.streams as usize => return Err(Code::Protocol),
                None => self.early.push((id, p)),
            },
            _ => {}
        }
        self.spend(1)
    }

    fn standing(&self, id: u32) -> Standing {
        match self.streams.binary_search_by_key(&id, |s| s.id) {
            Ok(i) if self.streams[i].open => Standing::Open(i),
            _ if id > self.accept => Standing::Ours,
            _ if id % 2 == 0 || id > self.last => Standing::Idle,
            _ => match self.closed.iter().rev().find(|c| c.0 == id) {
                Some((_, true)) => Standing::Ours,
                // (a client leaves no stream out: it is closed long ago)
                None if self.client => Standing::Ours,
                c => Standing::Closed { known: c.is_some() },
            },
        }
    }

    fn open(&mut self, id: u32) -> Result<&mut Stream, Denied> {
        match self.standing(id) {
            Standing::Open(i) if self.failed.is_none() => Ok(&mut self.streams[i]),
            _ => Err(Denied::Gone),
        }
    }

    /// Work without use: whoever asks for too much of it is sent away.
    fn spend(&mut self, n: u32) -> Result<(), Code> {
        self.calm -= n as f64;
        if self.calm < 0.0 { Err(Code::Calm) } else { Ok(()) }
    }

    fn go_away(&mut self, code: Code) {
        // (a server opens no streams)
        let last = if self.client { 0 } else if code == Code::None { self.accept } else { self.last.min(self.accept) };
        put_frame(&mut self.out, GOAWAY, 0, 0, &[last.to_be_bytes(), (code as u32).to_be_bytes()].concat());
    }

    fn fail(&mut self, code: Code) {
        self.failed = Some(code);
        self.go_away(code);
    }

    /// RST_STREAM for one that is not, or no more, among the streams.
    fn refuse(&mut self, id: u32, code: Code) {
        put_rst(&mut self.out, id, code);
        self.remember(id, true);
    }

    fn remember(&mut self, id: u32, ours: bool) {
        self.closed.push_back((id, ours));
        if self.closed.len() > 256 {
            self.closed.pop_front();
        }
    }

    fn close(&mut self, i: usize, ours: bool) {
        let s = &mut self.streams[i];
        (s.open, s.head, s.offered) = (false, None, 0);
        let (id, held) = (s.id, s.held);
        if !held {
            self.streams.remove(i);
        }
        self.remember(id, ours);
    }

    /// A fault of the other side on this stream.
    fn reset_stream(&mut self, id: u32, code: Code, ev: &mut Vec<Event>) -> Result<(), Code> {
        self.reset(id, code);
        ev.push(Event::Reset { id, code });
        self.spend(1)
    }

    /// Closes a stream that is over in both directions, or that nobody cares for any more.
    fn settle(&mut self, id: u32) {
        let Standing::Open(i) = self.standing(id) else { return };
        let s = &self.streams[i];
        if s.done && !s.receiving {
            self.close(i, false);
        } else if s.done && !s.held {
            // the answer is complete: the client need not send the rest (RFC 9113, 8.1)
            self.reset(id, Code::None);
        }
    }

    /// Frees `n` bytes of the window of the connection.
    fn credit(&mut self, n: i64) {
        self.owed += n;
        if self.owed >= self.lim.conn_window as i64 / 2 {
            put_window(&mut self.out, 0, self.owed);
            self.recv += std::mem::take(&mut self.owed);
        }
    }

    /// `n` bytes of a body have been used: as many more may come.
    pub fn consumed(&mut self, id: u32, n: usize) {
        self.credit(n as i64);
        let half = self.lim.stream_window as i64 / 2;
        let Ok(s) = self.open(id) else { return };
        s.owed += n as i64;
        if s.receiving && s.owed >= half {
            let more = std::mem::take(&mut s.owed);
            s.recv += more;
            put_window(&mut self.out, id, more);
        }
    }

    /// Whether a client may open one more stream now; an error if never again.
    pub fn room(&self) -> Result<bool, Denied> {
        if !self.client || self.failed.is_some() || self.leaving || self.parted.is_some() || self.last >= ID_MAX {
            return Err(Denied::Gone);
        }
        Ok(self.streams.iter().filter(|s| s.open).count() < self.most.min(self.lim.streams as usize))
    }

    /// Opens a stream, if there is [`Conn::room`]: its id, and the length its content-length promises. `ends`: there is no body,
    /// else it is offered as that of an answer.
    pub fn request(&mut self, c: Call, ends: bool) -> Result<(u32, Option<u64>), Denied> {
        if !self.room()? {
            return Err(Denied::Misuse);
        }
        let (fields, length) = call(c).filter(|(_, l)| !ends || l.unwrap_or(0) == 0).ok_or(Denied::Misuse)?;
        let id = if self.last == 0 { 1 } else { self.last + 2 };
        self.last = id;
        let s = Stream::new(id, self.lim.stream_window, self.window, self.clock);
        self.streams.push(Stream { held: true, heard: false, bare: c.method == "HEAD", head: Some(fields), answered: true, ends, ..s });
        Ok((id, length))
    }

    /// Asks for the body of a request that waits for it (`Expect: 100-continue`), before the answer.
    pub fn go_on(&mut self, id: u32) {
        if let Ok(s) = self.open(id) {
            s.go_on = !s.answered && s.receiving;
        }
    }

    /// The head of the answer, once; names in small letters. `ends`: there is no body. Whether a body may follow: not after a
    /// HEAD, 204 or 304. A `priority` among the fields goes before that of the client.
    pub fn respond(&mut self, id: u32, status: u16, mut fields: Fields, ends: bool) -> Result<bool, Denied> {
        let s = self.open(id)?;
        if s.answered || !(200..1000).contains(&status) || !fields.iter().all(|(n, v)| is_field(n.as_bytes(), v.as_bytes())) {
            return Err(Denied::Misuse);
        }
        if let Some((_, p)) = fields.iter().find(|f| f.0 == "priority") {
            s.priority = priority(p, s.priority);
        }
        fields.insert(0, (":status".into(), status.to_string()));
        s.ends = ends || s.bare || matches!(status, 204 | 304);
        (s.answered, s.go_on, s.head) = (true, false, Some(fields));
        Ok(!s.ends)
    }

    /// `len` more bytes of the body are there; `ends`: the last ones. [`Conn::turn`] tells when they are to be written.
    pub fn offer(&mut self, id: u32, len: usize, ends: bool) -> Result<(), Denied> {
        let s = self.open(id)?;
        if !s.answered || s.ends {
            return Err(Denied::Misuse);
        }
        s.offered += len;
        s.ends = ends;
        Ok(())
    }

    /// Something offered, or the end of the body, still waits to be sent.
    pub fn waits(&self, id: u32) -> bool {
        matches!(self.standing(id), Standing::Open(i) if self.streams[i].offered > 0 || self.streams[i].ends && !self.streams[i].done)
    }

    pub fn reset(&mut self, id: u32, code: Code) {
        if let Standing::Open(i) = self.standing(id) {
            // (a request that has not gone out is just forgotten)
            if !self.client || self.streams[i].head.is_none() {
                put_rst(&mut self.out, id, code);
            }
            self.close(i, true);
        }
    }

    /// Whoever answers the request, or has asked, is done with it, and with all it has offered; what is not complete breaks off.
    pub fn release(&mut self, id: u32) {
        let Ok(i) = self.streams.binary_search_by_key(&id, |s| s.id) else { return };
        let s = &mut self.streams[i];
        s.held = false;
        if !s.open {
            self.streams.remove(i);
        } else if self.client {
            self.reset(id, Code::Cancel);
        } else if !s.ends || s.offered > 0 {
            self.reset(id, Code::Internal);
        } else {
            self.settle(id);
        }
    }

    /// The next bytes to write, appended to `out`, and whose body follows them; None: nothing to do now. The turn is over when
    /// its bytes are written: only then may this be called again.
    pub fn turn(&mut self, out: &mut Vec<u8>) -> Option<Turn> {
        let before = out.len();
        out.append(&mut self.out);
        while self.failed.is_none() && out.len() < before + 2 * FRAME_MAX {
            let Some(i) = self.streams.iter().position(|s| s.open && (s.head.is_some() || s.go_on)) else { break };
            self.head(i, out);
        }
        if self.failed.is_none() {
            if let Some(i) = self.pick() {
                let s = &mut self.streams[i];
                let len = s.offered.min(FRAME_MAX).min(s.send.max(0) as usize).min(self.send.max(0) as usize);
                s.offered -= len;
                s.send -= len as i64;
                self.send -= len as i64;
                s.served = self.clock;
                s.done = s.ends && s.offered == 0;
                let (id, last, p) = (s.id, s.done, s.priority);
                if !p.incremental {
                    self.streams.iter_mut().filter(|s| s.priority == p).for_each(|s| s.served = self.clock);
                }
                put_head(out, len, DATA, if last { END_STREAM } else { 0 }, id);
                self.settle(id);
                return Some(Turn::Data { id, len, last });
            }
        }
        (out.len() > before).then_some(Turn::Control)
    }

    fn head(&mut self, i: usize, out: &mut Vec<u8>) {
        let s = &mut self.streams[i];
        let mut block = Vec::new();
        self.enc.begin(&mut block);
        if std::mem::take(&mut s.go_on) {
            self.enc.put(&mut block, b":status", b"100", Keep::No);
            return put_headers(out, s.id, &block, false);
        }
        for (n, v) in s.head.take().into_iter().flatten() {
            self.enc.put(&mut block, n.as_bytes(), v.as_bytes(), keep(&n));
        }
        s.done = s.ends && s.offered == 0;
        let id = s.id;
        put_headers(out, id, &block, s.done);
        if s.done {
            self.whole.push(id);
        }
        self.settle(id);
    }

    /// The most urgent stream that can send. Of the same urgency, those that are useful piece by piece take turns among each
    /// other and with the oldest of those that are not (RFC 9218, 10).
    fn pick(&mut self) -> Option<usize> {
        self.clock += 1;
        let ready = || self.streams.iter().enumerate().filter(|(_, s)| s.ready(self.send));
        let first = ready().map(|(_, s)| s.priority.urgency).min()?;
        let alms = self.clock % ALMS == 0;
        let mut whole = false;
        ready()
            .filter(|(_, s)| alms || s.priority.urgency == first && (s.priority.incremental || !std::mem::replace(&mut whole, true)))
            .min_by_key(|(_, s)| s.served)
            .map(|(i, _)| i)
    }

    /// The streams that needed no turn of their own, since this was last called: their end went out with their head.
    pub fn whole(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.whole)
    }

    /// To learn whether the other side is still there: it must answer.
    pub fn ping(&mut self) {
        put_frame(&mut self.out, PING, 0, 0, &[0; 8]);
    }

    /// Ends the connection in peace: no more streams are opened, those that are open are answered.
    pub fn leave(&mut self) {
        if !self.leaving && self.failed.is_none() {
            self.leaving = true;
            self.go_away(Code::None);
            if !self.client {
                put_frame(&mut self.out, PING, 0, 0, &LEAVING);
            }
        }
    }

    /// The error the connection has died of; what [`Conn::turn`] still gives says so to the other side.
    pub fn failed(&self) -> Option<Code> {
        self.failed
    }

    /// The other side has announced the end, and why.
    pub fn parted(&self) -> Option<Code> {
        self.parted
    }

    pub fn is_client(&self) -> bool {
        self.client
    }

    /// No stream is open.
    pub fn idle(&self) -> bool {
        !self.streams.iter().any(|s| s.open)
    }

    /// Nothing will come any more.
    pub fn over(&self) -> bool {
        self.failed.is_some() || self.idle() && (self.parted.is_some() || self.accept != ID_MAX || self.client && self.leaving)
    }
}
