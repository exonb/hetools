//! WebTransport over HTTP/3 (draft-ietf-webtrans-http3-02, which is what browsers speak): the bookkeeping.
use crate::conn::{put_data, Pull, State};
use crate::frame::{self, capsule, put_frame, stream, Next, SESSION_BIDI};
use crate::types::code;
use he_h2::Denied;
use he_quic::coding::{len, put, take, MAX};
use he_quic::{Conn, Refused};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// what waits for sessions that have not come yet
const EARLY_STREAMS: usize = 16;
const EARLY_DATAGRAMS: usize = 32;
/// bytes of datagrams that wait in a session (each counted with 32 more); then the oldest go
const DATAGRAMS: usize = 1 << 18;
/// the longest message at the end of a session
const LAST_WORD: usize = 1024;

/// Keys to wait for, beside the ids of streams.
pub const CREDIT: u64 = u64::MAX;
pub const fn arrivals(id: u64) -> u64 {
    1 << 62 | id
}
pub const fn datagrams(id: u64) -> u64 {
    2 << 62 | id
}

#[derive(Default)]
struct One {
    accepted: bool,
    /// opened by the other side and not yet taken: both ways, one way
    arrived: [VecDeque<u64>; 2],
    datagrams: VecDeque<Vec<u8>>,
    waiting: usize,
    streams: BTreeSet<u64>,
    ended: Option<(u32, String)>,
    /// bytes of capsules that are not whole, and what is to be passed over
    capsules: Vec<u8>,
    skip: u64,
}

/// By the id of the stream of their request.
#[derive(Default)]
pub struct Sessions {
    all: BTreeMap<u64, One>,
    early_streams: Vec<(u64, u64)>,
    early_datagrams: VecDeque<(u64, Vec<u8>)>,
}

impl One {
    fn push(&mut self, d: Vec<u8>) {
        self.waiting += d.len() + 32;
        self.datagrams.push_back(d);
        while self.waiting > DATAGRAMS {
            self.pop();
        }
    }

    fn pop(&mut self) -> Option<Vec<u8>> {
        let d = self.datagrams.pop_front()?;
        self.waiting -= d.len() + 32;
        Some(d)
    }
}

/// The codes of an application lie in a range of those of HTTP/3, between the ones that mean nothing.
const FIRST: u64 = 0x52e4_a40f_a8db;

pub fn code_to_wire(n: u8) -> u64 {
    FIRST + n as u64 + n as u64 / 0x1e
}

/// None: no code of an application.
pub fn code_from_wire(h: u64) -> Option<u8> {
    let n = h.checked_sub(FIRST).filter(|n| *n <= 0xff + 0xff / 0x1e && !(h - 0x21).is_multiple_of(0x1f))?;
    u8::try_from(n - n / 0x1f).ok()
}

impl Sessions {
    pub fn len(&self) -> usize {
        self.all.len()
    }

    pub fn has(&self, id: u64) -> bool {
        self.all.contains_key(&id)
    }

    /// A request for a session has come: with it goes what was there before it.
    pub fn add(&mut self, id: u64) {
        let mut s = One::default();
        while let Some(i) = self.early_datagrams.iter().position(|d| d.0 == id) {
            self.early_datagrams.remove(i).into_iter().for_each(|d| s.push(d.1));
        }
        for stream in self.early(id) {
            s.arrived[(stream >> 1 & 1) as usize].push_back(stream);
            s.streams.insert(stream);
        }
        self.all.insert(id, s);
    }

    /// Takes out the streams that came before the request for their session.
    pub fn early(&mut self, id: u64) -> Vec<u64> {
        self.early_datagrams.retain(|d| d.0 != id);
        self.early_streams.extract_if(.., |s| s.0 == id).map(|s| s.1).collect()
    }

    /// Whether it was accepted once.
    pub fn remove(&mut self, id: u64) -> bool {
        self.all.remove(&id).is_some_and(|s| s.accepted)
    }

