//! Requests as they come over the wire, and the heads of answers.
use crate::types::{Head, Refusal};
use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::net::TcpStream;

/// longest request line and headers
const HEAD_MAX: u64 = 1 << 20;

impl Head {
    /// Empty when it is not there.
    pub fn header(&self, k: &str) -> &str {
        self.headers.get(k).map_or("", String::as_str)
    }

    /// `Authorization: Bearer ..`, or `token` in the query (a browser can not set headers on a WebSocket).
    pub fn token(&self) -> &str {
        self.header("authorization").strip_prefix("Bearer ").or(self.query.get("token").map(String::as_str)).unwrap_or("")
    }

    /// No page of another site is behind it.
    pub fn same_site(&self) -> bool {
        let o = self.header("origin");
        o.is_empty() || o.split_once("://").is_some_and(|(_, h)| h.eq_ignore_ascii_case(self.header("host")))
    }

    pub fn wants_websocket(&self) -> bool {
        self.header("upgrade").eq_ignore_ascii_case("websocket")
    }

    pub fn closes(&self) -> bool {
        self.header("connection").eq_ignore_ascii_case("close")
    }

    /// The range asked for (`a-b`, `a-`, `-n`) of something of `size` bytes: first byte, end. None: no range, or none that is there.
    pub fn range(&self, size: u64) -> Option<(u64, u64)> {
        let (a, b) = self.header("range").strip_prefix("bytes=")?.split_once('-')?;
        let (from, to) = match (a.parse::<u64>(), b.parse::<u64>()) {
            (Ok(a), Ok(b)) => (a, b.saturating_add(1).min(size)),
            (Ok(a), _) if b.is_empty() => (a, size),
            (_, Ok(n)) if a.is_empty() => (size.saturating_sub(n), size),
            _ => return None,
        };
        (from < to).then_some((from, to))
    }

    /// Length of the body that follows, if it may be that long.
    pub fn body_len(&self, max: u64) -> Result<u64, Refusal> {
        if self.headers.contains_key("transfer-encoding") {
            return Err(Refusal(411, "a body needs a content-length".into()));
        }
        match self.headers.get("content-length").map(|n| n.parse::<u64>()) {
            Some(Err(_)) => Err(Refusal(400, "bad content-length".into())),
            Some(Ok(n)) if n > max => Err(Refusal(413, format!("a body of {n} bytes: at most {max}"))),
            Some(Ok(n)) => Ok(n),
            None => Ok(0),
        }
    }
}

/// The next request, up to its body; None: the client is done. One that is no request has an empty path.
pub fn read_head(r: &mut impl BufRead) -> io::Result<Option<Head>> {
    let (mut lines, mut r) = (Vec::new(), r.take(HEAD_MAX));
    loop {
        let mut l = String::new();
        if r.read_line(&mut l)? == 0 {
            return if lines.is_empty() && r.limit() > 0 { Ok(None) } else { Err(ErrorKind::InvalidData.into()) };
        }
        match l.trim_end() {
            "" if lines.is_empty() => {}
            "" => break,
            l => lines.push(l.to_string()),
        }
    }
    let mut first = lines[0].split(' ');
    let (method, target) = (first.next().unwrap_or("").to_string(), first.next().unwrap_or(""));
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let headers = lines[1..].iter().filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string())).collect();
    Ok(Some(Head { method, path: decode(path, false), query: pairs(query), headers }))
}

pub fn read_body(r: &mut BufReader<TcpStream>, h: &Head, len: u64) -> io::Result<Vec<u8>> {
    if len > 0 && h.header("expect").eq_ignore_ascii_case("100-continue") {
        r.get_mut().write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
    }
    let mut b = Vec::new();
    if r.take(len).read_to_end(&mut b)? as u64 != len {
        return Err(ErrorKind::UnexpectedEof.into());
    }
    Ok(b)
}

/// The head of an answer; `more`: further lines, each closed by CRLF. `len` None: the body ends with the connection.
pub fn begin(w: &mut impl Write, status: u16, mime: &str, len: Option<u64>, more: &str) -> io::Result<()> {
    let len = len.map_or("Connection: close".into(), |n| format!("Content-Length: {n}"));
    w.write_all(format!("HTTP/1.1 {status} {}\r\nContent-Type: {mime}\r\n{len}\r\nX-Content-Type-Options: nosniff\r\n{more}\r\n", word(status)).as_bytes())
}

fn word(status: u16) -> &'static str {
    match status {
        200 => "OK",
        206 => "Partial Content",
        302 => "Found",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        411 => "Length Required",
        413 => "Content Too Large",
        416 => "Range Not Satisfiable",
        502 => "Bad Gateway",
        504 => "Gateway Timeout",
        _ => "Error",
    }
}

/// `a=1&b=2`, URL-encoded: a query, or the body of a form
pub fn pairs(q: &str) -> BTreeMap<String, String> {
    q.split('&').filter(|x| !x.is_empty()).map(|x| x.split_once('=').unwrap_or((x, ""))).map(|(k, v)| (decode(k, true), decode(v, true))).collect()
}

/// `form`: a `+` is a space
pub(crate) fn decode(s: &str, form: bool) -> String {
    let (b, mut out, mut i) = (s.as_bytes(), Vec::with_capacity(s.len()), 0);
    while i < b.len() {
        let hex = (b[i] == b'%').then(|| s.get(i + 1..i + 3)).flatten().and_then(|h| u8::from_str_radix(h, 16).ok());
        out.push(hex.unwrap_or(if form && b[i] == b'+' { b' ' } else { b[i] }));
        i += if hex.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}
