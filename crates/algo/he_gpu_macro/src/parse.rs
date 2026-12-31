//! Tokens -> ast: the kernel function (signature + body) and nested helper functions.

use crate::ast::*;
use proc_macro::{Delimiter, Span, TokenStream, TokenTree};

#[derive(Clone)]
pub enum T {
    Id(String, Span),
    /// an operator / punctuation, joint characters merged (`<=`, `+=`, `..`, `::`)
    P(String, Span),
    Lit(String, Span),
    G(Delimiter, Vec<T>, Span),
}

impl T {
    pub fn sp(&self) -> Span {
        match self {
            T::Id(_, s) | T::P(_, s) | T::Lit(_, s) | T::G(_, _, s) => *s,
        }
    }
}

const OPS: &[&str] = &[
    "<<=", ">>=", "..=", "&&", "||", "==", "!=", "<=", ">=", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "<<", ">>", "..", "->", "::", "=>",
];

pub fn flatten(ts: TokenStream) -> Vec<T> {
    let mut out = Vec::new();
    let mut run = String::new();
    let mut run_sp: Option<Span> = None;
    let flush = |run: &mut String, sp: &mut Option<Span>, out: &mut Vec<T>| {
        let s = std::mem::take(run);
        let sp = sp.take().unwrap_or_else(Span::call_site);
        let mut i = 0;
        while i < s.len() {
            let op = OPS.iter().find(|o| s[i..].starts_with(**o)).map_or(&s[i..i + 1], |o| *o);
            out.push(T::P(op.to_string(), sp));
            i += op.len();
        }
    };
    for tt in ts {
        match tt {
            TokenTree::Punct(p) => {
                if run.is_empty() {
                    run_sp = Some(p.span());
                }
                run.push(p.as_char());
                if p.spacing() == proc_macro::Spacing::Alone {
                    flush(&mut run, &mut run_sp, &mut out);
                }
            }
            other => {
                if !run.is_empty() {
                    flush(&mut run, &mut run_sp, &mut out);
                }
                match other {
                    TokenTree::Ident(i) => out.push(T::Id(i.to_string(), i.span())),
                    TokenTree::Literal(l) => out.push(T::Lit(l.to_string(), l.span())),
                    TokenTree::Group(g) => {
                        // invisible groups (macro fragments) are transparent
                        if g.delimiter() == Delimiter::None {
                            out.extend(flatten(g.stream()));
                        } else {
                            out.push(T::G(g.delimiter(), flatten(g.stream()), g.span()));
                        }
                    }
                    TokenTree::Punct(_) => unreachable!(),
                }
            }
        }
    }
    if !run.is_empty() {
        flush(&mut run, &mut run_sp, &mut out);
    }
    out
}

pub struct P<'a> {
    t: &'a [T],
    i: usize,
    end: Span,
}

