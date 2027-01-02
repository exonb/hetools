mod client;

use crate::frame::*;
use crate::qpack::{self, Raw};
use crate::sessions::{code_from_wire, code_to_wire};
use crate::types::code;
use crate::*;
use he_h2::Flaw;
use he_quic::coding::{put, take};
use he_quic::{Config, End, Plain, Receiver, Sender, Socket};
use std::io::{self, Read, Write};
use std::net::UdpSocket;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, UNIX_EPOCH};

const LONG: Duration = Duration::from_secs(10);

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
        self.0.wrapping_mul(0x2545f4914f6cdd1d) >> 8
    }

    fn below(&mut self, n: usize) -> usize {
        self.next() as usize % n
    }
}

// ---- fields

fn raw(f: &[(&str, &str)]) -> Raw {
    f.iter().map(|(n, v)| (n.as_bytes().to_vec(), v.as_bytes().to_vec())).collect()
}

#[test]
fn fields_of_the_rfc() {
    // B.1; B.2 and later ones need the table that this side does not have
    assert_eq!(qpack::decode(&hex("0000510b2f696e6465782e68746d6c"), 1000), Ok(Some(raw(&[(":path", "/index.html")]))));
    assert_eq!(qpack::decode(&hex("03811011"), 1000), Err(Flaw::Bad));
    for b in ["3fbd01c00f7777772e6578616d706c652e636f6d", "4a637573746f6d2d6b65790c637573746f6d2d76616c7565", "02", "3fbd01"] {
        assert_eq!(qpack::encoder(&hex(b)), None);
    }
    assert_eq!((qpack::encoder(&[0x20, 0x20]), qpack::encoder(&[0x3f, 0x80]), qpack::encoder(&[])), (Some(2), Some(0), Some(0)));
    // section acknowledgement, increment, and what is allowed: a stream given up
    assert_eq!((qpack::decoder(&[0x84]), qpack::decoder(&[0x01]), qpack::decoder(&[0x48, 0x7f, 0x01, 0x7f])), (None, None, Some(3)));
}

#[test]
fn fields_there_and_back() {
    let f = [(":status", "200"), (":status", "299"), ("content-type", "text/html; charset=utf-8"), ("content-type", "x/y"), ("x-own", "Ünï"), ("x-frame-options", "sameorigin"), ("empty", "")];
    let mut o = Vec::new();
    qpack::encode(f, &mut o);
    assert_eq!(qpack::decode(&o, 1 << 16), Ok(Some(raw(&f))));
    assert_eq!(o[2], 0xc0 | 25, "one byte for what the table has");
    let size: usize = f.iter().map(|f| f.0.len() + f.1.len() + 32).sum();
    assert_eq!((qpack::decode(&o, size).unwrap().is_some(), qpack::decode(&o, size - 1)), (true, Ok(None)));
    let mut d = Dice(5);
    for n in 0..o.len() {
        // (a cut between two fields can not be seen)
        let _ = qpack::decode(&o[..n], 1 << 16);
        for _ in 0..200 {
            let mut x = o.clone();
            x[n] = d.next() as u8;
            let _ = qpack::decode(&x, 1 << 16);
        }
    }
    for bad in ["", "00", "00 00 ff 80", "00 00 ff ff ff ff ff ff ff ff ff ff ff", "00 00 80", "00 00 10", "00 00 00 01 61", "00 00 51 ff", "00 00 51 05 61", "00 00 ff 24"] {
        assert!(qpack::decode(&hex(bad), 1000).is_err(), "{bad}");
    }
    assert_eq!(crate::table::TABLE[98], ("x-frame-options", "sameorigin"));
}

#[test]
fn codes_of_applications() {
    assert_eq!((code_to_wire(0), code_to_wire(0xff)), (0x52e4_a40f_a8db, 0x52e4_a40f_a9e2));
    for n in 0..=255 {
        let w = code_to_wire(n);
        assert!(code_from_wire(w) == Some(n) && !(w - 0x21).is_multiple_of(0x1f));
    }
    for w in [0, 0x20, 0x100, 0x52e4_a40f_a8da, 0x52e4_a40f_a9e3, 0x52e4_a40f_a8f9, u64::MAX] {
        assert_eq!(code_from_wire(w), None);
    }
}

// ---- a server and a client that says what it wants

fn tls() -> Arc<he_tls::Server> {
    static ONE: OnceLock<Arc<he_tls::Server>> = OnceLock::new();
    ONE.get_or_init(|| {
        let identity = he_tls::Identity::self_signed(he_tls::SigningKey::new(), &["localhost"], UNIX_EPOCH, Duration::from_secs(1 << 32)).unwrap();
        Arc::new(he_tls::Server { identity, alpn: vec![ALPN.to_vec()] })
    })
    .clone()
}

