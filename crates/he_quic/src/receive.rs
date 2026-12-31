//! What comes in: datagrams, packets, frames.
use crate::conn::*;
use crate::frame::{read, Frame};
use crate::keys::{retry_tag, TAG};
use crate::packet::{ids, long, unmask, Ids, Kind, LEAST, LONG, PHASE, V1};
use crate::params::Params;
use crate::recovery::Sent;
use crate::types::*;
use he_crypt::same;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

/// packets kept until their keys are there
const EARLY: usize = 10;
/// how far handshake bytes may run ahead of those that were read
const CRYPTO_MAX: u64 = 1 << 16;
/// ranges of packet numbers that are remembered
const SEEN: usize = 256;
/// what may be forged before the connection is given up: the lower of the limits of both ciphers (RFC 9001, 6.6)
const FORGED: u64 = 1 << 36;

type Result<T> = std::result::Result<T, Fault>;

fn violation<T>(why: &'static str) -> Result<T> {
    Err((code::PROTOCOL_VIOLATION, why))
}

/// What a packet was made of.
struct Nature {
    eliciting: bool,
    probing: bool,
}

impl Conn {
    /// A datagram from `from`; it is decrypted in place.
    pub fn receive(&mut self, now: Instant, from: SocketAddr, d: &mut [u8]) {
        if matches!(self.state, State::Draining | State::Over) || !self.server && from != self.peer() {
            return;
        }
        if let Some(w) = self.ways.iter_mut().find(|w| w.peer == from) {
            w.got += d.len() as u64;
        }
        if self.state == State::Closing {
            self.heard += 1;
            self.say |= self.heard.is_power_of_two();
            return;
        }
        let end = d.last_chunk::<16>().copied();
        if !self.datagram(now, from, d) && self.is_open() && d.len() >= 21 && end.is_some_and(|e| self.is_reset(&e)) {
            return self.end(now, State::Draining, End::Reset);
        }
        // what came before its keys
        let ready = |c: &Conn| c.spaces[APP].rx.is_some() || c.spaces[HANDSHAKE].rx.is_some() && c.early.iter().any(|e| e.1[0] & LONG != 0);
        if !self.early.is_empty() && self.is_open() && ready(self) {
            for (from, mut d) in std::mem::take(&mut self.early) {
                if self.is_open() {
                    self.datagram(now, from, &mut d);
                }
            }
        }
    }

    /// Of the ids that are in use.
    fn is_reset(&self, end: &[u8; 16]) -> bool {
        self.theirs.iter().filter(|t| self.ways.iter().any(|w| w.cid == t.seq)).filter_map(|t| t.token).fold(false, |a, t| a | same(&t, end))
    }

    /// Whether anything in it was a packet of this connection.
    fn datagram(&mut self, now: Instant, from: SocketAddr, d: &mut [u8]) -> bool {
        // (no change of the way before the handshake is over)
        if !self.complete && from != self.peer() {
            return false;
        }
        let (size, mut any, mut first, mut rest) = (d.len(), false, None, d);
        while !rest.is_empty() && self.is_open() {
            if rest[0] & LONG == 0 {
                let Some(id) = rest.get(1..=CID).and_then(Cid::new).filter(|id| self.is_our_id(id) && first.is_none_or(|f| f == *id)) else { break };
                return self.packet(now, from, size, APP, rest, 1 + CID, id) || any;
            }
            let Some(i) = ids(rest) else { break };
            if i.version != V1 {
                if i.version == 0 {
                    self.on_versions(now, &i);
                }
                break;
            }
            let Some(p) = long(rest) else { break };
            let (kind, pn, end, dcid, scid, plain) = (p.kind, p.pn, p.end, p.dcid, p.scid, p.token.is_empty());
            let known = self.is_our_id(&dcid) && *first.get_or_insert(dcid) == dcid;
            if kind == Kind::Retry {
                if known {
                    self.on_retry(rest);
                }
                break;
            }
            let (this, next) = rest.split_at_mut(end);
            rest = next;
            let small = kind == Kind::Initial && if self.server { size < LEAST } else { !plain };
            let theirs = self.theirs.iter().find(|t| t.seq == 0).is_some_and(|t| t.id == scid) || !self.server && !self.answered;
            if kind == Kind::Early || !known || small || !theirs {
                continue;
            }
            let s = if kind == Kind::Initial { INITIAL } else { HANDSHAKE };
            if self.packet(now, from, size, s, this, pn, dcid) {
                any = true;
            } else {
                continue;
            }
            if !self.server && !self.answered {
                self.answered = true;
                self.theirs[0].id = scid;
            }
            if self.server && s == HANDSHAKE && self.spaces[INITIAL].rx.is_some() {
                // whoever has the keys has got our first packet
                self.ways[self.way].valid = true;
                self.discard(INITIAL);
            }
        }
        any
    }

