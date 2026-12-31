//! The server's side of the handshake.
use crate::der;
use crate::hello::*;
use crate::schedule::{app_secrets, finished as mac, handshake_secrets};
use crate::types::*;
use crate::wire::{frame, put};
use he_crypt::{random, same, Secret};
use std::sync::Arc;

type Result<T> = std::result::Result<T, Alert>;

/// What the second ClientHello has to repeat.
#[derive(PartialEq)]
pub struct First {
    random: [u8; 32],
    session: Vec<u8>,
    suites: Vec<u16>,
}

/// What the Finished of the client has to be, and the secret of its data.
pub struct Last {
    expected: [u8; 32],
    app: [u8; 32],
}

fn choose_suite(offered: &[u16]) -> Option<Suite> {
    let ours = Suite::preferred();
    if ours[0] == Suite::ChaCha20Poly1305 {
        return ours.into_iter().find(|s| offered.contains(&s.code()));
    }
    // both are fast here: the client knows what is fast there
    offered.iter().find_map(|s| Suite::of(*s))
}

fn choose_protocol(s: &Server, offered: Option<&[&[u8]]>, quic: bool) -> Result<Option<Vec<u8>>> {
    match offered {
        _ if s.alpn.is_empty() => Ok(None),
        None if quic => Err(Alert::NO_APPLICATION_PROTOCOL),
        None => Ok(None),
        Some(o) => s.alpn.iter().find(|p| o.contains(&&p[..])).cloned().map(Some).ok_or(Alert::NO_APPLICATION_PROTOCOL),
    }
}

pub(crate) fn hello(c: &mut Core, s: Arc<Server>, first: Option<First>, m: &[u8]) -> Result<State> {
    let h = ClientHello::read(&m[4..])?;
    let quic = c.quic.is_some();
    match h.quic {
        None if quic => return Err(Alert::MISSING_EXTENSION),
        Some(_) if !quic => return Err(Alert::UNSUPPORTED_EXTENSION),
        _ if quic && !h.session.is_empty() => return Err(Alert::ILLEGAL_PARAMETER),
        _ => {}
    }
    let suite = choose_suite(&h.suites).ok_or(Alert::HANDSHAKE_FAILURE)?;
    if !h.schemes.contains(&ECDSA_P256_SHA256) || !h.groups.contains(&X25519) {
        return Err(Alert::HANDSHAKE_FAILURE);
    }
    let alpn = choose_protocol(&s, h.alpn.as_deref(), quic)?;
    let this = First { random: h.random, session: h.session.to_vec(), suites: h.suites };
    if first.as_ref().is_some_and(|f| *f != this || h.early || h.x25519.is_none()) {
        return Err(Alert::ILLEGAL_PARAMETER);
    }
    c.early |= h.early;
    c.hash.update(m);
    let Some(theirs) = h.x25519 else {
        c.retried();
        c.send(Level::Initial, server_hello(&RETRY, h.session, suite.code(), None));
        if !h.session.is_empty() {
            c.out.push_back(Event::Compat);
        }
        return Ok(State::Hello(s, Some(this)));
    };
    let ours = Secret::new();
    let share = ours.public();
    let shared = ours.agree(&theirs).ok_or(Alert::ILLEGAL_PARAMETER)?;
    c.info = Info { suite: Some(suite), alpn, server_name: h.server_name, quic: h.quic.map(<[u8]>::to_vec) };

    c.send(Level::Initial, server_hello(&random(), h.session, suite.code(), Some(&share)));
    if !h.session.is_empty() && first.is_none() {
        c.out.push_back(Event::Compat);
    }
    let ([client, server], master) = handshake_secrets(&shared, &c.hash());
    c.read_key(Level::Handshake, client);
    c.write_key(Level::Handshake, server);
    flight(c, &s.identity, &server);
    let [client_app, server_app] = app_secrets(&master, &c.hash());
    c.write_key(Level::App, server_app);
    Ok(State::ClientFinished(Last { expected: mac(&client, &c.hash()), app: client_app }))
}

/// EncryptedExtensions, Certificate, CertificateVerify, Finished
fn flight(c: &mut Core, id: &Identity, secret: &[u8; 32]) {
    let extensions = message(kind::ENCRYPTED_EXTENSIONS, |o| {
        frame::<2>(o, |o| {
            if let Some(p) = &c.info.alpn {
                put_extension(o, ext::ALPN, |o| frame::<2>(o, |o| frame::<1>(o, |o| o.extend(p))));
            }
            if let Some(q) = &c.quic {
                put_extension(o, ext::QUIC, |o| o.extend(q));
            }
        })
    });
    c.send(Level::Handshake, extensions);
    let certificate = message(kind::CERTIFICATE, |o| {
        o.push(0);
        frame::<3>(o, |o| {
            for cert in &id.chain {
                frame::<3>(o, |o| o.extend(cert));
                put(o, 0);
            }
        });
    });
    c.send(Level::Handshake, certificate);
    let signature = der::signature(&id.key.sign(&to_sign(&c.hash())));
    let verify = message(kind::CERTIFICATE_VERIFY, |o| {
        put(o, ECDSA_P256_SHA256);
        frame::<2>(o, |o| o.extend(signature));
    });
    c.send(Level::Handshake, verify);
    let mac = mac(secret, &c.hash());
    c.send(Level::Handshake, message(kind::FINISHED, |o| o.extend(mac)));
}

pub(crate) fn finished(c: &mut Core, last: Last, m: &[u8]) -> Result<State> {
    match m.len() {
        36 if same(&m[4..], &last.expected) => {}
        36 => return Err(Alert::DECRYPT_ERROR),
        _ => return Err(Alert::DECODE_ERROR),
    }
    c.read_key(Level::App, last.app);
    c.out.push_back(Event::Done);
    Ok(State::Open { client: false })
}
