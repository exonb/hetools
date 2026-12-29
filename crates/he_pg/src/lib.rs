//! A PostgreSQL client for programs that talk to their own database: synchronous, over plain TCP (no TLS: a LAN or the local
//! host), protocol v3. Parameters go as text and the server converts them to the types it infers (write `$1::float8` where it
//! cannot); results come back as text and `FromSql` reads them. Logins by cleartext, MD5 or SCRAM-SHA-256 password. Queries,
//! transactions (rolled back when dropped uncommitted), the simple-query protocol for scripts, COPY in and out.
//!
//! ```no_run
//! let mut c = he_pg::Client::connect("host=10.0.0.8 user=me password=secret dbname=rnaseq").unwrap();
//! for r in c.query("select name, n from t where pid = $1", &[&"p1"]).unwrap() {
//!     let (name, n): (String, Option<i64>) = (r.get(0), r.get("n"));
//! }
//! ```
pub mod types;

pub use types::{ColIndex, Column, Error, FromSql, Result, Row, ToSql};

use std::io::{BufReader, BufWriter, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

/// Where and as whom to connect.
#[derive(Clone, Debug)]
pub struct Config {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub dbname: String,
    pub application_name: String,
    pub connect_timeout: Option<Duration>,
}

impl Default for Config {
    fn default() -> Self {
        Config { host: "localhost".into(), port: 5432, user: String::new(), password: String::new(), dbname: String::new(), application_name: String::new(), connect_timeout: None }
    }
}

impl Config {
    pub fn new() -> Self {
        Self::default()
    }
    /// libpq's `key=value` form (`host port user password dbname application_name connect_timeout`; values may be '-quoted)
    pub fn parse(s: &str) -> Result<Config> {
        let mut c = Config::new();
        let (mut it, mut kv) = (s.chars().peekable(), vec![]);
        loop {
            while it.next_if(|c| c.is_whitespace()).is_some() {}
            let k: String = std::iter::from_fn(|| it.next_if(|&c| c != '=' && !c.is_whitespace())).collect();
            if k.is_empty() {
                break;
            }
            while it.next_if(|c| c.is_whitespace()).is_some() {}
            if it.next() != Some('=') {
                return Err(Error::Protocol(format!("connection string: {k} without a value")));
            }
            while it.next_if(|c| c.is_whitespace()).is_some() {}
            let mut v = String::new();
            if it.next_if_eq(&'\'').is_some() {
                while let Some(ch) = it.next() {
                    match ch {
                        '\\' => v.extend(it.next()),
                        '\'' => break,
                        _ => v.push(ch),
                    }
                }
            } else {
                v.extend(std::iter::from_fn(|| it.next_if(|c| !c.is_whitespace())));
            }
            kv.push((k, v));
        }
        for (k, v) in kv {
            match k.as_str() {
                "host" | "hostaddr" => c.host = v,
                "port" => c.port = v.parse().map_err(|_| Error::Protocol(format!("port {v}")))?,
                "user" => c.user = v,
                "password" => c.password = v,
                "dbname" => c.dbname = v,
                "application_name" => c.application_name = v,
                "connect_timeout" => c.connect_timeout = v.parse().ok().map(Duration::from_secs),
                _ => {}
            }
        }
        Ok(c)
    }
    pub fn host(&mut self, v: &str) -> &mut Self {
        self.host = v.into();
        self
    }
    pub fn port(&mut self, v: u16) -> &mut Self {
        self.port = v;
        self
    }
    pub fn user(&mut self, v: &str) -> &mut Self {
        self.user = v.into();
        self
    }
    pub fn password(&mut self, v: impl Into<String>) -> &mut Self {
        self.password = v.into();
        self
    }
    pub fn dbname(&mut self, v: &str) -> &mut Self {
        self.dbname = v.into();
        self
    }
    pub fn application_name(&mut self, v: &str) -> &mut Self {
        self.application_name = v.into();
        self
    }
    pub fn connect_timeout(&mut self, v: Duration) -> &mut Self {
        self.connect_timeout = Some(v);
        self
    }
    pub fn connect(&self) -> Result<Client> {
        Client::open(self)
    }
}

/// A statement prepared on the server: its text and the columns it returns (it is sent again by text when run).
#[derive(Clone, Debug)]
pub struct Statement {
    sql: String,
    cols: Arc<Vec<Column>>,
}

impl Statement {
    pub fn columns(&self) -> &[Column] {
        &self.cols
    }
}

/// What can be run: SQL text or a prepared statement.
pub trait Sql {
    fn sql(&self) -> &str;
}
impl Sql for str {
    fn sql(&self) -> &str {
        self
    }
}
impl Sql for String {
    fn sql(&self) -> &str {
        self
    }
}
impl Sql for Statement {
    fn sql(&self) -> &str {
        &self.sql
    }
}

/// What a simple query (`simple_query`, any number of statements) answers, in order.
#[derive(Debug)]
pub enum SimpleQueryMessage {
    RowDescription(Arc<Vec<Column>>),
    Row(Row),
    /// rows affected or returned by one statement
    CommandComplete(u64),
}

type Param<'a> = &'a (dyn ToSql + Sync);

/// A connection.
pub struct Client {
    r: BufReader<TcpStream>,
    w: BufWriter<TcpStream>,
}

/// One message from the server: its type byte and body
type Msg = (u8, Vec<u8>);

fn put_str(b: &mut Vec<u8>, s: &str) {
    b.extend_from_slice(s.as_bytes());
    b.push(0);
}

/// a message: type byte, length, body
fn frame(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut m = Vec::with_capacity(body.len() + 5);
    m.push(tag);
    m.extend_from_slice(&(body.len() as u32 + 4).to_be_bytes());
    m.extend_from_slice(body);
    m
}

/// The fields of an ErrorResponse
fn db_error(b: &[u8]) -> Error {
    let (mut severity, mut code, mut message, mut detail, mut hint) = Default::default();
    for f in b.split(|&x| x == 0).filter(|f| !f.is_empty()) {
        let v = String::from_utf8_lossy(&f[1..]).into_owned();
        match f[0] {
            b'S' => severity = v,
            b'C' => code = v,
            b'M' => message = v,
            b'D' => detail = v,
            b'H' => hint = v,
            _ => {}
        }
    }
    Error::Db { severity, code, message, detail, hint }
}

/// A RowDescription body -> columns
fn columns(b: &[u8]) -> Result<Vec<Column>> {
    let mut c = Cur(b);
    let n = c.u16()?;
    (0..n)
        .map(|_| {
            let name = c.cstr()?;
            c.take(6)?; // table oid, column number
            let oid = c.u32()?;
            c.take(8)?; // size, modifier, format
            Ok(Column { name, oid })
        })
        .collect()
}

/// A DataRow body -> row
fn row(cols: &Arc<Vec<Column>>, b: Vec<u8>) -> Result<Row> {
    let mut c = Cur(&b);
    let n = c.u16()? as usize;
    let mut at = Vec::with_capacity(n);
    let mut p = 2u32;
    for _ in 0..n {
        let l = c.u32()? as i32;
        p += 4;
        if l < 0 {
            at.push(None);
        } else {
            c.take(l as usize)?;
            at.push(Some((p, p + l as u32)));
            p += l as u32;
        }
    }
    Ok(Row { cols: cols.clone(), buf: b, at })
}

/// rows of a CommandComplete tag (`INSERT 0 5`, `UPDATE 3`, `SELECT 2`; 0 when it has none)
fn tag_rows(b: &[u8]) -> u64 {
    String::from_utf8_lossy(b).trim_end_matches('\0').rsplit(' ').next().and_then(|x| x.parse().ok()).unwrap_or(0)
}

struct Cur<'a>(&'a [u8]);
impl<'a> Cur<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if self.0.len() < n {
            return Err(Error::Protocol("short message".into()));
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_be_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn cstr(&mut self) -> Result<String> {
        let i = self.0.iter().position(|&x| x == 0).ok_or_else(|| Error::Protocol("unterminated string".into()))?;
        let s = String::from_utf8_lossy(&self.0[..i]).into_owned();
        self.0 = &self.0[i + 1..];
        Ok(s)
    }
}