impl<'a> P<'a> {
    pub fn new(t: &'a [T], end: Span) -> Self {
        P { t, i: 0, end }
    }
    pub fn done(&self) -> bool {
        self.i >= self.t.len()
    }
    fn peek(&self) -> Option<&'a T> {
        self.t.get(self.i)
    }
    fn peek2(&self) -> Option<&'a T> {
        self.t.get(self.i + 1)
    }
    fn sp(&self) -> Span {
        self.peek().map_or(self.end, T::sp)
    }
    fn next(&mut self) -> Option<&'a T> {
        let t = self.t.get(self.i);
        self.i += 1;
        t
    }
    fn is_p(&self, s: &str) -> bool {
        matches!(self.peek(), Some(T::P(p, _)) if p == s)
    }
    fn is_id(&self, s: &str) -> bool {
        matches!(self.peek(), Some(T::Id(p, _)) if p == s)
    }
    fn eat_p(&mut self, s: &str) -> bool {
        let y = self.is_p(s);
        if y {
            self.i += 1;
        }
        y
    }
    fn eat_id(&mut self, s: &str) -> bool {
        let y = self.is_id(s);
        if y {
            self.i += 1;
        }
        y
    }
    fn want_p(&mut self, s: &str) -> Res<()> {
        if self.eat_p(s) {
            Ok(())
        } else {
            err(self.sp(), format!("expected `{s}`"))
        }
    }
    fn ident(&mut self) -> Res<(String, Span)> {
        match self.next() {
            Some(T::Id(s, sp)) => Ok((s.clone(), *sp)),
            Some(t) => err(t.sp(), "expected a name"),
            None => err(self.end, "expected a name"),
        }
    }
    fn group(&mut self, d: Delimiter) -> Res<(&'a [T], Span)> {
        match self.next() {
            Some(T::G(dd, v, sp)) if *dd == d => Ok((v, *sp)),
            Some(t) => err(t.sp(), format!("expected {}", delim(d))),
            None => err(self.end, format!("expected {}", delim(d))),
        }
    }
    /// items separated by `sep` (trailing allowed)
    fn list<X>(t: &'a [T], end: Span, sep: &str, mut f: impl FnMut(&mut P<'a>) -> Res<X>) -> Res<Vec<X>> {
        let mut p = P::new(t, end);
        let mut out = Vec::new();
        while !p.done() {
            out.push(f(&mut p)?);
            if !p.done() {
                p.want_p(sep)?;
            }
        }
        Ok(out)
    }
}

fn delim(d: Delimiter) -> &'static str {
    match d {
        Delimiter::Parenthesis => "`( )`",
        Delimiter::Bracket => "`[ ]`",
        Delimiter::Brace => "`{ }`",
        Delimiter::None => "a group",
    }
}

pub fn ty(p: &mut P) -> Res<Ty> {
    if let Some(T::G(Delimiter::Bracket, inner, sp)) = p.peek() {
        p.i += 1;
        let mut q = P::new(inner, *sp);
        let e = ty(&mut q)?;
        q.want_p(";")?;
        let n = match q.next() {
            Some(T::Lit(l, s)) => lit_int(l, *s)?.0 as u32,
            _ => return err(*sp, "array length: an integer literal"),
        };
        return Ok(Ty::Arr(Box::new(e), n));
    }
    let (n, sp) = p.ident()?;
    Ok(match n.as_str() {
        "bool" => Ty::Bool,
        "i32" => Ty::I32,
        "u32" => Ty::U32,
        "f32" => Ty::F32,
        "i64" => Ty::I64,
        "u64" => Ty::U64,
        "f64" => Ty::F64,
        "u8" => Ty::U8,
        "u16" => Ty::U16,
        _ => return err(sp, format!("type `{n}` is not in the kernel subset (bool i32 u32 f32 i64 u64 f64 u8 u16 [T; N])")),
    })
}

fn lit_int(s: &str, sp: Span) -> Res<(u64, Ty)> {
    let s = s.replace('_', "");
    let sufs = [("u32", Ty::U32), ("i32", Ty::I32), ("u64", Ty::U64), ("i64", Ty::I64), ("u16", Ty::U16), ("u8", Ty::U8)];
    let (num, t) = sufs.into_iter().find(|(suf, _)| s.ends_with(suf)).map_or((s.as_str(), Ty::ILit), |(suf, t)| (&s[..s.len() - suf.len()], t));
    let v = if let Some(h) = num.strip_prefix("0x") {
        u64::from_str_radix(h, 16)
    } else if let Some(b) = num.strip_prefix("0b") {
        u64::from_str_radix(b, 2)
    } else {
        num.parse()
    };
    v.map(|v| (v, t)).or_else(|_| err(sp, "bad integer literal"))
}

