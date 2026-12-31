//! HTTP/2 at both ends, without dependencies outside this workspace. [`Conn`] is the protocol without I/O: bytes in, events and
//! bytes out. [`serve`] and [`Client`] drive it over a pair of blocking halves; they may be those of a TLS connection that has
//! agreed on `h2`, or of a plain socket whose client begins with [`PREFACE`]. The server has a thread for every request; requests
//! come as [`he_http::Head`], whole answers are [`he_http::Answer`]. The client is for programs that know their server; the bodies
//! of a request and of its answer may both be under way for as long as one likes.
//!
//! RFC 9113 with HPACK (RFC 7541), WebSocket over a stream (RFC 8441, the server's side) and the priorities of RFC 9218. Not
//! there: push, trailers other than to be skipped, plain CONNECT (a proxy), the upgrade from HTTP/1.1. [`coding`] is shared with
//! the QPACK of HTTP/3.
mod client;
pub mod coding;
mod conn;
mod drive;
mod frame;
pub mod hpack;
mod message;
#[cfg(test)]
mod tests;
pub mod types;

pub use client::{Client, Pending, Response};
pub use conn::Conn;
pub use drive::{serve, Body, Out, Reply};
pub use frame::PREFACE;
pub use types::{Ask, Call, Code, Denied, Event, Fields, Flaw, Limits, Priority, Turn};
