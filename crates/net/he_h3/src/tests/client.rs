//! The client against our server, and against one that lies.
use super::*;
use crate::Client;
use std::io::ErrorKind;
use std::sync::mpsc::{channel, Receiver as Rx};
use std::time::Instant;

fn trust() -> he_tls::Client {
    he_tls::Client { pins: vec![tls().identity.fingerprint()], any: false, roots: vec![], server_name: Some("localhost".into()), alpn: vec![ALPN.to_vec()] }
}

fn call(server: &Server, lim: Limits) -> Client {
    Client::connect(server.local_addr().unwrap(), &trust(), lim).unwrap()
}

/// Bytes that show where they belong.
fn pattern(at: usize, d: &mut [u8]) {
    d.iter_mut().enumerate().for_each(|(i, b)| *b = ((at + i) ^ (at + i) >> 8 ^ (at + i) >> 17) as u8);
}

/// Writes `n` bytes while as many are read, and compares each.
fn duplex(o: &mut (impl Write + Send), i: &mut (impl Read + Send), n: usize) {
    std::thread::scope(|s| {
        s.spawn(move || {
            let (mut d, mut at) = (vec![0; 1 << 16], 0);
            while at < n {
                let k = d.len().min(n - at);
                pattern(at, &mut d[..k]);
                o.write_all(&d[..k]).unwrap();
                at += k;
            }
        });
        let (mut d, mut want, mut at) = (vec![0; 1 << 16], vec![0; 1 << 16], 0);
        while at < n {
            let k = i.read(&mut d).unwrap();
            assert!(k > 0, "ended after {at}");
            pattern(at, &mut want[..k]);
            assert!(d[..k] == want[..k], "after {at}");
            at += k;
        }
    });
}

const WIDE: Limits = Limits { streams: 100, headers: 1 << 16, stream_window: 16 << 20, conn_window: 32 << 20, send_buffer: 8 << 20, burst: 1000, per_second: 50, websocket: true, sessions: 4, session_streams: 100, stall: LONG, idle: LONG, mtu: 1452, connections: 100, handshakes: 200 };

/// Fills the answer while the request comes, as the client does.
fn twice(b: Body, r: Reply) -> io::Result<()> {
    let mut b = b;
    let mut o = r.begin(200, "x/y", None, "")?;
    duplex(&mut o, &mut b, 100_000_000);
    assert_eq!(b.read(&mut [0])?, 0);
    o.finish()
}

#[test]
fn a_hundred_megabytes_each_way() {
    let server = serve(WIDE, |_, b, r| twice(b, r));
    let c = call(&server, WIDE);
    let (mut o, p) = c.request("POST", "/", "", &[]).unwrap();
    let mut a = p.wait().unwrap();
    assert_eq!((a.status, a.header("content-type")), (200, "x/y"));
    duplex(&mut o, &mut a.body, 100_000_000);
    o.finish().unwrap();
    assert_eq!(a.body.read(&mut [0]).unwrap(), 0);
}

#[test]
fn many_requests() {
    let server = serve(Limits::default(), site);
    let c = call(&server, Limits::default());
    // twice as many as the server allows at the same time
    std::thread::scope(|s| {
        for i in 0..200usize {
            let c = &c;
            s.spawn(move || {
                let mut body = vec![0; i * 500];
                pattern(i, &mut body);
                let (mut o, p) = c.request("POST", "/echo", "", &[("content-length", &body.len().to_string())]).unwrap();
                o.write_all(&body).unwrap();
                o.finish().unwrap();
                let mut a = p.wait().unwrap();
                assert!((a.status, a.header("x-method")) == (200, "echo") && read_all(&mut a.body) == body, "{i}");
            });
        }
    });
    let mut a = c.ask("GET", "/say?q=%20x", "other:1", &[("cookie", "a=1"), ("priority", "u=1")]).unwrap().wait().unwrap();
    assert_eq!(read_all(&mut a.body), b"GET|a=1|other:1| x");
    let mut a = c.ask("HEAD", "/say", "", &[]).unwrap().wait().unwrap();
    assert!(a.status == 200 && a.header("content-length") != "0" && read_all(&mut a.body).is_empty());
    assert_eq!(c.ask("GET", "/none", "", &[]).unwrap().wait().unwrap().status, 204);
    // an answer that comes only after the body, and one that says to go on before it
    let (mut o, p) = c.request("POST", "/late", "", &[("expect", "100-continue")]).unwrap();
    let t = std::thread::spawn(move || p.wait().map(|mut a| read_all(&mut a.body)));
    o.write_all(b"12345").unwrap();
    o.finish().unwrap();
    assert_eq!(t.join().unwrap().unwrap(), b"5 Ok(5)");
    for (m, p, h) in [("GET", "x", ("a", "b")), ("G T", "/", ("a", "b")), ("CONNECT", "/", ("a", "b")), ("GET", "/ x", ("a", "b")), ("GET", "/", ("A", "b")), ("GET", "/", ("a", "b\n")), ("GET", "/", ("content-length", "x")), ("GET", "/", (":path", "/"))] {
        assert_eq!(c.ask(m, p, "", &[h]).err().map(|e| e.kind()), Some(ErrorKind::InvalidInput), "{m} {p} {h:?}");
    }
    let (mut o, _p) = c.request("POST", "/", "", &[("content-length", "3")]).unwrap();
    assert_eq!(o.write(b"four").unwrap_err().kind(), ErrorKind::InvalidInput);
    assert_eq!(o.finish().unwrap_err().kind(), ErrorKind::InvalidInput);
}

