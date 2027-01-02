//! The types that several modules and the callers share.
use crate::{client, server};
use he_crypt::SigningKey;
use he_hash::Sha256;
use std::collections::VecDeque;
use std::fmt;
use std::sync::Arc;

/// An alert as it is sent, RFC 8446, section 6. For QUIC the error code is 0x100 more.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Alert(pub u8);

macro_rules! alerts {
    ($($name:ident = $n:literal),* $(,)?) => {
        impl Alert {
            $(pub const $name: Alert = Alert($n);)*
        }

        impl fmt::Display for Alert {
            fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
                match self.0 {
                    $($n => f.write_str(&stringify!($name).to_ascii_lowercase()),)*
                    n => write!(f, "alert {n}"),
                }
            }
        }
    };
}

alerts! {
    CLOSE_NOTIFY = 0,
    UNEXPECTED_MESSAGE = 10,
    BAD_RECORD_MAC = 20,
    RECORD_OVERFLOW = 22,
    HANDSHAKE_FAILURE = 40,
    BAD_CERTIFICATE = 42,
    UNSUPPORTED_CERTIFICATE = 43,
    CERTIFICATE_REVOKED = 44,
    CERTIFICATE_EXPIRED = 45,
    CERTIFICATE_UNKNOWN = 46,
    ILLEGAL_PARAMETER = 47,
    UNKNOWN_CA = 48,
    ACCESS_DENIED = 49,
    DECODE_ERROR = 50,
    DECRYPT_ERROR = 51,
    PROTOCOL_VERSION = 70,
    INSUFFICIENT_SECURITY = 71,
    INTERNAL_ERROR = 80,
    INAPPROPRIATE_FALLBACK = 86,
    USER_CANCELED = 90,
    MISSING_EXTENSION = 109,
    UNSUPPORTED_EXTENSION = 110,
    UNRECOGNIZED_NAME = 112,
    BAD_CERTIFICATE_STATUS_RESPONSE = 113,
    UNKNOWN_PSK_IDENTITY = 115,
    CERTIFICATE_REQUIRED = 116,
    NO_APPLICATION_PROTOCOL = 120,
}

impl fmt::Debug for Alert {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// Why a connection ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The other side broke the rules or can not be agreed with: this alert is for it.
    Here(Alert),
    /// The other side gave up and sent this alert.
    There(Alert),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::Here(a) => write!(f, "TLS: refused with {a}"),
            Error::There(a) => write!(f, "TLS: the other side sent {a}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<Alert> for Error {
    fn from(a: Alert) -> Error {
        Error::Here(a)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Suite {
    Aes128Gcm,
    ChaCha20Poly1305,
}

/// By which keys something is protected. In QUIC they belong to the packets Initial, Handshake and 1-RTT.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    /// not protected by TLS
    Initial,
    Handshake,
    App,
}

/// What a [`Handshake`] wants done, in this order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// Send these handshake messages.
    Send(Level, Vec<u8>),
    /// Send a change_cipher_spec record, the pretence for middleboxes; never with QUIC.
    Compat,
    /// What comes from now on is protected by this traffic secret.
    ReadKey(Level, [u8; 32]),
    /// What is sent from now on is protected by this traffic secret.
    WriteKey(Level, [u8; 32]),
    /// The other side goes on to its next key; `answer`: and wants the same from this one. Never with QUIC.
    KeyUpdate { answer: bool },
    /// Both sides have proven what they can: [`Info`] is to be trusted from now on.
    Done,
}

/// What was agreed on, as far as the handshake has come.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Info {
    pub suite: Option<Suite>,
    pub alpn: Option<Vec<u8>>,
    /// The name the client asked for, in lower case.
    pub server_name: Option<String>,
    /// The quic_transport_parameters of the other side.
    pub quic: Option<Vec<u8>>,
}

/// A certificate chain, the server's own first, in DER, and the key of the first one.
#[derive(Clone)]
pub struct Identity {
    pub chain: Vec<Vec<u8>>,
    pub key: SigningKey,
}

/// What a server needs to know.
pub struct Server {
    pub identity: Identity,
    /// The protocols it speaks, the best first (`h2`, `http/1.1`); a client that offers only others is refused. Empty: ALPN is ignored.
    pub alpn: Vec<Vec<u8>>,
}

/// What a client needs to know. It accepts the certificates of `pins` and looks at nothing else in them, those that `roots` vouch for,
/// or any at all.
#[derive(Clone, Default)]
pub struct Client {
    /// The SHA-256 of each certificate that is accepted, see [`crate::fingerprint`].
    pub pins: Vec<[u8; 32]>,
    /// Certificates in DER of the authorities that are trusted, see [`crate::certificates`]. The server's has to be good for `server_name`.
    pub roots: Vec<Vec<u8>>,
    /// Take whatever certificate there is, of any kind, and prove nothing by it: anybody on the way can pretend to be the server. Only for
    /// what is protected by itself, and has to pass where nothing but TLS does.
    pub any: bool,
    /// Sent to the server, which may choose by it; compared with the certificate only if that is judged by `roots`.
    pub server_name: Option<String>,
    pub alpn: Vec<Vec<u8>>,
}

/// One side of a TLS 1.3 handshake, and of the few handshake messages after it.
pub struct Handshake {
    pub(crate) core: Core,
    pub(crate) state: State,
    /// the beginning of a message, never more than one of the size allowed
    pub(crate) buf: Vec<u8>,
}

/// What both roles have.
pub(crate) struct Core {
    /// `Some`: for QUIC, with the own transport parameters
    pub quic: Option<Vec<u8>>,
    /// over all messages so far
    pub hash: Sha256,
    /// what is read now
    pub level: Level,
    pub out: VecDeque<Event>,
    pub info: Info,
    /// a client has announced early data
    pub early: bool,
}

/// What comes next.
pub(crate) enum State {
    /// server: a ClientHello, the second one if there was a first
    Hello(Arc<Server>, Option<server::First>),
    /// server
    ClientFinished(server::Last),
    /// client: a ServerHello or HelloRetryRequest
    ServerHello(Box<client::Start>),
    Extensions(client::Agreed),
    Certificate(client::Agreed),
    CertificateVerify(client::Agreed, [u8; 65]),
    ServerFinished(client::Agreed),
    Open { client: bool },
    Failed,
}
