//! All streams of a connection with their flow control (RFC 9000, 2 to 4).
//!
//! Lowest bits of an id: 1 opened by the server, 2 one way.
use crate::buffer::{Incoming, Outgoing};
use crate::coding::MAX;
use crate::frame::*;
use crate::params::Params;
use crate::types::{code, Broken, Config, Event, Fault, Kept};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// a piece of a stream that is shorter goes only if it is all there is
const PIECE: usize = 64;
/// of so many turns one goes to the stream that has waited longest, whatever its urgency
const ALMS: u64 = 16;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Duty {
    No,
    Due,
    Sent,
    Over,
}

impl Duty {
    fn lost(&mut self) {
        if *self == Duty::Sent {
            *self = Duty::Due;
        }
    }
}

struct Send {
    data: Outgoing,
    /// how far the other side allows it
    max: u64,
    fin: Duty,
    reset: Duty,
    code: u64,
    /// the other side has asked to stop
    stopped: Option<u64>,
    /// the limit it was last said to be blocked at
    blocked: Option<u64>,
    /// a write did not fit
    full: bool,
}

impl Send {
    fn new(max: u64) -> Send {
        Send { data: Outgoing::default(), max, fin: Duty::No, reset: Duty::No, code: 0, stopped: None, blocked: None, full: false }
    }

    fn is_over(&self) -> bool {
        self.reset == Duty::Over || self.fin == Duty::Over && self.data.held() == 0
    }

    fn is_through(&self) -> bool {
        self.data.held() == 0 && matches!(self.fin, Duty::No | Duty::Over)
    }

    fn reset(&mut self, code: u64) {
        if self.reset == Duty::No && !self.is_over() {
            (self.reset, self.code) = (Duty::Due, code);
            self.data.clear();
        }
    }

    /// The next piece, if any may go with `credit` for new bytes: where, how much of it, whether the end comes with it.
    fn next(&self, credit: u64) -> Option<(u64, usize, bool)> {
        if self.reset != Duty::No {
            return None;
        }
        let end = self.data.end();
        match self.data.next(self.max.min(self.data.sent + credit)) {
            Some((at, len)) => Some((at, len, self.fin != Duty::No && at + len as u64 == end)),
            None => (self.fin == Duty::Due && self.data.sent == end).then_some((end, 0, true)),
        }
    }
}

struct Recv {
    data: Incoming,
    /// the end of what was received
    high: u64,
    /// how far the other side may send
    max: u64,
    max_due: bool,
    size: Option<u64>,
    reset: Option<u64>,
    stop: Duty,
    code: u64,
}

impl Recv {
    fn is_over(&self) -> bool {
        self.size.is_some_and(|s| s == self.data.at || self.reset.is_some() || self.stop != Duty::No)
    }
}

struct Stream {
    send: Option<Send>,
    recv: Option<Recv>,
    /// nobody uses it any more
    released: bool,
    urgency: u8,
    /// useful piece by piece: takes turns with others
    shared: bool,
    served: u64,
}

pub struct Streams {
    server: bool,
    lim: Config,
    all: BTreeMap<u64, Stream>,
    /// those with something to send
    due: BTreeSet<u64>,
    /// per direction, both ways first: opened by us, how many we may
    ours: [u64; 2],
    may: [u64; 2],
    /// opened by the other side, those of them that are gone, how many it may
    theirs: [u64; 2],
    gone: [u64; 2],
    allowed: [u64; 2],
    allowed_due: [bool; 2],
    streams_blocked: [Duty; 2],
    /// the first windows that the other side gives
    first: [u64; 3],
    /// all received bytes, all consumed ones, how many may come
    seen: u64,
    used: u64,
    max: u64,
    max_due: bool,
    /// all bytes sent, how many may go
    sent: u64,
    credit: u64,
    blocked: Option<u64>,
    clock: u64,
}

impl Streams {
    pub fn new(server: bool, lim: Config) -> Streams {
        Streams {
            server,
            lim,
            all: BTreeMap::new(),
            due: BTreeSet::new(),
            ours: [0; 2],
            may: [0; 2],
            theirs: [0; 2],
            gone: [0; 2],
            allowed: [lim.bidi, lim.uni],
            allowed_due: [false; 2],
            streams_blocked: [Duty::No; 2],
            first: [0; 3],
            seen: 0,
            used: 0,
            max: lim.conn_window,
            max_due: false,
            sent: 0,
            credit: 0,
            blocked: None,
            clock: 0,
        }
    }

