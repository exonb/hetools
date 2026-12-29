//! The data of the client: errors, rows and their columns, and the text forms of values both ways (`lib.rs` holds the protocol).
use std::sync::Arc;

/// What went wrong: the server's error (its SQLSTATE `code`), the connection, or a value that does not convert.
#[derive(Debug)]
pub enum Error {
    Db { severity: String, code: String, message: String, detail: String, hint: String },
    Io(std::io::Error),
    /// the server said something this client does not follow, or the login failed
    Protocol(String),
    /// a value and the Rust type asked for do not match (column, why)
    Type(String),
}

impl Error {
    /// SQLSTATE of a server error (`23505` unique violation, ...)
    pub fn code(&self) -> Option<&str> {
        match self {
            Error::Db { code, .. } => Some(code),
            _ => None,
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Db { severity, code, message, detail, hint } => {
                write!(f, "db error: {severity}: {message} ({code})")?;
                if !detail.is_empty() {
                    write!(f, "; DETAIL: {detail}")?;
                }
                if !hint.is_empty() {
                    write!(f, "; HINT: {hint}")?;
                }
                Ok(())
            }
            Error::Io(e) => write!(f, "connection: {e}"),
            Error::Protocol(s) => write!(f, "postgres protocol: {s}"),
            Error::Type(s) => write!(f, "value: {s}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// A column of a result: its name and the OID of its type.
#[derive(Clone, Debug)]
pub struct Column {
    pub(crate) name: String,
    pub(crate) oid: u32,
}

impl Column {
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn type_oid(&self) -> u32 {
        self.oid
    }
}

/// One row: the text of every value (None = NULL) over one buffer.
#[derive(Clone, Debug)]
pub struct Row {
    pub(crate) cols: Arc<Vec<Column>>,
    pub(crate) buf: Vec<u8>,
    pub(crate) at: Vec<Option<(u32, u32)>>,
}

/// What names a column of a row: its position or its name.
pub trait ColIndex: std::fmt::Debug {
    fn index(&self, cols: &[Column]) -> Option<usize>;
}

impl ColIndex for usize {
    fn index(&self, cols: &[Column]) -> Option<usize> {
        (*self < cols.len()).then_some(*self)
    }
}

impl ColIndex for &str {
    fn index(&self, cols: &[Column]) -> Option<usize> {
        cols.iter().position(|c| c.name == *self)
    }
}

impl Row {
    pub fn len(&self) -> usize {
        self.at.len()
    }
    pub fn is_empty(&self) -> bool {
        self.at.is_empty()
    }
    pub fn columns(&self) -> &[Column] {
        &self.cols
    }
    /// The value of column `i` as the server wrote it (None = NULL)
    pub fn text(&self, i: usize) -> Option<&str> {
        self.raw(i).map(|b| std::str::from_utf8(b).unwrap_or(""))
    }
    fn raw(&self, i: usize) -> Option<&[u8]> {
        self.at.get(i).copied().flatten().map(|(a, b)| &self.buf[a as usize..b as usize])
    }
    pub fn try_get<'a, I: ColIndex, T: FromSql<'a>>(&'a self, i: I) -> Result<T> {
        let k = i.index(&self.cols).ok_or_else(|| Error::Type(format!("no column {i:?}")))?;
        T::from_sql(self.cols[k].oid, self.raw(k)).map_err(|e| Error::Type(format!("column {} ({}): {e}", k, self.cols[k].name)))
    }
    /// The value of column `i` (a position or a name) as `T`; panics when there is no such column or the value does not convert
    pub fn get<'a, I: ColIndex, T: FromSql<'a>>(&'a self, i: I) -> T {
        self.try_get(i).unwrap_or_else(|e| panic!("{e}"))
    }
}

/// A Rust value as the text a parameter is sent in (the server converts it to the type it infers for the parameter).
pub trait ToSql {
    /// the text into `out`; false: NULL
    fn to_sql(&self, out: &mut Vec<u8>) -> bool;
}

/// A Rust value from the text of a result (`oid`: the column's type; None: NULL).
pub trait FromSql<'a>: Sized {
    fn from_sql(oid: u32, v: Option<&'a [u8]>) -> std::result::Result<Self, String>;
}

macro_rules! num {
    ($($t:ty),*) => {$(
        impl ToSql for $t {
            fn to_sql(&self, out: &mut Vec<u8>) -> bool {
                out.extend_from_slice(self.to_string().as_bytes());
                true
            }
        }
        impl<'a> FromSql<'a> for $t {
            fn from_sql(_: u32, v: Option<&'a [u8]>) -> std::result::Result<Self, String> {
                let s = text(v)?;
                s.parse().map_err(|_| format!("{s:?} is no {}", stringify!($t)))
            }
        }
    )*};
}
num!(i16, i32, i64, u32);

macro_rules! float {
    ($($t:ty),*) => {$(
        impl ToSql for $t {
            fn to_sql(&self, out: &mut Vec<u8>) -> bool {
                let s = if self.is_nan() { "NaN".to_string() } else if self.is_infinite() { (if *self > 0.0 { "Infinity" } else { "-Infinity" }).to_string() } else { self.to_string() };
                out.extend_from_slice(s.as_bytes());
                true
            }
        }
        impl<'a> FromSql<'a> for $t {
            fn from_sql(_: u32, v: Option<&'a [u8]>) -> std::result::Result<Self, String> {
                let s = text(v)?;
                match s {
                    "NaN" => Ok(<$t>::NAN),
                    "Infinity" => Ok(<$t>::INFINITY),
                    "-Infinity" => Ok(<$t>::NEG_INFINITY),
                    _ => s.parse().map_err(|_| format!("{s:?} is no {}", stringify!($t))),
                }
            }
        }
    )*};
}
float!(f32, f64);

fn text(v: Option<&[u8]>) -> std::result::Result<&str, String> {
    std::str::from_utf8(v.ok_or("NULL where a value is needed (use Option)")?).map_err(|_| "not UTF-8".to_string())
}

impl ToSql for bool {
    fn to_sql(&self, out: &mut Vec<u8>) -> bool {
        out.push(if *self { b't' } else { b'f' });
        true
    }
}
impl<'a> FromSql<'a> for bool {
    fn from_sql(_: u32, v: Option<&'a [u8]>) -> std::result::Result<Self, String> {
        match text(v)? {
            "t" | "true" => Ok(true),
            "f" | "false" => Ok(false),
            s => Err(format!("{s:?} is no bool")),
        }
    }
}

impl ToSql for str {
    fn to_sql(&self, out: &mut Vec<u8>) -> bool {
        out.extend_from_slice(self.as_bytes());
        true
    }
}
impl ToSql for String {
    fn to_sql(&self, out: &mut Vec<u8>) -> bool {
        self.as_str().to_sql(out)
    }
}
impl<'a> FromSql<'a> for &'a str {
    fn from_sql(_: u32, v: Option<&'a [u8]>) -> std::result::Result<Self, String> {
        text(v)
    }
}
impl<'a> FromSql<'a> for String {
    fn from_sql(_: u32, v: Option<&'a [u8]>) -> std::result::Result<Self, String> {
        text(v).map(str::to_string)
    }
}

impl<T: ToSql + ?Sized> ToSql for &T {
    fn to_sql(&self, out: &mut Vec<u8>) -> bool {
        (**self).to_sql(out)
    }
}
impl<T: ToSql> ToSql for Option<T> {
    fn to_sql(&self, out: &mut Vec<u8>) -> bool {
        self.as_ref().is_some_and(|x| x.to_sql(out))
    }
}
impl<'a, T: FromSql<'a>> FromSql<'a> for Option<T> {
    fn from_sql(oid: u32, v: Option<&'a [u8]>) -> std::result::Result<Self, String> {
        v.map(|x| T::from_sql(oid, Some(x))).transpose()
    }
}

/// bytea: sent and read in its hex form (`\x...`)
impl ToSql for [u8] {
    fn to_sql(&self, out: &mut Vec<u8>) -> bool {
        const H: &[u8; 16] = b"0123456789abcdef";
        out.reserve(2 + 2 * self.len());
        out.extend_from_slice(b"\\x");
        for b in self {
            out.extend_from_slice(&[H[(b >> 4) as usize], H[(b & 15) as usize]]);
        }
        true
    }
}
impl ToSql for Vec<u8> {
    fn to_sql(&self, out: &mut Vec<u8>) -> bool {
        self.as_slice().to_sql(out)
    }
}
impl<'a> FromSql<'a> for Vec<u8> {
    fn from_sql(_: u32, v: Option<&'a [u8]>) -> std::result::Result<Self, String> {
        let v = v.ok_or("NULL where a value is needed (use Option)")?;
        let h = v.strip_prefix(b"\\x").ok_or("bytea not in hex form")?;
        let d = |c: u8| match c {
            b'0'..=b'9' => Ok(c - b'0'),
            b'a'..=b'f' => Ok(c - b'a' + 10),
            b'A'..=b'F' => Ok(c - b'A' + 10),
            _ => Err("bad hex digit in bytea".to_string()),
        };
        h.chunks(2).map(|p| Ok(d(p[0])? << 4 | d(*p.get(1).ok_or("odd bytea hex")?)?)).collect()
    }
}

/// text[]: an array literal, every element quoted
fn array<S: AsRef<str>>(v: &[S], out: &mut Vec<u8>) -> bool {
    out.push(b'{');
    for (i, s) in v.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        out.push(b'"');
        for &c in s.as_ref().as_bytes() {
            if c == b'"' || c == b'\\' {
                out.push(b'\\');
            }
            out.push(c);
        }
        out.push(b'"');
    }
    out.push(b'}');
    true
}
impl ToSql for [String] {
    fn to_sql(&self, out: &mut Vec<u8>) -> bool {
        array(self, out)
    }
}
impl ToSql for Vec<String> {
    fn to_sql(&self, out: &mut Vec<u8>) -> bool {
        array(self, out)
    }
}
impl ToSql for [&str] {
    fn to_sql(&self, out: &mut Vec<u8>) -> bool {
        array(self, out)
    }
}
impl ToSql for Vec<&str> {
    fn to_sql(&self, out: &mut Vec<u8>) -> bool {
        array(self, out)
    }
}

/// int[] / float[]: numbers need no quoting (u8 is left out: `[u8]` is bytea)
macro_rules! num_array {
    ($($t:ty),*) => {$(
        impl ToSql for [$t] {
            fn to_sql(&self, out: &mut Vec<u8>) -> bool {
                out.push(b'{');
                for (i, x) in self.iter().enumerate() {
                    if i > 0 {
                        out.push(b',');
                    }
                    x.to_sql(out);
                }
                out.push(b'}');
                true
            }
        }
        impl ToSql for Vec<$t> {
            fn to_sql(&self, out: &mut Vec<u8>) -> bool {
                self.as_slice().to_sql(out)
            }
        }
    )*};
}
num_array!(i16, i32, i64, u32, f32, f64);

/// a one-dimensional array of text (NULL elements are not read)
impl<'a> FromSql<'a> for Vec<String> {
    fn from_sql(_: u32, v: Option<&'a [u8]>) -> std::result::Result<Self, String> {
        let s = text(v)?;
        let s = s.strip_prefix('{').and_then(|x| x.strip_suffix('}')).ok_or_else(|| format!("{s:?} is no array"))?;
        let (mut out, mut cur, mut it) = (vec![], String::new(), s.chars().peekable());
        if s.is_empty() {
            return Ok(out);
        }
        loop {
            match it.next() {
                Some('"') => loop {
                    match it.next() {
                        Some('\\') => cur.extend(it.next()),
                        Some('"') | None => break,
                        Some(c) => cur.push(c),
                    }
                },
                Some(',') | None => {
                    out.push(std::mem::take(&mut cur));
                    if it.peek().is_none() && !s.ends_with(',') {
                        return Ok(out);
                    }
                }
                Some(c) => cur.push(c),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn text_forms() {
        let t = |v: &dyn ToSql| {
            let mut o = vec![];
            v.to_sql(&mut o);
            String::from_utf8(o).unwrap()
        };
        assert_eq!(t(&vec!["a\"b".to_string(), "c,d".into()]), r#"{"a\"b","c,d"}"#);
        assert_eq!(t(&vec![1u8, 255]), "\\x01ff");
        assert_eq!(t(&f64::NAN), "NaN");
        let a: Vec<String> = FromSql::from_sql(0, Some(br#"{x,"y z","q\"w"}"#)).unwrap();
        assert_eq!(a, ["x", "y z", "q\"w"]);
        let e: Vec<String> = FromSql::from_sql(0, Some(b"{}")).unwrap();
        assert!(e.is_empty());
        let b: Vec<u8> = FromSql::from_sql(0, Some(b"\\x01ff")).unwrap();
        assert_eq!(b, [1, 255]);
        let n: Option<i32> = FromSql::from_sql(0, None).unwrap();
        assert_eq!(n, None);
    }
}
