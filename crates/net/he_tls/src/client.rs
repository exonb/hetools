//! The client's side of the handshake. The certificate is compared with the hashes that are known, or judged by those above it.
use crate::cert::fingerprint;
use crate::{chain, der};
use crate::hello::*;
use crate::schedule::{app_secrets, finished as mac, handshake_secrets};
use crate::types::*;
use crate::wire::{all, frame, put, Wire};
use he_crypt::{p256_verify, random, same, Secret};
use std::time::SystemTime;

/// ECDSA, RSA-PSS, Ed25519, and for the certificates above the first RSA as it was
const ANY_SIGNATURE: [u16; 10] = [ECDSA_P256_SHA256, 0x0804, 0x0805, 0x0806, 0x0503, 0x0603, 0x0807, 0x0401, 0x0501, 0x0601];
/// what [`chain`] understands; the server itself has to sign with the first
const ECDSA: [u16; 2] = [ECDSA_P256_SHA256, 0x0503];

type Result<T> = std::result::Result<T, Alert>;

/// Before the ServerHello.
pub struct Start {
    client: Client,
    random: [u8; 32],
    session: Vec<u8>,
    secret: Secret,
    suites: Vec<Suite>,
    /// whether the ClientHello has the share of `secret`
    shares: bool,
    /// the suite of a HelloRetryRequest, and its cookie
    retry: Option<(Suite, Vec<u8>)>,
}

/// After the ServerHello.
pub struct Agreed {
    client: Client,
    /// a session id was sent, and no change_cipher_spec record yet
    compat: bool,
    ours: [u8; 32],
    theirs: [u8; 32],
    master: [u8; 32],
    /// a certificate was asked for
    pub asked: bool,
}

impl Start {
    pub fn new(client: Client, quic: bool, suites: &[Suite], shares: bool) -> Start {
        let session = if quic { Vec::new() } else { random::<32>().to_vec() };
        Start { client, random: random(), session, secret: Secret::new(), suites: suites.to_vec(), shares, retry: None }
    }

    pub(crate) fn hello(&self, c: &mut Core) {
        let m = message(kind::CLIENT_HELLO, |o| {
            put(o, LEGACY);
            o.extend(self.random);
            frame::<1>(o, |o| o.extend(&self.session));
            frame::<2>(o, |o| self.suites.iter().for_each(|s| put(o, s.code())));
            o.extend([1, 0]);
            frame::<2>(o, |o| self.extensions(o, c.quic.as_deref()));
        });
        c.send(Level::Initial, m);
    }

    fn extensions(&self, o: &mut Vec<u8>, quic: Option<&[u8]>) {
        if let Some(n) = &self.client.server_name {
            put_extension(o, ext::SERVER_NAME, |o| {
                frame::<2>(o, |o| {
                    o.push(0);
                    frame::<2>(o, |o| o.extend(n.as_bytes()));
                });
            });
        }
        put_extension(o, ext::SUPPORTED_VERSIONS, |o| frame::<1>(o, |o| put(o, TLS13)));
        put_extension(o, ext::SUPPORTED_GROUPS, |o| frame::<2>(o, |o| put(o, X25519)));
        let known: &[u16] = match (self.client.any, self.client.roots.is_empty()) {
            (true, _) => &ANY_SIGNATURE,
            (_, false) => &ECDSA,
            _ => &ECDSA[..1],
        };
        put_extension(o, ext::SIGNATURE_ALGORITHMS, |o| frame::<2>(o, |o| known.iter().for_each(|s| put(o, *s))));
        put_extension(o, ext::KEY_SHARE, |o| {
            frame::<2>(o, |o| {
                if self.shares {
                    put(o, X25519);
                    frame::<2>(o, |o| o.extend(self.secret.public()));
                }
            });
        });
        if !self.client.alpn.is_empty() {
            put_extension(o, ext::ALPN, |o| frame::<2>(o, |o| self.client.alpn.iter().for_each(|p| frame::<1>(o, |o| o.extend(p)))));
        }
        if let Some((_, cookie)) = self.retry.as_ref().filter(|r| !r.1.is_empty()) {
            put_extension(o, ext::COOKIE, |o| frame::<2>(o, |o| o.extend(cookie)));
        }
        if let Some(q) = quic {
            put_extension(o, ext::QUIC, |o| o.extend(q));
        }
    }
}