    pub fn begin(&mut self, p: &Params) {
        (self.may, self.first, self.credit) = (p.streams, p.stream, p.data);
    }

    /// The connection is over. What had come to its end stays to be read, unless this side has closed (`ours`): the other one
    /// may well close as soon as it knows that everything arrived, which is before anybody here has read it.
    pub fn end(&mut self, ours: bool) {
        self.due.clear();
        self.all.retain(|_, s| {
            s.send = None;
            !ours && !s.released && s.recv.as_ref().is_some_and(|r| r.size == Some(r.data.reach()) && r.reset.is_none() && r.stop == Duty::No)
        });
    }

    fn is_ours(&self, id: u64) -> bool {
        id & 1 == self.server as u64
    }

    fn create(&mut self, id: u64) {
        let (ours, one_way) = (self.is_ours(id), id & 2 != 0);
        // the other side counts from where it stands
        let max = self.first[if one_way { 2 } else { ours as usize }];
        let recv = Recv {
            data: Incoming::default(),
            high: 0,
            max: self.lim.stream_window,
            max_due: false,
            size: None,
            reset: None,
            stop: Duty::No,
            code: 0,
        };
        let s = Stream {
            send: (ours || !one_way).then(|| Send::new(max)),
            recv: (!ours || !one_way).then_some(recv),
            released: false,
            urgency: 3,
            shared: true,
            served: self.clock,
        };
        self.all.insert(id, s);
    }

    /// The stream that the other side names, which opens it if it is one of its own. None: it is gone.
    /// `to_us`: about what goes from there to here.
    fn named(&mut self, id: u64, to_us: bool, ev: &mut VecDeque<Event>) -> Result<Option<&mut Stream>, Fault> {
        let (kind, n) = ((id >> 1 & 1) as usize, id >> 2);
        if self.is_ours(id) {
            if n >= self.ours[kind] || kind == 1 && to_us {
                return Err((code::STREAM_STATE, "a stream that there is not"));
            }
        } else {
            if kind == 1 && !to_us {
                return Err((code::STREAM_STATE, "a stream of the other direction"));
            }
            if n >= self.allowed[kind] {
                return Err((code::STREAM_LIMIT, "too many streams"));
            }
            for k in self.theirs[kind]..=n {
                let id = k << 2 | id & 3;
                self.create(id);
                ev.push_back(Event::Opened(id));
            }
            self.theirs[kind] = self.theirs[kind].max(n + 1);
        }
        Ok(self.all.get_mut(&id))
    }

    // ---- frames that come

    pub fn on_data(&mut self, id: u64, at: u64, data: &[u8], fin: bool, ev: &mut VecDeque<Event>) -> Result<(), Fault> {
        let end = at + data.len() as u64;
        let Some(new) = self.grow(id, end, fin, ev)? else { return Ok(()) };
        let Some(r) = self.all.get_mut(&id).and_then(|s| s.recv.as_mut()) else { return Ok(()) };
        if r.reset.is_none() && r.stop == Duty::No {
            let before = r.data.reach();
            if !r.data.write(at, data) {
                return Err((code::INTERNAL, "a stream with too many holes"));
            }
            if r.data.reach() > before || fin && r.size == Some(r.data.reach()) {
                ev.push_back(Event::Readable(id));
            }
        } else {
            self.used += new;
            self.credit_used();
        }
        self.settle(id);
        Ok(())
    }

    pub fn on_reset(&mut self, id: u64, code: u64, size: u64, ev: &mut VecDeque<Event>) -> Result<(), Fault> {
        let whole = self.all.get(&id).and_then(|s| s.recv.as_ref()).is_some_and(|r| r.stop == Duty::No && r.size == Some(r.data.reach()));
        let Some(new) = self.grow(id, size, true, ev)? else { return Ok(()) };
        let Some(r) = self.all.get_mut(&id).and_then(|s| s.recv.as_mut()) else { return Ok(()) };
        // (who has everything with its end already does not need to know)
        if r.reset.is_none() && !whole {
            // what nobody will read any more counts as read
            self.used += if r.stop == Duty::No { size - r.data.at } else { new };
            (r.data, r.reset) = (Incoming::since(size), Some(code));
            self.credit_used();
            ev.push_back(Event::Readable(id));
        }
        self.settle(id);
        Ok(())
    }