fn literal(s: &str, sp: Span) -> Res<Expr> {
    let f = s.replace('_', "");
    let is_hex = f.starts_with("0x") || f.starts_with("0b");
    if !is_hex && (f.contains('.') || f.contains('e') || f.contains('E') || f.ends_with("f32") || f.ends_with("f64")) {
        let (num, t) = if let Some(n) = f.strip_suffix("f32") {
            (n, Ty::F32)
        } else if let Some(n) = f.strip_suffix("f64") {
            (n, Ty::F64)
        } else {
            (f.as_str(), Ty::FLit)
        };
        if num.parse::<f64>().is_err() {
            return err(sp, "bad float literal");
        }
        return Ok(Expr { k: EK::Float(num.to_string()), ty: t, sp });
    }
    let (v, t) = lit_int(s, sp)?;
    Ok(Expr { k: EK::Int(v), ty: t, sp })
}

fn e(k: EK, sp: Span) -> Expr {
    Expr { k, ty: Ty::Unit, sp }
}

fn bin_op(s: &str) -> Option<(Bin, u8)> {
    Some(match s {
        "||" => (Bin::LOr, 1),
        "&&" => (Bin::LAnd, 2),
        "==" => (Bin::Eq, 3),
        "!=" => (Bin::Ne, 3),
        "<" => (Bin::Lt, 3),
        "<=" => (Bin::Le, 3),
        ">" => (Bin::Gt, 3),
        ">=" => (Bin::Ge, 3),
        "|" => (Bin::Or, 4),
        "^" => (Bin::Xor, 5),
        "&" => (Bin::And, 6),
        "<<" => (Bin::Shl, 7),
        ">>" => (Bin::Shr, 7),
        "+" => (Bin::Add, 8),
        "-" => (Bin::Sub, 8),
        "*" => (Bin::Mul, 9),
        "/" => (Bin::Div, 9),
        "%" => (Bin::Rem, 9),
        _ => return None,
    })
}

pub fn expr(p: &mut P) -> Res<Expr> {
    expr_prec(p, 1)
}

fn expr_prec(p: &mut P, min: u8) -> Res<Expr> {
    let mut lhs = unary(p)?;
    loop {
        if p.is_id("as") && min <= 10 {
            let sp = p.sp();
            p.i += 1;
            let t = ty(p)?;
            lhs = e(EK::Cast(Box::new(lhs), t), sp);
            continue;
        }
        let Some(T::P(s, sp)) = p.peek() else { break };
        let Some((op, prec)) = bin_op(s) else { break };
        if prec < min {
            break;
        }
        p.i += 1;
        let rhs = expr_prec(p, prec + 1)?;
        lhs = e(EK::Bin(op, Box::new(lhs), Box::new(rhs)), *sp);
    }
    Ok(lhs)
}

fn unary(p: &mut P) -> Res<Expr> {
    let sp = p.sp();
    if p.eat_p("-") {
        return Ok(e(EK::Un(Un::Neg, Box::new(unary(p)?)), sp));
    }
    if p.eat_p("!") {
        return Ok(e(EK::Un(Un::Not, Box::new(unary(p)?)), sp));
    }
    postfix(p)
}

fn postfix(p: &mut P) -> Res<Expr> {
    let mut x = primary(p)?;
    loop {
        if let Some(T::G(Delimiter::Bracket, inner, sp)) = p.peek() {
            p.i += 1;
            let mut q = P::new(inner, *sp);
            let i = expr(&mut q)?;
            if !q.done() {
                return err(q.sp(), "unexpected token in index");
            }
            x = e(EK::Index(Box::new(x), Box::new(i)), *sp);
            continue;
        }
        if p.is_p(".") {
            p.i += 1;
            let (m, sp) = p.ident()?;
            let (args, gsp) = p.group(Delimiter::Parenthesis)?;
            let a = P::list(args, gsp, ",", expr)?;
            x = e(EK::Method(Box::new(x), m, a), sp);
            continue;
        }
        break;
    }
    Ok(x)
}

