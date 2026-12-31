//! The CPU target: the checked kernel as plain Rust (`__item`, one item), with the pinned semantics (wrapping integer
//! arithmetic, shift amounts mod the width) so it computes what the SPIR-V computes.

use crate::ast::*;

pub fn zero(t: &Ty) -> String {
    match t {
        Ty::Bool => "false".into(),
        Ty::F32 | Ty::F64 => format!("0.0_{}", t.rust()),
        Ty::Arr(e, n) => format!("[{}; {n}]", zero(e)),
        t => format!("0_{}", t.rust()),
    }
}

struct G<'a> {
    params: &'a [Param],
    kernel: bool,
}

impl G<'_> {
    fn pname(&self, i: usize) -> String {
        let p = &self.params[i];
        match p.kind {
            PK::Out => format!("o_{}", p.name),
            _ => format!("p_{}", p.name),
        }
    }

    fn e(&self, x: &Expr) -> String {
        let t = &x.ty;
        match &x.k {
            EK::Int(v) => format!("{v}_{}", t.rust()),
            EK::Float(s) => format!("{s}_{}", t.rust()),
            EK::Bool(b) => b.to_string(),
            EK::Local(id) => format!("l{id}"),
            EK::Param(i) => self.pname(*i),
            EK::Name(n) => n.clone(),
            EK::Bin(op, a, b) => {
                let (sa, sb) = (self.e(a), self.e(b));
                let int = a.ty.int();
                match op {
                    Bin::Add if int => format!("({sa}).wrapping_add({sb})"),
                    Bin::Sub if int => format!("({sa}).wrapping_sub({sb})"),
                    Bin::Mul if int => format!("({sa}).wrapping_mul({sb})"),
                    Bin::Shl => format!("({sa}).wrapping_shl(({sb}) as u32)"),
                    Bin::Shr => format!("({sa}).wrapping_shr(({sb}) as u32)"),
                    op => format!("({sa} {} {sb})", op.sym()),
                }
            }
            EK::Un(Un::Neg, a) if a.ty.int() => format!("({}).wrapping_neg()", self.e(a)),
            EK::Un(Un::Neg, a) => format!("(-{})", self.e(a)),
            EK::Un(Un::Not, a) => format!("(!{})", self.e(a)),
            EK::Cast(a, to) => format!("(({}) as {})", self.e(a), to.rust()),
            EK::Index(b, i) => {
                let si = self.e(i);
                if let EK::Param(p) = b.k {
                    let pr = &self.params[p];
                    let n = self.pname(p);
                    return match (&pr.kind, &pr.ty) {
                        (PK::Rag | PK::Tab, Ty::U8 | Ty::U16) => format!("({n}[({si}) as usize] as u32)"),
                        _ => format!("{n}[({si}) as usize]"),
                    };
                }
                format!("({})[({si}) as usize]", self.e(b))
            }
            EK::Method(r, m, args) => {
                if let (EK::Param(p), Ty::Unit) = (&r.k, &r.ty) {
                    let p = *p;
                    let n = self.pname(p);
                    return match m.as_str() {
                        // scratch is handed over at its full length
                        "len" => format!("({n}.len() as u32)"),
                        "add" => format!(
                            "{{ {n}[({}) as usize].fetch_add(({}) as u32, ::core::sync::atomic::Ordering::Relaxed); }}",
                            self.e(&args[0]),
                            self.e(&args[1])
                        ),
                        _ => format!("::he_gpu::__word({n}, {})", self.e(&args[0])),
                    };
                }
                let sr = self.e(r);
                let sa: Vec<String> = args.iter().map(|a| self.e(a)).collect();
                match m.as_str() {
                    "abs" if r.ty.int() => format!("({sr}).wrapping_abs()"),
                    "clamp" => format!("({sr}).max({}).min({})", sa[0], sa[1]),
                    "fast_exp" => format!("({sr}).exp()"),
                    "fast_ln" => format!("({sr}).ln()"),
                    "fast_powf" => format!("({sr}).powf({})", sa[0]),
                    m => format!("({sr}).{m}({})", sa.join(", ")),
                }
            }
            EK::Call(n, args) => {
                let sa: Vec<String> = args.iter().map(|a| self.e(a)).collect();
                if n.contains("::") {
                    format!("{n}({})", sa.join(", "))
                } else {
                    format!("h_{n}({})", sa.join(", "))
                }
            }
            EK::If(c, a, b) => format!("(if {} {{ {} }} else {{ {} }})", self.e(c), self.block(a), self.block(b)),
            EK::Rep(v, n) => format!("[{}; {n}]", self.e(v)),
            EK::List(v) => format!("[{}]", v.iter().map(|a| self.e(a)).collect::<Vec<_>>().join(", ")),
        }
    }

    fn place(&self, x: &Expr) -> String {
        match &x.k {
            EK::Local(id) => format!("l{id}"),
            EK::Param(i) => self.pname(*i),
            EK::Index(b, i) => format!("{}[({}) as usize]", self.place(b), self.e(i)),
            _ => unreachable!(),
        }
    }

    fn block(&self, b: &Block) -> String {
        let mut s = String::new();
        for st in &b.stmts {
            s.push_str(&self.stmt(st));
            s.push('\n');
        }
        if let Some(t) = &b.tail {
            s.push_str(&self.e(t));
        }
        s
    }

    fn stmt(&self, st: &Stmt) -> String {
        match st {
            Stmt::Let { id, init, .. } => format!("let mut l{id}: {} = {};", init.ty.rust(), self.e(init)),
            Stmt::Assign { place, op, val } => {
                let p = self.place(place);
                let v = self.e(val);
                match op {
                    None => format!("{p} = {v};"),
                    Some(op) => {
                        let cur = Expr { k: EK::Name(p.clone()), ty: place.ty.clone(), sp: place.sp };
                        let rhs = Expr { k: EK::Name(format!("({v})")), ty: val.ty.clone(), sp: val.sp };
                        let x = Expr { k: EK::Bin(*op, Box::new(cur), Box::new(rhs)), ty: place.ty.clone(), sp: place.sp };
                        format!("{p} = {};", self.e(&x))
                    }
                }
            }
            Stmt::If { cond, then, els } => match els {
                Some(e) => format!("if {} {{ {} }} else {{ {} }}", self.e(cond), self.block(then), self.block(e)),
                None => format!("if {} {{ {} }}", self.e(cond), self.block(then)),
            },
            Stmt::While { cond, body } => format!("while {} {{ {} }}", self.e(cond), self.block(body)),
            Stmt::Loop { body } => format!("loop {{ {} }}", self.block(body)),
            Stmt::For { id, lo, hi, body, .. } => format!("for l{id} in ({})..({}) {{ {} }}", self.e(lo), self.e(hi), self.block(body)),
            Stmt::Break => "break;".into(),
            Stmt::Continue => "continue;".into(),
            Stmt::Return(v, _) => match v {
                _ if self.kernel => "break '__k;".into(),
                Some(x) => format!("return {};", self.e(x)),
                None => "return;".into(),
            },
            Stmt::Expr(x) => format!("{};", self.e(x)),
        }
    }
}