    fn is_our_id(&self, id: &Cid) -> bool {
        self.ours.iter().any(|o| o.1 == *id) || self.server && !self.confirmed && (*id == self.original || self.retry == Some(*id))
    }

    /// One packet; whether it is one of this connection.
    #[allow(clippy::too_many_arguments)]
    fn packet(&mut self, now: Instant, from: SocketAddr, size: usize, s: usize, d: &mut [u8], at: usize, via: Cid) -> bool {
        let expected = self.spaces[s].seen.last().map_or(0, |r| r.end);
        let Some(rx) = &self.spaces[s].rx else {
            let later = if s == APP { !self.complete } else { s == HANDSHAKE && self.tls.level() == he_tls::Level::Initial };
            if later && self.early.len() < EARLY {
                self.early.push((from, d.to_vec()));
            }
            return false;
        };
        let Some(h) = unmask(d, at, rx, expected) else { return false };
        let (head, body) = d.split_at_mut(h.body);
        let good = match &mut self.update {
            Some(u) if s == APP => {
                if (h.first & PHASE != 0) == (u.rx_phase & 1 == 1) {
                    let good = rx.open(h.pn, head, body);
                    if good {
                        u.rx_from = u.rx_from.min(h.pn);
                    }
                    good
                } else if h.pn < u.rx_from {
                    u.before.as_ref().is_some_and(|(k, _)| k.open(h.pn, head, body))
                } else {
                    let good = u.next.open(h.pn, head, body);
                    if good {
                        self.next_keys(now, h.pn);
                    }
                    good
                }
            }
            _ => rx.open(h.pn, head, body),
        };
        if !good {
            if let Some(u) = &mut self.update {
                u.forged += 1;
                if u.forged >= FORGED {
                    self.fail(now, (code::AEAD_LIMIT, "too many forged packets"));
                }
            }
            return false;
        }
        if self.spaces[s].seen.contains(h.pn) || h.pn < self.spaces[s].floor {
            return true;
        }
        if h.first & if s == APP { 0x18 } else { 0x0c } != 0 {
            self.fail(now, (code::PROTOCOL_VIOLATION, "reserved bits"));
            return true;
        }
        if s == APP {
            self.know_way(now, from, size);
        }
        let body = &body[..body.len() - TAG];
        match self.frames(now, from, s, body, via) {
            Ok(n) => self.took(now, s, h.pn, expected, from, n),
            Err(f) => self.fail(now, f),
        }
        true
    }

    /// The other side has gone on to its next keys, or has followed this one.
    fn next_keys(&mut self, now: Instant, pn: u64) {
        let (space, keep) = (&mut self.spaces[APP], now + 3 * (self.rtt.timeout() + Duration::from_millis(ACK_DELAY)));
        let Some(u) = &mut self.update else { return };
        let next = u.next.next();
        let new = std::mem::replace(&mut u.next, next);
        u.before = space.rx.replace(new).map(|k| (k, keep));
        u.rx_phase += 1;
        u.rx_from = pn;
        if u.tx_phase < u.rx_phase {
            u.follow(space);
        }
        u.not_before = Some(keep);
    }

