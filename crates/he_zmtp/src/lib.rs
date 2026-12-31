//! Standard ZeroMQ: other programs that use it (libzmq, pyzmq, ...) can talk to ours.
//!
//! ```no_run
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! use he_zmtp::{Kind, Setup, Socket};
//! use std::time::Duration;
//! let rep = Socket::new(Kind::Rep, Setup::default())?;
//! let at = rep.bind("tcp://127.0.0.1:*")?;
//! let req = Socket::new(Kind::Req, Setup::default())?;
//! req.connect(&at)?; // at once: the connection is made, and made again, behind the scenes
//! let wait = Some(Duration::from_secs(5));
//! req.send(["add", "1", "2"], wait)?;
//! assert_eq!(rep.recv(wait)?[0], "add");
//! rep.send("3", wait)?;
//! assert_eq!(req.recv(wait)?[0], "3");
//! # Ok(()) }
//! ```
//!
//! [`Conn`], [`Rx`] and [`Tx`] are the protocol alone, for those who bring their own sockets and threads.
mod curve;
mod link;
mod shake;
mod socket;
mod state;
mod subs;
#[cfg(test)]
mod tests;
mod types;
mod unix;
mod wire;

pub use curve::{key_pair, key_to_text, text_to_key, Key};
pub use shake::{Conn, GREETING};
pub use socket::Socket;
pub use types::{Auth, Bad, Check, CheckKey, Event, Fail, Kind, Message, OnEvent, Part, Peer, Setup};
pub use wire::{Got, Rx, Tx};
