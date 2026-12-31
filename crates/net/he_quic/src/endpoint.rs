//! Many connections over one address, without I/O: to which a datagram belongs, who may begin one, and the answers that need no
//! connection (RFC 9000, 5.2, 6, 8.1 and 10.3).
use crate::conn::{reset_token, Conn, Greeting};
use crate::frame::put_close;
use crate::keys::{Keys, TAG};
use crate::packet::*;
use crate::types::*;
use he_crypt::{random, ChaChaPoly};
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// how long the token of a Retry is good, and one for a later connection
const RETRY_LIFE: Duration = Duration::from_secs(15);
const TOKEN_LIFE: Duration = Duration::from_secs(24 * 3600);
/// tokens that are remembered so that each is used once
const USED: usize = 1 << 16;
/// answers without a connection: so many at once, and per second
const BURST: f64 = 200.0;
const PER_SECOND: f64 = 1000.0;

/// What becomes of a datagram.
pub enum Route {
    /// it belongs to this connection
    To(u64),
    /// it begins this one, which has not received it yet
    New(u64, Box<Conn>),
    /// this is to be sent back
    Answer(Vec<u8>),
    Nothing,
}

struct Known {
    peer: SocketAddr,
    ids: Vec<Cid>,
}

pub struct Endpoint {
    lim: Config,
    tls: Option<Arc<he_tls::Server>>,
    ids: HashMap<Cid, u64>,
    conns: HashMap<u64, Known>,
    /// connections of this side as a client, by their server
    mine: HashMap<SocketAddr, u64>,
    /// those whose handshake is not over
    young: HashSet<u64>,
    next: u64,
    reset_key: [u8; 32],
    tokens: Tokens,
    calm: f64,
    at: Instant,
    /// no new connections
    shut: bool,
}

/// Address tokens, which only this endpoint can make and read.
struct Tokens {
    key: ChaChaPoly,
    born: Instant,
    used: [HashSet<[u8; 12]>; 2],
}

const RETRY: u8 = 0;
const LATER: u8 = 1;

impl Tokens {
    /// kind, nonce, sealed: milliseconds, address, for a Retry its port and the first id that the client has sent to; tag
    fn make(&self, now: Instant, kind: u8, peer: SocketAddr, original: &[u8]) -> Vec<u8> {
        let nonce: [u8; 12] = random();
        let mut data = (now.saturating_duration_since(self.born).as_millis() as u64).to_be_bytes().to_vec();
        data.extend(place(kind, peer));
        data.extend_from_slice(original);
        let tag = self.key.seal(&nonce, &[kind], &mut data);
        [&[kind][..], &nonce, &data, &tag].concat()
    }

    /// The bytes behind the address, if the token is good for it now.
    fn read(&mut self, now: Instant, kind: u8, peer: SocketAddr, token: &[u8]) -> Option<Vec<u8>> {
        let (nonce, rest) = token.strip_prefix(&[kind])?.split_first_chunk::<12>()?;
        let (data, tag) = rest.split_last_chunk::<16>()?;
        let mut data = data.to_vec();
        if !self.key.open(nonce, &[kind], &mut data, tag) {
            return None;
        }
        let (at, rest) = data.split_first_chunk::<8>()?;
        let made = self.born + Duration::from_millis(u64::from_be_bytes(*at));
        let life = if kind == RETRY { RETRY_LIFE } else { TOKEN_LIFE };
        let rest = rest.strip_prefix(&place(kind, peer)[..])?.to_vec();
        if now.saturating_duration_since(made) > life || self.used.iter().any(|u| u.contains(nonce)) {
            return None;
        }
        if kind == LATER {
            if self.used[0].len() >= USED {
                self.used.swap(0, 1);
                self.used[0].clear();
            }
            self.used[0].insert(*nonce);
        }
        Some(rest)
    }
}