fn kind<T>(r: io::Result<T>) -> ErrorKind {
    r.err().expect("an error").kind()
}

#[test]
fn broken_off() {
    let (tx, seen) = channel();
    let tx = std::sync::Mutex::new(tx);
    let server = serve(Limits::default(), move |a, mut b, r| {
        if a.head.path != "/watch" {
            return site(a, b, r);
        }
        let mut o = r.begin(200, "x/y", None, "")?;
        let read = b.read_to_end(&mut Vec::new()).err().map(|e| e.kind());
        let wrote = std::iter::repeat_with(|| o.write_all(&[0; 9000])).find_map(Result::err).map(|e| e.kind());
        tx.lock().unwrap().send((read, wrote)).unwrap();
        Ok(())
    });
    let c = call(&server, Limits::default());
    // the server gives up in the middle of the answer
    // (which may overtake what came before it)
    let e = c.ask("GET", "/half", "", &[]).unwrap().wait().and_then(|mut a| a.body.read_to_end(&mut Vec::new())).unwrap_err();
    assert!(e.kind() == ErrorKind::ConnectionReset && e.to_string().contains("0x102"), "{e}");
    // the server answers and wants no more of the body
    let (mut o, p) = c.request("POST", "/nowhere", "", &[]).unwrap();
    let mut a = p.wait().unwrap();
    assert_eq!((a.status, read_all(&mut a.body)), (404, b"not here".to_vec()));
    while o.write_all(&[0; 9000]).is_ok() {}
    // the client gives up both
    let (o, p) = c.request("POST", "/watch", "", &[]).unwrap();
    let a = p.wait().unwrap();
    drop((o, a));
    assert_eq!(seen.recv_timeout(LONG), Ok((Some(ErrorKind::ConnectionReset), Some(ErrorKind::ConnectionReset))));
    // and only the answer: the body still arrives
    let (mut o, p) = c.request("POST", "/watch", "", &[]).unwrap();
    drop(p.wait().unwrap());
    o.write_all(b"x").unwrap();
    o.finish().unwrap();
    assert_eq!(seen.recv_timeout(LONG), Ok((None, Some(ErrorKind::ConnectionReset))));
    assert_eq!(c.ask("GET", "/say", "", &[]).unwrap().wait().unwrap().status, 200);
}

