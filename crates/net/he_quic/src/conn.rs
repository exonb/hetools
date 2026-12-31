//! The state of a connection, its life from handshake to end, and what the application does with it. What comes in is in
//! `receive.rs`, what goes out in `send.rs`.
use crate::buffer::{Incoming, Outgoing};
use crate::keys::Keys;
use crate::params::Params;
use crate::ranges::Ranges;
use crate::recovery::{Log, Rtt, Window};
use crate::streams::Streams;
use crate::types::*;
use he_hash::hmac_sha256;
use he_tls::{Handshake, Level};
use std::collections::{BTreeSet, VecDeque};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(crate) const INITIAL: usize = 0;
pub(crate) const HANDSHAKE: usize = 1;
pub(crate) const APP: usize = 2;
/// how long this side may wait with an acknowledgement, in milliseconds, and the unit it tells the delay in
pub(crate) const ACK_DELAY: u64 = 25;
pub(crate) const ACK_EXPONENT: u32 = 3;
/// connection ids this side holds of the other, and gives to it
pub(crate) const IDS: u64 = 4;
/// ways that are remembered
pub(crate) const WAYS: usize = 4;

pub(crate) fn level(space: usize) -> Level {
    [Level::Initial, Level::Handshake, Level::App][space]
}

pub(crate) fn space(level: Level) -> usize {
    match level {
        Level::Initial => INITIAL,
        Level::Handshake => HANDSHAKE,
        Level::App => APP,
    }
}

/// The token by which this side can end a connection it has forgotten.
pub(crate) fn reset_token(key: &[u8; 32], id: &[u8]) -> [u8; 16] {
    *hmac_sha256(key, id).first_chunk().expect("16 of 32 bytes")
}

/// Packets of one level: its number space.
#[derive(Default)]
pub(crate) struct Space {
    pub rx: Option<Keys>,
    pub tx: Option<Keys>,
    pub crypto_in: Incoming,
    pub crypto_out: Outgoing,
    pub log: Log,
    /// numbers that have come
    pub seen: Ranges,
    /// below, nothing is taken any more
    pub floor: u64,
    /// the other side knows that those below have arrived
    pub known: u64,
    /// when the highest one came
    pub highest_at: Option<Instant>,
    /// packets that want an acknowledgement and have none
    pub owed: u32,
    pub ack_at: Option<Instant>,
    /// packets that go whatever the window says, and that ask for an answer
    pub probes: u32,
    /// packets since the last one that asked for an answer
    pub mute: u32,
}

/// Keys of the data beyond the current ones (RFC 9001, 6).
pub(crate) struct Update {
    pub next: Keys,
    pub before: Option<(Keys, Instant)>,
    pub rx_phase: u64,
    pub tx_phase: u64,
    /// the lowest number received under the current keys
    pub rx_from: u64,
    /// the first number sent under the current keys, how many since
    pub tx_from: u64,
    pub count: u64,
    /// packets that could not be opened, ever
    pub forged: u64,
    /// no update of this side before
    pub not_before: Option<Instant>,
}

/// One way to the other side, named by its address.
pub(crate) struct Way {
    pub peer: SocketAddr,
    /// the id of the other side it is used with
    pub cid: u64,
    pub valid: bool,
    pub got: u64,
    pub sent: u64,
    /// to be echoed there
    pub echo: Option<[u8; 8]>,
    /// what was sent there and is not echoed yet, in a datagram of full size or not
    pub asked: Vec<([u8; 8], bool)>,
    /// when to ask, and until when an answer counts
    pub ask_at: Option<Instant>,
    pub until: Option<Instant>,
}

impl Way {
    pub fn new(peer: SocketAddr, cid: u64, valid: bool) -> Way {
        Way { peer, cid, valid, got: 0, sent: 0, echo: None, asked: Vec::new(), ask_at: None, until: None }
    }

    /// Bytes that may be sent to an address that may not be the one of the other side.
    pub fn budget(&self) -> usize {
        if self.valid { usize::MAX } else { (3 * self.got).saturating_sub(self.sent) as usize }
    }
}

