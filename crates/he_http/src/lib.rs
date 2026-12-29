//! The part of HTTP/1.1 a small server needs: GET with one byte range, POST with a content length, connections kept open, a thread per
//! connection. No TLS and no authentication: it is meant for the loopback address, or for a network whose users may see everything
//! that is served. The paths are the program's: nothing here touches the file system.
pub mod types;

pub use types::{Answer, Refusal, Request, Rules};

use anyhow::{Context, Result};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::time::Duration;

/// longest request line and headers
const HEAD_MAX: u64 = 1 << 20;
const IDLE: Duration = Duration::from_secs(120);

/// A listener on `host`: `port`, or with 0 the first free one of the hundred from `first` on.
pub fn listen(host: &str, port: u16, first: u16) -> Result<TcpListener> {
    if port != 0 {
        return TcpListener::bind((host, port)).with_context(|| format!("{host}, port {port}"));
    }
    (first..first.saturating_add(100)).find_map(|p| TcpListener::bind((host, p)).ok()).map_or_else(|| TcpListener::bind((host, 0)).with_context(|| format!("{host}: no free port")), Ok)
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

fn connection<S>(s: TcpStream, site: &S, rules: Rules, answer: for<'a> fn(&'a S, &Request) -> Answer<'a>) -> Result<()> {
    s.set_read_timeout(Some(IDLE))?;
    s.set_nodelay(true)?;
    let (mut r, mut w) = (BufReader::new(s.try_clone()?), s);
    loop {
        let mut lines = Vec::new();
        let mut head = (&mut r).take(HEAD_MAX);
        loop {
            let mut l = String::new();
            if head.read_line(&mut l)? == 0 {
                return Ok(());
            }
            if l.trim_end().is_empty() {
                break;
            }
            lines.push(l.trim_end().to_string());
        }
        let Some(first) = lines.first() else { continue };
        let headers: BTreeMap<String, &str> = lines[1..].iter().filter_map(|l| l.split_once(':')).map(|(k, v)| (k.to_ascii_lowercase(), v.trim())).collect();
        let head_only = first.starts_with("HEAD ");
        match parse(first, &headers, &rules) {
            Ok((mut q, len)) => {
                q.body = vec![0; len];
                r.read_exact(&mut q.body)?;
                send(&mut w, &answer(site, &q), head_only)?;
            }
            // what follows may be the body of the refused request: let it come for a moment, so that the client reads why, then close
            Err(e) => {
                send(&mut w, &fail(e.0, &e.1), head_only)?;
                w.shutdown(std::net::Shutdown::Write)?;
                w.set_read_timeout(Some(Duration::from_secs(2)))?;
                std::io::copy(&mut r.take(16 << 20), &mut std::io::sink())?;
                return Ok(());
            }
        }
        if headers.get("connection").is_some_and(|c| c.eq_ignore_ascii_case("close")) {
            return Ok(());
        }
    }
}

/// The request without its body, and the length of that.
fn parse(first: &str, headers: &BTreeMap<String, &str>, rules: &Rules) -> std::result::Result<(Request, usize), Refusal> {
    let no = |status, why: String| Err(Refusal(status, why));
    let mut p = first.split(' ');
    let (method, Some(target)) = (p.next().unwrap_or(""), p.next()) else { return no(400, "not a request".into()) };
    if !(matches!(method, "GET" | "HEAD") || method == "POST" && rules.body_max > 0) {
        return no(405, format!("only GET{}", if rules.body_max > 0 { " and POST" } else { "" }));
    }
    let host = headers.get("host").copied().unwrap_or("");
    let name = if host.ends_with(']') { host } else { host.rsplit_once(':').map_or(host, |x| x.0) };
    if !rules.any_host && !matches!(name, "localhost" | "127.0.0.1" | "[::1]") {
        return no(400, format!("host {host}: only localhost is answered"));
    }
    if headers.contains_key("transfer-encoding") {
        return no(411, "a body needs a content-length".into());
    }
    let len = match headers.get("content-length").map(|n| n.parse::<u64>()) {
        Some(Err(_)) => return no(400, "bad content-length".into()),
        Some(Ok(n)) if n > rules.body_max => return no(413, format!("a body of {n} bytes: at most {}", rules.body_max)),
        n => n.map_or(0, |n| n.unwrap_or(0)) as usize,
    };
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    Ok((Request { post: method == "POST", path: decode(path), query: pairs(query), range: headers.get("range").and_then(|r| range(r)), body: Vec::new() }, len))
}