/// Everything that waits hears of the end: a request before and within its answer, one that writes, a session.
fn all_hear(server: Server, end: impl FnOnce(Server, &Client), want: ErrorKind) {
    let c = call(&server, Limits { send_buffer: 1 << 14, ..WIDE });
    let s = c.webtransport("/room", "").unwrap();
    let (o1, p1) = c.request("POST", "/late", "", &[]).unwrap();
    let (o2, p2) = c.request("POST", "/echo", "", &[]).unwrap();
    let (mut o3, _p3) = c.request("POST", "/sleep", "", &[]).unwrap();
    let a2 = p2.wait().unwrap();
    std::thread::scope(|t| {
        let (tx, ready) = channel::<()>();
        let all = [
            t.spawn({ let x = tx.clone(); move || { drop(x); kind(p1.wait()) } }),
            t.spawn({ let x = tx.clone(); let mut a = a2; move || { drop(x); kind(a.body.read(&mut [0])) } }),
            t.spawn({ let x = tx.clone(); move || { drop(x); loop { if let Err(e) = o3.write_all(&[0; 1 << 16]) { break e.kind() } } } }),
            t.spawn({ let (x, s) = (tx.clone(), s.clone()); move || { drop(x); kind(s.recv_datagram()) } }),
            t.spawn({ let (x, s) = (tx.clone(), s.clone()); move || { drop(x); kind(s.accept()) } }),
        ];
        drop(tx);
        // (all of them run)
        let _ = ready.recv();
        end(server, &c);
        for (i, h) in all.into_iter().enumerate() {
            assert_eq!(h.join().unwrap(), want, "{i}");
        }
        assert_eq!(kind(c.ask("GET", "/", "", &[])), want);
        assert_eq!(kind(c.webtransport("/", "")), want);
        assert_eq!(s.ended(), None);
    });
    drop((o1, o2));
}

fn rooms_too(lim: Limits) -> (Server, Rx<Session>) {
    let (tx, rx) = channel();
    let tx = std::sync::Mutex::new(tx);
    let server = serve(lim, move |a, b, r| match a.head.path.as_str() {
        "/sleep" => {
            // reads nothing until the connection is over
            let mut o = r.begin(200, "x/y", None, "")?;
            while o.write_all(&[0; 1 << 16]).is_ok() {}
            drop(b);
            Ok(())
        }
        "/room" => tx.lock().unwrap().send(r.webtransport()?).map_err(io::Error::other),
        "/origin" => r.send(&he_http::fail(if a.head.header("origin") == "https://a.b" { 410 } else { 403 }, "")),
        _ => site(a, b, r),
    });
    (server, rx)
}

#[test]
fn the_connection_ends() {
    let lim = Limits { idle: Duration::from_millis(400), ..WIDE };
    let (server, _rooms) = rooms_too(lim);
    all_hear(server, |s, _| drop(s), ErrorKind::ConnectionAborted);
    let (server, _rooms) = rooms_too(lim);
    let mut keep = None;
    all_hear(server, |s, c| { keep = Some(s); c.close() }, ErrorKind::ConnectionAborted);
}

/// The way between both is cut: silence.
#[test]
fn the_way_is_cut() {
    let (server, _rooms) = rooms_too(Limits::default());
    let to = server.local_addr().unwrap();
    // a relay that can fall silent
    let (near, far) = (UdpSocket::bind("127.0.0.1:0").unwrap(), UdpSocket::bind("127.0.0.1:0").unwrap());
    let at = near.local_addr().unwrap();
    let cut = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let back = Arc::new(std::sync::Mutex::new(None));
    for (from, out, there) in [(near.try_clone().unwrap(), far.try_clone().unwrap(), true), (far, near, false)] {
        let (cut, back) = (cut.clone(), back.clone());
        std::thread::spawn(move || {
            let mut b = [0; 2000];
            while let Ok((n, a)) = from.recv_from(&mut b) {
                if there {
                    *back.lock().unwrap() = Some(a);
                }
                let goal = if there { Some(to) } else { *back.lock().unwrap() };
                if cut.load(Ordering::Relaxed) {
                    break;
                }
                let _ = goal.map(|g| out.send_to(&b[..n], g));
            }
        });
    }
    let c = Client::connect(at, &trust(), Limits { idle: Duration::from_millis(300), ..Limits::default() }).unwrap();
    let (mut o, p) = c.request("POST", "/late", "", &[]).unwrap();
    o.write_all(b"x").unwrap();
    assert_eq!(c.ask("GET", "/say", "", &[]).unwrap().wait().unwrap().status, 200);
    let since = Instant::now();
    cut.store(true, Ordering::Relaxed);
    assert_eq!(kind(p.wait()), ErrorKind::TimedOut);
    assert!(since.elapsed() < Duration::from_secs(5));
    // nobody there, and another one than expected
    let nobody = UdpSocket::bind("127.0.0.1:0").unwrap();
    let other = he_tls::Client { pins: vec![[7; 32]], ..trust() };
    assert_eq!(kind(Client::connect(to, &other, Limits::default())), ErrorKind::ConnectionAborted);
    assert_eq!(kind(Client::connect(to, &he_tls::Client { alpn: vec![], ..trust() }, Limits::default())), ErrorKind::InvalidInput);
    drop(nobody);
}

