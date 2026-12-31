//! The part of HTTP/1.1 a small server needs. [`serve`] is a whole one: GET with one byte range, POST with a content length, connections
//! kept open, a thread per connection. A program that does more with a connection (long answers, [`ws`]) reads and writes it with
//! [`read_head`], [`read_body`] and [`begin`]. No TLS and no authentication: it is meant for the loopback address, or for a network whose
//! users may see everything that is served. The paths are the program's: nothing here touches the file system.
mod head;
pub mod types;
pub mod ws;

pub use head::{begin, pairs, read_body, read_head};
pub use types::{Answer, Head, Refusal, Request, Rules};

use std::io::{self, BufReader, Error, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::time::Duration;

const IDLE: Duration = Duration::from_secs(120);

/// A listener on `host`: `port`, or with 0 the first free one of the hundred from `first` on.
pub fn listen(host: &str, port: u16, first: u16) -> io::Result<TcpListener> {
    let named = |e: Error, what: String| Error::new(e.kind(), format!("{host}, {what}: {e}"));
    if port != 0 {
        return TcpListener::bind((host, port)).map_err(|e| named(e, format!("port {port}")));
    }
    (first..first.saturating_add(100)).find_map(|p| TcpListener::bind((host, p)).ok()).map_or_else(|| TcpListener::bind((host, 0)).map_err(|e| named(e, "no free port".into())), Ok)
}

/// Answer until the program ends.
pub fn serve<S: Send + Sync + 'static>(l: &TcpListener, site: &Arc<S>, rules: Rules, answer: for<'a> fn(&'a S, &Request) -> Answer<'a>) {
    for s in l.incoming().flatten() {
        let site = site.clone();
        std::thread::spawn(move || {
            // a client that goes away in the middle of an answer is no error
            let _ = connection(s, &*site, rules, answer);
        });
    }
}

fn connection<S>(s: TcpStream, site: &S, rules: Rules, answer: for<'a> fn(&'a S, &Request) -> Answer<'a>) -> io::Result<()> {
    s.set_read_timeout(Some(IDLE))?;
    s.set_nodelay(true)?;
    let mut r = BufReader::new(s);
    while let Some(h) = read_head(&mut r)? {
        let head_only = h.method == "HEAD";
        match accept(&h, &rules) {
            Ok(len) => {
                let body = read_body(&mut r, &h, len)?;
                let closes = h.closes();
                let q = Request { post: h.method == "POST", range: range(h.header("range")), path: h.path, query: h.query, body };
                send(r.get_mut(), &answer(site, &q), head_only)?;
                if closes {
                    break;
                }
            }
            // what follows may be the body of the refused request: let it come for a moment, so that the client reads why, then close
            Err(e) => {
                let w = r.get_mut();
                send(w, &fail(e.0, &e.1), head_only)?;
                w.shutdown(std::net::Shutdown::Write)?;
                w.set_read_timeout(Some(Duration::from_secs(2)))?;
                io::copy(&mut r.take(16 << 20), &mut io::sink())?;
                break;
            }
        }
    }
    Ok(())
}

/// The length of its body, or why it is refused.
fn accept(h: &Head, rules: &Rules) -> Result<u64, Refusal> {
    if h.path.is_empty() {
        return Err(Refusal(400, "not a request".into()));
    }
    if !(matches!(h.method.as_str(), "GET" | "HEAD") || h.method == "POST" && rules.body_max > 0) {
        return Err(Refusal(405, format!("only GET{}", if rules.body_max > 0 { " and POST" } else { "" })));
    }
    let host = h.header("host");
    let name = if host.ends_with(']') { host } else { host.rsplit_once(':').map_or(host, |x| x.0) };
    if !rules.any_host && !matches!(name, "localhost" | "127.0.0.1" | "[::1]") {
        return Err(Refusal(400, format!("host {host}: only localhost is answered")));
    }
    h.body_len(rules.body_max)
}

/// `bytes=a-b` or `bytes=a-`: first byte, last byte
fn range(r: &str) -> Option<(u64, Option<u64>)> {
    let (a, b) = r.strip_prefix("bytes=")?.split_once('-')?;
    Some((a.parse().ok()?, if b.is_empty() { None } else { Some(b.parse().ok()?) }))
}

/// A plain text answer that says why there is no other.
pub fn fail(status: u16, why: &str) -> Answer<'static> {
    Answer { status, mime: "text/plain; charset=utf-8", head: String::new(), body: why.as_bytes().to_vec().into() }
}

fn send(w: &mut TcpStream, a: &Answer, head_only: bool) -> io::Result<()> {
    begin(w, a.status, a.mime, Some(a.body.len() as u64), &format!("Cache-Control: no-store\r\n{}", a.head))?;
    if head_only { Ok(()) } else { w.write_all(&a.body) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests() {
        let h = |first: &str, host: &str, more: &str| read_head(&mut format!("{first} HTTP/1.1\r\nHost: {host}\r\n{more}\r\n").as_bytes()).unwrap().unwrap();
        let (get, both) = (Rules::default(), Rules { any_host: false, body_max: 100 });
        let q = h("GET /api/a+b?table=grid%2FA+b&b=0", "localhost:8642", "Range: bytes=5-9\r\n");
        assert_eq!((q.path.as_str(), q.query["table"].as_str(), range(q.header("range")), q.range(8)), ("/api/a+b", "grid/A b", Some((5, Some(9))), Some((5, 8))));
        let status = |h: Head, r: &Rules| accept(&h, r).map_err(|e| e.0);
        assert_eq!(status(h("GET /", "evil.example", ""), &get), Err(400));
        assert_eq!(status(h("GET /", "evil.example", ""), &Rules { any_host: true, ..get }), Ok(0));
        assert_eq!(status(h("POST /", "localhost", "Content-Length: 7\r\n"), &get), Err(405));
        assert_eq!(status(h("POST /", "[::1]:80", "Content-Length: 7\r\n"), &both), Ok(7));
        assert_eq!(status(h("POST /", "localhost", "Content-Length: 101\r\n"), &both), Err(413));
        assert_eq!(status(h("POST /", "localhost", "Transfer-Encoding: chunked\r\n"), &both), Err(411));
    }

    #[test]
    fn a_kept_connection_answers_get_and_post() {
        let l = listen("127.0.0.1", 0, 18_642).unwrap();
        let at = l.local_addr().unwrap();
        std::thread::spawn(move || serve(&l, &Arc::new("site".to_string()), Rules { any_host: false, body_max: 100 }, |s, q| Answer { status: 200, mime: "text/plain", head: String::new(), body: if q.body.is_empty() { s.as_bytes().into() } else { q.body.clone().into() } }));
        let mut c = TcpStream::connect(at).unwrap();
        c.write_all(b"POST / HTTP/1.1\r\nHost: localhost\r\nContent-Length: 4\r\n\r\nbodyGET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").unwrap();
        let mut t = String::new();
        c.read_to_string(&mut t).unwrap();
        assert_eq!(t.matches("200 OK").count(), 2);
        assert!(t.contains("\r\n\r\nbodyHTTP/1.1") && t.ends_with("\r\n\r\nsite"));
    }
}
