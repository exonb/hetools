//! WebSocket (RFC 6455) without extensions, both sides.
use he_crypt::random;
use he_hash::b64;
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::{Arc, Mutex};

pub const TEXT: u8 = 1;
pub const BIN: u8 = 2;
const CLOSE: u8 = 8;
const PING: u8 = 9;
const PONG: u8 = 10;
const MAX: u64 = 64 << 20;

struct To {
    w: Box<dyn Write + Send>,
    /// what lies under `w`, to end it
    tcp: TcpStream,
    /// a client masks what it sends (RFC 6455, 5.1)
    masks: bool,
    b: Vec<u8>,
}

/// The sending half; clones send on the same connection, message by message.
#[derive(Clone)]
pub struct WsOut(Arc<Mutex<To>>);

pub struct WsIn {
    r: Box<dyn BufRead + Send>,
    tcp: TcpStream,
    masked: bool,
    out: WsOut,
}

/// The halves after the opening. `tcp`: the socket under `r` and `w`; `client`: which side this is.
fn halves(r: Box<dyn BufRead + Send>, w: Box<dyn Write + Send>, tcp: TcpStream, client: bool) -> io::Result<(WsIn, WsOut)> {
    let out = WsOut(Arc::new(Mutex::new(To { w, tcp: tcp.try_clone()?, masks: client, b: Vec::new() })));
    Ok((WsIn { r, tcp, masked: !client, out: out.clone() }, out))
}

/// Answer the request whose head has been read; `key`: its `Sec-WebSocket-Key`.
pub fn upgrade(s: BufReader<TcpStream>, key: &str, protocol: Option<&str>) -> io::Result<(WsIn, WsOut)> {
    let (w, tcp) = (s.get_ref().try_clone()?, s.get_ref().try_clone()?);
    upgrade_on(Box::new(s), Box::new(w), tcp, key, protocol)
}

