//! The frame of the state machine: whole messages out of bytes, and one message after the other through the states.
use crate::client::{self, Start};
use crate::hello::{kind, message};
use crate::server;
use crate::types::*;
use crate::wire::Wire;
use he_hash::Sha256;
use std::collections::VecDeque;
use std::sync::Arc;

/// Certificates may be longer than all else.
const MOST: usize = 1 << 16;
const MOST_CERTIFICATE: usize = 1 << 18;

impl Core {
    pub fn hash(&self) -> [u8; 32] {
        self.hash.clone().finish()
    }

    /// Part of the transcript, and to be sent, together with the message before it if nothing is in between.
    pub fn send(&mut self, level: Level, m: Vec<u8>) {
        self.hash.update(&m);
        match self.out.back_mut() {
            Some(Event::Send(l, before)) if *l == level => before.extend(m),
            _ => self.out.push_back(Event::Send(level, m)),
        }
    }

    pub fn read_key(&mut self, level: Level, secret: [u8; 32]) {
        self.level = level;
        self.out.push_back(Event::ReadKey(level, secret));
    }

    pub fn write_key(&mut self, level: Level, secret: [u8; 32]) {
        self.out.push_back(Event::WriteKey(level, secret));
    }

    /// The first ClientHello counts by its hash once a retry was asked for.
    pub fn retried(&mut self) {
        let first = self.hash();
        self.hash = Sha256::default();
        self.hash.update(&message(kind::MESSAGE_HASH, |o| o.extend(first)));
    }
}

impl State {
    fn takes(&self, k: u8, quic: bool) -> bool {
        use State::*;
        match self {
            Hello(..) => k == kind::CLIENT_HELLO,
            ServerHello(..) => k == kind::SERVER_HELLO,
            Extensions(..) => k == kind::ENCRYPTED_EXTENSIONS,
            Certificate(a) => k == kind::CERTIFICATE || k == kind::CERTIFICATE_REQUEST && !a.asked,
            CertificateVerify(..) => k == kind::CERTIFICATE_VERIFY,
            ServerFinished(..) | ClientFinished(..) => k == kind::FINISHED,
            Open { client } => k == kind::KEY_UPDATE && !quic || k == kind::NEW_SESSION_TICKET && *client,
            Failed => false,
        }
    }
}

impl Handshake {
    fn new(state: State, quic: Option<Vec<u8>>) -> Handshake {
        let (hash, out) = (Sha256::default(), VecDeque::new());
        Handshake { core: Core { quic, hash, level: Level::Initial, out, info: Info::default(), early: false }, state, buf: Vec::new() }
    }

    /// `quic`: the own transport parameters, if it is for QUIC.
    pub fn server(s: &Arc<Server>, quic: Option<Vec<u8>>) -> Handshake {
        assert!(!s.identity.chain.is_empty(), "a server has a certificate");
        Handshake::new(State::Hello(s.clone(), None), quic)
    }

    /// `quic`: the own transport parameters, if it is for QUIC. The ClientHello is there at once.
    pub fn client(c: &Client, quic: Option<Vec<u8>>) -> Handshake {
        Handshake::client_with(c, quic, &Suite::preferred(), true)
    }

    /// With `shares` false the server has to ask for the key share.
    pub(crate) fn client_with(c: &Client, quic: Option<Vec<u8>>, suites: &[Suite], shares: bool) -> Handshake {
        let start = Start::new(c.clone(), quic.is_some(), suites, shares);
        let mut h = Handshake::new(State::Failed, quic);
        start.hello(&mut h.core);
        h.state = State::ServerHello(Box::new(start));
        h
    }

    /// What was agreed on so far. Nothing of it is proven before [`Event::Done`].
    pub fn info(&self) -> &Info {
        &self.core.info
    }

    /// The next thing to do, until there is none.
    pub fn next_event(&mut self) -> Option<Event> {
        self.core.out.pop_front()
    }

    /// The level that [`Handshake::read`] takes bytes of.
    pub fn level(&self) -> Level {
        self.core.level
    }

    /// In the middle of a message.
    pub fn is_partial(&self) -> bool {
        !self.buf.is_empty()
    }

    /// Whether a change_cipher_spec record may come: after the first hello and before the last Finished.
    pub(crate) fn is_pretending(&self) -> bool {
        self.core.quic.is_none() && !self.is_partial() && !matches!(self.state, State::Hello(_, None) | State::Open { .. })
    }

    /// Whether the handshake is over, successfully.
    pub fn is_done(&self) -> bool {
        matches!(self.state, State::Open { .. })
    }

    /// Bytes of the other side, in order and in pieces of any size. After an error there are only errors, and the alert is to be sent;
    /// what [`Handshake::next_event`] still has goes first.
    pub fn read(&mut self, level: Level, data: &[u8]) -> Result<(), Alert> {
        let r = self.take(level, data);
        if r.is_err() {
            self.state = State::Failed;
            self.buf = Vec::new();
        }
        r
    }

    fn take(&mut self, level: Level, data: &[u8]) -> Result<(), Alert> {
        if level != self.core.level {
            return Err(Alert::UNEXPECTED_MESSAGE);
        }
        let mut buf = std::mem::take(&mut self.buf);
        buf.extend_from_slice(data);
        let mut at = 0;
        while let Some(head) = buf[at..].first_chunk::<4>() {
            let len = Wire(&head[1..]).number::<3>()?;
            if !self.state.takes(head[0], self.core.quic.is_some()) {
                return Err(Alert::UNEXPECTED_MESSAGE);
            }
            if len > if head[0] == kind::CERTIFICATE { MOST_CERTIFICATE } else { MOST } {
                return Err(Alert::DECODE_ERROR);
            }
            let Some(m) = buf.get(at..at + 4 + len) else { break };
            at += m.len();
            // no message may lie across a change of keys, nor follow a hello, which is waiting for its answer
            let ends = matches!(m[0], kind::CLIENT_HELLO | kind::SERVER_HELLO | kind::FINISHED | kind::KEY_UPDATE);
            if ends && at != buf.len() {
                return Err(Alert::UNEXPECTED_MESSAGE);
            }
            let state = std::mem::replace(&mut self.state, State::Failed);
            self.state = step(&mut self.core, state, m)?;
        }
        buf.drain(..at);
        self.buf = buf;
        Ok(())
    }
}

/// The message, with its header, is of a kind that the state takes.
fn step(c: &mut Core, state: State, m: &[u8]) -> Result<State, Alert> {
    match state {
        State::Hello(s, first) => server::hello(c, s, first, m),
        State::ClientFinished(last) => server::finished(c, last, m),
        State::ServerHello(start) => client::server_hello(c, *start, m),
        State::Extensions(a) => client::extensions(c, a, m),
        State::Certificate(a) if m[0] == kind::CERTIFICATE_REQUEST => client::request(c, a, m),
        State::Certificate(a) => client::certificate(c, a, m),
        State::CertificateVerify(a, key) => client::verify(c, a, &key, m),
        State::ServerFinished(a) => client::finished(c, a, m),
        State::Open { client } => {
            // tickets are not kept
            if m[0] == kind::KEY_UPDATE {
                let answer = match m[4..] {
                    [x @ 0..=1] => x == 1,
                    [_] => return Err(Alert::ILLEGAL_PARAMETER),
                    _ => return Err(Alert::DECODE_ERROR),
                };
                c.out.push_back(Event::KeyUpdate { answer });
            }
            Ok(State::Open { client })
        }
        State::Failed => Err(Alert::INTERNAL_ERROR),
    }
}