/// An id that the other side has given.
pub(crate) struct Theirs {
    pub seq: u64,
    pub id: Cid,
    pub token: Option<[u8; 16]>,
}

#[derive(PartialEq, Clone, Copy)]
pub(crate) enum State {
    Open,
    /// this side has said that it is over
    Closing,
    /// nothing is sent any more
    Draining,
    Over,
}

/// Which datagram sizes are tried.
pub(crate) struct Search {
    pub mtu: usize,
    /// the next one to try; none above
    pub top: usize,
    /// too large
    pub bad: Option<usize>,
    pub tries: u32,
    pub out: bool,
}

/// How a server knows a client before the first word.
pub(crate) struct Greeting {
    pub peer: SocketAddr,
    /// what the client has sent its first packet to, and this one
    pub original: Cid,
    pub dcid: Cid,
    pub scid: Cid,
    /// it came back with the token of a Retry
    pub retried: bool,
    /// its address is known to be its own
    pub valid: bool,
    /// for later connections
    pub token: Vec<u8>,
}

/// A connection without I/O: [`Conn::receive`] takes datagrams, [`Conn::transmit`] gives them, [`Conn::timer`] says when
/// [`Conn::timeout`] wants to be called, [`Conn::event`] tells what has happened.
pub struct Conn {
    pub(crate) lim: Config,
    pub(crate) server: bool,
    pub(crate) state: State,
    /// when a closing or draining connection is over
    pub(crate) until: Option<Instant>,
    /// what is said at the end; packets heard since; whether to say it now
    pub(crate) last_word: (bool, u64, String),
    pub(crate) heard: u32,
    pub(crate) say: bool,
    pub(crate) tls: Handshake,
    pub(crate) spaces: [Space; 3],
    pub(crate) update: Option<Update>,
    /// the handshake is done, and the other side knows
    pub(crate) complete: bool,
    pub(crate) confirmed: bool,
    pub(crate) done_due: bool,
    pub(crate) token_due: bool,
    /// client: for the first packets; server: for a later connection
    pub(crate) token: Vec<u8>,
    /// packets whose keys are not there yet
    pub(crate) early: Vec<(SocketAddr, Vec<u8>)>,
    pub(crate) reset_key: [u8; 32],
    /// ids of this side, with their numbers, and the next number
    pub(crate) ours: Vec<(u64, Cid)>,
    pub(crate) next_id: u64,
    pub(crate) new_ids: BTreeSet<u64>,
    /// for the endpoint: an id that comes (true) or goes
    pub(crate) id_news: Vec<(Cid, bool)>,
    /// what the first packet of the client was sent to; that of a Retry
    pub(crate) original: Cid,
    pub(crate) retry: Option<Cid>,
    /// client: something of the server was understood
    pub(crate) answered: bool,
    pub(crate) theirs: Vec<Theirs>,
    pub(crate) their_seen: Ranges,
    pub(crate) retire_prior: u64,
    /// ids to be given back; false: said, and not yet acknowledged
    pub(crate) retiring: Vec<(u64, bool)>,
    pub(crate) ways: Vec<Way>,
    /// the one in use
    pub(crate) way: usize,
    /// counts the changes of the way
    pub(crate) trip: u32,
    pub(crate) rtt: Rtt,
    pub(crate) window: Window,
    pub(crate) search: Search,
    /// probe timeouts since something was acknowledged
    pub(crate) timeouts: u32,
    /// the next packet has to wait until then to keep the pace
    pub(crate) paced: Option<Instant>,
    pub(crate) peer: Option<Params>,
    pub(crate) born: Instant,
    /// since when the other side is silent, and whether something was sent since that wants an answer
    pub(crate) idle_since: Instant,
    pub(crate) asked: bool,
    pub(crate) keep_alive: bool,
    pub(crate) streams: Streams,
    pub(crate) datagrams_in: VecDeque<Vec<u8>>,
    pub(crate) datagrams_out: VecDeque<Vec<u8>>,
    pub(crate) events: VecDeque<Event>,
    pub(crate) skip_in: u64,
}

