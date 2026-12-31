//! What the other files share: bytes, messages, kinds of socket, settings, and what can go wrong.
use crate::curve::Key;
use std::fmt;
use std::ops::{Deref, DerefMut, Range};
use std::sync::Arc;
use std::time::Duration;

/// Bytes that never change any more. Clones and slices share them.
#[derive(Clone)]
pub struct Part {
    hold: Arc<dyn AsRef<[u8]> + Send + Sync>,
    at: Range<usize>,
}

impl Part {
    /// Whatever holds bytes that stay as they are; nothing is copied.
    pub fn new(hold: Arc<dyn AsRef<[u8]> + Send + Sync>) -> Part {
        Part { at: 0..(*hold).as_ref().len(), hold }
    }

    pub fn slice(&self, r: Range<usize>) -> Part {
        assert!(r.start <= r.end && r.end <= self.len(), "a slice within the part");
        Part { hold: self.hold.clone(), at: self.at.start + r.start..self.at.start + r.end }
    }
}

impl Deref for Part {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &(*self.hold).as_ref()[self.at.clone()]
    }
}
impl AsRef<[u8]> for Part {
    fn as_ref(&self) -> &[u8] {
        self
    }
}
impl Default for Part {
    fn default() -> Part {
        Vec::new().into()
    }
}
impl From<Vec<u8>> for Part {
    fn from(v: Vec<u8>) -> Part {
        Part::new(Arc::new(v))
    }
}
impl From<String> for Part {
    fn from(v: String) -> Part {
        v.into_bytes().into()
    }
}
impl From<&[u8]> for Part {
    fn from(v: &[u8]) -> Part {
        v.to_vec().into()
    }
}
impl<const N: usize> From<&[u8; N]> for Part {
    fn from(v: &[u8; N]) -> Part {
        v.to_vec().into()
    }
}
impl From<&str> for Part {
    fn from(v: &str) -> Part {
        v.as_bytes().into()
    }
}
impl<T: AsRef<[u8]> + ?Sized> PartialEq<T> for Part {
    fn eq(&self, o: &T) -> bool {
        **self == *o.as_ref()
    }
}
impl fmt::Debug for Part {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match std::str::from_utf8(self) {
            Ok(t) if t.len() < 80 => write!(f, "{t:?}"),
            _ => write!(f, "{} bytes", self.len()),
        }
    }
}

/// One or more parts, delivered all or not at all.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Message(pub Vec<Part>);

/// what a part costs beside its bytes
const EACH: usize = 64;

pub(crate) fn weight(bytes: usize) -> usize {
    bytes.saturating_add(EACH)
}

impl Message {
    pub(crate) fn weight(&self) -> usize {
        self.iter().map(|p| weight(p.len())).sum()
    }
}

impl Deref for Message {
    type Target = Vec<Part>;
    fn deref(&self) -> &Vec<Part> {
        &self.0
    }
}
impl DerefMut for Message {
    fn deref_mut(&mut self) -> &mut Vec<Part> {
        &mut self.0
    }
}
impl FromIterator<Part> for Message {
    fn from_iter<I: IntoIterator<Item = Part>>(i: I) -> Message {
        Message(i.into_iter().collect())
    }
}
impl From<Vec<Part>> for Message {
    fn from(v: Vec<Part>) -> Message {
        Message(v)
    }
}
impl<T: Into<Part>, const N: usize> From<[T; N]> for Message {
    fn from(v: [T; N]) -> Message {
        v.into_iter().map(Into::into).collect()
    }
}
macro_rules! single {
    ($($t:ty),*) => {$(
        impl From<$t> for Message {
            fn from(v: $t) -> Message {
                Message(vec![v.into()])
            }
        }
    )*};
}
single!(Part, Vec<u8>, String, &[u8], &str);

/// A kind of socket.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Req,
    Rep,
    Dealer,
    Router,
    Pub,
    Sub,
    XPub,
    XSub,
    Push,
    Pull,
    Pair,
}

use Kind::*;

