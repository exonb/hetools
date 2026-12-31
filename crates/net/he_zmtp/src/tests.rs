//! The bytes of the specifications, the protocol in memory, and sockets on the loopback address.
use crate::*;
use std::sync::Arc;
use std::time::Duration;

mod bytes;
mod interop;
mod sockets;

fn ms(n: u64) -> Option<Duration> {
    Some(Duration::from_millis(n))
}

const LONG: Option<Duration> = Some(Duration::from_secs(10));

fn plain(password: &str) -> Setup {
    Setup { auth: Auth::Plain { user: "ann".into(), password: password.into() }, ..quick() }
}

fn plain_server() -> Setup {
    Setup { auth: Auth::PlainServer(Arc::new(|u, p| u == b"ann" && p == b"secret")), ..quick() }
}

/// The secret keys of a server and of a client it lets in.
const KEYS: [Key; 2] = [[7; 32], [8; 32]];

fn public(k: Key) -> Key {
    he_crypt::Secret::from(k).public()
}

fn curve(server: Key, secret: Key) -> Setup {
    Setup { auth: Auth::Curve { server: public(server), secret }, ..quick() }
}

fn curve_server() -> Setup {
    Setup { auth: Auth::CurveServer { secret: KEYS[0], check: Arc::new(|k| *k == public(KEYS[1])) }, ..quick() }
}

fn quick() -> Setup {
    Setup { retry: (Duration::from_millis(10), Duration::from_millis(100)), greeting: Duration::from_secs(5), ..Setup::default() }
}
