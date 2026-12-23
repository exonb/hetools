//! `Value` -> text, block style as serde_yaml 0.9 writes it: maps indented by two, a list at the indentation of its key, a map or
//! list inside a list item starting on the item's line, text with line breaks as `|` / `|-` / `|+`, empty map / list as `{}` / `[]`.
//! A string is written plain when it reads back as the same string, else in single quotes (double quotes for control characters).
use crate::value::{plain_is_not_string, Mapping, Value};
use crate::Error;

pub(crate) fn emit(v: &Value) -> Result<String, Error> {
    let mut o = String::new();
    match v {
        Value::Mapping(m) if !m.is_empty() => map(&mut o, m, 0, false)?,
        Value::Sequence(s) if !s.is_empty() => seq(&mut o, s, 0, false)?,
        Value::String(s) if blockable(s) => block(&mut o, s, 0),
        _ => {
            o.push_str(&inline(v)?);
            o.push('\n');
        }
    }
    Ok(o)
}

fn pad(o: &mut String, n: usize) {
    o.extend(std::iter::repeat_n(' ', n));
}

/// the entries at indentation `ind`; `first_inline`: the first entry continues the current line (after `- `)
fn map(o: &mut String, m: &Mapping, ind: usize, first_inline: bool) -> Result<(), Error> {
    for (i, (k, v)) in m.iter().enumerate() {
        if !(first_inline && i == 0) {
            pad(o, ind);
        }
        match k {
            Value::Mapping(_) | Value::Sequence(_) => return Err(Error::at("a map or list as a key cannot be written".into(), 0)),
            _ => o.push_str(&inline(k)?),
        }
        o.push(':');
        match v {
            Value::Mapping(c) if !c.is_empty() => {
                o.push('\n');
                map(o, c, ind + 2, false)?;
            }
            Value::Sequence(c) if !c.is_empty() => {
                o.push('\n');
                seq(o, c, ind, false)?;
            }
            Value::String(s) if blockable(s) => {
                o.push(' ');
                block(o, s, ind);
            }
            _ => {
                o.push(' ');
                o.push_str(&inline(v)?);
                o.push('\n');
            }
        }
    }
    Ok(())
}

fn seq(o: &mut String, s: &[Value], ind: usize, first_inline: bool) -> Result<(), Error> {
    for (i, v) in s.iter().enumerate() {
        if !(first_inline && i == 0) {
            pad(o, ind);
        }
        o.push_str("- ");
        match v {
            Value::Mapping(c) if !c.is_empty() => map(o, c, ind + 2, true)?,
            Value::Sequence(c) if !c.is_empty() => seq(o, c, ind + 2, true)?,
            Value::String(x) if blockable(x) => block(o, x, ind),
            _ => {
                o.push_str(&inline(v)?);
                o.push('\n');
            }
        }
    }
    Ok(())
}

/// text with line breaks that a `|` block holds as it is
fn blockable(s: &str) -> bool {
    s.contains('\n') && !s.trim_matches('\n').is_empty() && !s.chars().any(|c| c != '\n' && c != '\t' && c.is_control())
}

/// `|` text after `key: ` or `- `, its lines indented `ind + 2`
fn block(o: &mut String, s: &str, ind: usize) {
    let body = s.strip_suffix('\n').unwrap_or(s);
    o.push('|');
    if body.starts_with(' ') || body.starts_with('\n') {
        o.push('2');
    }
    o.push_str(if !s.ends_with('\n') {
        "-"
    } else if s.ends_with("\n\n") {
        "+"
    } else {
        ""
    });
    o.push('\n');
    for l in body.split('\n') {
        if !l.is_empty() {
            pad(o, ind + 2);
            o.push_str(l);
        }
        o.push('\n');
    }
}

/// a scalar (or an empty map / list) on one line
fn inline(v: &Value) -> Result<String, Error> {
    Ok(match v {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => text(s),
        Value::Mapping(m) if m.is_empty() => "{}".into(),
        Value::Sequence(s) if s.is_empty() => "[]".into(),
        _ => return Err(Error::at("a nested map or list where a scalar is written".into(), 0)),
    })
}

/// can `s` be written without quotes (and read back as this string)
fn plain_ok(s: &str) -> bool {
    let b = s.as_bytes();
    if b.is_empty() || plain_is_not_string(s) {
        return false;
    }
    if b"#,[]{}&*!|>'\"%@`".contains(&b[0]) {
        return false;
    }
    if matches!(b[0], b'-' | b'?' | b':') && (b.len() == 1 || b[1] == b' ') {
        return false;
    }
    if s.starts_with("---") || s.starts_with("...") || s.starts_with(' ') || s.ends_with(' ') || s.ends_with(':') {
        return false;
    }
    !(s.contains(": ") || s.contains(" #") || s.contains('\'') || s.contains('"') || s.chars().any(|c| c.is_control()))
}

fn text(s: &str) -> String {
    if plain_ok(s) {
        return s.to_string();
    }
    if !s.chars().any(|c| c.is_control()) {
        return format!("'{}'", s.replace('\'', "''"));
    }
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\t' => o.push_str("\\t"),
            '\r' => o.push_str("\\r"),
            '\0' => o.push_str("\\0"),
            c if c.is_control() => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}
