//! Frames, commands and messages as bytes, for one connection that is past its greeting: [`Rx`] takes them apart, [`Tx`] puts them
//! together.
use crate::curve::{Flow, FRONT};
use crate::types::{weight, Bad, Message, Part};

pub const MORE: u8 = 1;
pub const LONG: u8 = 2;
pub const COMMAND: u8 = 4;
/// A PING, for instance, within a MESSAGE of CURVE. Not in the specification: this is what libzmq does.
const SEALED_COMMAND: u8 = 2;

/// Bodies from here on are neither gathered for writing nor, as far as they have not come yet, read through the buffer.
const BIG: usize = 8 << 10;
const BUF: usize = 64 << 10;
/// A body gets this much room at once, the rest as it comes: its length is only a claim.
const FIRST: usize = 1 << 20;
/// The largest command, of the handshake or later.
const COMMANDS: usize = 64 << 10;

/// What came.
#[derive(Clone, Debug, PartialEq)]
pub enum Got {
    Message(Message),
    Subscribe(Part),
    Cancel(Part),
    Ping { ttl: u16, context: Part },
    Pong(Part),
    Error(String),
}

struct Body {
    flags: u8,
    data: Vec<u8>,
    have: usize,
    size: usize,
}

/// The incoming side. Bytes go in through [`Rx::space`] and [`Rx::filled`]; [`Rx::next`] gives what they make until it has no more.
pub struct Rx {
    buf: Vec<u8>,
    at: usize,
    end: usize,
    body: Option<Body>,
    parts: Vec<Part>,
    held: usize,
    /// the largest message
    pub(crate) most: usize,
    /// CURVE
    pub(crate) flow: Option<Flow>,
}

impl Rx {
    pub(crate) fn new(most: usize) -> Rx {
        Rx { buf: vec![0; BUF], at: 0, end: 0, body: None, parts: Vec::new(), held: 0, most, flow: None }
    }

    /// Where the next bytes go. Not empty once `next` has said that it needs more.
    pub fn space(&mut self) -> &mut [u8] {
        if self.at > 0 {
            self.buf.copy_within(self.at..self.end, 0);
            (self.at, self.end) = (0, self.end - self.at);
        }
        match &mut self.body {
            Some(b) if self.end == 0 && b.size - b.have >= BIG => {
                b.grow(b.have + 1);
                &mut b.data[b.have..]
            }
            _ => &mut self.buf[self.end..],
        }
    }

    /// `n` bytes have been put at the beginning of `space`.
    pub fn filled(&mut self, n: usize) {
        match &mut self.body {
            Some(b) if self.end == 0 && b.size - b.have >= BIG => b.have += n.min(b.data.len() - b.have),
            _ => self.end = (self.end + n).min(self.buf.len()),
        }
    }

    pub(crate) fn peek(&self) -> &[u8] {
        &self.buf[self.at..self.end]
    }

    pub(crate) fn skip(&mut self, n: usize) {
        self.at += n;
    }

    /// The next frame: its flags without LONG, and its body.
    pub(crate) fn frame(&mut self) -> Result<Option<(u8, Vec<u8>)>, Bad> {
        if self.body.is_none() {
            let b = self.peek();
            let Some(&flags) = b.first() else { return Ok(None) };
            if flags > 7 || flags & (COMMAND | MORE) == COMMAND | MORE {
                return Err(Bad::Broken("flags of a frame"));
            }
            let head = if flags & LONG == 0 { 2 } else { 9 };
            if b.len() < head {
                return Ok(None);
            }
            let size = b[1..head].iter().fold(0u64, |n, x| n << 8 | *x as u64);
            let (have, most) = match (flags & COMMAND != 0, &self.flow) {
                (true, None) => (0, COMMANDS),
                (false, None) => (weight(self.held), self.most),
                // (what is sealed says itself what it is; specified as a command, libzmq sends it as a message)
                (_, Some(_)) => (weight(self.held), self.most.saturating_add(FRONT)),
            };
            if size.saturating_add(have as u64) > most as u64 {
                return Err(Bad::Large);
            }
            self.at += head;
            self.body = Some(Body { flags: flags & !LONG, data: Vec::new(), have: 0, size: size as usize });
        }
        let Some(b) = &mut self.body else { return Ok(None) };
        let n = (b.size - b.have).min(self.end - self.at);
        b.grow(b.have + n);
        b.data[b.have..b.have + n].copy_from_slice(&self.buf[self.at..self.at + n]);
        b.have += n;
        self.at += n;
        Ok(if b.have == b.size { self.body.take().map(|b| (b.flags, b.data)) } else { None })
    }

    /// None: more bytes are needed.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Result<Option<Got>, Bad> {
        while let Some((mut flags, mut body)) = self.frame()? {
            let mut from = 0;
            if let Some(f) = &mut self.flow {
                let inner = f.open(&mut body)?;
                if inner > SEALED_COMMAND {
                    return Err(Bad::Broken("flags of a message"));
                }
                (flags, from) = (if inner == SEALED_COMMAND { COMMAND } else { inner }, FRONT);
            }
            let body = Part::from(body);
            let body = body.slice(from..body.len());
            if flags & COMMAND != 0 {
                if let Some(g) = command(body)? {
                    return Ok(Some(g));
                }
                continue;
            }
            self.held += weight(body.len());
            self.parts.push(body);
            if flags & MORE == 0 {
                self.held = 0;
                return Ok(Some(Got::Message(Message(std::mem::take(&mut self.parts)))));
            }
        }
        Ok(None)
    }
}

