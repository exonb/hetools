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
//! A client accepts a server that proves to own the key of its certificate, and knows the certificate in one of two ways: its SHA-256
//! is one of [`Client::pins`], and nothing else in it is looked at; or one of the authorities in [`Client::roots`] vouches for it, its
//! name and the date fit, as with a server of the web. That is for servers known beforehand: ECDSA alone is understood (P-256, and
//! P-384 above the server), and nobody is asked whether a certificate was revoked.
//!
//! Keys are not wiped from memory after use.
mod cert;
mod chain;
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

pub use cert::{certificates, fingerprint};
pub use he_crypt::SigningKey;
pub use record::{Got, Receiver, Sender};
pub use schedule::{expand_label, Aead};
pub use stream::{Reader, Stream, Writer};
pub use types::*;