    /// Counts what goes up to `end`, which with `last` is the end of the stream: how many bytes of it are new.
    fn grow(&mut self, id: u64, end: u64, last: bool, ev: &mut VecDeque<Event>) -> Result<Option<u64>, Fault> {
        let (seen, max) = (self.seen, self.max);
        let Some(r) = self.named(id, true, ev)?.and_then(|s| s.recv.as_mut()) else { return Ok(None) };
        if r.size.is_some_and(|s| end > s || last && end != s) || last && end < r.high {
            return Err((code::FINAL_SIZE, "a stream changes its size"));
        }
        let new = end.saturating_sub(r.high);
        if end > r.max || seen + new > max {
            return Err((code::FLOW_CONTROL, "more data than allowed"));
        }
        r.high += new;
        if last {
            r.size = Some(end);
        }
        self.seen += new;
        Ok(Some(new))
    }

    pub fn on_stop(&mut self, id: u64, code: u64, ev: &mut VecDeque<Event>) -> Result<(), Fault> {
        let Some(s) = self.named(id, false, ev)?.and_then(|s| s.send.as_mut()) else { return Ok(()) };
        if s.stopped.is_none() && s.reset == Duty::No && !s.is_over() {
            s.stopped = Some(code);
            s.reset(code);
            self.due.insert(id);
            ev.push_back(Event::Stopped(id, code));
        }
        Ok(())
    }

    pub fn on_max_stream(&mut self, id: u64, max: u64, ev: &mut VecDeque<Event>) -> Result<(), Fault> {
        if let Some(s) = self.named(id, false, ev)?.and_then(|s| s.send.as_mut()) {
            s.max = s.max.max(max);
            self.due.insert(id);
        }
        Ok(())
    }

    /// Only checks that there may be such a stream.
    pub fn on_blocked(&mut self, id: u64, ev: &mut VecDeque<Event>) -> Result<(), Fault> {
        self.named(id, true, ev).map(|_| ())
    }

    pub fn on_max(&mut self, max: u64) {
        self.credit = self.credit.max(max);
    }

    pub fn on_max_streams(&mut self, bidi: bool, max: u64, ev: &mut VecDeque<Event>) {
        let k = !bidi as usize;
        if max > self.may[k] {
            self.may[k] = max;
            ev.push_back(Event::Streams(bidi));
        }
    }

    // ---- what became of frames that went

    pub fn acked(&mut self, k: &Kept, ev: &mut VecDeque<Event>) {
        let (Kept::Stream { id, .. } | Kept::Reset(id) | Kept::Stop(id)) = *k else { return };
        let Some(s) = self.all.get_mut(&id) else { return };
        match (k, &mut s.send, &mut s.recv) {
            (Kept::Stream { at, len, fin, .. }, Some(s), _) if s.reset == Duty::No => {
                let before = s.is_through();
                s.data.ack(*at, *len);
                if *fin {
                    s.fin = Duty::Over;
                }
                if s.is_through() && !before {
                    ev.push_back(Event::Through(id));
                }
                if s.full && s.data.held() <= self.lim.send_buffer / 2 {
                    s.full = false;
                    ev.push_back(Event::Writable(id));
                }
            }
            (Kept::Reset(_), Some(s), _) => s.reset = Duty::Over,
            (Kept::Stop(_), _, Some(r)) => r.stop = Duty::Over,
            _ => {}
        }
        self.settle(id);
    }