#[test]
fn leaving_in_peace() {
    let server = serve(Limits::default(), site);
    let c = call(&server, Limits::default());
    let (mut o, p) = c.request("POST", "/late", "", &[]).unwrap();
    assert_eq!(c.ask("GET", "/say", "", &[]).unwrap().wait().unwrap().status, 200);
    // the server says that it leaves: what is there goes on, nothing new begins
    let t = std::thread::spawn(move || server.leave(LONG));
    while c.ask("GET", "/say", "", &[]).and_then(|p| p.wait()).map_err(|e| assert_eq!(e.kind(), ErrorKind::ConnectionRefused)).is_ok() {}
    o.write_all(b"last").unwrap();
    o.finish().unwrap();
    assert_eq!(read_all(&mut p.wait().unwrap().body), b"4 Ok(4)");
    t.join().unwrap();
    // the client does
    let server = serve(Limits::default(), site);
    let c = call(&server, Limits::default());
    let (mut o, p) = c.request("POST", "/late", "", &[]).unwrap();
    let t = std::thread::spawn(move || c.leave(LONG));
    o.write_all(b"last").unwrap();
    o.finish().unwrap();
    assert_eq!(read_all(&mut p.wait().unwrap().body), b"4 Ok(4)");
    t.join().unwrap();
}

/// A reader that takes its time keeps the writer back, and nothing is lost.
#[test]
fn a_slow_reader() {
    let written = Arc::new(AtomicUsize::new(0));
    let w = written.clone();
    let server = serve(Limits { send_buffer: 1 << 16, ..Limits::default() }, move |_, _, r| {
        let mut o = r.begin(200, "x/y", None, "")?;
        let mut d = [0; 10_000];
        for i in 0..500 {
            pattern(i * d.len(), &mut d);
            o.write_all(&d)?;
            w.fetch_add(d.len(), Ordering::SeqCst);
        }
        o.finish()
    });
    let lim = Limits { stream_window: 1 << 17, headers: 1 << 12, ..Limits::default() };
    let c = call(&server, lim);
    let mut a = c.ask("GET", "/", "", &[]).unwrap().wait().unwrap();
    let (mut at, mut d, mut want) = (0, vec![0; 100_000], vec![0; 100_000]);
    loop {
        let before = written.load(Ordering::SeqCst);
        assert!(before <= at + (1 << 17) + (1 << 16) + (1 << 16) + 20_000, "{before} written, {at} read");
        // others are not held up by it
        if at < 1_000_000 {
            assert_eq!(c.ask("GET", "/", "", &[]).unwrap().wait().unwrap().status, 200);
            written.store(before.min(at), Ordering::SeqCst);
        }
        let n = a.body.read(&mut d).unwrap();
        if n == 0 {
            break;
        }
        pattern(at, &mut want[..n]);
        assert!(d[..n] == want[..n]);
        at += n;
    }
    assert_eq!(at, 5_000_000);
}

