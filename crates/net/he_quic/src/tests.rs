#![allow(clippy::needless_range_loop)]
#[path = "../../../algo/he_crypt/src/testing/kept.rs"]
mod kept;
mod drive;
mod hostile;
mod pair;
mod parts;
mod rfc;
mod rules;
mod ways;

use crate::conn::{Conn, APP};
use crate::endpoint::{Endpoint, Route};
use crate::packet::{number_len, put_short, PHASE};
use crate::types::*;
use he_tls::{Client, Identity, Server, SigningKey};
use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

fn hex(s: &str) -> Vec<u8> {
    let s: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    s.chunks(2).map(|x| u8::from_str_radix(std::str::from_utf8(x).unwrap(), 16).unwrap()).collect()
}

/// xorshift: the same numbers in every run
struct Dice(u64);

impl Dice {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545f4914f6cdd1d)
    }

    fn below(&mut self, n: usize) -> usize {
        ((self.next() >> 32) as usize) % n.max(1)
    }

    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| (self.next() >> 56) as u8).collect()
    }
}

fn tls() -> Arc<Server> {
    static ONE: OnceLock<Arc<Server>> = OnceLock::new();
    ONE.get_or_init(|| {
        let identity = Identity::self_signed(SigningKey::new(), &["localhost"], UNIX_EPOCH, Duration::from_secs(1 << 32)).unwrap();
        Arc::new(Server { identity, alpn: vec![b"test".to_vec()] })
    })
    .clone()
}

fn client() -> Client {
    Client { pins: vec![tls().identity.fingerprint()], any: false, roots: vec![], server_name: Some("localhost".into()), alpn: vec![b"test".to_vec()] }
}

fn addr(s: &str) -> SocketAddr {
    s.parse().unwrap()
}

/// How the way between both sides is; percent.
#[derive(Clone, Copy)]
struct Weather {
    lost: usize,
    doubled: usize,
    damaged: usize,
    late: usize,
    /// one way
    delay: Duration,
    /// larger datagrams vanish
    mtu: usize,
}

const FAIR: Weather = Weather { lost: 0, doubled: 0, damaged: 0, late: 0, delay: Duration::from_millis(10), mtu: 1500 };
const FOUL: Weather = Weather { lost: 10, doubled: 5, damaged: 5, late: 10, ..FAIR };

/// A client and a server's endpoint, with a way in between and a time that goes only when nothing is left to do.
struct Pair {
    now: Instant,
    dice: Dice,
    weather: Weather,
    way: BTreeMap<(Instant, u64), (SocketAddr, SocketAddr, Vec<u8>)>,
    count: u64,
    c: Conn,
    /// where the client is
    at: SocketAddr,
    end: Endpoint,
    s: HashMap<u64, Conn>,
    home: SocketAddr,
    /// bytes sent by client and server, datagrams
    sent: [usize; 2],
    datagrams: [usize; 2],
    /// what left the server is kept back
    log: Option<Vec<(SocketAddr, Vec<u8>)>>,
}

impl Pair {
    fn with(lim: [Config; 2], weather: Weather, seed: u64) -> Pair {
        let now = Instant::now();
        let home = addr("10.0.0.1:443");
        let c = Conn::connect(lim[0], &client(), home, Vec::new(), now);
        let end = Endpoint::new(lim[1], Some(tls()), None, now);
        Pair {
            now,
            dice: Dice(seed * 2 + 1),
            weather,
            way: BTreeMap::new(),
            count: 0,
            c,
            at: addr("192.0.2.7:5000"),
            end,
            s: HashMap::new(),
            home,
            sent: [0; 2],
            datagrams: [0; 2],
            log: None,
        }
    }

    fn new(weather: Weather, seed: u64) -> Pair {
        Pair::with([Config::default(); 2], weather, seed)
    }

    /// The only connection of the server.
    fn server(&mut self) -> &mut Conn {
        self.s.values_mut().next().expect("a connection at the server")
    }

    fn post(&mut self, from: SocketAddr, to: SocketAddr, mut d: Vec<u8>) {
        let (w, dice) = (self.weather, &mut self.dice);
        if d.len() > w.mtu || dice.chance(w.lost) {
            return;
        }
        for _ in 0..1 + dice.chance(w.doubled) as usize {
            let late = if dice.chance(w.late) { w.delay * dice.below(300) as u32 / 100 } else { Duration::ZERO };
            if dice.chance(w.damaged) {
                let i = dice.below(d.len());
                d[i] ^= 1 << dice.below(8);
            }
            self.count += 1;
            self.way.insert((self.now + w.delay + late, self.count), (from, to, d.clone()));
        }
    }

