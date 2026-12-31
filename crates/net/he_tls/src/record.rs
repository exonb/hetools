//! The record layer, RFC 8446, section 5, without I/O: [`Receiver`] turns bytes into data and events, [`Sender`] data into bytes.
use crate::hello::{kind, message};
use crate::schedule::RecordKey;
use crate::types::*;
use std::ops::Range;

const COMPAT: u8 = 20;
const ALERT: u8 = 21;
const HANDSHAKE: u8 = 22;
const DATA: u8 = 23;

const HEAD: usize = 5;
const TAG: usize = 16;
/// The most a record carries, and the most it is made longer by its protection.
const MOST: usize = 1 << 14;
const MOST_MORE: usize = 256;
/// Room for a whole record and for some of the next.
const BUFFER: usize = 1 << 15;
/// The most early data that is skipped.
const MOST_EARLY: usize = 1 << 16;
/// AES-GCM is good for 2^24.5 records with one key.
const MOST_RECORDS: u64 = 1 << 24;

/// The direction to the other side. Everything is appended to `wire`.
pub struct Sender {
    key: Option<RecordKey>,
    /// the version in the records without protection; that of the very first one of a client is another
    version: u8,
}

impl Sender {
    #[must_use]
    pub fn new(client: bool) -> Sender {
        Sender { key: None, version: if client { 1 } else { 3 } }
    }

    fn record(&mut self, kind: u8, d: &[u8], wire: &mut Vec<u8>) {
        let Some(key) = &mut self.key else {
            wire.extend([kind, 3, std::mem::replace(&mut self.version, 3), (d.len() >> 8) as u8, d.len() as u8]);
            return wire.extend(d);
        };
        let len = d.len() + 1 + TAG;
        let head = [DATA, 3, 3, (len >> 8) as u8, len as u8];
        wire.extend(head);
        let at = wire.len();
        wire.extend(d);
        wire.push(kind);
        let tag = key.seal(&head, &mut wire[at..]);
        wire.extend(tag);
    }

    /// Do what the handshake asks for. [`Event::ReadKey`] and [`Event::Done`] are not for this side.
    pub fn apply(&mut self, suite: Option<Suite>, e: &Event, wire: &mut Vec<u8>) {
        match e {
            Event::Send(_, d) => d.chunks(MOST).for_each(|d| self.record(HANDSHAKE, d, wire)),
            Event::Compat => wire.extend([COMPAT, 3, 3, 0, 1, 1]),
            Event::WriteKey(_, s) => self.key = Some(RecordKey::new(suite.expect("agreed on before there are keys"), *s)),
            Event::KeyUpdate { answer: true } => self.update(false, wire),
            Event::KeyUpdate { .. } | Event::ReadKey(..) | Event::Done => {}
        }
    }

    /// Data, in as many records as it takes. Only after [`Event::Done`]. The key is renewed in time.
    pub fn data(&mut self, d: &[u8], wire: &mut Vec<u8>) {
        assert!(self.key.is_some(), "data goes out only protected");
        for d in d.chunks(MOST) {
            if self.key.as_ref().is_some_and(|k| k.count >= MOST_RECORDS) {
                self.update(false, wire);
            }
            self.record(DATA, d, wire);
        }
    }

    /// Go on to the next key; `ask`: and have the other side do the same.
    pub fn update(&mut self, ask: bool, wire: &mut Vec<u8>) {
        self.record(HANDSHAKE, &message(kind::KEY_UPDATE, |o| o.push(ask as u8)), wire);
        self.key = self.key.as_ref().map(RecordKey::next);
    }

    /// close_notify is the regular end of this direction; after any other alert the connection is dead.
    pub fn alert(&mut self, a: Alert, wire: &mut Vec<u8>) {
        self.record(ALERT, &[if a == Alert::CLOSE_NOTIFY { 1 } else { 2 }, a.0], wire);
    }
}

/// What a [`Receiver`] has found.
#[derive(Debug, PartialEq, Eq)]
pub enum Got {
    /// Nothing more: bytes are to be put into [`Receiver::space`].
    More,
    /// There is [`Receiver::data`].
    Data,
    /// The other side has closed its direction; there will be no more.
    Closed,
    /// For [`Sender::apply`], at once and in this order; [`Event::KeyUpdate`] may wait until something else is sent.
    Event(Event),
}

/// The direction from the other side, and the handshake.
pub struct Receiver {
    handshake: Handshake,
    key: Option<RecordKey>,
    buf: Box<[u8]>,
    /// received and not yet looked at
    raw: Range<usize>,
    /// data for the caller, before `raw`
    plain: Range<usize>,
    /// how much early data may still be skipped
    early: usize,
    closed: bool,
    failed: Option<Error>,
}

impl Receiver {
    #[must_use]
    pub fn new(handshake: Handshake) -> Receiver {
        let buf = vec![0; BUFFER].into_boxed_slice();
        Receiver { handshake, key: None, buf, raw: 0..0, plain: 0..0, early: MOST_EARLY, closed: false, failed: None }
    }

    pub fn info(&self) -> &Info {
        self.handshake.info()
    }

    /// Where received bytes go. It is not empty when [`Receiver::step`] has asked for more.
    pub fn space(&mut self) -> &mut [u8] {
        if self.plain.is_empty() && (self.raw.is_empty() || self.raw.start + HEAD + MOST + MOST_MORE > BUFFER) {
            self.buf.copy_within(self.raw.clone(), 0);
            self.raw = 0..self.raw.len();
        }
        &mut self.buf[self.raw.end..]
    }

    /// So many bytes were put into the space.
    pub fn filled(&mut self, n: usize) {
        assert!(n <= BUFFER - self.raw.end);
        self.raw.end += n;
    }

