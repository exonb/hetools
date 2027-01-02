//! The client's side: the state machine against frames made by hand, the driver against our own server.
use super::*;
use crate::{serve, Ask, Body, Call, Client, Out, Pending, Reply};
use std::io::{self, Cursor, ErrorKind, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::thread::JoinHandle;

fn call<'a>(method: &'a str, path: &'a str) -> Call<'a> {
    Call { method, scheme: "http", authority: "x.org", path, headers: &[] }
}

// ---- the state machine

struct Server {
    conn: Conn,
    greeted: bool,
    dec: Decoder,
}

impl Server {
    /// The client under test with these settings of its server, and `n` requests without an end under way.
    fn new(set: &[(u16, u32)], n: usize) -> Server {
        let mut s = Server { conn: Conn::client(Limits { headers: 2000, ..Limits::default() }), greeted: false, dec: Decoder::new(4096) };
        s.send(&settings(set));
        assert!((0..n).all(|_| s.conn.request(call("POST", "/up"), false).is_ok()));
        s.told();
        s
    }

    fn send(&mut self, b: &[u8]) -> Vec<String> {
        let (n, ev) = self.conn.receive(b, Instant::now());
        assert_eq!(n, b.len());
        ev.into_iter().map(owned).collect()
    }

    fn told(&mut self) -> Vec<String> {
        let (mut all, mut o) = (vec![], vec![]);
        while let Some(t) = self.conn.turn(&mut o) {
            if let Turn::Data { len, .. } = t {
                o.resize(o.len() + len, 0);
            }
        }
        assert!(std::mem::replace(&mut self.greeted, true) || o.starts_with(PREFACE));
        let mut b = o.strip_prefix(&PREFACE[..]).unwrap_or(&o);
        while let Some(f) = Frame::read(b).unwrap() {
            b = &b[9 + f.payload.len()..];
            let end = if matches!(f.kind, DATA | HEADERS) && f.has(END_STREAM) { " end" } else { "" };
            all.push(match f.kind {
                DATA => format!("data {} {}{end}", f.id, f.payload.len()),
                HEADERS => {
                    let h = unpack(&mut self.dec, f.payload).unwrap();
                    let words: Vec<_> = h.iter().map(|(_, v)| String::from_utf8_lossy(v)).collect();
                    format!("head {} {}{end}", f.id, words.join(" "))
                }
                RST_STREAM => format!("reset {} {:?}", f.id, Code::from(be32(f.payload))),
                GOAWAY => format!("away {} {:?}", be32(f.payload), Code::from(be32(&f.payload[4..]))),
                k => format!("frame {k} {}", f.flags),
            });
        }
        all
    }
}

fn head(id: u32, flags: u8, fields: &[(&str, &str)]) -> Vec<u8> {
    frame(HEADERS, END_HEADERS | flags, id, &plain(fields))
}

const OK: (&str, &str) = (":status", "200");

#[test]
fn a_request_goes_out() {
    let mut s = Server { conn: Conn::client(Limits::default()), greeted: false, dec: Decoder::new(4096) };
    // one may go before the server has said anything
    let c = Call { headers: &[("content-length", "3"), ("x-a", "b")], ..call("POST", "/a?b=c") };
    assert_eq!((s.conn.request(c, false), s.conn.room()), (Ok((1, Some(3))), Ok(false)));
    s.conn.offer(1, 3, true).unwrap();
    assert_eq!(s.told(), ["frame 4 0", "frame 8 0", "head 1 POST http x.org /a?b=c 3 b", "data 1 3 end"]);
    s.send(&settings(&[(MAX_CONCURRENT_STREAMS, 3)]));
    assert_eq!(s.conn.request(call("GET", "/"), true), Ok((3, None)));
    // one that is given up before it went out leaves no trace but its number
    assert_eq!(s.conn.request(call("GET", "/no"), true), Ok((5, None)));
    assert_eq!((s.conn.room(), s.conn.request(call("GET", "/"), true)), (Ok(false), Err(Denied::Misuse)));
    s.conn.reset(5, Code::Cancel);
    s.conn.release(5);
    assert_eq!(s.conn.request(call("HEAD", "/7"), true), Ok((7, None)));
    assert_eq!(s.told(), ["frame 4 1", "head 3 GET http x.org / end", "head 7 HEAD http x.org /7 end"]);
    let got = s.send(&[head(1, 0, &[OK]), head(3, 0, &[(":status", "100")]), head(3, 0, &[(":status", "204"), ("content-length", "5")]), frame(DATA, END_STREAM, 3, b""), head(7, END_STREAM, &[OK, ("content-length", "5")]), frame(DATA, 0, 1, b"abc"), head(1, END_STREAM, &[("x-sum", "1")])].concat());
    assert_eq!(got, ["answer 1 200 false", "answer 3 204 false", "data 3  true", "answer 7 200 true", "data 1 abc false", "data 1  true"]);
    assert!(s.conn.idle() && !s.conn.over());
    s.conn.leave();
    assert_eq!((s.conn.room(), s.told(), s.conn.over()), (Err(Denied::Gone), vec!["away 0 None".to_string()], true));
}

#[test]
fn requests_that_may_not_be_sent() {
    let mut s = Server::new(&[], 0);
    let g = call("GET", "/");
    let bad = [
        call("", "/"),
        call("G T", "/"),
        call("CONNECT", "/"),
        call("GET", ""),
        call("GET", "*"),
        call("GET", "/a b"),
        call("GET", "/a\r\nb: c"),
        Call { scheme: "", ..g },
        Call { authority: "me@x.org", ..g },
        Call { headers: &[("X-A", "b")], ..g },
        Call { headers: &[("a", "b\nc")], ..g },
        Call { headers: &[(":path", "/")], ..g },
        Call { headers: &[("connection", "close")], ..g },
        Call { headers: &[("content-length", "5")], ..g },
        Call { headers: &[("content-length", "x")], ..g },
    ];
    for c in bad {
        assert_eq!(s.conn.request(c, true), Err(Denied::Misuse), "{c:?}");
    }
    assert!(s.told().is_empty());
}

#[test]
fn errors_of_a_server() {
    use Code::*;
    let away = |code| format!("away 0 {code:?}");
    let reset = |code| format!("reset 1 {code:?}");
    let long = "x".repeat(2000);
    let cases: Vec<(&str, Vec<u8>, String)> = vec![
        ("data before the answer", frame(DATA, 0, 1, b"x"), reset(Protocol)),
        ("no status", head(1, 0, &[("a", "b")]), reset(Protocol)),
        ("nothing", head(1, 0, &[]), reset(Protocol)),
        ("two", head(1, 0, &[OK, OK]), reset(Protocol)),
        ("late", head(1, 0, &[("a", "b"), OK]), reset(Protocol)),
        ("four digits", head(1, 0, &[(":status", "2000")]), reset(Protocol)),
        ("no number", head(1, 0, &[(":status", "+20")]), reset(Protocol)),
        ("99", head(1, 0, &[(":status", "099")]), reset(Protocol)),
        ("101", head(1, 0, &[(":status", "101")]), reset(Protocol)),
        ("100 and an end", head(1, END_STREAM, &[(":status", "100")]), reset(Protocol)),
        ("a request", head(1, 0, &[OK, (":path", "/")]), reset(Protocol)),
        ("a field in capitals", head(1, 0, &[OK, ("A", "b")]), reset(Protocol)),
        ("a field of HTTP/1.1", head(1, 0, &[OK, ("transfer-encoding", "chunked")]), reset(Protocol)),
        ("two lengths", head(1, 0, &[OK, ("content-length", "1"), ("content-length", "2")]), reset(Protocol)),
        ("a length and an end", head(1, END_STREAM, &[OK, ("content-length", "1")]), reset(Protocol)),
        ("more than the length", [head(1, 0, &[OK, ("content-length", "1")]), frame(DATA, 0, 1, b"ab")].concat(), reset(Protocol)),
        ("a body with 304", [head(1, 0, &[(":status", "304")]), frame(DATA, 0, 1, b"ab")].concat(), reset(Protocol)),
        ("two answers", [head(1, 0, &[OK]), head(1, 0, &[OK])].concat(), reset(Protocol)),
        ("a long head", head(1, 0, &[OK, ("a", &long)]), reset(Calm)),
        ("an answer to nothing", head(3, 0, &[OK]), away(Protocol)),
        ("an answer on 2", head(2, 0, &[OK]), away(Protocol)),
        ("data on 2", frame(DATA, 0, 2, b"x"), away(Protocol)),
        ("a push", frame(PUSH_PROMISE, END_HEADERS, 1, &[0, 0, 0, 2]), away(Protocol)),
        ("push allowed", settings(&[(ENABLE_PUSH, 1)]), away(Protocol)),
        ("a priority update", frame(PRIORITY_UPDATE, 0, 0, &[0, 0, 0, 1]), away(Protocol)),
        ("a head that does not decode", frame(HEADERS, END_HEADERS, 1, &[0x80]), away(Compression)),
        ("a window on a stream to come", window(3, 5), away(Protocol)),
    ];
    for (what, b, told) in cases {
        let mut s = Server::new(&[], 1);
        s.send(&b);
        assert_eq!(s.told(), [told], "{what}");
    }
    // not with settings first
    let mut c = Conn::client(Limits::default());
    c.receive(&frame(PING, 0, 0, &[0; 8]), Instant::now());
    assert_eq!(c.failed(), Some(Protocol));
}

#[test]
fn a_server_that_goes() {
    let mut s = Server::new(&[], 3);
    let away = |last: u8, code: u8| frame(GOAWAY, 0, 0, &[0, 0, 0, last, 0, 0, 0, code]);
    assert_eq!(s.send(&away(3, 0)), ["reset 5 Refused"]);
    assert_eq!((s.conn.room(), s.conn.parted(), s.conn.over()), (Err(Denied::Gone), Some(Code::None), false));
    s.conn.offer(1, 1, true).unwrap();
    s.conn.offer(3, 0, true).unwrap();
    s.send(&[head(1, END_STREAM, &[OK]), head(3, END_STREAM, &[OK])].concat());
    s.told();
    assert!(s.conn.over() && s.conn.failed().is_none());
}

/// What a server may send to six requests.
fn transcript() -> Vec<u8> {
    let mut enc = Encoder::new(4096);
    let mut b = settings(&[(INITIAL_WINDOW_SIZE, 1000), (MAX_CONCURRENT_STREAMS, 100)]);
    for id in [1, 3, 5] {
        let mut h = vec![];
        for (n, v) in [(":status", "200"), ("content-type", "x/y"), ("x-kept", "value"), ("content-length", "10")] {
            enc.put(&mut h, n.as_bytes(), v.as_bytes(), Keep::Yes);
        }
        b.extend(head(id, 0, &[(":status", "103"), ("link", "x")]));
        b.extend(frame(HEADERS, 0, id, &h[..2]));
        b.extend(frame(CONTINUATION, END_HEADERS, id, &h[2..]));
        b.extend(frame(DATA, PADDED, id, b"\x02hello\0\0"));
        b.extend(window(id, 5000));
        b.extend(window(0, 5000));
        b.extend(frame(PING, 0, 0, b"12345678"));
        b.extend(frame(DATA, (id == 3) as u8, id, b"world"));
    }
    b.extend(head(1, END_STREAM, &[("x-sum", "1")]));
    b.extend(frame(RST_STREAM, 0, 5, &[0; 4]));
    b.extend(frame(GOAWAY, 0, 0, &[0; 8]));
    b
}

fn client_anyway(b: &[u8]) {
    let mut c = Conn::client(Limits { headers: 2000, ..Limits::default() });
    let mut o = vec![];
    for p in [&b[..b.len().min(21)], b] {
        let (_, ev) = c.receive(p, Instant::now());
        for e in ev {
            match e {
                Event::Data { id, data, .. } => c.consumed(id, data.len()),
                Event::Reset { id, .. } => c.release(id),
                _ => {}
            }
        }
        for i in 0..4 {
            if let Ok((id, _)) = c.request(call("POST", "/"), i == 3) {
                let _ = c.offer(id, 3000, i != 2);
            }
        }
        while c.turn(&mut o).is_some() {
            assert!(o.len() < 100_000);
            o.clear();
        }
    }
    (0..12).for_each(|id| c.release(id));
}

/// `f` with the transcript damaged at every position, and cut there.
fn damaged(step: usize, mut f: impl FnMut(&[u8])) {
    let (mut b, mut d) = (transcript(), Dice(5));
    for i in (0..b.len()).step_by(step) {
        for v in [0, 1, 0xff, b[i] ^ 1, b[i] ^ 4, b[i] ^ 8, b[i] ^ 32, d.next(256) as u8] {
            let old = std::mem::replace(&mut b[i], v);
            f(&b);
            b[i] = old;
        }
        f(&b[..i]);
        f(&[&b[..i], &b[i + 1..]].concat());
    }
}

#[test]
fn damaged_answers() {
    damaged(1, |b| {
        // the settings are eaten first, so that the rest meets open streams
        client_anyway(b);
        client_anyway(&[&settings(&[]), b].concat());
    });
    let mut d = Dice(9);
    for _ in 0..4000 {
        let mut x = settings(&[]);
        x.extend(frame(PING, 0, 0, &[0; 3 + 5]));
        for _ in 0..12 {
            let n = [0, 4, 5, 6, 8, d.next(40)][d.next(6)];
            let p: Vec<u8> = (0..n).map(|_| [0, 1, 0x88, 0x89, 0x40, 0x5c, d.next(256) as u8][d.next(7)]).collect();
            x.extend(frame(d.next(18) as u8, d.next(256) as u8, d.next(8) as u32, &p));
        }
        client_anyway(&x);
    }
}

// ---- the driver

/// Runs `f` in a thread; it must not take longer than a test may.
fn in_time<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = channel();
    std::thread::spawn(move || tx.send(f()));
    rx.recv_timeout(Duration::from_secs(30)).expect("it hangs, or has panicked")
}