impl Kind {
    pub const ALL: [Kind; 11] = [Req, Rep, Dealer, Router, Pub, Sub, XPub, XSub, Push, Pull, Pair];
    const NAMES: [&str; 11] = ["REQ", "REP", "DEALER", "ROUTER", "PUB", "SUB", "XPUB", "XSUB", "PUSH", "PULL", "PAIR"];

    pub fn name(self) -> &'static str {
        Kind::NAMES[self as usize]
    }

    pub fn of(name: &[u8]) -> Option<Kind> {
        Kind::NAMES.iter().position(|n| n.as_bytes() == name).map(|i| Kind::ALL[i])
    }

    /// Whether the two may talk to each other.
    pub fn suits(self, o: Kind) -> bool {
        let one = |a, b| match a {
            Req => matches!(b, Rep | Router),
            Dealer => matches!(b, Rep | Dealer | Router),
            Router => b == Router,
            Pub | XPub => matches!(b, Sub | XSub),
            Push => b == Pull,
            Pair => b == Pair,
            _ => false,
        };
        one(self, o) || one(o, self)
    }
}

/// Is this user with this password let in?
pub type Check = Arc<dyn Fn(&[u8], &[u8]) -> bool + Send + Sync>;

/// Is the client with this public key let in?
pub type CheckKey = Arc<dyn Fn(&Key) -> bool + Send + Sync>;

/// How the two sides prove who they are. Both must have chosen the same.
#[derive(Clone, Default)]
pub enum Auth {
    #[default]
    Null,
    /// Name and password, in clear.
    Plain { user: String, password: String },
    PlainServer(Check),
    /// Encrypted. `server`: its public key; ours is known by our secret one.
    Curve { server: Key, secret: Key },
    CurveServer { secret: Key, check: CheckKey },
}

impl Auth {
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Auth::Null => "NULL",
            Auth::Plain { .. } | Auth::PlainServer(_) => "PLAIN",
            Auth::Curve { .. } | Auth::CurveServer { .. } => "CURVE",
        }
    }
    pub(crate) fn serves(&self) -> bool {
        matches!(self, Auth::PlainServer(_) | Auth::CurveServer { .. })
    }
}

/// What the other side says about itself.
#[derive(Clone, Debug)]
pub struct Peer {
    pub kind: Kind,
    /// Empty: none given.
    pub identity: Part,
    /// The minor version spoken: 0 or 1.
    pub minor: u8,
    /// The name (PLAIN) or the public key (CURVE) it has proved, when it had to.
    pub user: Option<Part>,
    /// Everything it told, as it came.
    pub properties: Vec<(String, Part)>,
}

/// What happens to the connections of a socket.
#[derive(Clone, Debug)]
pub enum Event {
    Up { at: String, peer: Peer },
    Down { at: String, why: Bad },
    /// No connection, or it was ended before it was up. An endpoint of `connect` tries again.
    Failed { at: String, why: Bad },
    /// The other side does not want us as we are: an endpoint of `connect` gives up.
    Refused { at: String, why: String },
}

pub type OnEvent = Arc<dyn Fn(Event) + Send + Sync>;

/// The settings of a socket. Those in bytes count 64 more for each part.
#[derive(Clone)]
pub struct Setup {
    /// The name a ROUTER on the other side knows us by: at most 255 bytes, the first not 0. For REQ, DEALER and ROUTER.
    pub identity: Vec<u8>,
    pub auth: Auth,
    /// More about us, for the other side; names start with `X-`.
    pub properties: Vec<(String, Part)>,
    /// The largest message taken, in bytes.
    pub most: usize,
    /// High-water marks of each peer: how many messages wait to be read or sent, and of how many bytes (one is always let in).
    pub high_in: usize,
    pub high_out: usize,
    pub bytes_in: usize,
    pub bytes_out: usize,
    /// The largest number of connections come in by themselves; more are closed at once.
    pub peers: usize,
    /// The most a subscriber may subscribe to, in bytes.
    pub subscriptions: usize,
    /// Pause before connecting again: the first, and the longest it grows to.
    pub retry: (Duration, Duration),
    /// How long a new connection may take to be ready.
    pub greeting: Duration,
    /// Ask for a sign of life this often; three times without any: the connection is ended. (Not with ZMTP 3.0, which has no PING.)
    pub beat: Option<Duration>,
    /// How long a dropped socket goes on sending what waits.
    pub linger: Duration,
    /// Queue only for peers that are connected, not for those still being called. (REQ always does so.)
    pub immediate: bool,
    /// ROUTER: an error when a message can not be delivered; else it is dropped and counted.
    pub mandatory: bool,
    /// ROUTER: a new peer takes over the name of an old one; else it is turned away.
    pub handover: bool,
    /// Told on a thread of the library: it returns soon and does not call the socket.
    pub on_event: Option<OnEvent>,
}

