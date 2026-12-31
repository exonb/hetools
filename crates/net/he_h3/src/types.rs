//! Codes and limits.
use std::time::Duration;

/// Error codes (RFC 9114, 8.1; RFC 9204, 6; RFC 9297, 5.2; WebTransport).
pub mod code {
    pub const DATAGRAM: u64 = 0x33;
    pub const NO_ERROR: u64 = 0x100;
    pub const INTERNAL: u64 = 0x102;
    pub const STREAM_CREATION: u64 = 0x103;
    pub const CLOSED_CRITICAL: u64 = 0x104;
    pub const FRAME_UNEXPECTED: u64 = 0x105;
    pub const FRAME: u64 = 0x106;
    pub const EXCESSIVE_LOAD: u64 = 0x107;
    pub const ID: u64 = 0x108;
    pub const SETTINGS: u64 = 0x109;
    pub const MISSING_SETTINGS: u64 = 0x10a;
    pub const REJECTED: u64 = 0x10b;
    pub const CANCELLED: u64 = 0x10c;
    pub const INCOMPLETE: u64 = 0x10d;
    pub const MESSAGE: u64 = 0x10e;
    pub const DECOMPRESSION: u64 = 0x200;
    pub const ENCODER_STREAM: u64 = 0x201;
    pub const DECODER_STREAM: u64 = 0x202;
    /// a stream or datagram for a session that there is not
    pub const BUFFERED_REJECTED: u64 = 0x3994_bd84;
    pub const SESSION_GONE: u64 = 0x170d_7b68;
}

/// What the other side may ask: of one connection, if not said otherwise.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// requests at the same time; one counts until its handler has let go of it, even if the client gave it up
    pub streams: u32,
    /// bytes of the header fields of a request (each counted with 32 more, RFC 9114, 4.2.2)
    pub headers: u32,
    /// bytes of a body that may wait for whoever reads it: for a full speed as much as goes in a round trip
    pub stream_window: u32,
    /// the same for all bodies together
    pub conn_window: u32,
    /// bytes of a body that may wait to be sent or acknowledged; the same holds for them
    pub send_buffer: usize,
    /// what costs work and carries nothing (requests given up, control frames): so many at once,
    pub burst: u32,
    /// and so many per second for ever
    pub per_second: u32,
    /// WebSocket over a stream (RFC 9220)
    pub websocket: bool,
    /// WebTransport sessions at the same time; 0: none
    pub sessions: u32,
    /// streams of these sessions that the other side may have open, for each direction
    pub session_streams: u32,
    /// how long the other side may keep a body from moving, or a request of this side from beginning
    pub stall: Duration,
    /// silence after which a connection without open requests is over
    pub idle: Duration,
    /// the largest UDP payload that is tried; more than 1452 is of use where all of the way carries it, as within one computer
    pub mtu: usize,
    /// connections of the whole server
    pub connections: usize,
    /// so many unfinished handshakes at the whole server, then clients have to prove their address first
    pub handshakes: usize,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            streams: 100,
            headers: 64 << 10,
            stream_window: 1 << 20,
            conn_window: 4 << 20,
            send_buffer: 1 << 19,
            burst: 1000,
            per_second: 50,
            websocket: true,
            sessions: 0,
            session_streams: 100,
            stall: Duration::from_secs(300),
            idle: Duration::from_secs(30),
            mtu: 1452,
            connections: 10_000,
            handshakes: 200,
        }
    }
}

impl Limits {
    pub(crate) fn quic(&self, client: bool) -> he_quic::Config {
        let more = if self.sessions > 0 { self.session_streams as u64 } else { 0 };
        // (a field section has to fit into what is left of a window when it is half used)
        let stream_window = (self.stream_window as u64).max(2 * self.headers as u64 + 64).max(1 << 14);
        he_quic::Config {
            idle: self.idle,
            // (a server has no requests)
            bidi: if client { more } else { self.streams as u64 + more },
            // control, two of QPACK, and some that mean nothing
            uni: 8 + more,
            stream_window,
            conn_window: (self.conn_window as u64).max(stream_window),
            send_buffer: self.send_buffer.max(1 << 14),
            datagrams: if self.sessions > 0 { 1 << 18 } else { 0 },
            mtu: self.mtu,
            connections: self.connections,
            handshakes: self.handshakes,
            ..he_quic::Config::default()
        }
    }
}
