//! Types: every expression gets its type, names resolve to locals / parameters, literals settle to the type their context
//! wants (else i32 / f32), and everything outside the subset is an error at its span.

use crate::ast::*;
use proc_macro::Span;

struct Cx<'a> {
    params: &'a [Param],
    /// helpers callable from here: (name, parameter types, return type)
    fns: &'a [(String, Vec<Ty>, Ty)],
    scopes: Vec<Vec<(String, usize)>>,
    locals: Vec<Ty>,
    loops: usize,
    ret: Ty,
}

fn lit(t: &Ty) -> bool {
    matches!(t, Ty::ILit | Ty::FLit)
}

/// literal types of a subtree become `t` (an integer literal under a float context is an error)
fn settle(e: &mut Expr, t: &Ty) -> Res<()> {
    if !lit(&e.ty) {
        return Ok(());
    }
    if e.ty == Ty::ILit && !t.int() || e.ty == Ty::FLit && !t.float() {
        return err(e.sp, format!("a literal of this kind cannot be {}", t.rust()));
    }
    e.ty = t.clone();
    match &mut e.k {
        EK::Bin(op, a, b) if !op.cmp() => {
            settle(a, t)?;
            if !op.shift() {
                settle(b, t)?;
            }
        }
        EK::Un(_, a) => settle(a, t)?,
        EK::If(_, x, y) => {
            for b in [x, y] {
                if let Some(v) = &mut b.tail {
                    settle(v, t)?;
                }
            }
        }
        EK::Method(r, _, args) => {
            settle(r, t)?;
            for a in args {
                settle(a, t)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// unsettled literals take their defaults
fn fin(e: &mut Expr) -> Res<()> {
    match e.ty {
        Ty::ILit => settle(e, &Ty::I32),
        Ty::FLit => settle(e, &Ty::F32),
        _ => Ok(()),
    }
}

impl Cx<'_> {
    fn local(&mut self, name: &str, t: Ty) -> usize {
        self.locals.push(t);
        let id = self.locals.len() - 1;
        self.scopes.last_mut().unwrap().push((name.to_string(), id));
        id
    }

    fn lookup(&self, name: &str) -> Option<usize> {
        self.scopes.iter().rev().find_map(|s| s.iter().rev().find(|x| x.0 == name).map(|x| x.1))
    }

    fn param(&self, name: &str) -> Option<usize> {
        self.params.iter().position(|p| p.name == name)
    }

    fn block(&mut self, b: &mut Block, expect: Option<&Ty>) -> Res<Ty> {
        self.scopes.push(Vec::new());
        for s in &mut b.stmts {
            self.stmt(s)?;
        }
        let t = match &mut b.tail {
            Some(x) => self.expr(x, expect)?,
            None => Ty::Unit,
        };
        self.scopes.pop();
        Ok(t)
    }

    fn unit_block(&mut self, b: &mut Block) -> Res<()> {
        let t = self.block(b, None)?;
        if t != Ty::Unit {
            let sp = b.tail.as_ref().map_or(Span::call_site(), |x| x.sp);
            return err(sp, "a statement block has no value here (add `;`)");
        }
        Ok(())
    }

    fn cond(&mut self, e: &mut Expr) -> Res<()> {
        if self.expr(e, Some(&Ty::Bool))? != Ty::Bool {
            return err(e.sp, "a condition is a bool");
        }
        Ok(())
    }

    fn stmt(&mut self, s: &mut Stmt) -> Res<()> {
        match s {
            Stmt::Let { name, id, ty, init, sp } => {
                let t = self.expr(init, ty.as_ref())?;
                fin(init)?;
                let t = if lit(&t) { init.ty.clone() } else { t };
                if let Some(want) = ty {
                    if *want != t {
                        return err(*sp, format!("`{name}`: {} declared, {} given", want.rust(), t.rust()));
                    }
                }
                if t == Ty::Unit {
                    return err(*sp, "a let needs a value");
                }
                *id = self.local(name, t);
            }
            Stmt::Assign { place, op, val } => {
                let pt = self.place(place)?;
                let vt = match op {
                    Some(b) if b.shift() => {
                        let t = self.expr(val, Some(&Ty::U32))?;
                        if lit(&t) {
                            settle(val, &Ty::U32)?;
                        }
                        if !val.ty.int() {
                            return err(val.sp, "a shift amount is an integer");
                        }
                        pt.clone()
                    }
                    _ => {
                        let t = self.expr(val, Some(&pt))?;
                        if lit(&t) {
                            settle(val, &pt)?;
                        }
                        val.ty.clone()
                    }
                };
                if vt != pt {
                    return err(val.sp, format!("{} assigned to {}", vt.rust(), pt.rust()));
                }
                if let Some(b) = op {
                    self.arith_ok(*b, &pt, val.sp)?;
                }
            }
            Stmt::If { cond, then, els } => {
                self.cond(cond)?;
                self.unit_block(then)?;
                if let Some(e) = els {
                    self.unit_block(e)?;
                }
            }
            Stmt::While { cond, body } => {
                self.cond(cond)?;
                self.loops += 1;
                self.unit_block(body)?;
                self.loops -= 1;
            }
            Stmt::Loop { body } => {
                self.loops += 1;
                self.unit_block(body)?;
                self.loops -= 1;
            }
            Stmt::For { name, id, lo, hi, body, sp } => {
                let tl = self.expr(lo, None)?;
                let th = self.expr(hi, if lit(&tl) { None } else { Some(&tl) })?;
                let t = match (lit(&tl), lit(&th)) {
                    (true, false) => {
                        settle(lo, &th)?;
                        th
                    }
                    (false, true) => {
                        settle(hi, &tl)?;
                        tl
                    }
                    (true, true) => {
                        settle(lo, &Ty::U32)?;
                        settle(hi, &Ty::U32)?;
                        Ty::U32
                    }
                    _ => tl,
                };
                if lo.ty != hi.ty || !matches!(t, Ty::I32 | Ty::U32) {
                    return err(*sp, "a `for` range is i32 or u32, both ends the same type");
                }
                self.scopes.push(Vec::new());
                *id = self.local(name, t);
                self.loops += 1;
                self.unit_block(body)?;
                self.loops -= 1;
                self.scopes.pop();
            }
            Stmt::Break | Stmt::Continue => {
                if self.loops == 0 {
                    return err(Span::call_site(), "`break` / `continue` outside a loop");
                }
            }
            Stmt::Return(v, sp) => match v {
                None if self.ret == Ty::Unit => {}
                Some(x) if self.ret != Ty::Unit => {
                    let ret = self.ret.clone();
                    let t = self.expr(x, Some(&ret))?;
                    if lit(&t) {
                        settle(x, &ret)?;
                    }
                    if x.ty != ret {
                        return err(x.sp, format!("returns {}, the function {}", x.ty.rust(), ret.rust()));
                    }
                }
                _ => return err(*sp, "return value does not match the function"),
            },
            Stmt::Expr(x) => {
                self.expr(x, None)?;
                fin(x)?;
            }
        }
        Ok(())
    }

    /// an assignable place: a local, an `Out`, or an element of a local array / `Out` / `Scr` / `Put`
    fn place(&mut self, e: &mut Expr) -> Res<Ty> {
        match &mut e.k {
            EK::Name(n) => {
                let n = n.clone();
                if let Some(id) = self.lookup(&n) {
                    e.k = EK::Local(id);
                    e.ty = self.locals[id].clone();
                    return Ok(e.ty.clone());
                }
                match self.param(&n) {
                    Some(i) if matches!(self.params[i].kind, PK::Out) => {
                        e.k = EK::Param(i);
                        e.ty = self.params[i].ty.clone();
                        Ok(e.ty.clone())
                    }
                    Some(_) => err(e.sp, format!("`{n}` is read-only")),
                    None => err(e.sp, format!("unknown name `{n}`")),
                }
            }
            EK::Index(b, i) => {
                let bt = match &b.k {
                    EK::Name(n) if self.lookup(n).is_none() && self.param(n).is_some_and(|p| matches!(self.params[p].kind, PK::Scr { .. } | PK::Put { .. })) => {
                        let p = self.param(n).unwrap();
                        b.k = EK::Param(p);
                        b.ty = Ty::Unit;
                        self.index(i)?;
                        e.ty = self.params[p].ty.clone();
                        return Ok(e.ty.clone());
                    }
                    _ => self.place(b)?,
                };
                self.index(i)?;
                match bt {
                    Ty::Arr(el, _) => {
                        e.ty = *el;
                        Ok(e.ty.clone())
                    }
                    _ => err(e.sp, "indexing a non-array"),
                }
            }
            _ => err(e.sp, "not assignable"),
        }
    }

    fn index(&mut self, i: &mut Expr) -> Res<()> {
        let t = self.expr(i, Some(&Ty::U32))?;
        if lit(&t) {
            settle(i, &Ty::U32)?;
        }
        if !matches!(i.ty, Ty::U32 | Ty::I32) {
            return err(i.sp, "an index is u32 or i32");
        }
        Ok(())
    }

    fn arith_ok(&self, op: Bin, t: &Ty, sp: Span) -> Res<()> {
        let ok = match op {
            Bin::Add | Bin::Sub | Bin::Mul | Bin::Div | Bin::Rem => t.int() || t.float(),
            Bin::And | Bin::Or | Bin::Xor => t.int() || *t == Ty::Bool,
            Bin::Shl | Bin::Shr => t.int(),
            _ => true,
        };
        if ok {
            Ok(())
        } else {
            err(sp, format!("`{}` does not apply to {}", op.sym(), t.rust()))
        }
    }

    /// both operands to one type (a literal side takes the other side's)
    fn pair(&mut self, a: &mut Expr, b: &mut Expr, expect: Option<&Ty>) -> Res<Ty> {
        let ta = self.expr(a, expect)?;
        let tb = self.expr(b, if lit(&ta) { expect } else { Some(&ta) })?;
        let t = match (lit(&ta), lit(&tb)) {
            (true, false) => {
                settle(a, &tb)?;
                tb
            }
            (false, true) => {
                settle(b, &ta)?;
                ta
            }
            (true, true) if ta != tb => return err(b.sp, "an integer and a float literal"),
            _ => ta,
        };
        if a.ty != b.ty {
            return err(b.sp, format!("{} with {}", a.ty.rust(), b.ty.rust()));
        }
        Ok(t)
    }

    fn expr(&mut self, e: &mut Expr, expect: Option<&Ty>) -> Res<Ty> {
        let sp = e.sp;
        let t = match &mut e.k {
            EK::Int(_) | EK::Float(_) => {
                if lit(&e.ty) {
                    if let Some(x) = expect.filter(|x| !lit(x)) {
                        if e.ty == Ty::ILit && x.int() || e.ty == Ty::FLit && x.float() {
                            e.ty = x.clone();
                        }
                    }
                }
                if matches!(e.ty, Ty::U8 | Ty::U16) {
                    return err(sp, "u8 / u16 are element types of Rag / Tab only");
                }
                e.ty.clone()
            }
            EK::Bool(_) => Ty::Bool,
            EK::Name(n) => {
                let n = n.clone();
                if let Some(id) = self.lookup(&n) {
                    e.k = EK::Local(id);
                    self.locals[id].clone()
                } else {
                    match self.param(&n) {
                        Some(i) => match self.params[i].kind {
                            PK::Col | PK::Uni => {
                                e.k = EK::Param(i);
                                self.params[i].ty.clone()
                            }
                            PK::Out => return err(sp, format!("`{n}` is an output: write it, do not read it")),
                            PK::Acc => return err(sp, format!("`{n}` is added into: `{n}.add(k, v)`")),
                            _ => return err(sp, format!("`{n}` is used as `{n}[k]` / `{n}.len()`")),
                        },
                        None => return err(sp, format!("unknown name `{n}`")),
                    }
                }
            }
            EK::Local(id) => self.locals[*id].clone(),
            EK::Param(i) => self.params[*i].ty.clone(),
            EK::Bin(op, a, b) => {
                let op = *op;
                if op.logic() {
                    self.cond(a)?;
                    self.cond(b)?;
                    Ty::Bool
                } else if op.shift() {
                    let ta = self.expr(a, expect)?;
                    let tb = self.expr(b, Some(&Ty::U32))?;
                    if lit(&tb) {
                        settle(b, &Ty::U32)?;
                    }
                    if !(ta.int() && b.ty.int()) {
                        return err(sp, "shifts are on integers");
                    }
                    ta
                } else if op.cmp() {
                    self.pair(a, b, None)?;
                    fin(a)?;
                    fin(b)?;
                    Ty::Bool
                } else {
                    let t = self.pair(a, b, expect)?;
                    self.arith_ok(op, &t, sp)?;
                    t
                }
            }
            EK::Un(op, a) => {
                let t = self.expr(a, expect)?;
                match op {
                    Un::Neg if t.signed() || t.float() || lit(&t) => t,
                    Un::Not if t.int() || t == Ty::Bool => t,
                    _ => return err(sp, format!("this unary operator does not apply to {}", t.rust())),
                }
            }
            EK::Cast(a, to) => {
                let to = to.clone();
                self.expr(a, None)?;
                fin(a)?;
                if !(to.int() || to.float()) || matches!(to, Ty::U8 | Ty::U16) || !(a.ty.int() || a.ty.float() || a.ty == Ty::Bool && to.int()) {
                    return err(sp, format!("cast from {} to {}", a.ty.rust(), to.rust()));
                }
                to
            }
            EK::Index(b, i) => {
                // a rag / table / scratch element, or an element of an array value
                let elem = match &b.k {
                    EK::Name(n) if self.lookup(n).is_none() && self.param(n).is_some_and(|p| matches!(self.params[p].kind, PK::Rag | PK::Tab | PK::Scr { .. } | PK::Put { .. })) => {
                        let p = self.param(n).unwrap();
                        b.k = EK::Param(p);
                        b.ty = Ty::Unit;
                        self.params[p].ty.read()
                    }
                    _ => match self.expr(b, None)? {
                        Ty::Arr(el, _) => *el,
                        t => return err(sp, format!("indexing {}", t.rust())),
                    },
                };
                self.index(i)?;
                elem
            }
            EK::Method(..) => return self.method_expr(e, expect),
            EK::Call(name, args) => {
                let name = name.clone();
                match name.as_str() {
                    "f32::from_bits" | "f64::from_bits" => {
                        let (from, to) = if name.starts_with("f32") { (Ty::U32, Ty::F32) } else { (Ty::U64, Ty::F64) };
                        if args.len() != 1 {
                            return err(sp, "one argument");
                        }
                        let t = self.expr(&mut args[0], Some(&from))?;
                        if lit(&t) {
                            settle(&mut args[0], &from)?;
                        }
                        if args[0].ty != from {
                            return err(sp, format!("{name} takes {}", from.rust()));
                        }
                        to
                    }
                    _ => {
                        let Some(f) = self.fns.iter().position(|f| f.0 == name) else {
                            return err(sp, format!("unknown function `{name}` (helpers are `fn` items at the top of the kernel body, defined before use)"));
                        };
                        let (pt, rt) = (self.fns[f].1.clone(), self.fns[f].2.clone());
                        if args.len() != pt.len() {
                            return err(sp, format!("`{name}` takes {} arguments", pt.len()));
                        }
                        for (a, want) in args.iter_mut().zip(&pt) {
                            let t = self.expr(a, Some(want))?;
                            if lit(&t) {
                                settle(a, want)?;
                            }
                            if a.ty != *want {
                                return err(a.sp, format!("{} for a {} parameter", a.ty.rust(), want.rust()));
                            }
                        }
                        rt
                    }
                }
            }
            EK::If(c, x, y) => {
                self.cond(c)?;
                let tx = self.block(x, expect)?;
                let ty_ = self.block(y, if lit(&tx) { expect } else { Some(&tx) })?;
                let t = match (lit(&tx), lit(&ty_)) {
                    (true, false) => {
                        settle(x.tail.as_mut().unwrap(), &ty_)?;
                        ty_
                    }
                    (false, true) => {
                        settle(y.tail.as_mut().unwrap(), &tx)?;
                        tx
                    }
                    _ => tx,
                };
                let (a, b) = (x.tail.as_ref().map(|v| v.ty.clone()), y.tail.as_ref().map(|v| v.ty.clone()));
                if a != b || t == Ty::Unit {
                    return err(sp, "both branches give a value of the same type");
                }
                t
            }
            EK::Rep(v, n) => {
                let n = *n;
                let want = match expect {
                    Some(Ty::Arr(el, _)) => Some((**el).clone()),
                    _ => None,
                };
                self.expr(v, want.as_ref())?;
                fin(v)?;
                Ty::Arr(Box::new(v.ty.clone()), n)
            }
            EK::List(vs) => {
                let want = match expect {
                    Some(Ty::Arr(el, _)) => Some((**el).clone()),
                    _ => None,
                };
                let mut t: Option<Ty> = want;
                for v in vs.iter_mut() {
                    self.expr(v, t.as_ref())?;
                    fin(v)?;
                    match &t {
                        Some(x) if *x != v.ty => return err(v.sp, "array elements of one type"),
                        _ => t = Some(v.ty.clone()),
                    }
                }
                Ty::Arr(Box::new(t.unwrap_or(Ty::I32)), vs.len() as u32)
            }
        };
        e.ty = t.clone();
        Ok(t)
    }

    /// a method; a prelude one (f64 exp, ln_gamma, ..) becomes a call of the prelude function
    fn method_expr(&mut self, e: &mut Expr, expect: Option<&Ty>) -> Res<Ty> {
        let EK::Method(r, m, args) = &mut e.k else { unreachable!() };
        let m = m.clone();
        if let Some(t) = self.method(r, &m, args, expect, e.sp)? {
            e.ty = t.clone();
            return Ok(t);
        }
        let EK::Method(r, _, args) = std::mem::replace(&mut e.k, EK::Bool(false)) else { unreachable!() };
        let name = crate::prelude::name(&m, r.ty == Ty::F64).unwrap();
        let mut all = vec![*r];
        all.extend(args);
        e.k = EK::Call(name.to_string(), all);
        self.expr(e, expect)
    }

    fn method(&mut self, r: &mut Expr, m: &str, args: &mut [Expr], expect: Option<&Ty>, sp: Span) -> Res<Option<Ty>> {
        // on a rag / table / scratch: len, word
        if let EK::Name(n) = r.k.clone() {
            if self.lookup(&n).is_none() {
                if let Some(p) = self.param(&n) {
                    if matches!(self.params[p].kind, PK::Rag | PK::Tab | PK::Scr { .. } | PK::Put { .. } | PK::Acc) {
                        r.k = EK::Param(p);
                        r.ty = Ty::Unit;
                        let acc = matches!(self.params[p].kind, PK::Acc);
                        return match (m, args.len()) {
                            ("len", 0) => Ok(Some(Ty::U32)),
                            ("add", 2) if acc => {
                                self.index(&mut args[0])?;
                                let want = self.params[p].ty.clone();
                                let t = self.expr(&mut args[1], Some(&want))?;
                                if lit(&t) {
                                    settle(&mut args[1], &want)?;
                                }
                                if args[1].ty != want {
                                    return err(args[1].sp, format!("{} added to Acc<{}>", args[1].ty.rust(), want.rust()));
                                }
                                Ok(Some(Ty::Unit))
                            }
                            (_, _) if acc => err(sp, format!("`{m}` on `{n}`: add(k, v), len()")),
                            ("word", 1) if matches!(self.params[p].ty, Ty::U8 | Ty::U16) && matches!(self.params[p].kind, PK::Rag | PK::Tab) => {
                                self.index(&mut args[0])?;
                                Ok(Some(Ty::U32))
                            }
                            _ => err(sp, format!("`{m}` on `{n}`: len() (and word(w) on u8 / u16)")),
                        };
                    }
                }
            }
        }
        let t = self.expr(r, expect)?;
        let one = |me: &mut Self, args: &mut [Expr], r: &mut Expr| -> Res<Ty> {
            let mut t = r.ty.clone();
            for a in args.iter_mut() {
                let ta = me.expr(a, if lit(&t) { None } else { Some(&t) })?;
                if lit(&t) && !lit(&ta) {
                    settle(r, &ta)?;
                    t = ta;
                } else if lit(&ta) && !lit(&t) {
                    settle(a, &t)?;
                }
            }
            for a in args.iter() {
                if a.ty != t {
                    return err(a.sp, format!("{} with {}", a.ty.rust(), t.rust()));
                }
            }
            Ok(t)
        };
        if t.float() {
            fin(r)?;
            if crate::prelude::name(m, r.ty == Ty::F64).is_some() {
                return Ok(None);
            }
        }
        let t = r.ty.clone();
        match (m, args.len()) {
            ("min" | "max", 1) | ("clamp", 2) if t.int() || t.float() => one(self, args, r).map(Some),
            ("abs", 0) if t.signed() || t.float() || lit(&t) => Ok(Some(t)),
            ("sqrt" | "floor" | "ceil", 0) if t.float() => Ok(Some(t)),
            ("fast_exp" | "fast_ln", 0) if t == Ty::F32 => Ok(Some(t)),
            ("fast_powf", 1) if t == Ty::F32 => one(self, args, r).map(Some),
            ("to_bits", 0) if t.float() => Ok(Some(if r.ty == Ty::F64 { Ty::U64 } else { Ty::U32 })),
            _ => err(sp, format!("method `{m}` ({} arguments) on {} is not in the kernel subset", args.len(), t.rust())),
        }
    }
}

/// Check the kernel and its helpers in place.
pub fn kernel(k: &mut Kernel) -> Res<()> {
    let mut seen = std::collections::HashSet::new();
    for p in &k.params {
        if !seen.insert(p.name.clone()) {
            return err(p.sp, "parameter name used twice");
        }
        match (&p.kind, &p.ty) {
            (PK::Rag | PK::Tab, t) if t.scalar() => {}
            (PK::Rag | PK::Tab, _) => return err(p.sp, "Rag / Tab elements are scalars"),
            (PK::Acc, Ty::U32 | Ty::I32) => {}
            (PK::Acc, _) => return err(p.sp, "Acc<u32> or Acc<i32>"),
            (_, Ty::U8 | Ty::U16) => return err(p.sp, "u8 / u16 are element types of Rag / Tab only"),
            (PK::Scr { by, .. }, _) => {
                if !k.params.iter().any(|q| q.name == *by && matches!(q.kind, PK::Rag)) {
                    return err(p.sp, format!("Scr<T, {by}>: `{by}` is not a Rag parameter"));
                }
            }
            _ => {}
        }
    }
    if !k.params.iter().any(|p| matches!(p.kind, PK::Rag | PK::Col)) {
        return err(k.sp, "a kernel needs a Rag or Col parameter (the items)");
    }
    let mut sigs: Vec<(String, Vec<Ty>, Ty)> = Vec::new();
    for f in k.fns.iter_mut() {
        let mut cx = Cx { params: &[], fns: &sigs, scopes: vec![Vec::new()], locals: Vec::new(), loops: 0, ret: f.ret.clone() };
        for p in f.params.iter_mut() {
            p.2 = cx.local(&p.0, p.1.clone());
        }
        let t = cx.block(&mut f.body, Some(&f.ret))?;
        if let Some(tail) = &mut f.body.tail {
            if lit(&t) {
                settle(tail, &f.ret)?;
            }
            if tail.ty != f.ret {
                return err(tail.sp, format!("returns {}, the function {}", tail.ty.rust(), f.ret.rust()));
            }
        } else if f.ret != Ty::Unit && !matches!(f.body.stmts.last(), Some(Stmt::Return(..))) {
            return err(f.sp, "the function ends without a value");
        }
        f.locals = cx.locals;
        sigs.push((f.name.clone(), f.params.iter().map(|p| p.1.clone()).collect(), f.ret.clone()));
    }
    let mut cx = Cx { params: &k.params, fns: &sigs, scopes: vec![Vec::new()], locals: Vec::new(), loops: 0, ret: Ty::Unit };
    cx.unit_block(&mut k.body)?;
    k.locals = cx.locals;
    Ok(())
}

/// Drop the helpers (prelude ones above all) no call reaches.
pub fn prune(k: &mut Kernel) {
    let fast = k.fast;
    prune_fns(k);
    if fast {
        k.fns.retain(|f| !f.name.starts_with("__div_") && !f.name.starts_with("__sqrt_"));
    }
}

fn prune_fns(k: &mut Kernel) {
    fn calls_e(e: &Expr, out: &mut Vec<String>) {
        match &e.k {
            EK::Call(n, a) => {
                out.push(n.clone());
                a.iter().for_each(|x| calls_e(x, out));
            }
            EK::Bin(op, a, b) => {
                if *op == Bin::Div && a.ty.float() {
                    out.push(if a.ty == Ty::F64 { "__div_f64" } else { "__div_f32" }.into());
                }
                calls_e(a, out);
                calls_e(b, out);
            }
            EK::Index(a, b) => {
                calls_e(a, out);
                calls_e(b, out);
            }
            EK::Un(_, a) | EK::Cast(a, _) | EK::Rep(a, _) => calls_e(a, out),
            EK::Method(r, m, a) => {
                if m == "sqrt" {
                    out.push(if r.ty == Ty::F64 { "__sqrt_f64" } else { "__sqrt_f32" }.into());
                }
                calls_e(r, out);
                a.iter().for_each(|x| calls_e(x, out));
            }
            EK::If(c, x, y) => {
                calls_e(c, out);
                calls_b(x, out);
                calls_b(y, out);
            }
            EK::List(v) => v.iter().for_each(|x| calls_e(x, out)),
            _ => {}
        }
    }
    fn calls_b(b: &Block, out: &mut Vec<String>) {
        for s in &b.stmts {
            match s {
                Stmt::Let { init, .. } => calls_e(init, out),
                Stmt::Assign { place, op, val } => {
                    if *op == Some(Bin::Div) && val.ty.float() {
                        out.push(if val.ty == Ty::F64 { "__div_f64" } else { "__div_f32" }.into());
                    }
                    calls_e(place, out);
                    calls_e(val, out);
                }
                Stmt::If { cond, then, els } => {
                    calls_e(cond, out);
                    calls_b(then, out);
                    if let Some(e) = els {
                        calls_b(e, out);
                    }
                }
                Stmt::While { cond, body } => {
                    calls_e(cond, out);
                    calls_b(body, out);
                }
                Stmt::Loop { body } => calls_b(body, out),
                Stmt::For { lo, hi, body, .. } => {
                    calls_e(lo, out);
                    calls_e(hi, out);
                    calls_b(body, out);
                }
                Stmt::Return(Some(x), _) | Stmt::Expr(x) => calls_e(x, out),
                _ => {}
            }
        }
        if let Some(t) = &b.tail {
            calls_e(t, out);
        }
    }
    let mut want = Vec::new();
    calls_b(&k.body, &mut want);
    let mut keep = vec![false; k.fns.len()];
    while let Some(n) = want.pop() {
        if let Some(i) = k.fns.iter().position(|f| f.name == n) {
            if !keep[i] {
                keep[i] = true;
                calls_b(&k.fns[i].body, &mut want);
            }
        }
    }
    let mut i = 0;
    k.fns.retain(|_| {
        i += 1;
        keep[i - 1]
    });
}