    fn flush(&mut self) {
        let mut out = Vec::new();
        while let Some(to) = send(&mut self.c, self.now, &mut out) {
            (self.sent[0], self.datagrams[0]) = (self.sent[0] + out.len(), self.datagrams[0] + 1);
            self.post(self.at, to, out.clone());
        }
        let mut all = Vec::new();
        for (key, s) in &mut self.s {
            while let Some(to) = send(s, self.now, &mut out) {
                all.push((to, out.clone()));
            }
            if s.has_news() {
                self.end.track(*key, s);
            }
        }
        for (to, d) in all {
            self.answer(to, d);
        }
        let end = &mut self.end;
        self.s.retain(|key, s| {
            if s.is_over() {
                end.forget(*key);
            }
            !s.is_over()
        });
    }

    fn answer(&mut self, to: SocketAddr, d: Vec<u8>) {
        (self.sent[1], self.datagrams[1]) = (self.sent[1] + d.len(), self.datagrams[1] + 1);
        match &mut self.log {
            Some(l) => l.push((to, d)),
            None => self.post(self.home, to, d),
        }
    }

    fn deliver(&mut self, from: SocketAddr, to: SocketAddr, mut d: Vec<u8>) {
        if to != self.home {
            if to == self.at {
                self.c.receive(self.now, from, &mut d);
            }
            return;
        }
        let key = match self.end.route(self.now, from, &d) {
            Route::To(key) => key,
            Route::New(key, c) => {
                self.s.insert(key, *c);
                key
            }
            Route::Answer(a) => return self.answer(from, a),
            Route::Nothing => return,
        };
        let s = self.s.get_mut(&key).expect("a connection that is known");
        s.receive(self.now, from, &mut d);
        self.end.track(key, s);
    }

    /// Sends what is there, then lets the time go to what happens next. false: nothing does within `most`.
    fn step(&mut self, most: Instant) -> bool {
        self.flush();
        let timers = self.s.values().chain([&self.c]).filter_map(|c| c.timer(self.now)).min();
        let next = [self.way.keys().next().map(|k| k.0), timers].into_iter().flatten().min();
        let Some(next) = next.filter(|t| *t <= most) else {
            self.now = most;
            return false;
        };
        self.now = self.now.max(next);
        while let Some(e) = self.way.first_entry().filter(|e| e.key().0 <= self.now) {
            let (from, to, d) = e.remove();
            self.deliver(from, to, d);
        }
        self.c.timeout(self.now);
        self.s.values_mut().for_each(|s| s.timeout(self.now));
        true
    }

    /// Goes on until `done`, for so many seconds at most.
    fn run(&mut self, seconds: u64, mut done: impl FnMut(&mut Pair) -> bool) -> bool {
        let most = self.now + Duration::from_secs(seconds);
        loop {
            if done(self) {
                return true;
            }
            if !self.step(most) {
                return done(self);
            }
        }
    }

    fn connected(&mut self) {
        assert!(self.run(20, |p| p.c.confirmed && p.s.values().any(|s| s.is_connected())), "no connection");
    }

    fn rest(&mut self, seconds: u64) {
        self.run(seconds, |_| false);
    }
}

/// The next datagram, which has to respect the window.
fn send(c: &mut Conn, now: Instant, out: &mut Vec<u8>) -> Option<SocketAddr> {
    let (before, probing) = (c.window.flight, c.spaces.iter().any(|s| s.probes > 0));
    let to = c.transmit(now, out)?;
    assert!(out.len() <= 1452, "{}", out.len());
    assert!(c.window.flight <= before || c.window.flight <= c.window.size || probing || !c.confirmed, "more under way than allowed");
    Some(to)
}

/// All events so far.
fn events(c: &mut Conn) -> Vec<Event> {
    std::iter::from_fn(|| c.event()).collect()
}

fn end_of(c: &mut Conn) -> Option<End> {
    events(c).into_iter().find_map(|e| if let Event::Ended(e) = e { Some(e) } else { None })
}

/// A packet of data with any payload, from the one side as if it had meant it.
fn forge(c: &mut Conn, payload: &[u8]) -> Vec<u8> {
    let (mut o, id) = (Vec::new(), c.their_id(0));
    let phase = c.update.as_ref().is_some_and(|u| u.tx_phase & 1 == 1);
    let log = &mut c.spaces[APP].log;
    let draft = put_short(&mut o, &id, phase, log.next, number_len(log.next, log.acked));
    log.next += 1;
    o.extend_from_slice(payload);
    draft.fill(&mut o);
    let end = o.len() + 16;
    o.resize(end, 0);
    draft.seal(&mut o, end, c.spaces[APP].tx.as_ref().unwrap());
    debug_assert_eq!(PHASE, 4);
    o
}
