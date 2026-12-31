//! `#[derive(Rec)]`: the code of `he_rec`'s traits for one type, written from its declaration.
//!
//! - A struct of named fields: `Cols` + `Col` + `Rec` + `Bin` (writing), and `ColIn` + `FromRec` + `FromBin` (reading) unless it has lifetime
//!   parameters (a borrowed row is written only). A field is a cell or a nested record (a column group); its column name is the field
//!   name, `#[rec("name")]` for a name that is not a Rust identifier, `#[rec(skip)]` for a field that is neither written nor read
//!   (it takes its `Default` on reading). Each type parameter is bound by the trait being implemented.
//! - An enum of unit variants: a cell (`Cell` + `FromCell` and their column impls) (the variant name, or `#[rec("name")]`) and `Bin` + `FromBin` (the variant
//!   number as `u32`).
//!
//! - A struct with `#[rec(columns)]` is a table held as columns (each field a `Vec<T>`, `Arr<T>`, `Box<[T]>` ... of one cell type
//!   `T: Elem`): `Columns` (every field one column, `#[rec(fmt = "fix:4")]` for a format other than the type's) + `Bin` + `FromBin`, so
//!   the same struct is a state and a table.
//!
//! `#[derive(Bin)]` writes the binary half only (a cache record whose fields are lists, maps ...; an enum kept in one).
//!
//! `#[derive(Yml)]`: `he_yml`'s `ToYml` + `FromYml` + `YmlKeys` for a struct of named fields (a key per field, `#[rec("key")]`,
//! `#[rec(skip)]`; a missing key takes the field of `Self::default()`, `#[rec(required)]` makes it an error; unknown keys are
//! ignored, an error under the container's `#[rec(strict)]`; fields written in order, `None` left out) or an enum of unit variants
//! (by name).
//!
//! `#[derive(Json)]`: `he_json`'s `ToJson` + `FromJson`, with the same attributes and rules (`None` is written as null).
//!
//! The input is parsed from the token stream directly: attributes, visibility, generics (lifetimes, types, consts, defaults, a
//! `where` clause) and the fields or variants; types are copied as they are written.
use proc_macro::{Delimiter, Group, Spacing, TokenStream, TokenTree};
use std::fmt::Write;

#[proc_macro_derive(Rec, attributes(rec))]
pub fn derive_rec(input: TokenStream) -> TokenStream {
    derive(input, true)
}

/// The binary half of `Rec` only: for records whose fields are not cells (lists, maps, ...), kept in caches.
#[proc_macro_derive(Bin, attributes(rec))]
pub fn derive_bin(input: TokenStream) -> TokenStream {
    derive(input, false)
}

/// he_yml's `ToYml` / `FromYml` / `YmlKeys`: config files.
#[proc_macro_derive(Yml, attributes(rec))]
pub fn derive_yml(input: TokenStream) -> TokenStream {
    let code = match parse(input) {
        Ok(item) => gen_yml(&item),
        Err(m) => format!("::core::compile_error!({m:?});"),
    };
    code.parse().expect("he_rec_derive: generated code parses")
}

/// he_json's `ToJson` / `FromJson`: messages and state files.
#[proc_macro_derive(Json, attributes(rec))]
pub fn derive_json(input: TokenStream) -> TokenStream {
    let code = match parse(input) {
        Ok(item) => gen_json(&item),
        Err(m) => format!("::core::compile_error!({m:?});"),
    };
    code.parse().expect("he_rec_derive: generated code parses")
}

fn derive(input: TokenStream, table: bool) -> TokenStream {
    let code = match parse(input) {
        Ok(item) => match &item.body {
            Body::Struct(fields) if item.columns => gen_columns(&item, fields) + &gen_struct(&item, fields, false),
            Body::Struct(fields) => gen_struct(&item, fields, table),
            Body::Enum(vars) => gen_enum(&item, vars, table),
        },
        Err(m) => format!("::core::compile_error!({m:?});"),
    };
    code.parse().expect("he_rec_derive: generated code parses")
}

