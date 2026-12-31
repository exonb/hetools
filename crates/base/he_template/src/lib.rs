//! Key tables of a shared project file. One `*.proj.yml` serves several programs (hesjc and others): each program lists
//! its keys once (default, what it does, whether the default template shows it), writes its template from that table and reads its
//! own section, leaving the keys it does not know to the others.
//!
//! - [`Key`] / [`Group`]: the keys of a settings section (`hesjc:`, ...), written under `# ---- title` lines.
//! - [`Field`]: a key outside a settings section (top-level keys, small sections).
//! - [`entry`], [`note`], [`fields`], [`groups`], [`section`]: the template text.
//! - [`section_pairs`], [`yaml_scalar`]: a section of a parsed file as (key, value text) pairs for the program's setter.
//! - [`yml_fields`]: the keys of a `#[derive(Yml)]` struct, for tests that compare a table with the struct it fills.
use anyhow::{anyhow, Result};

/// One key of a settings section (also `--set key=value`).
#[derive(Debug)]
pub struct Key {
    pub key: &'static str,
    /// older or short names the setter accepts too (not written into the template)
    pub aliases: &'static [&'static str],
    /// value written into the template (YAML text)
    pub value: &'static str,
    /// true: `value` is the code's default (tests check it); false: an example (no fixed default, or a path)
    pub default: bool,
    /// what the key does; lines separated by `\n`
    pub doc: &'static str,
    /// written into the default template; false (`adv`): only into the full template (fine tuning)
    pub show: bool,
}

/// Keys of one subject, written together under a `# ---- title` line.
#[derive(Debug)]
pub struct Group {
    pub title: &'static str,
    pub doc: &'static str,
    pub keys: &'static [Key],
}

/// A key outside a settings section.
#[derive(Debug)]
pub struct Field {
    pub key: &'static str,
    /// YAML text of the value; a value over several lines starts with `\n` and carries its own indentation; empty: written from
    /// its own table or a comment only
    pub value: &'static str,
    /// written as an active line (true) or as a comment (false)
    pub active: bool,
    pub doc: &'static str,
    /// written into the default template; false: only into the full template
    pub show: bool,
}

/// a field of the default template
pub const fn f(key: &'static str, value: &'static str, active: bool, doc: &'static str) -> Field {
    Field { key, value, active, doc, show: true }
}
/// a field only in the full template
pub const fn adv(key: &'static str, value: &'static str, active: bool, doc: &'static str) -> Field {
    Field { key, value, active, doc, show: false }
}

/// `k!(key | alias, default, doc)`; `k!(adv key ...)`: not in the default template (only in the full one)
#[macro_export]
macro_rules! k {
    (adv $key:literal $(| $alias:literal)*, $v:literal, $doc:literal) => {
        $crate::Key { key: $key, aliases: &[$($alias),*], value: $v, default: true, doc: $doc, show: false }
    };
    ($key:literal $(| $alias:literal)*, $v:literal, $doc:literal) => {
        $crate::Key { key: $key, aliases: &[$($alias),*], value: $v, default: true, doc: $doc, show: true }
    };
}
/// `ex!(...)`: as `k!`, but the value is an example (no fixed default, or a path)
#[macro_export]
macro_rules! ex {
    (adv $key:literal $(| $alias:literal)*, $v:literal, $doc:literal) => {
        $crate::Key { key: $key, aliases: &[$($alias),*], value: $v, default: false, doc: $doc, show: false }
    };
    ($key:literal $(| $alias:literal)*, $v:literal, $doc:literal) => {
        $crate::Key { key: $key, aliases: &[$($alias),*], value: $v, default: false, doc: $doc, show: true }
    };
}

