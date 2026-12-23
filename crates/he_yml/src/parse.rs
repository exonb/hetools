//! Text -> node tree. Block structure by lines and indentation (recursive descent: a `key:` line opens a map, a `- ` line a list,
//! deeper indentation a child, `|` / `|-` / `|+` the following deeper lines as text); inline parts (`[..]`, `{..}`, possibly over
//! several lines, quoted scalars) by a character scanner. Every node keeps its line for error messages.
use crate::Error;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Style {
    /// unquoted: resolved to null / bool / number / string
    Plain,
    /// quoted or block text: always a string
    Text,
}

#[derive(Clone, Debug)]
pub(crate) enum Kind {
    Scalar(String, Style),
    Seq(Vec<Node>),
    Map(Vec<(Node, Node)>),
}

#[derive(Clone, Debug)]
pub(crate) struct Node {
    pub kind: Kind,
    /// 1-based line of the node's start (0 = not from text)
    pub line: usize,
}

impl Node {
    pub(crate) fn null(line: usize) -> Node {
        Node { kind: Kind::Scalar(String::new(), Style::Plain), line }
    }
}

pub(crate) fn parse(text: &str) -> Result<Node, Error> {
    // line breaks of any platform: \r\n, \r, \n
    let norm;
    let text = if text.contains('\r') {
        norm = text.replace("\r\n", "\n").replace('\r', "\n");
        norm.as_str()
    } else {
        text
    };
    let mut lines: Vec<String> = text.split('\n').map(str::to_string).collect();
    // the line break that ends the last line opens no line of its own
    if text.ends_with('\n') {
        lines.pop();
    }
    if let Some(f) = lines.first_mut() {
        if let Some(x) = f.strip_prefix('\u{feff}') {
            *f = x.to_string();
        }
    }
    let mut p = P { lines, i: 0 };
    if p.next_content()?.is_some() && p.cur_text() == "---" {
        p.i += 1;
    }
    let Some(ind) = p.next_content()? else { return Ok(Node::null(1)) };
    let n = p.node(ind)?;
    if p.next_content()?.is_some() {
        let t = p.cur_text();
        return Err(Error::at(if t == "---" || t == "..." { "more than one document".to_string() } else { format!("unexpected line `{t}` (indentation?)") }, p.i + 1));
    }
    Ok(n)
}

/// `-` alone or followed by a space: a list item
fn is_dash(t: &str) -> bool {
    t == "-" || t.starts_with("- ")
}

/// can a quote start at byte `i` of `s` (the start of a scalar)
fn quote_starts(s: &[u8], i: usize) -> bool {
    i == 0 || matches!(s[i - 1], b' ' | b'\t' | b'[' | b'{' | b',' | b':' | b'-' | b'?')
}