/// The same over something else than the bare socket, such as TLS; `tcp` lies under it.
pub fn upgrade_on(r: Box<dyn BufRead + Send>, mut w: Box<dyn Write + Send>, tcp: TcpStream, key: &str, protocol: Option<&str>) -> io::Result<(WsIn, WsOut)> {
    let p = protocol.map(|p| format!("Sec-WebSocket-Protocol: {p}\r\n")).unwrap_or_default();
    w.write_all(format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n{p}\r\n", accept_key(key)).as_bytes())?;
    tcp.set_read_timeout(None)?;
    halves(r, w, tcp, false)
}

/// The client's side: ask for `target` (path and query) at `host` over a connection that is there.
pub fn connect_on(mut r: Box<dyn BufRead + Send>, mut w: Box<dyn Write + Send>, tcp: TcpStream, host: &str, target: &str, protocol: Option<&str>) -> io::Result<(WsIn, WsOut)> {
    if [host, target, protocol.unwrap_or("")].iter().any(|s| s.contains(|c: char| c.is_ascii_control() || c == ' ')) {
        return Err(ErrorKind::InvalidInput.into());
    }
    let key = b64(&random::<16>());
    let p = protocol.map(|p| format!("Sec-WebSocket-Protocol: {p}\r\n")).unwrap_or_default();
    w.write_all(format!("GET {target} HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n{p}\r\n").as_bytes())?;
    // (an answer has the form of a request: its status is where the path would be)
    let h = crate::read_head(&mut r)?.ok_or(ErrorKind::UnexpectedEof)?;
    if h.path != "101" || !h.header("upgrade").eq_ignore_ascii_case("websocket") || h.header("sec-websocket-accept") != accept_key(&key) || protocol.is_some_and(|p| h.header("sec-websocket-protocol") != p) {
        return Err(io::Error::new(ErrorKind::ConnectionRefused, format!("no WebSocket there: {}", h.path)));
    }
    halves(r, w, tcp, true)
}

/// Eight bytes at a time; `d` begins with the first byte of the key.
fn mask(d: &mut [u8], key: [u8; 4]) {
    let k = u64::from_ne_bytes([key, key].concat().try_into().expect("8 bytes"));
    let (all, rest) = d.as_chunks_mut::<8>();
    all.iter_mut().for_each(|x| *x = (u64::from_ne_bytes(*x) ^ k).to_ne_bytes());
    rest.iter_mut().zip(key.iter().cycle()).for_each(|(x, k)| *x ^= k);
}

impl WsOut {
    pub fn message(&self, op: u8, d: &[u8]) -> io::Result<()> {
        let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let To { w, masks, b, .. } = &mut *g;
        let m = if *masks { 0x80 } else { 0 };
        b.clear();
        b.push(0x80 | op);
        match d.len() {
            n @ 0..=125 => b.push(m | n as u8),
            n @ 126..=0xffff => {
                b.push(m | 126);
                b.extend((n as u16).to_be_bytes());
            }
            n => {
                b.push(m | 127);
                b.extend((n as u64).to_be_bytes());
            }
        }
        if *masks {
            let key = random();
            b.extend(key);
            let from = b.len();
            b.extend_from_slice(d);
            mask(&mut b[from..], key);
        } else {
            b.extend_from_slice(d);
        }
        w.write_all(b)
    }

    pub fn close(&self) {
        let _ = self.message(CLOSE, &[]);
        let _ = self.0.lock().unwrap_or_else(|e| e.into_inner()).tcp.shutdown(Shutdown::Both);
    }
}

impl WsIn {
    /// To set how long it waits, or to end it from another thread.
    pub fn socket(&self) -> &TcpStream {
        &self.tcp
    }

    /// The next message with its kind; None: closed.
    pub fn message(&mut self) -> io::Result<Option<(u8, Vec<u8>)>> {
        let (mut all, mut kind) = (Vec::new(), 0);
        loop {
            let (last, op, d) = self.frame(MAX - all.len() as u64)?;
            match op {
                CLOSE => return Ok(None),
                PING => self.out.message(PONG, &d)?,
                PONG => {}
                _ => {
                    if op != 0 {
                        kind = op;
                    }
                    if all.is_empty() {
                        all = d;
                    } else {
                        all.extend(d);
                    }
                    if last {
                        return Ok(Some((kind, all)));
                    }
                }
            }
        }
    }

    fn frame(&mut self, max: u64) -> io::Result<(bool, u8, Vec<u8>)> {
        let r = &mut self.r;
        let mut h = [0u8; 2];
        r.read_exact(&mut h)?;
        let n = match h[1] & 0x7f {
            126 => {
                let mut x = [0u8; 2];
                r.read_exact(&mut x)?;
                u16::from_be_bytes(x) as u64
            }
            127 => {
                let mut x = [0u8; 8];
                r.read_exact(&mut x)?;
                u64::from_be_bytes(x)
            }
            n => n as u64,
        };
        if n > max || (h[1] & 0x80 != 0) != self.masked {
            return Err(ErrorKind::InvalidData.into());
        }
        let mut key = [0u8; 4];
        if self.masked {
            r.read_exact(&mut key)?;
        }
        let mut d = Vec::with_capacity((n as usize).min(2 << 20));
        if r.take(n).read_to_end(&mut d)? as u64 != n {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        if self.masked {
            mask(&mut d, key);
        }
        Ok((h[0] & 0x80 != 0, h[0] & 0x0f, d))
    }
}

fn accept_key(key: &str) -> String {
    b64(&sha1(format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes()))
}

/// Only for the accept key of the upgrade.
fn sha1(d: &[u8]) -> [u8; 20] {
    let mut m = d.to_vec();
    m.push(0x80);
    m.resize(m.len().next_multiple_of(64) + if m.len() % 64 > 56 || m.len() % 64 == 0 { 64 } else { 0 }, 0);
    let n = m.len();
    m[n - 8..].copy_from_slice(&(d.len() as u64 * 8).to_be_bytes());
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    for b in m.chunks(64) {
        let mut w = [0u32; 80];
        for i in 0..80 {
            w[i] = if i < 16 { u32::from_be_bytes(b[4 * i..4 * i + 4].try_into().expect("4 bytes")) } else { (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1) };
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, x) in w.iter().enumerate() {
            let (f, k) = match i / 20 {
                0 => ((b & c) | (!b & d), 0x5A827999),
                1 => (b ^ c ^ d, 0x6ED9EBA1),
                2 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*x);
            (e, d, c, b, a) = (d, c, b.rotate_left(30), a, t);
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e]) {
            *x = x.wrapping_add(y);
        }
    }
    let mut o = [0; 20];
    h.iter().enumerate().for_each(|(i, x)| o[4 * i..4 * i + 4].copy_from_slice(&x.to_be_bytes()));
    o
}