// ------------------------------------------------------------------------------------------------ input

struct Field {
    ident: String,
    ty: String,
    name: String,
    skip: bool,
    fmt: Option<String>,
    required: bool,
}

#[derive(Default)]
struct Attrs {
    name: Option<String>,
    skip: bool,
    fmt: Option<String>,
    columns: bool,
    required: bool,
    strict: bool,
}

struct Variant {
    ident: String,
    name: String,
}

enum Body {
    Struct(Vec<Field>),
    Enum(Vec<Variant>),
}

enum Kind {
    Life,
    Type,
    Const,
}

struct Param {
    /// as declared, without a default (`'a: 'b`, `T: Clone`, `const N: usize`)
    decl: String,
    /// as used (`'a`, `T`, `N`)
    name: String,
    kind: Kind,
}

struct Item {
    name: String,
    columns: bool,
    strict: bool,
    params: Vec<Param>,
    /// the predicates of the `where` clause, ending with `,` when not empty
    preds: String,
    body: Body,
}

type R<T> = Result<T, String>;

fn is_punct(t: &TokenTree, c: char) -> bool {
    matches!(t, TokenTree::Punct(p) if p.as_char() == c)
}

fn is_ident(t: &TokenTree, s: &str) -> bool {
    matches!(t, TokenTree::Ident(i) if i.to_string() == s)
}

fn text(ts: &[TokenTree]) -> String {
    ts.iter().cloned().collect::<TokenStream>().to_string()
}

/// The pieces of `ts` between top-level commas; commas inside `<..>` belong to their piece (`->` is not a closing bracket).
fn split_commas(ts: &[TokenTree]) -> Vec<&[TokenTree]> {
    let mut out = Vec::new();
    let (mut depth, mut start) = (0i32, 0);
    for (i, t) in ts.iter().enumerate() {
        if let TokenTree::Punct(p) = t {
            match p.as_char() {
                '<' => depth += 1,
                '>' if !(i > 0 && matches!(&ts[i - 1], TokenTree::Punct(q) if q.as_char() == '-' && q.spacing() == Spacing::Joint)) => depth -= 1,
                ',' if depth == 0 => {
                    out.push(&ts[start..i]);
                    start = i + 1;
                }
                _ => {}
            }
        }
    }
    if start < ts.len() {
        out.push(&ts[start..]);
    }
    out
}

/// Attributes at `ts[*i..]`: the `#[rec(..)]` ones are read (a name literal, `skip`, `fmt = "tag"`, `columns`, `required`,
/// `strict`; comma separated), the others passed over.
fn attrs(ts: &[TokenTree], i: &mut usize, what: &str) -> R<Attrs> {
    let mut a = Attrs::default();
    while *i + 1 < ts.len() && is_punct(&ts[*i], '#') {
        let TokenTree::Group(g) = &ts[*i + 1] else { return Err(format!("he_rec: unexpected tokens in the attributes of {what}")) };
        *i += 2;
        let inner: Vec<TokenTree> = g.stream().into_iter().collect();
        if !(inner.len() == 2 && is_ident(&inner[0], "rec")) {
            continue;
        }
        let TokenTree::Group(args) = &inner[1] else { return Err(format!("he_rec: #[rec(..)] on {what}")) };
        let args: Vec<TokenTree> = args.stream().into_iter().collect();
        let lit = |l: &proc_macro::Literal| str_lit(&l.to_string()).ok_or_else(|| format!("he_rec: #[rec(..)] on {what}: a plain string"));
        for arg in split_commas(&args) {
            match arg {
                [TokenTree::Literal(l)] => a.name = Some(lit(l)?),
                [t] if is_ident(t, "skip") => a.skip = true,
                [t] if is_ident(t, "columns") => a.columns = true,
                [t] if is_ident(t, "required") => a.required = true,
                [t] if is_ident(t, "strict") => a.strict = true,
                [t, e, TokenTree::Literal(l)] if is_ident(t, "fmt") && is_punct(e, '=') => a.fmt = Some(lit(l)?),
                _ => return Err(format!("he_rec: #[rec(..)] on {what} takes \"name\", skip, fmt = \"tag\", columns, required or strict")),
            }
        }
    }
    Ok(a)
}

