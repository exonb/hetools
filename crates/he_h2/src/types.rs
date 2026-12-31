//! The data of a connection; the other modules hold the functions over them.
use he_http::Head;
use std::time::Duration;

/// Error codes (RFC 9113, 7).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Code {
    None = 0,
    Protocol = 1,
    Internal = 2,
    FlowControl = 3,
    SettingsTimeout = 4,
    StreamClosed = 5,
    FrameSize = 6,
    Refused = 7,
    Cancel = 8,
    Compression = 9,
    Connect = 10,
    Calm = 11,
    Security = 12,
    Http11 = 13,
}

impl From<u32> for Code {
    fn from(n: u32) -> Code {
        use Code::*;
        [None, Protocol, Internal, FlowControl, SettingsTimeout, StreamClosed, FrameSize, Refused, Cancel, Compression, Connect, Calm, Security, Http11].get(n as usize).copied().unwrap_or(Internal)
    }
}

/// Why something can not be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flaw {
    /// it ends too early: more bytes may complete it
    Cut,
    Bad,
}

/// What a client may ask of one connection.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// requests at the same time; one counts until its handler has let go of it, even if the client gave it up
    pub streams: u32,
    /// bytes of the header fields of a request (each counted with 32 more, RFC 9113, 6.5.2)
    pub headers: u32,
    /// bytes of a request body that may wait for its handler, at least 65535
    pub stream_window: u32,
    /// the same for all bodies together, at least 65535
    pub conn_window: u32,
    /// frames that cost work and carry nothing (resets, pings, settings, empty data, tiny windows ..): so many at once,
    pub burst: u32,
    /// and so many per second for ever
    pub per_second: u32,
    /// WebSocket over a stream (RFC 8441)
    pub websocket: bool,
    /// how long the driver lets the client keep an answer from moving
    pub stall: Duration,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits { streams: 100, headers: 64 << 10, stream_window: 1 << 20, conn_window: 4 << 20, burst: 1000, per_second: 50, websocket: true, stall: Duration::from_secs(300) }
    }
}

/// What came in.
#[derive(Debug)]
pub enum Event<'a> {
    /// `ends`: without a body
    Request { id: u32, ask: Ask, ends: bool },
    /// a piece of the body, to be given back with [`crate::Conn::consumed`]
    Data { id: u32, data: &'a [u8], ends: bool },
    /// the stream is dead, by the client or for its fault
    Reset { id: u32, code: Code },
}

/// A request. `head.header("host")` is the authority; several fields of one name are joined.
#[derive(Clone, Debug, Default)]
pub struct Ask {
    pub head: Head,
    /// an extended CONNECT: the stream is a tunnel in both directions for the protocol under `upgrade` in the headers, so that
    /// `head.wants_websocket()` holds as over HTTP/1.1. An answer of 200 accepts it
    pub tunnel: bool,
}

/// Whose turn it is to write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Turn {
    /// only the bytes given
    Control,
    /// the bytes given, then exactly the next `len` bytes of the body of the stream; `last`: it ends with them
    Data { id: u32, len: usize, last: bool },
}

/// Why an answer is not taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Denied {
    /// the stream or the connection is no more
    Gone,
    /// not in this order, or a field that must not be sent
    Misuse,
}

/// Fields of an answer: name, value.
pub type Fields = Vec<(String, String)>;

/// RFC 9218: 0 is the most urgent; incremental: useful piece by piece.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Priority {
    pub urgency: u8,
    pub incremental: bool,
}