fn serve(lim: Limits, f: impl Fn(Ask, Body, Reply) -> io::Result<()> + Send + Sync + 'static) -> Server {
    let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
    Server::new(udp, tls(), None, lim, move |a, b, r| drop(f(a, b, r))).unwrap()
}

/// What most tests ask.
fn site(a: Ask, mut b: Body, r: Reply) -> io::Result<()> {
    let h = &a.head;
    if a.tunnel {
        let mut o = r.accept(Some("chat"))?;
        io::copy(&mut b, &mut o)?;
        return o.finish();
    }
    match h.path.as_str() {
        "/echo" => {
            let mut o = r.begin(200, "x/y", None, "X-Method: echo\r\n")?;
            io::copy(&mut b, &mut o)?;
            o.finish()
        }
        "/late" => {
            let mut all = Vec::new();
            let e = b.read_to_end(&mut all);
            r.send(&he_http::fail(200, &format!("{} {:?}", all.len(), e.map_err(|e| e.kind()))))
        }
        "/say" => r.send(&he_http::fail(200, &format!("{}|{}|{}|{}", h.method, h.header("cookie"), h.header("host"), h.query.get("q").map_or("", |q| q)))),
        "/drop" => Ok(()),
        "/half" => r.begin(200, "x/y", None, "")?.write_all(b"half"),
        "/short" => {
            let mut o = r.begin(200, "x/y", Some(10), "")?;
            assert!(o.write_all(&[0; 11]).is_err());
            Ok(())
        }
        "/none" => {
            let mut o = r.begin(204, "x/y", None, "")?;
            o.write_all(b"goes nowhere")?;
            o.finish()
        }
        "/wrong" => {
            assert!(r.begin(200, "x/y", None, "Bad Name: x\r\n").is_err());
            Ok(())
        }
        _ => r.send(&he_http::fail(404, "not here")),
    }
}

struct Teller {
    _udp: Socket<Plain>,
    s: he_quic::Session,
    control: Sender,
}

fn connect(server: &Server, lim: Config) -> (Socket<Plain>, he_quic::Session) {
    let udp = Socket::new(UdpSocket::bind("127.0.0.1:0").unwrap(), lim, None, None, Plain::default).unwrap();
    let c = he_tls::Client { pins: vec![tls().identity.fingerprint()], any: false, roots: vec![], server_name: Some("localhost".into()), alpn: vec![ALPN.to_vec()] };
    let s = he_quic::Session(udp.connect(&c, server.local_addr().unwrap(), Vec::new()));
    s.connected().unwrap();
    (udp, s)
}

const BOTH: [u64; 4] = [setting::DATAGRAM, 1, setting::WEBTRANSPORT, 1];

impl Teller {
    fn new(server: &Server) -> Teller {
        let (udp, s) = connect(server, Config::default());
        let mut control = s.open_uni().unwrap();
        let mut o = vec![0];
        put_ints(&mut o, SETTINGS, &[&BOTH[..], &[0x1f * 5 + 0x21, 7]].concat());
        control.write_all(&o).unwrap();
        Teller { _udp: udp, s, control }
    }

    fn send(&self, b: &[u8]) -> Receiver {
        let (mut o, i) = self.s.open().unwrap();
        // (the server may have broken it off)
        let _ = o.write_all(b);
        let _ = o.finish();
        i
    }

    fn get(&self, path: &str) -> (u16, Raw, Vec<u8>) {
        answer(self.send(&ask("GET", path, &[])))
    }

    fn ended(&self) -> u64 {
        match self.s.ended(LONG) {
            Some(End::There { app: true, code, .. }) => code,
            e => panic!("{e:?}"),
        }
    }
}

fn headers(f: &[(&str, &str)]) -> Vec<u8> {
    let (mut b, mut o) = (Vec::new(), Vec::new());
    qpack::encode(f.iter().copied(), &mut b);
    put_frame(&mut o, HEADERS, &b);
    o
}

fn ask(method: &str, path: &str, more: &[(&str, &str)]) -> Vec<u8> {
    headers(&[&[(":method", method), (":scheme", "https"), (":authority", "localhost"), (":path", path)], more].concat())
}

fn data(d: &[u8]) -> Vec<u8> {
    let mut o = Vec::new();
    put_frame(&mut o, DATA, d);
    o
}

fn answer(mut r: Receiver) -> (u16, Raw, Vec<u8>) {
    let mut all = Vec::new();
    r.read_to_end(&mut all).unwrap();
    parse(&all)
}

