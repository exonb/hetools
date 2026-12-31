//! Schemas: data structures defined in text, read at run time by viewers
//! and turned into Rust by [`gen_rust`] (call it from a `build.rs`).
//!
//! ```text
//! schema sjc 1                       # name and version (block format); `schema x 1 off32`: u32 offsets
//! table junction "Splice junctions"  # a table: equal-length columns
//!   chrom   u32   ref(chrom)         # row number in another table
//!   strand  u8    enum(unknown=0, plus=1, minus=2)
//!   motif   str                      # text: offsets + byte pool
//!   per     u32[samples]             # rows x samples matrix
//!   exons   list(u32)                # variable-length list per row
//! table chrom
//!   name    str
//! ```
//!
//! Types: u8 u16 u32 u64 i32 i64 f32 f64 bool str bytes, `T[dim]`, `list(T)`.
//! Physical columns: `<table>.<field>` (plus `<table>.<field>.off` for str,
//! bytes and lists); per block `.schema` (this text), `.rows` (rows of each
//! table, in order) and `.dims` (each dimension, in order of first use).

use std::fmt::Write as _;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Base {
    U8,
    U16,
    U32,
    U64,
    I32,
    I64,
    F32,
    F64,
    Bool,
}

impl Base {
    fn of(s: &str) -> Option<Base> {
        Some(match s {
            "u8" => Base::U8,
            "u16" => Base::U16,
            "u32" => Base::U32,
            "u64" => Base::U64,
            "i32" => Base::I32,
            "i64" => Base::I64,
            "f32" => Base::F32,
            "f64" => Base::F64,
            "bool" => Base::Bool,
            _ => return None,
        })
    }

