#[path = "../../../algo/he_crypt/src/testing/kept.rs"]
mod kept;
mod client;

use crate::coding::*;
use crate::frame::*;
use crate::hpack::{Decoder, Encoder, Keep};
use crate::message::{priority, NAMED};
use crate::types::*;
use crate::Conn;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// xorshift: the same bytes in every run
struct Dice(u64);

impl Dice {
    fn next(&mut self, below: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % below
    }
}

fn coded(s: &[u8]) -> Vec<u8> {
    let mut o = Vec::new();
    huffman_encode(s, &mut o);
    assert_eq!(o.len(), huffman_len(s));
    o
}

fn decoded(s: &[u8]) -> Result<Vec<u8>, Flaw> {
    let mut o = Vec::new();
    huffman_decode(s, &mut o).map(|()| o)
}

// ---- RFC 7541

#[test]
fn integers() {
    for (first, bits, v, want) in [(0xe0u8, 5, 10u64, &[0xeau8][..]), (0, 5, 1337, &[0x1f, 0x9a, 0x0a]), (0, 8, 42, &[0x2a])] {
        let mut o = Vec::new();
        put_int(&mut o, first, bits, v);
        assert_eq!(o, want);
        let mut b = want;
        assert_eq!((take_int(&mut b, bits), b.len()), (Ok(v), 0));
    }
    for bits in 1..=8 {
        for v in (0..63).flat_map(|p| [(1u64 << p) - 1, 1 << p, (1 << p) + 1]).filter(|v| *v < 1 << 62) {
            let mut o = Vec::new();
            put_int(&mut o, 0, bits, v);
            assert_eq!(take_int(&mut &o[..], bits), Ok(v));
            assert!((0..o.len()).all(|n| take_int(&mut &o[..n], bits) == Err(Flaw::Cut)));
        }
    }
    let endless = [&[0xff][..], &[0x80; 40]].concat();
    assert_eq!(take_int(&mut &endless[..], 8), Err(Flaw::Bad));
    assert_eq!(take_int(&mut &[0xff; 40][..], 7), Err(Flaw::Bad));
}

#[test]
fn huffman_table_is_that_of_the_rfc() {
    let Some(all) = kept::kept("rfc7541_b.txt") else { return };
    let mut n = 0;
    for l in all.lines() {
        let [sym, code, len] = l.split(' ').collect::<Vec<_>>()[..] else { panic!() };
        let (sym, code, len) = (sym.parse::<usize>().unwrap(), u64::from_str_radix(code, 16).unwrap(), len.parse::<u32>().unwrap());
        // the code at the top of 40 bits, ones behind it
        let bits = code << (40 - len) | ((1 << (40 - len)) - 1);
        let bytes = &bits.to_be_bytes()[3..][..len.div_ceil(8) as usize];
        if sym < 256 {
            assert_eq!(coded(&[sym as u8]), bytes, "{sym}");
            assert_eq!(decoded(bytes), Ok(vec![sym as u8]));
        } else {
            assert_eq!(decoded(bytes), Err(Flaw::Bad));
        }
        n += 1;
    }
    assert_eq!(n, 257);
}

#[test]
fn huffman_round_trips() {
    let all: Vec<u8> = (0..=255).collect();
    assert_eq!(decoded(&coded(&all)), Ok(all));
    for i in 0..=u16::MAX {
        let s = i.to_be_bytes();
        assert_eq!(decoded(&coded(&s)).as_deref(), Ok(&s[..]));
    }
    let mut d = Dice(1);
    for n in 0..2000 {
        let s: Vec<u8> = (0..n % 70).map(|_| if n % 2 == 0 { d.next(256) } else { 32 + d.next(95) } as u8).collect();
        assert_eq!(decoded(&coded(&s)), Ok(s));
    }
}

#[test]
fn huffman_padding() {
    // '0' is 00000, 'a' 00011: with ones behind, with something else, and with a whole byte of ones too many
    assert_eq!(decoded(&[0b00000_111]), Ok(b"0".to_vec()));
    for pad in 0..7 {
        assert_eq!(decoded(&[pad]), Err(Flaw::Bad), "{pad}");
    }
    assert_eq!(decoded(&[0b00000_111, 0xff]), Err(Flaw::Bad));
    assert_eq!(decoded(&[0xff]), Err(Flaw::Bad));
    assert_eq!(decoded(&[0xff; 4]), Err(Flaw::Bad));
    assert_eq!(decoded(&[0xff; 9]), Err(Flaw::Bad));
    // eight '0' are 40 bits: no padding at all
    assert_eq!(decoded(&[0; 5]), Ok(b"00000000".to_vec()));
    // the end of string behind a letter: 00011 and 30 ones, 5 more
    assert_eq!(decoded(&[0b00011_111, 0xff, 0xff, 0xff, 0xff]), Err(Flaw::Bad));
    // every string of two bytes decodes to one that encodes to the same, or not at all
    let good = (0..=u16::MAX).filter(|i| decoded(&i.to_be_bytes()).is_ok_and(|s| coded(&s) == i.to_be_bytes())).count();
    let ok = (0..=u16::MAX).filter(|i| decoded(&i.to_be_bytes()).is_ok()).count();
    assert!(good == ok && ok > 1000);
}

struct Example {
    name: String,
    hex: Vec<u8>,
    table: Vec<(Vec<u8>, Vec<u8>)>,
    size: usize,
    fields: Vec<(Vec<u8>, Vec<u8>)>,
}

fn examples(text: &str) -> Vec<Example> {
    let field = |s: &str| {
        let at = s[1..].find(": ").unwrap() + 1;
        (s[..at].as_bytes().to_vec(), s[at + 2..].as_bytes().to_vec())
    };
    let mut all: Vec<Example> = Vec::new();
    for l in text.lines() {
        let (k, v) = l.split_once(' ').unwrap();
        if k == "=" {
            all.push(Example { name: v.into(), hex: vec![], table: vec![], size: 0, fields: vec![] });
            continue;
        }
        let e = all.last_mut().unwrap();
        match k {
            "x" => e.hex.extend((0..v.len()).step_by(2).map(|i| u8::from_str_radix(&v[i..i + 2], 16).unwrap())),
            "t" => e.table.push(field(v)),
            "s" => e.size = v.parse().unwrap(),
            _ => e.fields.push(field(v)),
        }
    }
    assert_eq!(all.len(), 16);
    all
}

