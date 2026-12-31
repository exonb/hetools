//! QUIC version 1 without third-party code: RFC 9000 (transport), 9001 (TLS), 9002 (loss; the pace follows a model of the way, as BBR does, instead of NewReno), 9221 (datagrams).
//!
//! * [`Conn`]: one connection as a state machine without I/O. Datagrams and the time go in; datagrams, events and the time of the
//!   next timer come out.
//! * [`Endpoint`]: which connection a datagram belongs to, new ones, Retry, version negotiation, stateless reset; without I/O too.
//! * [`Socket`]: both on a UDP socket, with blocking calls for many threads. An [`App`] can work on every connection under its lock;
//!   [`Plain`] is one that gives streams as [`std::io::Read`] and [`std::io::Write`].
//!
//! The TLS is that of `he_tls`: a client knows its server by the hash of the certificate and looks at nothing else. Not there: 0-RTT,
//! session tickets, client certificates, ECN, a server's preferred address (a client stays with the first one), other versions.
mod buffer;
pub mod coding;
mod conn;
mod drive;
mod endpoint;
mod frame;
mod keys;
mod packet;
mod params;
mod plain;
mod ranges;
mod receive;
mod recovery;
mod send;
mod socket;
mod streams;
#[cfg(test)]
mod tests;
pub mod types;

pub use conn::Conn;
pub use drive::{App, Guard, Inner, Link, Socket, Wakes};
pub use endpoint::{Endpoint, Route};
pub use plain::{Plain, Receiver, Sender, Session};
pub use types::*;
