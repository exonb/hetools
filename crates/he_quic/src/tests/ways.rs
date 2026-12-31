//! Addresses: how much an unknown one gets, Retry, tokens, migration, sizes of datagrams.
use super::*;
use crate::packet::*;

/// The server sends no more than three times what it got before the address is known to be good.
#[test]
fn no_amplifier() {
    let mut p = Pair::new(FAIR, 1);
    p.log = Some(Vec::new());
    p.rest(9);
    let got = p.sent[0];
    assert!(p.sent[1] > 0 && p.sent[1] <= 3 * got, "{:?}", p.sent);
    // a client that says something once and is never heard again
    let mut p = Pair::new(FAIR, 1);
    p.log = Some(Vec::new());
    p.flush();
    let first = p.sent[0];
    p.c = Conn::connect(Config::default(), &client(), addr("10.9.9.9:1"), Vec::new(), p.now);
    p.at = addr("10.9.9.8:1");
    p.rest(60);
    assert!(p.sent[1] > 1200 && p.sent[1] <= 3 * first, "{:?} for {first}", p.sent);
    assert!(p.s.is_empty() && p.end.is_empty(), "it is forgotten");
}

#[test]
fn retry_proves_the_address() {
    let lim = Config { handshakes: 0, ..Config::default() };
    for (seed, weather) in [(1, FAIR), (2, FOUL), (3, FOUL), (4, FOUL)] {
        let mut p = Pair::with([Config::default(), lim], weather, seed);
        p.flush();
        p.connected();
        assert!(p.c.retry.is_some() && p.s.len() == 1);
        // the token for later makes a second one unnecessary
        assert!(p.run(5, |p| p.c.token.len() > 20 && p.c.is_connected()));
        let token = p.c.take_token().unwrap();
        let old = p.s.len();
        p.at.set_port(5001);
        for again in 0..2 {
            p.c = Conn::connect(Config::default(), &client(), p.home, token.clone(), p.now);
            assert!(p.run(20, |p| p.c.confirmed));
            // but only once
            assert_eq!(p.c.retry.is_some(), again == 1, "seed {seed}");
        }
        assert!(p.s.len() >= old);
    }
}

#[test]
fn tokens_that_are_not_good() {
    let lim = Config { handshakes: 0, ..Config::default() };
    let first = |token: &dyn Fn(Vec<u8>) -> Vec<u8>, at: Option<SocketAddr>, wait: u64| {
        let mut p = Pair::with([Config::default(), lim], FAIR, 1);
        assert!(p.run(5, |p| p.c.retry.is_some()));
        p.c.token = token(std::mem::take(&mut p.c.token));
        p.at = at.unwrap_or(p.at);
        p.now += Duration::from_secs(wait);
        p.rest(1);
        (end_of(&mut p.c), p.s.len())
    };
    assert_eq!(first(&|t| t, None, 0), (None, 1));
    let bad = Some(End::There { app: false, code: code::INVALID_TOKEN, reason: String::new() });
    let damaged = |mut t: Vec<u8>| {
        let n = t.len() / 2;
        t[n] ^= 1;
        t
    };
    assert_eq!(first(&damaged, None, 0), (bad.clone(), 0));
    assert_eq!(first(&|t| t, Some(addr("192.0.2.7:5001")), 0), (bad.clone(), 0), "another port");
    assert_eq!(first(&|t| t, Some(addr("192.0.2.8:5000")), 0), (bad, 0), "another address");
    // (too late for the token, and for the client)
    assert_eq!(first(&|t| t, None, 20).1, 0);
}