/// The text of a plain string literal (no escapes, not raw)
fn str_lit(s: &str) -> Option<String> {
    let t = s.strip_prefix('"')?.strip_suffix('"')?;
    (!t.contains('\\')).then(|| t.to_string())
}

fn skip_vis(ts: &[TokenTree], i: &mut usize) {
    if *i < ts.len() && is_ident(&ts[*i], "pub") {
        *i += 1;
        if matches!(ts.get(*i), Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Parenthesis) {
            *i += 1;
        }
    }
}

fn ident_at(ts: &[TokenTree], i: usize, what: &str) -> R<String> {
    match ts.get(i) {
        Some(TokenTree::Ident(x)) => Ok(x.to_string()),
        _ => Err(format!("he_rec: expected a name ({what})")),
    }
}

fn parse(input: TokenStream) -> R<Item> {
    let ts: Vec<TokenTree> = input.into_iter().collect();
    let mut i = 0;
    let Attrs { columns, strict, .. } = attrs(&ts, &mut i, "the type")?;
    skip_vis(&ts, &mut i);
    let kw = ident_at(&ts, i, "struct / enum")?;
    let name = ident_at(&ts, i + 1, "type")?;
    i += 2;
    let mut params = Vec::new();
    if i < ts.len() && is_punct(&ts[i], '<') {
        let start = i + 1;
        let mut depth = 1;
        while depth > 0 {
            i += 1;
            let t = ts.get(i).ok_or("he_rec: unclosed generics")?;
            if is_punct(t, '<') {
                depth += 1;
            } else if is_punct(t, '>') && !(is_punct(&ts[i - 1], '-')) {
                depth -= 1;
            }
        }
        for p in split_commas(&ts[start..i]) {
            params.push(param(p)?);
        }
        i += 1;
    }
    let mut preds = String::new();
    if i < ts.len() && is_ident(&ts[i], "where") {
        let start = i + 1;
        while i < ts.len() && !matches!(&ts[i], TokenTree::Group(g) if g.delimiter() == Delimiter::Brace) {
            i += 1;
        }
        let w = text(&ts[start..i]);
        if !w.trim().is_empty() {
            preds = if w.trim_end().ends_with(',') { w } else { w + "," };
        }
    }
    let body = match ts.get(i) {
        Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Brace => g,
        _ => return Err(format!("he_rec: {name} must be a struct of named fields or an enum of unit variants")),
    };
    let body = match kw.as_str() {
        "struct" => Body::Struct(fields(body)?),
        "enum" if params.is_empty() => Body::Enum(variants(body, &name)?),
        "enum" => return Err(format!("he_rec: enum {name}: no generics")),
        _ => return Err(format!("he_rec: {name}: only structs and enums")),
    };
    Ok(Item { name, columns, strict, params, preds, body })
}

fn param(p: &[TokenTree]) -> R<Param> {
    // drop a default (`T = X`, `const N: usize = 3`)
    let end = p.iter().position(|t| is_punct(t, '=')).unwrap_or(p.len());
    let p = &p[..end];
    let decl = text(p);
    match p {
        [TokenTree::Punct(q), TokenTree::Ident(x), ..] if q.as_char() == '\'' => Ok(Param { decl, name: format!("'{x}"), kind: Kind::Life }),
        [c, TokenTree::Ident(x), ..] if is_ident(c, "const") => Ok(Param { decl, name: x.to_string(), kind: Kind::Const }),
        [TokenTree::Ident(x), ..] => Ok(Param { decl, name: x.to_string(), kind: Kind::Type }),
        _ => Err(format!("he_rec: generic parameter `{decl}`")),
    }
}