/// the line without its comment (`#` at the start or after a blank, outside quotes)
fn strip_comment(l: &str) -> &str {
    let b = l.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'"' if quote_starts(b, i) => {
                i += 1;
                while i < b.len() && b[i] != b'"' {
                    if b[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            b'\'' if quote_starts(b, i) => {
                i += 1;
                while i < b.len() {
                    if b[i] == b'\'' {
                        if b.get(i + 1) == Some(&b'\'') {
                            i += 1;
                        } else {
                            break;
                        }
                    }
                    i += 1;
                }
            }
            b'#' if i == 0 || b[i - 1] == b' ' || b[i - 1] == b'\t' => return &l[..i],
            _ => {}
        }
        i += 1;
    }
    l
}

/// end (exclusive) of the quoted scalar starting at byte 0 of `t`
fn quoted_end(t: &str) -> Option<usize> {
    let b = t.as_bytes();
    let q = b[0];
    let mut i = 1;
    while i < b.len() {
        if q == b'"' && b[i] == b'\\' {
            i += 2;
            continue;
        }
        if b[i] == q {
            if q == b'\'' && b.get(i + 1) == Some(&b'\'') {
                i += 2;
                continue;
            }
            return Some(i + 1);
        }
        i += 1;
    }
    None
}

/// `key: rest` -> (key text, rest); None when the line is not a map entry
fn key_split(t: &str) -> Option<(&str, &str)> {
    let b = t.as_bytes();
    if b.is_empty() || matches!(b[0], b'[' | b'{') {
        return None;
    }
    if matches!(b[0], b'"' | b'\'') {
        let e = quoted_end(t)?;
        let after = t[e..].trim_start();
        let rest = after.strip_prefix(':')?;
        return (rest.is_empty() || rest.starts_with(' ') || rest.starts_with('\t')).then_some((&t[..e], rest));
    }
    for i in 0..b.len() {
        if b[i] == b':' && (i + 1 == b.len() || b[i + 1] == b' ' || b[i + 1] == b'\t') {
            let k = t[..i].trim_end();
            return (!k.is_empty()).then_some((k, &t[i + 1..]));
        }
    }
    None
}

/// unquote a quoted scalar (the whole of `t`)
fn unquote(t: &str, line: usize) -> Result<String, Error> {
    let b = t.as_bytes();
    let inner = &t[1..t.len() - 1];
    if b[0] == b'\'' {
        return Ok(inner.replace("''", "'"));
    }
    let mut out = String::with_capacity(inner.len());
    let mut it = inner.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let e = it.next().ok_or_else(|| Error::at("unfinished escape in a quoted value".into(), line))?;
        let hex = |it: &mut std::str::Chars, n: usize| -> Result<char, Error> {
            let h: String = it.take(n).collect();
            u32::from_str_radix(&h, 16).ok().filter(|_| h.len() == n).and_then(char::from_u32).ok_or_else(|| Error::at(format!("bad escape \\{e}{h}"), line))
        };
        out.push(match e {
            '0' => '\0',
            'a' => '\x07',
            'b' => '\x08',
            't' | '\t' => '\t',
            'n' => '\n',
            'v' => '\x0b',
            'f' => '\x0c',
            'r' => '\r',
            'e' => '\x1b',
            ' ' => ' ',
            '"' => '"',
            '/' => '/',
            '\\' => '\\',
            'N' => '\u{85}',
            '_' => '\u{a0}',
            'L' => '\u{2028}',
            'P' => '\u{2029}',
            'x' => hex(&mut it, 2)?,
            'u' => hex(&mut it, 4)?,
            'U' => hex(&mut it, 8)?,
            x => return Err(Error::at(format!("unknown escape \\{x}"), line)),
        });
    }
    Ok(out)
}

/// a scalar written on one line (comment removed, trimmed)
fn scalar(t: &str, line: usize) -> Result<Node, Error> {
    let b = t.as_bytes();
    if b.is_empty() {
        return Ok(Node::null(line));
    }
    if matches!(b[0], b'"' | b'\'') {
        let e = quoted_end(t).ok_or_else(|| Error::at("unterminated quoted value (a quoted value over several lines is not supported)".into(), line))?;
        if !t[e..].trim().is_empty() {
            return Err(Error::at(format!("text after a quoted value: `{}`", t[e..].trim()), line));
        }
        return Ok(Node { kind: Kind::Scalar(unquote(&t[..e], line)?, Style::Text), line });
    }
    match b[0] {
        b'&' => return Err(Error::at("anchors (&) are not supported".into(), line)),
        b'*' => return Err(Error::at("aliases (*) are not supported".into(), line)),
        b'!' => return Err(Error::at("tags (!) are not supported".into(), line)),
        b'%' | b'@' | b'`' => return Err(Error::at(format!("a plain value cannot start with `{}`", b[0] as char), line)),
        b'>' => return Err(Error::at("folded text (>) is not supported".into(), line)),
        _ => {}
    }
    if t.starts_with("? ") {
        return Err(Error::at("complex keys (?) are not supported".into(), line));
    }
    if key_split(t).is_some() {
        return Err(Error::at(format!("`: ` inside a plain value: `{t}` (quote it)"), line));
    }
    Ok(Node { kind: Kind::Scalar(t.to_string(), Style::Plain), line })
}

struct P {
    lines: Vec<String>,
    i: usize,
}

fn indent_of(l: &str) -> usize {
    l.len() - l.trim_start_matches(' ').len()
}

impl P {
    /// move to the next line with content (not blank, not only a comment); its indentation
    fn next_content(&mut self) -> Result<Option<usize>, Error> {
        while self.i < self.lines.len() {
            let l = &self.lines[self.i];
            if strip_comment(l).trim().is_empty() {
                self.i += 1;
                continue;
            }
            let ind = indent_of(l);
            if l[ind..].starts_with('\t') {
                return Err(Error::at("a tab in the indentation".into(), self.i + 1));
            }
            return Ok(Some(ind));
        }
        Ok(None)
    }

    /// the current line without indentation and comment
    fn cur_text(&self) -> String {
        let l = &self.lines[self.i];
        strip_comment(l)[indent_of(l)..].trim_end().to_string()
    }