fn sockets() -> (TcpStream, TcpStream) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let c = TcpStream::connect(l.local_addr().unwrap()).unwrap();
    let (s, _) = l.accept().unwrap();
    [&c, &s].iter().for_each(|x| x.set_nodelay(true).unwrap());
    (c, s)
}

type Served = JoinHandle<io::Result<()>>;

fn pair(server: Limits, client: Limits, h: impl Fn(Ask, Body, Reply) + Send + Sync + 'static) -> (Client, TcpStream, Served) {
    let (c, s) = sockets();
    let t = std::thread::spawn(move || serve(s.try_clone()?, s, server, h));
    (Client::new(c.try_clone().unwrap(), c.try_clone().unwrap(), client).unwrap(), c, t)
}

fn pair_tls(lim: Limits, h: impl Fn(Ask, Body, Reply) + Send + Sync + 'static) -> (Client, Served) {
    use he_tls::{Identity, Server, SigningKey, Stream};
    let identity = Identity::self_signed(SigningKey::new(), &["localhost"], std::time::UNIX_EPOCH, Duration::from_secs(1 << 32)).unwrap();
    let pins = vec![identity.fingerprint()];
    let server = Arc::new(Server { identity, alpn: vec![b"h2".to_vec()] });
    let (c, s) = sockets();
    let t = std::thread::spawn(move || {
        let (r, w) = Stream::accept(s, &server)?.split();
        serve(r, w, lim, h)
    });
    let c = Stream::connect(c, &he_tls::Client { pins, any: false, roots: vec![], server_name: None, alpn: vec![b"h2".to_vec()] }).unwrap();
    assert_eq!(c.info().alpn.as_deref(), Some(&b"h2"[..]));
    let (r, w) = c.split();
    (Client::new(r, w, lim).unwrap(), t)
}

