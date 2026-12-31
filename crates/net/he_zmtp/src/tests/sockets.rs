//! Sockets against each other, and against raw connections that misbehave.
use super::*;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use std::sync::Mutex;
use std::time::Instant;

fn new(k: Kind) -> Socket {
    Socket::new(k, quick()).unwrap()
}

fn with(k: Kind, f: impl FnOnce(&mut Setup)) -> Socket {
    let mut s = quick();
    f(&mut s);
    Socket::new(k, s).unwrap()
}

fn until(what: &str, f: impl Fn() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < LONG.unwrap(), "{what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn texts(m: &Message) -> Vec<String> {
    m.iter().map(|p| String::from_utf8_lossy(p).into()).collect()
}

/// A new endpoint of each family.
fn places() -> [String; 2] {
    static N: AtomicU32 = AtomicU32::new(0);
    let p = std::env::temp_dir().join(format!("zmtp_{}_{}", std::process::id(), N.fetch_add(1, SeqCst)));
    ["tcp://127.0.0.1:*".into(), format!("ipc://{}", p.display())]
}

const TCP: &str = "tcp://127.0.0.1:*";

/// The bytes of a peer that has said hello.
fn raw(at: &str, kind: &str) -> TcpStream {
    let mut t = TcpStream::connect(at.strip_prefix("tcp://").unwrap()).unwrap();
    let mut g = vec![0u8; 64];
    (g[0], g[9], g[10], g[11]) = (0xff, 0x7f, 3, 1);
    g[12..16].copy_from_slice(b"NULL");
    let n = kind.len() as u8;
    g.extend([4, 22 + n, 5]);
    g.extend(b"READY\x0bSocket-Type\0\0\0");
    g.push(n);
    g.extend(kind.as_bytes());
    t.write_all(&g).unwrap();
    t.set_read_timeout(LONG).unwrap();
    t
}

#[test]
fn request_and_reply() {
    for at in places() {
        let (a, b, c) = (new(Kind::Rep), new(Kind::Rep), new(Kind::Req));
        c.connect(&a.bind(&at).unwrap()).unwrap();
        c.connect(&b.bind(&places()[1]).unwrap()).unwrap();
        until("both are there", || c.peers() == 2);
        assert_eq!(c.recv(LONG), Err(Fail::Turn));
        assert_eq!(a.send("x", LONG), Err(Fail::Turn));
        let mut asked = [0, 0];
        for i in 0..20 {
            let big = vec![i as u8; i * 10_000];
            c.send([Part::from("q"), Part::default(), big.clone().into()], LONG).unwrap();
            assert_eq!(c.send("again", LONG), Err(Fail::Turn));
            let got = Mutex::new(None);
            until("one of them is asked", || {
                *got.lock().unwrap() = [&a, &b].into_iter().find_map(|r| r.recv(ms(1)).ok().map(|m| (r, m)));
                got.lock().unwrap().is_some()
            });
            let (r, m) = got.into_inner().unwrap().unwrap();
            asked[std::ptr::eq(r, &b) as usize] += 1;
            assert_eq!(m, [Part::from("q"), Part::default(), big.into()].into());
            assert_eq!(r.recv(LONG), Err(Fail::Turn));
            r.send(["r", ""], LONG).unwrap();
            assert_eq!(c.recv(LONG).unwrap(), ["r", ""].into());
        }
        assert_eq!(asked, [10, 10]);
    }
}