    /// The packet was good and has been used.
    fn took(&mut self, now: Instant, s: usize, pn: u64, expected: u64, from: SocketAddr, n: Nature) {
        if !self.is_open() {
            return;
        }
        (self.idle_since, self.asked) = (now, false);
        if s == APP && !n.probing && pn >= expected {
            // (it may be gone by what the packet has said)
            if let Some(i) = self.ways.iter().position(|w| w.peer == from).filter(|i| *i != self.way) {
                self.follow(now, i);
            }
        }
        let space = &mut self.spaces[s];
        if space.rx.is_none() {
            return;
        }
        space.seen.insert(pn..pn + 1);
        if space.seen.len() > SEEN {
            space.floor = space.seen.pop_first().map_or(0, |r| r.end);
        }
        if pn >= expected {
            space.highest_at = Some(now);
        }
        space.known = space.known.min(pn);
        if n.eliciting {
            space.owed += 1;
            let at = if s != APP || space.owed >= 2 || pn != expected { now } else { now + Duration::from_millis(ACK_DELAY) };
            space.ack_at = Some(space.ack_at.map_or(at, |t| t.min(at)));
        }
    }

    // ---- ways

    /// The way of an address is remembered from its first packet on.
    fn know_way(&mut self, now: Instant, from: SocketAddr, size: usize) {
        if self.ways.iter().any(|w| w.peer == from) {
            return;
        }
        if self.ways.len() == WAYS {
            let others = || (0..WAYS).filter(|i| *i != self.way);
            let last_good = others().rev().find(|i| self.ways[*i].valid);
            let i = others().find(|i| Some(*i) != last_good).unwrap_or(0);
            self.drop_way(i);
        }
        let mut w = Way::new(from, self.spare_id().unwrap_or(self.ways[self.way].cid), false);
        w.got = size as u64;
        (w.ask_at, w.until) = (Some(now), Some(now + self.way_time()));
        self.ways.push(w);
    }

    /// How long an answer may take on a way that nothing is known of.
    fn way_time(&self) -> Duration {
        3 * self.probe_timeout().max(Duration::from_secs(1))
    }

    pub(crate) fn drop_way(&mut self, i: usize) {
        let w = self.ways.remove(i);
        if self.way > i {
            self.way -= 1;
        }
        self.give_back(w.cid);
    }

    /// The client is somewhere else now (RFC 9000, 9.3).
    fn follow(&mut self, now: Instant, i: usize) {
        let until = Some(now + self.way_time());
        let old = &mut self.ways[self.way];
        let ip = old.peer.ip();
        if old.valid {
            // it may have been someone else who has sent the packet on: the client answers there
            (old.ask_at, old.until) = (Some(now), until);
        }
        self.way = i;
        if self.ways[i].valid {
            self.tidy_ways();
        }
        // (another port is mostly another binding of the same way)
        if self.peer().ip() != ip {
            self.new_trip();
        }
    }

    /// Once the way in use is good, others are kept only while an answer from there may come.
    pub(crate) fn tidy_ways(&mut self) {
        while let Some(i) = (0..self.ways.len()).find(|&i| i != self.way && self.ways[self.way].valid && self.ways[i].until.is_none() && self.ways[i].echo.is_none()) {
            self.drop_way(i);
        }
    }

    fn on_response(&mut self, now: Instant, d: [u8; 8]) {
        let Some((i, full)) = self.ways.iter().enumerate().find_map(|(i, w)| w.asked.iter().find(|a| same(&a.0, &d)).map(|a| (i, a.1))) else { return };
        let w = &mut self.ways[i];
        w.valid = true;
        w.asked.clear();
        if full {
            (w.ask_at, w.until) = (None, None);
        } else {
            // it has the address, but does it carry a datagram of full size?
            w.ask_at = Some(now);
        }
        self.tidy_ways();
    }

    // ---- frames

    fn frames(&mut self, now: Instant, from: SocketAddr, s: usize, mut b: &[u8], via: Cid) -> Result<Nature> {
        if b.is_empty() {
            return violation("a packet without frames");
        }
        let mut n = Nature { eliciting: false, probing: true };
        while !b.is_empty() && self.is_open() {
            let f = read(&mut b)?;
            if s != APP && !f.is_early() {
                return violation("a frame before its time");
            }
            n.eliciting |= f.is_eliciting();
            n.probing &= f.is_probing();
            self.frame(now, from, s, f, via)?;
        }
        Ok(n)
    }

