//! Client and server over a simulated way.
use super::*;

/// Moves `all` through streams, each side sending every body to the other, and compares.
struct Traffic {
    /// per side: what it sends by stream, what it got
    out: [BTreeMap<u64, (Vec<u8>, usize)>; 2],
    got: [BTreeMap<u64, Vec<u8>>; 2],
    ended: [Vec<u64>; 2],
}

impl Traffic {
    fn new() -> Traffic {
        Traffic { out: Default::default(), got: Default::default(), ended: Default::default() }
    }

    fn work(&mut self, i: usize, c: &mut Conn) {
        for e in events(c) {
            match e {
                Event::Opened(id) => drop(self.got[i].entry(id).or_default()),
                Event::Ended(e) => panic!("side {i} ended: {e}"),
                _ => {}
            }
        }
        for (id, (d, at)) in &mut self.out[i] {
            while *at < d.len() {
                match c.write(*id, &d[*at..]).unwrap() {
                    0 => break,
                    n => *at += n,
                }
                if *at == d.len() {
                    c.finish(*id).unwrap();
                }
            }
        }
        let ids: Vec<u64> = self.got[i].keys().copied().filter(|id| !self.ended[i].contains(id)).collect();
        for id in ids {
            let mut b = [0; 5000];
            while let Some(n) = c.read(id, &mut b).unwrap() {
                self.got[i].get_mut(&id).unwrap().extend_from_slice(&b[..n]);
                if n == 0 {
                    self.ended[i].push(id);
                    c.release(id, 0);
                    break;
                }
            }
        }
    }

    fn done(&self) -> bool {
        (0..2).all(|i| self.ended[1 - i].len() == self.out[i].len())
    }

    fn check(&self) {
        for i in 0..2 {
            for (id, (d, _)) in &self.out[i] {
                assert!(self.got[1 - i][id] == *d, "stream {id} of side {i}");
            }
        }
    }
}

/// `n` streams one way from each side.
fn transfer(p: &mut Pair, seconds: u64, n: usize, size: usize) {
    let mut t = Traffic::new();
    for _ in 0..n {
        for i in 0..2 {
            let d = { let k = p.dice.below(size) + 1; p.dice.bytes(k) };
            let c = if i == 0 { &mut p.c } else { p.s.values_mut().next().unwrap() };
            let id = c.open(false).expect("a stream");
            t.out[i].insert(id, (d, 0));
        }
    }
    let good = p.run(seconds, |p| {
        t.work(0, &mut p.c);
        t.work(1, p.s.values_mut().next().unwrap());
        t.done()
    });
    let left: Vec<_> = t.out.iter().map(|o| o.values().map(|x| x.0.len() - x.1).sum::<usize>()).collect();
    assert!(good, "not finished: {left:?} {:?}", t.ended);
    t.check();
    for i in 0..2 {
        let c = if i == 0 { &mut p.c } else { p.s.values_mut().next().unwrap() };
        t.out[i].keys().for_each(|id| c.release(*id, 0));
    }
}

/// How many different ways are tried: more with SEEDS in the environment.
fn seeds(n: u64) -> u64 {
    std::env::var("SEEDS").ok().and_then(|s| s.parse().ok()).unwrap_or(n)
}

#[test]
fn handshake_on_a_good_way() {
    let mut p = Pair::new(FAIR, 1);
    p.connected();
    assert_eq!(p.c.info().alpn.as_deref(), Some(&b"test"[..]));
    let round = p.c.rtt();
    assert!((20..30).contains(&round.as_millis()), "{round:?}");
    p.rest(1);
    // both know that it is confirmed; nothing is left of the first two levels, ids are there, a token too
    let s = p.server();
    assert!(s.confirmed && s.ways[0].valid && s.spaces[0].tx.is_none() && s.spaces[1].tx.is_none() && !s.spaces[2].log.eliciting());
    assert_eq!((s.theirs.len(), p.c.theirs.len()), (4, 4));
    assert!(p.c.spaces[0].tx.is_none() && p.c.spaces[1].tx.is_none());
    assert!(p.c.take_token().is_some_and(|t| !t.is_empty()));
    assert_eq!((p.c.mtu(), p.server().mtu()), (1452, 1452), "the size is found");
    // then it is quiet until the idle time is over
    let quiet = p.datagrams;
    p.rest(25);
    assert_eq!(p.datagrams, quiet);
    p.rest(10);
    assert_eq!(end_of(&mut p.c), Some(End::Silence));
    assert!(p.c.is_over() && p.s.is_empty() && p.end.is_empty());
}