pub(crate) fn server_hello(c: &mut Core, start: Start, m: &[u8]) -> Result<State> {
    let mut w = Wire(&m[4..]);
    let (version, random, session) = (w.u16()?, w.array::<32>()?, w.framed::<1>()?);
    let (suite, compression) = (w.u16()?, w.number::<1>()?);
    // an old server may leave them out
    let x = if w.0.is_empty() { Extensions(Vec::new()) } else { Extensions::last(&mut w)? };
    match x.read(ext::SUPPORTED_VERSIONS, Wire::u16)? {
        None => return Err(Alert::PROTOCOL_VERSION),
        Some(TLS13) if version == LEGACY => {}
        Some(_) => return Err(Alert::ILLEGAL_PARAMETER),
    }
    let suite = Suite::of(suite).filter(|s| start.suites.contains(s)).ok_or(Alert::ILLEGAL_PARAMETER)?;
    if session != start.session || compression != 0 || start.retry.as_ref().is_some_and(|r| r.0 != suite) {
        return Err(Alert::ILLEGAL_PARAMETER);
    }
    let retry = random == RETRY;
    let known = |id| matches!(id, ext::SUPPORTED_VERSIONS | ext::KEY_SHARE) || retry && id == ext::COOKIE;
    if x.0.iter().any(|e| !known(e.0)) {
        return Err(Alert::UNSUPPORTED_EXTENSION);
    }
    if retry {
        return again(c, start, suite, &x, m);
    }
    let share = x.read(ext::KEY_SHARE, |w| Ok((w.u16()?, w.framed::<2>()?)))?.ok_or(Alert::MISSING_EXTENSION)?;
    let theirs: [u8; 32] = match share {
        (X25519, s) if start.shares => s.try_into().map_err(|_| Alert::ILLEGAL_PARAMETER)?,
        _ => return Err(Alert::ILLEGAL_PARAMETER),
    };
    let shared = start.secret.agree(&theirs).ok_or(Alert::ILLEGAL_PARAMETER)?;
    c.hash.update(m);
    c.info.suite = Some(suite);
    let ([ours, theirs], master) = handshake_secrets(&shared, &c.hash());
    c.read_key(Level::Handshake, theirs);
    c.write_key(Level::Handshake, ours);
    let compat = !start.session.is_empty() && start.retry.is_none();
    Ok(State::Extensions(Agreed { client: start.client, compat, ours, theirs, master, asked: false }))
}

/// A HelloRetryRequest; it has to change something.
fn again(c: &mut Core, start: Start, suite: Suite, x: &Extensions, m: &[u8]) -> Result<State> {
    if start.retry.is_some() {
        return Err(Alert::UNEXPECTED_MESSAGE);
    }
    let cookie = x.read(ext::COOKIE, Wire::framed::<2>)?;
    let group = x.read(ext::KEY_SHARE, Wire::u16)?;
    if cookie.is_some_and(<[u8]>::is_empty) {
        return Err(Alert::DECODE_ERROR);
    }
    if group.is_some_and(|g| g != X25519 || start.shares) || group.is_none() && cookie.is_none() {
        return Err(Alert::ILLEGAL_PARAMETER);
    }
    c.retried();
    c.hash.update(m);
    if !start.session.is_empty() {
        c.out.push_back(Event::Compat);
    }
    let shares = start.shares || group.is_some();
    let start = Start { shares, retry: Some((suite, cookie.unwrap_or_default().to_vec())), ..start };
    start.hello(c);
    Ok(State::ServerHello(Box::new(start)))
}

pub(crate) fn extensions(c: &mut Core, a: Agreed, m: &[u8]) -> Result<State> {
    let x = Extensions::last(&mut Wire(&m[4..]))?;
    for (id, data) in &x.0 {
        match *id {
            ext::SUPPORTED_GROUPS => {}
            ext::SERVER_NAME if a.client.server_name.is_some() && data.is_empty() => {}
            ext::ALPN if !a.client.alpn.is_empty() => {}
            ext::QUIC if c.quic.is_some() => {}
            ext::SUPPORTED_VERSIONS | ext::KEY_SHARE | ext::COOKIE | ext::SIGNATURE_ALGORITHMS => return Err(Alert::ILLEGAL_PARAMETER),
            _ => return Err(Alert::UNSUPPORTED_EXTENSION),
        }
    }
    c.info.alpn = match x.read(ext::ALPN, names)?.as_deref() {
        None if c.quic.is_some() && !a.client.alpn.is_empty() => return Err(Alert::NO_APPLICATION_PROTOCOL),
        None => None,
        Some([p]) if a.client.alpn.iter().any(|q| q == p) => Some(p.to_vec()),
        Some(_) => return Err(Alert::ILLEGAL_PARAMETER),
    };
    c.info.quic = x.get(ext::QUIC).map(<[u8]>::to_vec);
    if c.quic.is_some() && c.info.quic.is_none() {
        return Err(Alert::MISSING_EXTENSION);
    }
    c.info.server_name.clone_from(&a.client.server_name);
    c.hash.update(m);
    Ok(State::Certificate(a))
}