    /// the node starting at the current line, indented `ind`
    fn node(&mut self, ind: usize) -> Result<Node, Error> {
        let t = self.cur_text();
        if is_dash(&t) {
            self.seq(ind)
        } else if key_split(&t).is_some() {
            self.map(ind)
        } else {
            // a value on a line of its own: its continuation lines may sit at its indentation
            let line = self.i + 1;
            self.value(ind.saturating_sub(1), &t, line)
        }
    }

    fn seq(&mut self, ind: usize) -> Result<Node, Error> {
        let line0 = self.i + 1;
        let mut items = Vec::new();
        while let Some(k) = self.next_content()? {
            if k < ind {
                break;
            }
            if k > ind {
                return Err(Error::at(format!("unexpected indentation (`{}`)", self.cur_text()), self.i + 1));
            }
            let t = self.cur_text();
            if !is_dash(&t) {
                break;
            }
            let line = self.i + 1;
            let after = &t[1..];
            let rest = after.trim_start();
            if rest.is_empty() {
                self.i += 1;
                match self.next_content()? {
                    Some(k2) if k2 > ind => items.push(self.node(k2)?),
                    _ => items.push(Node::null(line)),
                }
            } else {
                let col = ind + 1 + (after.len() - rest.len());
                if is_dash(rest) || key_split(rest).is_some() {
                    // the item starts on this line: the line again with only the item, at its column
                    let raw = self.lines[self.i].clone();
                    self.lines[self.i] = format!("{}{}", " ".repeat(col), &raw[col..]);
                    items.push(self.node(col)?);
                } else {
                    items.push(self.value(ind, rest, line)?);
                }
            }
        }
        Ok(Node { kind: Kind::Seq(items), line: line0 })
    }

    fn map(&mut self, ind: usize) -> Result<Node, Error> {
        let line0 = self.i + 1;
        let mut entries: Vec<(Node, Node)> = Vec::new();
        while let Some(k) = self.next_content()? {
            if k < ind {
                break;
            }
            let t = self.cur_text();
            if k > ind {
                return Err(Error::at(format!("unexpected indentation (`{t}`)"), self.i + 1));
            }
            if is_dash(&t) {
                break;
            }
            let line = self.i + 1;
            let (kt, rest) = key_split(&t).ok_or_else(|| Error::at(format!("expected `key: value`, found `{t}`"), line))?;
            let key = scalar(kt, line)?;
            if let Kind::Scalar(kx, _) = &key.kind {
                if entries.iter().any(|(e, _)| matches!(&e.kind, Kind::Scalar(x, _) if x == kx)) {
                    return Err(Error::at(format!("duplicate key `{kx}`"), line));
                }
            }
            let v = rest.trim().to_string();
            let value = if v.is_empty() {
                self.i += 1;
                match self.next_content()? {
                    Some(k2) if k2 > ind => self.node(k2)?,
                    Some(k2) if k2 == ind && is_dash(&self.cur_text()) => self.seq(ind)?,
                    _ => Node::null(line),
                }
            } else {
                self.value(ind, &v, line)?
            };
            entries.push((key, value));
        }
        Ok(Node { kind: Kind::Map(entries), line: line0 })
    }