/// Bytes whose period fits no frame and no window.
fn noise(seed: u64) -> Vec<u8> {
    let mut d = Dice(seed);
    (0..1_000_003).map(|_| d.next(256) as u8).collect()
}

fn write_all_of(mut o: Out, seed: u64, total: usize) -> io::Result<()> {
    let block = noise(seed);
    let mut left = total;
    while left > 0 {
        let n = left.min(block.len());
        o.write_all(&block[..n])?;
        left -= n;
    }
    o.finish()
}

/// How many bytes came; they are those of `write_all_of`.
fn check_all(b: &mut Body, seed: u64) -> io::Result<usize> {
    use std::io::BufRead;
    let (block, mut at) = (noise(seed), 0);
    loop {
        let p = b.fill_buf()?;
        if p.is_empty() {
            return Ok(at);
        }
        let from = at % block.len();
        let n = p.len().min(block.len() - from);
        assert!(p[..n] == block[from..from + n], "at {at}");
        b.consume(n);
        at += n;
    }
}

const TOTAL: usize = 128 << 20;

/// Both directions of one request at once: MB/s of each.
fn duplex(client: &Client) -> f64 {
    let begun = Instant::now();
    let (o, answer) = client.request(call("POST", "/duplex")).unwrap();
    let up = std::thread::spawn(move || write_all_of(o, 1, TOTAL));
    let mut a = answer.wait().unwrap();
    assert_eq!((a.status, a.header("content-type")), (200, "x"));
    assert_eq!(check_all(&mut a.body, 2).unwrap(), TOTAL);
    up.join().unwrap().unwrap();
    TOTAL as f64 / 1e6 / begun.elapsed().as_secs_f64()
}