fn primary(p: &mut P) -> Res<Expr> {
    let sp = p.sp();
    match p.next() {
        Some(T::Lit(l, sp)) => literal(l, *sp),
        Some(T::Id(s, sp)) => match s.as_str() {
            "true" => Ok(Expr { k: EK::Bool(true), ty: Ty::Bool, sp: *sp }),
            "false" => Ok(Expr { k: EK::Bool(false), ty: Ty::Bool, sp: *sp }),
            "if" => {
                let (c, t, f) = if_parts(p)?;
                match f {
                    Some(f) => Ok(e(EK::If(Box::new(c), t, f), *sp)),
                    None => err(*sp, "an `if` used as a value needs an `else`"),
                }
            }
            _ => {
                let mut name = s.clone();
                while p.is_p("::") {
                    p.i += 1;
                    name.push_str("::");
                    name.push_str(&p.ident()?.0);
                }
                if let Some(T::G(Delimiter::Parenthesis, args, gsp)) = p.peek() {
                    p.i += 1;
                    let a = P::list(args, *gsp, ",", expr)?;
                    return Ok(e(EK::Call(name, a), *sp));
                }
                if name.contains("::") {
                    return err(*sp, "paths are not in the kernel subset (only calls such as f32::from_bits(x))");
                }
                Ok(e(EK::Name(name), *sp))
            }
        },
        Some(T::G(Delimiter::Parenthesis, inner, gsp)) => {
            let mut q = P::new(inner, *gsp);
            let x = expr(&mut q)?;
            if !q.done() {
                return err(q.sp(), "tuples are not in the kernel subset");
            }
            Ok(x)
        }
        Some(T::G(Delimiter::Bracket, inner, gsp)) => {
            let mut q = P::new(inner, *gsp);
            let first = expr(&mut q)?;
            if q.eat_p(";") {
                let n = match q.next() {
                    Some(T::Lit(l, s)) => lit_int(l, *s)?.0 as u32,
                    _ => return err(*gsp, "array length: an integer literal"),
                };
                return Ok(e(EK::Rep(Box::new(first), n), *gsp));
            }
            let mut v = vec![first];
            while q.eat_p(",") {
                if q.done() {
                    break;
                }
                v.push(expr(&mut q)?);
            }
            if !q.done() {
                return err(q.sp(), "expected `,` or `]`");
            }
            Ok(e(EK::List(v), *gsp))
        }
        Some(T::G(Delimiter::Brace, _, gsp)) => err(*gsp, "block expressions are not in the kernel subset"),
        Some(t) => err(t.sp(), "expected an expression"),
        None => err(sp, "expected an expression"),
    }
}

/// after `if`: condition, then-block, optional else (an `else if` chain is nested)
fn if_parts(p: &mut P) -> Res<(Expr, Block, Option<Block>)> {
    // the condition runs up to the brace group
    let start = p.i;
    let mut j = start;
    while j < p.t.len() && !matches!(p.t[j], T::G(Delimiter::Brace, ..)) {
        j += 1;
    }
    if j == p.t.len() {
        return err(p.sp(), "expected `{` after the condition");
    }
    let mut q = P::new(&p.t[start..j], p.t[j].sp());
    let c = expr(&mut q)?;
    if !q.done() {
        return err(q.sp(), "unexpected token in the condition");
    }
    p.i = j;
    let (b, sp) = p.group(Delimiter::Brace)?;
    let then = block(b, sp)?;
    let els = if p.eat_id("else") {
        if p.is_id("if") {
            let isp = p.sp();
            p.i += 1;
            let (c2, t2, f2) = if_parts(p)?;
            // an else-if chain is a block holding one `if`: the block's value when every branch has one, else a statement
            let valued = t2.tail.is_some() && f2.as_ref().is_some_and(|f| f.tail.is_some());
            Some(if valued {
                Block { stmts: vec![], tail: Some(Box::new(Expr { k: EK::If(Box::new(c2), t2, f2.unwrap()), ty: Ty::Unit, sp: isp })) }
            } else {
                Block { stmts: vec![Stmt::If { cond: c2, then: t2, els: f2 }], tail: None }
            })
        } else {
            let (b, sp) = p.group(Delimiter::Brace)?;
            Some(block(b, sp)?)
        }
    } else {
        None
    };
    Ok((c, then, els))
}