fn params(lim: &Config, scid: Cid) -> Params {
    Params {
        idle: lim.idle.as_millis() as u64,
        udp: 65527,
        data: lim.conn_window,
        stream: [lim.stream_window; 3],
        streams: [lim.bidi, lim.uni],
        ack_exponent: ACK_EXPONENT,
        ack_delay: ACK_DELAY,
        ids: IDS,
        scid: Some(scid),
        datagram: if lim.datagrams > 0 { 65535 } else { 0 },
        ..Params::default()
    }
}

impl Conn {
    #[allow(clippy::too_many_arguments)]
    fn new(lim: Config, server: bool, tls: Handshake, scid: Cid, original: Cid, dcid: Cid, way: Way, reset_key: [u8; 32], now: Instant) -> Conn {
        let mut c = Conn {
            lim,
            server,
            state: State::Open,
            until: None,
            last_word: (false, 0, String::new()),
            heard: 0,
            say: false,
            tls,
            spaces: Default::default(),
            update: None,
            complete: false,
            confirmed: false,
            done_due: false,
            token_due: false,
            token: Vec::new(),
            early: Vec::new(),
            reset_key,
            ours: vec![(0, scid)],
            next_id: 1,
            new_ids: BTreeSet::new(),
            id_news: vec![(scid, true)],
            original,
            retry: None,
            answered: false,
            theirs: vec![Theirs { seq: 0, id: dcid, token: None }],
            their_seen: Ranges::default(),
            retire_prior: 0,
            retiring: Vec::new(),
            ways: vec![way],
            way: 0,
            trip: 0,
            rtt: Rtt::new(),
            window: Window::new(crate::packet::LEAST),
            search: Search { mtu: crate::packet::LEAST, top: 0, bad: None, tries: 0, out: false },
            timeouts: 0,
            paced: None,
            peer: None,
            born: now,
            idle_since: now,
            asked: false,
            keep_alive: false,
            streams: Streams::new(server, lim),
            datagrams_in: VecDeque::new(),
            datagrams_out: VecDeque::new(),
            events: VecDeque::new(),
            skip_in: 50,
        };
        c.their_seen.insert(0..1);
        c
    }

    /// A client's connection to `peer`. `token`: one that this server gave on an earlier connection, or nothing.
    pub fn connect(lim: Config, tls: &he_tls::Client, peer: SocketAddr, token: Vec<u8>, now: Instant) -> Conn {
        Conn::connect_with(lim, tls, peer, token, he_crypt::random(), now)
    }

    pub(crate) fn connect_with(lim: Config, tls: &he_tls::Client, peer: SocketAddr, token: Vec<u8>, reset_key: [u8; 32], now: Instant) -> Conn {
        let (scid, dcid) = (Cid::random(), Cid::random());
        let tls = Handshake::client(tls, Some(params(&lim, scid).write()));
        let mut c = Conn::new(lim, false, tls, scid, dcid, dcid, Way::new(peer, 0, true), reset_key, now);
        c.token = token;
        c.initial_keys(&dcid);
        if let Err(f) = c.handshake_events() {
            c.fail(now, f);
        }
        c
    }

    pub(crate) fn accept(lim: Config, tls: &Arc<he_tls::Server>, g: Greeting, reset_key: [u8; 32], now: Instant) -> Conn {
        let scid = Cid::random();
        let retry = g.retried.then_some(g.dcid);
        let p = Params { original: Some(g.original), retry, reset_token: Some(reset_token(&reset_key, &scid)), ..params(&lim, scid) };
        let tls = Handshake::server(tls, Some(p.write()));
        let mut c = Conn::new(lim, true, tls, scid, g.dcid, g.scid, Way::new(g.peer, 0, g.valid), reset_key, now);
        c.id_news.push((g.dcid, true));
        (c.retry, c.token) = (retry, g.token);
        c.initial_keys(&g.dcid);
        c
    }

    /// Keys of the first packets, from what the client sends them to.
    pub(crate) fn initial_keys(&mut self, dcid: &[u8]) {
        let [client, server] = Keys::initial(dcid);
        let (rx, tx) = if self.server { (client, server) } else { (server, client) };
        (self.spaces[INITIAL].rx, self.spaces[INITIAL].tx) = (Some(rx), Some(tx));
    }