#[test]
fn a_retry_of_somebody_else() {
    let mut p = Pair::new(FAIR, 1);
    let mut o = Vec::new();
    p.c.transmit(p.now, &mut o);
    let (dcid, scid) = (p.c.original, p.c.ours[0].1);
    let home = p.home;
    let take = |p: &mut Pair, mut d: Vec<u8>| {
        p.c.receive(p.now, home, &mut d);
        p.c.retry.is_some()
    };
    let good = retry(&scid, &[1; 8], b"t", &dcid);
    let mut bad = good.clone();
    *bad.last_mut().unwrap() ^= 1;
    assert!(!take(&mut p, bad));
    assert!(!take(&mut p, retry(&scid, &dcid, b"t", &dcid)), "the same id");
    assert!(!take(&mut p, retry(&scid, &[1; 8], b"", &dcid)), "no token");
    assert!(take(&mut p, good));
    take(&mut p, retry(&scid, &[2; 8], b"u", &dcid));
    assert_eq!(p.c.token, b"t", "only the first one counts");
}

#[test]
fn full_house() {
    let mut p = Pair::with([Config::default(), Config { connections: 1, ..Config::default() }], FAIR, 1);
    p.connected();
    p.at.set_port(5001);
    p.c = Conn::connect(Config::default(), &client(), p.home, Vec::new(), p.now);
    p.rest(1);
    assert_eq!(end_of(&mut p.c), Some(End::There { app: false, code: code::REFUSED, reason: String::new() }));
    assert_eq!(p.s.len(), 1);
}

#[test]
fn other_versions() {
    let mut p = Pair::new(FAIR, 1);
    let mut o = Vec::new();
    p.c.transmit(p.now, &mut o);
    o[1..5].copy_from_slice(&[0xfa, 0xce, 0xb0, 0x0c]);
    let Route::Answer(mut a) = p.end.route(p.now, p.at, &o) else { panic!("no answer") };
    let i = ids(&a).unwrap();
    assert_eq!((i.version, i.dcid, i.scid), (0, &*p.c.ours[0].1, &*p.c.original));
    assert!(i.rest.chunks(4).any(|v| v == [0, 0, 0, 1]) && a.len() < o.len());
    assert!(matches!(p.end.route(p.now, p.at, &o[..1199]), Route::Nothing), "too small to answer");
    // it names version 1: somebody is lying, and the client goes on
    p.c.receive(p.now, p.home, &mut a.clone());
    assert!(p.c.is_open());
    let n = a.len();
    a[n - 8..].copy_from_slice(&[0, 0, 0, 2, 0, 0, 0, 3]);
    p.c.receive(p.now, p.home, &mut a);
    assert_eq!(end_of(&mut p.c), Some(End::Version));
}

#[test]
fn a_server_without_memory() {
    let mut p = Pair::new(FAIR, 1);
    let key = [9; 32];
    p.end = Endpoint::new(Config::default(), Some(tls()), Some(key), p.now);
    p.connected();
    p.rest(1);
    p.s.clear();
    p.end = Endpoint::new(Config::default(), Some(tls()), Some(key), p.now);
    let id = p.c.open(false).unwrap();
    p.c.push(id, &[1; 100]).unwrap();
    p.rest(1);
    assert_eq!(end_of(&mut p.c), Some(End::Reset));
    // answers to noise become shorter and end
    let mut d = vec![0x41; 60];
    let mut n = 0;
    while let Route::Answer(a) = p.end.route(p.now, p.at, &d) {
        assert!(a.len() < d.len());
        (d, n) = (a, n + 1);
    }
    assert!((10..40).contains(&n));
    // and there are not more than so many
    let many = (0..5000).filter(|_| matches!(p.end.route(p.now, p.at, &[0x41; 60]), Route::Answer(_))).count();
    assert!(many <= 200, "{many}");
}