/// every key of the groups
pub fn keys(groups: &'static [Group]) -> impl Iterator<Item = &'static Key> {
    groups.iter().flat_map(|g| g.keys.iter())
}
/// the key (or alias) `name` of the groups
pub fn find(groups: &'static [Group], name: &str) -> Option<&'static Key> {
    keys(groups).find(|k| k.key == name || k.aliases.contains(&name))
}
/// every accepted name of the groups, aliases included, in table order
pub fn names(groups: &'static [Group]) -> Vec<&'static str> {
    keys(groups).flat_map(|k| std::iter::once(k.key).chain(k.aliases.iter().copied())).collect()
}
/// keys of the groups that only the full template writes
pub fn n_adv(groups: &[Group]) -> usize {
    groups.iter().flat_map(|g| g.keys.iter()).filter(|k| !k.show).count()
}

/// Column of the comments after a key.
pub const DOC_COL: usize = 33;
/// Longest comment line before it is wrapped.
pub const WRAP: usize = 118;

fn wrap(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let lead: String = line.chars().take_while(|c| *c == ' ').collect();
    for w in line.split(' ').filter(|w| !w.is_empty()) {
        if !cur.is_empty() && cur.len() + 1 + w.len() > WRAP {
            out.push(std::mem::take(&mut cur));
        }
        if cur.is_empty() {
            cur.push_str(if out.is_empty() { &lead } else { "" });
        } else {
            cur.push(' ');
        }
        cur.push_str(w);
    }
    if !cur.is_empty() || out.is_empty() {
        out.push(cur);
    }
    out
}

/// Lines of a doc: a doc with line breaks is laid out by its author and kept as it is; a one-line doc is wrapped.
fn doc_lines(doc: &str) -> Vec<String> {
    if doc.contains('\n') {
        doc.lines().map(|l| l.trim_end().to_string()).collect()
    } else {
        wrap(doc)
    }
}

/// One `key: value  # doc` entry. `commented`: the whole entry is a comment (`# ` in front, so removing it gives valid YAML);
/// `indent`: the indentation of the key inside its section.
pub fn entry(out: &mut String, commented: bool, indent: &str, key: &str, value: &str, doc: &str) {
    let c = if commented { "# " } else { "" };
    let (first, rest) = match value.split_once('\n') {
        Some((a, b)) => (a, Some(b)),
        None => (value, None),
    };
    let mut head = format!("{c}{indent}{key}:");
    if !first.is_empty() {
        head.push(' ');
        head.push_str(first);
    }
    let docs = doc_lines(doc);
    let mut it = docs.iter();
    match it.next() {
        Some(d) if !d.is_empty() => {
            let pad = DOC_COL.saturating_sub(head.len()).max(1);
            out.push_str(&format!("{head}{}# {d}\n", " ".repeat(pad)));
        }
        _ => out.push_str(&format!("{head}\n")),
    }
    for d in it {
        out.push_str(&format!("{:<DOC_COL$}# {d}\n", if commented { "#" } else { "" }));
    }
    if let Some(r) = rest {
        for l in r.lines() {
            out.push_str(&format!("{c}{indent}{l}\n"));
        }
    }
}

/// A comment block (`# text`), inside a commented section when `commented`.
pub fn note(out: &mut String, commented: bool, indent: &str, text: &str) {
    let c = if commented { "# " } else { "" };
    for l in doc_lines(text) {
        out.push_str(&format!("{c}{indent}# {l}\n").replace("# \n", "#\n"));
    }
}

/// The entries of a field table inside a section (indent two spaces). `all_active`: every field active and shown (the tests parse
/// this form); `section_active`: the section is active, so its active fields are written as lines.
pub fn fields(out: &mut String, all_active: bool, section_active: bool, fs: &[Field]) {
    for f in fs.iter().filter(|f| all_active || f.show) {
        entry(out, !(all_active || section_active && f.active), "  ", f.key, f.value, f.doc);
    }
}

/// The keys of settings groups inside a section, each group under its `# ---- title` line. `full`: also the `adv` keys;
/// `all_active`: every key as an active line, else as a comment that shows the default.
pub fn groups(out: &mut String, full: bool, all_active: bool, gs: &[Group]) {
    for g in gs {
        let ks: Vec<_> = g.keys.iter().filter(|k| full || all_active || k.show).collect();
        if ks.is_empty() {
            continue;
        }
        out.push_str(if all_active { "" } else { "#\n" });
        note(out, !all_active, "  ", &format!("---- {}", g.title));
        if !g.doc.is_empty() {
            note(out, !all_active, "  ", &g.doc.lines().map(|l| format!("     {l}")).collect::<Vec<_>>().join("\n"));
        }
        for k in ks {
            let doc = if k.default { k.doc.to_string() } else { format!("(example) {}", k.doc) };
            entry(out, !all_active, "  ", k.key, k.value, &doc);
        }
    }
}

/// A whole settings section: the doc above it, `name:` and its groups. The section line is active when `active`.
pub fn section(out: &mut String, name: &str, doc: &str, active: bool, full: bool, all_active: bool, gs: &[Group]) {
    out.push('\n');
    if !doc.is_empty() {
        note(out, false, "", doc);
    }
    entry(out, !(active || all_active), "", name, "", "");
    groups(out, full, all_active, gs);
}

/// A YAML scalar (or a list of scalars, joined by commas) as the text a setter takes. A key written without a value (`key:`, YAML null)
/// is the empty text: the template writes a key whose default is empty that way. A mapping of names to scalars or lists
/// (`{MI: [a, b], obese: c}`) is `MI=a|b,obese=c`.
pub fn yaml_scalar(v: &he_yml::Value) -> Option<String> {
    Some(match v {
        he_yml::Value::Mapping(m) => {
            let mut out = Vec::new();
            for (k, x) in m {
                let k = yaml_scalar(k)?;
                let x = match x {
                    he_yml::Value::Sequence(_) => yaml_scalar(x)?.replace(',', "|"),
                    he_yml::Value::Mapping(_) => return None,
                    _ => yaml_scalar(x)?,
                };
                out.push(format!("{k}={x}"));
            }
            out.join(",")
        }
        he_yml::Value::Null => String::new(),
        he_yml::Value::String(s) => s.clone(),
        he_yml::Value::Number(n) => n.to_string(),
        he_yml::Value::Bool(b) => b.to_string(),
        he_yml::Value::Sequence(q) => q
            .iter()
            .map(|x| match x {
                he_yml::Value::String(s) => s.clone(),
                other => he_yml::to_string(other).unwrap_or_default().trim().to_string(),
            })
            .collect::<Vec<_>>()
            .join(","),
    })
}

/// (key, value) pairs of a settings section, values as text.
pub fn section_pairs(m: &he_yml::Mapping, section: &str) -> Result<Vec<(String, String)>> {
    let mut v = Vec::new();
    for (k, x) in m {
        let k = k.as_str().ok_or_else(|| anyhow!("{section}: keys must be strings"))?;
        let x = yaml_scalar(x).ok_or_else(|| anyhow!("{section}: unsupported value for {k}: {x:?}"))?;
        v.push((k.to_string(), x));
    }
    Ok(v)
}

/// Applies the pairs of a section with a program's setter (`Ok(false)`: a key the program does not know). `strict`: an unknown key
/// is an error naming the known ones (the program owns the section alone); else it is returned for another reader.
pub fn apply(pairs: Vec<(String, String)>, section: &str, strict: bool, known: &dyn Fn() -> Vec<&'static str>, set: &mut dyn FnMut(&str, &str) -> Result<bool>) -> Result<Vec<(String, String)>> {
    let mut rest = Vec::new();
    for (k, v) in pairs {
        if !set(&k, &v)? {
            if strict {
                anyhow::bail!("{section}: unknown key '{k}'; known: {}", known().join(", "));
            }
            rest.push((k, v));
        }
    }
    Ok(rest)
}

/// Keys of a `#[derive(Yml)]` struct; tests compare them with the key tables.
pub fn yml_fields<T: he_yml::YmlKeys>() -> &'static [&'static str] {
    T::KEYS
}

#[cfg(test)]
mod tests {
    use super::*;

    static G: &[Group] = &[Group { title: "t", doc: "", keys: &[k!("a" | "aa", "1", "first"), ex!(adv "b", "/x", "second")] }];

    #[test]
    fn find_names_and_text() {
        assert_eq!(find(G, "aa").unwrap().key, "a");
        assert_eq!(names(G), vec!["a", "aa", "b"]);
        assert_eq!(n_adv(G), 1);
        let mut s = String::new();
        section(&mut s, "x", "", true, false, true, G);
        let v: he_yml::Value = he_yml::from_str(&s).unwrap();
        let pairs = section_pairs(v["x"].as_mapping().unwrap(), "x").unwrap();
        assert_eq!(pairs, vec![("a".to_string(), "1".to_string()), ("b".to_string(), "/x".to_string())]);
        let mut got = vec![];
        let rest = apply(pairs, "x", false, &|| names(G), &mut |k, v| {
            got.push((k.to_string(), v.to_string()));
            Ok(k == "a")
        })
        .unwrap();
        assert_eq!(rest.len(), 1);
    }
}