pub fn block(t: &[T], end: Span) -> Res<Block> {
    let mut p = P::new(t, end);
    let mut stmts = Vec::new();
    let mut tail = None;
    while !p.done() {
        if p.eat_p(";") {
            continue;
        }
        let sp = p.sp();
        if p.eat_id("let") {
            let _mutable = p.eat_id("mut");
            let (name, _) = p.ident()?;
            let ty_ = if p.eat_p(":") { Some(ty(&mut p)?) } else { None };
            p.want_p("=")?;
            let init = expr(&mut p)?;
            p.want_p(";")?;
            stmts.push(Stmt::Let { name, id: 0, ty: ty_, init, sp });
            continue;
        }
        if p.is_id("fn") {
            return err(sp, "helper functions go at the top of the kernel body");
        }
        if p.eat_id("if") {
            let (cond, then, els) = if_parts(&mut p)?;
            // the last thing of a block, with a value in every branch: the block's value
            if p.done() && then.tail.is_some() && els.as_ref().is_some_and(|b| b.tail.is_some()) {
                tail = Some(Box::new(Expr { k: EK::If(Box::new(cond), then, els.unwrap()), ty: Ty::Unit, sp }));
                break;
            }
            stmts.push(Stmt::If { cond, then, els });
            continue;
        }
        if p.eat_id("while") {
            let start = p.i;
            let mut j = start;
            while j < t.len() && !matches!(t[j], T::G(Delimiter::Brace, ..)) {
                j += 1;
            }
            if j == t.len() {
                return err(sp, "expected `{`");
            }
            let mut q = P::new(&t[start..j], t[j].sp());
            let cond = expr(&mut q)?;
            p.i = j;
            let (b, bsp) = p.group(Delimiter::Brace)?;
            stmts.push(Stmt::While { cond, body: block(b, bsp)? });
            continue;
        }
        if p.eat_id("loop") {
            let (b, bsp) = p.group(Delimiter::Brace)?;
            stmts.push(Stmt::Loop { body: block(b, bsp)? });
            continue;
        }
        if p.eat_id("for") {
            let (name, nsp) = p.ident()?;
            if !p.eat_id("in") {
                return err(p.sp(), "expected `in`");
            }
            let start = p.i;
            let mut j = start;
            while j < t.len() && !matches!(t[j], T::G(Delimiter::Brace, ..)) {
                j += 1;
            }
            if j == t.len() {
                return err(sp, "expected `{`");
            }
            let mut q = P::new(&t[start..j], t[j].sp());
            let lo = expr_prec(&mut q, 1)?;
            if !q.eat_p("..") {
                return err(q.sp(), "a `for` runs over a range `a..b`");
            }
            let hi = expr(&mut q)?;
            if !q.done() {
                return err(q.sp(), "a `for` runs over a range `a..b`");
            }
            p.i = j;
            let (b, bsp) = p.group(Delimiter::Brace)?;
            stmts.push(Stmt::For { name, id: 0, lo, hi, body: block(b, bsp)?, sp: nsp });
            continue;
        }
        if p.eat_id("break") {
            stmts.push(Stmt::Break);
            continue;
        }
        if p.eat_id("continue") {
            stmts.push(Stmt::Continue);
            continue;
        }
        if p.eat_id("return") {
            let v = if p.done() || p.is_p(";") { None } else { Some(expr(&mut p)?) };
            stmts.push(Stmt::Return(v, sp));
            continue;
        }
        let x = expr(&mut p)?;
        let assign = match p.peek() {
            Some(T::P(s, _)) if s == "=" => Some(None),
            Some(T::P(s, _)) if s.len() >= 2 && s.ends_with('=') && !matches!(s.as_str(), "==" | "!=" | "<=" | ">=") => bin_op(&s[..s.len() - 1]).map(|(b, _)| Some(b)),
            _ => None,
        };
        if let Some(op) = assign {
            p.i += 1;
            let val = expr(&mut p)?;
            stmts.push(Stmt::Assign { place: x, op, val });
            if !p.done() {
                p.want_p(";")?;
            }
            continue;
        }
        if p.done() {
            tail = Some(Box::new(x));
            break;
        }
        p.want_p(";")?;
        stmts.push(Stmt::Expr(x));
    }
    Ok(Block { stmts, tail })
}