impl Default for Setup {
    fn default() -> Setup {
        let secs = Duration::from_secs;
        Setup {
            identity: Vec::new(),
            auth: Auth::Null,
            properties: Vec::new(),
            most: 64 << 20,
            high_in: 1000,
            high_out: 1000,
            bytes_in: 64 << 20,
            bytes_out: 256 << 20,
            peers: 1024,
            subscriptions: 1 << 20,
            retry: (Duration::from_millis(100), secs(5)),
            greeting: secs(10),
            beat: None,
            linger: secs(1),
            immediate: false,
            mandatory: false,
            handover: false,
            on_event: None,
        }
    }
}

/// Why a connection ended.
#[derive(Clone, Debug, PartialEq)]
pub enum Bad {
    NotZmtp,
    /// ZMTP before 3.0
    Old(u8),
    /// the other side uses this mechanism
    Mechanism(String),
    /// two clients or two servers
    Role,
    /// against the rules of the protocol
    Broken(&'static str),
    /// a message or a list of subscriptions over the limit
    Large,
    /// a socket of this type does not suit ours
    Type(String),
    /// wrong name, password or key
    Denied,
    /// the other side says why
    Refused(String),
    /// ROUTER: another peer has this name
    Taken,
    /// as many peers as allowed; for PAIR: one
    Full,
    /// no sign of life in time
    Silent,
    /// ended on this side
    Closed,
    Io(String),
}

impl fmt::Display for Bad {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Bad::NotZmtp => f.write_str("the other side does not speak ZMTP"),
            Bad::Old(v) => write!(f, "the other side speaks an old ZMTP ({v}), 3.0 is needed"),
            Bad::Mechanism(m) => write!(f, "the other side uses the mechanism {m:?}"),
            Bad::Role => f.write_str("both sides want the same role in the mechanism"),
            Bad::Broken(w) => write!(f, "not as the protocol says: {w}"),
            Bad::Large => f.write_str("larger than allowed"),
            Bad::Type(t) => write!(f, "a socket of type {t:?} does not suit this one"),
            Bad::Denied => f.write_str("not let in"),
            Bad::Refused(w) => write!(f, "refused by the other side: {w}"),
            Bad::Taken => f.write_str("another peer has this name"),
            Bad::Full => f.write_str("no more peers are taken"),
            Bad::Silent => f.write_str("no sign of life"),
            Bad::Closed => f.write_str("closed"),
            Bad::Io(e) => f.write_str(e),
        }
    }
}

impl std::error::Error for Bad {}

/// Why there is nothing sent or received.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fail {
    /// not in the time given
    Late,
    /// not now: REQ and REP send and receive in turn
    Turn,
    /// this kind of socket does not do this
    Kind,
    /// REQ: the peer that was asked is gone; ask again
    Lost,
    /// ROUTER, `mandatory`: no such peer
    Nobody,
    /// ROUTER, `mandatory`: too much waits for this peer already
    Full,
    /// a message without a part, or for ROUTER with nothing but the address
    Empty,
    Closed,
}

impl fmt::Display for Fail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Fail::Late => "not in time",
            Fail::Turn => "not this socket's turn",
            Fail::Kind => "not with this kind of socket",
            Fail::Lost => "the peer that was asked is gone",
            Fail::Nobody => "no such peer",
            Fail::Full => "too much waits for this peer",
            Fail::Empty => "an empty message",
            Fail::Closed => "the socket is closed",
        })
    }
}

impl std::error::Error for Fail {}