    pub fn lost(&mut self, k: &Kept) {
        match *k {
            Kept::MaxData => self.max_due = true,
            Kept::MaxStreams(bidi) => self.allowed_due[!bidi as usize] = true,
            Kept::DataBlocked => self.blocked = None,
            Kept::StreamsBlocked(bidi) => self.streams_blocked[!bidi as usize].lost(),
            Kept::Stream { id, .. } | Kept::Reset(id) | Kept::Stop(id) | Kept::MaxStreamData(id) | Kept::StreamBlocked(id) => {
                let Some(s) = self.all.get_mut(&id) else { return };
                match (k, &mut s.send, &mut s.recv) {
                    (Kept::Stream { at, len, fin, .. }, Some(s), _) if s.reset == Duty::No => {
                        s.data.lose(*at, *len);
                        if *fin {
                            s.fin.lost();
                        }
                    }
                    (Kept::Reset(_), Some(s), _) => s.reset.lost(),
                    (Kept::StreamBlocked(_), Some(s), _) => s.blocked = None,
                    (Kept::Stop(_), _, Some(r)) => r.stop.lost(),
                    (Kept::MaxStreamData(_), _, Some(r)) => r.max_due = r.size.is_none(),
                    _ => {}
                }
                self.due.insert(id);
            }
            _ => {}
        }
    }

    // ---- what is to be sent

    fn may_send(&self) -> u64 {
        self.credit - self.sent.min(self.credit)
    }

    /// Whether [`Streams::write`] has something to write.
    pub fn has_work(&self) -> bool {
        let credit = self.may_send();
        self.max_due
            || self.allowed_due.contains(&true)
            || self.streams_blocked.contains(&Duty::Due)
            || self.due.iter().filter_map(|id| self.all.get(id)).any(|s| {
                s.recv.as_ref().is_some_and(|r| r.max_due || r.stop == Duty::Due)
                    || s.send.as_ref().is_some_and(|s| s.reset == Duty::Due || s.next(credit).is_some())
            })
    }

    /// Frames that are not data, as far as they fit below `end`.
    pub fn write_control(&mut self, out: &mut Vec<u8>, end: usize, kept: &mut Vec<Kept>) {
        // the longest of these frames
        const MOST: usize = 25;
        let room = |out: &Vec<u8>| out.len() + MOST <= end;
        if self.max_due && room(out) {
            self.max_due = false;
            put_all(out, &[MAX_DATA, self.max]);
            kept.push(Kept::MaxData);
        }
        for k in 0..2 {
            let bidi = k == 0;
            if self.allowed_due[k] && room(out) {
                self.allowed_due[k] = false;
                put_all(out, &[MAX_STREAMS + k as u64, self.allowed[k]]);
                kept.push(Kept::MaxStreams(bidi));
            }
            if self.streams_blocked[k] == Duty::Due && room(out) {
                self.streams_blocked[k] = Duty::Sent;
                put_all(out, &[STREAMS_BLOCKED + k as u64, self.may[k]]);
                kept.push(Kept::StreamsBlocked(bidi));
            }
        }
        let credit = self.may_send();
        let mut wants = false;
        for &id in &self.due {
            let Some(s) = self.all.get_mut(&id) else { continue };
            if let Some(r) = &mut s.recv {
                if r.max_due && room(out) {
                    r.max_due = false;
                    put_all(out, &[MAX_STREAM_DATA, id, r.max]);
                    kept.push(Kept::MaxStreamData(id));
                }
                if r.stop == Duty::Due && room(out) {
                    r.stop = Duty::Sent;
                    put_all(out, &[STOP, id, r.code]);
                    kept.push(Kept::Stop(id));
                }
            }
            if let Some(s) = &mut s.send {
                if s.reset == Duty::Due && room(out) {
                    s.reset = Duty::Sent;
                    put_all(out, &[RESET, id, s.code, s.data.sent]);
                    kept.push(Kept::Reset(id));
                }
                let more = s.reset == Duty::No && s.data.sent < s.data.end();
                wants |= more && s.data.sent < s.max;
                if more && s.data.sent == s.max && s.blocked != Some(s.max) && room(out) {
                    s.blocked = Some(s.max);
                    put_all(out, &[STREAM_BLOCKED, id, s.max]);
                    kept.push(Kept::StreamBlocked(id));
                }
            }
        }
        if wants && credit == 0 && self.blocked != Some(self.credit) && room(out) {
            self.blocked = Some(self.credit);
            put_all(out, &[DATA_BLOCKED, self.credit]);
            kept.push(Kept::DataBlocked);
        }
    }