fn duplex_site(_: Ask, mut body: Body, reply: Reply) {
    let o = reply.begin(200, "x", None, "").unwrap();
    let down = std::thread::spawn(move || write_all_of(o, 2, TOTAL));
    assert_eq!(check_all(&mut body, 1).unwrap(), TOTAL);
    down.join().unwrap().unwrap();
}

#[test]
fn a_stream_in_both_directions() {
    let (client, tcp, t) = pair(Limits::fast(), Limits::fast(), duplex_site);
    let plain = duplex(&client);
    client.close();
    assert!(client.ask(call("GET", "/")).is_err());
    t.join().unwrap().unwrap();
    drop(tcp);
    let (client, t) = pair_tls(Limits::fast(), duplex_site);
    println!("both ways at once, MB/s of each: plain {plain:.0}, TLS {:.0}", duplex(&client));
    drop(client);
    t.join().unwrap().unwrap();
}

fn site(ask: Ask, mut body: Body, reply: Reply) {
    let _ = match ask.head.path.as_str() {
        "/echo" => reply.begin(200, "x", None, "X-Two: 1\r\nx-two: 2\r\n").and_then(|mut o| {
            io::copy(&mut body, &mut o)?;
            o.finish()
        }),
        "/none" => reply.send(&he_http::Answer { status: 204, mime: "x", head: String::new(), body: vec![].into() }),
        "/broken" => reply.begin(200, "x", None, "").and_then(|mut o| o.write_all(b"abc")),
        // answers before it has the request
        "/early" => reply.send(&he_http::fail(403, "no")),
        "/wait" => body.read_to_end(&mut vec![]).map(drop),
        _ => reply.send(&he_http::fail(404, "not here")),
    };
}

