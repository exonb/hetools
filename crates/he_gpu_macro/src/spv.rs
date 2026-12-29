//! The GPU target: the checked kernel as a SPIR-V 1.3 compute module (Vulkan 1.1), one invocation per item.
//!
//! Buffers (set 0): 0 item records, 1 rag words, 2 uniform words (per request), 3 output words, 4 scratch, 5 scratch group
//! bases, 6 put words, 7.. one per table, then one per accumulator; push constant: the item count. Every buffer is an array of u32 words; typed values are
//! assembled / split with bitcasts. Locals are function variables (the driver's compiler promotes them to registers);
//! control flow is structured (selection / loop merges); float operations carry NoContraction.

use crate::ast::*;
use crate::op::*;
use proc_macro::Span;
use std::collections::HashMap;

pub struct Layout {
    pub rec: u32,
    /// per parameter: rag / put -> record word of its offset (length next); col -> its first record word; uni -> word in the
    /// request's uniform block; out -> word in the item's output record; scr -> its index; tab -> its index
    pub slot: Vec<u32>,
    pub uni_words: u32,
    pub out_words: u32,
    pub n_scr: u32,
    pub n_tab: u32,
    pub n_acc: u32,
}

pub fn layout(k: &Kernel) -> Layout {
    let (mut rec, mut uni, mut out, mut scr, mut tab, mut acc) = (1u32, 0u32, 0u32, 0u32, 0u32, 0u32);
    let mut slot = Vec::new();
    for p in &k.params {
        let s = match p.kind {
            PK::Rag => {
                rec += 2;
                rec - 2
            }
            PK::Put { .. } => {
                rec += 2;
                rec - 2
            }
            PK::Col => {
                rec += p.ty.words();
                rec - p.ty.words()
            }
            PK::Uni => {
                uni += p.ty.words();
                uni - p.ty.words()
            }
            PK::Out => {
                out += p.ty.words();
                out - p.ty.words()
            }
            PK::Scr { .. } => {
                scr += 1;
                scr - 1
            }
            PK::Tab => {
                tab += 1;
                tab - 1
            }
            PK::Acc => {
                acc += 1;
                acc - 1
            }
        };
        slot.push(s);
    }
    Layout { rec, slot, uni_words: uni, out_words: out, n_scr: scr, n_tab: tab, n_acc: acc }
}

const B_ITEMS: u32 = 0;
const B_DATA: u32 = 1;
const B_UNI: u32 = 2;
const B_OUT: u32 = 3;
const B_SCR: u32 = 4;
const B_GRP: u32 = 5;
const B_PUT: u32 = 6;
const B_TAB: u32 = 7;
const WG: u32 = 64;

#[derive(Clone, PartialEq, Eq, Hash)]
enum TK {
    Void,
    Bool,
    Int(u32, bool),
    Float(u32),
    Vec(u32, u32),
    Arr(u32, u32),
    RtArr(u32),
    Struct(Vec<u32>),
    Ptr(u32, u32),
    Fn(u32, Vec<u32>),
}

fn words_of_str(s: &str) -> Vec<u32> {
    let mut b = s.as_bytes().to_vec();
    b.push(0);
    while b.len() % 4 != 0 {
        b.push(0);
    }
    b.chunks(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
}

fn ins(buf: &mut Vec<u32>, op: u32, args: &[u32]) {
    buf.push(((args.len() as u32 + 1) << 16) | op);
    buf.extend_from_slice(args);
}

struct M {
    next: u32,
    caps: Vec<u32>,
    ann: Vec<u32>,
    glob: Vec<u32>,
    funcs: Vec<u32>,
    tys: HashMap<TK, u32>,
    consts: HashMap<(u32, u64), u32>,
    glsl: u32,
}

impl M {
    fn id(&mut self) -> u32 {
        self.next += 1;
        self.next
    }
    fn cap(&mut self, c: u32) {
        if !self.caps.contains(&c) {
            self.caps.push(c);
        }
    }
    fn tk(&mut self, k: TK) -> u32 {
        if let Some(&i) = self.tys.get(&k) {
            return i;
        }
        let id = self.id();
        match &k {
            TK::Void => ins(&mut self.glob, TypeVoid, &[id]),
            TK::Bool => ins(&mut self.glob, TypeBool, &[id]),
            TK::Int(w, s) => {
                if *w == 64 {
                    self.cap(CAP_Int64);
                }
                ins(&mut self.glob, TypeInt, &[id, *w, *s as u32])
            }
            TK::Float(w) => {
                if *w == 64 {
                    self.cap(CAP_Float64);
                }
                ins(&mut self.glob, TypeFloat, &[id, *w])
            }
            TK::Vec(e, n) => ins(&mut self.glob, TypeVector, &[id, *e, *n]),
            TK::Arr(e, len_const) => ins(&mut self.glob, TypeArray, &[id, *e, *len_const]),
            TK::RtArr(e) => {
                ins(&mut self.glob, TypeRuntimeArray, &[id, *e]);
                ins(&mut self.ann, Decorate, &[id, DEC_ArrayStride, 4]);
            }
            TK::Struct(m) => {
                let mut a = vec![id];
                a.extend(m);
                ins(&mut self.glob, TypeStruct, &a);
            }
            TK::Ptr(sc, t) => ins(&mut self.glob, TypePointer, &[id, *sc, *t]),
            TK::Fn(r, ps) => {
                let mut a = vec![id, *r];
                a.extend(ps);
                ins(&mut self.glob, TypeFunction, &a);
            }
        }
        self.tys.insert(k, id);
        id
    }
    fn ty(&mut self, t: &Ty) -> u32 {
        match t {
            Ty::Unit => self.tk(TK::Void),
            Ty::Bool => self.tk(TK::Bool),
            Ty::I32 => self.tk(TK::Int(32, true)),
            Ty::U32 | Ty::U8 | Ty::U16 => self.tk(TK::Int(32, false)),
            Ty::F32 => self.tk(TK::Float(32)),
            Ty::I64 => self.tk(TK::Int(64, true)),
            Ty::U64 => self.tk(TK::Int(64, false)),
            Ty::F64 => self.tk(TK::Float(64)),
            Ty::Arr(e, n) => {
                let et = self.ty(e);
                let c = self.cu(*n);
                self.tk(TK::Arr(et, c))
            }
            Ty::ILit | Ty::FLit => unreachable!("unsettled literal"),
        }
    }
    fn u32t(&mut self) -> u32 {
        self.tk(TK::Int(32, false))
    }
    fn ptr(&mut self, sc: u32, t: u32) -> u32 {
        self.tk(TK::Ptr(sc, t))
    }
    fn konst(&mut self, t: &Ty, bits: u64) -> u32 {
        let ti = self.ty(t);
        if let Some(&c) = self.consts.get(&(ti, bits)) {
            return c;
        }
        let id = self.id();
        match t {
            Ty::Bool => ins(&mut self.glob, if bits != 0 { ConstantTrue } else { ConstantFalse }, &[ti, id]),
            t if t.wide() => ins(&mut self.glob, Constant, &[ti, id, bits as u32, (bits >> 32) as u32]),
            _ => ins(&mut self.glob, Constant, &[ti, id, bits as u32]),
        }
        self.consts.insert((ti, bits), id);
        id
    }
    fn cu(&mut self, v: u32) -> u32 {
        self.konst(&Ty::U32, v as u64)
    }
}

/// a place a value lives at: a function variable (with an access chain), or words of a buffer
enum Place {
    Var(u32, Vec<u32>),
    /// buffer binding variable, word index of the first word, words between consecutive words of the value
    Words(u32, u32, u32),
}

struct KCx {
    /// per parameter: rag (off, len) values / col, uni var / out base / scr base / tab len value
    rag: HashMap<usize, (u32, u32)>,
    var: HashMap<usize, u32>,
    out_base: u32,
    scr: HashMap<usize, (u32, u32)>,
    put: HashMap<usize, (u32, u32)>,
    tab_len: HashMap<usize, u32>,
    bufs: Vec<u32>,
}

struct F<'a> {
    m: &'a mut M,
    params: &'a [Param],
    lay: &'a Layout,
    fn_ids: &'a [(u32, u32)],
    vars: Vec<u32>,
    body: Vec<u32>,
    locals: Vec<u32>,
    local_ty: &'a [Ty],
    loops: Vec<(u32, u32)>,
    done: bool,
    kc: Option<KCx>,
    /// the device's own `/` and `sqrt`
    fast: bool,
}

