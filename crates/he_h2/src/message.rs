//! Field sections as requests and answers (RFC 9113, 8; RFC 8441; RFC 9218, 4).
use crate::types::{Ask, Call, Fields, Priority};
use std::collections::btree_map::Entry;

/// A character of a token, without capitals.
fn is_token(c: u8) -> bool {
    matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' | b'-' | b'.' | b'^' | b'_' | b'`' | b'|' | b'~')
}

/// Whether a field may be there at all: its characters, and nothing that belongs to a connection of HTTP/1.1.
pub fn is_field(name: &[u8], value: &[u8]) -> bool {
    let blank = |c: Option<&u8>| matches!(c, Some(b' ' | b'\t'));
    !name.is_empty()
        && name.iter().all(|&c| is_token(c))
        && !value.iter().any(|c| matches!(c, 0 | b'\r' | b'\n'))
        && !blank(value.first())
        && !blank(value.last())
        && !matches!(name, b"connection" | b"proxy-connection" | b"keep-alive" | b"transfer-encoding" | b"upgrade")
}

/// The request of a field section, and the length its body must have; None: malformed.
pub fn ask(fields: &[(Vec<u8>, Vec<u8>)], websocket: bool) -> Option<(Ask, Option<u64>)> {
    let mut pseudo: [Option<&str>; 5] = [None; 5];
    let mut a = Ask::default();
    let h = &mut a.head.headers;
    let mut regular = false;
    for (name, value) in fields {
        if name.first() == Some(&b':') {
            let i = [&b":method"[..], b":scheme", b":authority", b":path", b":protocol"].iter().position(|n| n == name)?;
            // visible characters only: none of them may hold a blank
            let v = std::str::from_utf8(value).ok().filter(|v| v.bytes().all(|c| c > 32 && c != 127))?;
            if regular || pseudo[i].replace(v).is_some() {
                return None;
            }
            continue;
        }
        regular = true;
        if !is_field(name, value) || name == b"te" && value != b"trailers" {
            return None;
        }
        let v = String::from_utf8_lossy(value);
        match h.entry(String::from_utf8_lossy(name).into_owned()) {
            Entry::Vacant(e) => {
                e.insert(v.into_owned());
            }
            Entry::Occupied(mut e) => {
                let by = if name == b"cookie" { "; " } else { ", " };
                *e.get_mut() += by;
                *e.get_mut() += &v;
            }
        }
    }
    let [method, scheme, authority, path, protocol] = pseudo;
    let method = method.filter(|m| !m.is_empty() && m.bytes().all(|c| is_token(c.to_ascii_lowercase())))?;
    if let Some(at) = authority {
        if at.contains('@') || h.get("host").is_some_and(|x| !same_host(x, at, scheme)) {
            return None;
        }
        h.insert("host".into(), at.into());
    }
    if method == "CONNECT" && protocol.is_none() {
        a.head.method = method.into();
        return (scheme.is_none() && path.is_none() && authority.is_some_and(|x| !x.is_empty())).then_some((a, None));
    }
    scheme.filter(|s| !s.is_empty())?;
    let path = path.filter(|p| p.starts_with('/') || method == "OPTIONS" && *p == "*")?;
    if let Some(p) = protocol {
        if method != "CONNECT" || !websocket || p.is_empty() || authority.is_none() {
            return None;
        }
        h.insert("upgrade".into(), p.into());
        a.tunnel = true;
    }
    let length = match h.get("content-length") {
        Some(n) if !a.tunnel => Some(n.parse().ok().filter(|_| n.bytes().all(|c| c.is_ascii_digit()))?),
        _ => None,
    };
    // the target is taken apart where that of HTTP/1.1 is
    let line = he_http::read_head(&mut format!("{method} {path} \r\n\r\n").as_bytes()).ok()??;
    a.head = he_http::Head { headers: std::mem::take(&mut a.head.headers), ..line };
    Some((a, length))
}

fn same_host(a: &str, b: &str, scheme: Option<&str>) -> bool {
    let port = if scheme == Some("https") { ":443" } else { ":80" };
    let bare = |x: &str| x.strip_suffix(port).unwrap_or(x).to_ascii_lowercase();
    bare(a) == bare(b)
}

/// Status and fields of the field section of an answer, and the length its body must have; `bare`: to a HEAD. None: malformed.
pub fn answer(fields: &[(Vec<u8>, Vec<u8>)], bare: bool) -> Option<(u16, Fields, Option<u64>)> {
    let ((name, status), rest) = fields.split_first()?;
    if name != b":status" || status.len() != 3 || !status.iter().all(u8::is_ascii_digit) || !is_trailer(rest) {
        return None;
    }
    let status = status.iter().fold(0, |n, c| 10 * n + (c - b'0') as u16);
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    let headers: Fields = rest.iter().map(|(n, v)| (text(n), text(v))).collect();
    let length = length(&headers)?;
    let left = if bare || matches!(status, 204 | 304) { Some(0) } else { length };
    (100..1000).contains(&status).then_some((status, headers, left))
}

/// The content-length, if there is one; None: malformed.
fn length(headers: &Fields) -> Option<Option<u64>> {
    let mut all = headers.iter().filter(|h| h.0 == "content-length").map(|h| h.1.as_str());
    let Some(n) = all.next() else { return Some(None) };
    (n.bytes().all(|c| c.is_ascii_digit()) && all.all(|x| x == n)).then(|| n.parse().ok()).flatten().map(Some)
}

/// The fields of a request, and the length it promises for its body; None: it may not be sent.
pub fn call(c: Call) -> Option<(Fields, Option<u64>)> {
    let visible = |s: &str| s.bytes().all(|c| c > 32 && c != 127);
    let good = !c.method.is_empty()
        && c.method.bytes().all(|b| is_token(b.to_ascii_lowercase()))
        && c.method != "CONNECT"
        && !c.scheme.is_empty()
        && (c.path.starts_with('/') || c.method == "OPTIONS" && c.path == "*")
        && !c.authority.contains('@')
        && [c.scheme, c.path, c.authority].into_iter().all(visible)
        && c.headers.iter().all(|(n, v)| is_field(n.as_bytes(), v.as_bytes()));
    if !good {
        return None;
    }
    let pseudo = [(":method", c.method), (":scheme", c.scheme), (":authority", c.authority), (":path", c.path)];
    let all = pseudo.iter().filter(|p| !p.1.is_empty()).chain(c.headers);
    let fields: Fields = all.map(|(n, v)| (n.to_string(), v.to_string())).collect();
    let length = length(&fields)?;
    Some((fields, length))
}

/// A trailer section holds no pseudo-header fields.
pub fn is_trailer(fields: &[(Vec<u8>, Vec<u8>)]) -> bool {
    fields.iter().all(|(n, v)| is_field(n, v))
}

/// The members `u` and `i` of a priority field over `p`; what is unknown or out of range counts as not there.
pub fn priority(field: &str, mut p: Priority) -> Priority {
    for m in field.split(',') {
        let m = m.split(';').next().unwrap_or("").trim_matches([' ', '\t']);
        match m.split_once('=').unwrap_or((m, "?1")) {
            ("u", v) => p.urgency = v.parse().ok().filter(|u| *u < 8).unwrap_or(p.urgency),
            ("i", "?1") => p.incremental = true,
            ("i", "?0") => p.incremental = false,
            _ => {}
        }
    }
    p
}

/// What a client means that sends a priority but leaves out its members.
pub const NAMED: Priority = Priority { urgency: 3, incremental: false };
/// For a client that says nothing at all, now or ever: its answers share the connection.
pub const SILENT: Priority = Priority { urgency: 3, incremental: true };