fn parse(mut b: &[u8]) -> (u16, Raw, Vec<u8>) {
    let (mut status, mut fields, mut body) = (0, Raw::new(), Vec::new());
    while let Next::Frame(kind, n, head) = next(b, true) {
        let p = &b[head..head + n as usize];
        b = &b[head + n as usize..];
        match kind {
            HEADERS => {
                assert!(status < 200, "one head");
                fields = qpack::decode(p, 1 << 16).unwrap().unwrap();
                assert_eq!(fields[0].0, b":status");
                status = String::from_utf8_lossy(&fields[0].1).parse().unwrap();
            }
            DATA => body.extend_from_slice(p),
            k => panic!("frame {k}"),
        }
    }
    assert!(b.is_empty());
    (status, fields, body)
}

#[test]
fn requests() {
    let server = serve(Limits::default(), site);
    let c = Teller::new(&server);
    // the server's own stream comes with its settings
    let (_, mut control) = c.s.accept().unwrap();
    let mut b = [0; 3];
    control.read_exact(&mut b).unwrap();
    assert_eq!(b[..2], [0, SETTINGS as u8]);
    let mut all = vec![0; b[2] as usize];
    control.read_exact(&mut all).unwrap();
    let all: Vec<u64> = { let mut r = &all[..]; std::iter::from_fn(|| take(&mut r)).collect() };
    assert_eq!(all, [setting::FIELDS, 1 << 16, setting::CONNECT, 1]);

    let (status, fields, body) = c.get("/nowhere?x");
    assert_eq!((status, &body[..]), (404, &b"not here"[..]));
    assert!(fields.contains(&(b"content-length".to_vec(), b"8".to_vec())) && fields.contains(&(b"cache-control".to_vec(), b"no-store".to_vec())));
    let say = ask("GET", "/say?q=a%20b", &[("cookie", "a=1"), ("cookie", "b=2")]);
    assert_eq!(answer(c.send(&say)).2, b"GET|a=1; b=2|localhost|a b");
    assert_eq!((c.get("/drop").0, c.get("/wrong").0), (500, 500));
    let head = answer(c.send(&ask("HEAD", "/say", &[])));
    assert!(head.0 == 200 && head.2.is_empty());
    assert_eq!((c.get("/none").0, c.get("/none").2.len()), (204, 0));
    for path in ["/half", "/short"] {
        let mut r = c.send(&ask("GET", path, &[]));
        let e = r.read_to_end(&mut Vec::new()).unwrap_err();
        assert!(e.to_string().contains("0x102"), "{e}");
    }
    // a body in many frames, with some between them that mean nothing, and trailers
    let mut d = Dice(3);
    let body: Vec<u8> = (0..300_000).map(|_| d.next() as u8).collect();
    let mut b = [vec![0x21, 3, 1, 2, 3], ask("POST", "/echo", &[("content-length", "300000")])].concat();
    let mut at = 0;
    while at < body.len() {
        let n = d.below(5000).min(body.len() - at);
        b.extend(data(&body[at..at + n]));
        put_frame(&mut b, 0x1f * d.next().min(1000) + 0x21, &body[..d.below(70)]);
        at += n;
    }
    b.extend(headers(&[("x-trailer", "x")]));
    b.extend([0x21, 0]);
    let a = answer(c.send(&b));
    assert!(a.0 == 200 && a.2 == body && a.1.contains(&(b"x-method".to_vec(), b"echo".to_vec())));
}

#[test]
fn large_bodies_at_the_same_time() {
    let server = serve(Limits { stream_window: 1 << 16, headers: 4096, send_buffer: 30_000, ..Limits::default() }, site);
    let c = Teller::new(&server);
    std::thread::scope(|s| {
        for i in 0..12 {
            let c = &c;
            s.spawn(move || {
                let body: Vec<u8> = (0..1_000_000 + i).map(|k: u32| (k * 7 + i) as u8).collect();
                let (mut o, r) = c.s.open().unwrap();
                let b = body.clone();
                let t = s.spawn(move || {
                    o.write_all(&ask("POST", "/echo", &[])).unwrap();
                    b.chunks(77_777).for_each(|p| o.write_all(&data(p)).unwrap());
                    o.finish().unwrap();
                });
                let a = answer(r);
                t.join().unwrap();
                assert!(a.0 == 200 && a.2 == body);
            });
        }
    });
}

