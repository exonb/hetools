//! CURVE (25/ZMTP-CURVE, 26/CURVEZMQ): who the other side is, and nobody else reads it. The boxes are those of NaCl.
use crate::types::Bad;
use he_crypt::{random, same, Secret, XSalsaPoly};

/// A public or a secret key.
pub type Key = [u8; 32];

fn public(secret: &Key) -> Key {
    Secret::from(*secret).public()
}

/// A new pair: public, secret.
pub fn key_pair() -> (Key, Key) {
    let s = random();
    (public(&s), s)
}

/// Z85 (32/Z85), the way ZeroMQ writes keys: 40 characters.
const DIGITS: &[u8; 85] = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ.-:+=^!/*?&<>()[]{}@%$#";

pub fn key_to_text(k: &Key) -> String {
    let four = |b: &[u8]| {
        let n = b.iter().fold(0u32, |n, x| n << 8 | *x as u32);
        [52_200_625, 614_125, 7225, 85, 1].map(|d| DIGITS[(n / d % 85) as usize] as char)
    };
    k.chunks(4).flat_map(four).collect()
}

/// None: this is no key.
pub fn text_to_key(t: &str) -> Option<Key> {
    let mut k = [0; 32];
    if t.len() != 40 {
        return None;
    }
    for (k, t) in k.chunks_mut(4).zip(t.as_bytes().chunks(5)) {
        let n = t.iter().try_fold(0u64, |n, c| Some(n * 85 + DIGITS.iter().position(|d| d == c)? as u64))?;
        k.copy_from_slice(&u32::try_from(n).ok()?.to_be_bytes());
    }
    Some(k)
}

const TAG: usize = 16;

fn nonce<const N: usize>(name: &[u8], rest: [u8; N]) -> [u8; 24] {
    let mut n = [0; 24];
    n[..name.len()].copy_from_slice(name);
    n[name.len()..].copy_from_slice(&rest);
    n
}

/// Tag and sealed data.
fn seal(k: &XSalsaPoly, n: &[u8; 24], parts: &[&[u8]]) -> Vec<u8> {
    let mut b = vec![0; TAG];
    parts.iter().for_each(|p| b.extend_from_slice(p));
    let (tag, data) = b.split_at_mut(TAG);
    tag.copy_from_slice(&k.seal(n, data));
    b
}

fn open(k: &XSalsaPoly, n: &[u8; 24], b: &[u8]) -> Result<Vec<u8>, Bad> {
    let (tag, data) = b.split_first_chunk::<TAG>().ok_or(CUT)?;
    let mut d = data.to_vec();
    k.open(n, &mut d, tag).then_some(d).ok_or(Bad::Denied)
}

const CUT: Bad = Bad::Broken("a command of CURVE is cut");
const POINT: Bad = Bad::Broken("a key of CURVE that is none");

fn between(ours: &Key, theirs: &Key) -> Result<XSalsaPoly, Bad> {
    XSalsaPoly::between(ours, theirs).ok_or(POINT)
}

fn take<const N: usize>(b: &[u8]) -> Result<([u8; N], &[u8]), Bad> {
    b.split_first_chunk::<N>().map(|(a, b)| (*a, b)).ok_or(CUT)
}

/// One direction of a connection that is up.
pub(crate) struct Flow {
    key: XSalsaPoly,
    name: &'static [u8; 16],
    count: u64,
}

/// "\x07MESSAGE", a count of 8 bytes, the tag, the flags: here the data begins.
pub(crate) const FRONT: usize = 8 + 8 + TAG + 1;

impl Flow {
    /// The body of a MESSAGE.
    pub fn seal(&mut self, flags: u8, parts: &[&[u8]]) -> Vec<u8> {
        self.count += 1;
        let count = self.count.to_be_bytes();
        let mut b = Vec::with_capacity(FRONT + parts.iter().map(|p| p.len()).sum::<usize>());
        b.extend_from_slice(b"\x07MESSAGE");
        b.extend_from_slice(&count);
        b.extend_from_slice(&[0; TAG]);
        b.push(flags);
        parts.iter().for_each(|p| b.extend_from_slice(p));
        let (front, data) = b.split_at_mut(FRONT - 1);
        front[16..].copy_from_slice(&self.key.seal(&nonce(self.name, count), data));
        b
    }

    /// Opens a MESSAGE where it lies; gives its flags.
    pub fn open(&mut self, b: &mut [u8]) -> Result<u8, Bad> {
        if b.len() < FRONT || !b.starts_with(b"\x07MESSAGE") {
            return Err(Bad::Broken("a MESSAGE of CURVE was expected"));
        }
        let (front, data) = b.split_at_mut(FRONT - 1);
        let (count, tag) = take::<8>(&front[8..])?;
        let n = u64::from_be_bytes(count);
        if n <= self.count {
            return Err(Bad::Broken("a count of CURVE comes again"));
        }
        self.count = n;
        if !self.key.open(&nonce(self.name, count), data, &take(tag)?.0) {
            return Err(Bad::Broken("a MESSAGE of CURVE that can not be opened"));
        }
        Ok(data[0])
    }
}

const HELLO: &[u8; 16] = b"CurveZMQHELLO---";
const INITIATE: &[u8; 16] = b"CurveZMQINITIATE";
const READY: &[u8; 16] = b"CurveZMQREADY---";

/// The handshake, for either side. The functions take and give the data of the commands, without their names.
pub(crate) struct Hand {
    /// ours for good / made for this connection: public, secret
    long: (Key, Key),
    short: (Key, Key),
    /// client: the server's for good
    server: Key,
    /// server: what cookies are sealed with
    cookie: Key,
    /// between the keys made for this connection
    key: Option<XSalsaPoly>,
    sent: u64,
    heard: u64,
}

impl Hand {
    /// `server`: its key, for a client.
    pub fn new(secret: Key, server: Option<Key>) -> Hand {
        Hand { long: (public(&secret), secret), short: key_pair(), server: server.unwrap_or_default(), cookie: random(), key: None, sent: 0, heard: 0 }
    }

    fn count(&mut self) -> [u8; 8] {
        self.sent += 1;
        self.sent.to_be_bytes()
    }

    fn hears(&mut self, count: [u8; 8]) -> Result<[u8; 8], Bad> {
        let n = u64::from_be_bytes(count);
        if n <= self.heard {
            return Err(Bad::Broken("a count of CURVE comes again"));
        }
        self.heard = n;
        Ok(count)
    }

    fn key(&self) -> Result<XSalsaPoly, Bad> {
        self.key.clone().ok_or(CUT)
    }

    // ------------------------------------------------------------ client

    pub fn hello(&mut self) -> Result<Vec<u8>, Bad> {
        let n = self.count();
        let b = seal(&between(&self.short.1, &self.server)?, &nonce(HELLO, n), &[&[0; 64]]);
        Ok([&[1, 0][..], &[0; 72], &self.short.0, &n, &b].concat())
    }

    /// WELCOME -> INITIATE
    pub fn welcomed(&mut self, d: &[u8], properties: &[u8]) -> Result<Vec<u8>, Bad> {
        let (n, b) = take::<16>(d)?;
        let b = open(&between(&self.short.1, &self.server)?, &nonce(b"WELCOME-", n), b)?;
        let (theirs, cookie) = take::<32>(&b)?;
        if cookie.len() != 96 {
            return Err(CUT);
        }
        let key = between(&self.short.1, &theirs)?;
        let v: [u8; 16] = random();
        let vouch = seal(&between(&self.long.1, &theirs)?, &nonce(b"VOUCH---", v), &[&self.short.0, &self.server]);
        let n = self.count();
        let b = seal(&key, &nonce(INITIATE, n), &[&self.long.0, &v, &vouch, properties]);
        self.key = Some(key);
        Ok([cookie, &n, &b].concat())
    }

    /// READY -> the server's properties
    pub fn readied(&mut self, d: &[u8]) -> Result<Vec<u8>, Bad> {
        let (n, b) = take::<8>(d)?;
        open(&self.key()?, &nonce(READY, self.hears(n)?), b)
    }

    // ------------------------------------------------------------ server

    /// HELLO -> WELCOME. What this makes is kept only in the cookie.
    pub fn greeted(&mut self, d: &[u8]) -> Result<Vec<u8>, Bad> {
        let (version, d) = take::<2>(d)?;
        let (filler, d) = take::<72>(d)?;
        let (theirs, d) = take::<32>(d)?;
        let (n, b) = take::<8>(d)?;
        if version != [1, 0] || filler != [0; 72] || b.len() != 80 {
            return Err(Bad::Broken("HELLO of CURVE"));
        }
        let long = between(&self.long.1, &theirs)?;
        if open(&long, &nonce(HELLO, self.hears(n)?), b)? != [0; 64] {
            return Err(Bad::Broken("HELLO of CURVE"));
        }
        let (public, secret) = std::mem::take(&mut self.short);
        let (c, w): ([u8; 16], [u8; 16]) = (random(), random());
        let cookie = seal(&XSalsaPoly::new(&self.cookie), &nonce(b"COOKIE--", c), &[&theirs, &secret]);
        Ok([&w[..], &seal(&long, &nonce(b"WELCOME-", w), &[&public, &c, &cookie])].concat())
    }

    /// INITIATE -> the client's key, which it has proved to own, and its properties
    pub fn initiated(&mut self, d: &[u8]) -> Result<(Key, Vec<u8>), Bad> {
        let (c, d) = take::<16>(d)?;
        let (cookie, d) = take::<80>(d)?;
        let (n, b) = take::<8>(d)?;
        let cookie = open(&XSalsaPoly::new(&std::mem::take(&mut self.cookie)), &nonce(b"COOKIE--", c), &cookie)?;
        let (theirs, secret) = take::<32>(&cookie)?;
        let secret = take::<32>(secret)?.0;
        let key = between(&secret, &theirs)?;
        let mut b = open(&key, &nonce(INITIATE, self.hears(n)?), b)?;
        let (long, rest) = take::<32>(&b)?;
        let (v, rest) = take::<16>(rest)?;
        let (vouch, _) = take::<80>(rest)?;
        let vouch = open(&between(&secret, &long)?, &nonce(b"VOUCH---", v), &vouch)?;
        if !same(&vouch, &[theirs, self.long.0].concat()) {
            return Err(Bad::Denied);
        }
        self.key = Some(key);
        Ok((long, b.split_off(32 + 16 + 80)))
    }

    pub fn ready(&mut self, properties: &[u8]) -> Result<Vec<u8>, Bad> {
        let n = self.count();
        Ok([&n[..], &seal(&self.key()?, &nonce(READY, n), &[properties])].concat())
    }

    /// Incoming and outgoing, from now on.
    pub fn flows(self, serves: bool) -> Result<(Flow, Flow), Bad> {
        let (c, s) = (b"CurveZMQMESSAGEC", b"CurveZMQMESSAGES");
        let (theirs, ours) = if serves { (c, s) } else { (s, c) };
        let key = self.key()?;
        Ok((Flow { key: key.clone(), name: theirs, count: self.heard }, Flow { key, name: ours, count: self.sent }))
    }
}