    /// Data of the streams whose turn it is, below `end`.
    pub fn write_data(&mut self, out: &mut Vec<u8>, end: usize, kept: &mut Vec<Kept>) {
        while let Some(id) = self.pick() {
            let credit = self.may_send();
            let Some(s) = self.all.get_mut(&id).and_then(|s| s.send.as_mut()) else { break };
            let Some((at, len, last)) = s.next(credit) else { break };
            let room = end.saturating_sub(out.len() + stream_head(id, at));
            if out.len() + stream_head(id, at) > end || room < len.min(PIECE) {
                break;
            }
            let n = len.min(room).min(0x3fff);
            let fin = last && n == len;
            put_stream(out, id, at, s.data.slice(at, n), fin);
            self.sent += (at + n as u64).saturating_sub(s.data.sent);
            s.data.took(at, n);
            if fin && s.fin != Duty::Over {
                s.fin = Duty::Sent;
            }
            kept.push(Kept::Stream { id, at, len: n, fin });
            self.serve(id);
        }
        self.tidy();
    }

    /// Forgets streams in `due` that have nothing to do before something happens.
    fn tidy(&mut self) {
        let all = &self.all;
        self.due.retain(|id| {
            all.get(id).is_some_and(|s| {
                s.recv.as_ref().is_some_and(|r| r.max_due || r.stop == Duty::Due)
                    || s.send.as_ref().is_some_and(|s| s.reset == Duty::Due || s.next(u64::MAX / 2).is_some() || s.reset == Duty::No && s.data.sent < s.data.end() && s.blocked != Some(s.max))
            })
        });
    }

    /// The most urgent stream that can send. Of the same urgency, those that are useful piece by piece take turns among each other
    /// and with the oldest of those that are not (RFC 9218, 10).
    fn pick(&mut self) -> Option<u64> {
        self.clock += 1;
        let credit = self.may_send();
        let ready = || {
            self.due.iter().filter_map(|id| self.all.get(id).map(|s| (*id, s))).filter(|(_, s)| s.send.as_ref().is_some_and(|s| s.next(credit).is_some()))
        };
        let first = ready().map(|(_, s)| s.urgency).min()?;
        let alms = self.clock.is_multiple_of(ALMS);
        let mut whole = false;
        ready()
            .filter(|(_, s)| alms || s.urgency == first && (s.shared || !std::mem::replace(&mut whole, true)))
            .min_by_key(|(_, s)| s.served)
            .map(|(id, _)| id)
    }

    fn serve(&mut self, id: u64) {
        let Some(s) = self.all.get_mut(&id) else { return };
        s.served = self.clock;
        let u = s.urgency;
        if !s.shared {
            self.all.values_mut().filter(|s| s.urgency == u && !s.shared).for_each(|s| s.served = self.clock);
        }
    }

    // ---- what the application does

    pub fn open(&mut self, bidi: bool) -> Option<u64> {
        let k = !bidi as usize;
        if self.ours[k] >= self.may[k] {
            if self.streams_blocked[k] == Duty::No {
                self.streams_blocked[k] = Duty::Due;
            }
            return None;
        }
        let id = self.ours[k] << 2 | (k as u64) << 1 | self.server as u64;
        self.ours[k] += 1;
        self.streams_blocked[k] = Duty::No;
        self.create(id);
        Some(id)
    }

    fn sender(&mut self, id: u64) -> Result<&mut Send, Broken> {
        let s = self.all.get_mut(&id).and_then(|s| s.send.as_mut()).ok_or(Broken::Gone)?;
        match s.stopped {
            Some(code) => Err(Broken::Stopped(code)),
            None if s.reset != Duty::No || s.fin != Duty::No => Err(Broken::Gone),
            None => Ok(s),
        }
    }

    /// How many bytes a write would take now.
    pub fn room(&mut self, id: u64) -> Result<usize, Broken> {
        let most = self.lim.send_buffer;
        self.sender(id).map(|s| most.saturating_sub(s.data.held()))
    }

    /// Takes all of it, whatever the buffer may hold.
    pub fn push(&mut self, id: u64, d: &[u8]) -> Result<(), Broken> {
        self.sender(id)?.data.push(d);
        self.due.insert(id);
        Ok(())
    }

    /// Tells with [`Event::Writable`] when half of the buffer is free.
    pub fn await_room(&mut self, id: u64) {
        if let Ok(s) = self.sender(id) {
            s.full = true;
        }
    }