/// Behind a ROUTER and a DEALER, the usual broker: envelopes of any depth come back as they went.
#[test]
fn through_a_broker() {
    let (front, back, rep) = (new(Kind::Router), new(Kind::Dealer), new(Kind::Rep));
    let at = front.bind(TCP).unwrap();
    rep.connect(&back.bind(TCP).unwrap()).unwrap();
    let reqs: Vec<Socket> = (0..5).map(|_| new(Kind::Req)).collect();
    for (i, r) in reqs.iter().enumerate() {
        r.connect(&at).unwrap();
        r.send(format!("{i}"), LONG).unwrap();
    }
    for _ in &reqs {
        let m = front.recv(LONG).unwrap();
        assert_eq!((m.len(), m[0].len(), m[0][0], m[1].len()), (3, 5, 0, 0), "a name of ours, the delimiter, the question");
        back.send(m, LONG).unwrap();
        let q = rep.recv(LONG).unwrap();
        assert_eq!(q.len(), 1);
        rep.send(format!("answer {}", texts(&q)[0]), LONG).unwrap();
        front.send(back.recv(LONG).unwrap(), LONG).unwrap();
    }
    for (i, r) in reqs.iter().enumerate() {
        assert_eq!(r.recv(LONG).unwrap(), format!("answer {i}").into());
    }
    // questions without a delimiter, or with nothing after it, are no questions
    for bad in [vec!["a"], vec!["a", "b"], vec![""], vec!["a", ""]] {
        back.send(bad.into_iter().map(Part::from).collect::<Message>(), LONG).unwrap();
    }
    back.send(["a", "b", "", "", "c"], LONG).unwrap();
    assert_eq!(rep.recv(LONG).unwrap(), ["", "c"].into());
    rep.send("d", LONG).unwrap();
    assert_eq!(back.recv(LONG).unwrap(), ["a", "b", "", "d"].into());
}

#[test]
fn names_at_a_router() {
    let r = with(Kind::Router, |s| s.mandatory = true);
    let at = r.bind(TCP).unwrap();
    let ann = |k| {
        let s = with(k, |s| s.identity = b"ann".to_vec());
        s.connect(&at).unwrap();
        s
    };
    assert_eq!(r.send(["ann", "x"], LONG), Err(Fail::Nobody));
    assert_eq!(r.send(["ann"], LONG), Err(Fail::Empty));
    let a = ann(Kind::Dealer);
    a.send("hello", LONG).unwrap();
    assert_eq!(r.recv(LONG).unwrap(), ["ann", "hello"].into());
    r.send(["ann", "", "x"], LONG).unwrap();
    assert_eq!(a.recv(LONG).unwrap(), ["", "x"].into());
    // a second one of this name waits until the first is gone
    let b = ann(Kind::Dealer);
    b.send("second", LONG).unwrap();
    assert_eq!(r.recv(ms(100)), Err(Fail::Late));
    drop(a);
    assert_eq!(r.recv(LONG).unwrap(), ["ann", "second"].into());

    // with `handover` it takes the name at once
    let r = with(Kind::Router, |s| s.handover = true);
    let at = r.bind(TCP).unwrap();
    let ann = || {
        let s = with(Kind::Router, |s| s.identity = b"ann".to_vec());
        s.connect(&at).unwrap();
        s
    };
    let a = ann();
    until("a", || a.peers() == 1);
    a.leave("nowhere");
    let hub = r.recv(ms(0));
    assert_eq!(hub, Err(Fail::Late));
    let b = with(Kind::Dealer, |s| s.identity = b"ann".to_vec());
    b.connect(&at).unwrap();
    until("b", || {
        r.send(["ann", "x"], LONG).unwrap();
        b.recv(ms(20)).is_ok()
    });
    // without `mandatory`, what has no address is dropped and counted
    let n = r.dropped();
    r.send(["bob", "x"], LONG).unwrap();
    assert_eq!(r.dropped(), n + 1);
}