fn text(p: Pending) -> io::Result<(u16, String)> {
    let mut a = p.wait()?;
    let mut s = String::new();
    a.body.read_to_string(&mut s)?;
    Ok((a.status, s))
}

#[test]
fn many_requests_at_once() {
    // (more than the client opens: at our server one counts a moment longer than for its client)
    let (client, _tcp, t) = pair(Limits { streams: 150, ..Limits::default() }, Limits::default(), site);
    let client = Arc::new(client);
    let all: Vec<_> = (0..200usize)
        .map(|i| {
            let client = client.clone();
            std::thread::spawn(move || {
                let up: Vec<u8> = (0..[0, 1, 5000, 100_000][i % 4]).map(|k| (k * 7 + i) as u8).collect();
                let len = up.len().to_string();
                let c = Call { headers: &[("content-length", &len)], ..call("POST", "/echo") };
                let (mut o, answer) = client.request(c).unwrap();
                o.write_all(&up).unwrap();
                o.finish().unwrap();
                let mut a = answer.wait().unwrap();
                let mut back = vec![];
                a.body.read_to_end(&mut back).unwrap();
                assert!(back == up && a.status == 200 && a.headers.iter().filter(|h| h.0 == "x-two").count() == 2);
                let (path, status) = [("/none", 204), ("/x", 404)][i % 2];
                assert_eq!(text(client.ask(call("GET", path)).unwrap()).unwrap().0, status);
            })
        })
        .collect();
    all.into_iter().for_each(|t| t.join().unwrap());
    drop(client);
    t.join().unwrap().unwrap();
}