/// `fn name(params) -> ret { body }` from the item tokens; the body's leading `fn` items are the helpers.
pub fn kernel(t: &[T], end: Span) -> Res<Kernel> {
    let mut p = P::new(t, end);
    let mut vis = Vec::new();
    while !p.is_id("fn") {
        match p.next() {
            Some(x) => vis.push(x.clone()),
            None => return err(end, "expected a function"),
        }
    }
    let vis_ts = vis_tokens(&vis);
    let sp = p.sp();
    p.i += 1;
    let (name, _) = p.ident()?;
    let (args, asp) = p.group(Delimiter::Parenthesis)?;
    let params = P::list(args, asp, ",", param)?;
    if p.is_p("->") {
        return err(p.sp(), "a kernel returns through `Out<T>` parameters");
    }
    let (b, bsp) = p.group(Delimiter::Brace)?;
    // helpers first: `fn` items at the head of the body
    let mut q = P::new(b, bsp);
    let mut fns = Vec::new();
    while q.is_id("fn") {
        fns.push(helper(&mut q)?);
    }
    let mut body = block(&b[q.i..], bsp)?;
    let mut params = params;
    // `give_back()`: the item ends and goes to the CPU, through a hidden output word
    if give_back(&mut body) {
        params.push(Param { name: BACK.into(), kind: PK::Out, ty: Ty::U32, sp });
    }
    Ok(Kernel { name, fast: false, vis: vis_ts, params, body, fns, locals: Vec::new(), sp })
}

/// the hidden output of a kernel that gives back
pub const BACK: &str = "__back";

fn is_give_back(x: &Expr) -> bool {
    matches!(&x.k, EK::Call(n, a) if n == "give_back" && a.is_empty())
}

/// `give_back()` statements to `__back = 1; return;`, in the kernel's body (helpers cannot give back); whether there was one
fn give_back(b: &mut Block) -> bool {
    let mut any = false;
    if b.tail.as_ref().is_some_and(|t| is_give_back(t)) {
        let t = b.tail.take().unwrap();
        b.stmts.push(Stmt::Expr(*t));
    }
    let mut out = Vec::with_capacity(b.stmts.len());
    for mut st in std::mem::take(&mut b.stmts) {
        match &mut st {
            Stmt::Expr(x) if is_give_back(x) => {
                let sp = x.sp;
                out.push(Stmt::Assign { place: e(EK::Name(BACK.into()), sp), op: None, val: Expr { k: EK::Int(1), ty: Ty::U32, sp } });
                out.push(Stmt::Return(None, sp));
                any = true;
                continue;
            }
            Stmt::If { then, els, .. } => {
                any |= give_back(then);
                if let Some(x) = els {
                    any |= give_back(x);
                }
            }
            Stmt::While { body, .. } | Stmt::Loop { body } | Stmt::For { body, .. } => any |= give_back(body),
            _ => {}
        }
        out.push(st);
    }
    b.stmts = out;
    any
}