/// REQ: when the one that was asked is gone, the user is told and can ask again; a late answer is never taken for another's.
#[test]
fn questions_are_lost_or_taken_back() {
    let router = new(Kind::Router);
    let at = router.bind(TCP).unwrap();
    let c = new(Kind::Req);
    assert_eq!(c.send("nobody there", ms(20)), Err(Fail::Late));
    c.connect(&at).unwrap();
    c.send("1", LONG).unwrap();
    let q = router.recv(LONG).unwrap();
    assert_eq!(c.recv(ms(20)), Err(Fail::Late));
    c.abandon();
    c.send("2", LONG).unwrap();
    router.send([q[0].clone(), "".into(), "late".into()], LONG).unwrap();
    let q = router.recv(LONG).unwrap();
    assert_eq!(q[2], "2");
    // answers that are none, then a good one
    for a in [vec!["no delimiter"], vec![""], vec!["", "good"]] {
        let m: Message = std::iter::once(q[0].clone()).chain(a.into_iter().map(Part::from)).collect();
        router.send(m, LONG).unwrap();
    }
    assert_eq!(c.recv(LONG).unwrap(), "good".into());
    c.send("3", LONG).unwrap();
    assert_eq!(router.recv(LONG).unwrap()[2], "3");
    drop(router);
    assert_eq!(c.recv(LONG), Err(Fail::Lost));
    assert_eq!(c.recv(LONG), Err(Fail::Turn));
    let rep = new(Kind::Rep);
    until("the port is free again", || rep.bind(&at).is_ok());
    c.send("4", LONG).unwrap();
    assert_eq!(rep.recv(LONG).unwrap(), "4".into());
}

#[test]
fn publish_and_subscribe() {
    for at in places() {
        let (p, s, t) = (new(Kind::Pub), new(Kind::Sub), new(Kind::Sub));
        let at = p.bind(&at).unwrap();
        for s in [&s, &t] {
            s.subscribe("sync").unwrap();
            s.connect(&at).unwrap();
        }
        assert_eq!(s.send("x", LONG), Err(Fail::Kind));
        assert_eq!(p.recv(LONG), Err(Fail::Kind));
        let sync = |s: &Socket, w: &str| {
            until("the subscription is known", || {
                p.send(w, LONG).unwrap();
                s.recv(ms(10)).is_ok()
            });
            while s.recv(ms(20)).is_ok() {}
        };
        // before and after connecting, also twice
        s.subscribe("a").unwrap();
        s.subscribe("a").unwrap();
        s.subscribe("ab").unwrap();
        s.subscribe("sync2").unwrap();
        sync(&s, "sync2");
        sync(&t, "sync");
        while s.recv(ms(20)).is_ok() {}
        let say = |all: &[&str]| all.iter().for_each(|x| p.send([*x, "body"], LONG).unwrap());
        say(&["b", "a", "abc", "", "A", "sync"]);
        assert_eq!(s.recv(LONG).unwrap(), ["a", "body"].into());
        assert_eq!(s.recv(LONG).unwrap(), ["abc", "body"].into());
        assert_eq!(s.recv(LONG).unwrap(), ["sync", "body"].into());
        assert_eq!(t.recv(LONG).unwrap(), ["sync", "body"].into());
        assert_eq!(t.recv(ms(20)), Err(Fail::Late));
        // two of "a" need two to undo
        assert_eq!(s.unsubscribe("a"), Ok(true));
        s.subscribe("sync3").unwrap();
        sync(&s, "sync3");
        say(&["a1"]);
        assert_eq!(s.recv(LONG).unwrap()[0], "a1");
        assert_eq!((s.unsubscribe("a"), s.unsubscribe("a")), (Ok(true), Ok(false)));
        s.subscribe("sync4").unwrap();
        sync(&s, "sync4");
        say(&["a1", "ab1"]);
        assert_eq!(s.recv(LONG).unwrap()[0], "ab1");
        // everything
        t.subscribe("").unwrap();
        sync(&t, "zzz");
        say(&[""]);
        assert_eq!(t.recv(LONG).unwrap(), ["", "body"].into());
    }
}