impl Client {
    /// Connect with a libpq connection string (`host=.. user=.. password=.. dbname=..`)
    pub fn connect(s: &str) -> Result<Client> {
        Config::parse(s)?.connect()
    }

    fn open(cfg: &Config) -> Result<Client> {
        let mut last = None;
        let mut sock = None;
        for a in (cfg.host.as_str(), cfg.port).to_socket_addrs()? {
            match cfg.connect_timeout.map_or_else(|| TcpStream::connect(a), |t| TcpStream::connect_timeout(&a, t)) {
                Ok(s) => {
                    sock = Some(s);
                    break;
                }
                Err(e) => last = Some(e),
            }
        }
        let s = sock.ok_or_else(|| Error::Io(last.unwrap_or_else(|| std::io::Error::other(format!("{}: no address", cfg.host)))))?;
        s.set_nodelay(true)?;
        let mut c = Client { r: BufReader::with_capacity(1 << 16, s.try_clone()?), w: BufWriter::with_capacity(1 << 16, s) };
        let mut b = 196608u32.to_be_bytes().to_vec();
        for (k, v) in [("user", &cfg.user), ("database", &cfg.dbname), ("application_name", &cfg.application_name), ("client_encoding", &"UTF8".to_string())] {
            if !v.is_empty() {
                put_str(&mut b, k);
                put_str(&mut b, v);
            }
        }
        b.push(0);
        let mut m = (b.len() as u32 + 4).to_be_bytes().to_vec();
        m.extend_from_slice(&b);
        c.w.write_all(&m)?;
        c.w.flush()?;
        c.login(cfg)?;
        Ok(c)
    }