fn fields(body: &Group) -> R<Vec<Field>> {
    let ts: Vec<TokenTree> = body.stream().into_iter().collect();
    let mut out = Vec::new();
    for f in split_commas(&ts) {
        let mut i = 0;
        let Attrs { name, skip, fmt, required, .. } = attrs(f, &mut i, "a field")?;
        skip_vis(f, &mut i);
        let ident = ident_at(f, i, "field")?;
        if !f.get(i + 1).is_some_and(|t| is_punct(t, ':')) || f.len() < i + 3 {
            return Err(format!("he_rec: field {ident}: expected `: Type`"));
        }
        let plain = ident.strip_prefix("r#").unwrap_or(&ident).to_string();
        out.push(Field { name: name.unwrap_or(plain), ty: text(&f[i + 2..]), ident, skip, fmt, required });
    }
    Ok(out)
}

fn variants(body: &Group, ty: &str) -> R<Vec<Variant>> {
    let ts: Vec<TokenTree> = body.stream().into_iter().collect();
    let mut out = Vec::new();
    for v in split_commas(&ts) {
        let mut i = 0;
        let name = attrs(v, &mut i, "a variant")?.name;
        let ident = ident_at(v, i, "variant")?;
        if matches!(v.get(i + 1), Some(TokenTree::Group(_))) {
            return Err(format!("he_rec: {ty}::{ident}: only unit variants"));
        }
        out.push(Variant { name: name.unwrap_or_else(|| ident.clone()), ident });
    }
    Ok(out)
}

// ------------------------------------------------------------------------------------------------ output

/// `impl<..> TRAIT for NAME<..> where .., T: TRAIT,` (each type parameter bound by `bound`)
fn head(item: &Item, tr: &str, bound: &str) -> String {
    head_in(item, "he_rec", tr, bound)
}

fn head_in(item: &Item, krate: &str, tr: &str, bound: &str) -> String {
    let decls: Vec<&str> = item.params.iter().map(|p| p.decl.as_str()).collect();
    let names: Vec<&str> = item.params.iter().map(|p| p.name.as_str()).collect();
    let mut s = format!("#[automatically_derived] impl<{}> ::{krate}::{tr} for {}<{}> where {}", decls.join(", "), item.name, names.join(", "), item.preds);
    for p in &item.params {
        if matches!(p.kind, Kind::Type) {
            let _ = write!(s, " {}: ::{krate}::{bound},", p.name);
        }
    }
    s
}

fn gen_struct(item: &Item, fields: &[Field], table: bool) -> String {
    let live: Vec<&Field> = fields.iter().filter(|f| !f.skip).collect();
    let read = !item.params.iter().any(|p| matches!(p.kind, Kind::Life));
    let mut s = String::new();

    if table {
        gen_table(item, &live, read, &mut s);
    }
    let bins: String = live.iter().map(|f| format!("::he_rec::Bin::put_bin(&self.{}, out);", f.ident)).collect();
    let _ = write!(s, "{} {{ #[allow(unused_variables)] fn put_bin(&self, out: &mut ::std::vec::Vec<u8>) {{ {bins} }} }}", head(item, "Bin", "Bin"));
    if !read {
        return s;
    }
    let inits: String = fields
        .iter()
        .map(|f| if f.skip { format!("{}: ::core::default::Default::default(),", f.ident) } else { format!("{}: ::he_rec::FromBin::get_bin(b)?,", f.ident) })
        .collect();
    let _ = write!(
        s,
        "{} {{ #[allow(unused_variables)] fn get_bin(b: &mut ::he_rec::BinIn<'_>) -> ::he_rec::Result<Self> {{ ::core::result::Result::Ok(Self {{ {inits} }}) }} }}",
        head(item, "FromBin", "FromBin")
    );
    s
}