/// XPUB hears of the first and the last who want something, also when the last one just goes; XSUB says it by messages.
#[test]
fn xpub_and_xsub() {
    let xpub = new(Kind::XPub);
    let at = xpub.bind(TCP).unwrap();
    let (a, b) = (new(Kind::XSub), new(Kind::Sub));
    a.connect(&at).unwrap();
    a.send(b"\x01news".to_vec(), LONG).unwrap();
    assert_eq!(xpub.recv(LONG).unwrap(), b"\x01news".to_vec().into());
    b.subscribe("news").unwrap();
    b.subscribe("own").unwrap();
    b.connect(&at).unwrap();
    assert_eq!(xpub.recv(LONG).unwrap(), b"\x01own".to_vec().into(), "news is nothing new");
    xpub.send("news 1", LONG).unwrap();
    assert_eq!((a.recv(LONG).unwrap(), b.recv(LONG).unwrap()), ("news 1".into(), "news 1".into()));
    // a message of the user's goes up as it is
    a.send(["up", "there"], LONG).unwrap();
    assert_eq!(xpub.recv(LONG).unwrap(), ["up", "there"].into());
    a.send(b"\x00news".to_vec(), LONG).unwrap();
    assert_eq!(xpub.recv(ms(30)), Err(Fail::Late), "b still wants it");
    drop(b);
    assert_eq!(xpub.recv(LONG).unwrap(), b"\x00news".to_vec().into());
    assert_eq!(xpub.recv(LONG).unwrap(), b"\x00own".to_vec().into());
}

/// Who does not keep up loses messages at the publisher, and nobody else does; what arrives is in order.
#[test]
fn slow_subscriber() {
    let p = with(Kind::Pub, |s| (s.high_out, s.bytes_out) = (10, 1 << 20));
    let at = p.bind(TCP).unwrap();
    let mut slow = raw(&at, "SUB");
    slow.write_all(b"\x04\x0a\x09SUBSCRIBE").unwrap();
    let body = Part::from(vec![1u8; 200_000]);
    let t = Instant::now();
    until("the queue is full", || {
        p.send([Part::from("x"), body.clone()], None).unwrap();
        p.dropped() > 100
    });
    assert!(t.elapsed() < Duration::from_secs(5), "publishing never waits");
    let quick = new(Kind::Sub);
    quick.subscribe("n").unwrap();
    quick.connect(&at).unwrap();
    until("it is known", || {
        p.send("n", None).unwrap();
        quick.recv(ms(10)).is_ok()
    });
    for i in 0..500 {
        p.send(format!("n{i}"), None).unwrap();
        loop {
            let m = texts(&quick.recv(LONG).unwrap());
            if m[0] != "n" {
                assert_eq!(m[0], format!("n{i}"));
                break;
            }
        }
    }
}

/// SUB: a reader that sleeps loses the newest, and is told how many.
#[test]
fn sleeping_subscriber() {
    let (p, s) = (new(Kind::Pub), with(Kind::Sub, |s| s.high_in = 10));
    s.subscribe("").unwrap();
    s.connect(&p.bind(TCP).unwrap()).unwrap();
    until("known", || {
        p.send("sync", None).unwrap();
        s.recv(ms(10)).is_ok()
    });
    while s.recv(ms(30)).is_ok() {}
    (0..100).for_each(|i| p.send(format!("{i}"), None).unwrap());
    until("all came", || s.dropped() == 90);
    for i in 0..10 {
        assert_eq!(s.recv(ms(0)).unwrap(), format!("{i}").into());
    }
}

