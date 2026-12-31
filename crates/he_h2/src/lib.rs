//! The server's side of HTTP/2, without dependencies outside this workspace. [`Conn`] is the protocol without I/O: bytes in,
//! events and bytes out. [`serve`] drives it over a pair of blocking halves, with a thread for every request; they may be those
//! of a TLS connection that has agreed on `h2`, or of a plain socket whose client begins with [`PREFACE`]. Requests come as
//! [`he_http::Head`], whole answers are [`he_http::Answer`].
//!
//! RFC 9113 with HPACK (RFC 7541), WebSocket over a stream (RFC 8441) and the priorities of RFC 9218. Not there: push, trailers
//! of answers, plain CONNECT (a proxy), the upgrade from HTTP/1.1. [`coding`] is shared with the QPACK of HTTP/3.
pub mod coding;
mod conn;
mod drive;
mod frame;
pub mod hpack;
mod message;
#[cfg(test)]
mod tests;
pub mod types;

pub use conn::Conn;
pub use drive::{serve, Body, Out, Reply};
pub use frame::PREFACE;
pub use types::{Ask, Code, Denied, Event, Fields, Flaw, Limits, Priority, Turn};
