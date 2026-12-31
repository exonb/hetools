//! What goes out: packets out of what is due, and the timers.
use crate::coding::put;
use crate::conn::*;
use crate::frame::*;
use crate::keys::TAG;
use crate::packet::*;
use crate::recovery::Sent;
use crate::types::*;
use he_tls::Suite;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

/// packets that may go without asking for an answer
const MUTE: u32 = 32;
/// less than this is not worth a further packet in a datagram
const SCRAP: usize = 64;
/// what one AES key may protect (RFC 9001, 6.6)
const KEY_MOST: u64 = 1 << 23;
/// a jump in size that is worth a probe
const STEP: usize = 20;

struct Written {
    space: usize,
    draft: Draft,
    end: usize,
    eliciting: bool,
    kept: Vec<Kept>,
}

impl Conn {
    /// The next datagram, into `out`, and where it goes; None: nothing now. To be called until it gives None, after everything
    /// else that is done with the connection.
    pub fn transmit(&mut self, now: Instant, out: &mut Vec<u8>) -> Option<SocketAddr> {
        out.clear();
        match self.state {
            State::Draining | State::Over => return None,
            State::Closing => return self.farewell(out),
            State::Open => {}
        }
        self.renew_keys(now);
        if !self.is_open() {
            return self.farewell(out);
        }
        let ask = |w: &Way| w.ask_at.is_some_and(|t| t <= now);
        if self.confirmed {
            let able = |i: usize| self.ways[i].budget() >= SCRAP && (i != self.way || self.server && self.has_window());
            if let Some(i) = (0..self.ways.len()).find(|&i| (self.ways[i].echo.is_some() || ask(&self.ways[i])) && able(i)) {
                return self.touch(now, i, out);
            }
        }
        self.gather(now, out).then(|| self.peer())
    }

    /// A key is used up long before it is worn out.
    fn renew_keys(&mut self, now: Instant) {
        let (count, rested) = self.update.as_ref().map_or((0, true), |u| (u.count, u.not_before.is_none_or(|t| t <= now)));
        if count >= self.lim.key_life && rested {
            self.update_keys();
        }
        let aes = self.spaces[APP].tx.as_ref().is_some_and(|k| k.suite == Suite::Aes128Gcm);
        if aes && count >= KEY_MOST {
            self.fail(now, (code::AEAD_LIMIT, "no new keys"));
        }
    }

    // ---- packets

    /// The number of the next packet of a space; now and then one is left out.
    fn number(&mut self, s: usize) -> (u64, usize) {
        let log = &mut self.spaces[s].log;
        if s == APP {
            self.skip_in -= 1;
            if self.skip_in == 0 {
                self.skip_in = 200 + u16::from_le_bytes(he_crypt::random()) as u64 % 1000;
                log.skipped = Some(log.next);
                log.next += 1;
            }
        }
        (log.next, number_len(log.next, log.acked))
    }

    fn begin(&mut self, s: usize, cid: u64, out: &mut Vec<u8>) -> Draft {
        let (pn, len) = self.number(s);
        let dcid = self.their_id(cid);
        if s == APP {
            return put_short(out, &dcid, self.update.as_ref().is_some_and(|u| u.tx_phase & 1 == 1), pn, len);
        }
        let kind = if s == INITIAL { Kind::Initial } else { Kind::Handshake };
        let token = if self.server { &[][..] } else { &self.token };
        let scid = self.ours.first().map(|o| o.1).unwrap_or_default();
        put_long(out, kind, &dcid, &scid, token, pn, len)
    }

    /// Seals what was written, and remembers it.
    fn dispatch(&mut self, now: Instant, all: Vec<Written>, out: &mut [u8], padded: bool, way: usize) {
        self.ways[way].sent += out.len() as u64;
        for w in all {
            let s = w.space;
            let Some(keys) = &self.spaces[s].tx else { continue };
            w.draft.seal(out, w.end, keys);
            let len = w.end - w.draft.start;
            let space = &mut self.spaces[s];
            space.log.next = w.draft.pn + 1;
            let counted = w.eliciting || padded;
            let mark = if counted && way == self.way { self.window.sent(now, len) } else { self.window.mark(now) };
            space.mute = if w.eliciting { 0 } else { space.mute + 1 };
            if w.eliciting {
                space.log.last = Some(now);
                space.probes = space.probes.saturating_sub(1);
                if !self.asked {
                    (self.idle_since, self.asked) = (now, true);
                }
            }
            // what goes another way is not followed
            if way == self.way && (counted || !w.kept.is_empty()) {
                space.log.sent.insert(w.draft.pn, Sent { at: now, len, eliciting: w.eliciting, counted, way: self.trip, mark, kept: w.kept });
            }
            if let Some(u) = self.update.as_mut().filter(|_| s == APP) {
                u.count += 1;
            }
            if s == HANDSHAKE && !self.server {
                self.discard(INITIAL);
            }
        }
    }