    fn frame(&mut self, now: Instant, from: SocketAddr, s: usize, f: Frame, via: Cid) -> Result<()> {
        let ev = &mut self.events;
        match f {
            Frame::Padding | Frame::Ping | Frame::DataBlocked | Frame::StreamsBlocked => Ok(()),
            Frame::Ack { delay, ranges } => self.on_ack(now, s, delay, &ranges),
            Frame::Crypto { at, data } => self.on_crypto(s, at, data),
            Frame::Stream { id, at, data, fin } => self.streams.on_data(id, at, data, fin, ev),
            Frame::Reset { id, code, size } => self.streams.on_reset(id, code, size, ev),
            Frame::Stop { id, code } => self.streams.on_stop(id, code, ev),
            Frame::MaxStreamData { id, max } => self.streams.on_max_stream(id, max, ev),
            Frame::StreamBlocked { id } => self.streams.on_blocked(id, ev),
            Frame::MaxData(max) => {
                self.streams.on_max(max);
                Ok(())
            }
            Frame::MaxStreams { bidi, max } => {
                self.streams.on_max_streams(bidi, max, ev);
                Ok(())
            }
            Frame::NewId { seq, retire, id, token } => self.on_new_id(seq, retire, id, token),
            Frame::Retire(seq) => self.on_retire(seq, via),
            Frame::Challenge(d) => {
                if let Some(w) = self.ways.iter_mut().find(|w| w.peer == from) {
                    w.echo = Some(d);
                }
                Ok(())
            }
            Frame::Response(d) => {
                self.on_response(now, d);
                Ok(())
            }
            Frame::Close { app, code, reason } => {
                // (enough for people)
                let reason = String::from_utf8_lossy(&reason[..reason.len().min(256)]).into_owned();
                self.end(now, State::Draining, End::There { app, code, reason });
                Ok(())
            }
            Frame::Datagram(d) => {
                if self.lim.datagrams == 0 {
                    return violation("a datagram that is not wanted");
                }
                queue(&mut self.datagrams_in, d.to_vec(), self.lim.datagrams);
                ev.push_back(Event::Datagram);
                Ok(())
            }
            Frame::Token(_) | Frame::Done if self.server => violation("a frame that only servers send"),
            Frame::Token(t) => {
                if t.len() <= 512 {
                    self.token = t.to_vec();
                }
                Ok(())
            }
            Frame::Done => {
                if !self.confirmed {
                    self.confirmed = true;
                    self.discard(HANDSHAKE);
                    self.start_search();
                }
                Ok(())
            }
        }
    }

    fn on_ack(&mut self, now: Instant, s: usize, delay: u64, ranges: &[std::ops::RangeInclusive<u64>]) -> Result<()> {
        let unit = self.peer.as_ref().map_or(ACK_EXPONENT, |p| p.ack_exponent);
        let mut delay = Duration::from_micros(if s == APP { delay.saturating_mul(1 << unit).min(1 << 32) } else { 0 });
        if self.confirmed {
            delay = delay.min(self.their_delay());
        }
        let busy = self.window.busy();
        let acked = self.spaces[s].log.on_ack(now, ranges, delay, &mut self.rtt, &mut self.window, self.trip);
        let Some(acked) = acked else { return violation("an acknowledgement of what was never sent") };
        if acked.is_empty() {
            return Ok(());
        }
        // the first packets of a server do not say that it knows our address
        if self.server || s != INITIAL {
            self.timeouts = 0;
        }
        for k in acked.iter().flat_map(|a| &a.kept) {
            self.arrived(s, k);
        }
        self.find_lost(now, s);
        self.window.arrived(&acked, busy, self.trip);
        Ok(())
    }

    pub(crate) fn find_lost(&mut self, now: Instant, s: usize) {
        let timeout = self.probe_timeout();
        let lost = self.spaces[s].log.find_lost(now, &self.rtt, timeout, &mut self.window, self.trip);
        self.again(s, &lost);
    }

    fn arrived(&mut self, s: usize, k: &Kept) {
        match *k {
            Kept::Ack(top) => self.spaces[s].known = self.spaces[s].known.max(top + 1),
            Kept::Crypto { at, len } => self.spaces[s].crypto_out.ack(at, len),
            Kept::Retire(seq) => self.retiring.retain(|r| r.0 != seq),
            Kept::Mtu(size) => {
                (self.search.out, self.search.tries) = (false, 0);
                if size > self.search.mtu && size <= self.search.top {
                    self.search.mtu = size;
                    self.search.top = self.search.bad.map_or(size, |b| (size + b) / 2);
                    self.window.set_mtu(size);
                }
            }
            _ => self.streams.acked(k, &mut self.events),
        }
    }

