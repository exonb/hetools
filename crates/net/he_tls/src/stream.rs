//! TLS on a `TcpStream`, blocking. Reading and writing need not wait for each other: [`Stream::split`].
use crate::record::{Got, Receiver, Sender};
use crate::types::*;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// The whole handshake has to be over in this time, however slowly the other side sends.
const HANDSHAKE: Duration = Duration::from_secs(20);
/// The last words to someone who may not listen.
const FAREWELL: Duration = Duration::from_secs(1);
/// The most that one call of `write` takes.
const MOST: usize = 1 << 15;

struct Shared {
    tcp: TcpStream,
    out: Mutex<Out>,
    /// the other side has asked for a new key; it goes out before the next data
    answer: AtomicBool,
}

struct Out {
    sender: Sender,
    wire: Vec<u8>,
    /// nothing goes out any more: closed, or broken
    ended: bool,
}

/// The half that reads.
pub struct Reader {
    receiver: Receiver,
    shared: Arc<Shared>,
}

/// The half that writes. Clones write to the same connection, each call of `write` for itself.
#[derive(Clone)]
pub struct Writer {
    shared: Arc<Shared>,
}

/// A connection after its handshake.
pub struct Stream {
    reader: Reader,
    writer: Writer,
}

impl Out {
    fn flush(&mut self, mut tcp: &TcpStream) -> io::Result<()> {
        let r = tcp.write_all(&self.wire);
        self.wire.clear();
        // part of a record may have gone out
        self.ended |= r.is_err();
        r
    }

    /// The last thing that goes out.
    fn end(&mut self, tcp: &TcpStream, a: Alert) {
        if !std::mem::replace(&mut self.ended, true) {
            self.sender.alert(a, &mut self.wire);
            let _ = tcp.set_write_timeout(Some(FAREWELL));
            let _ = self.flush(tcp);
            let _ = tcp.shutdown(Shutdown::Write);
        }
    }
}

impl Shared {
    fn out(&self) -> MutexGuard<'_, Out> {
        self.out.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        let out = self.out.get_mut().unwrap_or_else(PoisonError::into_inner);
        out.end(&self.tcp, Alert::CLOSE_NOTIFY);
    }
}

fn failure(e: Error) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, e)
}