/// What is wrong with one request ends only this one.
#[test]
fn faults_of_requests() {
    let server = serve(Limits { headers: 2000, ..Limits::default() }, site);
    let c = Teller::new(&server);
    let post = |n: &str, d: &[u8]| [ask("POST", "/late", &[("content-length", n)]), data(d)].concat();
    let long = "x".repeat(3000);
    let get = |f: &[(&str, &str)]| headers(f);
    let (m, s, a, p) = ((":method", "GET"), (":scheme", "https"), (":authority", "localhost"), (":path", "/"));
    // the last ones only become known when somebody reads the body: he is told, but the stream is broken off before he can answer
    for (what, b, want) in [
        ("nothing", vec![], code::INCOMPLETE),
        ("no request", vec![0x21, 0], code::INCOMPLETE),
        ("no path", get(&[m, s, a]), code::MESSAGE),
        ("a path twice", get(&[m, s, a, p, p]), code::MESSAGE),
        ("late pseudo field", get(&[m, s, a, ("x", "y"), p]), code::MESSAGE),
        ("an answer", get(&[m, s, a, p, (":status", "200")]), code::MESSAGE),
        ("a field of a connection", ask("GET", "/", &[("connection", "close")]), code::MESSAGE),
        ("capitals", ask("GET", "/", &[("Accept", "x")]), code::MESSAGE),
        ("a line break", ask("GET", "/", &[("x", "a\nb")]), code::MESSAGE),
        ("two hosts", ask("GET", "/", &[("host", "other")]), code::MESSAGE),
        ("a bad length", ask("POST", "/late", &[("content-length", "-1")]), code::MESSAGE),
        ("a body too short", post("5", b"1234"), code::MESSAGE),
        ("a body too long", post("5", b"123456"), code::MESSAGE),
        ("bad trailers", [ask("POST", "/late", &[]), headers(&[(":path", "/")])].concat(), code::MESSAGE),
    ] {
        let e = c.send(&b).read_to_end(&mut Vec::new()).expect_err(what);
        assert!(e.to_string().contains(&format!("{want:#x}")), "{what}: {e}");
    }
    assert_eq!(answer(c.send(&ask("GET", "/", &[("x", &long)]))).0, 431);
    assert_eq!(answer(c.send(&ask("GET", "/", &[("x", &"&".repeat(1960))]))).0, 431, "it is short only on the way");
    assert_eq!(answer(c.send(&headers(&[(":method", "CONNECT"), (":authority", "a:1")]))).0, 501);
    assert_eq!(answer(c.send(&post("5", b"12345"))).2, b"5 Ok(5)");
    assert_eq!(c.get("/say").0, 200);
}

/// What breaks the connection, by what is sent on a stream both ways, or on one that begins with its type.
#[test]
fn faults_of_connections() {
    let server = serve(Limits { sessions: 2, ..Limits::default() }, site);
    let get = ask("GET", "/late", &[]);
    let settings = |v: &[u64]| {
        let mut o = Vec::new();
        put_ints(&mut o, SETTINGS, v);
        o
    };
    let ints = |k: u64, v: &[u64]| {
        let mut o = Vec::new();
        put_ints(&mut o, k, v);
        o
    };
    let control = |rest: Vec<u8>| [vec![0], settings(&[]), rest].concat();
    let bidi = [
        ("a body before the head", data(b"x"), code::FRAME_UNEXPECTED),
        ("settings on a request", settings(&[]), code::FRAME_UNEXPECTED),
        ("a frame of HTTP/2", [get.clone(), vec![8, 0]].concat(), code::FRAME_UNEXPECTED),
        ("a push promise", vec![5, 1, 0], code::FRAME_UNEXPECTED),
        ("a head of nothing", vec![1, 0], code::DECOMPRESSION),
        ("a dynamic table", vec![1, 3, 2, 0, 0x80], code::DECOMPRESSION),
        ("half a frame header", [get.clone(), vec![0]].concat(), code::FRAME),
        ("half a frame", [get.clone(), vec![0, 5, 1]].concat(), code::FRAME),
        ("half a head", get[..get.len() - 1].to_vec(), code::FRAME),
        ("data after the trailers", [get.clone(), headers(&[("x", "y")]), data(b"x")].concat(), code::FRAME_UNEXPECTED),
        ("trailers twice", [get.clone(), headers(&[("x", "y")]), headers(&[("x", "y")])].concat(), code::FRAME_UNEXPECTED),
        ("a session that is no request", vec![0x40, 0x41, 2], code::ID),
    ];
    let uni = [
        ("no settings", [vec![0], ints(GOAWAY, &[0])].concat(), code::MISSING_SETTINGS),
        ("settings twice", control(settings(&[])), code::FRAME_UNEXPECTED),
        ("a setting twice", [vec![0], settings(&[6, 1, 6, 1])].concat(), code::SETTINGS),
        ("a setting of HTTP/2", [vec![0], settings(&[4, 1])].concat(), code::SETTINGS),
        ("neither 0 nor 1", [vec![0], settings(&[0x33, 2])].concat(), code::SETTINGS),
        ("half a setting", [vec![0], settings(&[6])].concat(), code::FRAME),
        ("data on the control stream", control(data(b"x")), code::FRAME_UNEXPECTED),
        ("a head on the control stream", control(get.clone()), code::FRAME_UNEXPECTED),
        ("endless settings", vec![0, 4, 0x80, 1, 0, 0], code::EXCESSIVE_LOAD),
        ("fewer pushes", control([ints(MAX_PUSH, &[5]), ints(MAX_PUSH, &[4])].concat()), code::ID),
        ("a push given up", control(ints(CANCEL_PUSH, &[0])), code::ID),
        ("a frame too long", control(ints(GOAWAY, &[1, 1])), code::FRAME),
        ("a frame too short", control(vec![7, 0]), code::FRAME),
        ("a priority of nothing", control(ints(PRIORITY, &[2])), code::ID),
        ("a priority of a push", control(ints(PRIORITY_PUSH, &[2])), code::ID),
        ("a push", vec![1, 0], code::STREAM_CREATION),
        ("an entry of a table", vec![2, 0x4a, 0x61], code::ENCODER_STREAM),
        ("a table", vec![2, 0x3f, 0x01], code::ENCODER_STREAM),
        ("an acknowledgement", vec![3, 0x80], code::DECODER_STREAM),
        ("an increment", vec![3, 1], code::DECODER_STREAM),
        ("a session that is no request", vec![0x40, 0x54, 1], code::ID),
    ];
    for (what, b, want) in bidi {
        let c = Teller::new(&server);
        let _r = c.send(&b);
        assert_eq!(c.ended(), want, "{what}");
    }
    for (what, b, want) in uni {
        let (_udp, s) = connect(&server, Config::default());
        let mut o = s.open_uni().unwrap();
        o.write_all(&b).unwrap();
        assert!(matches!(s.ended(LONG), Some(End::There { app: true, code, .. }) if code == want), "{what}: {:?}", s.ended(LONG));
    }
    // streams that have to stay, and that may be there once
    for finish in [true, false] {
        let mut c = Teller::new(&server);
        assert_eq!(c.get("/say").0, 200);
        c.control = c.s.open_uni().map(|o| std::mem::replace(&mut c.control, o)).map(|o| if finish { o.finish().unwrap() } else { o.reset(1) }).and_then(|()| c.s.open_uni()).unwrap();
        assert_eq!(c.ended(), code::CLOSED_CRITICAL);
    }
    let c = Teller::new(&server);
    let mut again = c.s.open_uni().unwrap();
    again.write_all(&control(vec![])).unwrap();
    assert_eq!(c.ended(), code::STREAM_CREATION);
    let c = Teller::new(&server);
    c.s.accept().unwrap().1.stop(1);
    assert_eq!(c.ended(), code::CLOSED_CRITICAL);
    let c = Teller::new(&server);
    c.s.send_datagram(vec![0xff]).unwrap();
    assert_eq!(c.ended(), code::DATAGRAM);
    // an unknown stream is not wanted, and no more
    let c = Teller::new(&server);
    let mut o = c.s.open_uni().unwrap();
    o.write_all(&[0x21, 1, 2, 3]).unwrap();
    assert_eq!(c.get("/say").0, 200);
    // the server stands
    assert_eq!(Teller::new(&server).get("/say").0, 200);
}

