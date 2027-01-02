mod hostile;
#[path = "../../../algo/he_crypt/src/testing/kept.rs"]
mod kept;
mod net;
mod pair;
mod quic;
mod trace;

use crate::hello::{ext, message, ECDSA_P256_SHA256, TLS13, X25519};
use crate::record::{Got, Receiver, Sender};
use crate::types::*;
use crate::wire::{frame, put};
use he_crypt::SigningKey;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, UNIX_EPOCH};

fn hex(s: &str) -> Vec<u8> {
    s.as_bytes().chunks(2).map(|x| u8::from_str_radix(std::str::from_utf8(x).unwrap(), 16).unwrap()).collect()
}

fn hex32(s: &str) -> [u8; 32] {
    hex(s).try_into().unwrap()
}

/// SplitMix64: the same numbers in every run.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let z = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        let z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.next() as u8).collect()
    }
}

fn identity() -> Identity {
    Identity::self_signed(SigningKey::new(), &["localhost", "127.0.0.1"], UNIX_EPOCH, Duration::from_secs(1 << 32)).unwrap()
}

/// One server for all tests, with two protocols.
fn server() -> Arc<Server> {
    static ONE: OnceLock<Arc<Server>> = OnceLock::new();
    ONE.get_or_init(|| Arc::new(Server { identity: identity(), alpn: vec![b"h2".to_vec(), b"http/1.1".to_vec()] })).clone()
}

fn client() -> Client {
    Client { pins: vec![server().identity.fingerprint()], any: false, roots: vec![], server_name: Some("LocalHost".into()), alpn: vec![b"http/1.1".to_vec()] }
}

/// One side of a connection in memory.
struct Side {
    receiver: Receiver,
    sender: Sender,
    /// to be sent
    wire: Vec<u8>,
    data: Vec<u8>,
    done: bool,
    closed: bool,
}

impl Side {
    fn new(h: Handshake, client: bool) -> Side {
        Side { receiver: Receiver::new(h), sender: Sender::new(client), wire: Vec::new(), data: Vec::new(), done: false, closed: false }
    }

    fn server() -> Side {
        Side::new(Handshake::server(&server(), None), false)
    }

    fn client(suites: &[Suite], shares: bool) -> Side {
        Side::new(Handshake::client_with(&client(), None, suites, shares), true)
    }

    fn run(&mut self) -> Result<(), Error> {
        loop {
            match self.receiver.step()? {
                Got::More => return Ok(()),
                Got::Closed => {
                    self.closed = true;
                    return Ok(());
                }
                Got::Data => {
                    let d = self.receiver.data();
                    let n = d.len();
                    self.data.extend(d);
                    self.receiver.consume(n);
                }
                Got::Event(e) => {
                    self.done |= e == Event::Done;
                    self.sender.apply(self.receiver.info().suite, &e, &mut self.wire);
                }
            }
        }
    }

    fn take(&mut self, mut d: &[u8]) -> Result<(), Error> {
        while !d.is_empty() {
            let space = self.receiver.space();
            let n = space.len().min(d.len());
            assert!(n > 0, "there is always room after More");
            space[..n].copy_from_slice(&d[..n]);
            self.receiver.filled(n);
            d = &d[n..];
            self.run()?;
        }
        Ok(())
    }

    fn sent(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.wire)
    }
}

/// All flights to the end; the errors of client and server.
fn talk(c: &mut Side, s: &mut Side) -> [Result<(), Error>; 2] {
    let mut r = [c.run(), s.run()];
    while !(c.wire.is_empty() && s.wire.is_empty()) {
        let (to_server, to_client) = (c.sent(), s.sent());
        r[1] = r[1].and(s.take(&to_server));
        r[0] = r[0].and(c.take(&to_client));
    }
    r
}

fn connected(suites: &[Suite]) -> (Side, Side) {
    let (mut c, mut s) = (Side::client(suites, true), Side::server());
    assert_eq!(talk(&mut c, &mut s), [Ok(()); 2]);
    assert!(c.done && s.done);
    (c, s)
}

/// A ClientHello made by hand.
#[derive(Clone)]
struct Hello {
    version: u16,
    session: Vec<u8>,
    suites: Vec<u16>,
    compression: Vec<u8>,
    extensions: Vec<(u16, Vec<u8>)>,
    tail: Vec<u8>,
}

fn list(items: &[u16]) -> Vec<u8> {
    let mut o = Vec::new();
    frame::<2>(&mut o, |o| items.iter().for_each(|x| put(o, *x)));
    o
}

fn shares(items: &[(u16, &[u8])]) -> Vec<u8> {
    let mut o = Vec::new();
    frame::<2>(&mut o, |o| {
        for (group, share) in items {
            put(o, *group);
            frame::<2>(o, |o| o.extend(*share));
        }
    });
    o
}

impl Hello {
    /// What a browser may send, with things nobody knows.
    fn new(share: &[u8]) -> Hello {
        let versions = vec![6, 0x5a, 0x5a, 3, 4, 3, 3];
        let extensions = vec![
            (0x1a1a, vec![]),
            (ext::SERVER_NAME, hex("000e00000b4578616d706c652e636f6d")),
            (0xff01, vec![0]),
            (ext::SUPPORTED_GROUPS, list(&[0x2a2a, 0x11ec, X25519, 0x17])),
            (ext::ALPN, b"\0\x0c\x02h2\x08http/1.1".to_vec()),
            (ext::SIGNATURE_ALGORITHMS, list(&[ECDSA_P256_SHA256, 0x0804])),
            (ext::KEY_SHARE, shares(&[(0x2a2a, &[0]), (0x11ec, &[7; 1216]), (X25519, share)])),
            (ext::PSK_MODES, vec![1, 1]),
            (ext::SUPPORTED_VERSIONS, versions),
            (0x3a3a, vec![0]),
        ];
        Hello { version: 0x0303, session: vec![9; 32], suites: vec![0x4a4a, 0x1301, 0x1302, 0x1303, 0xc02b], compression: vec![0], extensions, tail: vec![] }
    }

    fn set(&mut self, id: u16, data: Option<Vec<u8>>) {
        let at = self.extensions.iter().position(|e| e.0 == id);
        match (at, data) {
            (Some(i), Some(d)) => self.extensions[i].1 = d,
            (Some(i), None) => drop(self.extensions.remove(i)),
            (None, Some(d)) => self.extensions.push((id, d)),
            (None, None) => {}
        }
    }

    fn message(&self) -> Vec<u8> {
        message(1, |o| {
            put(o, self.version);
            o.extend([5; 32]);
            frame::<1>(o, |o| o.extend(&self.session));
            o.extend(list(&self.suites));
            frame::<1>(o, |o| o.extend(&self.compression));
            frame::<2>(o, |o| self.extensions.iter().for_each(|(id, d)| crate::hello::put_extension(o, *id, |o| o.extend(d))));
            o.extend(&self.tail);
        })
    }
}

#[test]
fn constants() {
    assert_eq!(crate::hello::RETRY, he_hash::sha256(b"HelloRetryRequest"));
    assert_eq!(TLS13, 0x0304);
    assert_eq!(format!("{} {}", Alert::NO_APPLICATION_PROTOCOL, Alert(200)), "no_application_protocol alert 200");
}
