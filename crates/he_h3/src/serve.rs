//! The server: every request gets a thread of its own. The handler interface is that of `he_h2`.
use crate::conn::State;
use crate::session::Session;
use crate::shared::{leave, push, Body, Handler, Hold, Out, Site};
use crate::types::{code, Limits};
use he_h2::{Ask, Denied, Fields};
use he_http::Answer;
use he_quic::Socket;
use std::io::{self, Error, ErrorKind};
use std::net::{SocketAddr, UdpSocket};
use std::sync::Arc;
use std::time::Duration;

/// The answer that is still to be given; dropped without one, it is a 500.
pub struct Reply(Option<Arc<Hold>>);

impl Reply {
    pub(crate) fn new(hold: Arc<Hold>) -> Reply {
        Reply(Some(hold))
    }

    fn take(&mut self) -> io::Result<Arc<Hold>> {
        self.0.take().ok_or(ErrorKind::NotConnected.into())
    }

    /// The whole answer, as over HTTP/1.1; returns when all of it is on its way or waits for it in the buffer of the connection.
    pub fn send(mut self, a: &Answer) -> io::Result<()> {
        let hold = self.take()?;
        let fields = head_fields(a.mime, Some(a.body.len() as u64), &format!("Cache-Control: no-store\r\n{}", a.head));
        if hold.attempt(|h, c| h.respond(c, hold.id, a.status, &fields, a.body.is_empty()))? {
            push(&hold, &a.body)?;
            hold.attempt(|h, c| h.finish(c, hold.id))?;
        }
        Ok(())
    }

    /// The head of an answer whose body follows piece by piece, with the arguments of `he_http::begin`: `more` are further
    /// lines, each closed by CRLF. `len` None: the length is not known.
    pub fn begin(self, status: u16, mime: &str, len: Option<u64>, more: &str) -> io::Result<Out> {
        self.start(status, head_fields(mime, len, more), len, false)
    }

    /// Accepts a tunnel, with the subprotocol chosen for a WebSocket: from now on its bytes go through [`Body`] and [`Out`].
    pub fn accept(self, protocol: Option<&str>) -> io::Result<Out> {
        self.start(200, protocol.map(|p| ("sec-websocket-protocol".into(), p.into())).into_iter().collect(), None, true)
    }

    fn start(mut self, status: u16, fields: Fields, left: Option<u64>, tunnel: bool) -> io::Result<Out> {
        let hold = self.take()?;
        let body = hold.attempt(|h, c| {
            // (a session is accepted in another way)
            let session = h.sessions.has(hold.id) && (200..300).contains(&status);
            if session { Err(Denied::Misuse) } else { h.respond(c, hold.id, status, &fields, false) }
        });
        let body = match body {
            Ok(b) => b,
            Err(e) => {
                // (which becomes a 500, if it is not too late for that)
                self.0 = Some(hold);
                return Err(e);
            }
        };
        let code = if tunnel { code::CANCELLED } else { code::INTERNAL };
        Ok(Out { hold, left: left.filter(|_| body), body, code, done: !body })
    }

    /// Accepts a WebTransport session: a request with `head.header("upgrade") == "webtransport"`. Look at its `origin` before: a
    /// browser lets any page ask.
    pub fn webtransport(mut self) -> io::Result<Session> {
        let hold = self.take()?;
        match hold.attempt(|h, c| h.accept_session(c, hold.id)) {
            Ok(()) => Ok(Session::new(hold)),
            Err(e) => {
                self.0 = Some(hold);
                Err(e)
            }
        }
    }
}

impl Drop for Reply {
    fn drop(&mut self) {
        if let Some(hold) = self.0.take() {
            // (it may be gone already)
            let _ = hold.with(|h, c| h.respond(c, hold.id, 500, &Vec::new(), true));
        }
    }
}

fn head_fields(mime: &str, len: Option<u64>, more: &str) -> Fields {
    let mut f: Fields = vec![("content-type".into(), mime.into())];
    f.extend(len.map(|n| ("content-length".into(), n.to_string())));
    f.push(("x-content-type-options".into(), "nosniff".into()));
    f.extend(more.split("\r\n").filter(|l| !l.is_empty()).map(|l| l.split_once(':').unwrap_or((l, ""))).map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string())));
    f
}

/// An HTTP/3 server on a UDP socket. Dropped, it closes all connections at once.
pub struct Server {
    socket: Socket<Site>,
}

impl Server {
    /// `tls`: the identity, with `h3` among its protocols ([`crate::ALPN`]). `reset_key`: secret bytes that stay the same when the
    /// program starts again, so that clients of the last run learn at once that it is gone. `handler` gets every request in a thread
    /// of its own; what it is given may outlive it.
    pub fn new(udp: UdpSocket, tls: Arc<he_tls::Server>, reset_key: Option<[u8; 32]>, lim: Limits, handler: impl Fn(Ask, Body, Reply) + Send + Sync + 'static) -> io::Result<Server> {
        if !tls.alpn.iter().any(|a| a == crate::ALPN) {
            return Err(Error::new(ErrorKind::InvalidInput, "the identity does not speak h3"));
        }
        let handler: Handler = Arc::new(handler);
        let make = move || Site { h3: State::new(false, lim), handler: Some(handler.clone()) };
        Ok(Server { socket: Socket::new(udp, lim.quic(false), Some(tls), reset_key, make)? })
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.socket.local_addr()
    }

    /// Connections there are.
    pub fn connections(&self) -> usize {
        self.socket.links().len()
    }

    /// Takes leave: no new connections and requests; returns when the last answer has arrived, or the time is over.
    pub fn leave(self, most: Duration) {
        leave(&self.socket, most);
    }
}
