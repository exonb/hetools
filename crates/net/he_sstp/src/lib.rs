//! A network card for a program, without a driver: Windows has a client for VPNs built in (SSTP, over TLS and TCP), and it also calls a
//! server on the same computer. This is that server. What the system sends to the addresses that are routed there, [`Link::read`]
//! gives; what is handed to [`Link::write`] comes in at the card.
//!
//! One user with a password (PAP inside TLS), one address for the client, IPv4 only. The client has to trust the certificate: it looks
//! for it among the trusted roots of the computer. No name servers are handed out, and routes are the business of the client.
//!
//! Written from the documents of the protocols: MS-SSTP, RFC 1661 (PPP), RFC 1334 (PAP), RFC 1332 (IPCP).
mod call;

use call::{Call, Step};
use he_tls::{Reader, Server, Stream, Writer};
use std::io::{self, BufReader, ErrorKind, Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The largest packet that fits, whatever the client says.
pub const MOST: usize = 4000;
const PATIENCE: Duration = Duration::from_secs(30);
const HEAD: usize = 8192;

pub struct Door {
    /// the first certificate is the one of the server
    pub server: Arc<Server>,
    pub user: String,
    pub password: String,
}

/// A client that has been let in. Reading and writing need not wait for each other.
pub struct Link {
    read: Mutex<(BufReader<Reader>, Call)>,
    write: Writer,
    tcp: TcpStream,
}

fn bad(why: &str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, why)
}

/// One packet: version 1.0, whether it is one of control, 12 bits of length with these 4 bytes.
fn packet(r: &mut impl Read) -> io::Result<(bool, Vec<u8>)> {
    let mut h = [0; 4];
    r.read_exact(&mut h)?;
    let n = (u16::from_be_bytes([h[2], h[3]]) & 0xfff) as usize;
    if h[0] != 0x10 || n < 4 {
        return Err(bad("not SSTP 1.0"));
    }
    let mut b = vec![0; n - 4];
    r.read_exact(&mut b)?;
    Ok((h[1] & 1 == 1, b))
}

/// The client begins like a web browser, with a body that never ends.
fn greeting(r: &mut impl Read, w: &Writer) -> io::Result<()> {
    let mut h = Vec::new();
    while !h.ends_with(b"\r\n\r\n") {
        let mut b = [0];
        r.read_exact(&mut b)?;
        h.push(b[0]);
        if h.len() > HEAD {
            return Err(bad("not a client for SSTP"));
        }
    }
    if !h.starts_with(b"SSTP_DUPLEX_POST /sra_{BA195980-CD49-458b-9E23-C84EE0ADCD75}/ HTTP/1.1\r\n") {
        let _ = w.clone().write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
        return Err(bad("not a client for SSTP"));
    }
    w.clone().write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 18446744073709551615\r\nServer: he_sstp\r\n\r\n")
}

impl Link {
    /// Let the client at `tcp` in and give it the address `client`; `here`: ours, as it is told. Returns when packets can go to and fro.
    pub fn accept(tcp: TcpStream, door: &Door, client: Ipv4Addr, here: Ipv4Addr) -> io::Result<Link> {
        tcp.set_nodelay(true)?;
        tcp.set_read_timeout(Some(PATIENCE))?;
        let end = tcp.try_clone()?;
        let (r, w) = Stream::accept(tcp, &door.server)?.split();
        let mut r = BufReader::with_capacity(64 << 10, r);
        greeting(&mut r, &w)?;
        let mut c = Call::new(&door.user, &door.password, door.server.identity.fingerprint(), client, here);
        while !c.is_up() {
            let (control, b) = packet(&mut r)?;
            // (what the client wants to send already is lost, as on any network)
            if let Step::Say(all) = c.take(control, &b).map_err(|e| bad(&e))? {
                all.iter().try_for_each(|m| w.clone().write_all(m))?;
            }
        }
        end.set_read_timeout(None)?;
        Ok(Link { read: Mutex::new((r, c)), write: w, tcp: end })
    }

    /// The next packet that the system sends; an error: the client is gone.
    pub fn read(&self, out: &mut [u8]) -> io::Result<usize> {
        let mut g = self.read.lock().unwrap_or_else(|e| e.into_inner());
        let (r, c) = &mut *g;
        loop {
            let (control, b) = packet(r)?;
            match c.take(control, &b).map_err(|e| bad(&e))? {
                Step::Say(all) => all.iter().try_for_each(|m| self.write.clone().write_all(m))?,
                Step::Packet(at) if b.len() - at <= out.len() => {
                    out[..b.len() - at].copy_from_slice(&b[at..]);
                    return Ok(b.len() - at);
                }
                Step::Packet(_) => {}
            }
        }
    }

    /// An IPv4 packet for this computer. One that is too large is refused.
    pub fn write(&self, p: &[u8]) -> io::Result<()> {
        if p.len() > MOST {
            return Err(ErrorKind::InvalidInput.into());
        }
        self.write.clone().write_all(&call::data(call::IP, p))
    }

    /// End it, from any thread.
    pub fn close(&self) {
        let _ = self.tcp.shutdown(Shutdown::Both);
    }
}

#[cfg(test)]
mod tests;