/// One after the other to those who pull; from each who pushes in turn; full queues make the sender wait and lose nothing.
#[test]
fn pipeline() {
    for at in places() {
        let push = new(Kind::Push);
        let at = push.bind(&at).unwrap();
        assert_eq!(push.send("nobody", ms(10)), Err(Fail::Late));
        let pulls = [new(Kind::Pull), new(Kind::Pull), new(Kind::Pull)];
        for p in &pulls {
            p.connect(&at).unwrap();
        }
        until("three", || push.peers() == 3);
        (0..300).for_each(|i| push.send(format!("{i}"), LONG).unwrap());
        let mut start = Vec::new();
        for p in &pulls {
            let v: Vec<u32> = (0..100).map(|_| texts(&p.recv(LONG).unwrap())[0].parse().unwrap()).collect();
            assert!(v.windows(2).all(|w| w[1] == w[0] + 3), "every third");
            assert_eq!(p.recv(ms(0)), Err(Fail::Late));
            start.push(v[0]);
        }
        start.sort();
        assert_eq!(start, [0, 1, 2]);
    }
    let pull = with(Kind::Pull, |s| s.high_in = 5);
    let at = pull.bind(TCP).unwrap();
    let pushes: Vec<Socket> = (0..3)
        .map(|k| {
            let p = with(Kind::Push, |s| s.high_out = 5);
            p.connect(&at).unwrap();
            (0..5).for_each(|i| p.send(format!("{k} {i}"), LONG).unwrap());
            p
        })
        .collect();
    let st = &pull;
    until("their queues are here", || st.waiting() == 15);
    let v: Vec<String> = (0..15).map(|_| texts(&pull.recv(LONG).unwrap())[0][..1].into()).collect();
    assert!(v.chunks(3).all(|c| c[0] != c[1] && c[1] != c[2] && c[0] != c[2]), "fair: {v:?}");
    drop(pushes);

    // far more than fits
    let push = with(Kind::Push, |s| s.high_out = 5);
    push.connect(&at).unwrap();
    let mut sent = 0u32;
    let body = Part::from(vec![0u8; 100_000]);
    while push.send([Part::from(format!("{sent}")), body.clone()], ms(200)).is_ok() {
        sent += 1;
        assert!(sent < 10_000, "somewhere it has to stop");
    }
    assert!(pull.waiting() <= 5);
    let more = std::thread::spawn(move || {
        (sent..sent + 50).for_each(|i| push.send([Part::from(format!("{i}")), body.clone()], LONG).unwrap());
        push.close(LONG)
    });
    for i in 0..sent + 50 {
        assert_eq!(pull.recv(LONG).unwrap()[0], format!("{i}"));
    }
    assert_eq!(more.join().unwrap(), 0);
    assert_eq!(pull.recv(ms(20)), Err(Fail::Late));
}

#[test]
fn pair_has_one_peer() {
    for at in places() {
        let (a, b, c) = (new(Kind::Pair), new(Kind::Pair), new(Kind::Pair));
        let at = a.bind(&at).unwrap();
        b.connect(&at).unwrap();
        assert!(b.connect(&at).is_err());
        until("b", || a.peers() == 1);
        c.connect(&at).unwrap();
        c.send("intruder", LONG).unwrap();
        for i in 0..50 {
            b.send(format!("{i}"), LONG).unwrap();
            a.send(["x", "y"], LONG).unwrap();
            assert_eq!(a.recv(LONG).unwrap(), format!("{i}").into());
            assert_eq!(b.recv(LONG).unwrap(), ["x", "y"].into());
        }
        // the next one gets in when the first is gone, and has lost nothing
        drop(b);
        assert_eq!(a.recv(LONG).unwrap(), "intruder".into());
    }
}