#[test]
fn sessions_of_a_client() {
    let (server, rooms) = rooms_too(WIDE);
    let c = call(&server, WIDE);
    let ours = c.webtransport("/room", "https://a.b").unwrap();
    let theirs = rooms.recv_timeout(LONG).unwrap();
    // one stream, full both ways
    let (mut o, mut i) = ours.open().unwrap();
    let t = std::thread::spawn({
        let s = theirs.clone();
        move || {
            let (mut o, mut i) = s.accept().unwrap();
            duplex(&mut o, &mut i, 40_000_000);
            o.finish().unwrap();
            assert_eq!(i.read(&mut [0]).unwrap(), 0);
        }
    });
    duplex(&mut o, &mut i, 40_000_000);
    o.finish().unwrap();
    assert_eq!(i.read(&mut [0]).unwrap(), 0);
    t.join().unwrap();
    // from both sides: streams both ways and one way, datagrams, codes
    for (a, b) in [(&ours, &theirs), (&theirs, &ours)] {
        let (mut o, mut i) = a.open().unwrap();
        o.write_all(b"ask").unwrap();
        o.finish().unwrap();
        let (mut bo, mut bi) = b.accept().unwrap();
        assert_eq!(read_all(&mut bi), b"ask");
        bo.write_all(b"answer").unwrap();
        bo.finish().unwrap();
        assert_eq!(read_all(&mut i), b"answer");
        let mut o = a.open_uni().unwrap();
        o.write_all(b"one way").unwrap();
        o.finish().unwrap();
        assert_eq!(read_all(&mut b.accept_uni().unwrap()), b"one way");
        a.send_datagram(b"gram").unwrap();
        assert_eq!(b.recv_datagram().unwrap(), b"gram");
        let (mut o, i) = a.open().unwrap();
        o.write_all(b"x").unwrap();
        let (bo, mut bi) = b.accept().unwrap();
        bi.read_exact(&mut [0]).unwrap();
        o.reset(7);
        assert!(bi.read(&mut [0]).unwrap_err().to_string().contains("code 7"));
        drop((bo, i));
    }
    // requests go on beside it; ends in all ways, by either side
    assert_eq!(c.ask("GET", "/say", "", &[]).unwrap().wait().unwrap().status, 200);
    ours.close(5, "bye");
    assert_eq!((theirs.ended(), ours.ended()), (Some((5, "bye".into())), Some((5, "bye".into()))));
    assert_eq!(kind(ours.open()), ErrorKind::ConnectionAborted);
    for by_us in [true, false] {
        let ours = c.webtransport("/room", "").unwrap();
        let theirs = rooms.recv_timeout(LONG).unwrap();
        let (last, other) = if by_us { (ours, theirs) } else { (theirs, ours) };
        if by_us { drop(last) } else { last.close(6, "") }
        assert_eq!(other.ended(), Some((if by_us { 0 } else { 6 }, String::new())));
    }
    drop((ours, theirs));
    // refused, by a handler, by the server, by the limits
    let e = c.webtransport("/origin", "https://a.b").err().unwrap();
    assert!(e.kind() == ErrorKind::PermissionDenied && e.to_string().contains("410"), "{e}");
    assert_eq!(kind(c.webtransport("room", "")), ErrorKind::InvalidInput);
    let all: Vec<_> = (0..4).map(|_| (c.webtransport("/room", "").unwrap(), rooms.recv_timeout(LONG).unwrap())).collect();
    assert_eq!(kind(c.webtransport("/room", "")), ErrorKind::InvalidInput);
    drop(all);
    let none = serve(Limits::default(), site);
    assert_eq!(kind(call(&none, WIDE).webtransport("/", "")), ErrorKind::Unsupported);
    assert_eq!(kind(call(&server, Limits::default()).webtransport("/", "")), ErrorKind::InvalidInput);
}

// ---- a server that lies

struct Liar {
    _udp: Socket<Plain>,
    news: Rx<he_quic::Session>,
    at: std::net::SocketAddr,
}

fn liar() -> Liar {
    let (tx, news) = channel();
    let tx = std::sync::Mutex::new(tx);
    let udp = Socket::new(UdpSocket::bind("127.0.0.1:0").unwrap(), Config::default(), Some(tls()), None, move || Plain::telling(tx.lock().unwrap().clone())).unwrap();
    let at = udp.local_addr().unwrap();
    Liar { _udp: udp, news, at }
}

/// What the client gets when its request is answered with `answer`, and the server's control stream says `control`.
fn hear(l: &Liar, control: &[u8], answer: &[u8], bidi: &[u8]) -> (io::Result<(u16, Vec<u8>)>, Option<u64>) {
    let c = Client::connect(l.at, &trust(), Limits { sessions: 1, headers: 2000, stall: LONG, ..Limits::default() }).unwrap();
    let s = l.news.recv_timeout(LONG).unwrap();
    let mut o = s.open_uni().unwrap();
    let _ = o.write_all(control);
    let own = (!bidi.is_empty()).then(|| {
        let (mut o, i) = s.open().unwrap();
        let _ = o.write_all(bidi);
        (o, i)
    });
    let p = c.ask("GET", "/", "", &[]);
    // its control stream comes first, and has to stay
    let _control = s.accept();
    if let Ok((Some(mut o), _i)) = s.accept() {
        let _ = o.write_all(answer);
        let _ = o.finish();
    }
    let got = p.and_then(|p| p.wait()).and_then(|mut a| {
        let mut all = Vec::new();
        a.body.read_to_end(&mut all).map(|_| (a.status, all))
    });
    let end = match s.ended(if got.is_err() { Duration::from_millis(30) } else { Duration::ZERO }) {
        Some(End::There { app: true, code, .. }) => Some(code),
        _ => None,
    };
    drop((c, own));
    (got, end)
}