/// The address as it is in a token; the port only if the token comes back at once.
fn place(kind: u8, peer: SocketAddr) -> Vec<u8> {
    let mut o = match peer.ip() {
        IpAddr::V4(a) => a.to_ipv6_mapped().octets(),
        IpAddr::V6(a) => a.octets(),
    }
    .to_vec();
    if kind == RETRY {
        o.extend(peer.port().to_be_bytes());
    }
    o
}

impl Endpoint {
    /// `tls`: to be a server; without it only connections of [`Endpoint::connect`]. `reset_key`: a secret that stays the same when
    /// the program starts again lets clients of the earlier run know at once that their connections are gone; else random.
    pub fn new(lim: Config, tls: Option<Arc<he_tls::Server>>, reset_key: Option<[u8; 32]>, now: Instant) -> Endpoint {
        Endpoint {
            lim,
            tls,
            ids: HashMap::new(),
            conns: HashMap::new(),
            mine: HashMap::new(),
            young: HashSet::new(),
            next: 0,
            reset_key: reset_key.unwrap_or_else(random),
            tokens: Tokens { key: ChaChaPoly::new(&random()), born: now, used: Default::default() },
            calm: BURST,
            at: now,
            shut: false,
        }
    }

    /// New clients are refused from now on.
    pub fn shut(&mut self) {
        self.shut = true;
    }

    /// Connections there are.
    pub fn len(&self) -> usize {
        self.conns.len()
    }

    pub fn is_empty(&self) -> bool {
        self.conns.is_empty()
    }

    fn add(&mut self, peer: SocketAddr, c: &mut Conn) -> u64 {
        let key = self.next;
        self.next += 1;
        self.conns.insert(key, Known { peer, ids: Vec::new() });
        self.young.insert(key);
        self.track(key, c);
        key
    }

    pub fn connect(&mut self, tls: &he_tls::Client, peer: SocketAddr, token: Vec<u8>, now: Instant) -> (u64, Box<Conn>) {
        let mut c = Box::new(Conn::connect_with(self.lim, tls, peer, token, self.reset_key, now));
        let key = self.add(peer, &mut c);
        self.mine.insert(peer, key);
        (key, c)
    }

    /// Learns the ids of a connection; to be called after it has received something, before the next datagram.
    pub fn track(&mut self, key: u64, c: &mut Conn) {
        let Some(k) = self.conns.get_mut(&key) else { return };
        for (id, comes) in c.id_news.drain(..) {
            if comes {
                self.ids.insert(id, key);
                k.ids.push(id);
            } else {
                self.ids.remove(&id);
                k.ids.retain(|x| *x != id);
            }
        }
        if c.is_connected() || !c.is_open() {
            self.young.remove(&key);
        }
    }

    /// The connection is over.
    pub fn forget(&mut self, key: u64) {
        if let Some(k) = self.conns.remove(&key) {
            for id in &k.ids {
                self.ids.remove(id);
            }
            if self.mine.get(&k.peer) == Some(&key) {
                self.mine.remove(&k.peer);
            }
        }
        self.young.remove(&key);
    }

    /// An answer without a connection costs one of a bounded number.
    fn answer(&mut self, now: Instant, a: Vec<u8>) -> Route {
        self.calm = (self.calm + now.saturating_duration_since(self.at).as_secs_f64() * PER_SECOND).min(BURST);
        self.at = now;
        if self.calm < 1.0 {
            return Route::Nothing;
        }
        self.calm -= 1.0;
        Route::Answer(a)
    }

    /// Where a datagram goes; the caller hands it over.
    pub fn route(&mut self, now: Instant, from: SocketAddr, d: &[u8]) -> Route {
        let Some(&first) = d.first() else { return Route::Nothing };
        if first & LONG == 0 {
            let id = d.get(1..=CID).and_then(Cid::new);
            if let Some(&key) = id.and_then(|id| self.ids.get(&id)) {
                return Route::To(key);
            }
            return self.unknown(now, from, id, d);
        }
        let Some(i) = ids(d) else { return Route::Nothing };
        if let Some(&key) = Cid::new(i.dcid).and_then(|id| self.ids.get(&id)) {
            return Route::To(key);
        }
        if self.tls.is_none() || d.len() < LEAST || i.version == 0 {
            return Route::Nothing;
        }
        if i.version != V1 {
            let a = negotiation(&i, random::<1>()[0] & 0x3f);
            return self.answer(now, a);
        }
        match long(d) {
            Some(p) if p.kind == Kind::Initial && p.dcid.len() >= 8 => self.greet(now, from, d, &p),
            _ => Route::Nothing,
        }
    }