/// `Columns` of a struct of columns: every live field one column
fn gen_columns(item: &Item, fields: &[Field]) -> String {
    let cols: String = fields
        .iter()
        .filter(|f| !f.skip)
        .map(|f| {
            let fmt = match &f.fmt {
                Some(t) => format!("::he_rec::fmt_tag({t:?})"),
                None => format!("::he_rec::elem_fmt(&self.{}[..])", f.ident),
            };
            format!("({:?}, {fmt}, ::he_rec::Elem::col_ref(&self.{}[..])),", f.name, f.ident)
        })
        .collect();
    format!(
        "{} {{ fn columns(&self) -> ::std::vec::Vec<(&'static str, ::he_rec::Fmt, ::he_rec::ColRef<'_>)> {{ ::std::vec![{cols}] }} }}",
        head(item, "Columns", "Elem")
    )
}

fn gen_table(item: &Item, live: &[&Field], read: bool, s: &mut String) {
    let width: String = live.iter().map(|f| format!(" + <{} as ::he_rec::Col>::WIDTH", f.ty)).collect();
    let names: String = live.iter().map(|f| format!("<{} as ::he_rec::Col>::names({:?}, out);", f.ty, f.name)).collect();
    let fmts: String = live.iter().map(|f| format!("<{} as ::he_rec::Col>::fmts(out);", f.ty)).collect();
    let puts: String = live.iter().map(|f| format!("::he_rec::Cols::put_cols(&self.{}, row);", f.ident)).collect();
    let _ = write!(s, "{} {{ #[allow(unused_variables)] fn put_cols(&self, row: &mut ::he_rec::Row) {{ {puts} }} }}", head(item, "Cols", "Cols"));
    let _ = write!(
        s,
        "{} {{ const WIDTH: usize = 0usize{width}; \
         #[allow(unused_variables)] fn names(_: &'static str, out: &mut ::std::vec::Vec<&'static str>) {{ {names} }} \
         #[allow(unused_variables)] fn fmts(out: &mut ::std::vec::Vec<::he_rec::Fmt>) {{ {fmts} }} }}",
        head(item, "Col", "Col")
    );
    let _ = write!(s, "{} {{}}", head(item, "Rec", "Col"));
    if !read {
        return;
    }

    let sets: String = live
        .iter()
        .map(|f| {
            format!(
                "if i < <{t} as ::he_rec::Col>::WIDTH {{ return ::he_rec::ColIn::set_col(&mut self.{}, i, s); }} \
                 let i = i - <{t} as ::he_rec::Col>::WIDTH;",
                f.ident,
                t = f.ty
            )
        })
        .collect();
    let _ = write!(
        s,
        "{} {{ #[allow(unused_variables)] fn set_col(&mut self, i: usize, s: &[u8]) -> ::he_rec::Result<()> {{ {sets} ::core::result::Result::Ok(()) }} }}",
        head(item, "ColIn", "ColIn")
    );
    let _ = write!(s, "{} {{}}", head(item, "FromRec", "ColIn"));
}