fn call_get(i: usize) -> Call<'static> {
    call("GET", ["/a", "/b?c=d"][i % 2])
}

fn kind<T>(r: io::Result<T>) -> ErrorKind {
    r.err().expect("an error").kind()
}

#[test]
fn ends_of_requests() {
    let (client, tcp, t) = pair(Limits { streams: 1000, ..Limits::default() }, Limits { streams: 20, ..Limits::default() }, site);
    assert_eq!(text(client.ask(call("GET", "/none")).unwrap()).unwrap(), (204, String::new()));
    let head = client.ask(call("HEAD", "/x")).unwrap().wait().unwrap();
    assert_eq!((head.status, head.header("content-length")), (404, "8"));
    // broken off by the server
    let mut a = client.ask(call("GET", "/broken")).unwrap().wait().unwrap();
    let mut got = vec![];
    assert_eq!((a.body.read_to_end(&mut got).unwrap_err().kind(), got.as_slice()), (ErrorKind::ConnectionReset, &b"abc"[..]));
    // answered before the request is there: the answer counts, the rest of the request is refused
    let (mut o, answer) = client.request(call("POST", "/early")).unwrap();
    let up = std::thread::spawn(move || (0..1000).try_for_each(|_| o.write_all(&[0; 10_000])));
    assert_eq!(text(answer).unwrap(), (403, "no".into()));
    assert_eq!(kind(up.join().unwrap()), ErrorKind::ConnectionReset);
    // given up at either end: more often than streams may be open
    for i in 0..60 {
        let (mut o, answer) = client.request(call("POST", if i % 2 == 0 { "/echo" } else { "/wait" })).unwrap();
        match i % 4 {
            0 | 1 => {
                drop(o);
                // (the echo may have begun)
                assert_eq!(kind(text(answer)), ErrorKind::ConnectionReset);
            }
            2 => {
                o.write_all(b"abc").unwrap();
                let mut a = answer.wait().unwrap();
                a.body.read_exact(&mut [0; 3]).unwrap();
                drop(a);
                assert_eq!(kind(o.write_all(b"abc")), ErrorKind::ConnectionReset);
            }
            _ => {
                drop(answer);
                assert_eq!(kind(o.finish()), ErrorKind::ConnectionReset);
            }
        }
    }
    // not as long as said
    let (mut o, _answer) = client.request(Call { headers: &[("content-length", "3")], ..call("POST", "/echo") }).unwrap();
    assert_eq!(kind(o.write_all(b"abcd")), ErrorKind::InvalidInput);
    assert_eq!(kind(o.finish()), ErrorKind::InvalidInput);
    assert_eq!(kind(client.ask(call("GET", "nowhere"))), ErrorKind::InvalidInput);
    // what is open goes on after the client has taken leave
    let (mut o, answer) = client.request(call("POST", "/echo")).unwrap();
    drop(client);
    o.write_all(b"last").unwrap();
    o.finish().unwrap();
    assert_eq!(text(answer).unwrap().1, "last");
    drop(tcp);
    t.join().unwrap().unwrap();
}