/// A CertificateRequest: there will be none.
pub(crate) fn request(c: &mut Core, a: Agreed, m: &[u8]) -> Result<State> {
    let mut w = Wire(&m[4..]);
    if !w.framed::<1>()?.is_empty() {
        return Err(Alert::ILLEGAL_PARAMETER);
    }
    Extensions::last(&mut w)?.get(ext::SIGNATURE_ALGORITHMS).ok_or(Alert::MISSING_EXTENSION)?;
    c.hash.update(m);
    Ok(State::Certificate(Agreed { asked: true, ..a }))
}

pub(crate) fn certificate(c: &mut Core, a: Agreed, m: &[u8]) -> Result<State> {
    let mut w = Wire(&m[4..]);
    let context = w.framed::<1>()?;
    let list = all(w.framed::<3>()?, |w| Ok((w.framed::<3>()?, w.framed::<2>()?)))?;
    w.end()?;
    if !context.is_empty() {
        return Err(Alert::ILLEGAL_PARAMETER);
    }
    // extensions answer to some of the ClientHello, and there were none
    if list.iter().any(|e| !e.1.is_empty()) {
        return Err(Alert::UNSUPPORTED_EXTENSION);
    }
    let first = list.first().ok_or(Alert::DECODE_ERROR)?.0;
    if a.client.any {
        c.hash.update(m);
        return Ok(State::CertificateVerify(a, [0; 65]));
    }
    let key = match &a.client.server_name {
        _ if a.client.pins.contains(&fingerprint(first)) => der::certificate_key(first).ok_or(Alert::UNSUPPORTED_CERTIFICATE)?,
        Some(host) if !a.client.roots.is_empty() => {
            let chain: Vec<_> = list.iter().map(|e| e.0).collect();
            chain::judge(&chain, &a.client.roots, host, SystemTime::now())?
        }
        _ => return Err(Alert::CERTIFICATE_UNKNOWN),
    };
    c.hash.update(m);
    Ok(State::CertificateVerify(a, key))
}

pub(crate) fn verify(c: &mut Core, a: Agreed, key: &[u8; 65], m: &[u8]) -> Result<State> {
    let mut w = Wire(&m[4..]);
    let (scheme, signature) = (w.u16()?, w.framed::<2>()?);
    w.end()?;
    if a.client.any {
        c.hash.update(m);
        return Ok(State::ServerFinished(a));
    }
    if scheme != ECDSA_P256_SHA256 {
        return Err(Alert::ILLEGAL_PARAMETER);
    }
    if !der::read_signature(signature).is_some_and(|s| p256_verify(key, &to_sign(&c.hash()), &s)) {
        return Err(Alert::DECRYPT_ERROR);
    }
    c.hash.update(m);
    Ok(State::ServerFinished(a))
}

pub(crate) fn finished(c: &mut Core, a: Agreed, m: &[u8]) -> Result<State> {
    match m.len() {
        36 if same(&m[4..], &mac(&a.theirs, &c.hash())) => {}
        36 => return Err(Alert::DECRYPT_ERROR),
        _ => return Err(Alert::DECODE_ERROR),
    }
    c.hash.update(m);
    let [client_app, server_app] = app_secrets(&a.master, &c.hash());
    if a.compat {
        c.out.push_back(Event::Compat);
    }
    if a.asked {
        // no context and no certificate
        c.send(Level::Handshake, message(kind::CERTIFICATE, |o| o.extend([0; 4])));
    }
    let mac = mac(&a.ours, &c.hash());
    c.send(Level::Handshake, message(kind::FINISHED, |o| o.extend(mac)));
    c.write_key(Level::App, client_app);
    c.read_key(Level::App, server_app);
    c.out.push_back(Event::Done);
    Ok(State::Open { client: true })
}