#[test]
fn damaged_and_cut() {
    let server = serve(Limits { sessions: 2, burst: 1 << 20, ..Limits::default() }, site);
    let whole = [ask("POST", "/late", &[("content-length", "5"), ("priority", "u=1, i")]), data(b"12345"), headers(&[("x", "y")]), vec![0x21, 1, 0]].concat();
    let mut d = Dice(9);
    let mut c = Teller::new(&server);
    for i in 0..whole.len() * 6 {
        let mut b = whole.clone();
        if i < b.len() {
            b.truncate(i);
        } else {
            let n = b.len();
            b[i % n] = d.next() as u8;
        }
        let mut r = c.send(&b);
        // it answers, breaks off or ends the connection, but it says something
        if r.read_to_end(&mut Vec::new()).is_err() && c.s.ended(Duration::from_millis(2)).is_some() {
            c = Teller::new(&server);
        }
    }
    let mut control = vec![0];
    put_ints(&mut control, SETTINGS, &[6, 100, 0x33, 1, 0x21, 5]);
    put_ints(&mut control, MAX_PUSH, &[7]);
    put_frame(&mut control, PRIORITY, b"\x00u=2,i;x");
    let ends: Vec<_> = (0..control.len() * 8)
        .map(|i| {
            let (udp, s) = connect(&server, Config::default());
            let mut b = control.clone();
            let n = b.len();
            b[i % n] = d.next() as u8;
            let mut o = s.open_uni().unwrap();
            let _ = o.write_all(&b);
            (udp, s, o)
        })
        .collect();
    drop(ends);
    assert_eq!(Teller::new(&server).get("/say").0, 200);
}