/// `fn __item(...) -> (outs)`: one item on the CPU; rag / table parameters as slices, scratch and puts as mutable slices.
pub fn item(k: &Kernel) -> String {
    let g = G { params: &k.params, kernel: true };
    let mut args = Vec::new();
    for (i, p) in k.params.iter().enumerate() {
        let n = g.pname(i);
        match p.kind {
            PK::Rag | PK::Tab => args.push(format!("{n}: &[{}]", p.ty.rust())),
            PK::Col | PK::Uni => args.push(format!("{n}: {}", p.ty.rust())),
            PK::Scr { .. } | PK::Put { .. } => args.push(format!("{n}: &mut [{}]", p.ty.rust())),
            PK::Acc => args.push(format!("{n}: &[::core::sync::atomic::AtomicU32]")),
            PK::Out => {}
        }
    }
    let outs: Vec<&Param> = k.params.iter().filter(|p| matches!(p.kind, PK::Out)).collect();
    let ret = format!("({})", outs.iter().map(|p| format!("{},", p.ty.rust())).collect::<String>());
    let mut s = String::new();
    s.push_str(&format!(
        "#[allow(unused_mut, unused_variables, unused_parens, unused_assignments, unused_labels, unused_braces, dead_code, clippy::all)]\n#[inline]\nfn __item({}) -> {ret} {{\n",
        args.join(", ")
    ));
    // float `/` and `sqrt` are the CPU's own (correctly rounded); their GPU helpers are not needed here
    for f in k.fns.iter().filter(|f| !f.name.starts_with("__div_") && !f.name.starts_with("__sqrt_")) {
        let hg = G { params: &[], kernel: false };
        let ps: Vec<String> = f.params.iter().map(|(_, t, id)| format!("mut l{id}: {}", t.rust())).collect();
        s.push_str(&format!("fn h_{}({}) -> {} {{ {} }}\n", f.name, ps.join(", "), f.ret.rust(), hg.block(&f.body)));
    }
    for p in &outs {
        s.push_str(&format!("let mut o_{}: {} = {};\n", p.name, p.ty.rust(), zero(&p.ty)));
    }
    s.push_str(&format!("'__k: {{ {} }}\n", g.block(&k.body)));
    s.push_str(&format!("({})\n}}\n", outs.iter().map(|p| format!("o_{},", p.name)).collect::<String>()));
    s
}