type R<T> = Result<T, Error>;

impl F<'_> {
    fn op(&mut self, op: u32, args: &[u32]) {
        ins(&mut self.body, op, args);
    }
    /// an instruction with a result: [type, id, args..]
    fn val(&mut self, op: u32, ty: u32, args: &[u32]) -> u32 {
        let id = self.m.id();
        let mut a = vec![ty, id];
        a.extend_from_slice(args);
        ins(&mut self.body, op, &a);
        id
    }
    fn fval(&mut self, op: u32, ty: u32, args: &[u32]) -> u32 {
        let id = self.val(op, ty, args);
        ins(&mut self.m.ann, Decorate, &[id, DEC_NoContraction]);
        id
    }
    fn ext(&mut self, ty: u32, inst: u32, args: &[u32]) -> u32 {
        let g = self.m.glsl;
        let mut a = vec![g, inst];
        a.extend_from_slice(args);
        self.val(ExtInst, ty, &a)
    }
    fn label(&mut self, l: u32) {
        self.op(Label, &[l]);
        self.done = false;
    }
    fn branch(&mut self, l: u32) {
        if !self.done {
            self.op(Branch, &[l]);
        }
        self.done = true;
    }
    fn new_var(&mut self, t: &Ty) -> u32 {
        let ti = self.m.ty(t);
        let pt = self.m.ptr(SC_Function, ti);
        let id = self.m.id();
        ins(&mut self.vars, Variable, &[pt, id, SC_Function]);
        id
    }
    fn kc(&self) -> &KCx {
        self.kc.as_ref().unwrap()
    }

    // ---- words of buffers

    fn word_ptr(&mut self, buf: u32, idx: u32) -> u32 {
        let u = self.m.u32t();
        let pt = self.m.ptr(SC_StorageBuffer, u);
        let c0 = self.m.cu(0);
        self.val(AccessChain, pt, &[buf, c0, idx])
    }
    fn load_word(&mut self, buf: u32, idx: u32) -> u32 {
        let p = self.word_ptr(buf, idx);
        let u = self.m.u32t();
        self.val(Load, u, &[p])
    }
    fn store_word(&mut self, buf: u32, idx: u32, v: u32) {
        let p = self.word_ptr(buf, idx);
        self.op(Store, &[p, v]);
    }
    fn addu(&mut self, a: u32, b: u32) -> u32 {
        let u = self.m.u32t();
        self.val(IAdd, u, &[a, b])
    }
    fn mulu(&mut self, a: u32, b: u32) -> u32 {
        let u = self.m.u32t();
        self.val(IMul, u, &[a, b])
    }
    fn addc(&mut self, a: u32, c: u32) -> u32 {
        if c == 0 {
            return a;
        }
        let k = self.m.cu(c);
        self.addu(a, k)
    }
    fn mulc(&mut self, a: u32, c: u32) -> u32 {
        if c == 1 {
            return a;
        }
        let k = self.m.cu(c);
        self.mulu(a, k)
    }
    /// an index value as u32
    fn as_u32(&mut self, v: u32, t: &Ty) -> u32 {
        if *t == Ty::U32 {
            v
        } else {
            let u = self.m.u32t();
            self.val(Bitcast, u, &[v])
        }
    }

    /// a typed value from consecutive words (`w[i]` the word values)
    fn from_words(&mut self, t: &Ty, w: &[u32]) -> u32 {
        let ti = self.m.ty(t);
        match t {
            Ty::U32 | Ty::U8 | Ty::U16 => w[0],
            Ty::I32 | Ty::F32 => self.val(Bitcast, ti, &[w[0]]),
            Ty::Bool => {
                let c0 = self.m.cu(0);
                self.val(INotEqual, ti, &[w[0], c0])
            }
            Ty::I64 | Ty::U64 | Ty::F64 => {
                let u = self.m.u32t();
                let v2 = self.m.tk(TK::Vec(u, 2));
                let v = self.val(CompositeConstruct, v2, &[w[0], w[1]]);
                self.val(Bitcast, ti, &[v])
            }
            Ty::Arr(e, n) => {
                let ew = e.words() as usize;
                let parts: Vec<u32> = (0..*n as usize).map(|i| self.from_words(e, &w[i * ew..(i + 1) * ew])).collect();
                self.val(CompositeConstruct, ti, &parts)
            }
            _ => unreachable!(),
        }
    }
    fn to_words(&mut self, t: &Ty, v: u32) -> Vec<u32> {
        let u = self.m.u32t();
        match t {
            Ty::U32 => vec![v],
            Ty::I32 | Ty::F32 => vec![self.val(Bitcast, u, &[v])],
            Ty::Bool => {
                let (c1, c0) = (self.m.cu(1), self.m.cu(0));
                vec![self.val(Select, u, &[v, c1, c0])]
            }
            Ty::I64 | Ty::U64 | Ty::F64 => {
                let v2 = self.m.tk(TK::Vec(u, 2));
                let x = self.val(Bitcast, v2, &[v]);
                vec![self.val(CompositeExtract, u, &[x, 0]), self.val(CompositeExtract, u, &[x, 1])]
            }
            Ty::Arr(e, n) => {
                let et = self.m.ty(e);
                let mut out = Vec::new();
                for i in 0..*n {
                    let x = self.val(CompositeExtract, et, &[v, i]);
                    out.extend(self.to_words(e, x));
                }
                out
            }
            _ => unreachable!(),
        }
    }
    fn load_place(&mut self, p: &Place, t: &Ty) -> u32 {
        match p {
            Place::Var(var, chain) => {
                let ti = self.m.ty(t);
                let ptr = if chain.is_empty() {
                    *var
                } else {
                    let pt = self.m.ptr(SC_Function, ti);
                    let mut a = vec![*var];
                    a.extend(chain);
                    self.val(AccessChain, pt, &a)
                };
                self.val(Load, ti, &[ptr])
            }
            Place::Words(buf, at, stride) => {
                let w: Vec<u32> = (0..t.words())
                    .map(|j| {
                        let o = self.m.cu(j * stride);
                        let i = if j == 0 { *at } else { self.addu(*at, o) };
                        self.load_word(*buf, i)
                    })
                    .collect();
                self.from_words(t, &w)
            }
        }
    }
    fn store_place(&mut self, p: &Place, t: &Ty, v: u32) {
        match p {
            Place::Var(var, chain) => {
                let ptr = if chain.is_empty() {
                    *var
                } else {
                    let ti = self.m.ty(t);
                    let pt = self.m.ptr(SC_Function, ti);
                    let mut a = vec![*var];
                    a.extend(chain);
                    self.val(AccessChain, pt, &a)
                };
                self.op(Store, &[ptr, v]);
            }
            Place::Words(buf, at, stride) => {
                let w = self.to_words(t, v);
                for (j, x) in w.into_iter().enumerate() {
                    let o = self.m.cu(j as u32 * stride);
                    let i = if j == 0 { *at } else { self.addu(*at, o) };
                    self.store_word(*buf, i, x);
                }
            }
        }
    }

    /// where an expression's value lives, when it is a place (locals, parameters, their elements); None for values
    fn place(&mut self, e: &Expr) -> R<Option<Place>> {
        Ok(Some(match &e.k {
            EK::Local(id) => Place::Var(self.locals[*id], Vec::new()),
            EK::Param(i) => match self.params[*i].kind {
                PK::Col | PK::Uni => Place::Var(self.kc().var[i], Vec::new()),
                PK::Out => {
                    let at = self.kc().out_base;
                    let at = self.addc(at, self.lay.slot[*i]);
                    Place::Words(self.kc().bufs[B_OUT as usize], at, 1)
                }
                _ => return Ok(None),
            },
            EK::Index(b, i) => {
                let iv = self.expr(i)?;
                let iv = self.as_u32(iv, &i.ty);
                if let EK::Param(p) = b.k {
                    let pr = &self.params[p];
                    match pr.kind {
                        PK::Scr { .. } => {
                            // element k of this lane: base + k * words * 64, its words 64 apart
                            let w = pr.ty.words();
                            let base = self.kc().scr[&p].0;
                            let o = self.mulc(iv, w * WG);
                            let at = self.addu(base, o);
                            return Ok(Some(Place::Words(self.kc().bufs[B_SCR as usize], at, WG)));
                        }
                        PK::Put { .. } => {
                            let o = self.mulc(iv, pr.ty.words());
                            let base = self.kc().put[&p].0;
                            let at = self.addu(base, o);
                            return Ok(Some(Place::Words(self.kc().bufs[B_PUT as usize], at, 1)));
                        }
                        PK::Out => {
                            let ew = e.ty.words();
                            let base = self.kc().out_base;
                            let base = self.addc(base, self.lay.slot[p]);
                            let o = self.mulc(iv, ew);
                            let at = self.addu(base, o);
                            return Ok(Some(Place::Words(self.kc().bufs[B_OUT as usize], at, 1)));
                        }
                        PK::Rag | PK::Tab => return Ok(None),
                        _ => {}
                    }
                }
                match self.place(b)? {
                    Some(Place::Var(v, mut chain)) => {
                        chain.push(iv);
                        Place::Var(v, chain)
                    }
                    Some(Place::Words(buf, at, stride)) => {
                        // an element of an array held in words
                        let ew = e.ty.words();
                        let o = self.mulc(iv, ew * stride);
                        let at = self.addu(at, o);
                        Place::Words(buf, at, stride)
                    }
                    None => return Ok(None),
                }
            }
            _ => return Ok(None),
        }))
    }

    fn int_kind(&self, t: &Ty) -> (u32, bool) {
        match t {
            Ty::I64 => (64, true),
            Ty::U64 => (64, false),
            Ty::I32 => (32, true),
            _ => (32, false),
        }
    }

    fn cast(&mut self, v: u32, from: &Ty, to: &Ty) -> u32 {
        if from == to {
            return v;
        }
        let tt = self.m.ty(to);
        if *from == Ty::Bool {
            let (one, zero) = (self.m.konst(to, 1), self.m.konst(to, 0));
            return self.val(Select, tt, &[v, one, zero]);
        }
        match (from.float(), to.float()) {
            (true, true) => self.val(FConvert, tt, &[v]),
            (true, false) => self.val(if to.signed() { ConvertFToS } else { ConvertFToU }, tt, &[v]),
            (false, true) => self.val(if from.signed() { ConvertSToF } else { ConvertUToF }, tt, &[v]),
            (false, false) => {
                let (fw, fs) = self.int_kind(from);
                let (tw, ts) = self.int_kind(to);
                let mut x = v;
                if fw != tw {
                    let mid = self.m.tk(TK::Int(tw, fs));
                    x = self.val(if fs { SConvert } else { UConvert }, mid, &[x]);
                }
                if fs != ts {
                    x = self.val(Bitcast, tt, &[x]);
                }
                x
            }
        }
    }

    fn bin(&mut self, op: Bin, t: &Ty, a: u32, b: u32, bt: &Ty) -> u32 {
        let ti = self.m.ty(t);
        let bo = self.m.ty(&Ty::Bool);
        if *t == Ty::Bool {
            return match op {
                Bin::And | Bin::LAnd => self.val(LogicalAnd, bo, &[a, b]),
                Bin::Or | Bin::LOr => self.val(LogicalOr, bo, &[a, b]),
                Bin::Xor | Bin::Ne => self.val(LogicalNotEqual, bo, &[a, b]),
                Bin::Eq => self.val(LogicalEqual, bo, &[a, b]),
                _ => unreachable!(),
            };
        }
        if t.float() {
            return match op {
                Bin::Add => self.fval(FAdd, ti, &[a, b]),
                Bin::Sub => self.fval(FSub, ti, &[a, b]),
                Bin::Mul => self.fval(FMul, ti, &[a, b]),
                Bin::Div if self.fast => self.fval(FDiv, ti, &[a, b]),
                Bin::Div => {
                    let f = self.helper(if *t == Ty::F64 { "__div_f64" } else { "__div_f32" });
                    self.val(FunctionCall, ti, &[f, a, b])
                }
                Bin::Rem => self.fval(FRem, ti, &[a, b]),
                Bin::Eq => self.val(FOrdEqual, bo, &[a, b]),
                Bin::Ne => self.val(FUnordNotEqual, bo, &[a, b]),
                Bin::Lt => self.val(FOrdLessThan, bo, &[a, b]),
                Bin::Le => self.val(FOrdLessThanEqual, bo, &[a, b]),
                Bin::Gt => self.val(FOrdGreaterThan, bo, &[a, b]),
                Bin::Ge => self.val(FOrdGreaterThanEqual, bo, &[a, b]),
                _ => unreachable!(),
            };
        }
        let s = t.signed();
        match op {
            Bin::Add => self.val(IAdd, ti, &[a, b]),
            Bin::Sub => self.val(ISub, ti, &[a, b]),
            Bin::Mul => self.val(IMul, ti, &[a, b]),
            Bin::Div => self.val(if s { SDiv } else { UDiv }, ti, &[a, b]),
            Bin::Rem => self.val(if s { SRem } else { UMod }, ti, &[a, b]),
            Bin::And => self.val(BitwiseAnd, ti, &[a, b]),
            Bin::Or => self.val(BitwiseOr, ti, &[a, b]),
            Bin::Xor => self.val(BitwiseXor, ti, &[a, b]),
            Bin::Shl | Bin::Shr => {
                // the amount mod the width (as wrapping_shl / wrapping_shr)
                let bw = self.m.ty(bt);
                let mask = self.m.konst(bt, if t.wide() { 63 } else { 31 });
                let amt = self.val(BitwiseAnd, bw, &[b, mask]);
                let o = match op {
                    Bin::Shl => ShiftLeftLogical,
                    _ if s => ShiftRightArithmetic,
                    _ => ShiftRightLogical,
                };
                self.val(o, ti, &[a, amt])
            }
            Bin::Eq => self.val(IEqual, bo, &[a, b]),
            Bin::Ne => self.val(INotEqual, bo, &[a, b]),
            Bin::Lt => self.val(if s { SLessThan } else { ULessThan }, bo, &[a, b]),
            Bin::Le => self.val(if s { SLessThanEqual } else { ULessThanEqual }, bo, &[a, b]),
            Bin::Gt => self.val(if s { SGreaterThan } else { UGreaterThan }, bo, &[a, b]),
            Bin::Ge => self.val(if s { SGreaterThanEqual } else { UGreaterThanEqual }, bo, &[a, b]),
            Bin::LAnd | Bin::LOr => unreachable!(),
        }
    }

    fn expr(&mut self, e: &Expr) -> R<u32> {
        let t = &e.ty;
        Ok(match &e.k {
            EK::Int(v) => {
                let bits = if t.wide() { *v } else { *v & 0xFFFF_FFFF };
                self.m.konst(t, bits)
            }
            EK::Float(s) => {
                let bits = if *t == Ty::F64 { s.parse::<f64>().unwrap().to_bits() } else { s.parse::<f32>().unwrap().to_bits() as u64 };
                self.m.konst(t, bits)
            }
            EK::Bool(b) => self.m.konst(&Ty::Bool, *b as u64),
            EK::Local(_) | EK::Param(_) => {
                let p = self.place(e)?.unwrap();
                self.load_place(&p, t)
            }
            EK::Name(_) => unreachable!(),
            EK::Bin(op, a, b) if op.logic() => {
                // short-circuit through a variable
                let var = self.new_var(&Ty::Bool);
                let av = self.expr(a)?;
                self.op(Store, &[var, av]);
                let (then, merge) = (self.m.id(), self.m.id());
                self.op(SelectionMerge, &[merge, 0]);
                if *op == Bin::LAnd {
                    self.op(BranchConditional, &[av, then, merge]);
                } else {
                    self.op(BranchConditional, &[av, merge, then]);
                }
                self.done = true;
                self.label(then);
                let bv = self.expr(b)?;
                self.op(Store, &[var, bv]);
                self.branch(merge);
                self.label(merge);
                let bo = self.m.ty(&Ty::Bool);
                self.val(Load, bo, &[var])
            }
            EK::Bin(op, a, b) => {
                let (av, bv) = (self.expr(a)?, self.expr(b)?);
                self.bin(*op, &a.ty, av, bv, &b.ty)
            }
            EK::Un(op, a) => {
                let v = self.expr(a)?;
                let ti = self.m.ty(t);
                match (op, t) {
                    (Un::Neg, t) if t.float() => self.fval(FNegate, ti, &[v]),
                    (Un::Neg, _) => self.val(SNegate, ti, &[v]),
                    (Un::Not, Ty::Bool) => self.val(LogicalNot, ti, &[v]),
                    (Un::Not, _) => self.val(Not, ti, &[v]),
                }
            }
            EK::Cast(a, to) => {
                let v = self.expr(a)?;
                self.cast(v, &a.ty, to)
            }
            EK::Index(b, i) => {
                if let EK::Param(p) = b.k {
                    if matches!(self.params[p].kind, PK::Rag | PK::Tab) {
                        let iv = self.expr(i)?;
                        let iv = self.as_u32(iv, &i.ty);
                        return Ok(self.element(p, iv));
                    }
                }
                match self.place(e)? {
                    Some(p) => self.load_place(&p, t),
                    None => {
                        // an element of an array value: through a temporary
                        let bv = self.expr(b)?;
                        let tmp = self.new_var(&b.ty);
                        self.op(Store, &[tmp, bv]);
                        let iv = self.expr(i)?;
                        self.load_place(&Place::Var(tmp, vec![iv]), t)
                    }
                }
            }
            EK::Method(r, m, args) => self.method(e, r, m, args)?,
            EK::Call(n, args) => {
                let vs = args.iter().map(|a| self.expr(a)).collect::<R<Vec<u32>>>()?;
                let ti = self.m.ty(t);
                if n.contains("from_bits") {
                    self.val(Bitcast, ti, &[vs[0]])
                } else {
                    let mut a = vec![self.helper(n)];
                    a.extend(vs);
                    self.val(FunctionCall, ti, &a)
                }
            }
            EK::If(c, x, y) => {
                let var = self.new_var(t);
                let cv = self.expr(c)?;
                let (lt, lf, merge) = (self.m.id(), self.m.id(), self.m.id());
                self.op(SelectionMerge, &[merge, 0]);
                self.op(BranchConditional, &[cv, lt, lf]);
                self.done = true;
                for (l, b) in [(lt, x), (lf, y)] {
                    self.label(l);
                    if let Some(v) = self.block(b)? {
                        if !self.done {
                            self.op(Store, &[var, v]);
                        }
                    }
                    self.branch(merge);
                }
                self.label(merge);
                let ti = self.m.ty(t);
                self.val(Load, ti, &[var])
            }
            EK::Rep(v, n) => {
                let x = self.expr(v)?;
                let ti = self.m.ty(t);
                let parts = vec![x; *n as usize];
                self.val(CompositeConstruct, ti, &parts)
            }
            EK::List(vs) => {
                let parts = vs.iter().map(|a| self.expr(a)).collect::<R<Vec<u32>>>()?;
                let ti = self.m.ty(t);
                self.val(CompositeConstruct, ti, &parts)
            }
        })
    }

    /// the function id of helper `n` (defined before the caller: helpers call earlier ones, the prelude comes first)
    fn helper(&self, n: &str) -> u32 {
        self.fn_ids.iter().find(|x| self.m_fn_name(x.1) == n).unwrap().0
    }

    fn m_fn_name(&self, i: u32) -> String {
        FN_NAMES.with(|n| n.borrow()[i as usize].clone())
    }

    /// element `iv` of rag / table `p`
    fn element(&mut self, p: usize, iv: u32) -> u32 {
        let pr = &self.params[p];
        let (buf, off) = match pr.kind {
            PK::Rag => (self.kc().bufs[B_DATA as usize], Some(self.kc().rag[&p].0)),
            _ => (self.kc().bufs[(B_TAB + self.lay.slot[p]) as usize], None),
        };
        let et = pr.ty.clone();
        let u = self.m.u32t();
        match et {
            Ty::U8 | Ty::U16 => {
                let (sh, m, lg) = if et == Ty::U8 { (2, 3, 3) } else { (1, 1, 4) };
                let (csh, cm, clg) = (self.m.cu(sh), self.m.cu(m), self.m.cu(lg));
                let wi = self.val(ShiftRightLogical, u, &[iv, csh]);
                let wi = match off {
                    Some(o) => self.addu(o, wi),
                    None => wi,
                };
                let w = self.load_word(buf, wi);
                let lo = self.val(BitwiseAnd, u, &[iv, cm]);
                let s = self.val(ShiftLeftLogical, u, &[lo, clg]);
                let x = self.val(ShiftRightLogical, u, &[w, s]);
                let mask = self.m.cu(if et == Ty::U8 { 0xFF } else { 0xFFFF });
                self.val(BitwiseAnd, u, &[x, mask])
            }
            t => {
                let w = t.words();
                let at = self.mulc(iv, w);
                let at = match off {
                    Some(o) => self.addu(o, at),
                    None => at,
                };
                self.load_place(&Place::Words(buf, at, 1), &t)
            }
        }
    }

    fn method(&mut self, e: &Expr, r: &Expr, m: &str, args: &[Expr]) -> R<u32> {
        if let (EK::Param(p), Ty::Unit) = (&r.k, &r.ty) {
            let p = *p;
            let pr = &self.params[p];
            return Ok(match (m, &pr.kind) {
                ("len", PK::Rag) => self.kc().rag[&p].1,
                ("len", PK::Scr { .. }) => self.kc().scr[&p].1,
                ("len", PK::Put { .. }) => self.kc().put[&p].1,
                ("len", _) => self.kc().tab_len[&p],
                ("add", PK::Acc) => {
                    let iv = self.expr(&args[0])?;
                    let iv = self.as_u32(iv, &args[0].ty);
                    let v = self.expr(&args[1])?;
                    let v = self.as_u32(v, &args[1].ty);
                    let buf = self.kc().bufs[(B_TAB + self.lay.n_tab + self.lay.slot[p]) as usize];
                    let ptr = self.word_ptr(buf, iv);
                    let (scope, sem) = (self.m.cu(1), self.m.cu(0));
                    let u = self.m.u32t();
                    self.val(AtomicIAdd, u, &[ptr, scope, sem, v]);
                    return Ok(self.m.cu(0));
                }
                _ => {
                    // word(w): the packed word
                    let iv = self.expr(&args[0])?;
                    let iv = self.as_u32(iv, &args[0].ty);
                    let (buf, at) = match pr.kind {
                        PK::Rag => {
                            let o = self.kc().rag[&p].0;
                            (self.kc().bufs[B_DATA as usize], self.addu(o, iv))
                        }
                        _ => (self.kc().bufs[(B_TAB + self.lay.slot[p]) as usize], iv),
                    };
                    self.load_word(buf, at)
                }
            });
        }
        let t = &e.ty;
        let rt = r.ty.clone();
        let ti = self.m.ty(t);
        let rv = self.expr(r)?;
        let av = args.iter().map(|a| self.expr(a)).collect::<R<Vec<u32>>>()?;
        let pick = |f: u32, s: u32, u: u32| if rt.float() { f } else if rt.signed() { s } else { u };
        Ok(match m {
            "min" => self.ext(ti, pick(GL_FMin, GL_SMin, GL_UMin), &[rv, av[0]]),
            "max" => self.ext(ti, pick(GL_FMax, GL_SMax, GL_UMax), &[rv, av[0]]),
            "clamp" => {
                let x = self.ext(ti, pick(GL_FMax, GL_SMax, GL_UMax), &[rv, av[0]]);
                self.ext(ti, pick(GL_FMin, GL_SMin, GL_UMin), &[x, av[1]])
            }
            "abs" => self.ext(ti, if rt.float() { GL_FAbs } else { GL_SAbs }, &[rv]),
            "floor" => self.ext(ti, GL_Floor, &[rv]),
            "ceil" => self.ext(ti, GL_Ceil, &[rv]),
            "sqrt" if self.fast => self.ext(ti, GL_Sqrt, &[rv]),
            "sqrt" => {
                let f = self.helper(if rt == Ty::F64 { "__sqrt_f64" } else { "__sqrt_f32" });
                self.val(FunctionCall, ti, &[f, rv])
            }
            "fast_exp" => self.ext(ti, GL_Exp, &[rv]),
            "fast_ln" => self.ext(ti, GL_Log, &[rv]),
            "fast_powf" => self.ext(ti, GL_Pow, &[rv, av[0]]),
            "to_bits" => self.val(Bitcast, ti, &[rv]),
            _ => unreachable!(),
        })
    }

    /// statements; the block's value (its tail) when it has one
    fn block(&mut self, b: &Block) -> R<Option<u32>> {
        for s in &b.stmts {
            if self.done {
                // code after break / continue / return
                return Ok(None);
            }
            self.stmt(s)?;
        }
        if self.done {
            return Ok(None);
        }
        b.tail.as_ref().map(|t| self.expr(t)).transpose()
    }

    fn stmt(&mut self, s: &Stmt) -> R<()> {
        match s {
            Stmt::Let { id, init, .. } => {
                let v = self.expr(init)?;
                let var = self.locals[*id];
                self.op(Store, &[var, v]);
            }
            Stmt::Assign { place, op, val } => {
                let p = self.place(place)?.unwrap();
                let v = self.expr(val)?;
                let v = match op {
                    None => v,
                    Some(op) => {
                        let cur = self.load_place(&p, &place.ty);
                        self.bin(*op, &place.ty, cur, v, &val.ty)
                    }
                };
                self.store_place(&p, &place.ty, v);
            }
            Stmt::If { cond, then, els } => {
                let c = self.expr(cond)?;
                let (lt, merge) = (self.m.id(), self.m.id());
                let lf = if els.is_some() { self.m.id() } else { merge };
                self.op(SelectionMerge, &[merge, 0]);
                self.op(BranchConditional, &[c, lt, lf]);
                self.done = true;
                self.label(lt);
                self.block(then)?;
                self.branch(merge);
                if let Some(e) = els {
                    self.label(lf);
                    self.block(e)?;
                    self.branch(merge);
                }
                self.label(merge);
            }
            Stmt::While { cond, body } => self.lp(Some(cond), None, body, false)?,
            Stmt::Loop { body } => self.lp(None, None, body, false)?,
            Stmt::For { id, lo, hi, body, .. } => {
                let var = self.locals[*id];
                let l = self.expr(lo)?;
                self.op(Store, &[var, l]);
                let h = self.expr(hi)?;
                let hv = self.new_var(&lo.ty);
                self.op(Store, &[hv, h]);
                let small = matches!((&lo.k, &hi.k), (EK::Int(a), EK::Int(b)) if b.saturating_sub(*a) <= 16);
                self.lp(None, Some((var, hv, lo.ty.clone())), body, small)?;
            }
            Stmt::Break => {
                let (merge, _) = *self.loops.last().unwrap();
                self.branch(merge);
            }
            Stmt::Continue => {
                let (_, cont) = *self.loops.last().unwrap();
                self.branch(cont);
            }
            Stmt::Return(v, _) => {
                match v {
                    Some(x) => {
                        let r = self.expr(x)?;
                        self.op(ReturnValue, &[r]);
                    }
                    None => self.op(Return, &[]),
                }
                self.done = true;
            }
            Stmt::Expr(x) => {
                self.expr(x)?;
            }
        }
        Ok(())
    }

    /// a loop: header (merge declaration) -> condition -> body -> continue (step) -> header
    fn lp(&mut self, cond: Option<&Expr>, range: Option<(u32, u32, Ty)>, body: &Block, unroll: bool) -> R<()> {
        let (header, test, lbody, cont, merge) = (self.m.id(), self.m.id(), self.m.id(), self.m.id(), self.m.id());
        self.branch(header);
        self.label(header);
        self.op(LoopMerge, &[merge, cont, u32::from(unroll)]);
        self.op(Branch, &[test]);
        self.done = true;
        self.label(test);
        let bo = self.m.ty(&Ty::Bool);
        match (cond, &range) {
            (Some(c), _) => {
                let v = self.expr(c)?;
                self.op(BranchConditional, &[v, lbody, merge]);
            }
            (None, Some((var, hv, t))) => {
                let ti = self.m.ty(t);
                let i = self.val(Load, ti, &[*var]);
                let h = self.val(Load, ti, &[*hv]);
                let c = self.val(if t.signed() { SLessThan } else { ULessThan }, bo, &[i, h]);
                self.op(BranchConditional, &[c, lbody, merge]);
            }
            _ => self.op(Branch, &[lbody]),
        }
        self.done = true;
        self.label(lbody);
        self.loops.push((merge, cont));
        self.block(body)?;
        self.loops.pop();
        self.branch(cont);
        self.label(cont);
        if let Some((var, _, t)) = &range {
            let ti = self.m.ty(t);
            let i = self.val(Load, ti, &[*var]);
            let one = self.m.konst(t, 1);
            let n = self.val(IAdd, ti, &[i, one]);
            self.op(Store, &[*var, n]);
        }
        self.op(Branch, &[header]);
        self.done = true;
        self.label(merge);
        Ok(())
    }

    /// OpFunction .. OpFunctionEnd around the body
    fn finish(self, fid: u32, ret: u32, fty: u32, params: &[u32], entry: u32) -> Vec<u32> {
        let mut out = Vec::new();
        ins(&mut out, Function, &[ret, fid, 0, fty]);
        out.extend_from_slice(params);
        ins(&mut out, Label, &[entry]);
        out.extend(self.vars);
        out.extend(self.body);
        ins(&mut out, FunctionEnd, &[]);
        out
    }
}