    /// a value written after `key:` or `- ` (or alone) on the current line: block text, an inline list / map, a scalar
    fn value(&mut self, parent: usize, t: &str, line: usize) -> Result<Node, Error> {
        if is_dash(t) {
            return Err(Error::at("a list cannot start on the line of its key (`key: - x`)".into(), line));
        }
        if t.starts_with('|') {
            return self.block(parent, t, line);
        }
        if t.starts_with('[') || t.starts_with('{') {
            let mut buf = t.to_string();
            self.i += 1;
            while flow_depth(&buf) > 0 {
                if self.i >= self.lines.len() {
                    return Err(Error::at("unclosed [ or {".into(), line));
                }
                buf.push(' ');
                buf.push_str(strip_comment(&self.lines[self.i]).trim());
                self.i += 1;
            }
            let mut f = Flow { s: buf.chars().collect(), i: 0, line };
            let n = f.value()?;
            f.ws();
            if f.i < f.s.len() {
                return Err(Error::at(format!("text after the closing bracket: `{}`", f.s[f.i..].iter().collect::<String>()), line));
            }
            return Ok(n);
        }
        // a quoted value over several lines: line breaks folded (a space; each blank line a line break)
        if (t.starts_with('"') || t.starts_with('\'')) && quoted_end(t).is_none() {
            let dq = t.starts_with('"');
            let mut s = t.trim_end().to_string();
            let mut blank = 0;
            self.i += 1;
            loop {
                if self.i >= self.lines.len() {
                    return Err(Error::at("unterminated quoted value".into(), line));
                }
                let p = self.lines[self.i].trim().to_string();
                self.i += 1;
                if p.is_empty() {
                    blank += 1;
                    continue;
                }
                // `\` ending a line inside double quotes: the break is escaped (no space)
                let escaped_break = dq && (s.len() - s.trim_end_matches('\\').len()) % 2 == 1;
                if blank > 0 {
                    s.push_str(&"\n".repeat(blank));
                } else if escaped_break {
                    s.pop();
                } else {
                    s.push(' ');
                }
                blank = 0;
                s.push_str(&p);
                if let Some(e) = quoted_end(&s) {
                    if !strip_comment(&s[e..]).trim().is_empty() {
                        return Err(Error::at(format!("text after a quoted value: `{}`", s[e..].trim()), self.i));
                    }
                    return Ok(Node { kind: Kind::Scalar(unquote(&s[..e], line)?, Style::Text), line });
                }
            }
        }
        let n = scalar(t, line)?;
        self.i += 1;
        // plain text continued on the following lines indented deeper than its parent: folded as above
        if let Kind::Scalar(first, Style::Plain) = &n.kind {
            let mut s = first.clone();
            let (mut blank, mut j) = (0, self.i);
            while j < self.lines.len() {
                let l = &self.lines[j];
                let c = strip_comment(l).trim();
                if c.is_empty() {
                    if !l.trim().is_empty() {
                        break; // a comment line ends the text
                    }
                    blank += 1;
                    j += 1;
                    continue;
                }
                if indent_of(l) <= parent {
                    break;
                }
                if key_split(c).is_some() {
                    return Err(Error::at(format!("`: ` inside a plain value: `{c}` (quote it)"), j + 1));
                }
                if blank > 0 {
                    s.push_str(&"\n".repeat(blank));
                } else {
                    s.push(' ');
                }
                s.push_str(c);
                blank = 0;
                j += 1;
                self.i = j;
            }
            if s != *first {
                return Ok(Node { kind: Kind::Scalar(s, Style::Plain), line });
            }
        }
        Ok(n)
    }

    /// `|`, `|-`, `|+` (an indentation digit allowed): the following lines indented deeper than `parent`, as text
    fn block(&mut self, parent: usize, header: &str, line: usize) -> Result<Node, Error> {
        #[derive(PartialEq)]
        enum Chomp {
            Clip,
            Strip,
            Keep,
        }
        let mut chomp = Chomp::Clip;
        let mut explicit = None;
        for c in header[1..].chars() {
            match c {
                '-' => chomp = Chomp::Strip,
                '+' => chomp = Chomp::Keep,
                '1'..='9' => explicit = Some(parent + c.to_digit(10).unwrap() as usize),
                ' ' | '\t' => {}
                _ => return Err(Error::at(format!("bad block text header `{header}`"), line)),
            }
        }
        self.i += 1;
        let mut j = self.i;
        while j < self.lines.len() && self.lines[j].trim().is_empty() {
            j += 1;
        }
        let bi = match explicit {
            Some(x) => x,
            None if j < self.lines.len() => indent_of(&self.lines[j]),
            None => 0,
        };
        let mut content: Vec<String> = Vec::new();
        if j < self.lines.len() && bi > parent {
            while self.i < self.lines.len() {
                let l = &self.lines[self.i];
                if l.trim().is_empty() {
                    content.push(l.get(bi..).unwrap_or("").to_string());
                } else if indent_of(l) < bi {
                    break;
                } else {
                    content.push(l[bi..].to_string());
                }
                self.i += 1;
            }
        }
        // trailing blank lines belong to the text only with `|+`; they are given back to the document otherwise
        let mut end = content.len();
        while end > 0 && content[end - 1].trim().is_empty() {
            end -= 1;
        }
        let trailing = content.len() - end;
        let mut text = content[..end].join("\n");
        match chomp {
            Chomp::Strip => {}
            Chomp::Clip if end > 0 => text.push('\n'),
            Chomp::Clip => {}
            Chomp::Keep => {
                if end > 0 {
                    text.push('\n');
                }
                text.push_str(&"\n".repeat(trailing));
            }
        }
        Ok(Node { kind: Kind::Scalar(text, Style::Text), line })
    }
}