    /// What was in packets that got lost goes into others.
    pub(crate) fn again(&mut self, s: usize, lost: &[Sent]) {
        for k in lost.iter().flat_map(|l| &l.kept) {
            match *k {
                Kept::Ack(_) => {}
                Kept::Crypto { at, len } => self.spaces[s].crypto_out.lose(at, len),
                Kept::Done => self.done_due = true,
                Kept::Token => self.token_due = true,
                Kept::NewId(seq) => {
                    if self.ours.iter().any(|o| o.0 == seq) {
                        self.new_ids.insert(seq);
                    }
                }
                Kept::Retire(seq) => self.retiring.iter_mut().filter(|r| r.0 == seq).for_each(|r| r.1 = true),
                Kept::Mtu(size) => {
                    self.search.out = false;
                    self.search.tries += 1;
                    if self.search.tries >= 3 {
                        (self.search.top, self.search.bad, self.search.tries) = ((self.search.mtu + size) / 2, Some(size), 0);
                    }
                }
                _ => self.streams.lost(k),
            }
        }
    }

    // ---- connection ids

    fn on_new_id(&mut self, seq: u64, retire: u64, id: Cid, token: [u8; 16]) -> Result<()> {
        if self.theirs.iter().any(|t| t.id.is_empty()) {
            return violation("an id for a side without ids");
        }
        if let Some(t) = self.theirs.iter().find(|t| t.seq == seq || t.id == id) {
            let equal = t.seq == seq && t.id == id && t.token.is_none_or(|t| t == token);
            return if equal { Ok(()) } else { violation("a connection id given twice") };
        }
        if self.their_seen.contains(seq) {
            return Ok(());
        }
        self.their_seen.insert(seq..seq + 1);
        self.theirs.push(Theirs { seq, id, token: Some(token) });
        self.retire_prior = self.retire_prior.max(retire);
        let prior = self.retire_prior;
        let old: Vec<u64> = self.theirs.iter().map(|t| t.seq).filter(|s| *s < prior).collect();
        self.theirs.retain(|t| t.seq >= prior);
        for i in 0..self.ways.len() {
            if old.contains(&self.ways[i].cid) {
                let Some(new) = self.spare_id().or(self.theirs.first().map(|t| t.seq)) else { return violation("no connection id is left") };
                self.ways[i].cid = new;
            }
        }
        self.retiring.extend(old.into_iter().map(|s| (s, true)));
        if self.theirs.len() as u64 > IDS || self.retiring.len() as u64 > 4 * IDS || self.their_seen.len() > 64 {
            return Err((code::CONNECTION_ID_LIMIT, "too many connection ids"));
        }
        Ok(())
    }

    fn on_retire(&mut self, seq: u64, via: Cid) -> Result<()> {
        if seq >= self.next_id {
            return violation("an id is given back that never was");
        }
        let Some(i) = self.ours.iter().position(|o| o.0 == seq) else { return Ok(()) };
        if self.ours[i].1 == via {
            return violation("an id is given back that is in use");
        }
        let (_, id) = self.ours.remove(i);
        self.new_ids.remove(&seq);
        self.id_news.push((id, false));
        self.issue_ids();
        Ok(())
    }

    // ---- the handshake

    fn on_crypto(&mut self, s: usize, at: u64, data: &[u8]) -> Result<()> {
        let current = space(self.tls.level());
        let c = &mut self.spaces[s].crypto_in;
        let end = at + data.len() as u64;
        if s < current {
            return if end > c.at { violation("handshake bytes after the change of keys") } else { Ok(()) };
        }
        if end > c.at + CRYPTO_MAX || !c.write(at, data) {
            return Err((code::CRYPTO_BUFFER, "too many handshake bytes"));
        }
        loop {
            let s = space(self.tls.level());
            let d = self.spaces[s].crypto_in.ready();
            if d.is_empty() {
                return Ok(());
            }
            let n = d.len();
            let r = self.tls.read(level(s), d);
            self.spaces[s].crypto_in.consume(n);
            self.handshake_events()?;
            r.map_err(|a| (code::CRYPTO + a.0 as u64, "TLS"))?;
            if space(self.tls.level()) > s && !self.spaces[s].crypto_in.is_empty() {
                return violation("handshake bytes after the change of keys");
            }
        }
    }