#[test]
fn a_tunnel() {
    let server = serve(Limits::default(), site);
    let c = Teller::new(&server);
    let (mut o, mut r) = c.s.open().unwrap();
    let up = [(":method", "CONNECT"), (":protocol", "websocket"), (":scheme", "https"), (":authority", "localhost"), (":path", "/ws"), ("sec-websocket-version", "13")];
    o.write_all(&headers(&up)).unwrap();
    let mut got = Vec::new();
    for word in [&b"hello"[..], b"again"] {
        o.write_all(&data(word)).unwrap();
        while !got.ends_with(word) {
            let mut b = [0; 100];
            let n = r.read(&mut b).unwrap();
            assert!(n > 0);
            got.extend_from_slice(&b[..n]);
        }
    }
    o.finish().unwrap();
    r.read_to_end(&mut got).unwrap();
    let a = parse(&got);
    assert!(a.0 == 200 && a.2 == b"helloagain" && a.1.contains(&(b"sec-websocket-protocol".to_vec(), b"chat".to_vec())) && a.1.len() == 2);
    // not without leave, and no session where there are none
    let web = [&[(":method", "CONNECT"), (":protocol", "webtransport")], &up[2..5]].concat();
    assert_eq!(answer(c.send(&headers(&web))).0, 501);
    let server = serve(Limits { websocket: false, ..Limits::default() }, site);
    let c = Teller::new(&server);
    let e = c.send(&headers(&up)).read_to_end(&mut Vec::new()).unwrap_err();
    assert!(e.to_string().contains("0x10e"));
}

#[test]
fn waits_to_be_told() {
    let server = serve(Limits::default(), site);
    let c = Teller::new(&server);
    let (mut o, mut r) = c.s.open().unwrap();
    o.write_all(&ask("POST", "/late", &[("expect", "100-continue")])).unwrap();
    let want = headers(&[(":status", "100")]);
    let mut b = vec![0; want.len()];
    r.read_exact(&mut b).unwrap();
    assert_eq!(b, want);
    o.write_all(&data(b"body")).unwrap();
    o.finish().unwrap();
    assert_eq!(answer(r).2, b"4 Ok(4)");
}