    // ---- the end

    /// Something is wrong: the other side is told, and no more is done.
    pub(crate) fn fail(&mut self, now: Instant, (code, reason): Fault) {
        self.end_here(now, false, code, reason);
    }

    fn end_here(&mut self, now: Instant, app: bool, code: u64, reason: &str) {
        if self.state == State::Open {
            self.last_word = (app, code, reason.to_string());
            self.say = true;
            self.end(now, State::Closing, End::Here { app, code, reason: reason.to_string() });
        }
    }

    pub(crate) fn end(&mut self, now: Instant, state: State, why: End) {
        if self.state == State::Open {
            self.until = Some(now + 3 * self.probe_timeout());
            self.streams.end(state == State::Closing);
            self.datagrams_in.clear();
            self.datagrams_out.clear();
            self.early.clear();
            self.events.push_back(Event::Ended(why));
        }
        self.state = state;
    }

    /// Ends the connection at once with a code of the application; what was not sent yet is not sent.
    pub fn close(&mut self, now: Instant, code: u64, reason: &str) {
        self.end_here(now, true, code, reason);
    }

    /// Nothing will happen any more: it can be dropped.
    pub fn is_over(&self) -> bool {
        self.state == State::Over
    }

    /// Ids have come or gone: [`crate::Endpoint::track`] wants to know.
    pub fn has_news(&self) -> bool {
        !self.id_news.is_empty()
    }

    pub fn is_open(&self) -> bool {
        self.state == State::Open
    }

    // ---- what the application sees

    pub fn event(&mut self) -> Option<Event> {
        self.events.pop_front()
    }

    /// Where the other side is now.
    pub fn peer(&self) -> SocketAddr {
        self.ways[self.way].peer
    }

    pub fn is_connected(&self) -> bool {
        self.complete
    }

    /// What was agreed on in the handshake, proven once [`Event::Connected`] was seen.
    pub fn info(&self) -> &he_tls::Info {
        self.tls.info()
    }

    /// The round trip, smoothed.
    pub fn rtt(&self) -> Duration {
        self.rtt.smooth
    }

    /// The size of the datagrams that are sent, as far as is known that they get through.
    pub fn mtu(&self) -> usize {
        self.search.mtu
    }

    /// Client: what the server gave for the next connection to it.
    pub fn take_token(&mut self) -> Option<Vec<u8>> {
        (!self.server && self.complete && !self.token.is_empty()).then(|| std::mem::take(&mut self.token))
    }

    /// While it is on, the connection does not end by silence as long as the other side is there.
    pub fn keep_alive(&mut self, on: bool) {
        self.keep_alive = on;
    }

    /// Opens a stream, both ways or one. None: not now, [`Event::Streams`] tells when. It lives until [`Conn::release`].
    pub fn open(&mut self, bidi: bool) -> Option<u64> {
        (self.state == State::Open && self.peer.is_some()).then(|| self.streams.open(bidi)).flatten()
    }

    /// How many bytes of the stream [`Conn::write`] would take.
    pub fn room(&mut self, id: u64) -> Result<usize, Broken> {
        self.streams.room(id)
    }

    /// Takes as many bytes as there is room for; if not all, [`Event::Writable`] tells when to go on.
    pub fn write(&mut self, id: u64, d: &[u8]) -> Result<usize, Broken> {
        let n = self.streams.room(id)?.min(d.len());
        if n < d.len() {
            self.streams.await_room(id);
        }
        self.streams.push(id, &d[..n])?;
        Ok(n)
    }

    /// [`Event::Writable`] will tell when half of the buffer is free.
    pub fn await_room(&mut self, id: u64) {
        self.streams.await_room(id);
    }

    /// Takes all, also beyond the buffer: for what is small and has to stay together.
    pub fn push(&mut self, id: u64, d: &[u8]) -> Result<(), Broken> {
        self.streams.push(id, d)
    }