    fn login(&mut self, cfg: &Config) -> Result<()> {
        let mut scram: Option<Scram> = None;
        loop {
            let (t, b) = self.read()?;
            match t {
                b'R' => {
                    let mut c = Cur(&b);
                    match c.u32()? {
                        0 => {}
                        3 => self.send(b'p', &[cfg.password.as_bytes(), &[0]].concat())?,
                        5 => {
                            let salt = c.take(4)?;
                            let inner = he_hash::md5_hex(format!("{}{}", cfg.password, cfg.user).as_bytes());
                            let outer = he_hash::md5_hex(&[inner.as_bytes(), salt].concat());
                            self.send(b'p', format!("md5{outer}\0").as_bytes())?;
                        }
                        10 => {
                            let mechs: Vec<String> = c.0.split(|&x| x == 0).filter(|x| !x.is_empty()).map(|x| String::from_utf8_lossy(x).into_owned()).collect();
                            if !mechs.iter().any(|m| m == "SCRAM-SHA-256") {
                                return Err(Error::Protocol(format!("the server asks for {mechs:?}; this client speaks SCRAM-SHA-256")));
                            }
                            let s = Scram::new();
                            let first = s.client_first();
                            let mut m = b"SCRAM-SHA-256\0".to_vec();
                            m.extend_from_slice(&(first.len() as u32).to_be_bytes());
                            m.extend_from_slice(first.as_bytes());
                            self.send(b'p', &m)?;
                            scram = Some(s);
                        }
                        11 => {
                            let s = scram.as_mut().ok_or_else(|| Error::Protocol("SASL continue before start".into()))?;
                            let fin = s.client_final(&cfg.password, std::str::from_utf8(c.0).unwrap_or(""))?;
                            self.send(b'p', fin.as_bytes())?;
                        }
                        12 => scram.as_ref().ok_or_else(|| Error::Protocol("SASL final before start".into()))?.verify(std::str::from_utf8(c.0).unwrap_or(""))?,
                        n => return Err(Error::Protocol(format!("login method {n} is not supported"))),
                    }
                }
                b'E' => return Err(db_error(&b)),
                b'K' => {}
                b'Z' => return Ok(()),
                _ => {}
            }
        }
    }

    fn send(&mut self, tag: u8, body: &[u8]) -> Result<()> {
        self.w.write_all(&frame(tag, body))?;
        self.w.flush()?;
        Ok(())
    }