/// Bytes from the network into the receiver.
fn fill(mut tcp: &TcpStream, r: &mut Receiver) -> io::Result<()> {
    loop {
        match tcp.read(r.space()) {
            Ok(0) => return Err(io::Error::new(ErrorKind::UnexpectedEof, "TLS: the connection was cut")),
            Ok(n) => {
                r.filled(n);
                return Ok(());
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

fn shake(tcp: &TcpStream, r: &mut Receiver, out: &mut Out) -> io::Result<()> {
    let end = Instant::now() + HANDSHAKE;
    loop {
        match r.step() {
            Ok(Got::Event(Event::Done)) => return out.flush(tcp),
            Ok(Got::Event(e)) => out.sender.apply(r.info().suite, &e, &mut out.wire),
            Ok(Got::More) => {
                let left = end.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(io::Error::new(ErrorKind::TimedOut, "TLS: the handshake takes too long"));
                }
                tcp.set_write_timeout(Some(left))?;
                out.flush(tcp)?;
                tcp.set_read_timeout(Some(left))?;
                fill(tcp, r)?;
            }
            Ok(Got::Data | Got::Closed) => return Err(io::Error::new(ErrorKind::UnexpectedEof, "TLS: closed during the handshake")),
            Err(e) => {
                if let Error::Here(a) = e {
                    out.end(tcp, a);
                }
                return Err(failure(e));
            }
        }
    }
}

impl Stream {
    /// The server's side of a new connection. It may take up to 20 seconds: do it in the thread of the connection.
    pub fn accept(tcp: TcpStream, server: &Arc<Server>) -> io::Result<Stream> {
        Stream::new(tcp, Handshake::server(server, None), false)
    }

    /// The client's side. The server is judged by [`Client::pins`] and [`Client::roots`].
    pub fn connect(tcp: TcpStream, client: &Client) -> io::Result<Stream> {
        Stream::new(tcp, Handshake::client(client, None), true)
    }

    fn new(tcp: TcpStream, h: Handshake, client: bool) -> io::Result<Stream> {
        tcp.set_nodelay(true)?;
        let (read, write) = (tcp.read_timeout()?, tcp.write_timeout()?);
        let mut receiver = Receiver::new(h);
        let mut out = Out { sender: Sender::new(client), wire: Vec::new(), ended: false };
        shake(&tcp, &mut receiver, &mut out)?;
        tcp.set_read_timeout(read)?;
        tcp.set_write_timeout(write)?;
        let shared = Arc::new(Shared { tcp, out: Mutex::new(out), answer: AtomicBool::new(false) });
        Ok(Stream { reader: Reader { receiver, shared: shared.clone() }, writer: Writer { shared } })
    }

    /// The halves, for two threads. The connection lasts until both are gone.
    #[must_use]
    pub fn split(self) -> (Reader, Writer) {
        (self.reader, self.writer)
    }

    /// Protocol, name and cipher that were agreed on.
    pub fn info(&self) -> &Info {
        self.reader.info()
    }

    /// For timeouts and addresses. Bytes read or written past TLS break the connection.
    pub fn tcp(&self) -> &TcpStream {
        self.writer.tcp()
    }

    /// See [`Writer::close`].
    pub fn close(&self) {
        self.writer.close();
    }
}

impl Reader {
    pub fn info(&self) -> &Info {
        self.receiver.info()
    }

    pub fn tcp(&self) -> &TcpStream {
        &self.shared.tcp
    }

    fn fail(&self, e: Error) -> io::Error {
        match (e, self.shared.out.try_lock()) {
            (Error::Here(a), Ok(mut out)) => out.end(&self.shared.tcp, a),
            (Error::There(_), Ok(mut out)) => out.ended = true,
            // a writer hangs: what it writes is for nobody
            _ => drop(self.shared.tcp.shutdown(Shutdown::Both)),
        }
        failure(e)
    }
}

/// 0 is the regular end (close_notify). A connection that is just cut gives `UnexpectedEof`: something may be missing. After a timeout
/// reading goes on where it was.
impl Read for Reader {
    fn read(&mut self, o: &mut [u8]) -> io::Result<usize> {
        if o.is_empty() {
            return Ok(0);
        }
        loop {
            match self.receiver.step() {
                Ok(Got::Data) => {
                    let d = self.receiver.data();
                    let n = d.len().min(o.len());
                    o[..n].copy_from_slice(&d[..n]);
                    self.receiver.consume(n);
                    return Ok(n);
                }
                Ok(Got::More) => fill(&self.shared.tcp, &mut self.receiver)?,
                Ok(Got::Closed) => return Ok(0),
                Ok(Got::Event(_)) => self.shared.answer.store(true, SeqCst),
                Err(e) => return Err(self.fail(e)),
            }
        }
    }
}

impl Writer {
    pub fn tcp(&self) -> &TcpStream {
        &self.shared.tcp
    }

    fn send(&self, f: impl FnOnce(&mut Sender, &mut Vec<u8>)) -> io::Result<()> {
        let mut out = self.shared.out();
        let out = &mut *out;
        if out.ended {
            return Err(io::Error::new(ErrorKind::BrokenPipe, "TLS: the connection has ended"));
        }
        if self.shared.answer.swap(false, SeqCst) {
            out.sender.update(false, &mut out.wire);
        }
        f(&mut out.sender, &mut out.wire);
        out.flush(&self.shared.tcp)
    }

    /// Say that nothing more comes. The other half can go on. Without it this happens when both halves are gone.
    pub fn close(&self) {
        self.shared.out().end(&self.shared.tcp, Alert::CLOSE_NOTIFY);
    }

    /// Go on to a new key; `ask`: and have the other side do the same. It also happens by itself, long before a key is worn out.
    pub fn update_key(&self, ask: bool) -> io::Result<()> {
        self.send(|s, wire| s.update(ask, wire))
    }
}

/// Every call goes out at once: put a `BufWriter` before many small ones. After an error, a timeout too, the direction is dead.
impl Write for Writer {
    fn write(&mut self, d: &[u8]) -> io::Result<usize> {
        let d = &d[..d.len().min(MOST)];
        if !d.is_empty() {
            self.send(|s, wire| s.data(d, wire))?;
        }
        Ok(d.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Read for Stream {
    fn read(&mut self, o: &mut [u8]) -> io::Result<usize> {
        self.reader.read(o)
    }
}

impl Write for Stream {
    fn write(&mut self, d: &[u8]) -> io::Result<usize> {
        self.writer.write(d)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