    /// The end of what this side sends.
    pub fn finish(&mut self, id: u64) -> Result<(), Broken> {
        self.streams.finish(id)
    }

    /// Breaks off what this side sends.
    pub fn reset(&mut self, id: u64, code: u64) {
        self.streams.reset(id, code);
    }

    /// Asks the other side to send no more; what still comes is thrown away.
    pub fn stop(&mut self, id: u64, code: u64) {
        self.streams.stop(id, code);
    }

    /// The bytes that are there in order, and whether the end follows them.
    pub fn peek(&self, id: u64) -> Result<(&[u8], bool), Broken> {
        self.streams.peek(id)
    }

    /// `n` of the bytes that [`Conn::peek`] gave are used.
    pub fn consume(&mut self, id: u64, n: usize) {
        self.streams.consume(id, n);
    }

    /// Copies out what is there. None: nothing yet; `Some(0)`: the end.
    pub fn read(&mut self, id: u64, to: &mut [u8]) -> Result<Option<usize>, Broken> {
        let (d, ends) = self.streams.peek(id)?;
        let n = d.len().min(to.len());
        to[..n].copy_from_slice(&d[..n]);
        let some = !d.is_empty() || ends || to.is_empty();
        self.streams.consume(id, n);
        Ok(some.then_some(n))
    }

    /// The application is done with the stream; what is not over is broken off with `code`. What was written before
    /// [`Conn::finish`] still goes.
    pub fn release(&mut self, id: u64, code: u64) {
        self.streams.release(id, code);
    }

    /// 0 to 7, the most urgent first; streams that are `shared` take turns, others go one after the other (RFC 9218).
    pub fn prioritize(&mut self, id: u64, urgency: u8, shared: bool) {
        self.streams.prioritize(id, urgency, shared);
    }

    /// Everything written to the stream, and its end if there is one, has arrived.
    pub fn is_through(&self, id: u64) -> bool {
        self.streams.is_through(id)
    }

    /// The same for all streams.
    pub fn are_through(&self) -> bool {
        self.streams.are_through()
    }

    /// Streams that are not gone yet.
    pub fn streams(&self) -> usize {
        self.streams.len()
    }

    /// The longest datagram that can be sent now; None: the other side takes none.
    pub fn datagram_max(&self) -> Option<usize> {
        let p = self.peer.as_ref().filter(|p| p.datagram > 0)?;
        // the header with a number of 4 bytes and the tag; kind and length of the frame
        let head = 1 + self.their_id(self.ways[self.way].cid).len() + 4 + 16 + 3;
        Some((self.search.mtu - head).min((p.datagram as usize).saturating_sub(3)))
    }

    /// Sends a datagram, which may get lost. If too many wait, the oldest goes.
    pub fn send_datagram(&mut self, d: Vec<u8>) -> Result<(), Refused> {
        if self.state != State::Open {
            return Err(Refused::Gone);
        }
        if d.len() > self.datagram_max().ok_or(Refused::Unwanted)? {
            return Err(Refused::TooLarge);
        }
        queue(&mut self.datagrams_out, d, self.lim.datagrams.max(1 << 16));
        Ok(())
    }

    pub fn recv_datagram(&mut self) -> Option<Vec<u8>> {
        self.datagrams_in.pop_front()
    }

    // ---- small things that several parts need

    pub(crate) fn their_id(&self, seq: u64) -> Cid {
        self.theirs.iter().find(|t| t.seq == seq).or(self.theirs.first()).map(|t| t.id).unwrap_or_default()
    }

    /// Without the backoff, for the data.
    pub(crate) fn probe_timeout(&self) -> Duration {
        self.rtt.timeout() + self.their_delay()
    }

    pub(crate) fn their_delay(&self) -> Duration {
        Duration::from_millis(self.peer.as_ref().map_or(ACK_DELAY, |p| p.ack_delay))
    }

    /// The time of silence after which it is over.
    pub(crate) fn idle_time(&self) -> Duration {
        let theirs = self.peer.as_ref().map(|p| p.idle).filter(|t| *t > 0).map(Duration::from_millis);
        theirs.map_or(self.lim.idle, |t| t.min(self.lim.idle)).max(3 * self.probe_timeout())
    }

