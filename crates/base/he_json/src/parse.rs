//! Text -> tree.
use crate::value::N;
use crate::{Error, Map, Number, Result, Value};

const DEEP: usize = 200;

struct P<'a> {
    s: &'a str,
    i: usize,
}

pub(crate) fn parse(s: &str) -> Result<Value> {
    let mut p = P { s: s.strip_prefix('\u{feff}').unwrap_or(s), i: 0 };
    let v = p.value(0)?;
    match p.peek() {
        None => Ok(v),
        Some(_) => Err(p.bad("something after the end")),
    }
}

impl P<'_> {
    fn bad(&self, what: &str) -> Error {
        let line = self.s.as_bytes()[..self.i.min(self.s.len())].iter().filter(|b| **b == b'\n').count() + 1;
        Error::new(format_args!("JSON line {line}, byte {}: {what}", self.i))
    }

    /// the next byte that is not space
    fn peek(&mut self) -> Option<u8> {
        let b = self.s.as_bytes();
        while matches!(b.get(self.i), Some(b' ' | b'\n' | b'\r' | b'\t')) {
            self.i += 1;
        }
        b.get(self.i).copied()
    }

    fn word(&mut self, w: &str, v: Value) -> Result<Value> {
        if !self.s.as_bytes()[self.i..].starts_with(w.as_bytes()) {
            return Err(self.bad("expected a value"));
        }
        self.i += w.len();
        Ok(v)
    }

    fn value(&mut self, deep: usize) -> Result<Value> {
        if deep > DEEP {
            return Err(self.bad("nested too deep"));
        }
        match self.peek() {
            None => Err(self.bad("the text ends too early")),
            Some(b'n') => self.word("null", Value::Null),
            Some(b't') => self.word("true", Value::Bool(true)),
            Some(b'f') => self.word("false", Value::Bool(false)),
            Some(b'"') => Ok(Value::String(self.string()?)),
            Some(b'[') => {
                self.i += 1;
                let mut a = Vec::new();
                if self.peek() == Some(b']') {
                    self.i += 1;
                    return Ok(Value::Array(a));
                }
                loop {
                    a.push(self.value(deep + 1)?);
                    if self.end(b']')? {
                        return Ok(Value::Array(a));
                    }
                }
            }
            Some(b'{') => {
                self.i += 1;
                let mut m = Map::new();
                if self.peek() == Some(b'}') {
                    self.i += 1;
                    return Ok(Value::Object(m));
                }
                loop {
                    if self.peek() != Some(b'"') {
                        return Err(self.bad("expected a key"));
                    }
                    let k = self.string()?;
                    if self.peek() != Some(b':') {
                        return Err(self.bad("expected `:`"));
                    }
                    self.i += 1;
                    let v = self.value(deep + 1)?;
                    m.0.push((k, v));
                    if self.end(b'}')? {
                        once(&mut m);
                        return Ok(Value::Object(m));
                    }
                }
            }
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(_) => Err(self.bad("expected a value")),
        }
    }

    /// after an item: a comma (false) or the end (true)
    fn end(&mut self, close: u8) -> Result<bool> {
        let b = self.peek();
        if b != Some(b',') && b != Some(close) {
            return Err(self.bad(&format!("expected `,` or `{}`", close as char)));
        }
        self.i += 1;
        Ok(b == Some(close))
    }

    fn number(&mut self) -> Result<Value> {
        let b = self.s.as_bytes();
        let from = self.i;
        while matches!(b.get(self.i), Some(b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9')) {
            self.i += 1;
        }
        let t = &self.s[from..self.i];
        let digits = t.strip_prefix('-').unwrap_or(t);
        let whole = digits.bytes().all(|c| c.is_ascii_digit());
        if digits.is_empty() || !digits.as_bytes()[0].is_ascii_digit() || (digits.len() > 1 && digits.starts_with('0') && digits.as_bytes()[1].is_ascii_digit()) {
            return Err(self.bad("not a number"));
        }
        let int = if !whole {
            None
        } else if t.len() == digits.len() {
            t.parse().ok().map(N::U)
        } else {
            t.parse().ok().filter(|x| *x < 0).map(N::I)
        };
        match int.or_else(|| t.parse().ok().filter(|x: &f64| x.is_finite()).map(N::F)) {
            Some(n) => Ok(Value::Number(Number(n))),
            None => Err(self.bad("not a number")),
        }
    }

    fn string(&mut self) -> Result<String> {
        self.i += 1;
        let b = self.s.as_bytes();
        let mut o = String::new();
        loop {
            let from = self.i;
            while self.i < b.len() && b[self.i] != b'"' && b[self.i] != b'\\' && b[self.i] >= 0x20 {
                self.i += 1;
            }
            o.push_str(&self.s[from..self.i]);
            match b.get(self.i) {
                Some(b'"') => {
                    self.i += 1;
                    return Ok(o);
                }
                Some(b'\\') => {
                    let c = b.get(self.i + 1).copied().unwrap_or(0);
                    self.i += 2;
                    o.push(match c {
                        b'"' | b'\\' | b'/' => c as char,
                        b'n' => '\n',
                        b't' => '\t',
                        b'r' => '\r',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'u' => self.unicode()?,
                        _ => return Err(self.bad("unknown escape")),
                    });
                }
                Some(_) => return Err(self.bad("a control character in a string")),
                None => return Err(self.bad("the string does not end")),
            }
        }
    }

    fn hex4(&mut self) -> Result<u32> {
        let h = self.s.as_bytes().get(self.i..self.i + 4).filter(|h| h.iter().all(u8::is_ascii_hexdigit));
        let Some(h) = h else { return Err(self.bad("\\u takes four hex digits")) };
        self.i += 4;
        Ok(h.iter().fold(0, |a, c| a * 16 + (*c as char).to_digit(16).unwrap_or(0)))
    }

    /// after `\u`; half of a pair alone becomes U+FFFD
    fn unicode(&mut self) -> Result<char> {
        let a = self.hex4()?;
        if (0xd800..0xdc00).contains(&a) && self.s.as_bytes()[self.i..].starts_with(b"\\u") {
            let at = self.i;
            self.i += 2;
            let b = self.hex4()?;
            if (0xdc00..0xe000).contains(&b) {
                return Ok(char::from_u32(0x10000 + ((a - 0xd800) << 10) + (b - 0xdc00)).unwrap_or('\u{fffd}'));
            }
            self.i = at;
        }
        Ok(char::from_u32(a).unwrap_or('\u{fffd}'))
    }
}

/// of a key that comes twice the last value stays
fn once(m: &mut Map) {
    let twice = if m.len() <= 16 {
        m.0.iter().enumerate().any(|(i, x)| m.0[..i].iter().any(|y| y.0 == x.0))
    } else {
        let mut seen = std::collections::HashSet::with_capacity(m.len());
        !m.0.iter().all(|x| seen.insert(x.0.as_str()))
    };
    if twice {
        let all = std::mem::take(m);
        all.into_iter().for_each(|(k, v)| {
            m.insert(k, v);
        });
    }
}