#[test]
fn handshakes_in_all_weathers() {
    for seed in 0..seeds(150) {
        let mut p = Pair::new(Weather { lost: 25, ..FOUL }, seed);
        // (one in many is given up after its time: by the client, or by the server, which the client notices when it hears nothing)
        let good = p.run(60, |p| p.c.confirmed && p.s.values().any(|s| s.is_connected()) || !p.c.is_open());
        assert!(good, "seed {seed} neither made nor given up");
        assert!(p.c.is_open() || p.now - p.c.born >= Duration::from_secs(10), "seed {seed}: {:?}", end_of(&mut p.c));
    }
}

#[test]
fn data_in_all_weathers() {
    for seed in 0..seeds(40) {
        let weather = [FAIR, FOUL, Weather { lost: 3, late: 40, ..FAIR }, Weather { delay: Duration::from_millis(100), ..FOUL }][seed as usize % 4];
        let mut p = Pair::new(weather, 100 + seed);
        p.connected();
        transfer(&mut p, 200, 1 + seed as usize % 12, 60_000);
        transfer(&mut p, 200, 3, 10_000);
        p.rest(10);
        assert_eq!((p.c.streams(), p.server().streams()), (0, 0), "all streams are gone: seed {seed}");
        assert_eq!((p.c.window.flight, p.server().window.flight), (0, 0));
    }
}

#[test]
fn small_windows() {
    let tight = Config { stream_window: 3000, conn_window: 5000, send_buffer: 2000, bidi: 2, uni: 3, ..Config::default() };
    for seed in 0..8 {
        let mut p = Pair::with([tight; 2], if seed % 2 == 0 { FAIR } else { FOUL }, seed);
        p.connected();
        for _ in 0..3 {
            transfer(&mut p, 300, 3, 40_000);
            p.rest(10);
        }
    }
}

/// What the other side allows is used up to the last byte and not beyond it.
#[test]
fn flow_control_stops_and_goes_on() {
    let lim = Config { stream_window: 10_000, conn_window: 15_000, ..Config::default() };
    let mut p = Pair::with([Config::default(), lim], FAIR, 1);
    p.connected();
    let ids: Vec<u64> = (0..2).map(|_| p.c.open(false).unwrap()).collect();
    for id in &ids {
        assert_eq!(p.c.write(*id, &[7; 50_000]), Ok(50_000));
        p.rest(5);
    }
    let s = p.server();
    assert_eq!(ids.iter().map(|id| s.peek(*id).unwrap().0.len()).sum::<usize>(), 15_000);
    assert!(ids.iter().any(|id| s.peek(*id).unwrap().0.len() == 10_000) && s.is_open());
    let n = s.peek(ids[0]).unwrap().0.len();
    s.consume(ids[0], n);
    let m = s.peek(ids[1]).unwrap().0.len();
    s.consume(ids[1], m);
    p.rest(5);
    // (the common window is renewed when half of it is used: once here)
    let s = p.server();
    assert_eq!(ids.iter().map(|id| s.peek(*id).unwrap().0.len()).sum::<usize>(), 10_000);
}

#[test]
fn as_many_streams_as_allowed() {
    let lim = Config { bidi: 3, ..Config::default() };
    let mut p = Pair::with([Config::default(), lim], FAIR, 1);
    p.connected();
    let ids: Vec<u64> = std::iter::from_fn(|| p.c.open(true)).collect();
    assert_eq!(ids, [0, 4, 8]);
    events(&mut p.c);
    for id in &ids {
        p.c.push(*id, b"x").unwrap();
        p.c.finish(*id).unwrap();
    }
    p.rest(1);
    assert!(p.c.open(true).is_none());
    // one more only when the server has let go
    p.server().release(0, 0);
    p.server().release(4, 0);
    p.rest(1);
    p.c.release(0, 0);
    p.c.release(4, 0);
    p.rest(1);
    assert!(events(&mut p.c).contains(&Event::Streams(true)));
    assert_eq!((p.c.open(true), p.c.open(true), p.c.open(true)), (Some(12), Some(16), None));
}