    pub(crate) fn handshake_events(&mut self) -> Result<()> {
        let mut done = false;
        while let Some(e) = self.tls.next_event() {
            let key = |c: &Conn, secret| Ok(crate::keys::Keys::new(c.tls.info().suite.ok_or((code::INTERNAL, "keys without a cipher"))?, secret));
            match e {
                he_tls::Event::Send(l, d) => self.spaces[space(l)].crypto_out.push(&d),
                he_tls::Event::ReadKey(l, secret) => {
                    let k = key(self, secret)?;
                    if l == he_tls::Level::App {
                        let next = k.next();
                        self.update = Some(Update { next, before: None, rx_phase: 0, tx_phase: 0, rx_from: u64::MAX, tx_from: 0, count: 0, forged: 0, not_before: None });
                    }
                    self.spaces[space(l)].rx = Some(k);
                }
                he_tls::Event::WriteKey(l, secret) => self.spaces[space(l)].tx = Some(key(self, secret)?),
                he_tls::Event::Done => (self.complete, done) = (true, true),
                he_tls::Event::Compat | he_tls::Event::KeyUpdate { .. } => return Err((code::INTERNAL, "not with QUIC")),
            }
        }
        // a client trusts them only when all is proven
        if self.peer.is_none() && (self.server || self.complete) {
            if let Some(q) = self.tls.info().quic.clone() {
                self.on_params(&q)?;
            }
        }
        if done {
            self.on_complete();
        }
        Ok(())
    }

    fn on_params(&mut self, q: &[u8]) -> Result<()> {
        let bad = |why| Err((code::TRANSPORT_PARAMETER, why));
        let Some(p) = Params::read(q, !self.server) else { return bad("transport parameters that can not be read") };
        let scid = self.theirs.iter().find(|t| t.seq == 0).map(|t| t.id);
        if p.scid.is_none() || p.scid != scid || !self.server && (p.original != Some(self.original) || p.retry != self.retry) {
            return bad("other connection ids than in the packets");
        }
        if let Some(t) = self.theirs.iter_mut().find(|t| t.seq == 0) {
            t.token = p.reset_token;
        }
        self.streams.begin(&p);
        self.peer = Some(p);
        self.events.push_back(Event::Ready);
        Ok(())
    }

    fn on_complete(&mut self) {
        self.events.push_back(Event::Connected);
        self.issue_ids();
        if self.server {
            self.confirmed = true;
            self.done_due = true;
            self.token_due = !self.token.is_empty();
            // (the first ids still lead here: a late copy of the first packet shall not look like another client)
            self.discard(HANDSHAKE);
            self.start_search();
        }
    }

    /// The server speaks other versions.
    fn on_versions(&mut self, now: Instant, i: &Ids) {
        let ours = self.ours[0].1;
        let echo = i.dcid == &*ours && i.scid == &*self.original;
        let listed = i.rest.as_chunks::<4>().0.contains(&V1.to_be_bytes());
        let whole = !i.rest.is_empty() && i.rest.len().is_multiple_of(4);
        if whole && !self.server && !self.answered && self.retry.is_none() && echo && !listed {
            self.end(now, State::Over, End::Version);
        }
    }

    /// The server wants to see that this address is ours.
    fn on_retry(&mut self, d: &[u8]) {
        let Some(p) = long(d) else { return };
        let (packet, tag) = d.split_at(d.len() - TAG);
        if self.server || self.answered || self.retry.is_some() || p.token.is_empty() || p.scid == self.original || !same(&retry_tag(&self.original, packet), tag) {
            return;
        }
        (self.retry, self.token) = (Some(p.scid), p.token.to_vec());
        self.theirs[0].id = p.scid;
        self.initial_keys(&p.scid);
        self.spaces[INITIAL].log.clear(&mut self.window, self.trip);
        self.spaces[INITIAL].crypto_out.again();
        self.timeouts = 0;
    }
}