    /// The server has said yes.
    pub fn confirm(&mut self, id: u64) {
        if let Some(s) = self.all.get_mut(&id) {
            s.accepted = true;
        }
    }

    /// The next stream that the other side has opened.
    pub fn accept(&mut self, id: u64, one_way: bool) -> Option<u64> {
        self.all.get_mut(&id)?.arrived[one_way as usize].pop_front()
    }

    pub fn datagram(&mut self, id: u64) -> Option<Vec<u8>> {
        self.all.get_mut(&id)?.pop()
    }

    /// How it ended.
    pub fn end(&self, id: u64) -> Option<&(u32, String)> {
        self.all.get(&id)?.ended.as_ref()
    }

    /// Whoever had a stream has let go of it.
    pub fn forget(&mut self, id: u64, stream: u64) {
        if let Some(s) = self.all.get_mut(&id) {
            s.streams.remove(&stream);
        }
    }
}

impl State {
    /// A stream says that it belongs to a session; its head is read.
    pub(crate) fn join(&mut self, c: &mut Conn, session: u64, id: u64) {
        if session & 3 != 0 {
            return self.fail(c, code::ID, "a session that is no request");
        }
        let early = self.may_come(session) && self.sessions.early_streams.len() < EARLY_STREAMS;
        match self.sessions.all.get_mut(&session) {
            Some(s) if s.ended.is_none() => {
                s.arrived[(id >> 1 & 1) as usize].push_back(id);
                s.streams.insert(id);
                self.wake.push(arrivals(session));
            }
            None if early => self.sessions.early_streams.push((session, id)),
            _ => c.release(id, code::BUFFERED_REJECTED),
        }
    }

    /// `d` begins with a quarter of the id of its stream (RFC 9297, 2.1).
    pub(crate) fn on_datagram(&mut self, c: &mut Conn, mut d: &[u8]) {
        let Some(id) = take(&mut d).filter(|q| *q <= MAX / 4).map(|q| q * 4) else {
            return self.fail(c, code::DATAGRAM, "a datagram without a stream");
        };
        let early = self.may_come(id);
        match self.sessions.all.get_mut(&id) {
            Some(s) if s.ended.is_none() => {
                s.push(d.to_vec());
                self.wake.push(datagrams(id));
            }
            None if early => {
                let early = &mut self.sessions.early_datagrams;
                early.push_back((id, d.to_vec()));
                if early.len() > EARLY_DATAGRAMS {
                    early.pop_front();
                }
            }
            _ => {}
        }
    }

    /// The answer that accepts a session.
    pub fn accept_session(&mut self, c: &mut Conn, id: u64) -> Result<(), Denied> {
        if !self.sessions.has(id) {
            return Err(Denied::Misuse);
        }
        if self.sessions.end(id).is_some() {
            return Err(Denied::Gone);
        }
        self.respond(c, id, 200, &vec![("sec-webtransport-http3-draft".into(), "draft02".into())], false)?;
        self.sessions.confirm(id);
        self.on_session(c, id);
        Ok(())
    }