/// A stream that goes on while the client moves.
fn moving(p: &mut Pair, mut change: impl FnMut(&mut Pair, usize)) {
    let id = p.c.open(true).unwrap();
    let data = p.dice.bytes(400_000);
    let (mut at, mut got, mut back) = (0, Vec::new(), 0);
    p.c.push(id, &data).unwrap();
    p.c.finish(id).unwrap();
    let mut next = 0;
    let good = p.run(120, |p| {
        if got.len() > next * 100_000 {
            next += 1;
            change(p, next);
        }
        let s = p.s.values_mut().next().expect("the server's side");
        let mut b = [0; 4000];
        while let Ok(Some(n @ 1..)) = s.read(id, &mut b) {
            got.extend_from_slice(&b[..n]);
        }
        if s.peek(id).is_ok_and(|d| d.1) && at == 0 {
            at = 1;
            s.push(id, &data).unwrap();
            s.finish(id).unwrap();
        }
        while let Ok(Some(n @ 1..)) = p.c.read(id, &mut b) {
            assert_eq!(b[..n], data[back..back + n]);
            back += n;
        }
        back == data.len()
    });
    assert!(good && got == data, "{} there, {back} back", got.len());
}

#[test]
fn another_port_and_another_address() {
    for (seed, weather) in [(1, FAIR), (2, FOUL), (3, FOUL)] {
        for ip in [false, true] {
            let mut p = Pair::new(weather, seed);
            p.connected();
            moving(&mut p, |p, n| if ip { p.at = addr(&format!("192.0.2.{}:5000", 10 + n)) } else { p.at.set_port(6000 + n as u16) });
            p.rest(10);
            let at = p.at;
            let s = p.server();
            assert!(s.peer() == at && s.ways[s.way].valid && s.ways.len() == 1, "seed {seed}");
        }
    }
}

#[test]
fn a_client_that_moves_on_purpose() {
    let mut p = Pair::new(FAIR, 1);
    assert!(!p.c.migrate(p.now), "not before the handshake is over");
    p.connected();
    p.rest(1);
    let before = p.c.their_id(p.c.ways[0].cid);
    moving(&mut p, |p, n| {
        assert!(p.c.migrate(p.now));
        p.at = addr(&format!("198.51.100.{n}:7000"));
    });
    p.rest(5);
    assert_ne!(p.c.their_id(p.c.ways[0].cid), before, "another id on another way");
    assert!(p.c.theirs.iter().all(|t| t.id != before) && p.c.theirs.len() == 4, "old ids are replaced");
}

/// Somebody on the way copies packets and sends them on from an address of its own, faster than the original.
#[test]
fn a_false_move() {
    let mut p = Pair::new(FAIR, 1);
    p.connected();
    p.rest(1);
    let (at, home) = (p.at, p.home);
    let id = p.c.open(false).unwrap();
    p.c.push(id, &[1; 100]).unwrap();
    let mut o = Vec::new();
    p.c.transmit(p.now, &mut o);
    let thief = addr("203.0.113.5:9");
    p.deliver(thief, home, o);
    assert_eq!(p.server().peer(), thief);
    // little goes there, and without an answer the server is back at the client's
    let id = p.server().open(false).unwrap();
    p.server().push(id, &[2; 300_000]).unwrap();
    let mut stolen = 0;
    let good = p.run(20, |p| {
        stolen += p.way.values().filter(|w| w.1 == thief).map(|w| w.2.len()).sum::<usize>();
        p.way.retain(|_, w| w.1 != thief);
        p.c.is_open() && p.server().is_through(id)
    });
    assert!(good && p.server().peer() == at, "{:?}", p.server().peer());
    assert!(stolen < 5000, "{stolen}");
    p.rest(10);
    assert_eq!(p.server().ways.len(), 1);
}

#[test]
fn narrow_ways() {
    for (mtu, want) in [(1500, 1452..=1452), (1452, 1452..=1452), (1300, 1280..=1300), (1200, 1200..=1200)] {
        let mut p = Pair::new(Weather { mtu, ..FAIR }, 1);
        p.connected();
        p.rest(60);
        let got = p.c.mtu();
        assert!(want.contains(&got), "{got} of {mtu}");
    }
    // a way that becomes narrower
    let mut p = Pair::new(FAIR, 1);
    p.connected();
    p.rest(1);
    assert_eq!(p.c.mtu(), 1452);
    p.weather.mtu = 1250;
    moving(&mut p, |_, _| {});
    assert_eq!(p.c.mtu(), 1200);
}