fn gen_enum(item: &Item, vars: &[Variant], table: bool) -> String {
    let n = &item.name;
    let puts: String = vars.iter().map(|v| format!("{n}::{} => {:?}.as_bytes(),", v.ident, v.name)).collect();
    let gets: String = vars.iter().map(|v| format!("x if x == {:?}.as_bytes() => ::core::result::Result::Ok({n}::{}),", v.name, v.ident)).collect();
    let names: String = vars.iter().map(|v| format!("{n}::{} => {:?},", v.ident, v.name)).collect();
    let nums: String = vars.iter().enumerate().map(|(k, v)| format!("{n}::{} => {k}u32,", v.ident)).collect();
    let back: String = vars.iter().enumerate().map(|(k, v)| format!("{k}u32 => ::core::result::Result::Ok({n}::{}),", v.ident)).collect();
    let cell = if table {
        format!(
            "::he_rec::cell_cols!({n}); ::he_rec::elem_cells!({n}); \
             #[automatically_derived] impl ::he_rec::Cell for {n} {{ \
                 fn put(&self, out: &mut ::std::vec::Vec<u8>) {{ out.extend_from_slice(match self {{ {puts} }}) }} \
                 fn put_col(&self, c: &mut ::he_rec::ColData) {{ c.str(match self {{ {names} }}) }} \
                 fn fmt() -> ::he_rec::Fmt {{ ::he_rec::Fmt::Str }} \
                 fn fmt_of(&self) -> ::he_rec::Fmt {{ ::he_rec::Fmt::Str }} }} \
             #[automatically_derived] impl ::he_rec::FromCell for {n} {{ fn get(s: &[u8]) -> ::he_rec::Result<Self> {{ match s {{ {gets} \
                 x => ::core::result::Result::Err(::he_rec::Error::bad({n:?}, x)) }} }} }}"
        )
    } else {
        String::new()
    };
    format!(
        "{cell} \
         #[automatically_derived] impl ::he_rec::Bin for {n} {{ fn put_bin(&self, out: &mut ::std::vec::Vec<u8>) {{ \
             out.extend_from_slice(&(match self {{ {nums} }}).to_le_bytes()) }} }} \
         #[automatically_derived] impl ::he_rec::FromBin for {n} {{ fn get_bin(b: &mut ::he_rec::BinIn<'_>) -> ::he_rec::Result<Self> {{ \
             match <u32 as ::he_rec::FromBin>::get_bin(b)? {{ {back} k => ::core::result::Result::Err(::he_rec::Error::msg(::std::format!(\"{n}: no variant {{k}}\"))) }} }} }}"
    )
}

// ------------------------------------------------------------------------------------------------ yml

fn gen_yml(item: &Item) -> String {
    const Y: &str = "::he_yml";
    let n = &item.name;
    let read = !item.params.iter().any(|p| matches!(p.kind, Kind::Life));
    let mut s = String::new();
    let (keys, to, from) = match &item.body {
        Body::Struct(fields) => {
            let live: Vec<&Field> = fields.iter().filter(|f| !f.skip).collect();
            let keys: String = live.iter().map(|f| format!("{:?},", f.name)).collect();
            let puts: String = live.iter().map(|f| format!("{Y}::__private::put(&mut m, {:?}, &self.{});", f.name, f.ident)).collect();
            let to = format!("let mut m = {Y}::Mapping::with_capacity({}); {puts} {Y}::Value::Mapping(m)", live.len());
            let gets: String = live
                .iter()
                .map(|f| {
                    let none = if f.required { format!("return ::core::result::Result::Err({Y}::__private::missing(at, {:?}))", f.name) } else { "{}".into() };
                    format!(
                        "match m.get({k:?}) {{ ::core::option::Option::Some(x) => d.{} = {Y}::FromYml::from_yml(x, &at.key({k:?}))?, ::core::option::Option::None => {none} }}",
                        f.ident,
                        k = f.name
                    )
                })
                .collect();
            let strict = if item.strict { format!("{Y}::__private::strict(m, at, <Self as {Y}::YmlKeys>::KEYS)?;") } else { String::new() };
            let from = format!(
                "let m = {Y}::__private::map(v, at)?; {strict} \
                 let mut d: Self = ::core::default::Default::default(); {gets} ::core::result::Result::Ok(d)"
            );
            (keys, to, from)
        }
        Body::Enum(vars) => {
            let keys: String = vars.iter().map(|v| format!("{:?},", v.name)).collect();
            let names: String = vars.iter().map(|v| format!("{n}::{} => {:?},", v.ident, v.name)).collect();
            let to = format!("{Y}::Value::String(::std::string::String::from(match self {{ {names} }}))");
            let arms: String = vars.iter().map(|v| format!("{:?} => ::core::result::Result::Ok({n}::{}),", v.name, v.ident)).collect();
            let from = format!(
                "let x = {Y}::__private::name(v, at)?; match &*x {{ {arms} x => ::core::result::Result::Err({Y}::__private::variant(at, x, <Self as {Y}::YmlKeys>::KEYS)) }}"
            );
            (keys, to, from)
        }
    };
    let _ = write!(s, "{} {{ const KEYS: &'static [&'static str] = &[{keys}]; }}", head_in(item, "he_yml", "YmlKeys", "ToYml"));
    let _ = write!(s, "{} {{ #[allow(unused_mut)] fn to_yml(&self) -> {Y}::Value {{ {to} }} }}", head_in(item, "he_yml", "ToYml", "ToYml"));
    if read {
        let _ = write!(
            s,
            "{} {{ #[allow(unused_variables, unused_mut)] fn from_yml(v: &{Y}::Value, at: &{Y}::Path<'_>) -> {Y}::Result<Self> {{ {from} }} }}",
            head_in(item, "he_yml", "FromYml", "FromYml")
        );
    }
    s
}