    /// The next message, notices and parameter reports skipped
    fn read(&mut self) -> Result<Msg> {
        loop {
            let mut h = [0u8; 5];
            self.r.read_exact(&mut h)?;
            let n = u32::from_be_bytes(h[1..].try_into().unwrap()) as usize;
            let mut b = vec![0u8; n.saturating_sub(4)];
            self.r.read_exact(&mut b)?;
            if !matches!(h[0], b'N' | b'S' | b'A') {
                return Ok((h[0], b));
            }
        }
    }

    /// Read until ReadyForQuery; the first error seen is returned then
    fn sync_after(&mut self, err: Option<Error>) -> Result<()> {
        let mut err = err;
        loop {
            match self.read()? {
                (b'Z', _) => return err.map_or(Ok(()), Err),
                (b'E', b) => {
                    err.get_or_insert(db_error(&b));
                }
                _ => {}
            }
        }
    }

    /// Parse, bind, describe, execute and sync in one round trip; rows and the affected count
    fn run(&mut self, sql: &str, params: &[Param]) -> Result<(Vec<Row>, u64)> {
        let mut m = Vec::new();
        let mut b = vec![0u8];
        put_str(&mut b, sql);
        b.extend_from_slice(&0u16.to_be_bytes());
        m.extend(frame(b'P', &b));
        let mut b = vec![0u8, 0u8, 0, 0]; // portal "", statement "", no parameter format codes
        b.extend_from_slice(&(params.len() as u16).to_be_bytes());
        let mut v = Vec::new();
        for p in params {
            v.clear();
            if p.to_sql(&mut v) {
                b.extend_from_slice(&(v.len() as u32).to_be_bytes());
                b.extend_from_slice(&v);
            } else {
                b.extend_from_slice(&(-1i32).to_be_bytes());
            }
        }
        b.extend_from_slice(&0u16.to_be_bytes()); // results as text
        m.extend(frame(b'B', &b));
        m.extend(frame(b'D', b"P\0"));
        m.extend(frame(b'E', &[0, 0, 0, 0, 0]));
        m.extend(frame(b'S', &[]));
        self.w.write_all(&m)?;
        self.w.flush()?;
        let (mut rows, mut n, mut cols) = (vec![], 0, Arc::new(vec![]));
        loop {
            match self.read()? {
                (b'T', b) => cols = Arc::new(columns(&b)?),
                (b'D', b) => rows.push(row(&cols, b)?),
                (b'C', b) => n = tag_rows(&b),
                (b'E', b) => {
                    self.sync_after(Some(db_error(&b)))?;
                    unreachable!("sync_after returns the error")
                }
                (b'Z', _) => return Ok((rows, n)),
                _ => {}
            }
        }
    }

    pub fn prepare(&mut self, sql: &str) -> Result<Statement> {
        let mut b = vec![0u8];
        put_str(&mut b, sql);
        b.extend_from_slice(&0u16.to_be_bytes());
        let mut m = frame(b'P', &b);
        m.extend(frame(b'D', b"S\0"));
        m.extend(frame(b'S', &[]));
        self.w.write_all(&m)?;
        self.w.flush()?;
        let mut cols = vec![];
        loop {
            match self.read()? {
                (b'T', b) => cols = columns(&b)?,
                (b'E', b) => {
                    self.sync_after(Some(db_error(&b)))?;
                    unreachable!()
                }
                (b'Z', _) => return Ok(Statement { sql: sql.into(), cols: Arc::new(cols) }),
                _ => {}
            }
        }
    }

    pub fn transaction(&mut self) -> Result<Transaction<'_>> {
        self.batch_execute("BEGIN")?;
        Ok(Transaction { c: self, open: true })
    }

    pub fn build_transaction(&mut self) -> TransactionBuilder<'_> {
        TransactionBuilder { c: self, read_only: false }
    }
}

/// The calls of a connection, also inside a transaction.
pub trait GenericClient {
    fn client(&mut self) -> &mut Client;