    /// Reads the capsules on the stream of a session.
    pub(crate) fn on_session(&mut self, c: &mut Conn, id: u64) {
        loop {
            let Some(s) = self.sessions.all.get_mut(&id).filter(|s| s.accepted && s.ended.is_none()) else { return };
            let mut b = std::mem::take(&mut s.capsules);
            let got = self.pull(c, id, &mut b);
            let Some(s) = self.sessions.all.get_mut(&id) else { return };
            let mut end = match got {
                Pull::Wait => {
                    s.capsules = b;
                    return;
                }
                Pull::Some => None,
                Pull::End | Pull::Broken => Some((0, String::new())),
            };
            let mut at = 0;
            while end.is_none() {
                let skip = s.skip.min((b.len() - at) as u64);
                (s.skip, at) = (s.skip - skip, at + skip as usize);
                let Next::Frame(kind, n, head) = frame::next(&b[at..], false) else { break };
                let most = match kind {
                    capsule::CLOSE => 4 + LAST_WORD as u64,
                    capsule::DATAGRAM => 1 << 16,
                    _ => 0,
                };
                if n > most {
                    if kind == capsule::CLOSE {
                        return self.end_session(c, id, 0, String::new());
                    }
                    (s.skip, at) = (n, at + head);
                    continue;
                }
                let Some(p) = b[at + head..].get(..n as usize) else { break };
                match (kind, p.split_first_chunk::<4>()) {
                    (capsule::CLOSE, Some((n, why))) => end = Some((u32::from_be_bytes(*n), String::from_utf8_lossy(why).into_owned())),
                    (capsule::CLOSE, None) => end = Some((0, String::new())),
                    (capsule::DATAGRAM, _) => {
                        s.push(p.to_vec());
                        self.wake.push(datagrams(id));
                    }
                    _ => {}
                }
                at += head + n as usize;
            }
            b.drain(..at);
            s.capsules = b;
            if let Some((code, why)) = end {
                if !s.capsules.is_empty() {
                    // nothing may follow the end
                    c.reset(id, code::MESSAGE);
                }
                return self.end_session(c, id, code, why);
            }
        }
    }

    /// The session is over: its streams go with it.
    pub(crate) fn end_session(&mut self, c: &mut Conn, id: u64, code: u32, why: String) {
        let Some(s) = self.sessions.all.get_mut(&id).filter(|s| s.ended.is_none()) else { return };
        s.ended = Some((code, why));
        s.capsules = Vec::new();
        let accepted = s.accepted;
        let waiting: Vec<u64> = s.arrived.iter_mut().flat_map(|a| a.drain(..)).collect();
        for stream in std::mem::take(&mut s.streams) {
            c.reset(stream, code::SESSION_GONE);
            c.stop(stream, code::SESSION_GONE);
            self.wake.push(stream);
        }
        waiting.into_iter().for_each(|stream| c.release(stream, code::SESSION_GONE));
        self.wake.extend([arrivals(id), datagrams(id), CREDIT]);
        if accepted {
            // (if it was not broken off)
            let _ = self.finish(c, id);
        }
    }

    /// Ends the session with a code and a message, cut to 1024 bytes.
    pub fn close_session(&mut self, c: &mut Conn, id: u64, code: u32, why: &str) {
        if self.sessions.end(id).is_some() || !self.sessions.has(id) {
            return;
        }
        let why = &why[..why.floor_char_boundary(LAST_WORD)];
        let mut o = Vec::new();
        put_frame(&mut o, capsule::CLOSE, &[&code.to_be_bytes()[..], why.as_bytes()].concat());
        put_data(c, id, &o);
        self.end_session(c, id, code, why.to_string());
    }

    /// A stream of this side for the session; None: the other side allows none for now.
    pub fn open(&mut self, c: &mut Conn, session: u64, one_way: bool) -> Option<u64> {
        let s = self.sessions.all.get_mut(&session).filter(|s| s.ended.is_none())?;
        let id = c.open(!one_way)?;
        s.streams.insert(id);
        let mut o = Vec::new();
        put(&mut o, if one_way { stream::SESSION } else { SESSION_BIDI });
        put(&mut o, session);
        let _ = c.push(id, &o);
        Some(id)
    }

    pub fn send_datagram(&mut self, c: &mut Conn, id: u64, d: &[u8]) -> Result<(), Refused> {
        if self.sessions.end(id).is_some() || !self.sessions.has(id) {
            return Err(Refused::Gone);
        }
        let mut o = Vec::with_capacity(d.len() + 8);
        put(&mut o, id / 4);
        o.extend_from_slice(d);
        c.send_datagram(o)
    }

    /// The longest datagram for the session.
    pub fn datagram_max(&self, c: &Conn, id: u64) -> usize {
        c.datagram_max().unwrap_or(0).saturating_sub(len(id / 4))
    }
}