    pub fn finish(&mut self, id: u64) -> Result<(), Broken> {
        self.sender(id)?.fin = Duty::Due;
        self.due.insert(id);
        Ok(())
    }

    pub fn reset(&mut self, id: u64, code: u64) {
        if let Some(s) = self.all.get_mut(&id).and_then(|s| s.send.as_mut()) {
            s.reset(code);
            self.due.insert(id);
        }
    }

    pub fn stop(&mut self, id: u64, code: u64) {
        let Some(r) = self.all.get_mut(&id).and_then(|s| s.recv.as_mut()) else { return };
        if r.stop == Duty::No && r.reset.is_none() {
            // nothing is asked for if everything has come
            r.stop = if r.size.is_some_and(|s| s == r.data.reach()) { Duty::Over } else { Duty::Due };
            r.code = code;
            self.used += r.high - r.data.at;
            r.data = Incoming::since(r.high);
            self.due.insert(id);
            self.credit_used();
        }
        self.settle(id);
    }

    /// What can be read, and whether nothing follows it.
    pub fn peek(&self, id: u64) -> Result<(&[u8], bool), Broken> {
        let r = self.all.get(&id).and_then(|s| s.recv.as_ref()).filter(|r| r.stop == Duty::No).ok_or(Broken::Gone)?;
        match r.reset {
            Some(code) => Err(Broken::Reset(code)),
            None => Ok((r.data.ready(), r.size == Some(r.data.reach()))),
        }
    }

    pub fn consume(&mut self, id: u64, n: usize) {
        let window = self.lim.stream_window;
        let Some(r) = self.all.get_mut(&id).and_then(|s| s.recv.as_mut()) else { return };
        r.data.consume(n);
        if r.size.is_none() && r.data.at + window - r.max >= window / 2 {
            (r.max, r.max_due) = (r.data.at + window, true);
            self.due.insert(id);
        }
        self.used += n as u64;
        self.credit_used();
    }

    fn credit_used(&mut self) {
        let window = self.lim.conn_window;
        if self.used + window - self.max >= window / 2 {
            (self.max, self.max_due) = ((self.used + window).min(MAX), true);
        }
    }

    /// The application lets go of the stream: what is not over breaks off with `code`.
    pub fn release(&mut self, id: u64, code: u64) {
        let Some(s) = self.all.get_mut(&id) else { return };
        s.released = true;
        if s.send.as_ref().is_some_and(|s| s.fin == Duty::No) {
            self.reset(id, code);
        }
        if self.all.get(&id).and_then(|s| s.recv.as_ref()).is_some_and(|r| !r.is_over()) {
            self.stop(id, code);
        }
        self.settle(id);
    }

    /// 0 is the most urgent; `shared`: useful piece by piece.
    pub fn prioritize(&mut self, id: u64, urgency: u8, shared: bool) {
        if let Some(s) = self.all.get_mut(&id) {
            (s.urgency, s.shared) = (urgency, shared);
        }
    }

    /// Everything written has been acknowledged.
    pub fn is_through(&self, id: u64) -> bool {
        self.all.get(&id).and_then(|s| s.send.as_ref()).is_none_or(Send::is_through)
    }

    pub fn are_through(&self) -> bool {
        self.all.values().filter_map(|s| s.send.as_ref()).all(|s| s.is_through() || s.is_over())
    }

    /// Streams that are not gone.
    pub fn len(&self) -> usize {
        self.all.len()
    }

    /// Removes a stream that is over.
    fn settle(&mut self, id: u64) {
        let over = |s: &Stream| s.released && s.send.as_ref().is_none_or(Send::is_over) && s.recv.as_ref().is_none_or(Recv::is_over);
        if !self.all.get(&id).is_some_and(over) {
            return;
        }
        self.all.remove(&id);
        self.due.remove(&id);
        if !self.is_ours(id) {
            let k = (id >> 1 & 1) as usize;
            let most = [self.lim.bidi, self.lim.uni][k];
            self.gone[k] += 1;
            if self.gone[k] + most - self.allowed[k] >= (most / 2).max(1) {
                (self.allowed[k], self.allowed_due[k]) = (self.gone[k] + most, true);
            }
        }
    }
}