#[test]
fn resets_and_stops() {
    for weather in [FAIR, FOUL] {
        let mut p = Pair::new(weather, 9);
        p.connected();
        let (a, b, c) = (p.c.open(true).unwrap(), p.c.open(true).unwrap(), p.c.open(true).unwrap());
        for id in [a, b, c] {
            p.c.write(id, &[1; 30_000]).unwrap();
        }
        p.rest(3);
        events(&mut p.c);
        events(p.server());
        // the client breaks off one, the server does not want another and the client gives up both ways of the third
        p.c.reset(a, 11);
        p.server().stop(b, 22);
        p.c.release(c, 33);
        p.rest(10);
        let s = p.server();
        assert_eq!(s.peek(a), Err(Broken::Reset(11)));
        assert_eq!(s.peek(c), Err(Broken::Reset(33)));
        assert_eq!(s.room(c), Err(Broken::Stopped(33)));
        assert!(events(s).contains(&Event::Stopped(c, 33)));
        assert!(events(&mut p.c).contains(&Event::Stopped(b, 22)));
        assert_eq!(p.c.write(b, b"x"), Err(Broken::Stopped(22)));
        for id in [a, b, c] {
            p.server().release(id, 0);
            p.c.release(id, 0);
        }
        p.rest(10);
        assert_eq!((p.c.streams(), p.server().streams()), (0, 0));
        // all bytes count as consumed: the window is whole again
        transfer(&mut p, 100, 4, 50_000);
    }
}

#[test]
fn datagrams() {
    let mut p = Pair::new(FAIR, 4);
    p.connected();
    p.rest(1);
    let most = p.c.datagram_max().unwrap();
    assert!((1400..1452).contains(&most));
    assert_eq!(p.c.send_datagram(vec![0; most + 1]), Err(Refused::TooLarge));
    p.c.send_datagram(vec![5; most]).unwrap();
    p.c.send_datagram(vec![]).unwrap();
    p.server().send_datagram(b"back".to_vec()).unwrap();
    p.rest(1);
    assert_eq!(p.c.recv_datagram(), Some(b"back".to_vec()));
    let s = p.server();
    assert_eq!((s.recv_datagram(), s.recv_datagram(), s.recv_datagram()), (Some(vec![5; most]), Some(vec![]), None));
    // nobody takes them: the oldest go, the memory stays
    for i in 0..20_000u32 {
        p.c.send_datagram(i.to_be_bytes().to_vec()).unwrap();
        if i % 50 == 0 {
            p.step(p.now + Duration::from_millis(10));
        }
    }
    p.rest(2);
    let s = p.server();
    assert!(s.datagrams_in.iter().map(|d| d.len() + 32).sum::<usize>() <= 1 << 18);
    assert_eq!(s.datagrams_in.back(), Some(&19_999u32.to_be_bytes().to_vec()));
    // a side that wants none
    let mut p = Pair::with([Config::default(), Config { datagrams: 0, ..Config::default() }], FAIR, 4);
    p.connected();
    assert_eq!((p.c.datagram_max(), p.c.send_datagram(vec![1])), (None, Err(Refused::Unwanted)));
}

#[test]
fn keys_change_all_the_time() {
    for seed in 0..12 {
        let lim = [Config { key_life: 20, ..Config::default() }, Config { key_life: if seed % 2 == 0 { 33 } else { 1 << 22 }, ..Config::default() }];
        let mut p = Pair::with(lim, if seed < 4 { FAIR } else { FOUL }, seed);
        p.connected();
        for _ in 0..4 {
            transfer(&mut p, 300, 4, 200_000);
            p.rest(1);
        }
        let phases = p.c.update.as_ref().unwrap().tx_phase;
        assert!(phases >= 3, "{phases} at seed {seed}");
        let s = p.server().update.as_ref().unwrap();
        assert!(s.rx_phase.abs_diff(phases) <= 1);
    }
    // not twice before the other side has followed
    let mut p = Pair::new(FAIR, 1);
    p.connected();
    p.rest(1);
    assert!(p.c.update_keys() && !p.c.update_keys());
    let id = p.c.open(false).unwrap();
    p.c.push(id, b"x").unwrap();
    p.rest(1);
    assert!(p.c.update_keys());
}