    /// rows affected
    fn execute<Q: Sql + ?Sized>(&mut self, q: &Q, params: &[Param]) -> Result<u64> {
        self.client().run(q.sql(), params).map(|x| x.1)
    }
    fn query<Q: Sql + ?Sized>(&mut self, q: &Q, params: &[Param]) -> Result<Vec<Row>> {
        self.client().run(q.sql(), params).map(|x| x.0)
    }
    /// exactly one row
    fn query_one<Q: Sql + ?Sized>(&mut self, q: &Q, params: &[Param]) -> Result<Row> {
        let mut v = self.query(q, params)?;
        match v.len() {
            1 => Ok(v.pop().unwrap()),
            n => Err(Error::Protocol(format!("query_one: {n} rows"))),
        }
    }
    /// at most one row
    fn query_opt<Q: Sql + ?Sized>(&mut self, q: &Q, params: &[Param]) -> Result<Option<Row>> {
        let mut v = self.query(q, params)?;
        match v.len() {
            0 | 1 => Ok(v.pop()),
            n => Err(Error::Protocol(format!("query_opt: {n} rows"))),
        }
    }
    /// any number of statements without parameters, results dropped
    fn batch_execute(&mut self, sql: &str) -> Result<()> {
        self.simple_query(sql).map(|_| ())
    }
    /// any number of statements without parameters, their rows as text
    fn simple_query(&mut self, sql: &str) -> Result<Vec<SimpleQueryMessage>> {
        let c = self.client();
        let mut b = Vec::new();
        put_str(&mut b, sql);
        c.send(b'Q', &b)?;
        let (mut out, mut cols, mut err) = (vec![], Arc::new(vec![]), None);
        loop {
            match c.read()? {
                (b'T', b) => {
                    cols = Arc::new(columns(&b)?);
                    out.push(SimpleQueryMessage::RowDescription(cols.clone()));
                }
                (b'D', b) => out.push(SimpleQueryMessage::Row(row(&cols, b)?)),
                (b'C', b) => out.push(SimpleQueryMessage::CommandComplete(tag_rows(&b))),
                (b'E', b) => {
                    err.get_or_insert(db_error(&b));
                }
                (b'Z', _) => return err.map_or(Ok(out), Err),
                _ => {}
            }
        }
    }
    /// `COPY ... TO STDOUT`: all its data
    fn copy_out(&mut self, sql: &str) -> Result<std::io::Cursor<Vec<u8>>> {
        let c = self.client();
        let mut b = Vec::new();
        put_str(&mut b, sql);
        c.send(b'Q', &b)?;
        let (mut out, mut err) = (vec![], None);
        loop {
            match c.read()? {
                (b'd', b) => out.extend_from_slice(&b),
                (b'E', b) => {
                    err.get_or_insert(db_error(&b));
                }
                (b'Z', _) => return err.map_or(Ok(std::io::Cursor::new(out)), Err),
                _ => {}
            }
        }
    }
    /// `COPY ... FROM STDIN`: write the data, then `finish`
    fn copy_in(&mut self, sql: &str) -> Result<CopyIn<'_>> {
        let c = self.client();
        let mut b = Vec::new();
        put_str(&mut b, sql);
        c.send(b'Q', &b)?;
        loop {
            match c.read()? {
                (b'G', _) => return Ok(CopyIn { c, buf: Vec::with_capacity(1 << 16), done: false }),
                (b'E', b) => {
                    c.sync_after(Some(db_error(&b)))?;
                    unreachable!()
                }
                _ => {}
            }
        }
    }
}

impl GenericClient for Client {
    fn client(&mut self) -> &mut Client {
        self
    }
}