/// Whoever starts first: what is queued before there is a listener arrives; a new listener at the same place is found again, and
/// told the subscriptions.
#[test]
fn reconnect() {
    let events = Arc::new(Mutex::new(Vec::new()));
    let ev = events.clone();
    let free = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let at = format!("tcp://{free}");
    let push = with(Kind::Push, |s| {
        s.on_event = Some(Arc::new(move |e| {
            ev.lock().unwrap().push(match e {
                Event::Up { .. } => "up",
                Event::Down { .. } => "down",
                Event::Failed { .. } => "failed",
                Event::Refused { .. } => "refused",
            })
        }))
    });
    let sub = new(Kind::Sub);
    sub.subscribe("s").unwrap();
    push.connect(&at).unwrap();
    push.send("early", LONG).unwrap();
    for round in 0..3 {
        let pull = new(Kind::Pull);
        until("the port is free", || pull.bind(&at).is_ok());
        if round == 0 {
            assert_eq!(pull.recv(LONG).unwrap(), "early".into());
        }
        until("up", || push.peers() == 1);
        push.send(format!("{round}"), LONG).unwrap();
        assert_eq!(pull.recv(LONG).unwrap(), format!("{round}").into());
        drop(pull);
        until("down", || push.peers() == 0);
    }
    let what = || events.lock().unwrap().clone();
    until("told", || what().iter().filter(|e| **e == "down").count() == 3);
    let e = what();
    assert_eq!(e.iter().filter(|e| **e != "failed").copied().collect::<Vec<_>>(), ["up", "down", "up", "down", "up", "down"]);

    sub.connect(&at).unwrap();
    for _ in 0..2 {
        let p = new(Kind::Pub);
        until("the port is free", || p.bind(&at).is_ok());
        until("subscribed again", || {
            p.send("s", LONG).unwrap();
            sub.recv(ms(10)).is_ok()
        });
    }
    // no more after `leave`
    assert!(sub.leave(&at) && !sub.leave(&at));
    until("gone", || sub.peers() == 0);
}

/// Closing sends what waits, as long as it may; what was sent before the sender ended is read to the end.
#[test]
fn linger() {
    let pull = new(Kind::Pull);
    let at = pull.bind(TCP).unwrap();
    let push = new(Kind::Push);
    push.connect(&at).unwrap();
    (0..900).for_each(|i| push.send(vec![(i % 251) as u8; 5000], LONG).unwrap());
    assert_eq!(push.close(LONG), 0);
    for i in 0..900 {
        assert_eq!(pull.recv(LONG).unwrap()[0], [(i % 251) as u8; 5000]);
    }
    // nobody comes
    let push = new(Kind::Push);
    push.connect("tcp://127.0.0.1:1").unwrap();
    push.send("x", LONG).unwrap();
    let t = Instant::now();
    assert_eq!(push.close(ms(100)), 1);
    assert!((100..1000).contains(&t.elapsed().as_millis()));
    // a waiting reader is let go, and so is the port
    let pull = Arc::new(pull);
    let p = pull.clone();
    let t = std::thread::spawn(move || p.recv(LONG));
    let free = new(Kind::Pull);
    assert!(free.bind(&at).is_err());
    pull.stop();
    assert_eq!(t.join().unwrap(), Err(Fail::Closed));
    assert_eq!(pull.send("x", LONG), Err(Fail::Kind).or(Err(Fail::Closed)));
    free.bind(&at).unwrap();
}

/// Connections accepted by somebody else, looked at or already read from.
#[test]
fn adopted() {
    for read in [0, 1, 40] {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let (rep, req) = (new(Kind::Rep), new(Kind::Req));
        req.connect(&format!("tcp://{}", l.local_addr().unwrap())).unwrap();
        let (mut t, _) = l.accept().unwrap();
        let mut b = [0u8; 40];
        t.peek(&mut b[..1]).unwrap();
        assert_eq!(b[0], 0xff);
        t.read_exact(&mut b[..read]).unwrap();
        rep.adopt(t, &b[..read]).unwrap();
        req.send("hi", LONG).unwrap();
        assert_eq!(rep.recv(LONG).unwrap(), "hi".into());
        rep.send("there", LONG).unwrap();
        assert_eq!(req.recv(LONG).unwrap(), "there".into());
    }
}

#[test]
fn passwords() {
    let rep = Socket::new(Kind::Rep, plain_server()).unwrap();
    let at = rep.bind(TCP).unwrap();
    let good = Socket::new(Kind::Req, plain("secret")).unwrap();
    good.connect(&at).unwrap();
    good.send("hi", LONG).unwrap();
    assert_eq!(rep.recv(LONG).unwrap(), "hi".into());
    // a wrong one is told so, and does not try again
    let n = Arc::new(AtomicU32::new(0));
    let c = n.clone();
    let mut s = plain("wrong");
    s.on_event = Some(Arc::new(move |e| {
        assert!(matches!(e, Event::Refused { .. }), "{e:?}");
        c.fetch_add(1, SeqCst);
    }));
    let wrong = Socket::new(Kind::Req, s).unwrap();
    wrong.connect(&at).unwrap();
    until("refused", || n.load(SeqCst) == 1);
    assert_eq!(wrong.send("x", ms(100)), Err(Fail::Late));
    assert_eq!(n.load(SeqCst), 1);
}