    /// The other side goes on to another way, or this one does: what was learned of the old one does not hold.
    pub(crate) fn new_trip(&mut self) {
        self.trip += 1;
        self.rtt = Rtt::new();
        self.window = Window::new(crate::packet::LEAST);
        self.timeouts = 0;
        self.search = Search { mtu: crate::packet::LEAST, top: 0, bad: None, tries: 0, out: false };
        self.start_search();
    }

    pub(crate) fn start_search(&mut self) {
        let most = self.peer.as_ref().map_or(0, |p| p.udp as usize).min(self.lim.mtu);
        self.search.top = most.max(self.search.mtu);
    }

    /// An id of the other side that no way uses.
    pub(crate) fn spare_id(&self) -> Option<u64> {
        self.theirs.iter().map(|t| t.seq).find(|s| self.ways.iter().all(|w| w.cid != *s))
    }

    /// Gives back the ids that no way uses any more; those never used stay.
    pub(crate) fn give_back(&mut self, seq: u64) {
        if self.theirs.len() > 1 && self.ways.iter().all(|w| w.cid != seq) && self.theirs.iter().any(|t| t.seq == seq) {
            self.theirs.retain(|t| t.seq != seq);
            self.retiring.push((seq, true));
        }
    }

    /// Client: its address has changed or will: goes on with another connection id and makes sure that the server hears it.
    /// false: not possible now.
    pub fn migrate(&mut self, now: Instant) -> bool {
        let allowed = !self.server && self.confirmed && self.is_open() && !self.peer.as_ref().is_some_and(|p| p.fixed);
        let Some(id) = self.spare_id().filter(|_| allowed) else { return false };
        let old = std::mem::replace(&mut self.ways[self.way].cid, id);
        self.give_back(old);
        self.new_trip();
        let until = now + 3 * self.probe_timeout();
        let w = &mut self.ways[self.way];
        (w.ask_at, w.until) = (Some(now), Some(until));
        true
    }

    /// Goes on to the next keys now. false: the other side has not followed the last update yet.
    pub fn update_keys(&mut self) -> bool {
        let Some(u) = &mut self.update else { return false };
        let space = &mut self.spaces[APP];
        if !self.confirmed || u.tx_phase != u.rx_phase || space.log.acked.is_none_or(|a| a < u.tx_from) {
            return false;
        }
        u.follow(space);
        true
    }

    /// Gives up a number space with all that belongs to it.
    pub(crate) fn discard(&mut self, s: usize) {
        if self.spaces[s].tx.is_none() && self.spaces[s].rx.is_none() {
            return;
        }
        self.spaces[s].log.clear(&mut self.window, self.trip);
        self.spaces[s] = Space::default();
        self.timeouts = 0;
    }

    /// Ids for the other side, as many as it takes.
    pub(crate) fn issue_ids(&mut self) {
        let most = self.peer.as_ref().map_or(0, |p| p.ids).min(IDS) as usize;
        // (an empty id would mean that ours can not be told apart)
        while self.ours.len() < most {
            let id = Cid::random();
            self.ours.push((self.next_id, id));
            self.new_ids.insert(self.next_id);
            self.id_news.push((id, true));
            self.next_id += 1;
        }
    }
}

impl Update {
    /// The sending keys go one step on.
    pub fn follow(&mut self, s: &mut Space) {
        s.tx = s.tx.take().map(|k| k.next());
        self.tx_phase += 1;
        (self.tx_from, self.count) = (s.log.next, 0);
    }
}

/// Appends `d`; the oldest go if more than `most` bytes wait.
pub(crate) fn queue(q: &mut VecDeque<Vec<u8>>, d: Vec<u8>, most: usize) {
    // (each counts for more than its bytes, so that empty ones are bounded too)
    let mut size = q.iter().map(|x| x.len() + 32).sum::<usize>() + d.len() + 32;
    while size > most {
        let Some(x) = q.pop_front() else { return };
        size -= x.len() + 32;
    }
    q.push_back(d);
}