    /// Not of any connection: it may be told to a client that the server has forgotten one, or tell so itself.
    fn unknown(&mut self, now: Instant, from: SocketAddr, id: Option<Cid>, d: &[u8]) -> Route {
        if let Some(&key) = self.mine.get(&from) {
            return Route::To(key);
        }
        let Some(id) = id.filter(|_| self.tls.is_some() && d.len() > 21 + 1) else { return Route::Nothing };
        // always shorter than what it answers, so that two sides can not go on for ever
        let noise: [u8; 32] = random();
        let mut a = noise[..(d.len() - 1).min(43) - 16].to_vec();
        a[0] = a[0] & 0x3f | 0x40;
        a.extend(reset_token(&self.reset_key, &id));
        self.answer(now, a)
    }

    /// The first packet of a client.
    fn greet(&mut self, now: Instant, from: SocketAddr, d: &[u8], p: &Long) -> Route {
        let Some(tls) = self.tls.clone() else { return Route::Nothing };
        let keys = Keys::initial(&p.dcid);
        // whoever has not made a proper packet costs no memory
        let mut copy = d[..p.end].to_vec();
        let good = unmask(&mut copy, p.pn, &keys[0], 0).is_some_and(|h| {
            let (head, body) = copy.split_at_mut(h.body);
            keys[0].open(h.pn, head, body)
        });
        if !good {
            return Route::Nothing;
        }
        let refusal = |code| refuse(p, &keys[1], code);
        let mut g = Greeting { peer: from, original: p.dcid, dcid: p.dcid, scid: p.scid, retried: false, valid: false, token: Vec::new() };
        match p.token.first() {
            Some(&RETRY) => match self.tokens.read(now, RETRY, from, p.token).as_deref().and_then(split_id) {
                // (the id of the Retry is in the token too: what the client sends to must be what it was told)
                Some((original, retry)) if *retry == *p.dcid => {
                    let Some(original) = Cid::new(original) else { return Route::Nothing };
                    (g.original, g.retried, g.valid) = (original, true, true);
                }
                _ => return self.answer(now, refusal(code::INVALID_TOKEN)),
            },
            Some(&LATER) => g.valid = self.tokens.read(now, LATER, from, p.token).is_some(),
            _ => {}
        }
        if self.shut || self.conns.len() >= self.lim.connections {
            return self.answer(now, refusal(code::REFUSED));
        }
        if !g.valid && self.young.len() >= self.lim.handshakes {
            let scid = Cid::random();
            let both = [&[p.dcid.len() as u8][..], &p.dcid, &scid].concat();
            let token = self.tokens.make(now, RETRY, from, &both);
            return self.answer(now, retry(&p.scid, &scid, &token, &p.dcid));
        }
        g.token = self.tokens.make(now, LATER, from, &[]);
        let mut c = Box::new(Conn::accept(self.lim, &tls, g, self.reset_key, now));
        Route::New(self.add(from, &mut c), c)
    }
}

fn split_id(b: &[u8]) -> Option<(&[u8], &[u8])> {
    let (n, rest) = b.split_first()?;
    rest.split_at_checked(*n as usize)
}

/// A packet that ends a connection which has not begun.
fn refuse(p: &Long, keys: &Keys, code: u64) -> Vec<u8> {
    let mut o = Vec::new();
    let draft = put_long(&mut o, Kind::Initial, &p.scid, &p.dcid, &[], 0, 2);
    put_close(&mut o, false, code, "");
    draft.fill(&mut o);
    let end = o.len() + TAG;
    o.resize(end, 0);
    draft.seal(&mut o, end, keys);
    o
}