    #[must_use]
    pub fn data(&self) -> &[u8] {
        &self.buf[self.plain.clone()]
    }

    /// So much of the data is no longer needed.
    pub fn consume(&mut self, n: usize) {
        assert!(n <= self.plain.len());
        self.plain.start += n;
    }

    /// Go on until something is to be told. An error stays.
    pub fn step(&mut self) -> Result<Got, Error> {
        if let Some(e) = self.failed {
            return Err(e);
        }
        let r = self.advance();
        self.failed = r.as_ref().err().copied();
        r
    }

    fn advance(&mut self) -> Result<Got, Error> {
        loop {
            while let Some(e) = self.handshake.next_event() {
                match e {
                    Event::ReadKey(_, s) => self.key = Some(RecordKey::new(self.info().suite.expect("agreed on"), s)),
                    Event::KeyUpdate { answer } => {
                        self.key = self.key.as_ref().map(RecordKey::next);
                        if answer {
                            return Ok(Got::Event(e));
                        }
                    }
                    e => return Ok(Got::Event(e)),
                }
            }
            if !self.plain.is_empty() {
                return Ok(Got::Data);
            }
            if self.closed {
                return Ok(Got::Closed);
            }
            let raw = &self.buf[self.raw.clone()];
            let Some(&head) = raw.first_chunk::<HEAD>() else { return Ok(Got::More) };
            let len = (head[3] as usize) << 8 | head[4] as usize;
            if !(COMPAT..=DATA).contains(&head[0]) {
                return Err(Alert::UNEXPECTED_MESSAGE.into());
            }
            if len > if head[0] == DATA { MOST + MOST_MORE } else { MOST } {
                return Err(Alert::RECORD_OVERFLOW.into());
            }
            if raw.len() < HEAD + len {
                return Ok(Got::More);
            }
            let body = self.raw.start + HEAD..self.raw.start + HEAD + len;
            self.raw.start = body.end;
            self.record(head, body)?;
        }
    }

    fn record(&mut self, head: [u8; HEAD], body: Range<usize>) -> Result<(), Error> {
        let protected = self.key.is_some();
        match head[0] {
            DATA if protected => match self.open(&head, body.clone())? {
                Some((kind, plain)) => self.content(kind, plain),
                None => Ok(()),
            },
            // after a HelloRetryRequest
            DATA if self.skips(body.len()) => Ok(()),
            COMPAT if self.handshake.is_pretending() && self.buf[body.clone()] == [1] => Ok(()),
            // the other side may have failed before it had keys
            ALERT if !self.handshake.is_done() => self.content(ALERT, body),
            HANDSHAKE if !protected => self.content(HANDSHAKE, body),
            _ => Err(Alert::UNEXPECTED_MESSAGE.into()),
        }
    }

    fn skips(&mut self, n: usize) -> bool {
        let skips = self.handshake.core.early && self.early >= n;
        if skips {
            self.early -= n;
        }
        skips
    }

    /// The true type and the content of a protected record; `None` for early data.
    fn open(&mut self, head: &[u8; HEAD], body: Range<usize>) -> Result<Option<(u8, Range<usize>)>, Error> {
        let key = self.key.as_mut().expect("there is a key");
        let (d, tag) = self.buf[body.clone()].split_last_chunk_mut::<TAG>().ok_or(Alert::BAD_RECORD_MAC)?;
        if !key.open(head, d, tag) {
            let first = key.count == 0 && self.handshake.level() == Level::Handshake;
            return if first && self.skips(body.len()) { Ok(None) } else { Err(Alert::BAD_RECORD_MAC.into()) };
        }
        if d.len() > MOST + 1 {
            return Err(Alert::RECORD_OVERFLOW.into());
        }
        let last = d.iter().rposition(|b| *b != 0).ok_or(Alert::UNEXPECTED_MESSAGE)?;
        Ok(Some((d[last], body.start..body.start + last)))
    }

    fn content(&mut self, kind: u8, at: Range<usize>) -> Result<(), Error> {
        let d = &self.buf[at.clone()];
        match kind {
            HANDSHAKE if !d.is_empty() => Ok(self.handshake.read(self.handshake.level(), d)?),
            // nothing may come between the parts of a handshake message
            _ if self.handshake.is_partial() => Err(Alert::UNEXPECTED_MESSAGE.into()),
            DATA if self.handshake.is_done() => {
                self.plain = at;
                Ok(())
            }
            ALERT => match *d {
                [_, a] if Alert(a) == Alert::CLOSE_NOTIFY => {
                    self.closed = true;
                    Ok(())
                }
                // close_notify follows
                [_, a] if Alert(a) == Alert::USER_CANCELED => Ok(()),
                [_, a] => Err(Error::There(Alert(a))),
                _ => Err(Alert::DECODE_ERROR.into()),
            },
            _ => Err(Alert::UNEXPECTED_MESSAGE.into()),
        }
    }
}

#[cfg(test)]
impl Sender {
    /// A protected record with these contents, type and padding included.
    pub(crate) fn inner(&mut self, d: &[u8], wire: &mut Vec<u8>) {
        let len = d.len() + TAG;
        let head = [DATA, 3, 3, (len >> 8) as u8, len as u8];
        let mut d = d.to_vec();
        let tag = self.key.as_mut().unwrap().seal(&head, &mut d);
        wire.extend([&head[..], &d, &tag].concat());
    }

    pub(crate) fn wear(&mut self, records: u64) {
        self.key.as_mut().unwrap().count = records;
    }
}

#[cfg(test)]
impl Receiver {
    pub(crate) fn wear(&mut self, records: u64) {
        self.key.as_mut().unwrap().count = records;
    }
}