#[test]
fn a_server_that_lies() {
    let l = liar();
    let good = [headers(&[(":status", "103"), ("link", "x")]), headers(&[(":status", "200"), ("content-length", "5")]), data(b"12"), vec![0x21, 1, 9], data(b"345"), headers(&[("x", "y")])].concat();
    let ok = headers(&[(":status", "200")]);
    let mut set = vec![0];
    put_ints(&mut set, SETTINGS, &BOTH);
    let (got, end) = hear(&l, &set, &good, &[]);
    assert_eq!((got.unwrap(), end), ((200, b"12345".to_vec()), None));
    // faults of the answer end only the request
    for (what, a) in [
        ("nothing", vec![]),
        ("only a first word", headers(&[(":status", "100")])),
        ("no status", headers(&[("x", "y")])),
        ("a status that is none", headers(&[(":status", "20x")])),
        ("a status too much", headers(&[(":status", "200"), (":status", "200")])),
        ("an upgrade", headers(&[(":status", "101")])),
        ("a request", ask("GET", "/", &[])),
        ("a field of a connection", headers(&[(":status", "200"), ("connection", "close")])),
        ("two lengths", headers(&[(":status", "200"), ("content-length", "1"), ("content-length", "2")])),
        ("too long", headers(&[(":status", "200"), ("x", &"&".repeat(3000))])),
        ("too short a body", [headers(&[(":status", "200"), ("content-length", "5")]), data(b"1")].concat()),
        ("a body where none may be", [headers(&[(":status", "204")]), data(b"1")].concat()),
        ("a pseudo field at the end", [ok.clone(), headers(&[(":status", "200")])].concat()),
    ] {
        let (got, end) = hear(&l, &set, &a, &[]);
        assert!(got.is_err() && end.is_none(), "{what}: {got:?} {end:?}");
    }
    let ints = |k: u64, v: &[u64]| {
        let mut o = Vec::new();
        put_ints(&mut o, k, v);
        o
    };
    // others that of the connection
    for (what, control, a, bidi, want) in [
        ("a body without a head", set.clone(), data(b"x"), vec![], code::FRAME_UNEXPECTED),
        ("settings in an answer", set.clone(), vec![4, 0], vec![], code::FRAME_UNEXPECTED),
        ("a push", set.clone(), vec![5, 1, 0], vec![], code::ID),
        ("a dynamic table", set.clone(), vec![1, 3, 2, 0, 0x80], vec![], code::DECOMPRESSION),
        ("half a frame", set.clone(), [ok.clone(), vec![0, 9, 1]].concat(), vec![], code::FRAME),
        ("no settings", vec![0, 7, 1, 0], ok.clone(), vec![], code::MISSING_SETTINGS),
        ("settings of HTTP/2", vec![0, 4, 2, 3, 1], ok.clone(), vec![], code::SETTINGS),
        ("a later goodbye", [set.clone(), ints(GOAWAY, &[4]), ints(GOAWAY, &[8])].concat(), ok.clone(), vec![], code::ID),
        ("goodbye to a stream of its own", [set.clone(), ints(GOAWAY, &[1])].concat(), ok.clone(), vec![], code::ID),
        ("a limit for pushes", [set.clone(), ints(MAX_PUSH, &[1])].concat(), ok.clone(), vec![], code::FRAME_UNEXPECTED),
        ("a priority", [set.clone(), ints(PRIORITY, &[0])].concat(), ok.clone(), vec![], code::FRAME_UNEXPECTED),
        ("a stream of pushes", vec![1, 0], ok.clone(), vec![], code::ID),
        ("a request", set.clone(), vec![], ask("GET", "/", &[]), code::STREAM_CREATION),
    ] {
        let c = hear(&l, &control, &a, &bidi);
        assert_eq!(c.1.or_else(|| hear(&l, &control, &a, &bidi).1), Some(want), "{what}: {:?}", c.0);
    }
    // turned away: it can be asked for again
    let (got, _) = hear(&l, &[set.clone(), ints(GOAWAY, &[0])].concat(), &[], &[]);
    assert_eq!(kind(got), ErrorKind::ConnectionRefused);
}