    pub fn rust(self) -> &'static str {
        match self {
            Base::U8 | Base::Bool => "u8",
            Base::U16 => "u16",
            Base::U32 => "u32",
            Base::U64 => "u64",
            Base::I32 => "i32",
            Base::I64 => "i64",
            Base::F32 => "f32",
            Base::F64 => "f64",
        }
    }

    /// `he_block::ColTy` variant name.
    pub fn col_ty(self) -> &'static str {
        match self {
            Base::U8 | Base::Bool => "U8",
            Base::U16 => "U16",
            Base::U32 => "U32",
            Base::U64 => "U64",
            Base::I32 => "I32",
            Base::I64 => "I64",
            Base::F32 => "F32",
            Base::F64 => "F64",
        }
    }

    pub fn width(self) -> usize {
        match self {
            Base::U8 | Base::Bool => 1,
            Base::U16 => 2,
            Base::U32 | Base::I32 | Base::F32 => 4,
            Base::U64 | Base::I64 | Base::F64 => 8,
        }
    }

    fn int(self) -> bool {
        !matches!(self, Base::F32 | Base::F64 | Base::Bool)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shape {
    One,
    Mat(String),
    List,
    Str,
    Bytes,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    pub name: String,
    pub base: Base,
    pub shape: Shape,
    pub enums: Vec<(String, u64)>,
    pub refs: Option<String>,
    pub doc: String,
}

impl Field {
    /// Whether the field has an offsets column.
    pub fn offsets(&self) -> bool {
        matches!(self.shape, Shape::List | Shape::Str | Shape::Bytes)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Table {
    pub name: String,
    pub doc: String,
    pub fields: Vec<Field>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Schema {
    pub name: String,
    pub version: u32,
    /// `u32` offsets for str / bytes / list columns (header option `off32`; pools under 4 GiB)
    pub off32: bool,
    pub tables: Vec<Table>,
    pub dims: Vec<String>,
}

fn ident(s: &str) -> bool {
    !["self", "super", "crate"].contains(&s)
        && !s.is_empty()
        && s.len() <= 24
        && s.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
        && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Name of the column holding a field's values.
pub fn col_name(t: &str, f: &str) -> String {
    format!("{t}.{f}")
}

pub fn off_name(t: &str, f: &str) -> String {
    format!("{t}.{f}.off")
}

/// Split a field line into tokens, keeping `(...)` groups whole.
fn tokens(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut depth = 0;
    for c in s.chars() {
        match c {
            '(' => {
                depth += 1;
                cur.push(c);
            }
            ')' => {
                depth -= 1;
                cur.push(c);
            }
            c if c.is_whitespace() && depth == 0 => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn inside<'a>(tok: &'a str, head: &str) -> Option<&'a str> {
    tok.strip_prefix(head)?.strip_prefix('(')?.strip_suffix(')')
}

/// Split a `#` comment (outside quotes) off a line.
fn split_comment(raw: &str) -> (&str, &str) {
    let mut quoted = false;
    for (i, c) in raw.char_indices() {
        match c {
            '"' => quoted = !quoted,
            '#' if !quoted => return (&raw[..i], raw[i + 1..].trim()),
            _ => {}
        }
    }
    (raw, "")
}

/// Split `"doc"` off the end of a line.
fn doc_of(s: &str) -> (&str, String) {
    match s.find('"') {
        Some(i) => (&s[..i], s[i..].trim().trim_matches('"').to_string()),
        None => (s, String::new()),
    }
}

pub fn parse(text: &str) -> Result<Schema, String> {
    let mut name = None;
    let mut off32 = false;
    let mut tables: Vec<Table> = Vec::new();
    let mut dims: Vec<String> = Vec::new();
    for (n, raw) in text.lines().enumerate() {
        let at = |m: String| format!("line {}: {m}", n + 1);
        let (code, comment) = split_comment(raw);
        let comment = comment.to_string();
        let line = code.trim();
        if line.is_empty() {
            continue;
        }
        let indented = code.starts_with([' ', '\t']);
        let (body, doc) = doc_of(line);
        let doc = if doc.is_empty() { comment } else { doc };
        let t = tokens(body);
        if !indented {
            match t.as_slice() {
                [kw, sname, ver, opt @ ..] if kw == "schema" && name.is_none() => {
                    if !ident(sname) {
                        return Err(at(format!("bad schema name {sname:?}")));
                    }
                    let v = ver.parse::<u32>().map_err(|_| at(format!("bad version {ver:?}")))?;
                    off32 = match opt {
                        [] => false,
                        [o] if o == "off32" => true,
                        _ => return Err(at(format!("bad schema options {opt:?}"))),
                    };
                    name = Some((sname.clone(), v));
                }
                [kw, tname] if kw == "table" => {
                    if !ident(tname) || tables.iter().any(|x| &x.name == tname) {
                        return Err(at(format!("bad or repeated table name {tname:?}")));
                    }
                    tables.push(Table { name: tname.clone(), doc, fields: Vec::new() });
                }
                _ => return Err(at(format!("expected `schema NAME VERSION` first, then `table NAME`: {line:?}"))),
            }
            continue;
        }
        let Some(table) = tables.last_mut() else { return Err(at("field outside a table".into())) };
        let [fname, ty, mods @ ..] = t.as_slice() else { return Err(at(format!("field needs a name and a type: {line:?}"))) };
        if !ident(fname) || table.fields.iter().any(|f| &f.name == fname) {
            return Err(at(format!("bad or repeated field name {fname:?}")));
        }
        let (base, shape) = if ty == "str" {
            (Base::U8, Shape::Str)
        } else if ty == "bytes" {
            (Base::U8, Shape::Bytes)
        } else if let Some(inner) = inside(ty, "list") {
            (Base::of(inner).ok_or_else(|| at(format!("bad list type {inner:?}")))?, Shape::List)
        } else if let Some((b, d)) = ty.strip_suffix(']').and_then(|x| x.split_once('[')) {
            if !ident(d) {
                return Err(at(format!("bad dimension {d:?}")));
            }
            if !dims.iter().any(|x| x == d) {
                dims.push(d.to_string());
            }
            (Base::of(b).ok_or_else(|| at(format!("bad type {b:?}")))?, Shape::Mat(d.to_string()))
        } else {
            (Base::of(ty).ok_or_else(|| at(format!("bad type {ty:?}")))?, Shape::One)
        };
        let mut f = Field { name: fname.clone(), base, shape, enums: Vec::new(), refs: None, doc };
        for m in mods {
            if let Some(list) = inside(m, "enum") {
                if !base.int() {
                    return Err(at("enum needs an integer type".into()));
                }
                for item in list.split(',') {
                    let (k, v) = item.split_once('=').ok_or_else(|| at(format!("enum item {item:?} is not NAME=VALUE")))?;
                    let v = v.trim().parse::<u64>().map_err(|_| at(format!("bad enum value in {item:?}")))?;
                    f.enums.push((k.trim().to_string(), v));
                }
            } else if let Some(r) = inside(m, "ref") {
                if !base.int() {
                    return Err(at("ref needs an integer type".into()));
                }
                f.refs = Some(r.trim().to_string());
            } else {
                return Err(at(format!("unknown modifier {m:?}")));
            }
        }
        table.fields.push(f);
    }
    let (name, version) = name.ok_or("missing `schema NAME VERSION`")?;
    if tables.is_empty() || tables.iter().any(|t| t.fields.is_empty()) {
        return Err("every schema needs tables and every table fields".into());
    }
    for t in &tables {
        for f in &t.fields {
            if let Some(r) = f.refs.as_ref().filter(|r| !tables.iter().any(|x| &x.name == *r)) {
                return Err(format!("{}.{}: ref to unknown table {r:?}", t.name, f.name));
            }
            if off_name(&t.name, &f.name).len() > 32 {
                return Err(format!("{}.{}: column name longer than 32 bytes", t.name, f.name));
            }
        }
    }
    Ok(Schema { name, version, off32, tables, dims })
}

const KEYWORDS: &[&str] = &[
    "abstract", "as", "async", "await", "become", "box", "break", "const", "continue", "do", "dyn", "else", "enum", "extern",
    "false", "final", "fn", "for", "gen", "if", "impl", "in", "let", "loop", "macro", "match", "mod", "move", "mut", "override",
    "priv", "pub", "ref", "return", "static", "struct", "trait", "true", "try", "type", "typeof", "unsafe", "unsized", "use",
    "virtual", "where", "while", "yield",
];

/// A name as a Rust identifier: keywords become raw identifiers (`r#ref`).
fn id(s: &str) -> String {
    if KEYWORDS.contains(&s) { format!("r#{s}") } else { s.to_string() }
}

fn camel(s: &str) -> String {
    s.split('_').filter(|p| !p.is_empty()).map(|p| p[..1].to_ascii_uppercase() + &p[1..]).collect()
}

/// Rust for a schema: size and plan, read and write views, enum constants.
pub fn gen_rust(text: &str) -> Result<String, String> {
    let s = parse(text)?;
    let mut o = String::new();
    let w = &mut o;
    let _ = writeln!(w, "// Generated by he_block::schema from schema {} v{}; do not edit.", s.name, s.version);
    let _ = writeln!(w, "#[allow(dead_code, unused_imports, clippy::all)]\npub mod {} {{", s.name);
    let _ = writeln!(w, "    use he_block::{{self as block, BlockError, BlockHead, ColTy}};");
    let _ = writeln!(w, "    use he_block::cols::*;");
    let _ = writeln!(w, "    pub const NAME: &str = {:?};\n    pub const VERSION: u32 = {};", s.name, s.version);
    let _ = writeln!(w, "    pub const SCHEMA: &str = {text:?};");
    for t in &s.tables {
        for f in t.fields.iter().filter(|f| !f.enums.is_empty()) {
            let _ = writeln!(w, "    pub mod {}_{} {{", t.name, f.name);
            for (k, v) in &f.enums {
                let _ = writeln!(w, "        pub const {}: {} = {v};", k.to_ascii_uppercase(), f.base.rust());
            }
            let _ = writeln!(w, "    }}");
        }
    }

    // sizes
    for t in &s.tables {
        let _ = writeln!(w, "    #[derive(Clone, Debug, Default)]\n    pub struct {}Size {{\n        pub rows: u64,", camel(&t.name));
        for f in t.fields.iter().filter(|f| f.offsets()) {
            let _ = writeln!(w, "        /// total items (bytes for text) of `{}`\n        pub {}: u64,", f.name, id(&f.name));
        }
        let _ = writeln!(w, "    }}");
    }
    let _ = writeln!(w, "    #[derive(Clone, Debug, Default)]\n    pub struct Size {{");
    for t in &s.tables {
        let _ = writeln!(w, "        pub {}: {}Size,", id(&t.name), camel(&t.name));
    }
    for d in &s.dims {
        let _ = writeln!(w, "        pub {}: u64,", id(d));
    }
    let _ = writeln!(w, "    }}");

    // physical columns in plan order: (name, ty, count expr)
    let mut cols: Vec<(String, &str, String)> = vec![
        (".schema".into(), "Bytes", "SCHEMA.len() as u64".into()),
        (".rows".into(), "U64", s.tables.len().to_string()),
        (".dims".into(), "U64", s.dims.len().to_string()),
    ];
    for t in &s.tables {
        for f in &t.fields {
            let rows = format!("s.{}.rows", id(&t.name));
            match &f.shape {
                Shape::One => cols.push((col_name(&t.name, &f.name), f.base.col_ty(), rows)),
                Shape::Mat(d) => cols.push((col_name(&t.name, &f.name), f.base.col_ty(), format!("{rows} * s.{}", id(d)))),
                _ => {
                    cols.push((off_name(&t.name, &f.name), if s.off32 { "U32" } else { "U64" }, format!("{rows} + 1")));
                    let ty = if f.shape == Shape::List { f.base.col_ty() } else { "Bytes" };
                    cols.push((col_name(&t.name, &f.name), ty, format!("s.{}.{}", id(&t.name), id(&f.name))));
                }
            }
        }
    }
    let _ = writeln!(w, "    /// Lay out a block of this schema.");
    let _ = writeln!(w, "    pub fn plan(s: &Size, ident: [u8; 32]) -> Result<BlockHead, BlockError> {{");
    let _ = writeln!(w, "        block::plan(NAME, VERSION, s.{}.rows, ident, &[", id(&s.tables[0].name));
    for (n, ty, cnt) in &cols {
        let _ = writeln!(w, "            ({n:?}, ColTy::{ty}, {cnt}),");
    }
    let _ = writeln!(w, "        ])\n    }}");

    // views
    let offt = if s.off32 { "u32" } else { "u64" };
    for (m, life) in [("", "&'a "), ("Mut", "&'a mut ")] {
        for t in &s.tables {
            let _ = writeln!(w, "    pub struct {}{m}<'a> {{\n        pub rows: usize,", camel(&t.name));
            for f in &t.fields {
                let r = f.base.rust();
                let ty = match &f.shape {
                    Shape::One => format!("{life}[{r}]"),
                    Shape::Mat(_) => format!("Mat{m}<'a, {r}>"),
                    Shape::List => format!("Lists{m}<'a, {r}, {offt}>"),
                    _ => format!("Strs{m}<'a, {offt}>"),
                };
                let _ = writeln!(w, "        pub {}: {ty},", id(&f.name));
            }
            let _ = writeln!(w, "    }}");
        }
        let _ = writeln!(w, "    pub struct Block{m}<'a> {{");
        for t in &s.tables {
            let _ = writeln!(w, "        pub {}: {}{m}<'a>,", id(&t.name), camel(&t.name));
        }
        let _ = writeln!(w, "    }}");
    }

    // read
    let _ = writeln!(w, "    fn col<'a, T: block::Elem>(h: &BlockHead, b: &'a [u8], n: &str) -> Result<&'a [T], BlockError> {{");
    let _ = writeln!(w, "        block::view(b, h.col(n).ok_or_else(|| BlockError::Col(n.to_string()))?)\n    }}");
    let _ = writeln!(w, "    /// Read views of a block of this schema (no copy).");
    let _ = writeln!(w, "    pub fn read<'a>(h: &BlockHead, b: &'a [u8]) -> Result<Block<'a>, BlockError> {{");
    let _ = writeln!(w, "        if h.format != NAME || h.fver != VERSION {{\n            return Err(BlockError::Name(format!(\"{{}} v{{}}\", h.format, h.fver)));\n        }}");
    let _ = writeln!(w, "        let rows: &[u64] = col(h, b, \".rows\")?;\n        let dims: &[u64] = col(h, b, \".dims\")?;");
    let _ = writeln!(w, "        if rows.len() != {} || dims.len() != {} {{\n            return Err(BlockError::Col(\".rows\".into()));\n        }}", s.tables.len(), s.dims.len());
    let _ = writeln!(w, "        Ok(Block {{");
    for (ti, t) in s.tables.iter().enumerate() {
        let _ = writeln!(w, "            {}: {} {{\n                rows: rows[{ti}] as usize,", id(&t.name), camel(&t.name));
        for f in &t.fields {
            let c = col_name(&t.name, &f.name);
            let v = match &f.shape {
                Shape::One => format!("col(h, b, {c:?})?"),
                Shape::Mat(d) => {
                    let di = s.dims.iter().position(|x| x == d).unwrap_or(0);
                    format!("Mat::new(col(h, b, {c:?})?, dims[{di}] as usize, {c:?})?")
                }
                _ => format!("Lists::new(col(h, b, {:?})?, col(h, b, {c:?})?, {c:?})?", off_name(&t.name, &f.name)),
            };
            let _ = writeln!(w, "                {}: {v},", id(&f.name));
        }
        let _ = writeln!(w, "            }},");
    }
    let _ = writeln!(w, "        }})\n    }}");

    // write
    let _ = writeln!(w, "    /// Write the schema columns and return writable views; `h` comes from [`plan`] with the same `s`.");
    let _ = writeln!(w, "    pub fn write<'a>(h: &BlockHead, b: &'a mut [u8], s: &Size) -> Result<BlockMut<'a>, BlockError> {{");
    let _ = writeln!(w, "        if h.cols.len() != {} {{\n            return Err(BlockError::Col(\"layout\".into()));\n        }}", cols.len());
    let _ = writeln!(w, "        let mut it = h.cols_mut(b)?.into_iter().zip(&h.cols);");
    let _ = writeln!(w, "        let mut next = |n: &str| match it.next() {{\n            Some((b, c)) if c.name == n => Ok((b, c)),\n            _ => Err(BlockError::Col(n.to_string())),\n        }};");
    let _ = writeln!(w, "        next(\".schema\")?.0.copy_from_slice(SCHEMA.as_bytes());");
    let rows: Vec<String> = s.tables.iter().map(|t| format!("s.{}.rows", id(&t.name))).collect();
    let dims: Vec<String> = s.dims.iter().map(|d| format!("s.{}", id(d))).collect();
    let _ = writeln!(w, "        let (rb, rc) = next(\".rows\")?;\n        block::cast_mut::<u64>(rc, rb)?.copy_from_slice(&[{}]);", rows.join(", "));
    let _ = writeln!(w, "        let (db, dc) = next(\".dims\")?;\n        block::cast_mut::<u64>(dc, db)?.copy_from_slice(&[{}]);", dims.join(", "));
    for t in &s.tables {
        for f in &t.fields {
            let c = col_name(&t.name, &f.name);
            let r = f.base.rust();
            let v = match &f.shape {
                Shape::One => format!("{{ let (b, c) = next({c:?})?; block::cast_mut::<{r}>(c, b)? }}"),
                Shape::Mat(d) => format!("{{ let (b, c) = next({c:?})?; MatMut::new(block::cast_mut::<{r}>(c, b)?, s.{} as usize, {c:?})? }}", id(d)),
                _ => format!(
                    "{{ let (ob, oc) = next({:?})?; let (b, c) = next({c:?})?; ListsMut::new(block::cast_mut::<{offt}>(oc, ob)?, block::cast_mut::<{r}>(c, b)?, {c:?})? }}",
                    off_name(&t.name, &f.name)
                ),
            };
            let _ = writeln!(w, "        let {}_{} = {v};", t.name, f.name);
        }
    }
    let _ = writeln!(w, "        Ok(BlockMut {{");
    for t in &s.tables {
        let _ = writeln!(w, "            {}: {}Mut {{\n                rows: s.{}.rows as usize,", id(&t.name), camel(&t.name), id(&t.name));
        for f in &t.fields {
            let _ = writeln!(w, "                {}: {}_{},", id(&f.name), t.name, f.name);
        }
        let _ = writeln!(w, "            }},");
    }
    let _ = writeln!(w, "        }})\n    }}\n}}");
    Ok(o)
}

/// For `build.rs`: generate every `*.hs` in `dir` into `$OUT_DIR/<file>.rs`.
pub fn build(dir: &str) {
    let out = std::env::var("OUT_DIR").expect("OUT_DIR is set by cargo");
    println!("cargo:rerun-if-changed={dir}");
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("{dir}: {e}"))
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "hs"))
        .collect();
    files.sort();
    for p in files {
        println!("cargo:rerun-if-changed={}", p.display());
        let text = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
        let code = gen_rust(&text).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
        let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("schema");
        std::fs::write(std::path::Path::new(&out).join(format!("{stem}.rs")), code).expect("write generated schema");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: &str = r#"schema demo 1
table seq "numbers"   # rows
  x     u64
  kind  u8   enum(a=0, b=1)
  grid  u32[k]
  name  str  "a label"
  tags  list(u32)
  chr   u32  ref(names)
table names
  name  str
"#;

    #[test]
    fn parses() {
        let s = parse(T).unwrap();
        assert_eq!((s.name.as_str(), s.version, s.dims.clone()), ("demo", 1, vec!["k".to_string()]));
        let f = &s.tables[0].fields;
        assert_eq!(f[1].enums, vec![("a".into(), 0), ("b".into(), 1)]);
        assert_eq!(f[2].shape, Shape::Mat("k".into()));
        assert_eq!(f[3].doc, "a label");
        assert_eq!(f[4].shape, Shape::List);
        assert_eq!(f[5].refs.as_deref(), Some("names"));
        assert_eq!(s.tables[0].doc, "numbers");
        assert!(gen_rust(T).unwrap().contains("pub fn write<'a>"));
    }

    #[test]
    fn rejects() {
        for bad in [
            "table t\n  x u8\n",
            "schema s 1\n  x u8\n",
            "schema s 1\ntable t\n  x u9\n",
            "schema s 1\ntable t\n  x u8\n  x u8\n",
            "schema s 1\ntable t\n  x f64 enum(a=1)\n",
            "schema s 1\ntable t\n  x u32 ref(nope)\n",
            "schema s 1\ntable t\n  x u32 bogus\n",
            "schema s 1\ntable t\n",
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }
}