#[test]
fn a_reader_that_is_slow() {
    // windows as small as may be, and one stream that nobody reads for a while
    let small = Limits { stream_window: 0, conn_window: 1 << 20, ..Limits::default() };
    let (client, _tcp, t) = pair(small, small, site);
    let up = noise(3);
    let (mut o, answer) = client.request(call("POST", "/echo")).unwrap();
    let copy = up.clone();
    let writer = std::thread::spawn(move || o.write_all(&copy).and_then(|()| o.finish()));
    let mut a = answer.wait().unwrap();
    for i in 0..50 {
        assert_eq!(text(client.ask(call_get(i)).unwrap()).unwrap().0, 404);
    }
    assert!(!writer.is_finished());
    let (mut back, mut piece) = (vec![], [0; 7919]);
    while let n @ 1.. = a.body.read(&mut piece).unwrap() {
        back.extend_from_slice(&piece[..n]);
    }
    assert!(back == up);
    writer.join().unwrap().unwrap();
    // one who takes nothing at all
    let (c, _s) = sockets();
    let hasty = Client::new(io::empty(), c.try_clone().unwrap(), Limits::default()).unwrap();
    assert_eq!(kind(hasty.ask(call("GET", "/")).and_then(Pending::wait)), ErrorKind::ConnectionAborted);
    let hasty = Client::new(c.try_clone().unwrap(), c, Limits { stall: Duration::from_millis(100), ..Limits::default() }).unwrap();
    let (mut o, answer) = hasty.request(call("POST", "/")).unwrap();
    assert_eq!(kind(hasty.ask(call("GET", "/"))), ErrorKind::TimedOut);
    assert_eq!(kind(o.write_all(&[0; 70_000])), ErrorKind::TimedOut);
    assert_eq!(kind(answer.wait()), ErrorKind::ConnectionReset);
    drop(client);
    t.join().unwrap().unwrap();
}

/// Someone waits at every place where one can: writing, for an answer, in a body, for room. Then `end`; how it went for each.
fn everyone_waits(end: impl FnOnce(&TcpStream)) -> Vec<io::Error> {
    let (c, mut s) = sockets();
    let client = Arc::new(Client::new(c.try_clone().unwrap(), c.try_clone().unwrap(), Limits::default()).unwrap());
    s.write_all(&settings(&[(MAX_CONCURRENT_STREAMS, 3)])).unwrap();
    let (mut o, a1) = client.request(call("POST", "/1")).unwrap();
    let (o2, a2) = client.request(call("POST", "/2")).unwrap();
    let (o3, a3) = client.request(call("POST", "/3")).unwrap();
    s.write_all(&[head(3, 0, &[OK]), frame(DATA, 0, 3, b"abc")].concat()).unwrap();
    let mut a2 = a2.wait().unwrap();
    let (tx, rx): (_, Receiver<io::Error>) = channel();
    let (t1, t2, t3) = (tx.clone(), tx.clone(), tx.clone());
    std::thread::spawn(move || t1.send(o.write_all(&[0; 100_000]).unwrap_err()));
    std::thread::spawn(move || t2.send(a2.body.read_to_end(&mut vec![]).unwrap_err()));
    std::thread::spawn(move || t3.send(a3.wait().err().unwrap()));
    std::thread::spawn(move || tx.send(client.ask(call("GET", "/4")).err().unwrap()));
    // when the 65535 bytes of the first window are here, everybody has had time to begin
    let (mut b, mut n) = (vec![0; 1 << 16], 0);
    while n < 65_535 {
        n += s.read(&mut b).unwrap();
    }
    end(&s);
    let all = (0..4).map(|_| rx.recv_timeout(Duration::from_secs(20)).expect("one waits for ever")).collect();
    assert!(a1.wait().is_err());
    drop((o2, o3));
    all
}

