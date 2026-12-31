//! The data of the server; `lib.rs` holds the functions over them.
use std::borrow::Cow;
use std::collections::BTreeMap;

/// What a server accepts, whatever its paths mean.
#[derive(Clone, Copy, Debug, Default)]
pub struct Rules {
    /// answer whatever host name the request gives. Off: only `localhost` / `127.0.0.1` / `[::1]`, so that another site's page cannot reach
    /// a server on this computer through a name that points here
    pub any_host: bool,
    /// the longest POST body; 0: no POST
    pub body_max: u64,
}

/// A request up to its body; path and query are decoded, the names of the headers in small letters.
#[derive(Clone, Debug, Default)]
pub struct Head {
    pub method: String,
    pub path: String,
    pub query: BTreeMap<String, String>,
    pub headers: BTreeMap<String, String>,
}

/// A request: the path and its query, decoded; the range asked for; the body of a POST.
#[derive(Clone, Debug, Default)]
pub struct Request {
    /// a POST (else GET or HEAD): a server whose POSTs change things refuses them as GETs
    pub post: bool,
    pub path: String,
    pub query: BTreeMap<String, String>,
    pub range: Option<(u64, Option<u64>)>,
    pub body: Vec<u8>,
}

/// An answer; its body may lie in what is served.
#[derive(Clone, Debug)]
pub struct Answer<'a> {
    pub status: u16,
    pub mime: &'static str,
    /// further header lines, each closed by CRLF
    pub head: String,
    pub body: Cow<'a, [u8]>,
}

/// A request that is refused: the status and why.
#[derive(Clone, Debug, PartialEq)]
pub struct Refusal(pub u16, pub String);
