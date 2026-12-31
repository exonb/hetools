//! The data that several modules and the callers share.
use he_crypt::random;
use std::fmt;
use std::time::Duration;

/// Error codes of the transport (RFC 9000, 20.1); those of TLS are 0x100 and its alert.
pub mod code {
    pub const NO_ERROR: u64 = 0;
    pub const INTERNAL: u64 = 1;
    pub const REFUSED: u64 = 2;
    pub const FLOW_CONTROL: u64 = 3;
    pub const STREAM_LIMIT: u64 = 4;
    pub const STREAM_STATE: u64 = 5;
    pub const FINAL_SIZE: u64 = 6;
    pub const FRAME_ENCODING: u64 = 7;
    pub const TRANSPORT_PARAMETER: u64 = 8;
    pub const CONNECTION_ID_LIMIT: u64 = 9;
    pub const PROTOCOL_VIOLATION: u64 = 10;
    pub const INVALID_TOKEN: u64 = 11;
    pub const APPLICATION: u64 = 12;
    pub const CRYPTO_BUFFER: u64 = 13;
    pub const KEY_UPDATE: u64 = 14;
    pub const AEAD_LIMIT: u64 = 15;
    pub const CRYPTO: u64 = 0x100;
}

/// Why a connection has to end: an error code and a word for people.
pub(crate) type Fault = (u64, &'static str);

/// What a connection, and an endpoint, may cost. Counts and sizes are for one connection if not said otherwise.
#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// silence after which a connection is over; the other side may want less
    pub idle: Duration,
    /// how long a handshake may take
    pub handshake: Duration,
    /// streams the other side may have open: both ways, one way
    pub bidi: u64,
    pub uni: u64,
    /// bytes received and not yet consumed: of one stream, of all
    pub stream_window: u64,
    pub conn_window: u64,
    /// bytes of a stream that may wait to be sent or acknowledged
    pub send_buffer: usize,
    /// bytes of datagrams that may wait, in either direction; then the oldest go. 0: none are accepted
    pub datagrams: usize,
    /// the largest UDP payload that is tried; every way must carry 1200
    pub mtu: usize,
    /// packets under one key before the next one
    pub key_life: u64,
    /// endpoint: connections at the same time
    pub connections: usize,
    /// endpoint: so many unfinished handshakes, then clients have to prove their address first (Retry). 0: always
    pub handshakes: usize,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            idle: Duration::from_secs(30),
            handshake: Duration::from_secs(10),
            bidi: 100,
            uni: 100,
            stream_window: 1 << 20,
            conn_window: 4 << 20,
            send_buffer: 1 << 20,
            datagrams: 1 << 18,
            mtu: 1452,
            key_life: 1 << 22,
            connections: 10_000,
            handshakes: 200,
        }
    }
}

/// How a connection ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    /// by this side; `app`: the code is one of the application
    Here { app: bool, code: u64, reason: String },
    /// by the other side
    There { app: bool, code: u64, reason: String },
    /// nothing was heard for too long
    Silence,
    /// the other side does not know the connection any more
    Reset,
    /// the other side speaks no version 1
    Version,
}

impl fmt::Display for End {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let mut told = |who, app: &bool, code, reason: &str| {
            write!(f, "QUIC: closed by {who} with {} {code:#x} {reason:?}", if *app { "application code" } else { "transport code" })
        };
        match self {
            End::Here { app, code, reason } => told("this side", app, code, reason),
            End::There { app, code, reason } => told("the other side", app, code, reason),
            End::Silence => f.write_str("QUIC: the other side is silent"),
            End::Reset => f.write_str("QUIC: the other side has forgotten the connection"),
            End::Version => f.write_str("QUIC: the other side does not speak version 1"),
        }
    }
}

impl std::error::Error for End {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// Streams may be opened. At a server this is before the client has proven anything.
    Ready,
    /// The handshake is over.
    Connected,
    /// The other side has opened a stream; it lives until [`crate::Conn::release`].
    Opened(u64),
    /// There is more to read, the end, or a reset.
    Readable(u64),
    /// There is room again after a write that did not fit.
    Writable(u64),
    /// All that was written to the stream so far has arrived, and its end if there is one.
    Through(u64),
    /// The other side does not want to have more, with its code.
    Stopped(u64, u64),
    /// More streams may be opened; true: both ways.
    Streams(bool),
    /// A datagram has come.
    Datagram,
    Ended(End),
}

/// Why nothing can be read from a stream, or written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Broken {
    /// it is no more, or never was, or has no such direction, or its end was already said
    Gone,
    /// broken off by the other side
    Reset(u64),
    /// the other side does not want it
    Stopped(u64),
}

/// Why a datagram is not taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    TooLarge,
    /// the other side takes none
    Unwanted,
    Gone,
}

/// A connection id.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Cid {
    len: u8,
    bytes: [u8; 20],
}

/// Length of the ids made here.
pub const CID: usize = 8;

impl Cid {
    pub fn new(b: &[u8]) -> Option<Cid> {
        let mut c = Cid { len: b.len() as u8, bytes: [0; 20] };
        c.bytes.get_mut(..b.len())?.copy_from_slice(b);
        Some(c)
    }

    pub fn random() -> Cid {
        Cid::new(&random::<CID>()).expect("8 of 20 bytes")
    }
}

impl std::ops::Deref for Cid {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.bytes[..self.len as usize]
    }
}

impl fmt::Debug for Cid {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        self.iter().try_for_each(|b| write!(f, "{b:02x}"))
    }
}

/// Of what a sent packet consisted, for when it is acknowledged or lost.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kept {
    /// acknowledgements up to this one
    Ack(u64),
    Crypto { at: u64, len: usize },
    Stream { id: u64, at: u64, len: usize, fin: bool },
    Reset(u64),
    Stop(u64),
    MaxData,
    MaxStreamData(u64),
    MaxStreams(bool),
    DataBlocked,
    StreamBlocked(u64),
    StreamsBlocked(bool),
    NewId(u64),
    Retire(u64),
    Token,
    Done,
    /// a probe of this size
    Mtu(usize),
}