/// `bytes=a-b` or `bytes=a-`: first byte, last byte
fn range(r: &str) -> Option<(u64, Option<u64>)> {
    let (a, b) = r.strip_prefix("bytes=")?.split_once('-')?;
    Some((a.parse().ok()?, if b.is_empty() { None } else { Some(b.parse().ok()?) }))
}

/// `a=1&b=2`, URL-encoded: a query, or the body of a form
pub fn pairs(q: &str) -> BTreeMap<String, String> {
    q.split('&').filter(|x| !x.is_empty()).map(|x| x.split_once('=').unwrap_or((x, ""))).map(|(k, v)| (decode(k), decode(v))).collect()
}

fn decode(s: &str) -> String {
    let (b, mut out, mut i) = (s.as_bytes(), Vec::with_capacity(s.len()), 0);
    while i < b.len() {
        let hex = (b[i] == b'%').then(|| s.get(i + 1..i + 3)).flatten().and_then(|h| u8::from_str_radix(h, 16).ok());
        out.push(hex.unwrap_or(if b[i] == b'+' { b' ' } else { b[i] }));
        i += if hex.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A plain text answer that says why there is no other.
pub fn fail(status: u16, why: &str) -> Answer<'static> {
    Answer { status, mime: "text/plain; charset=utf-8", head: String::new(), body: why.as_bytes().to_vec().into() }
}

fn send(w: &mut TcpStream, a: &Answer, head_only: bool) -> Result<()> {
    let word = match a.status {
        200 => "OK",
        206 => "Partial Content",
        400 => "Bad Request",
        404 => "Not Found",
        403 => "Forbidden",
        405 => "Method Not Allowed",
        411 => "Length Required",
        413 => "Content Too Large",
        416 => "Range Not Satisfiable",
        _ => "Error",
    };
    let head = format!("HTTP/1.1 {} {word}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n{}\r\n", a.status, a.mime, a.body.len(), a.head);
    w.write_all(head.as_bytes())?;
    if !head_only {
        w.write_all(&a.body)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests() {
        let h = |host: &'static str, more: &[(&str, &'static str)]| -> BTreeMap<String, &str> { [("host", host)].iter().chain(more).map(|(k, v)| (k.to_string(), *v)).collect() };
        let (get, both) = (Rules::default(), Rules { any_host: false, body_max: 100 });
        let (q, _) = parse("GET /api/drive?table=grid%2FA+b&b=0 HTTP/1.1", &h("localhost:8642", &[("range", "bytes=5-9")]), &get).unwrap();
        assert_eq!((q.path.as_str(), q.query["table"].as_str(), q.range), ("/api/drive", "grid/A b", Some((5, Some(9)))));
        assert_eq!(parse("GET / HTTP/1.1", &h("evil.example", &[]), &get).unwrap_err().0, 400);
        assert!(parse("GET / HTTP/1.1", &h("evil.example", &[]), &Rules { any_host: true, ..get }).is_ok());
        assert_eq!(parse("POST / HTTP/1.1", &h("localhost", &[("content-length", "7")]), &get).unwrap_err().0, 405);
        assert_eq!(parse("POST / HTTP/1.1", &h("[::1]:80", &[("content-length", "7")]), &both).unwrap().1, 7);
        assert_eq!(parse("POST / HTTP/1.1", &h("localhost", &[("content-length", "101")]), &both).unwrap_err().0, 413);
        assert_eq!(parse("POST / HTTP/1.1", &h("localhost", &[("transfer-encoding", "chunked")]), &both).unwrap_err().0, 411);
        assert_eq!(decode("100%"), "100%");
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