    /// An echo or a question to one of the ways, by itself and in a datagram of full size.
    fn touch(&mut self, now: Instant, i: usize, out: &mut Vec<u8>) -> Option<SocketAddr> {
        let room = self.ways[i].budget().min(LEAST);
        let draft = self.begin(APP, self.ways[i].cid, out);
        let again = self.probe_timeout().max(Duration::from_millis(100));
        let w = &mut self.ways[i];
        if let Some(d) = w.echo.take() {
            put(out, RESPONSE);
            out.extend(d);
        }
        if w.ask_at.is_some_and(|t| t <= now) {
            let d = he_crypt::random();
            put(out, CHALLENGE);
            out.extend(d);
            w.asked.push((d, room == LEAST));
            if w.asked.len() > 4 {
                w.asked.remove(0);
            }
            w.ask_at = Some(now + again);
        }
        let peer = w.peer;
        out.resize(room.max(out.len() + TAG), 0);
        let written = Written { space: APP, draft, end: out.len(), eliciting: true, kept: Vec::new() };
        self.dispatch(now, vec![written], out, true, i);
        self.tidy_ways();
        Some(peer)
    }

    /// A datagram on the way in use, with a packet of every level that has something to say.
    fn gather(&mut self, now: Instant, out: &mut Vec<u8>) -> bool {
        self.paced = None;
        let budget = self.ways[self.way].budget();
        let most = budget.min(self.search.mtu);
        let mut all: Vec<Written> = Vec::new();
        for s in [INITIAL, HANDSHAKE, APP] {
            if self.spaces[s].tx.is_none() || most < out.len() + SCRAP {
                continue;
            }
            if let Some(w) = self.packet_out(now, s, most, out) {
                all.push(w);
            }
        }
        if all.is_empty() {
            return self.probe_size(now, out);
        }
        // the way has to carry datagrams of full size from the beginning (RFC 9000, 14.1)
        let full = all.iter().any(|w| w.space == INITIAL && (w.eliciting || !self.server)) || self.is_asking(now, &all);
        let padded = full && out.len() < LEAST.min(most);
        if padded {
            out.resize(LEAST.min(most), 0);
            let end = out.len();
            all.last_mut().expect("one at least").end = end;
        }
        self.dispatch(now, all, out, padded, self.way);
        true
    }

    /// Client: a question about its own way is among the frames.
    fn is_asking(&self, now: Instant, all: &[Written]) -> bool {
        !self.server && all.iter().any(|w| w.space == APP) && self.ways[self.way].asked.last().is_some() && self.ways[self.way].ask_at.is_some_and(|t| t > now)
    }

    fn packet_out(&mut self, now: Instant, s: usize, most: usize, out: &mut Vec<u8>) -> Option<Written> {
        let start = out.len();
        let space = &self.spaces[s];
        let want_ack = space.ack_at.is_some_and(|t| t <= now);
        let probing = space.probes > 0;
        let wants = probing || self.has_work(now, s);
        if !wants && s == APP {
            self.window.idle();
        }
        if !want_ack && !wants {
            return None;
        }
        let may = wants && (probing || self.may_send(now, most));
        if !want_ack && !may {
            return None;
        }
        let draft = self.begin(s, self.ways[self.way].cid, out);
        // up to here, then comes the tag
        let end = most - TAG;
        if out.len() + 24 > end {
            out.truncate(start);
            return None;
        }
        let mut kept = Vec::new();
        self.put_ack(now, s, out, end, &mut kept);
        let before = out.len();
        if may {
            self.put_frames(now, s, out, end, &mut kept);
        }
        let mut eliciting = out.len() > before;
        if !eliciting && (probing || !kept.is_empty() && self.spaces[s].mute >= MUTE && self.has_window()) {
            put(out, 1);
            eliciting = true;
        }
        if !eliciting && kept.is_empty() {
            // what is there does not fit any more
            out.truncate(start);
            return None;
        }
        draft.fill(out);
        out.resize(out.len() + TAG, 0);
        Some(Written { space: s, draft, end: out.len(), eliciting, kept })
    }

