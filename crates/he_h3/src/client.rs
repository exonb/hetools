//! The client: requests and sessions of any number of threads over one connection to one server.
use crate::conn::{Reply, State};
use crate::message::{is_request, length};
use crate::session::Session;
use crate::sessions::CREDIT;
use crate::shared::{gone, leave, lost, with, Body, Hold, Out, Site, END};
use crate::types::{code, Limits};
use he_h2::Fields;
use he_quic::{Conn, Link, Socket};
use std::io::{self, Error, ErrorKind};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A connection to a server. Dropped, it is closed at once, and whatever still waits on it gets an error.
pub struct Client {
    socket: Socket<Site>,
    link: Arc<Link<Site>>,
    authority: String,
}

/// An answer that has not come yet. Dropped, it cancels its request.
pub struct Pending(Body);

/// An answer, its body still to be read.
pub struct Response {
    pub status: u16,
    /// in their order, the names in small letters
    pub headers: Fields,
    pub body: Body,
}

impl Response {
    /// The first field of this name, or nothing.
    pub fn header(&self, name: &str) -> &str {
        self.headers.iter().find(|h| h.0 == name).map_or("", |h| &h.1)
    }
}

impl Pending {
    /// Until the answer begins. An error of the kind `ConnectionRefused` says that the server has not looked at the request.
    pub fn wait(self) -> io::Result<Response> {
        let (status, headers) = head(self.0.hold())?;
        Ok(Response { status, headers, body: self.0 })
    }
}

fn head(hold: &Hold) -> io::Result<(u16, Fields)> {
    let mut g = hold.link.lock();
    loop {
        match with(&mut g, |h, _| h.reply(hold.id)) {
            Reply::Head(status, fields) => return Ok((status, fields)),
            Reply::Refused => return Err(Error::new(ErrorKind::ConnectionRefused, "the server has not looked at the request")),
            Reply::Broken => return Err(lost(&g.app.h3, &g.conn, hold.id)),
            Reply::Wait => g = g.wait(hold.id, None),
        }
    }
}

fn invalid(why: &str) -> Error {
    Error::new(ErrorKind::InvalidInput, why)
}

impl Client {
    /// Returns once the server has proven who it is. `tls`: its certificate, with `h3` among the protocols ([`crate::ALPN`]).
    pub fn connect(to: SocketAddr, tls: &he_tls::Client, lim: Limits) -> io::Result<Client> {
        if !tls.alpn.iter().any(|a| a == crate::ALPN) {
            return Err(invalid("the client does not speak h3"));
        }
        let any = if to.is_ipv4() { Ipv4Addr::UNSPECIFIED.into() } else { Ipv6Addr::UNSPECIFIED.into() };
        let udp = UdpSocket::bind(SocketAddr::new(any, 0))?;
        let socket = Socket::new(udp, lim.quic(true), None, None, move || Site { h3: State::new(true, lim), handler: None })?;
        let link = socket.connect(tls, to, Vec::new());
        let mut g = link.lock();
        while !g.conn.is_connected() || g.app.h3.over {
            if g.app.h3.over {
                return Err(gone(&g.app.h3));
            }
            g = g.wait(END, None);
        }
        drop(g);
        let authority = tls.server_name.as_ref().map_or(to.to_string(), |n| format!("{n}:{}", to.port()));
        Ok(Client { socket, link, authority })
    }

    /// A request with a body, which may still be written while that of the answer is read, from another thread. `path` with the
    /// query, percent-encoded; an empty `authority` is the name of the server; the names of the headers in small letters. Waits while
    /// the server allows no more requests.
    pub fn request(&self, method: &str, path: &str, authority: &str, headers: &[(&str, &str)]) -> io::Result<(Out, Pending)> {
        let hold = self.open(method, path, authority, headers, false)?;
        let left = length(headers.iter().copied()).flatten();
        Ok((Out { hold: hold.clone(), left, body: true, code: code::CANCELLED, done: false }, Pending(Body::new(hold))))
    }

