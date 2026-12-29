//! `math = fast`, the GPU side: every f64 of the checked kernel becomes a pair of f32 (hi + lo, |lo| <= ulp(hi) / 2), its
//! operations calls of the prelude's `__p_*` (error-free transformations; Joldes, Muller, Popescu 2017). The buffers keep
//! f64 bits: a value is unpacked where it is read from one (`Col`, uniform, `Rag`, `Tab`, `Put`) and packed where it is
//! written to one (`Out`, `Put`), with integer operations, so the device needs neither f64 nor i64. Scratch holds pairs.
//! The CPU target is generated before this pass and runs the kernel in native f64.

use crate::ast::*;
use proc_macro::Span;

fn has(t: &Ty) -> bool {
    match t {
        Ty::F64 => true,
        Ty::Arr(e, _) => has(e),
        _ => false,
    }
}

fn two(t: Ty) -> Ty {
    Ty::Arr(Box::new(t), 2)
}

fn map(t: &Ty, leaf: &Ty) -> Ty {
    match t {
        Ty::F64 => two(leaf.clone()),
        Ty::Arr(e, n) => Ty::Arr(Box::new(map(e, leaf)), *n),
        t => t.clone(),
    }
}

/// the type of a value in the kernel
fn low(t: &Ty) -> Ty {
    map(t, &Ty::F32)
}

/// the type of a value in a buffer (the f64's two words)
fn raw(t: &Ty) -> Ty {
    map(t, &Ty::U32)
}

fn call(n: &str, args: Vec<Expr>, ty: Ty, sp: Span) -> Expr {
    Expr { k: EK::Call(n.to_string(), args), ty, sp }
}

fn idx(b: Expr, j: u32, ty: Ty) -> Expr {
    let sp = b.sp;
    Expr { k: EK::Index(Box::new(b), Box::new(Expr { k: EK::Int(j as u64), ty: Ty::U32, sp })), ty, sp }
}

fn flt(v: f32, sp: Span) -> Expr {
    Expr { k: EK::Float(format!("{v:e}")), ty: Ty::F32, sp }
}

/// buffer words (`b`: raw(t)) to pairs
fn unpack(b: Expr, t: &Ty) -> Expr {
    let sp = b.sp;
    match t {
        Ty::F64 => call("__p_unpack", vec![b], two(Ty::F32), sp),
        Ty::Arr(e, n) if has(e) => Expr { k: EK::List((0..*n).map(|j| unpack(idx(b.clone(), j, raw(e)), e)).collect()), ty: low(t), sp },
        _ => b,
    }
}

/// pairs (`v`: low(t), cheap to repeat unless a list) to buffer words
fn pack(v: Expr, t: &Ty) -> Expr {
    let sp = v.sp;
    match t {
        Ty::F64 => call("__p_pack", vec![v], two(Ty::U32), sp),
        Ty::Arr(e, n) if has(e) => {
            let k = match v.k {
                EK::List(vs) => EK::List(vs.into_iter().map(|x| pack(x, e)).collect()),
                EK::Rep(x, m) => EK::Rep(Box::new(pack(*x, e)), m),
                k => {
                    let v = Expr { k, ty: v.ty, sp };
                    EK::List((0..*n).map(|j| pack(idx(v.clone(), j, low(e)), e)).collect())
                }
            };
            Expr { k, ty: raw(t), sp }
        }
        _ => v,
    }
}

fn arith(op: Bin, sp: Span) -> Res<&'static str> {
    Ok(match op {
        Bin::Add => "__p_add",
        Bin::Sub => "__p_sub",
        Bin::Mul => "__p_mul",
        Bin::Div => "__p_div",
        _ => return err(sp, format!("`{}` on f64 is not available with math = fast", op.sym())),
    })
}

struct Cx<'a> {
    params: &'a [Param],
    locals: &'a mut Vec<Ty>,
    /// `Col` / uniform parameters holding f64: the local their pairs are in
    col: Vec<Option<usize>>,
}