    fn has_window(&self) -> bool {
        self.window.flight + LEAST as u64 <= self.window.size
    }

    /// Whether the window and the pace allow a datagram.
    fn may_send(&mut self, now: Instant, len: usize) -> bool {
        if !self.window.fits(len) {
            return false;
        }
        match self.window.pace(now, len, &self.rtt) {
            Ok(()) => true,
            Err(t) => {
                self.paced = Some(t);
                false
            }
        }
    }

    fn has_work(&self, now: Instant, s: usize) -> bool {
        let crypto = self.spaces[s].crypto_out.next(u64::MAX).is_some();
        crypto
            || s == APP
                && (self.done_due
                    || self.token_due
                    || !self.new_ids.is_empty()
                    || self.retiring.iter().any(|r| r.1)
                    || !self.datagrams_out.is_empty()
                    || !self.server && (self.ways[self.way].echo.is_some() || self.ways[self.way].ask_at.is_some_and(|t| t <= now))
                    || self.streams.has_work())
    }

    fn put_ack(&mut self, now: Instant, s: usize, out: &mut Vec<u8>, end: usize, kept: &mut Vec<Kept>) {
        let space = &mut self.spaces[s];
        if space.owed == 0 {
            return;
        }
        let Some(top) = space.seen.last().map(|r| r.end - 1) else { return };
        let delay = space.highest_at.map_or(0, |t| now.saturating_duration_since(t).as_micros() as u64) >> ACK_EXPONENT;
        let known = space.known;
        // (some space stays for the rest, however torn the ranges are)
        put_ack(out, delay, space.seen.iter().rev().take_while(|r| r.end > known), (end - out.len()) / 2);
        (space.owed, space.ack_at) = (0, None);
        kept.push(Kept::Ack(top));
    }

    fn put_frames(&mut self, now: Instant, s: usize, out: &mut Vec<u8>, end: usize, kept: &mut Vec<Kept>) {
        while let Some((at, len)) = self.spaces[s].crypto_out.next(u64::MAX) {
            let head = 4 + crate::coding::len(at);
            let n = len.min(end.saturating_sub(out.len() + head));
            if n < len.min(16) {
                break;
            }
            put_crypto(out, at, self.spaces[s].crypto_out.slice(at, n));
            self.spaces[s].crypto_out.took(at, n);
            kept.push(Kept::Crypto { at, len: n });
        }
        if s != APP {
            return;
        }
        let fits = |out: &Vec<u8>, n: usize| out.len() + n <= end;
        if self.done_due && fits(out, 1) {
            self.done_due = false;
            put(out, DONE);
            kept.push(Kept::Done);
        }
        self.put_own_questions(now, out, end);
        while let Some(&seq) = self.new_ids.first().filter(|_| fits(out, 60)) {
            self.new_ids.pop_first();
            if let Some((_, id)) = self.ours.iter().find(|o| o.0 == seq) {
                put_all(out, &[NEW_ID, seq, 0]);
                put_sized(out, id);
                out.extend(reset_token(&self.reset_key, id));
                kept.push(Kept::NewId(seq));
            }
        }
        for r in self.retiring.iter_mut().filter(|r| r.1) {
            if out.len() + 10 <= end {
                r.1 = false;
                put_all(out, &[RETIRE, r.0]);
                kept.push(Kept::Retire(r.0));
            }
        }
        if self.token_due && fits(out, self.token.len() + 3) {
            self.token_due = false;
            put(out, TOKEN);
            put_sized(out, &self.token);
            kept.push(Kept::Token);
        }
        self.streams.write_control(out, end, kept);
        while let Some(d) = self.datagrams_out.front() {
            if d.len() > self.datagram_max().unwrap_or(0) {
                // the way has become narrower
                self.datagrams_out.pop_front();
                continue;
            }
            if !fits(out, d.len() + 3) {
                break;
            }
            put(out, DATAGRAM + 1);
            put_sized(out, d);
            self.datagrams_out.pop_front();
        }
        self.streams.write_data(out, end, kept);
    }

