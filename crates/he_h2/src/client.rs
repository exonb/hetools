//! The client: requests of any number of threads over one connection.
use crate::conn::Conn;
use crate::drive::{denied, run, start, Body, Hold, Link, Out};
use crate::types::{Call, Fields, Limits};
use std::io::{self, Error, ErrorKind, Read, Write};
use std::sync::Arc;
use std::time::Instant;

/// A connection to a server. Dropped, it is closed as by [`Client::close`].
pub struct Client {
    link: Arc<Link>,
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
        let (status, headers) = self.0.wait(|_, slot| slot.answer.take())?;
        Ok(Response { status, headers, body: self.0 })
    }
}

impl Client {
    /// Begins to speak HTTP/2 over a connection that is agreed on it, with two threads of its own. They end, and
    /// let go of the halves, after [`Client::close`], when the last request is over and the server has closed the connection for its
    /// part. To cut it at once, shut its socket down.
    ///
    /// `r` may give up waiting (`TimedOut` / `WouldBlock`, as a socket with a read timeout): then the server is asked for a sign of
    /// life, and the second time in a row ends the connection. A write timeout belongs on `w`.
    pub fn new(r: impl Read + Send + 'static, w: impl Write + Send + 'static, limits: Limits) -> io::Result<Client> {
        let (link, control) = start(Conn::client(limits), w, limits.stall)?;
        let l = link.clone();
        // (how it ended is told to everyone who waits)
        let reader = std::thread::Builder::new().name("h2 client".into()).spawn(move || drop(run(r, &l, control, |_, _, _| {})));
        if let Err(e) = reader {
            link.lock().close(&link, e.to_string());
            return Err(e);
        }
        Ok(Client { link })
    }

    /// A request with a body, which may still be written while that of the answer is read, from another thread. Waits while as many
    /// requests are open as the limits here or there allow.
    pub fn request(&self, call: Call) -> io::Result<(Out, Pending)> {
        let (hold, left) = self.open(call, false)?;
        Ok((Out::of_request(hold.clone(), left), Pending(Body::new(hold, false, true))))
    }

    /// A request without a body.
    pub fn ask(&self, call: Call) -> io::Result<Pending> {
        self.open(call, true).map(|(hold, _)| Pending(Body::new(hold, false, true)))
    }

    fn open(&self, call: Call, ends: bool) -> io::Result<(Arc<Hold>, Option<u64>)> {
        let (link, since) = (&self.link, Instant::now());
        let mut s = link.lock();
        let opened = loop {
            match s.conn.room() {
                _ if s.closed => break Err(s.gone()),
                Err(_) => break Err(s.gone()),
                Ok(true) => break s.conn.request(call, ends).map_err(denied),
                Ok(false) => {}
            }
            let Some(left) = link.stall.checked_sub(since.elapsed()) else {
                break Err(Error::new(ErrorKind::TimedOut, "too many requests are open"));
            };
            s.waiting += 1;
            s = link.room.wait_timeout(s, left).unwrap_or_else(|e| e.into_inner()).0;
            s.waiting -= 1;
        };
        let opened = opened.map(|(id, left)| (Hold::new(link, &mut s, id, false), left));
        // (also passes on what room there is left)
        s.kick(link);
        opened
    }

    /// Ends the connection in peace, without waiting: there are no more requests, those that are open go on to their end.
    pub fn close(&self) {
        let mut s = self.link.lock();
        s.conn.leave();
        s.kick(&self.link);
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.close();
    }
}