#[test]
fn ends_of_the_connection() {
    let said = |end: fn(&TcpStream), kinds: &[ErrorKind], what: &str| {
        let all = everyone_waits(end);
        assert!(all.iter().all(|e| kinds.contains(&e.kind())) && all.iter().any(|e| e.to_string().contains(what)), "{what}: {all:?}");
    };
    use ErrorKind::{ConnectionAborted as Gone, ConnectionRefused as Refused};
    said(|s| s.shutdown(Shutdown::Both).unwrap(), &[Gone], "closed");
    said(|mut s| s.write_all(&frame(GOAWAY, 0, 0, &[0, 0, 0, 0, 0, 0, 0, 11])).unwrap(), &[Gone, Refused], "Calm");
    said(|mut s| s.write_all(&frame(PING, 0, 1, &[0; 8])).unwrap(), &[Gone], "Protocol");
    said(|mut s| s.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n").unwrap(), &[Gone], "FrameSize");
}

#[test]
fn a_server_that_refuses() {
    let (client, _tcp, t) = pair(Limits { streams: 1, ..Limits::default() }, Limits::default(), site);
    // the server allows one: the second waits for the end of the first
    let (o, first) = client.request(call("POST", "/echo")).unwrap();
    let client = Arc::new(client);
    let c = client.clone();
    let second = std::thread::spawn(move || c.ask(call("GET", "/x")).and_then(text));
    first.wait().unwrap();
    assert!(!second.is_finished());
    drop(o);
    // (it may be refused while the server's handler has not let go of the first)
    assert!(second.join().unwrap().map_or_else(|e| e.kind() == ErrorKind::ConnectionRefused, |a| a.0 == 404));
    drop(client);
    t.join().unwrap().unwrap();
}

/// In memory: everything that comes in, at once, then the end.
fn memory(b: Vec<u8>) {
    let client = Client::new(Cursor::new(b), io::sink(), Limits { headers: 2000, ..Limits::default() }).unwrap();
    for _ in 0..3 {
        let Ok((mut o, answer)) = client.request(call("POST", "/")) else { break };
        let _ = o.write_all(&[0; 1500]);
        if let Ok(mut a) = answer.wait() {
            let _ = a.body.read_to_end(&mut vec![]);
        }
        let _ = o.finish();
    }
}

#[test]
fn damaged_answers_to_the_driver() {
    in_time(|| damaged(3, |b| memory(b.to_vec())));
}

/// The same over sockets, where the server waits for the requests before it answers.
#[test]
fn damaged_answers_over_sockets() {
    in_time(|| {
        damaged(29, |b| {
            let (c, mut s) = sockets();
            let client = Client::new(c.try_clone().unwrap(), c, Limits::default()).unwrap();
            let open: Vec<_> = (0..1).map_while(|_| client.request(call("POST", "/")).ok()).collect();
            // (the client may have closed it already)
            let _ = s.write_all(b);
            let _ = s.shutdown(Shutdown::Write);
            for (mut o, answer) in open {
                let _ = o.write_all(&[0; 5000]);
                if let Ok(mut a) = answer.wait() {
                    let _ = a.body.read_to_end(&mut vec![]);
                }
            }
        });
    });
}