/// open brackets of an inline value written so far (outside quotes)
fn flow_depth(s: &str) -> i32 {
    let b = s.as_bytes();
    let (mut d, mut i) = (0, 0);
    while i < b.len() {
        match b[i] {
            b'"' | b'\'' if quote_starts(b, i) => match quoted_end(&s[i..]) {
                Some(e) => i += e - 1,
                None => return d.max(1),
            },
            b'[' | b'{' => d += 1,
            b']' | b'}' => d -= 1,
            _ => {}
        }
        i += 1;
    }
    d
}

/// inline lists and maps
struct Flow {
    s: Vec<char>,
    i: usize,
    line: usize,
}

impl Flow {
    fn ws(&mut self) {
        while self.i < self.s.len() && self.s[self.i].is_whitespace() {
            self.i += 1;
        }
    }
    fn err(&self, m: String) -> Error {
        Error::at(m, self.line)
    }

    fn value(&mut self) -> Result<Node, Error> {
        self.ws();
        match self.s.get(self.i) {
            Some('[') => {
                self.i += 1;
                let mut items = Vec::new();
                loop {
                    self.ws();
                    match self.s.get(self.i) {
                        Some(']') => {
                            self.i += 1;
                            break;
                        }
                        None => return Err(self.err("unclosed [".into())),
                        _ => {}
                    }
                    items.push(self.value()?);
                    self.ws();
                    match self.s.get(self.i) {
                        Some(',') => self.i += 1,
                        Some(']') => {}
                        Some(c) => return Err(self.err(format!("expected `,` or `]`, found `{c}`"))),
                        None => return Err(self.err("unclosed [".into())),
                    }
                }
                Ok(Node { kind: Kind::Seq(items), line: self.line })
            }
            Some('{') => {
                self.i += 1;
                let mut entries: Vec<(Node, Node)> = Vec::new();
                loop {
                    self.ws();
                    match self.s.get(self.i) {
                        Some('}') => {
                            self.i += 1;
                            break;
                        }
                        None => return Err(self.err("unclosed {".into())),
                        _ => {}
                    }
                    let key = self.scalar(true)?;
                    self.ws();
                    let value = if self.s.get(self.i) == Some(&':') {
                        self.i += 1;
                        self.ws();
                        if matches!(self.s.get(self.i), Some(',' | '}')) { Node::null(self.line) } else { self.value()? }
                    } else {
                        Node::null(self.line)
                    };
                    if let Kind::Scalar(kx, _) = &key.kind {
                        if entries.iter().any(|(e, _)| matches!(&e.kind, Kind::Scalar(x, _) if x == kx)) {
                            return Err(self.err(format!("duplicate key `{kx}`")));
                        }
                    }
                    entries.push((key, value));
                    self.ws();
                    match self.s.get(self.i) {
                        Some(',') => self.i += 1,
                        Some('}') => {}
                        Some(c) => return Err(self.err(format!("expected `,` or `}}`, found `{c}`"))),
                        None => return Err(self.err("unclosed {".into())),
                    }
                }
                Ok(Node { kind: Kind::Map(entries), line: self.line })
            }
            _ => self.scalar(false),
        }
    }

    /// a scalar inside brackets: quoted, or plain up to `,` `]` `}` (and `: ` for a key)
    fn scalar(&mut self, key: bool) -> Result<Node, Error> {
        self.ws();
        if let Some(&q @ ('"' | '\'')) = self.s.get(self.i) {
            let rest: String = self.s[self.i..].iter().collect();
            let e = quoted_end(&rest).ok_or_else(|| self.err("unterminated quoted value".into()))?;
            let n = unquote(&rest[..e], self.line)?;
            let _ = q;
            self.i += rest[..e].chars().count();
            return Ok(Node { kind: Kind::Scalar(n, Style::Text), line: self.line });
        }
        let st = self.i;
        while let Some(&c) = self.s.get(self.i) {
            if matches!(c, ',' | ']' | '}') {
                break;
            }
            if key && c == ':' && self.s.get(self.i + 1).is_none_or(|n| n.is_whitespace() || matches!(n, ',' | ']' | '}')) {
                break;
            }
            if c == '[' || c == '{' {
                return Err(self.err(format!("`{c}` inside a plain value")));
            }
            self.i += 1;
        }
        let t: String = self.s[st..self.i].iter().collect::<String>().trim().to_string();
        if t.is_empty() {
            return Ok(Node::null(self.line));
        }
        scalar(&t, self.line)
    }
}