/// Strangers, liars and sleepers: each loses its connection, the others notice nothing.
#[test]
fn hostile() {
    let pull = with(Kind::Pull, |s| {
        (s.most, s.greeting, s.peers) = (100_000, Duration::from_millis(300), 8);
    });
    let at = pull.bind(TCP).unwrap();
    let ends = |mut t: TcpStream| {
        let mut b = [0u8; 4096];
        t.set_read_timeout(LONG).unwrap();
        loop {
            match t.read(&mut b) {
                Ok(0) => return,
                Ok(_) => {}
                Err(e) => return assert!(!matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut), "still open"),
            }
        }
    };
    let to = at.strip_prefix("tcp://").unwrap();
    let mut http = TcpStream::connect(to).unwrap();
    http.write_all(b"GET / HTTP/1.1\r\n\r\n").unwrap();
    ends(http);
    // says nothing; says a little
    ends(TcpStream::connect(to).unwrap());
    let mut t = TcpStream::connect(to).unwrap();
    t.write_all(&[0xff, 0, 0]).unwrap();
    ends(t);
    for lie in [&b"\x02\x00\x00\x00\x00\x7f\xff\xff\xff"[..], b"\x40\x00", b"\x04\x01\x00", &[1, 0].repeat(5000)] {
        let mut t = raw(&at, "PUSH");
        t.write_all(b"\x00\x02ok").unwrap();
        let _ = t.write_all(lie);
        ends(t);
        assert_eq!(pull.recv(LONG).unwrap(), "ok".into(), "what came before is good");
    }
    ends(raw(&at, "PUB"));
    ends(raw(&at, "WHAT"));
    until("all gone", || pull.peers() == 0);
    // eight at most, also of those who have left something unread
    let many: Vec<TcpStream> = (0..8).map(|_| raw(&at, "PUSH")).collect();
    until("eight", || pull.peers() == 8);
    ends(raw(&at, "PUSH"));
    drop(many);
    until("all gone", || pull.peers() == 0);
    let many: Vec<TcpStream> = (0..8).map(|_| raw(&at, "PUSH")).collect();
    many.iter().for_each(|mut t| t.write_all(b"\x00\x02hi").unwrap());
    until("eight messages", || pull.waiting() == 8);
    drop(many);
    until("their senders are gone", || pull.peers() == 0);
    ends(raw(&at, "PUSH"));
    (0..8).for_each(|_| assert_eq!(pull.recv(LONG).unwrap(), "hi".into()));
    let push = new(Kind::Push);
    push.connect(&at).unwrap();
    push.send("good", LONG).unwrap();
    assert_eq!(pull.recv(LONG).unwrap(), "good".into());
}

/// PINGs that are never read back, and more subscriptions than allowed.
#[test]
fn floods() {
    let p = with(Kind::XPub, |s| s.subscriptions = 10_000);
    let at = p.bind(TCP).unwrap();
    let mut t = raw(&at, "SUB");
    let ping = b"\x04\x07\x04PING\0\0".repeat(20_000);
    for _ in 0..20 {
        t.write_all(&ping).unwrap();
    }
    t.write_all(b"\x04\x0b\x09SUBSCRIBEa").unwrap();
    assert_eq!(p.recv(LONG).unwrap(), b"\x01a".to_vec().into());
    for i in 0..1000u32 {
        let mut c = b"\x04\x0e\x09SUBSCRIBE".to_vec();
        c.extend(i.to_be_bytes());
        if t.write_all(&c).is_err() {
            break;
        }
    }
    until("cut", || p.peers() == 0);
    let mut told = 0i32;
    while let Ok(m) = p.recv(ms(20)) {
        told += if m[0][0] == 1 { 1 } else { -1 };
    }
    assert_eq!(told, -1, "all that was subscribed to is taken back");
}