#[test]
fn the_end_reaches_the_other_side() {
    for weather in [FAIR, FOUL] {
        let mut p = Pair::new(weather, 2);
        p.connected();
        let id = p.c.open(true).unwrap();
        p.c.push(id, b"x").unwrap();
        p.rest(2);
        let now = p.now;
        p.server().close(now, 0x77, "enough");
        assert_eq!(end_of(p.server()), Some(End::Here { app: true, code: 0x77, reason: "enough".into() }));
        assert!(p.c.is_open());
        // (whoever is not heard asks, and is told again)
        p.c.push(id, b"more").unwrap();
        assert!(p.run(5, |p| !p.c.is_open()));
        assert_eq!(end_of(&mut p.c), Some(End::There { app: true, code: 0x77, reason: "enough".into() }));
        assert_eq!((p.c.open(true), p.c.write(id, b"y")), (None, Err(Broken::Gone)));
        p.rest(5);
        assert!(p.c.is_over() && p.s.is_empty() && p.end.is_empty());
    }
    // during the handshake
    let mut p = Pair::new(FAIR, 2);
    p.run(1, |p| !p.s.is_empty());
    let now = p.now;
    p.server().close(now, 5, "secret");
    p.rest(1);
    assert_eq!(end_of(&mut p.c), Some(End::There { app: false, code: code::APPLICATION, reason: String::new() }));
}

#[test]
fn a_server_that_is_not_the_right_one() {
    let mut p = Pair::new(FAIR, 2);
    p.c = Conn::connect(Config::default(), &Client { pins: vec![[1; 32]], ..client() }, p.home, Vec::new(), p.now);
    p.rest(1);
    assert!(matches!(end_of(&mut p.c), Some(End::Here { app: false, code: 0x12e, .. })));
    assert_eq!(events(p.server()).last(), Some(&Event::Ended(End::There { app: false, code: 0x12e, reason: "TLS".into() })));
    let mut p = Pair::new(FAIR, 2);
    p.c = Conn::connect(Config::default(), &Client { alpn: vec![b"other".to_vec()], ..client() }, p.home, Vec::new(), p.now);
    p.rest(1);
    assert!(matches!(end_of(&mut p.c), Some(End::There { app: false, code: 0x178, .. })));
}

#[test]
fn kept_alive() {
    let mut p = Pair::new(FAIR, 2);
    p.connected();
    p.server().keep_alive(true);
    p.rest(300);
    assert!(p.c.is_open() && p.server().is_open());
    assert!(p.datagrams[1] < 60, "{:?}", p.datagrams);
    // but not without the other side
    p.weather.lost = 100;
    p.rest(60);
    assert!(p.s.is_empty() && p.c.is_over());
}

#[test]
fn the_urgent_goes_first() {
    let mut p = Pair::new(FAIR, 2);
    p.connected();
    let ids: Vec<u64> = (0..4).map(|_| p.server().open(false).unwrap()).collect();
    // two that share, one after them, one before all; two that do not share
    let s = p.server();
    for (id, u, shared) in [(ids[0], 3, true), (ids[1], 3, true), (ids[2], 5, false), (ids[3], 0, false)] {
        s.prioritize(id, u, shared);
        s.push(id, &[1; 300_000]).unwrap();
        s.finish(id).unwrap();
    }
    let mut order = Vec::new();
    let mut half = None;
    p.run(100, |p| {
        for id in &ids {
            if let Ok((d, ends)) = p.c.peek(*id) {
                let n = d.len();
                if ends && !order.contains(id) {
                    order.push(*id);
                }
                if *id == ids[0] && n + 300_000 >= 450_000 && half.is_none() {
                    half = Some(p.c.peek(ids[1]).map_or(0, |d| d.0.len()));
                }
            }
        }
        order.len() == 4
    });
    assert_eq!((order[0], order[3]), (ids[3], ids[2]));
    assert!(half.is_some_and(|h| h.abs_diff(150_000) < 60_000), "{half:?}");
}

/// Never more at once than ten packets or what goes in two milliseconds.
#[test]
fn a_steady_pace() {
    let mut p = Pair::new(Weather { delay: Duration::from_millis(50), ..FAIR }, 2);
    p.connected();
    p.rest(1);
    let id = p.c.open(false).unwrap();
    p.c.push(id, &[1; 800_000]).unwrap();
    let (mut worst, mut last) = (0, 0);
    p.run(30, |p| {
        worst = worst.max(p.datagrams[0] - last);
        last = p.datagrams[0];
        if let Some(n) = p.server().peek(id).ok().map(|d| d.0.len()) {
            p.server().consume(id, n);
        }
        p.c.is_through(id)
    });
    assert!(p.c.is_through(id) && worst <= 12, "{worst} at once");
}