/// The calls of `GenericClient` as methods of the type itself, so that callers need not import the trait
macro_rules! calls {
    ($t:ty) => {
        impl $t {
            pub fn execute<Q: Sql + ?Sized>(&mut self, q: &Q, params: &[Param]) -> Result<u64> {
                GenericClient::execute(self, q, params)
            }
            pub fn query<Q: Sql + ?Sized>(&mut self, q: &Q, params: &[Param]) -> Result<Vec<Row>> {
                GenericClient::query(self, q, params)
            }
            pub fn query_one<Q: Sql + ?Sized>(&mut self, q: &Q, params: &[Param]) -> Result<Row> {
                GenericClient::query_one(self, q, params)
            }
            pub fn query_opt<Q: Sql + ?Sized>(&mut self, q: &Q, params: &[Param]) -> Result<Option<Row>> {
                GenericClient::query_opt(self, q, params)
            }
            pub fn batch_execute(&mut self, sql: &str) -> Result<()> {
                GenericClient::batch_execute(self, sql)
            }
            pub fn simple_query(&mut self, sql: &str) -> Result<Vec<SimpleQueryMessage>> {
                GenericClient::simple_query(self, sql)
            }
            pub fn copy_out(&mut self, sql: &str) -> Result<std::io::Cursor<Vec<u8>>> {
                GenericClient::copy_out(self, sql)
            }
            pub fn copy_in(&mut self, sql: &str) -> Result<CopyIn<'_>> {
                GenericClient::copy_in(self, sql)
            }
        }
    };
}
calls!(Client);
calls!(Transaction<'_>);

/// An open transaction: `commit`, or `rollback` (also when it is dropped).
pub struct Transaction<'a> {
    c: &'a mut Client,
    open: bool,
}

impl Transaction<'_> {
    pub fn commit(mut self) -> Result<()> {
        self.open = false;
        self.c.batch_execute("COMMIT")
    }
    pub fn rollback(mut self) -> Result<()> {
        self.open = false;
        self.c.batch_execute("ROLLBACK")
    }
    pub fn prepare(&mut self, sql: &str) -> Result<Statement> {
        self.c.prepare(sql)
    }
}

impl GenericClient for Transaction<'_> {
    fn client(&mut self) -> &mut Client {
        self.c
    }
}

impl Drop for Transaction<'_> {
    fn drop(&mut self) {
        if self.open {
            let _ = self.c.batch_execute("ROLLBACK");
        }
    }
}

pub struct TransactionBuilder<'a> {
    c: &'a mut Client,
    read_only: bool,
}

impl<'a> TransactionBuilder<'a> {
    pub fn read_only(mut self, v: bool) -> Self {
        self.read_only = v;
        self
    }
    pub fn start(self) -> Result<Transaction<'a>> {
        self.c.batch_execute(if self.read_only { "BEGIN READ ONLY" } else { "BEGIN" })?;
        Ok(Transaction { c: self.c, open: true })
    }
}

/// The data of a `COPY ... FROM STDIN`, sent in 64 KiB messages; `finish` ends it (dropped unfinished: the copy fails).
pub struct CopyIn<'a> {
    c: &'a mut Client,
    buf: Vec<u8>,
    done: bool,
}

impl CopyIn<'_> {
    fn flush_buf(&mut self) -> std::io::Result<()> {
        if !self.buf.is_empty() {
            self.c.w.write_all(&frame(b'd', &self.buf))?;
            self.buf.clear();
        }
        Ok(())
    }
    /// rows copied
    pub fn finish(mut self) -> Result<u64> {
        self.done = true;
        self.flush_buf()?;
        self.c.send(b'c', &[])?;
        let (mut n, mut err) = (0, None);
        loop {
            match self.c.read()? {
                (b'C', b) => n = tag_rows(&b),
                (b'E', b) => {
                    err.get_or_insert(db_error(&b));
                }
                (b'Z', _) => return err.map_or(Ok(n), Err),
                _ => {}
            }
        }
    }
}

impl Write for CopyIn<'_> {
    fn write(&mut self, d: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(d);
        if self.buf.len() >= 1 << 16 {
            self.flush_buf()?;
        }
        Ok(d.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.flush_buf()?;
        self.c.w.flush()
    }
}

impl Drop for CopyIn<'_> {
    fn drop(&mut self) {
        if !self.done {
            let _ = self.c.send(b'f', b"copy abandoned by the client\0");
            let _ = self.c.sync_after(None);
        }
    }
}

// ------------------------------------------------------------------ SCRAM-SHA-256 (RFC 5802 / 7677), no channel binding

struct Scram {
    nonce: String,
    first_bare: String,
    /// (AuthMessage, ServerKey) once the server's first message came
    state: Option<(String, [u8; 32])>,
}