impl Body {
    /// Room for `need` bytes at least.
    fn grow(&mut self, need: usize) {
        if self.data.len() < need {
            let n = need.max(2 * self.data.len()).max(FIRST).min(self.size);
            self.data.reserve_exact(n - self.data.len());
            self.data.resize(n, 0);
        }
    }
}

/// Name and data.
pub(crate) fn split(body: &[u8]) -> Result<(&[u8], &[u8]), Bad> {
    let bad = Bad::Broken("name of a command");
    let (&n, rest) = body.split_first().ok_or(bad.clone())?;
    let (name, data) = rest.split_at_checked(n as usize).ok_or(bad.clone())?;
    if name.is_empty() || !name.iter().all(u8::is_ascii_alphabetic) {
        return Err(bad);
    }
    Ok((name, data))
}

/// None: a command we do not know, or not need.
fn command(body: Part) -> Result<Option<Got>, Bad> {
    let (name, data) = split(&body)?;
    let from = body.len() - data.len();
    let ping = matches!(name, b"PING");
    Ok(Some(match name {
        b"SUBSCRIBE" | b"CANCEL" => {
            let on = name == b"SUBSCRIBE";
            let p = body.slice(from..body.len());
            if on { Got::Subscribe(p) } else { Got::Cancel(p) }
        }
        b"PING" | b"PONG" => {
            let head = if ping { 2 } else { 0 };
            if data.len() < head || data.len() > head + 16 {
                return Err(Bad::Broken("size of a PING or PONG"));
            }
            let context = data[head..].into();
            if ping { Got::Ping { ttl: u16::from_be_bytes([data[0], data[1]]), context } } else { Got::Pong(context) }
        }
        b"ERROR" => Got::Error(reason(data)),
        _ => return Ok(None),
    }))
}

/// The text of an ERROR, fit to be printed.
pub(crate) fn reason(data: &[u8]) -> String {
    let n = data.first().map_or(0, |n| *n as usize).min(data.len().saturating_sub(1));
    data.iter().skip(1).take(n).map(|c| if (b' '..=b'~').contains(c) { *c as char } else { '?' }).collect()
}

/// The outgoing side: what is to be written comes out of [`Tx::take`].
pub struct Tx {
    run: Vec<u8>,
    out: Vec<Part>,
    /// the minor version both sides know
    pub(crate) minor: u8,
    /// CURVE
    pub(crate) flow: Option<Flow>,
}

impl Tx {
    pub(crate) fn new() -> Tx {
        Tx { run: Vec::new(), out: Vec::new(), minor: 1, flow: None }
    }

    pub(crate) fn raw(&mut self, b: &[u8]) {
        self.run.extend_from_slice(b);
    }

    fn head(&mut self, flags: u8, size: usize) {
        match u8::try_from(size) {
            Ok(n) => self.run.extend([flags, n]),
            Err(_) => {
                self.run.push(flags | LONG);
                self.run.extend((size as u64).to_be_bytes());
            }
        }
    }

    fn frame(&mut self, flags: u8, body: &[&[u8]]) {
        if let Some(b) = self.flow.as_mut().map(|f| f.seal(if flags == COMMAND { SEALED_COMMAND } else { flags }, body)) {
            // (as libzmq does it, and takes it: a sealed message that comes as a command would be lost there)
            self.head(0, b.len());
            self.out.push(std::mem::take(&mut self.run).into());
            self.out.push(b.into());
        } else {
            self.head(flags, body.iter().map(|d| d.len()).sum());
            body.iter().for_each(|d| self.run.extend_from_slice(d));
        }
    }

    pub fn message(&mut self, m: &Message) {
        for (i, p) in m.iter().enumerate() {
            let flags = if i + 1 < m.len() { MORE } else { 0 };
            if p.len() < BIG || self.flow.is_some() {
                self.frame(flags, &[p]);
            } else {
                self.head(flags, p.len());
                self.out.push(std::mem::take(&mut self.run).into());
                self.out.push(p.clone());
            }
        }
    }

    pub(crate) fn command(&mut self, name: &str, data: &[&[u8]]) {
        self.frame(COMMAND, &[&[&[name.len() as u8], name.as_bytes()], data].concat());
    }

    /// Begin (or end) to take the messages that start with `prefix`.
    pub fn subscribe(&mut self, on: bool, prefix: &[u8]) {
        if self.minor == 0 {
            self.frame(0, &[&[on as u8], prefix]);
        } else {
            self.command(if on { "SUBSCRIBE" } else { "CANCEL" }, &[prefix]);
        }
    }

    /// `ttl`, in tenths of a second: how long the other side should wait for the next sign of life; 0: for ever. Not known to ZMTP 3.0.
    pub fn ping(&mut self, ttl: u16, context: &[u8]) {
        if self.minor > 0 {
            self.command("PING", &[&ttl.to_be_bytes(), &context[..context.len().min(16)]]);
        }
    }

    pub fn pong(&mut self, context: &[u8]) {
        self.command("PONG", &[context]);
    }

    /// What to write, in this order.
    pub fn take(&mut self) -> Vec<Part> {
        if !self.run.is_empty() {
            self.out.push(std::mem::take(&mut self.run).into());
        }
        std::mem::take(&mut self.out)
    }
}