    /// A request without a body.
    pub fn ask(&self, method: &str, path: &str, authority: &str, headers: &[(&str, &str)]) -> io::Result<Pending> {
        self.open(method, path, authority, headers, true).map(|hold| Pending(Body::new(hold)))
    }

    fn open(&self, method: &str, path: &str, authority: &str, headers: &[(&str, &str)], ends: bool) -> io::Result<Arc<Hold>> {
        let authority = if authority.is_empty() { &self.authority } else { authority };
        if method == "CONNECT" || !is_request(method, path, authority, headers) || length(headers.iter().copied()).is_none() {
            return Err(invalid("a request that may not be sent"));
        }
        let pseudo = [(":method", method), (":scheme", "https"), (":authority", authority), (":path", path)];
        self.start(&[&pseudo, headers].concat(), ends)
    }

    fn start(&self, fields: &[(&str, &str)], ends: bool) -> io::Result<Arc<Hold>> {
        let id = self.until("the server allows no more requests", |h, c| match h.may_ask() {
            None if h.over => Some(Err(gone(h))),
            None => Some(Err(Error::new(ErrorKind::ConnectionRefused, "the server takes leave"))),
            Some(false) => None,
            Some(true) => h.request(c, fields, ends).map(Ok),
        })?;
        Ok(Hold::new(&self.link, id, false))
    }

    /// Waits for `f` to give something, at most as long as the limits allow.
    fn until<T>(&self, why: &str, mut f: impl FnMut(&mut State, &mut Conn) -> Option<io::Result<T>>) -> io::Result<T> {
        let since = Instant::now();
        let mut g = self.link.lock();
        loop {
            if let Some(t) = with(&mut g, &mut f) {
                return t;
            }
            let Some(left) = g.app.h3.lim.stall.checked_sub(since.elapsed()).filter(|t| !t.is_zero()) else {
                return Err(Error::new(ErrorKind::TimedOut, why));
            };
            g = g.wait(CREDIT, Some(left));
        }
    }

    /// A WebTransport session; the limits have to allow some. `origin` may be empty, for a program that is no web page. An error of
    /// the kind `PermissionDenied` names the status by which the server has refused it.
    pub fn webtransport(&self, path: &str, origin: &str) -> io::Result<Session> {
        let more = [("sec-webtransport-http3-draft02", "1"), ("origin", origin)];
        let more = if origin.is_empty() { &more[..1] } else { &more[..] };
        if !is_request("CONNECT", path, &self.authority, more) {
            return Err(invalid("a request that may not be sent"));
        }
        self.until("the server says nothing about sessions", |h, c| match h.has_sessions(c) {
            _ if h.over => Some(Err(gone(h))),
            _ if h.lim.sessions == 0 => Some(Err(invalid("the limits allow no sessions"))),
            Some(false) => Some(Err(Error::new(ErrorKind::Unsupported, "the server knows no WebTransport"))),
            Some(true) if h.sessions.len() >= h.lim.sessions as usize => Some(Err(invalid("more sessions than the limits allow"))),
            yes => yes.map(|_| Ok(())),
        })?;
        let pseudo = [(":method", "CONNECT"), (":protocol", "webtransport"), (":scheme", "https"), (":authority", &*self.authority), (":path", path)];
        let hold = self.start(&[&pseudo, more].concat(), false)?;
        match head(&hold)?.0 {
            200..300 => Ok(Session::new(hold)),
            status => Err(Error::new(ErrorKind::PermissionDenied, format!("the server has refused the session: {status}"))),
        }
    }

    /// The round trip.
    pub fn rtt(&self) -> Duration {
        self.link.lock().conn.rtt()
    }

    /// Closes the connection at once: all that waits on it gets an error.
    pub fn close(&self) {
        with(&mut self.link.lock(), |h, c| h.fail(c, code::NO_ERROR, ""));
    }

    /// Closes it when all requests that are open are through, or the time is over.
    pub fn leave(self, most: Duration) {
        leave(&self.socket, most);
    }
}