#[test]
fn cut_and_mutated_answers() {
    let l = liar();
    let good = [headers(&[(":status", "200"), ("content-length", "5")]), data(b"12"), vec![0x21, 1, 9], data(b"345"), headers(&[("x", "y")])].concat();
    let mut set = vec![0];
    put_ints(&mut set, SETTINGS, &BOTH);
    let mut dice = Dice(21);
    for i in 0..good.len() * 5 {
        let mut b = good.clone();
        if i < b.len() {
            b.truncate(i);
        } else {
            b[i % good.len()] = dice.next() as u8;
        }
        let (got, _) = hear_fast(&l, &set, &b);
        assert!(i >= good.len() - 10 || got.is_err(), "cut after {i}: {got:?}");
    }
    for i in 0..set.len() * 8 {
        let mut b = set.clone();
        b[i % set.len()] = dice.next() as u8;
        let _ = hear_fast(&l, &b, &good);
    }
    // a session under a hail of capsules
    for i in 0..150 {
        let c = Client::connect(l.at, &trust(), WIDE).unwrap();
        let s = l.news.recv_timeout(LONG).unwrap();
        let mut o = s.open_uni().unwrap();
        o.write_all(&set).unwrap();
        std::thread::scope(|t| {
            let w = t.spawn(|| c.webtransport("/", "").map(|w| (w.accept().is_err(), w.ended())));
            let _control = s.accept().unwrap();
            let (o, _i) = s.accept().unwrap();
            let mut b = [headers(&[(":status", "200")]), data(&[0, 2, 9, 9]), data(&close(3, b"why"))].concat();
            let n = b.len();
            if i % 3 == 0 {
                b.truncate(1 + dice.below(n - 1));
            } else if i % 3 == 1 {
                b[dice.below(n)] = dice.next() as u8;
            }
            let mut o = o.unwrap();
            let _ = o.write_all(&b);
            let _ = o.finish();
            // (whatever it was, it is over)
            let r = w.join().unwrap();
            assert!(i % 3 < 2 || r.unwrap() == (true, Some((3, "why".into()))));
        });
    }
}

fn hear_fast(l: &Liar, control: &[u8], answer: &[u8]) -> (io::Result<(u16, Vec<u8>)>, Option<u64>) {
    hear(l, control, answer, &[])
}

/// MB/s of one request and one stream of a session, full in both directions. Run with `--ignored --nocapture`.
#[test]
#[ignore = "a measurement"]
fn speed() {
    let mtu = std::env::var("MTU").map_or(1452, |s| s.parse().unwrap());
    let lim = Limits { mtu, ..WIDE };
    let time = Duration::from_secs(3);
    fn both(o: &mut (impl Write + Send), i: &mut (impl Read + Send), time: Duration) -> f64 {
        std::thread::scope(|s| {
            s.spawn(move || {
                let (d, t) = (vec![7; 1 << 16], Instant::now());
                while t.elapsed() < time && o.write_all(&d).is_ok() {}
            });
            let (mut d, mut n, t) = (vec![0; 1 << 18], 0, Instant::now());
            while t.elapsed() < time {
                n += i.read(&mut d).unwrap();
            }
            n as f64 / 1e6 / t.elapsed().as_secs_f64()
        })
    }
    let (tx, rates) = channel();
    let tx = std::sync::Mutex::new(tx);
    let server = serve(lim, move |a, mut b, r| {
        let n = if a.tunnel {
            let s = r.webtransport()?;
            let (mut o, mut i) = s.accept()?;
            let n = both(&mut o, &mut i, time);
            let _ = tx.lock().unwrap().send(n);
            drop(s.ended());
            return Ok(());
        } else {
            let mut o = r.begin(200, "x/y", None, "")?;
            both(&mut o, &mut b, time)
        };
        tx.lock().unwrap().send(n).map_err(io::Error::other)
    });
    let c = call(&server, lim);
    let (mut o, p) = c.request("POST", "/", "", &[]).unwrap();
    let mut a = p.wait().unwrap();
    let n = both(&mut o, &mut a.body, time);
    println!("request: {n:.0} and {:.0} MB/s", rates.recv().unwrap());
    drop((o, a));
    let c = call(&server, lim);
    let s = c.webtransport("/", "").unwrap();
    let (mut o, mut i) = s.open().unwrap();
    o.write_all(b"x").unwrap();
    let n = both(&mut o, &mut i, time);
    println!("session: {n:.0} and {:.0} MB/s", rates.recv().unwrap());
}