thread_local! {
    static FN_NAMES: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The SPIR-V words of the kernel; whether it needs 64-bit integers / floats.
pub fn module(k: &Kernel, lay: &Layout) -> R<(Vec<u32>, bool, bool)> {
    let mut m = M { next: 0, caps: vec![CAP_Shader], ann: Vec::new(), glob: Vec::new(), funcs: Vec::new(), tys: HashMap::new(), consts: HashMap::new(), glsl: 0 };
    m.glsl = m.id();
    let main = m.id();
    let u = m.u32t();
    let v3 = m.tk(TK::Vec(u, 3));
    let pin = m.ptr(SC_Input, v3);
    let builtin = |m: &mut M, b: u32| {
        let id = m.id();
        ins(&mut m.glob, Variable, &[pin, id, SC_Input]);
        ins(&mut m.ann, Decorate, &[id, DEC_BuiltIn, b]);
        id
    };
    let gid = builtin(&mut m, BI_GlobalInvocationId);
    let lid = builtin(&mut m, BI_LocalInvocationId);
    let wid = builtin(&mut m, BI_WorkgroupId);
    // the word buffers
    let rt = m.tk(TK::RtArr(u));
    let st = m.tk(TK::Struct(vec![rt]));
    ins(&mut m.ann, Decorate, &[st, DEC_Block]);
    ins(&mut m.ann, MemberDecorate, &[st, 0, DEC_Offset, 0]);
    let pst = m.ptr(SC_StorageBuffer, st);
    let mut bufs = Vec::new();
    for b in 0..B_TAB + lay.n_tab + lay.n_acc {
        let id = m.id();
        ins(&mut m.glob, Variable, &[pst, id, SC_StorageBuffer]);
        ins(&mut m.ann, Decorate, &[id, DEC_DescriptorSet, 0]);
        ins(&mut m.ann, Decorate, &[id, DEC_Binding, b]);
        bufs.push(id);
    }
    // push constant: { u32 n }
    let pc_t = m.id();
    ins(&mut m.glob, TypeStruct, &[pc_t, u]);
    ins(&mut m.ann, Decorate, &[pc_t, DEC_Block]);
    ins(&mut m.ann, MemberDecorate, &[pc_t, 0, DEC_Offset, 0]);
    let ppc = m.ptr(SC_PushConstant, pc_t);
    let pc = m.id();
    ins(&mut m.glob, Variable, &[ppc, pc, SC_PushConstant]);

    // helpers
    FN_NAMES.with(|n| *n.borrow_mut() = k.fns.iter().map(|f| f.name.clone()).collect());
    let mut fn_ids: Vec<(u32, u32)> = Vec::new();
    for (fi, f) in k.fns.iter().enumerate() {
        let fid = m.id();
        let ret = m.ty(&f.ret);
        let pts: Vec<u32> = f.params.iter().map(|p| m.ty(&p.1)).collect();
        let fty = m.tk(TK::Fn(ret, pts.clone()));
        let mut pins = Vec::new();
        let mut pvals = Vec::new();
        for &pt in &pts {
            let id = m.id();
            ins(&mut pins, FunctionParameter, &[pt, id]);
            pvals.push(id);
        }
        let entry = m.id();
        let ids = fn_ids.clone();
        let mut g = F { m: &mut m, params: &[], lay, fn_ids: &ids, vars: Vec::new(), body: Vec::new(), locals: Vec::new(), local_ty: &f.locals, loops: Vec::new(), done: false, kc: None, fast: k.fast };
        g.locals = f.locals.iter().map(|t| g.new_var(t)).collect::<Vec<u32>>();
        for (p, v) in f.params.iter().zip(&pvals) {
            let var = g.locals[p.2];
            g.op(Store, &[var, *v]);
        }
        let tail = g.block(&f.body)?;
        if !g.done {
            match tail {
                Some(v) => g.op(ReturnValue, &[v]),
                None => g.op(Return, &[]),
            }
        }
        let _ = g.local_ty;
        let words = g.finish(fid, ret, fty, &pins, entry);
        m.funcs.extend(words);
        fn_ids.push((fid, fi as u32));
    }

    // main
    let void = m.tk(TK::Void);
    let fty = m.tk(TK::Fn(void, vec![]));
    let entry = m.id();
    let mut g = F { m: &mut m, params: &k.params, lay, fn_ids: &fn_ids, vars: Vec::new(), body: Vec::new(), locals: Vec::new(), local_ty: &k.locals, loops: Vec::new(), done: false, kc: None, fast: k.fast };
    g.locals = k.locals.iter().map(|t| g.new_var(t)).collect::<Vec<u32>>();
    let gv = g.val(Load, v3, &[gid]);
    let item = g.val(CompositeExtract, u, &[gv, 0]);
    let ppu = g.m.ptr(SC_PushConstant, u);
    let c0 = g.m.cu(0);
    let np = g.val(AccessChain, ppu, &[pc, c0]);
    let n = g.val(Load, u, &[np]);
    let bo = g.m.ty(&Ty::Bool);
    let past = g.val(UGreaterThanEqual, bo, &[item, n]);
    let (lret, lgo) = (g.m.id(), g.m.id());
    g.op(SelectionMerge, &[lgo, 0]);
    g.op(BranchConditional, &[past, lret, lgo]);
    g.label(lret);
    g.op(Return, &[]);
    g.label(lgo);
    let mut kc = KCx { rag: HashMap::new(), var: HashMap::new(), out_base: 0, scr: HashMap::new(), put: HashMap::new(), tab_len: HashMap::new(), bufs: bufs.clone() };
    let rec = g.mulc(item, lay.rec);
    let ub = g.load_word(bufs[B_ITEMS as usize], rec);
    let mut scr_wl: Option<(u32, u32)> = None;
    for (i, p) in k.params.iter().enumerate() {
        let s = lay.slot[i];
        match &p.kind {
            PK::Rag | PK::Put { .. } => {
                let a = g.addc(rec, s);
                let off = g.load_word(bufs[B_ITEMS as usize], a);
                let a = g.addc(rec, s + 1);
                let len = g.load_word(bufs[B_ITEMS as usize], a);
                let m = if matches!(p.kind, PK::Rag) { &mut kc.rag } else { &mut kc.put };
                m.insert(i, (off, len));
            }
            PK::Col => {
                let at = g.addc(rec, s);
                let v = g.load_place(&Place::Words(bufs[B_ITEMS as usize], at, 1), &p.ty);
                let var = g.new_var(&p.ty);
                g.op(Store, &[var, v]);
                kc.var.insert(i, var);
            }
            PK::Uni => {
                let at = g.addc(ub, s);
                let v = g.load_place(&Place::Words(bufs[B_UNI as usize], at, 1), &p.ty);
                let var = g.new_var(&p.ty);
                g.op(Store, &[var, v]);
                kc.var.insert(i, var);
            }
            PK::Tab | PK::Acc => {
                // lengths after the uniforms: tables, then accumulators
                let o = if matches!(p.kind, PK::Tab) { s } else { lay.n_tab + s };
                let at = g.addc(ub, lay.uni_words + o);
                let v = g.load_word(bufs[B_UNI as usize], at);
                kc.tab_len.insert(i, v);
            }
            PK::Out => {}
            PK::Scr { by, add } => {
                let (wv, lv) = *scr_wl.get_or_insert_with(|| {
                    let w = g.val(Load, v3, &[wid]);
                    let w = g.val(CompositeExtract, u, &[w, 0]);
                    let l = g.val(Load, v3, &[lid]);
                    let l = g.val(CompositeExtract, u, &[l, 0]);
                    (w, l)
                });
                let gi = g.mulc(wv, lay.n_scr);
                let gi = g.addc(gi, s);
                let gb = g.load_word(bufs[B_GRP as usize], gi);
                let base = g.addu(gb, lv);
                let bi = k.params.iter().position(|q| q.name == *by).unwrap();
                let len = kc.rag[&bi].1;
                let len = g.addc(len, *add);
                kc.scr.insert(i, (base, len));
            }
        }
    }
    // outputs start at zero
    kc.out_base = g.mulc(item, lay.out_words);
    for j in 0..lay.out_words {
        let at = g.addc(kc.out_base, j);
        g.store_word(bufs[B_OUT as usize], at, c0);
    }
    g.kc = Some(kc);
    g.block(&k.body)?;
    if !g.done {
        g.op(Return, &[]);
    }
    let words = g.finish(main, void, fty, &[], entry);
    m.funcs.extend(words);

    // the module
    let mut out = vec![0x0723_0203, 0x0001_0300, 0, 0, 0];
    for &c in &m.caps {
        ins(&mut out, Capability, &[c]);
    }
    let mut a = vec![m.glsl];
    a.extend(words_of_str("GLSL.std.450"));
    ins(&mut out, ExtInstImport, &a);
    ins(&mut out, MemoryModel, &[0, 1]); // Logical GLSL450
    let mut a = vec![EM_GLCompute, main];
    a.extend(words_of_str("main"));
    a.extend([gid, lid, wid]);
    ins(&mut out, EntryPoint, &a);
    ins(&mut out, ExecutionMode, &[main, EXM_LocalSize, WG, 1, 1]);
    out.extend(&m.ann);
    out.extend(&m.glob);
    out.extend(&m.funcs);
    out[3] = m.next + 1;
    let (i64_, f64_) = (m.caps.contains(&CAP_Int64), m.caps.contains(&CAP_Float64));
    Ok((out, i64_, f64_))
}

#[allow(dead_code)]
fn _span(_: Span) {}