impl Scram {
    fn new() -> Scram {
        // 18 bytes from the process's random hash keys and the clock
        use std::hash::{BuildHasher, Hasher};
        let mut raw = Vec::new();
        for i in 0..3u64 {
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_u64(i ^ std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0));
            raw.extend_from_slice(&h.finish().to_le_bytes()[..6]);
        }
        let nonce = b64(&raw);
        Scram { first_bare: format!("n=,r={nonce}"), nonce, state: None }
    }
    fn client_first(&self) -> String {
        format!("n,,{}", self.first_bare)
    }
    fn client_final(&mut self, password: &str, server_first: &str) -> Result<String> {
        let get = |k: char| server_first.split(',').find_map(|x| x.strip_prefix(k).and_then(|x| x.strip_prefix('=')));
        let bad = |w: &str| Error::Protocol(format!("SCRAM: {w} in {server_first:?}"));
        let r = get('r').ok_or_else(|| bad("no nonce"))?;
        if !r.starts_with(&self.nonce) {
            return Err(bad("a nonce that is not ours"));
        }
        let salt = unb64(get('s').ok_or_else(|| bad("no salt"))?).ok_or_else(|| bad("bad salt"))?;
        let iter: u32 = get('i').and_then(|x| x.parse().ok()).ok_or_else(|| bad("no iteration count"))?;
        let salted = he_hash::pbkdf2_sha256(password.as_bytes(), &salt, iter);
        let ck = he_hash::hmac_sha256(&salted, b"Client Key");
        let stored = he_hash::sha256(&ck);
        let without = format!("c=biws,r={r}");
        let auth = format!("{},{server_first},{without}", self.first_bare);
        let sig = he_hash::hmac_sha256(&stored, auth.as_bytes());
        let proof: Vec<u8> = ck.iter().zip(sig).map(|(a, b)| a ^ b).collect();
        self.state = Some((auth, he_hash::hmac_sha256(&salted, b"Server Key")));
        Ok(format!("{without},p={}", b64(&proof)))
    }
    fn verify(&self, server_final: &str) -> Result<()> {
        let (auth, sk) = self.state.as_ref().ok_or_else(|| Error::Protocol("SCRAM final before continue".into()))?;
        let want = b64(&he_hash::hmac_sha256(sk, auth.as_bytes()));
        match server_final.strip_prefix("v=") {
            Some(v) if v.trim_end_matches('\0') == want => Ok(()),
            _ => Err(Error::Protocol("SCRAM: the server's signature does not match (wrong server?)".into())),
        }
    }
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn b64(d: &[u8]) -> String {
    let mut o = String::new();
    for c in d.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            o.push(if i <= c.len() { B64[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    o
}

fn unb64(s: &str) -> Option<Vec<u8>> {
    let v: Vec<u32> = s.bytes().filter(|&c| c != b'=').map(|c| B64.iter().position(|&x| x == c).map(|p| p as u32)).collect::<Option<_>>()?;
    let mut o = vec![];
    for c in v.chunks(4) {
        let n = c.iter().enumerate().fold(0u32, |a, (i, &x)| a | x << (18 - 6 * i));
        o.extend_from_slice(&n.to_be_bytes()[1..c.len()]);
    }
    Some(o)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn base64_and_config() {
        assert_eq!(b64(b"hello"), "aGVsbG8=");
        assert_eq!(unb64("aGVsbG8=").unwrap(), b"hello");
        let c = Config::parse("host=10.0.0.8 port=5433 user=a password='x y\\'z' dbname=d").unwrap();
        assert_eq!((c.host.as_str(), c.port, c.password.as_str(), c.dbname.as_str()), ("10.0.0.8", 5433, "x y'z", "d"));
    }
    #[test]
    fn scram_rfc7677() {
        // RFC 7677 section 3, user "user", password "pencil"
        let mut s = Scram { nonce: "rOprNGfwEbeRWgbNEkqO".into(), first_bare: "n=user,r=rOprNGfwEbeRWgbNEkqO".into(), state: None };
        let fin = s.client_final("pencil", "r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096").unwrap();
        assert_eq!(fin, "c=biws,r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,p=dHzbZapWIk4jUhN+Ute9ytag9zjfMHgsqmmiz7AndVQ=");
        s.verify("v=6rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4=").unwrap();
    }
}
