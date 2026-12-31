//! HTTP/3 with WebTransport, without dependencies outside this workspace. [`Server`] answers on a UDP socket, with a thread for every
//! request; a handler gets the same things as from `he_h2`: an [`Ask`], a [`Body`], a [`Reply`]. [`Client`] asks one server, from any
//! number of threads; a [`Session`] of WebTransport is the same at both sides.
//!
//! RFC 9114 with QPACK (RFC 9204, no dynamic table), WebSocket over a stream (RFC 9220), the priorities of RFC 9218, datagrams
//! (RFC 9297), WebTransport as in draft-ietf-webtrans-http3-02, which is the one that Chrome and Firefox speak. Not there: push,
//! trailers of answers, plain CONNECT (a proxy).
mod client;
mod conn;
mod frame;
mod message;
pub mod qpack;
mod serve;
mod session;
mod sessions;
mod shared;
mod table;
#[cfg(test)]
mod tests;
pub mod types;

pub use he_h2::{Ask, Priority};
pub use client::{Client, Pending, Response};
pub use serve::{Reply, Server};
pub use session::{RecvStream, SendStream, Session};
pub use shared::{Body, Line, Out};
pub use types::Limits;

/// The name of the protocol in the handshake of TLS.
pub const ALPN: &[u8] = b"h3";

/// A header line for answers over HTTP/1.1 and HTTP/2, which tells browsers that HTTP/3 is there under this UDP port.
pub fn alt_svc(port: u16) -> String {
    format!("Alt-Svc: h3=\":{port}\"; ma=86400\r\n")
}