    /// Client: answers and questions about the way go with everything else.
    fn put_own_questions(&mut self, now: Instant, out: &mut Vec<u8>, end: usize) {
        let again = self.probe_timeout();
        let w = &mut self.ways[self.way];
        if self.server || out.len() + 18 > end {
            return;
        }
        if let Some(d) = w.echo.take() {
            put(out, RESPONSE);
            out.extend(d);
        }
        if w.ask_at.is_some_and(|t| t <= now) {
            let d = he_crypt::random();
            put(out, CHALLENGE);
            out.extend(d);
            w.asked.push((d, true));
            if w.asked.len() > 4 {
                w.asked.remove(0);
            }
            w.ask_at = Some(now + again);
        }
    }

    /// Tries a larger datagram when there is nothing else to do for the moment.
    fn probe_size(&mut self, now: Instant, out: &mut Vec<u8>) -> bool {
        let (size, room) = (self.search.top, self.window.size.saturating_sub(self.window.flight));
        if !self.confirmed || self.search.out || size < self.search.mtu + STEP || !self.ways[self.way].valid || room < size as u64 || self.paced.is_some() {
            return false;
        }
        self.search.out = true;
        let draft = self.begin(APP, self.ways[self.way].cid, out);
        put(out, 1);
        out.resize(size, 0);
        let kept = vec![Kept::Mtu(size)];
        self.dispatch(now, vec![Written { space: APP, draft, end: size, eliciting: true, kept }], out, true, self.way);
        true
    }

    /// The last word, in packets of all levels that the other side may be able to read (RFC 9000, 10.2.3).
    fn farewell(&mut self, out: &mut Vec<u8>) -> Option<SocketAddr> {
        if !std::mem::take(&mut self.say) {
            return None;
        }
        let most = self.ways[self.way].budget().min(LEAST);
        let (app, code, reason) = std::mem::take(&mut self.last_word);
        let short: String = reason.char_indices().take_while(|c| c.0 < 100).map(|c| c.1).collect();
        let mut all = Vec::new();
        for s in 0..3 {
            if self.spaces[s].tx.is_none() || s < APP && self.confirmed || out.len() + 300 > most {
                continue;
            }
            let draft = self.begin(s, self.ways[self.way].cid, out);
            if app && s < APP {
                put_close(out, false, code::APPLICATION, "");
            } else {
                put_close(out, app, code, &short);
            }
            draft.fill(out);
            out.resize(out.len() + TAG, 0);
            all.push((s, draft, out.len()));
        }
        self.last_word = (app, code, reason);
        if !self.server && all.iter().any(|a| a.0 == INITIAL) {
            out.resize(LEAST, 0);
            all.last_mut()?.2 = LEAST;
        }
        for (s, draft, end) in &all {
            draft.seal(out, *end, self.spaces[*s].tx.as_ref()?);
            self.spaces[*s].log.next = draft.pn + 1;
        }
        self.ways[self.way].sent += out.len() as u64;
        (!all.is_empty()).then(|| self.peer())
    }

    // ---- time

    /// The probe timeout that comes first, and its space. None: nothing is on its way that wants an answer.
    fn probe_at(&self, now: Instant) -> Option<(Instant, usize)> {
        // a server that may not send can not probe either
        if self.ways[self.way].budget() < SCRAP {
            return None;
        }
        let back = 1u32 << self.timeouts.min(16);
        let mut first: Option<(Instant, usize)> = None;
        for s in 0..3 {
            let log = &self.spaces[s].log;
            if s == APP && !self.confirmed || !log.eliciting() {
                continue;
            }
            let delay = if s == APP { self.their_delay() } else { Duration::ZERO };
            let at = log.last? + (self.rtt.timeout() + delay) * back;
            if first.is_none_or(|f| at < f.0) {
                first = Some((at, s));
            }
        }
        if first.is_none() && !self.server && !self.confirmed {
            // the server may be waiting for more bytes of ours before it may answer
            let s = if self.spaces[HANDSHAKE].tx.is_some() { HANDSHAKE } else { INITIAL };
            let since = self.spaces[s].log.last.or(self.spaces[INITIAL].log.last).unwrap_or(now);
            first = Some((since.max(self.idle_since) + self.rtt.timeout() * back, s));
        }
        first
    }