fn vis_tokens(v: &[T]) -> TokenStream {
    // only `pub` / `pub(crate)` are expected before `fn`
    let s: String = v
        .iter()
        .map(|t| match t {
            T::Id(s, _) => format!("{s} "),
            T::G(Delimiter::Parenthesis, inner, _) => format!("({}) ", inner.iter().map(|x| if let T::Id(s, _) = x { s.clone() } else { String::new() }).collect::<Vec<_>>().join("")),
            _ => String::new(),
        })
        .collect();
    s.parse().unwrap_or_default()
}

/// a run of `fn` items (the prelude)
pub fn helpers(t: &[T], end: Span) -> Res<Vec<Fn>> {
    let mut p = P::new(t, end);
    let mut out = Vec::new();
    while !p.done() {
        out.push(helper(&mut p)?);
    }
    Ok(out)
}

fn helper(p: &mut P) -> Res<Fn> {
    let sp = p.sp();
    p.i += 1;
    let (name, _) = p.ident()?;
    let (args, asp) = p.group(Delimiter::Parenthesis)?;
    let params = P::list(args, asp, ",", |q| {
        let (n, _) = q.ident()?;
        q.want_p(":")?;
        Ok((n, ty(q)?, 0usize))
    })?;
    let ret = if p.eat_p("->") { ty(p)? } else { Ty::Unit };
    let (b, bsp) = p.group(Delimiter::Brace)?;
    Ok(Fn { name, params, ret, body: block(b, bsp)?, sp, locals: Vec::new() })
}

/// tokens back to source text (host expressions in attributes and `Put` lengths)
fn text(t: &[T]) -> String {
    t.iter()
        .map(|x| match x {
            T::Id(s, _) | T::P(s, _) | T::Lit(s, _) => s.clone(),
            T::G(d, inner, _) => {
                let (a, b) = match d {
                    Delimiter::Parenthesis => ("(", ")"),
                    Delimiter::Bracket => ("[", "]"),
                    Delimiter::Brace => ("{", "}"),
                    Delimiter::None => ("", ""),
                };
                format!("{a}{}{b}", text(inner))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn param(p: &mut P) -> Res<Param> {
    let (name, sp) = p.ident()?;
    p.want_p(":")?;
    let wrap = match p.peek() {
        Some(T::Id(s, _)) if matches!(s.as_str(), "Rag" | "Col" | "Tab" | "Out" | "Put" | "Scr" | "Acc") && matches!(p.peek2(), Some(T::P(x, _)) if x == "<") => Some(s.clone()),
        _ => None,
    };
    let Some(w) = wrap else {
        let t = ty(p)?;
        return Ok(Param { name, kind: PK::Uni, ty: t, sp });
    };
    p.i += 2;
    let t = ty(p)?;
    let kind = match w.as_str() {
        "Rag" => PK::Rag,
        "Col" => PK::Col,
        "Tab" => PK::Tab,
        "Out" => PK::Out,
        "Acc" => PK::Acc,
        "Put" => {
            p.want_p(",")?;
            let at = p.i;
            while !matches!(p.peek(), Some(T::P(x, _)) if x == ">") {
                if p.next().is_none() {
                    return err(sp, "Put<T, len>: expected `>`");
                }
            }
            if p.i == at {
                return err(sp, "Put<T, len>: the length, an expression over the item's parameters");
            }
            PK::Put { len: text(&p.t[at..p.i]) }
        }
        _ => {
            p.want_p(",")?;
            let (by, _) = p.ident()?;
            let add = if p.eat_p(",") {
                match p.next() {
                    Some(T::Lit(l, s)) => lit_int(l, *s)?.0 as u32,
                    _ => return err(sp, "Scr<T, rag, n>: n an integer literal"),
                }
            } else {
                0
            };
            PK::Scr { by, add }
        }
    };
    if !p.eat_p(">") {
        // `>>` / `>=` closing two generics are not expected here
        return err(p.sp(), "expected `>`");
    }
    Ok(Param { name, kind, ty: t, sp })
}