fn unpack(d: &mut Decoder, b: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>, Flaw> {
    let mut v = Vec::new();
    d.decode(b, |n, x| v.push((n.to_vec(), x.to_vec()))).map(|()| v)
}

#[test]
fn examples_of_appendix_c() {
    let Some(text) = kept::kept("rfc7541_c.txt") else { return };
    let max = |e: &Example| if e.name.starts_with("C.5") || e.name.starts_with("C.6") { 256 } else { 4096 };
    let (mut d, mut enc) = (Decoder::new(0), Encoder::new(0));
    for e in examples(&text) {
        // C.2 are single ones, the others three in a row on a connection
        if e.name.starts_with("C.2") || e.name.ends_with(".1") {
            (d, enc) = (Decoder::new(max(&e)), Encoder::new(max(&e)));
        }
        assert_eq!(unpack(&mut d, &e.hex), Ok(e.fields.clone()), "{}", e.name);
        assert_eq!(d.entries(), (e.table.clone(), e.size), "{}", e.name);
        enc.huffman = matches!(&e.name[..3], "C.4" | "C.6");
        let keep = [("C.2.2", Keep::No), ("C.2.3", Keep::Never)].iter().find(|x| x.0 == e.name).map_or(Keep::Yes, |x| x.1);
        let mut o = Vec::new();
        enc.begin(&mut o);
        e.fields.iter().for_each(|(n, v)| enc.put(&mut o, n, v, keep));
        assert_eq!(o, e.hex, "{}", e.name);
        for n in 0..e.hex.len() {
            // cut: an error, or the fields that are whole
            match unpack(&mut Decoder::new(max(&e)), &e.hex[..n]) {
                Ok(f) => assert!(e.fields.starts_with(&f) || e.name.ends_with(".2") || e.name.ends_with(".3")),
                Err(flaw) => assert!(flaw == Flaw::Cut || e.name.ends_with(".2") || e.name.ends_with(".3")),
            }
        }
    }
}

#[test]
fn hpack_errors() {
    let bad = |b: &[u8]| unpack(&mut Decoder::new(4096), b).unwrap_err();
    assert_eq!(bad(&[0x80]), Flaw::Bad); // index 0
    assert_eq!(bad(&[0xbe]), Flaw::Bad); // 62 of an empty table
    assert_eq!(bad(&[0x7f, 0x00, 0x00]), Flaw::Bad); // its name
    assert_eq!(bad(&[0x3f, 0xe2, 0x1f]), Flaw::Bad); // a table of 4097
    assert_eq!(bad(&[0x82, 0x20]), Flaw::Bad); // a size in the middle
    assert_eq!(bad(&[0x04, 0x81, 0x00]), Flaw::Bad); // bad padding
    assert_eq!(bad(&[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]), Flaw::Bad);
    assert_eq!(bad(&[0x04, 0x7f, 0xff, 0xff, 0xff, 0xff, 0x0f]), Flaw::Cut); // a string longer than the block
    assert_eq!(unpack(&mut Decoder::new(4096), &[0x20, 0x3f, 0xe1, 0x1f, 0x82]).unwrap().len(), 1);
}

#[test]
fn hpack_both_ways_with_changing_tables() {
    let (mut d, mut e, mut dice) = (Decoder::new(4096), Encoder::new(4096), Dice(7));
    for round in 0..3000 {
        for _ in 0..[0, 0, 0, 1, 2][dice.next(5)] {
            e.resize([0, 31, 32, 60, 200, 1000, 4096][dice.next(7)]);
        }
        let f: Vec<(Vec<u8>, Vec<u8>)> = (0..dice.next(8))
            .map(|_| {
                let name = [&b":status"[..], b"vary", b"x-one", b"x-two", b"set-cookie", b"x-a-rather-long-name-of-a-field"][dice.next(6)];
                let long = if dice.next(20) == 0 { 5000 } else { 12 };
                (name.to_vec(), (0..dice.next(long)).map(|_| b'a' + dice.next(3) as u8).collect())
            })
            .collect();
        let mut o = Vec::new();
        e.begin(&mut o);
        f.iter().for_each(|(n, v)| e.put(&mut o, n, v, [Keep::Yes, Keep::No, Keep::Never][dice.next(4) % 3]));
        assert_eq!(unpack(&mut d, &o), Ok(f), "{round}");
    }
}

// ---- RFC 9113: a client at work on the state machine

fn frame(kind: u8, flags: u8, id: u32, p: &[u8]) -> Vec<u8> {
    let mut o = Vec::new();
    put_frame(&mut o, kind, flags, id, p);
    o
}

fn settings(all: &[(u16, u32)]) -> Vec<u8> {
    let mut o = Vec::new();
    put_settings(&mut o, all);
    o
}

fn window(id: u32, n: u32) -> Vec<u8> {
    frame(WINDOW_UPDATE, 0, id, &n.to_be_bytes())
}

/// Literal fields that touch no table.
fn plain(fields: &[(&str, &str)]) -> Vec<u8> {
    let mut o = Vec::new();
    for (n, v) in fields {
        o.push(0);
        put_str(&mut o, 0, 7, n.as_bytes(), false);
        put_str(&mut o, 0, 7, v.as_bytes(), false);
    }
    o
}

fn get_with(more: &[(&str, &str)]) -> Vec<u8> {
    plain(&[&[(":method", "GET"), (":scheme", "https"), (":path", "/a%20b?q=1+2"), (":authority", "x.org")], more].concat())
}

const ENDS: u8 = END_STREAM | END_HEADERS;

fn get(id: u32) -> Vec<u8> {
    frame(HEADERS, ENDS, id, &get_with(&[]))
}

fn post(id: u32) -> Vec<u8> {
    frame(HEADERS, END_HEADERS, id, &plain(&[(":method", "POST"), (":scheme", "https"), (":path", "/up"), (":authority", "x.org")]))
}

#[derive(Debug, Clone, PartialEq)]
struct Got {
    kind: u8,
    flags: u8,
    id: u32,
    payload: Vec<u8>,
}

struct Client {
    conn: Conn,
    now: Instant,
    rest: Vec<u8>,
    dec: Decoder,
}

fn greeting(s: &[(u16, u32)]) -> Vec<u8> {
    [&PREFACE[..], &settings(s)].concat()
}

fn owned(e: Event) -> String {
    match e {
        Event::Request { id, ask, ends } => format!("request {id} {} {} {ends}", ask.head.method, ask.head.path),
        Event::Data { id, data, ends } => format!("data {id} {} {ends}", String::from_utf8_lossy(data)),
        Event::Answer { id, status, ends, .. } => format!("answer {id} {status} {ends}"),
        Event::Reset { id, code } => format!("reset {id} {code:?}"),
    }
}

impl Client {
    fn raw(lim: Limits) -> Client {
        Client { conn: Conn::new(lim), now: Instant::now(), rest: vec![], dec: Decoder::new(4096) }
    }

    fn new(lim: Limits, s: &[(u16, u32)]) -> Client {
        let mut c = Client::raw(lim);
        assert!(c.send(&greeting(s)).is_empty());
        c.pull();
        c
    }

    fn send(&mut self, b: &[u8]) -> Vec<String> {
        self.rest.extend_from_slice(b);
        let (n, ev) = self.conn.receive(&self.rest, self.now);
        let ev = ev.into_iter().map(owned).collect();
        self.rest.drain(..n);
        assert!(self.rest.len() < 9 + FRAME_MAX);
        ev
    }

    /// One turn, its body filled with the number of the stream.
    fn turn(&mut self) -> Option<Vec<Got>> {
        let mut o = Vec::new();
        if let Turn::Data { id, len, .. } = self.conn.turn(&mut o)? {
            o.resize(o.len() + len, id as u8);
        }
        let (mut b, mut all) = (&o[..], vec![]);
        while let Some(f) = Frame::read(b).unwrap() {
            b = &b[9 + f.payload.len()..];
            all.push(Got { kind: f.kind, flags: f.flags, id: f.id, payload: f.payload.to_vec() });
        }
        assert!(b.is_empty() && !all.is_empty());
        Some(all)
    }

    fn pull(&mut self) -> Vec<Got> {
        std::iter::from_fn(|| self.turn()).flatten().collect()
    }

    /// Everything until the next pause, in words.
    fn told(&mut self) -> Vec<String> {
        self.pull()
            .into_iter()
            .map(|g| {
                let end = if matches!(g.kind, DATA | HEADERS) && g.flags & END_STREAM != 0 { " end" } else { "" };
                match g.kind {
                    DATA => format!("data {} {}{end}", g.id, g.payload.len()),
                    HEADERS => format!("head {} {}{end}", g.id, String::from_utf8_lossy(&unpack(&mut self.dec, &g.payload).unwrap()[0].1)),
                    RST_STREAM => format!("reset {} {:?}", g.id, Code::from(be32(&g.payload))),
                    GOAWAY => format!("away {} {:?}", be32(&g.payload), Code::from(be32(&g.payload[4..]))),
                    WINDOW_UPDATE => format!("window {} {}", g.id, be32(&g.payload)),
                    SETTINGS => format!("settings {}", g.flags),
                    PING => format!("ping {}", g.flags),
                    k => format!("frame {k}"),
                }
            })
            .collect()
    }

    fn answer(&mut self, id: u32, len: usize) {
        assert_eq!(self.conn.respond(id, 200, vec![], false), Ok(true));
        self.conn.offer(id, len, true).unwrap();
    }
}

fn client() -> Client {
    Client::new(Limits::default(), &[])
}

#[test]
fn a_request_and_its_answer() {
    let mut c = Client::raw(Limits::default());
    c.send(&greeting(&[]));
    // our settings are the first frame, whatever else there is to say
    let first = c.pull();
    assert_eq!((first[0].kind, first[0].flags), (SETTINGS, 0));
    assert!(first.iter().any(|g| g.kind == SETTINGS && g.flags == ACK));
    let b = [get(1), post(3), frame(DATA, 0, 3, b"abc"), frame(DATA, END_STREAM | PADDED, 3, b"\x02de\0\0")].concat();
    assert_eq!(c.send(&b), ["request 1 GET /a b true", "request 3 POST /up false", "data 3 abc false", "data 3 de true"]);
    c.answer(1, 5);
    c.answer(3, 20_000);
    c.conn.respond(1, 200, vec![], true).unwrap_err();
    // (without a word on priorities the streams take turns)
    assert_eq!(c.told(), ["head 1 200", "head 3 200", "data 1 5 end", "data 3 16384", "data 3 3616 end"]);
    assert!(c.conn.idle() && !c.conn.over());
    assert_eq!(c.conn.offer(1, 1, false), Err(Denied::Gone));
}

#[test]
fn what_a_request_becomes() {
    let one = |fields: &[u8]| {
        let mut c = Conn::new(Limits::default());
        let b = [greeting(&[]), frame(HEADERS, ENDS, 1, fields)].concat();
        let (_, mut ev) = c.receive(&b, Instant::now());
        let Some(Event::Request { ask, .. }) = ev.pop() else { panic!() };
        ask
    };
    let a = one(&get_with(&[("cookie", "a=b"), ("cookie", "c=d"), ("accept", "x"), ("accept", "y"), ("te", "trailers")]));
    let h = &a.head;
    assert_eq!((h.path.as_str(), h.query["q"].as_str(), h.header("host"), h.header("cookie"), h.header("accept"), a.tunnel), ("/a b", "1 2", "x.org", "a=b; c=d", "x, y", false));
    let ws = one(&plain(&[(":method", "CONNECT"), (":protocol", "websocket"), (":scheme", "https"), (":path", "/chat"), (":authority", "x.org"), ("origin", "https://x.org")]));
    assert!(ws.tunnel && ws.head.wants_websocket() && ws.head.same_site() && ws.head.path == "/chat");
}

#[test]
fn malformed_requests_end_their_stream_only() {
    let m = (":method", "GET");
    let (s, p, a) = ((":scheme", "https"), (":path", "/"), (":authority", "x.org"));
    let bad: &[&[(&str, &str)]] = &[
        &[s, p, a],
        &[m, p, a],
        &[m, s, a],
        &[m, s, (":path", ""), a],
        &[m, s, (":path", "a"), a],
        &[m, s, (":path", "*"), a],
        &[m, s, (":path", "/a b"), a],
        &[m, s, (":path", "/a\r\nx: y"), a],
        &[m, m, s, p, a],
        &[m, s, p, a, a],
        &[m, s, p, a, (":status", "200")],
        &[m, s, p, a, (":odd", "1")],
        &[m, s, p, ("x", "1"), a],
        &[m, s, p, a, ("Accept", "x")],
        &[m, s, p, a, ("", "x")],
        &[m, s, p, a, ("a b", "x")],
        &[m, s, p, a, ("a:b", "x")],
        &[m, s, p, a, ("a", "x\ny")],
        &[m, s, p, a, ("a", "x\0y")],
        &[m, s, p, a, ("a", "x\r")],
        &[m, s, p, a, ("a", " x")],
        &[m, s, p, a, ("a", "x\t")],
        &[m, s, p, a, ("connection", "close")],
        &[m, s, p, a, ("keep-alive", "1")],
        &[m, s, p, a, ("proxy-connection", "1")],
        &[m, s, p, a, ("transfer-encoding", "chunked")],
        &[m, s, p, a, ("upgrade", "websocket")],
        &[m, s, p, a, ("te", "gzip")],
        &[m, s, p, a, ("host", "y.org")],
        &[m, s, p, (":authority", "me@x.org")],
        &[m, s, p, a, ("content-length", "5")],
        &[m, s, p, a, ("content-length", "x")],
        &[m, s, p, a, ("content-length", "+0")],
        &[m, s, p, a, ("content-length", "0"), ("content-length", "0")],
        &[m, s, p, a, (":protocol", "websocket")],
        &[(":method", "CONNECT"), s, p, a],
        &[(":method", "CONNECT")],
        &[(":method", "CONNECT"), (":protocol", "websocket"), p, a],
        &[(":method", "CONNECT"), (":protocol", "websocket"), s, p],
        &[(":method", "G T"), s, p, a],
    ];
    let mut c = client();
    for (i, f) in bad.iter().enumerate() {
        let id = 2 * i as u32 + 1;
        assert!(c.send(&frame(HEADERS, ENDS, id, &plain(f))).is_empty(), "{f:?}");
        assert_eq!(c.told(), [format!("reset {id} Protocol")], "{f:?}");
    }
    let good: &[&[(&str, &str)]] = &[&[m, s, p], &[m, s, p, ("host", "x.org")], &[m, s, p, a, ("host", "X.org:443")], &[(":method", "OPTIONS"), s, (":path", "*"), a], &[m, s, p, a, ("content-length", "0")]];
    for (i, f) in good.iter().enumerate() {
        assert_eq!(c.send(&frame(HEADERS, ENDS, 1001 + 2 * i as u32, &plain(f))).len(), 1, "{f:?}");
    }
    let mut c = Client::new(Limits { websocket: false, ..Limits::default() }, &[]);
    c.send(&frame(HEADERS, END_HEADERS, 1, &plain(&[(":method", "CONNECT"), (":protocol", "websocket"), s, p, a])));
    assert_eq!(c.told(), ["reset 1 Protocol"]);
    // no proxy, but a request in good form
    c.send(&frame(HEADERS, END_HEADERS, 3, &plain(&[(":method", "CONNECT"), a])));
    assert_eq!(c.told(), ["head 3 501 end", "reset 3 None"]);
}

/// What the frames `b` lead to, after 1 (open), 3 (half closed by the client), 5 (reset by the client) and 9 (closed after its answer).
fn after(b: &[u8]) -> Vec<String> {
    let mut c = client();
    c.send(&[post(1), get(3), post(5), frame(RST_STREAM, 0, 5, &[0, 0, 0, 8]), get(9)].concat());
    c.answer(9, 0);
    assert_eq!(c.told(), ["head 9 200 end"]);
    c.send(b);
    c.told()
}

#[test]
fn errors_of_the_connection() {
    use Code::*;
    let u = |n: u32| n.to_be_bytes().to_vec();
    let some = get_with(&[]);
    let cases: Vec<(&str, Vec<u8>, Code)> = vec![
        ("data on 0", frame(DATA, 0, 0, b"x"), Protocol),
        ("data on idle", frame(DATA, 0, 11, b"x"), Protocol),
        ("data on an even stream", frame(DATA, 0, 2, b"x"), Protocol),
        ("data, padding too long", frame(DATA, PADDED, 1, &[3, 0, 0, 0][..3]), Protocol),
        ("data, padded and empty", frame(DATA, PADDED, 1, &[]), FrameSize),
        ("headers on 0", frame(HEADERS, ENDS, 0, &some), Protocol),
        ("headers on an even stream", frame(HEADERS, ENDS, 12, &some), Protocol),
        ("headers on a stream left out", frame(HEADERS, ENDS, 7, &some), Protocol),
        ("headers on a closed stream", get(9), StreamClosed),
        ("headers, padding too long", frame(HEADERS, ENDS | PADDED, 11, &[4, 0x82, 0, 0]), Protocol),
        ("headers, priority cut", frame(HEADERS, ENDS | WITH_PRIORITY, 11, &[0; 4]), FrameSize),
        ("headers that do not decode", frame(HEADERS, ENDS, 11, &[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]), Compression),
        ("headers cut", frame(HEADERS, ENDS, 11, &some[..some.len() - 1]), Compression),
        ("headers, then another frame", [frame(HEADERS, 0, 11, &some), frame(PING, 0, 0, &[0; 8])].concat(), Protocol),
        ("headers, then an unknown frame", [frame(HEADERS, 0, 11, &some), frame(77, 0, 11, &[0; 8])].concat(), Protocol),
        ("headers, then another stream's", [frame(HEADERS, 0, 11, &some), frame(CONTINUATION, END_HEADERS, 13, &[])].concat(), Protocol),
        ("continuation of nothing", frame(CONTINUATION, END_HEADERS, 1, &[]), Protocol),
        ("continuation after the end", [get(11), frame(CONTINUATION, END_HEADERS, 11, &[])].concat(), Protocol),
        ("continuation on 0", frame(CONTINUATION, END_HEADERS, 0, &[]), Protocol),
        ("priority on 0", frame(PRIORITY, 0, 0, &[0; 5]), Protocol),
        ("reset on 0", frame(RST_STREAM, 0, 0, &u(8)), Protocol),
        ("reset on idle", frame(RST_STREAM, 0, 11, &u(8)), Protocol),
        ("reset of the wrong size", frame(RST_STREAM, 0, 1, &[0; 5]), FrameSize),
        ("settings on a stream", frame(SETTINGS, 0, 1, &[]), Protocol),
        ("settings of 5 bytes", frame(SETTINGS, 0, 0, &[0; 5]), FrameSize),
        ("settings, echo with something", frame(SETTINGS, ACK, 0, &[0; 6]), FrameSize),
        ("push of 2", settings(&[(ENABLE_PUSH, 2)]), Protocol),
        ("window of 2^31", settings(&[(INITIAL_WINDOW_SIZE, 1 << 31)]), FlowControl),
        ("frames too small", settings(&[(MAX_FRAME_SIZE, 16383)]), Protocol),
        ("frames too large", settings(&[(MAX_FRAME_SIZE, 1 << 24)]), Protocol),
        ("priorities of 2", settings(&[(NO_RFC7540_PRIORITIES, 2)]), Protocol),
        ("push from a client", frame(PUSH_PROMISE, END_HEADERS, 1, &[0, 0, 0, 2]), Protocol),
        ("ping on a stream", frame(PING, 0, 1, &[0; 8]), Protocol),
        ("ping of the wrong size", frame(PING, 0, 0, &[0; 7]), FrameSize),
        ("goaway on a stream", frame(GOAWAY, 0, 1, &[0; 8]), Protocol),
        ("goaway cut", frame(GOAWAY, 0, 0, &[0; 7]), FrameSize),
        ("window of the wrong size", frame(WINDOW_UPDATE, 0, 0, &[0; 3]), FrameSize),
        ("window 0 on 0", window(0, 0), Protocol),
        ("window on idle", window(11, 1), Protocol),
        ("window of the connection too large", window(0, ID_MAX - 65534), FlowControl),
        ("a frame too large", [&[0, 0x40, 1, DATA, 0][..], &u(1)].concat(), FrameSize),
        ("priority update on a stream", frame(PRIORITY_UPDATE, 0, 1, &[0, 0, 0, 1]), Protocol),
        ("priority update of 0", frame(PRIORITY_UPDATE, 0, 0, &[0; 4]), Protocol),
        ("priority update of a push", frame(PRIORITY_UPDATE, 0, 0, &[0, 0, 0, 2]), Protocol),
        ("priority update cut", frame(PRIORITY_UPDATE, 0, 0, &[0; 3]), FrameSize),
    ];
    for (what, b, code) in cases {
        let told = after(&b);
        let last = if what == "continuation after the end" { 11 } else { 9 };
        assert_eq!(told.last(), Some(&format!("away {last} {code:?}")), "{what}: {told:?}");
    }
    for b in [&b"GET / HTTP/1.1\r\n\r\n"[..], &b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\r"[..]] {
        let mut c = Client::raw(Limits::default());
        c.send(b);
        assert_eq!(c.conn.failed(), Some(Protocol));
    }
    for first in [get(1), frame(SETTINGS, ACK, 0, &[]), frame(PING, 0, 0, &[0; 8])] {
        let mut c = Client::raw(Limits::default());
        c.send(&[&PREFACE[..], &first].concat());
        assert_eq!(c.conn.failed(), Some(Protocol));
    }
}

#[test]
fn errors_of_a_stream_and_none() {
    let t = plain(&[("x-sum", "1")]);
    let cases: Vec<(&str, Vec<u8>, &[&str])> = vec![
        ("data after the end", frame(DATA, 0, 3, b"x"), &["reset 3 StreamClosed"]),
        ("headers after the end", frame(HEADERS, ENDS, 3, &t), &["reset 3 StreamClosed"]),
        ("data on a closed stream", frame(DATA, 0, 9, b"x"), &["reset 9 StreamClosed"]),
        ("only one reset for a stream", [frame(DATA, 0, 9, b"x"), frame(DATA, 0, 9, b"x")].concat(), &["reset 9 StreamClosed"]),
        ("trailers without an end", frame(HEADERS, END_HEADERS, 1, &t), &["reset 1 Protocol"]),
        ("trailers with a pseudo-header", frame(HEADERS, ENDS, 1, &get_with(&[])), &["reset 1 Protocol"]),
        ("trailers", frame(HEADERS, ENDS, 1, &t), &[]),
        ("a priority of the wrong size", frame(PRIORITY, 0, 1, &[0; 4]), &["reset 1 FrameSize"]),
        ("window 0", window(1, 0), &["reset 1 Protocol"]),
        ("window too large", window(1, ID_MAX - 65534), &["reset 1 FlowControl"]),
        ("window as large as may be", window(1, ID_MAX - 65535), &[]),
        ("the client gives up", frame(RST_STREAM, 0, 1, &[0, 0, 0, 8]), &[]),
        ("after a reset: anything of the past", [window(5, 1), window(9, 0), frame(RST_STREAM, 0, 9, &[0; 4]), frame(PRIORITY, 0, 9, &[0; 5]), frame(PRIORITY, 0, 99, &[0; 5])].concat(), &[]),
        ("our reset: late frames", [window(1, 0), frame(DATA, 0, 1, b"x"), frame(HEADERS, ENDS, 1, &t), window(1, 5)].concat(), &["reset 1 Protocol"]),
        ("unknown frames", [frame(77, 255, 0, b"x"), frame(78, 255, 1, b"x"), frame(79, 255, 99, b"x")].concat(), &[]),
        ("unknown settings", settings(&[(0x7777, 5), (MAX_CONCURRENT_STREAMS, 0), (ENABLE_CONNECT_PROTOCOL, 9)]), &["settings 1"]),
        ("a ping", frame(PING, 0, 0, b"12345678"), &["ping 1"]),
        ("an echo of a ping", frame(PING, ACK, 0, b"12345678"), &[]),
        ("the reserved bit", frame(PING, 0, 1 << 31, b"12345678"), &["ping 1"]),
        ("a request in pieces with padding", {
            let g = get_with(&[]);
            let first = [&[2, 0x80, 0, 0, 0, 200][..], &g[..7], &[0, 0]].concat();
            [frame(HEADERS, END_STREAM | PADDED | WITH_PRIORITY, 11, &first), frame(CONTINUATION, 0, 11, &g[7..9]), frame(CONTINUATION, 0, 11, &[]), frame(CONTINUATION, END_HEADERS, 11, &g[9..])].concat()
        }, &[]),
    ];
    for (what, b, told) in cases {
        assert_eq!(after(&b), told, "{what}");
    }
}

#[test]
fn length_of_a_body() {
    let head = |id| frame(HEADERS, END_HEADERS, id, &plain(&[(":method", "POST"), (":scheme", "https"), (":path", "/"), ("content-length", "5")]));
    for (rest, ok) in [
        (vec![frame(DATA, END_STREAM, 1, b"12345")], true),
        (vec![frame(DATA, 0, 1, b"123"), frame(DATA, 0, 1, b"45"), frame(DATA, END_STREAM, 1, b"")], true),
        (vec![frame(DATA, 0, 1, b"12345"), frame(HEADERS, ENDS, 1, &[])], true),
        (vec![frame(DATA, END_STREAM, 1, b"1234")], false),
        (vec![frame(DATA, 0, 1, b"123456")], false),
        (vec![frame(DATA, 0, 1, b"123"), frame(HEADERS, ENDS, 1, &[])], false),
    ] {
        let mut c = client();
        let ev = c.send(&[vec![head(1)], rest].concat().concat());
        assert_eq!(ev.last().unwrap() == "reset 1 Protocol", !ok, "{ev:?}");
        assert_eq!(c.told().is_empty(), ok);
    }
}

#[test]
fn cut_at_every_position() {
    let g = get_with(&[("x", "y")]);
    let b = [
        greeting(&[(INITIAL_WINDOW_SIZE, 10)]),
        frame(HEADERS, END_STREAM, 1, &g[..5]),
        frame(CONTINUATION, END_HEADERS, 1, &g[5..]),
        post(3),
        frame(DATA, PADDED, 3, b"\x03hello\0\0\0"),
        window(0, 5),
        frame(DATA, END_STREAM, 3, b"you"),
        frame(PING, 0, 0, b"12345678"),
        post(5),
        frame(RST_STREAM, 0, 5, &[0, 0, 0, 8]),
        frame(PING, 0, 1, b"12345678"),
    ]
    .concat();
    let run = |parts: &[&[u8]]| {
        let mut c = Client::raw(Limits::default());
        let ev: Vec<String> = parts.iter().flat_map(|p| c.send(p)).collect();
        (ev, c.told())
    };
    let whole = run(&[&b]);
    assert_eq!((whole.0.len(), whole.1.last().unwrap().as_str()), (6, "away 5 Protocol"));
    for i in 0..=b.len() {
        assert_eq!(run(&[&b[..i], &b[i..]]), whole, "{i}");
    }
    assert_eq!(run(&b.chunks(1).collect::<Vec<_>>()), whole);
}

/// Everything a server does, with whatever comes in.
fn serve_anyway(b: &[u8], cut: usize) {
    let mut c = Client::raw(Limits { headers: 2000, streams: 5, ..Limits::default() });
    for p in b.chunks(cut) {
        let (mut buf, old) = (std::mem::take(&mut c.rest), c.now);
        buf.extend_from_slice(p);
        let (n, ev) = c.conn.receive(&buf, old);
        let mut asked = vec![];
        for e in ev {
            match e {
                Event::Request { id, .. } => asked.push(id),
                Event::Data { id, data, .. } => c.conn.consumed(id, data.len()),
                Event::Reset { id, .. } => c.conn.release(id),
                Event::Answer { .. } => panic!("an answer at a server"),
            }
        }
        for id in asked {
            if c.conn.respond(id, 200, vec![], false) == Ok(true) {
                let _ = c.conn.offer(id, 40_000, id % 3 != 0);
            }
        }
        c.rest = buf[n..].to_vec();
        let mut o = Vec::new();
        while let Some(t) = c.conn.turn(&mut o) {
            assert!(o.len() < 100_000);
            o.clear();
            if let Turn::Data { id, last: true, .. } = t {
                c.conn.release(id);
            }
        }
    }
    (0..9).for_each(|id| c.conn.release(id));
}

#[test]
fn damaged_at_every_position() {
    let mut d = Dice(3);
    let mut enc = Encoder::new(4096);
    let mut b = greeting(&[(INITIAL_WINDOW_SIZE, 1000), (HEADER_TABLE_SIZE, 100)]);
    let start = b.len();
    for id in [1, 3, 5] {
        let mut h = vec![];
        for (n, v) in [(":method", "POST"), (":scheme", "https"), (":path", "/abc"), (":authority", "x.org"), ("priority", "u=1, i"), ("user-agent", "tests")] {
            enc.put(&mut h, n.as_bytes(), v.as_bytes(), Keep::Yes);
        }
        b.extend(frame(HEADERS, 0, id, &h[..4]));
        b.extend(frame(CONTINUATION, END_HEADERS, id, &h[4..]));
        b.extend(frame(DATA, PADDED | (id == 3) as u8, id, b"\x02hello\0\0"));
        b.extend(window(id, 5000));
        b.extend(settings(&[(INITIAL_WINDOW_SIZE, id * 1000)]));
        b.extend(frame(PRIORITY_UPDATE, 0, 0, &[&[0, 0, 0, id as u8 + 2][..], b"u=0"].concat()));
        b.extend(frame(PING, 0, 0, b"12345678"));
    }
    b.extend(frame(RST_STREAM, 0, 1, &[0; 4]));
    b.extend(frame(GOAWAY, 0, 0, &[0; 8]));
    for i in 0..b.len() {
        for v in [0, 1, 0x7f, 0x80, 0xff, b[i] ^ 1, b[i] ^ 4, b[i] ^ 8, b[i] ^ 32, b[i].wrapping_add(1), b[i].wrapping_sub(1), d.next(256) as u8] {
            let old = std::mem::replace(&mut b[i], v);
            serve_anyway(&b, 1000);
            b[i] = old;
        }
        // a byte lost, and one too many
        serve_anyway(&[&b[..i], &b[i + 1..]].concat(), 1000);
        serve_anyway(&[&b[..i], &[d.next(256) as u8], &b[i..]].concat(), 50);
    }
    // frames of any kind with any content, in good form so that they are looked at
    for _ in 0..4000 {
        let mut x = b[..start].to_vec();
        for _ in 0..12 {
            let n = [0, 4, 5, 6, 8, d.next(40)][d.next(6)];
            let p: Vec<u8> = (0..n).map(|_| [0, 1, 0x82, 0x84, 0x87, 0x40, d.next(256) as u8][d.next(7)]).collect();
            x.extend(frame(d.next(18) as u8, d.next(256) as u8, d.next(8) as u32, &p));
        }
        serve_anyway(&x, 1 + d.next(300));
    }
}

// ---- flow control

#[test]
fn windows_of_nothing_and_one() {
    let mut c = Client::new(Limits::default(), &[(INITIAL_WINDOW_SIZE, 0)]);
    c.send(&[get(1), get(3)].concat());
    c.answer(1, 3);
    c.answer(3, 0); // an end needs no window
    assert_eq!(c.told(), ["head 1 200", "head 3 200 end"]);
    assert!(c.conn.waits(1));
    c.send(&window(1, 1));
    assert_eq!(c.told(), ["data 1 1"]);
    c.send(&settings(&[(INITIAL_WINDOW_SIZE, 1)]));
    assert_eq!(c.told(), ["settings 1", "data 1 1"]);
    c.send(&settings(&[(INITIAL_WINDOW_SIZE, 0)]));
    assert_eq!(c.told(), ["settings 1"]);
    // the window is at -1
    c.send(&window(1, 1));
    assert!(c.told().is_empty());
    c.send(&window(1, 1));
    assert_eq!(c.told(), ["data 1 1 end"]);
    assert!(!c.conn.waits(1));
}

#[test]
fn window_of_the_connection() {
    let mut c = Client::new(Limits::default(), &[(INITIAL_WINDOW_SIZE, ID_MAX)]);
    c.send(&[get(1), get(3)].concat());
    c.answer(1, 65_535);
    c.answer(3, 10);
    let sum = |v: &[Got]| v.iter().filter(|g| g.kind == DATA).map(|g| g.payload.len()).sum::<usize>();
    assert_eq!(sum(&c.pull()), 65_535);
    c.send(&window(0, 1));
    assert_eq!(sum(&c.pull()), 1);
    c.send(&window(0, 9));
    assert_eq!(sum(&c.pull()), 9);
    // up to the limit, and one beyond
    c.send(&window(0, ID_MAX));
    assert_eq!(c.conn.failed(), None);
    c.send(&window(0, 1));
    assert_eq!(c.told(), ["away 3 FlowControl"]);
    let mut c = Client::new(Limits::default(), &[]);
    c.send(&[get(1), window(1, 1), settings(&[(INITIAL_WINDOW_SIZE, ID_MAX)])].concat());
    assert_eq!(c.told(), ["away 1 FlowControl"]);
}

#[test]
fn window_towards_us() {
    let lim = Limits { stream_window: 70_000, conn_window: 100_000, ..Limits::default() };
    let full = vec![7u8; FRAME_MAX];
    let mut c = Client::new(lim, &[]);
    c.send(&[post(1), post(3), get(5)].concat());
    for n in [FRAME_MAX, FRAME_MAX, FRAME_MAX, FRAME_MAX, 70_000 - 4 * FRAME_MAX] {
        c.send(&frame(DATA, 0, 1, &full[..n]));
    }
    assert!(c.told().is_empty());
    // half of a window is given back at once, less than that not
    c.conn.consumed(1, 34_999);
    assert!(c.told().is_empty());
    c.conn.consumed(1, 1);
    assert_eq!(c.told(), ["window 1 35000"]);
    c.conn.consumed(1, 15_000);
    assert_eq!(c.told(), ["window 0 50000"]);
    c.send(&frame(DATA, 0, 1, &full));
    c.send(&frame(DATA, 0, 1, &full));
    assert_eq!(c.send(&frame(DATA, 0, 1, &full[..2233])), ["reset 1 FlowControl"]);
    // beyond that of the connection, by padding too
    let mut c = Client::new(lim, &[]);
    c.send(&[post(1), post(3)].concat());
    (0..4).for_each(|_| c.send(&[frame(DATA, 0, 1, &full), frame(DATA, 0, 3, &full[..8000])].concat()).clear());
    c.conn.reset(1, Code::Cancel);
    c.told();
    let pad = [&[255][..], &[0; 255]].concat();
    for _ in 0..(100_000 - 4 * (FRAME_MAX + 8000)) / 256 {
        c.send(&frame(DATA, PADDED, 3, &pad));
    }
    assert_eq!(c.conn.failed(), None);
    c.send(&frame(DATA, 0, 3, &full));
    assert_eq!(c.conn.failed(), Some(Code::FlowControl));
}

#[test]
fn data_nobody_wants_does_not_eat_the_window() {
    let mut c = Client::new(Limits { stream_window: 65_535, conn_window: 65_535, ..Limits::default() }, &[]);
    c.send(&post(1));
    c.conn.reset(1, Code::Cancel);
    c.conn.release(1);
    let n: usize = (0..40)
        .map(|_| {
            c.send(&frame(DATA, 0, 1, &[0; 16_000]));
            c.pull().iter().filter(|g| g.kind == WINDOW_UPDATE && g.id == 0).map(|g| be32(&g.payload) as usize).sum::<usize>()
        })
        .sum();
    assert!(c.conn.failed().is_none() && n > 39 * 16_000 - 65_535);
}

// ---- turns

/// The streams whose data come, in order; every request with its priority field.
fn turns(asked: &[(u32, Option<&str>)], len: usize) -> Vec<u32> {
    let mut c = Client::new(Limits::default(), &[(INITIAL_WINDOW_SIZE, 1 << 30)]);
    c.send(&window(0, 1 << 30));
    for (id, p) in asked {
        c.send(&frame(HEADERS, ENDS, *id, &get_with(&p.map(|p| ("priority", p)).into_iter().collect::<Vec<_>>())));
    }
    asked.iter().for_each(|(id, _)| c.answer(*id, len));
    c.pull().iter().filter(|g| g.kind == DATA).map(|g| g.id).collect()
}

#[test]
fn urgency_and_sharing() {
    let k = FRAME_MAX;
    assert_eq!(turns(&[(1, None), (3, None), (5, None)], 2 * k), [1, 3, 5, 1, 3, 5]);
    assert_eq!(turns(&[(1, Some("u=5")), (3, Some("u=1")), (5, Some(""))], 2 * k), [3, 3, 5, 5, 1, 1]);
    assert_eq!(turns(&[(1, Some("i")), (3, Some("i")), (5, Some("u=2, i"))], 2 * k), [5, 5, 1, 3, 1, 3]);
    // one after the other, but those that are useful piecewise do not wait for them
    assert_eq!(turns(&[(1, Some("u=3")), (3, Some("u=3")), (5, Some("i"))], 2 * k), [1, 5, 1, 5, 3, 3]);
    // even the least urgent one moves
    let t = turns(&[(1, Some("u=0")), (3, Some("u=7"))], 40 * k);
    let share = t[..32].iter().filter(|i| **i == 3).count();
    assert_eq!((share, t.len()), (2, 80));
}

#[test]
fn priorities_that_change() {
    let update = |id: u32, p: &str| frame(PRIORITY_UPDATE, 0, 0, &[&id.to_be_bytes()[..], p.as_bytes()].concat());
    let mut c = Client::new(Limits { streams: 3, ..Limits::default() }, &[]);
    // before the stream is there, and after
    c.send(&[update(3, "u=0"), get(1), get(3), update(1, "u=1"), update(1, "u=6")].concat());
    c.answer(1, 10);
    c.answer(3, 10);
    assert_eq!(c.told()[2..], ["data 3 10 end", "data 1 10 end"]);
    // the server knows better
    c.conn.release(1);
    c.conn.release(3);
    c.send(&[frame(HEADERS, ENDS, 5, &get_with(&[("priority", "u=1")])), get(7)].concat());
    c.conn.respond(7, 200, vec![("priority".into(), "u=0".into())], false).unwrap();
    c.conn.offer(7, 5, true).unwrap();
    c.answer(5, 5);
    assert_eq!(c.told()[2..], ["data 7 5 end", "data 5 5 end"]);
    // as many as streams may be
    c.conn.release(5);
    c.conn.release(7);
    c.send(&[update(9, "u=0"), update(11, "u=0"), update(13, "u=0"), update(13, "u=1")].concat());
    assert_eq!(c.conn.failed(), None);
    c.send(&update(15, "u=0"));
    assert_eq!(c.conn.failed(), Some(Code::Protocol));
    let p = |s| priority(s, NAMED);
    let is = |urgency, incremental| Priority { urgency, incremental };
    assert_eq!([p("u=8,i=?0"), p("u=x, i=1"), p("i;a=b,u=2;c"), p("z=5,\tu=7 ,i=?1"), p("u=-1")], [is(3, false), is(3, false), is(2, true), is(7, true), is(3, false)]);
}

#[test]
fn answers() {
    let mut c = Client::new(Limits::default(), &[(HEADER_TABLE_SIZE, 0)]);
    let head = frame(HEADERS, ENDS, 1, &plain(&[(":method", "HEAD"), (":scheme", "https"), (":path", "/")]));
    c.send(&[head, get(3), get(5), get(7), post(9)].concat());
    let f = |n: &str, v: &str| vec![(n.to_string(), v.to_string())];
    assert_eq!(c.conn.respond(1, 200, f("content-length", "5"), false), Ok(false));
    assert_eq!(c.conn.offer(1, 5, true), Err(Denied::Misuse));
    assert_eq!(c.conn.respond(3, 304, vec![], false), Ok(false));
    for (n, v) in [("a", "b\r\nc: d"), ("A", "b"), ("connection", "close"), (":status", "200"), ("a", " b")] {
        assert_eq!(c.conn.respond(5, 200, f(n, v), false), Err(Denied::Misuse));
    }
    assert_eq!(c.conn.respond(5, 100, vec![], false), Err(Denied::Misuse));
    // a long head goes in pieces with nothing between
    c.answer(7, 1);
    c.conn.respond(5, 200, f("x-long", &"\u{1}".repeat(40_000)), true).unwrap();
    c.conn.go_on(9);
    let all = c.pull();
    let kinds: Vec<_> = all.iter().map(|g| (g.kind, g.flags, g.id)).collect();
    assert_eq!(
        kinds,
        [(HEADERS, 5, 1), (HEADERS, 5, 3), (HEADERS, 1, 5), (CONTINUATION, 0, 5), (CONTINUATION, 4, 5), (HEADERS, 4, 7), (HEADERS, 4, 9), (DATA, 1, 7)]
    );
    // the table of the client is gone: that is told first, and nothing is put into it
    let long: Vec<u8> = all[2..5].iter().flat_map(|g| g.payload.clone()).collect();
    assert_eq!(all[0].payload[0], 0x20);
    unpack(&mut c.dec, &all[0].payload).unwrap();
    assert_eq!(unpack(&mut c.dec, &long).unwrap()[1].1.len(), 40_000);
    assert_eq!(c.dec.entries().1, 0);
    // what is complete does not wait for the rest of the request; what is not breaks off
    c.conn.respond(9, 200, vec![], true).unwrap();
    c.conn.release(9);
    assert_eq!(c.told(), ["head 9 200 end", "reset 9 None"]);
    c.send(&get(11));
    c.conn.respond(11, 200, vec![], false).unwrap();
    c.conn.offer(11, 5, false).unwrap();
    c.told();
    c.conn.release(11);
    assert_eq!(c.told(), ["reset 11 Internal"]);
}

// ---- abuse

/// How many times `b(i)` may come before the connection is closed for it.
fn endured(lim: Limits, most: u32, mut b: impl FnMut(u32) -> Vec<u8>) -> u32 {
    let mut c = Client::new(lim, &[]);
    c.send(&post(1));
    for i in 0..most {
        let b = b(i);
        c.send(&b);
        c.pull();
        if let Some(code) = c.conn.failed() {
            assert_eq!(code, Code::Calm);
            return i;
        }
    }
    most
}

#[test]
fn floods() {
    let lim = Limits { burst: 100, ..Limits::default() };
    let e = |b: fn(u32) -> Vec<u8>| endured(lim, 1000, b);
    assert!((90..=100).contains(&e(|_| frame(PING, 0, 0, &[0; 8]))));
    assert!((90..=100).contains(&e(|_| settings(&[]))));
    assert!((40..=60).contains(&e(|_| settings(&[(INITIAL_WINDOW_SIZE, 5); 20]))));
    assert!((90..=100).contains(&e(|_| frame(DATA, 0, 1, &[]))));
    assert!((90..=100).contains(&e(|_| window(1, 1))));
    assert!((90..=100).contains(&e(|_| window(0, 1))));
    assert!((90..=100).contains(&e(|_| frame(PRIORITY, 0, 1, &[0; 5]))));
    assert!((90..=100).contains(&e(|i| frame(PRIORITY_UPDATE, 0, 0, &[&(i % 50 * 2 + 1).to_be_bytes()[..], b"u=1"].concat()))));
    assert!((90..=100).contains(&e(|_| frame(99, 0, 0, &[]))));
    assert!((90..=100).contains(&e(|i| [post(2 * i + 3), frame(RST_STREAM, 0, 2 * i + 3, &[0; 4])].concat())));
    assert!((90..=100).contains(&e(|i| frame(HEADERS, ENDS, 2 * i + 3, &plain(&[("x", "y")])))));
    // useful things are not counted
    assert_eq!(e(|_| window(0, 1024)), 1000);
    assert_eq!(e(|_| frame(DATA, 0, 1, b"x")), 1000);
    // and time heals
    let mut c = Client::new(lim, &[]);
    for _ in 0..1000 {
        c.now += Duration::from_millis(25);
        c.send(&frame(PING, 0, 0, &[0; 8]));
        c.pull();
    }
    assert_eq!(c.conn.failed(), None);
}

#[test]
fn a_client_that_does_not_read() {
    let mut c = Client::new(Limits { burst: 1 << 30, ..Limits::default() }, &[]);
    let n = (0..100_000).take_while(|_| c.send(&frame(PING, 0, 0, &[0; 8])).is_empty() && c.conn.failed().is_none()).count();
    assert!(n < 5000 && c.conn.failed() == Some(Code::Calm));
    let mut o = Vec::new();
    c.conn.turn(&mut o);
    assert!(o.len() < 70_000);
}

#[test]
fn header_bounds() {
    let lim = Limits { headers: 1000, ..Limits::default() };
    // a list that is too long is answered, and the table stays in step
    let mut c = Client::new(lim, &[]);
    let mut enc = Encoder::new(4096);
    let mut b = vec![];
    enc.put(&mut b, b"x-kept", b"value", Keep::Yes);
    (0..40).for_each(|_| enc.put(&mut b, b"x-kept", b"value", Keep::Yes));
    assert!(b.len() < 60 && c.send(&frame(HEADERS, ENDS, 1, &b)).is_empty());
    assert_eq!(c.told(), ["head 1 431 end"]);
    let mut b = vec![];
    for (n, v) in [(":method", "GET"), (":scheme", "https"), (":path", "/"), ("x-kept", "value")] {
        enc.put(&mut b, n.as_bytes(), v.as_bytes(), Keep::Yes);
    }
    assert_eq!(c.send(&frame(HEADERS, ENDS, 3, &b)).len(), 1);
    // a block without an end
    let endless = |part: &[u8]| {
        let mut c = Client::new(lim, &[]);
        c.send(&frame(HEADERS, 0, 1, &[]));
        let n = (0..1000).take_while(|_| c.send(&frame(CONTINUATION, 0, 1, part)).is_empty() && c.conn.failed().is_none()).count();
        assert_eq!(c.conn.failed(), Some(Code::Calm));
        n
    };
    assert!(endless(&[0x82; 100]) == 10 && endless(&[]) < 64);
}

#[test]
fn streams_at_a_time() {
    let mut c = Client::new(Limits { streams: 2, ..Limits::default() }, &[]);
    c.send(&[post(1), get(3), get(5)].concat());
    assert_eq!(c.told(), ["reset 5 Refused"]);
    // one that was given up still occupies whoever answers it
    c.send(&[frame(RST_STREAM, 0, 1, &[0, 0, 0, 8]), get(7)].concat());
    assert_eq!(c.told(), ["reset 7 Refused"]);
    c.conn.release(1);
    assert_eq!(c.send(&get(9)).len(), 1);
}

#[test]
fn leaving() {
    let mut c = client();
    c.send(&get(1));
    c.conn.leave();
    let away = c.pull();
    assert_eq!((away[0].kind, be32(&away[0].payload), away[1].kind), (GOAWAY, ID_MAX, PING));
    // under way when the client hears of it: still answered; what comes later is not looked at
    assert_eq!(c.send(&get(3)).len(), 1);
    c.send(&frame(PING, ACK, 0, &away[1].payload));
    assert_eq!(c.told(), ["away 3 None"]);
    assert!(c.send(&[get(5), post(7), frame(DATA, 0, 7, b"x")].concat()).is_empty());
    assert!(c.told().is_empty() && !c.conn.over());
    c.answer(1, 1);
    c.answer(3, 1);
    c.pull();
    assert!(c.conn.over() && c.conn.failed().is_none());
    // the client leaves
    let mut c = client();
    c.send(&[get(1), frame(GOAWAY, 0, 0, &[0; 8])].concat());
    assert!(!c.conn.over());
    c.answer(1, 1);
    c.pull();
    assert!(c.conn.over());
}

// ---- the driver, over loopback sockets

mod driven {
    use super::*;
    use crate::{serve, Ask, Body, Reply};
    use std::io::{self, BufRead, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread::JoinHandle;

    fn start(lim: Limits, h: impl Fn(Ask, Body, Reply) + Send + Sync + 'static) -> (TcpStream, JoinHandle<io::Result<()>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut c = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        let (s, _) = l.accept().unwrap();
        s.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
        s.set_nodelay(true).unwrap();
        let t = std::thread::spawn(move || serve(s.try_clone()?, s, lim, h));
        c.write_all(&greeting(&[(INITIAL_WINDOW_SIZE, 1 << 30)])).unwrap();
        c.write_all(&window(0, 1 << 30)).unwrap();
        (c, t)
    }

    fn next(c: &mut TcpStream) -> Option<Got> {
        let mut h = [0; 9];
        c.read_exact(&mut h).ok()?;
        let mut payload = vec![0; be32(&h) as usize >> 8];
        c.read_exact(&mut payload).unwrap();
        Some(Got { kind: h[3], flags: h[4], id: be32(&h[5..]), payload })
    }

    /// Reads until every one of `ids` has ended, how it ended and with which body; answers pings.
    fn ends(c: &mut TcpStream, ids: &[u32]) -> BTreeMap<u32, (Option<Code>, Vec<u8>)> {
        let (mut open, mut all) = (ids.to_vec(), BTreeMap::<u32, (Option<Code>, Vec<u8>)>::new());
        while !open.is_empty() {
            let g = next(c).expect("more");
            let e = all.entry(g.id).or_default();
            match g.kind {
                DATA => e.1.extend(g.payload),
                RST_STREAM => e.0 = Some(Code::from(be32(&g.payload))),
                PING if g.flags == 0 => c.write_all(&frame(PING, ACK, 0, &g.payload)).unwrap(),
                _ => {}
            }
            if g.kind == RST_STREAM || matches!(g.kind, DATA | HEADERS) && g.flags & END_STREAM != 0 {
                open.retain(|i| *i != g.id);
            }
        }
        all
    }

    /// What "/wait" has seen.
    static RESET: AtomicBool = AtomicBool::new(false);

    fn site(ask: Ask, mut body: Body, reply: Reply) {
        let _ = match ask.head.path.as_str() {
            "/up" => {
                let mut o = reply.begin(200, "x", None, "").unwrap();
                io::copy(&mut body, &mut o).and_then(|_| o.finish())
            }
            "/big" => {
                let n: usize = ask.head.query["n"].parse().unwrap();
                let all: Vec<u8> = (0..n).map(|i| i as u8).collect();
                reply.send(&he_http::Answer { status: 200, mime: "x", head: String::new(), body: all.into() })
            }
            "/short" => reply.begin(200, "x", Some(5), "").unwrap().write_all(b"abc"),
            "/none" => Ok(()),
            "/panic" => panic!("(wanted by a test)"),
            "/wait" => {
                RESET.store(body.read(&mut [0; 5]).is_err_and(|e| e.kind() == io::ErrorKind::ConnectionReset), Ordering::SeqCst);
                Ok(())
            }
            _ => reply.send(&he_http::fail(404, "no")),
        };
    }

    fn ask(id: u32, path: &str) -> Vec<u8> {
        frame(HEADERS, ENDS, id, &plain(&[(":method", "GET"), (":scheme", "http"), (":path", path)]))
    }

    #[test]
    fn many_at_once() {
        let (mut c, t) = start(Limits::default(), site);
        let sizes = [0usize, 1, 4096, 4097, 16_384, 16_385, 1 << 20, 3 << 20, 100_000];
        let ids: Vec<u32> = (0..90).map(|i| 2 * i + 1).collect();
        let b: Vec<u8> = ids.iter().flat_map(|&i| ask(i, &format!("/big?n={}", sizes[i as usize % 9]))).collect();
        c.write_all(&b).unwrap();
        let all = ends(&mut c, &ids);
        for i in ids {
            let (code, body) = &all[&i];
            assert!(code.is_none() && body.len() == sizes[i as usize % 9] && body.iter().enumerate().all(|(k, b)| *b == k as u8), "{i}");
        }
        drop(c);
        t.join().unwrap().unwrap();
    }

    #[test]
    fn bodies_and_ends() {
        let (mut c, t) = start(Limits::default(), site);
        c.write_all(&[ask(1, "/short"), ask(3, "/none"), ask(5, "/panic"), ask(7, "/x")].concat()).unwrap();
        let all = ends(&mut c, &[1, 3, 5, 7]);
        assert_eq!((all[&1].0, all[&1].1.as_slice()), (Some(Code::Internal), &b"abc"[..]));
        assert_eq!((all[&3].0, all[&5].0, all[&7].1.as_slice()), (None, None, &b"no"[..]));
        // more than the windows hold comes back while it is sent
        c.write_all(&post(9)).unwrap();
        let mut w = c.try_clone().unwrap();
        let n = 1000;
        let up = std::thread::spawn(move || {
            // (within the first windows: this client does not count what it is given)
            (0..n).for_each(|i| w.write_all(&frame(DATA, (i == n - 1) as u8, 9, &[i as u8; 1000])).unwrap());
        });
        let all = ends(&mut c, &[9]);
        up.join().unwrap();
        assert!(all[&9].0.is_none() && all[&9].1.chunks(1000).enumerate().all(|(i, b)| b == [i as u8; 1000]) && all[&9].1.len() == 1_000_000);
        // one who waits for a body learns that it does not come
        c.write_all(&frame(HEADERS, END_HEADERS, 11, &plain(&[(":method", "POST"), (":scheme", "http"), (":path", "/wait")]))).unwrap();
        c.write_all(&frame(RST_STREAM, 0, 11, &[0, 0, 0, 8])).unwrap();
        c.write_all(&ask(13, "/x")).unwrap();
        ends(&mut c, &[13]);
        // a client without requests is taken leave of
        let mut away = 0;
        while let Some(g) = next(&mut c) {
            match g.kind {
                GOAWAY => away += 1,
                PING => c.write_all(&frame(PING, ACK, 0, &g.payload)).unwrap(),
                _ => {}
            }
        }
        assert!(away == 2 && RESET.load(Ordering::SeqCst));
        t.join().unwrap().unwrap();
    }

    #[test]
    fn stalls_and_errors() {
        let lim = Limits { stall: Duration::from_millis(200), ..Limits::default() };
        let (mut c, t) = start(lim, site);
        c.write_all(&settings(&[(INITIAL_WINDOW_SIZE, 10)])).unwrap();
        c.write_all(&[ask(1, "/big?n=100"), ask(3, "/big?n=10")].concat()).unwrap();
        let all = ends(&mut c, &[1, 3]);
        assert_eq!((all[&1].0, all[&1].1.len(), all[&3].1.len()), (Some(Code::Cancel), 10, 10));
        c.write_all(&window(0, 0)).unwrap();
        let last = std::iter::from_fn(|| next(&mut c)).last().unwrap();
        assert_eq!((last.kind, Code::from(be32(&last.payload[4..]))), (GOAWAY, Code::Protocol));
        assert_eq!(t.join().unwrap().unwrap_err().kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn a_tunnel_and_a_stream_of_events() {
        let (events, inbox) = std::sync::mpsc::channel();
        let (mut c, t) = start(Limits::default(), move |ask, mut body, reply| {
            if ask.tunnel {
                let mut o = reply.accept(Some("chat")).unwrap();
                while let Ok(b) = body.fill_buf() {
                    let n = b.len();
                    if n == 0 {
                        return o.finish().unwrap();
                    }
                    o.write_all(b).unwrap();
                    body.consume(n);
                }
            } else {
                // handed to someone else, the handler is done
                events.send(reply.begin(200, "text/event-stream", None, "").unwrap()).unwrap();
            }
        });
        let connect = plain(&[(":method", "CONNECT"), (":protocol", "websocket"), (":scheme", "http"), (":path", "/ws"), (":authority", "x")]);
        c.write_all(&[frame(HEADERS, END_HEADERS, 1, &connect), ask(3, "/events")].concat()).unwrap();
        let mut o = inbox.recv().unwrap();
        for i in 0..20u8 {
            o.write_all(&[i; 3]).unwrap();
            c.write_all(&frame(DATA, 0, 1, &[i; 5])).unwrap();
            let (mut ws, mut ev) = (vec![], vec![]);
            while ws.len() < 5 || ev.len() < 3 {
                let g = next(&mut c).unwrap();
                match (g.kind, g.id) {
                    (DATA, 1) => ws.extend(g.payload),
                    (DATA, 3) => ev.extend(g.payload),
                    _ => {}
                }
            }
            assert_eq!((ws, ev), (vec![i; 5], vec![i; 3]));
        }
        o.finish().unwrap();
        c.write_all(&frame(DATA, END_STREAM, 1, &[])).unwrap();
        assert!(ends(&mut c, &[1, 3]).values().all(|e| e.0.is_none()));
        // whoever is still at it when the client goes gets an error, and the connection ends
        c.write_all(&ask(5, "/events")).unwrap();
        let mut o = inbox.recv().unwrap();
        drop(c);
        t.join().unwrap().ok();
        assert!(o.write_all(b"x").is_err());
    }
}