    /// When [`Conn::timeout`] is to be called; it changes with everything that is done with the connection.
    pub fn timer(&self, now: Instant) -> Option<Instant> {
        match self.state {
            State::Over => return None,
            State::Closing | State::Draining => return self.until,
            State::Open => {}
        }
        let losses = self.spaces.iter().filter_map(|s| s.log.loss_at).min();
        let probe = if losses.is_none() { self.probe_at(now).map(|p| p.0) } else { None };
        let idle = self.idle_since + self.idle_time();
        let able = |w: &Way| w.budget() >= SCRAP;
        let all = [
            losses,
            probe,
            Some(idle),
            (!self.complete).then(|| self.born + self.lim.handshake),
            (self.keep_alive && self.complete && !self.asked).then(|| self.idle_since + self.idle_time() / 2),
            self.paced,
            self.spaces.iter().filter(|s| s.tx.is_some() && able(&self.ways[self.way])).filter_map(|s| s.ack_at).min(),
            // (a question on the way in use that is due has only to wait for the window)
            self.ways.iter().enumerate().filter(|(i, w)| able(w) && self.confirmed && (*i != self.way || self.server && self.has_window() || w.ask_at > Some(now))).filter_map(|(_, w)| w.ask_at).min(),
            self.ways.iter().filter_map(|w| w.until).min(),
        ];
        all.into_iter().flatten().min()
    }

    /// Does what the time asks for; [`Conn::transmit`] comes after it. Too early or too often does no harm.
    pub fn timeout(&mut self, now: Instant) {
        if self.until.is_some_and(|t| t <= now) && !self.is_open() {
            self.state = State::Over;
        }
        if !self.is_open() {
            return;
        }
        if self.idle_since + self.idle_time() <= now || !self.complete && self.born + self.lim.handshake <= now {
            return self.end(now, State::Over, End::Silence);
        }
        if let Some(u) = &mut self.update {
            u.before = u.before.take().filter(|b| b.1 > now);
        }
        self.ways_timeout(now);
        if !self.is_open() {
            return;
        }
        if self.spaces.iter().any(|s| s.log.loss_at.is_some()) {
            for s in 0..3 {
                if self.spaces[s].log.loss_at.is_some_and(|t| t <= now) {
                    self.find_lost(now, s);
                }
            }
        } else if let Some((_, s)) = self.probe_at(now).filter(|p| p.0 <= now) {
            self.probe(s);
        }
        if self.keep_alive && self.complete && !self.asked && self.idle_since + self.idle_time() / 2 <= now {
            self.spaces[APP].probes = self.spaces[APP].probes.max(1);
        }
    }

    /// Nothing was acknowledged for long: asks again, with what has waited longest.
    fn probe(&mut self, first: usize) {
        self.timeouts += 1;
        if self.timeouts >= 3 && self.search.mtu > LEAST {
            // perhaps the way does not carry large datagrams any more
            (self.search.mtu, self.search.top) = (LEAST, 0);
        }
        for s in first..3 {
            let log = &self.spaces[s].log;
            if s != first && (s == APP || !log.eliciting()) || self.spaces[s].tx.is_none() {
                continue;
            }
            let waiting = log.sent.values().filter(|l| l.eliciting && !l.kept.is_empty()).take(2);
            let again: Vec<Sent> = waiting
                .map(|l| Sent { kept: l.kept.iter().copied().filter(|k| !matches!(k, Kept::Mtu(_))).collect(), ..*l })
                .collect();
            self.again(s, &again);
            self.spaces[s].probes = if s == first && self.spaces[s].log.sent.len() > 1 { 2 } else { 1 };
        }
    }

    fn ways_timeout(&mut self, now: Instant) {
        while let Some(i) = self.ways.iter().position(|w| w.until.is_some_and(|t| t <= now)) {
            let w = &mut self.ways[i];
            if self.server && i != self.way {
                self.drop_way(i);
            } else if !self.server || w.valid {
                (w.until, w.ask_at) = (None, None);
            } else {
                // nobody has answered there: back to where the client was last
                let Some(good) = self.ways.iter().rposition(|w| w.valid) else { return self.end(now, State::Over, End::Silence) };
                let far = self.ways[good].peer.ip() != self.ways[i].peer.ip();
                self.way = good;
                self.drop_way(i);
                if far {
                    self.new_trip();
                }
            }
        }
        self.tidy_ways();
    }
}