impl Cx<'_> {
    fn all(&mut self, v: Vec<Expr>) -> Res<Vec<Expr>> {
        v.into_iter().map(|x| self.e(x)).collect()
    }

    fn e(&mut self, x: Expr) -> Res<Expr> {
        let Expr { k, ty, sp } = x;
        let lt = low(&ty);
        let pr = two(Ty::F32);
        let k = match k {
            EK::Float(s) if ty == Ty::F64 => {
                let v: f64 = s.parse().unwrap();
                let hi = v as f32;
                let lo = if hi.is_finite() { (v - hi as f64) as f32 } else { 0.0 };
                EK::List(vec![flt(hi, sp), flt(lo, sp)])
            }
            EK::Param(i) => match self.col.get(i).copied().flatten() {
                Some(id) => EK::Local(id),
                None => EK::Param(i),
            },
            EK::Bin(op, a, b) => {
                let wide = a.ty == Ty::F64;
                let (a, b) = (self.e(*a)?, self.e(*b)?);
                if !wide {
                    EK::Bin(op, Box::new(a), Box::new(b))
                } else {
                    return Ok(match op {
                        Bin::Lt => call("__p_lt", vec![a, b], Ty::Bool, sp),
                        Bin::Gt => call("__p_lt", vec![b, a], Ty::Bool, sp),
                        Bin::Le => call("__p_le", vec![a, b], Ty::Bool, sp),
                        Bin::Ge => call("__p_le", vec![b, a], Ty::Bool, sp),
                        Bin::Eq => call("__p_eq", vec![a, b], Ty::Bool, sp),
                        Bin::Ne => Expr { k: EK::Un(Un::Not, Box::new(call("__p_eq", vec![a, b], Ty::Bool, sp))), ty: Ty::Bool, sp },
                        op => call(arith(op, sp)?, vec![a, b], pr, sp),
                    });
                }
            }
            EK::Un(op, a) => {
                let wide = a.ty == Ty::F64;
                let a = self.e(*a)?;
                if wide {
                    return Ok(call("__p_neg", vec![a], pr, sp));
                }
                EK::Un(op, Box::new(a))
            }
            EK::Cast(a, to) => {
                let from = a.ty.clone();
                let a = self.e(*a)?;
                let int = |t: &Ty| match t {
                    Ty::I32 => "i32",
                    Ty::U32 => "u32",
                    Ty::I64 => "i64",
                    _ => "u64",
                };
                return Ok(match (&from, &to) {
                    (Ty::F64, Ty::F64) => a,
                    (Ty::F64, Ty::F32) => idx(a, 0, Ty::F32),
                    (Ty::F64, t) => call(&format!("__p_to_{}", int(t)), vec![a], to.clone(), sp),
                    (Ty::F32, Ty::F64) => Expr { k: EK::List(vec![a, flt(0.0, sp)]), ty: pr, sp },
                    (t, Ty::F64) => call(&format!("__p_from_{}", int(t)), vec![a], pr, sp),
                    _ => Expr { k: EK::Cast(Box::new(a), to), ty: lt, sp },
                });
            }
            EK::Index(b, i) => {
                let i = self.e(*i)?;
                if let EK::Param(p) = b.k {
                    match self.params[p].kind {
                        // an element in f64 bits
                        PK::Rag | PK::Tab | PK::Put { .. } if has(&ty) => return Ok(unpack(Expr { k: EK::Index(b, Box::new(i)), ty: raw(&ty), sp }, &ty)),
                        PK::Rag | PK::Tab | PK::Put { .. } | PK::Scr { .. } => return Ok(Expr { k: EK::Index(b, Box::new(i)), ty: lt, sp }),
                        _ => {}
                    }
                }
                EK::Index(Box::new(self.e(*b)?), Box::new(i))
            }
            EK::Method(r, m, args) => {
                if matches!((&r.k, &r.ty), (EK::Param(_), Ty::Unit)) {
                    return Ok(Expr { k: EK::Method(r, m, self.all(args)?), ty, sp });
                }
                let wide = r.ty == Ty::F64;
                let r = self.e(*r)?;
                let mut a = self.all(args)?;
                if !wide {
                    EK::Method(Box::new(r), m, a)
                } else {
                    return Ok(match m.as_str() {
                        "abs" | "sqrt" | "floor" | "ceil" => call(&format!("__p_{m}"), vec![r], pr, sp),
                        "min" | "max" => call(&format!("__p_{m}"), vec![r, a.remove(0)], pr, sp),
                        "clamp" => {
                            let lo = call("__p_max", vec![r, a.remove(0)], pr.clone(), sp);
                            call("__p_min", vec![lo, a.remove(0)], pr, sp)
                        }
                        "to_bits" => call("__p_bits64", vec![r], Ty::U64, sp),
                        _ => return err(sp, format!("`{m}` on f64 is not available with math = fast")),
                    });
                }
            }
            EK::Call(n, args) => {
                let a = self.all(args)?;
                let n = match n.as_str() {
                    "f64::from_bits" => "__p_of_bits64".to_string(),
                    // the prelude's f64 functions: their pair versions
                    s if s.starts_with("__") && s.ends_with("_f64") => format!("__p_{}", &s[2..s.len() - 4]),
                    _ => n,
                };
                EK::Call(n, a)
            }
            EK::If(c, x, y) => EK::If(Box::new(self.e(*c)?), self.block(x)?, self.block(y)?),
            EK::Rep(v, n) => EK::Rep(Box::new(self.e(*v)?), n),
            EK::List(v) => EK::List(self.all(v)?),
            k => k,
        };
        Ok(Expr { k, ty: lt, sp })
    }

    /// an assigned place; whether it is in a buffer (f64 bits)
    fn place(&mut self, x: Expr) -> Res<(Expr, bool)> {
        let Expr { k, ty, sp } = x;
        let (k, bits) = match k {
            EK::Param(i) => (EK::Param(i), true),
            EK::Index(b, i) => {
                let i = Box::new(self.e(*i)?);
                match (&b.k, &b.ty) {
                    (EK::Param(p), Ty::Unit) => (EK::Index(b.clone(), i), matches!(self.params[*p].kind, PK::Put { .. })),
                    _ => {
                        let (b, bits) = self.place(*b)?;
                        (EK::Index(Box::new(b), i), bits)
                    }
                }
            }
            k => (k, false),
        };
        Ok((Expr { k, ty: if bits { raw(&ty) } else { low(&ty) }, sp }, bits))
    }

    fn block(&mut self, b: Block) -> Res<Block> {
        let mut stmts = Vec::with_capacity(b.stmts.len());
        for s in b.stmts {
            self.stmt(s, &mut stmts)?;
        }
        let tail = match b.tail {
            Some(t) => Some(Box::new(self.e(*t)?)),
            None => None,
        };
        Ok(Block { stmts, tail })
    }

    fn stmt(&mut self, s: Stmt, out: &mut Vec<Stmt>) -> Res<()> {
        let st = match s {
            Stmt::Let { name, id, ty, init, sp } => Stmt::Let { name, id, ty: ty.as_ref().map(low), init: self.e(init)?, sp },
            Stmt::Assign { place, mut op, val } => {
                let pt = place.ty.clone();
                let sp = place.sp;
                let (p, bits) = self.place(place)?;
                let mut v = self.e(val)?;
                if pt == Ty::F64 {
                    if let Some(o) = op.take() {
                        let cur = if bits { unpack(p.clone(), &pt) } else { p.clone() };
                        v = call(arith(o, sp)?, vec![cur, v], two(Ty::F32), sp);
                    }
                }
                if bits && has(&pt) {
                    if matches!(pt, Ty::Arr(..)) && !matches!(v.k, EK::List(_) | EK::Rep(..) | EK::Local(_)) {
                        self.locals.push(low(&pt));
                        let id = self.locals.len() - 1;
                        out.push(Stmt::Let { name: "__t".into(), id, ty: None, init: v, sp });
                        v = Expr { k: EK::Local(id), ty: low(&pt), sp };
                    }
                    v = pack(v, &pt);
                }
                Stmt::Assign { place: p, op, val: v }
            }
            Stmt::If { cond, then, els } => Stmt::If {
                cond: self.e(cond)?,
                then: self.block(then)?,
                els: match els {
                    Some(b) => Some(self.block(b)?),
                    None => None,
                },
            },
            Stmt::While { cond, body } => Stmt::While { cond: self.e(cond)?, body: self.block(body)? },
            Stmt::Loop { body } => Stmt::Loop { body: self.block(body)? },
            Stmt::For { name, id, lo, hi, body, sp } => Stmt::For { name, id, lo: self.e(lo)?, hi: self.e(hi)?, body: self.block(body)?, sp },
            Stmt::Return(Some(x), sp) => Stmt::Return(Some(self.e(x)?), sp),
            Stmt::Expr(x) => Stmt::Expr(self.e(x)?),
            s => s,
        };
        out.push(st);
        Ok(())
    }
}

