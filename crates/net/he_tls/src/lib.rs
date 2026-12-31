//! TLS 1.3 (RFC 8446) without third-party code, for a server that browsers talk to and for a client that knows its server.
//!
//! * [`Handshake`]: the state machine, without I/O and without records. QUIC (RFC 9001) uses it directly: handshake bytes of each
//!   [`Level`] go in and out, the traffic secrets come out as [`Event`]s, the transport parameters are carried.
//! * [`Receiver`] and [`Sender`]: the records of both directions, without I/O.
//! * [`Stream`]: all of it on a `TcpStream`; [`Stream::split`] gives halves for two threads.
//! * [`Identity`]: certificate and key, read from PEM or made here.
//!
//! What there is: TLS_AES_128_GCM_SHA256 and TLS_CHACHA20_POLY1305_SHA256, X25519, ecdsa_secp256r1_sha256, ALPN, the server's name,
//! HelloRetryRequest, KeyUpdate, the middlebox compatibility mode. What there is not: earlier versions, client certificates, tickets
//! and resumption, 0-RTT (what a client sends early is skipped).
//!
//! **The client does not validate certificates.** It accepts a server if and only if the SHA-256 of its certificate is one of
//! [`Client::pins`] and the server proves to own the key. No chain, no name and no date is looked at: it is for servers whose
//! certificate is known beforehand, and not for the web.
//!
//! Keys are not wiped from memory after use.
mod cert;
mod client;
mod der;
mod hello;
mod machine;
mod record;
mod schedule;
mod server;
mod stream;
#[cfg(test)]
mod tests;
pub mod types;
mod wire;

pub use cert::fingerprint;
pub use he_crypt::SigningKey;
pub use record::{Got, Receiver, Sender};
pub use schedule::{expand_label, Aead};
pub use stream::{Reader, Stream, Writer};
pub use types::*;