/// A peer that shows no life is given up: by our PINGs, or because it said so itself. One that answers stays.
#[test]
fn heartbeats() {
    let beat = |s: &mut Setup| s.beat = ms(40);
    let pull = with(Kind::Pull, beat);
    let at = pull.bind(TCP).unwrap();
    let push = new(Kind::Push);
    push.connect(&at).unwrap();
    until("up", || pull.peers() == 1);
    let mut silent = raw(&at, "PUSH");
    until("two", || pull.peers() == 2);
    let t = Instant::now();
    until("given up", || pull.peers() == 1);
    assert!((60..2000).contains(&t.elapsed().as_millis()), "{:?}", t.elapsed());
    let mut got = Vec::new();
    let _ = silent.read_to_end(&mut got);
    // three times 40 ms are one tenth of a second and a bit
    assert!(got.windows(9).any(|w| w == b"\x04\x07\x04PING\0\x01"));
    assert_eq!(pull.recv(ms(300)), Err(Fail::Late));
    assert_eq!(pull.peers(), 1, "push has answered all the time");

    let plain = new(Kind::Pull);
    let at = plain.bind(TCP).unwrap();
    let mut t = raw(&at, "PUSH");
    t.write_all(b"\x04\x0a\x04PING\0\x01abc").unwrap();
    let mut got = Vec::new();
    let _ = t.read_to_end(&mut got);
    assert!(got.ends_with(b"\x04\x08\x04PONGabc"));
}

/// Many threads on the same sockets: everything arrives once.
#[test]
fn many_threads() {
    let (a, b) = (Arc::new(new(Kind::Dealer)), Arc::new(new(Kind::Dealer)));
    b.connect(&a.bind(TCP).unwrap()).unwrap();
    b.connect(&a.bind(&places()[1]).unwrap()).unwrap();
    until("two ways", || a.peers() == 2 && b.peers() == 2);
    let all = Arc::new(Mutex::new(vec![0u8; 4000]));
    let t: Vec<_> = (0..8)
        .map(|k| {
            let (a, b, all) = (a.clone(), b.clone(), all.clone());
            std::thread::spawn(move || {
                for i in 0..1000 {
                    if k < 4 {
                        a.send(format!("{}", k * 1000 + i), LONG).unwrap();
                    } else {
                        let n: usize = texts(&b.recv(LONG).unwrap())[0].parse().unwrap();
                        all.lock().unwrap()[n] += 1;
                    }
                }
            })
        })
        .collect();
    t.into_iter().for_each(|t| t.join().unwrap());
    assert!(all.lock().unwrap().iter().all(|n| *n == 1));
}

#[test]
fn endpoints() {
    let s = new(Kind::Dealer);
    for bad in ["", "tcp://", "tcp://x", "tcp://:80", "tcp://a:99999", "udp://a:1", "ipc://", "ipc://@x", "tcp://*:80", "tcp://a:*"] {
        assert!(s.connect(bad).is_err(), "{bad}");
    }
    assert!(s.bind("tcp://*:*").unwrap().starts_with("tcp://0.0.0.0:"));
    let six = s.bind("tcp://[::1]:*");
    if let Ok(at) = six {
        let t = new(Kind::Dealer);
        t.connect(&at).unwrap();
        t.send("six", LONG).unwrap();
        assert_eq!(s.recv(LONG).unwrap(), "six".into());
        assert!(s.leave(&at));
    }
    for id in [vec![0, 1], vec![1; 256]] {
        assert!(Socket::new(Kind::Req, Setup { identity: id, ..quick() }).is_err());
    }
}