fn empty() -> Block {
    Block { stmts: Vec::new(), tail: None }
}

/// Lower the kernel and its own helpers (the first `npre` functions are the prelude, already in their device form).
pub fn lower(k: &mut Kernel, npre: usize) -> Res<()> {
    for f in k.fns.iter_mut().skip(npre) {
        f.locals = f.locals.iter().map(low).collect();
        for p in f.params.iter_mut() {
            p.1 = low(&p.1);
        }
        f.ret = low(&f.ret);
        let mut cx = Cx { params: &[], locals: &mut f.locals, col: Vec::new() };
        f.body = cx.block(std::mem::replace(&mut f.body, empty()))?;
    }
    k.locals = k.locals.iter().map(low).collect();
    let mut col = vec![None; k.params.len()];
    let mut head = Vec::new();
    for (i, p) in k.params.iter().enumerate() {
        if matches!(p.kind, PK::Col | PK::Uni) && has(&p.ty) {
            k.locals.push(low(&p.ty));
            let id = k.locals.len() - 1;
            col[i] = Some(id);
            let init = unpack(Expr { k: EK::Param(i), ty: raw(&p.ty), sp: p.sp }, &p.ty);
            head.push(Stmt::Let { name: p.name.clone(), id, ty: None, init, sp: p.sp });
        }
    }
    let mut cx = Cx { params: &k.params, locals: &mut k.locals, col };
    let body = cx.block(std::mem::replace(&mut k.body, empty()))?;
    head.extend(body.stmts);
    k.body = Block { stmts: head, tail: body.tail };
    for p in k.params.iter_mut() {
        p.ty = if matches!(p.kind, PK::Scr { .. }) { low(&p.ty) } else { raw(&p.ty) };
    }
    Ok(())
}