// ------------------------------------------------------------------------------------------------ json

fn gen_json(item: &Item) -> String {
    const J: &str = "::he_json";
    let n = &item.name;
    let read = !item.params.iter().any(|p| matches!(p.kind, Kind::Life));
    let (to, from) = match &item.body {
        Body::Struct(fields) => {
            let live: Vec<&Field> = fields.iter().filter(|f| !f.skip).collect();
            let keys: String = live.iter().map(|f| format!("{:?},", f.name)).collect();
            let puts: String = live.iter().map(|f| format!("m.insert({:?}, {J}::ToJson::to_json(&self.{}));", f.name, f.ident)).collect();
            let to = format!("let mut m = {J}::Map::with_capacity({}); {puts} {J}::Value::Object(m)", live.len());
            let gets: String = live
                .iter()
                .map(|f| {
                    let none = if f.required { format!("return ::core::result::Result::Err({J}::__private::missing({:?}))", f.name) } else { "{}".into() };
                    format!(
                        "match m.get_mut({k:?}) {{ ::core::option::Option::Some(x) => d.{} = {J}::FromJson::from_json(x.take()).map_err(|e| e.under({k:?}))?, \
                         ::core::option::Option::None => {none} }}",
                        f.ident,
                        k = f.name
                    )
                })
                .collect();
            let strict = if item.strict { format!("{J}::__private::strict(&m, &[{keys}])?;") } else { String::new() };
            let from = format!(
                "let mut m = {J}::__private::object(v)?; {strict} \
                 let mut d: Self = ::core::default::Default::default(); {gets} ::core::result::Result::Ok(d)"
            );
            (to, from)
        }
        Body::Enum(vars) => {
            let keys: String = vars.iter().map(|v| format!("{:?},", v.name)).collect();
            let names: String = vars.iter().map(|v| format!("{n}::{} => {:?},", v.ident, v.name)).collect();
            let to = format!("{J}::Value::String(::std::string::String::from(match self {{ {names} }}))");
            let arms: String = vars.iter().map(|v| format!("{:?} => ::core::result::Result::Ok({n}::{}),", v.name, v.ident)).collect();
            let from = format!("let x = {J}::__private::name(v)?; match x.as_str() {{ {arms} x => ::core::result::Result::Err({J}::__private::variant(x, &[{keys}])) }}");
            (to, from)
        }
    };
    let mut s = String::new();
    let _ = write!(s, "{} {{ #[allow(unused_mut)] fn to_json(&self) -> {J}::Value {{ {to} }} }}", head_in(item, "he_json", "ToJson", "ToJson"));
    if read {
        let _ = write!(
            s,
            "{} {{ #[allow(unused_variables, unused_mut)] fn from_json(v: {J}::Value) -> {J}::Result<Self> {{ {from} }} }}",
            head_in(item, "he_json", "FromJson", "FromJson")
        );
    }
    s
}