/// More at once than allowed is turned away; a client that gives up all the time is sent away.
#[test]
fn too_much() {
    let (open, most) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (o2, m2) = (open.clone(), most.clone());
    let server = serve(Limits { streams: 5, burst: 60, per_second: 1, ..Limits::default() }, move |_, mut b, r| {
        m2.fetch_max(o2.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
        let e = io::copy(&mut b, &mut io::sink()).map(|_| ());
        o2.fetch_sub(1, Ordering::SeqCst);
        e.and_then(|()| r.send(&he_http::fail(200, "")))
    });
    let c = Teller::new(&server);
    let mut n = 0;
    while n < 300 && c.s.ended(Duration::from_millis(0)).is_none() {
        let Ok((mut o, r)) = c.s.open() else { break };
        let _ = o.write_all(&ask("POST", "/", &[]));
        o.reset(code::CANCELLED);
        drop(r);
        n += 1;
    }
    assert_eq!(c.ended(), code::EXCESSIVE_LOAD);
    assert!((60..70).contains(&n) && most.load(Ordering::SeqCst) <= 5, "{n}");
}

#[test]
fn a_client_that_takes_nothing() {
    let (tx, rx) = std::sync::mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let server = serve(Limits { send_buffer: 20_000, stall: Duration::from_millis(200), ..Limits::default() }, move |_, _, r| {
        let mut o = r.begin(200, "x/y", None, "")?;
        let e = loop {
            if let Err(e) = o.write_all(&[0; 10_000]) {
                break e.kind();
            }
        };
        tx.lock().unwrap().send(e).unwrap();
        Ok(())
    });
    let (_udp, s) = connect(&server, Config { stream_window: 50_000, ..Config::default() });
    let (mut o, r) = s.open().unwrap();
    o.write_all(&ask("GET", "/", &[])).unwrap();
    assert_eq!(rx.recv_timeout(LONG), Ok(io::ErrorKind::TimedOut));
    // one that goes away
    let (_udp, s) = connect(&server, Config::default());
    let (mut o, mut r2) = s.open().unwrap();
    o.write_all(&ask("GET", "/", &[])).unwrap();
    r2.read_exact(&mut [0; 50_000]).unwrap();
    s.close(code::NO_ERROR, "");
    assert_eq!(rx.recv_timeout(LONG), Ok(io::ErrorKind::ConnectionAborted));
    drop(r);
}

#[test]
fn taking_leave() {
    let server = serve(Limits::default(), site);
    let c = Teller::new(&server);
    let idle = Teller::new(&server);
    let (_, mut control) = c.s.accept().unwrap();
    let (mut o, r) = c.s.open().unwrap();
    o.write_all(&ask("POST", "/late", &[])).unwrap();
    // (so that it is there)
    assert_eq!(c.get("/say").0, 200);
    assert_eq!(server.connections(), 2);
    let t = std::thread::spawn(move || server.leave(LONG));
    let mut b = [0; 100];
    let mut all = Vec::new();
    while !all.ends_with(&[7, 1, 8]) {
        let n = control.read(&mut b).unwrap();
        all.extend_from_slice(&b[..n]);
    }
    assert_eq!(idle.ended(), code::NO_ERROR);
    let e = c.send(&ask("GET", "/say", &[])).read_to_end(&mut Vec::new()).unwrap_err();
    assert!(e.to_string().contains("0x10b"));
    o.write_all(&data(b"the last")).unwrap();
    o.finish().unwrap();
    assert_eq!(answer(r).2, b"8 Ok(8)");
    assert_eq!(c.ended(), code::NO_ERROR);
    t.join().unwrap();
}

// ---- WebTransport

const WEB: [(&str, &str); 5] = [(":method", "CONNECT"), (":protocol", "webtransport"), (":scheme", "https"), (":authority", "localhost"), (":path", "/room")];

fn head_of(kind: u64, session: u64) -> Vec<u8> {
    let mut o = Vec::new();
    put(&mut o, kind);
    put(&mut o, session);
    o
}

fn close(code: u32, why: &[u8]) -> Vec<u8> {
    let mut o = Vec::new();
    put_frame(&mut o, capsule::CLOSE, &[&code.to_be_bytes()[..], why].concat());
    o
}

/// The server's sessions go to the test.
fn rooms(lim: Limits) -> (Server, std::sync::mpsc::Receiver<Session>) {
    let (tx, rx) = std::sync::mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let server = serve(Limits { sessions: 2, ..lim }, move |a, mut b, r| {
        assert!(a.tunnel && a.head.header("upgrade") == "webtransport" && b.read(&mut [0; 9])? == 0);
        if a.head.path == "/closed" {
            return r.send(&he_http::fail(403, "no"));
        }
        tx.lock().unwrap().send(r.webtransport()?).unwrap();
        Ok(())
    });
    (server, rx)
}

fn read_all(r: &mut impl Read) -> Vec<u8> {
    let mut all = Vec::new();
    r.read_to_end(&mut all).unwrap();
    all
}

#[test]
fn a_session() {
    let (server, news) = rooms(Limits::default());
    let c = Teller::new(&server);
    let (mut o, mut r) = c.s.open().unwrap();
    // a stream and a datagram overtake the request
    let mut early = c.s.open_uni().unwrap();
    early.write_all(&[head_of(stream::SESSION, 0), b"early".to_vec()].concat()).unwrap();
    early.finish().unwrap();
    c.s.send_datagram(vec![0, 7, 7]).unwrap();
    o.write_all(&headers(&WEB)).unwrap();
    let s = news.recv_timeout(LONG).unwrap();
    let want = headers(&[(":status", "200"), ("sec-webtransport-http3-draft", "draft02")]);
    let mut b = vec![0; want.len()];
    r.read_exact(&mut b).unwrap();
    assert_eq!(b, want);
    assert_eq!(read_all(&mut s.accept_uni().unwrap()), b"early");
    assert_eq!(s.recv_datagram().unwrap(), [7, 7]);
    // streams both ways from both sides
    let (mut co, mut ci) = c.s.open().unwrap();
    co.write_all(&[head_of(SESSION_BIDI, 0), b"ask".to_vec()].concat()).unwrap();
    co.finish().unwrap();
    let (mut so, mut si) = s.accept().unwrap();
    assert_eq!(read_all(&mut si), b"ask");
    so.write_all(b"answer").unwrap();
    so.finish().unwrap();
    assert_eq!(read_all(&mut ci), b"answer");
    let _control = c.s.accept().unwrap();
    let from = |both: bool| {
        let (o, mut i) = c.s.accept().unwrap();
        let mut b = [0; 3];
        i.read_exact(&mut b).unwrap();
        assert_eq!((o.is_some(), &b[..]), (both, &head_of(if both { SESSION_BIDI } else { stream::SESSION }, 0)[..]));
        (o, i)
    };
    let mut so = s.open_uni().unwrap();
    so.write_all(b"one way").unwrap();
    so.finish().unwrap();
    assert_eq!(read_all(&mut from(false).1), b"one way");
    let (mut so, mut si) = s.open().unwrap();
    so.write_all(b"both").unwrap();
    so.finish().unwrap();
    let (co, mut ci) = from(true);
    assert_eq!(read_all(&mut ci), b"both");
    co.unwrap().reset(code_to_wire(77));
    assert!(si.read(&mut [0; 9]).unwrap_err().to_string().contains("code 77"));
    // datagrams
    s.send_datagram(b"dg").unwrap();
    assert_eq!(c.s.recv_datagram().unwrap(), b"\0dg");
    let most = s.datagram_max();
    assert!(most > 1100 && s.send_datagram(&vec![0; most + 1]).is_err());
    // another capsule in pieces, a datagram as a capsule, then the end
    let caps = [vec![0x40, 0x99, 3, 1, 2, 3], vec![0, 2, 9, 9], close(1234, "Schluß".as_bytes())].concat();
    let waits = { let s = s.clone(); std::thread::spawn(move || (s.accept().is_err(), s.recv_datagram(), s.recv_datagram().is_err())) };
    let (mut so, _si) = s.open().unwrap();
    caps.iter().for_each(|b| o.write_all(&data(&[*b])).unwrap());
    assert_eq!(s.ended(), Some((1234, "Schluß".into())));
    let w = waits.join().unwrap();
    assert!(w.0 && w.1.unwrap() == [9, 9] && w.2);
    assert!(so.write(b"x").is_err() && s.open().is_err() && s.send_datagram(b"x").is_err());
    r.read_to_end(&mut Vec::new()).unwrap();
    // the connection goes on, and a session that ended makes room
    drop((s, so));
    for end in 0..5 {
        let (mut o, mut r) = c.s.open().unwrap();
        o.write_all(&headers(&WEB)).unwrap();
        let s = news.recv_timeout(LONG).unwrap();
        match end {
            0 => o.finish().unwrap(),
            1 => o.reset(5),
            2 => {
                s.close(9, &"ü".repeat(600));
                let a = parse(&read_all(&mut r));
                assert_eq!(a.2, close(9, "ü".repeat(512).as_bytes()));
                assert_eq!(s.ended(), Some((9, "ü".repeat(512))));
                continue;
            }
            3 => {
                drop(s);
                r.read_to_end(&mut Vec::new()).unwrap();
                continue;
            }
            _ => {
                // the longest message is 1024 bytes
                o.write_all(&data(&close(1, &[b'x'; 1025]))).unwrap();
            }
        }
        assert_eq!(s.ended(), Some((0, String::new())), "{end}");
    }
}

#[test]
fn sessions_and_their_limits() {
    let (server, news) = rooms(Limits { session_streams: 3, ..Limits::default() });
    // settings come after the request
    let (_udp, s) = connect(&server, Config::default());
    let (mut o, _r) = s.open().unwrap();
    o.write_all(&headers(&WEB)).unwrap();
    assert!(news.recv_timeout(Duration::from_millis(50)).is_err());
    let mut control = s.open_uni().unwrap();
    let mut b = vec![0];
    put_ints(&mut b, SETTINGS, &BOTH);
    control.write_all(&b).unwrap();
    let one = news.recv_timeout(LONG).unwrap();
    // a second one, and no third
    let (mut o2, _r2) = s.open().unwrap();
    o2.write_all(&headers(&WEB)).unwrap();
    let two = news.recv_timeout(LONG).unwrap();
    let (mut o3, r3) = s.open().unwrap();
    o3.write_all(&headers(&WEB)).unwrap();
    assert_eq!(answer(r3).0, 429);
    // streams of one do not come to the other; those of none are broken off
    let mut u = s.open_uni().unwrap();
    u.write_all(&[head_of(stream::SESSION, 4), b"2".to_vec()].concat()).unwrap();
    u.finish().unwrap();
    assert_eq!(read_all(&mut two.accept_uni().unwrap()), b"2");
    let (mut lost, mut l) = s.open().unwrap();
    lost.write_all(&head_of(SESSION_BIDI, 8)).unwrap();
    assert!(l.read(&mut [0; 9]).unwrap_err().to_string().contains("0x3994bd84"));
    // the end of a session takes its streams with it, not those of the other
    let (mut a, mut ai) = s.open().unwrap();
    a.write_all(&head_of(SESSION_BIDI, 0)).unwrap();
    let (mut b, mut bi) = s.open().unwrap();
    b.write_all(&head_of(SESSION_BIDI, 4)).unwrap();
    let held = one.accept().unwrap();
    let mut other = two.accept().unwrap();
    one.close(0, "");
    assert!(ai.read(&mut [0; 9]).unwrap_err().to_string().contains("0x170d7b68"));
    other.0.write_all(b"alive").unwrap();
    bi.read_exact(&mut [0; 5]).unwrap();
    drop(held);
    // no session without the settings for it, and a refusal is an answer
    let (_udp, s) = connect(&server, Config::default());
    let mut control = s.open_uni().unwrap();
    control.write_all(&[0, 4, 0]).unwrap();
    let (mut o, mut r) = s.open().unwrap();
    o.write_all(&headers(&WEB)).unwrap();
    assert!(r.read(&mut [0; 9]).unwrap_err().to_string().contains("0x10e"));
    let c = Teller::new(&server);
    let no = [&WEB[..4], &[(":path", "/closed")]].concat();
    assert_eq!(answer(c.send(&headers(&no))).0, 403);
}
