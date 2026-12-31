//! The kernel subset, parsed: types, parameters, statements, expressions (types filled in by check.rs).

use proc_macro::Span;

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum Ty {
    Unit,
    Bool,
    I32,
    U32,
    F32,
    I64,
    U64,
    F64,
    /// element types of rags / tables only (read as u32)
    U8,
    U16,
    Arr(Box<Ty>, u32),
    /// an integer / float literal not settled yet
    ILit,
    FLit,
}

impl Ty {
    pub fn int(&self) -> bool {
        matches!(self, Ty::I32 | Ty::U32 | Ty::I64 | Ty::U64 | Ty::U8 | Ty::U16 | Ty::ILit)
    }
    pub fn float(&self) -> bool {
        matches!(self, Ty::F32 | Ty::F64 | Ty::FLit)
    }
    pub fn signed(&self) -> bool {
        matches!(self, Ty::I32 | Ty::I64)
    }
    pub fn wide(&self) -> bool {
        matches!(self, Ty::I64 | Ty::U64 | Ty::F64)
    }
    pub fn scalar(&self) -> bool {
        !matches!(self, Ty::Arr(..) | Ty::Unit)
    }
    /// 32-bit words of a value in a buffer
    pub fn words(&self) -> u32 {
        match self {
            Ty::Arr(e, n) => e.words() * n,
            t if t.wide() => 2,
            Ty::Unit => 0,
            _ => 1,
        }
    }
    /// bytes of a rag / table element
    pub fn elem_bytes(&self) -> u32 {
        match self {
            Ty::U8 => 1,
            Ty::U16 => 2,
            t => 4 * t.words(),
        }
    }
    /// the type a value read from a rag / table element has
    pub fn read(&self) -> Ty {
        match self {
            Ty::U8 | Ty::U16 => Ty::U32,
            t => t.clone(),
        }
    }
    pub fn rust(&self) -> String {
        match self {
            Ty::Unit => "()".into(),
            Ty::Bool => "bool".into(),
            Ty::I32 => "i32".into(),
            Ty::U32 => "u32".into(),
            Ty::F32 => "f32".into(),
            Ty::I64 => "i64".into(),
            Ty::U64 => "u64".into(),
            Ty::F64 => "f64".into(),
            Ty::U8 => "u8".into(),
            Ty::U16 => "u16".into(),
            Ty::Arr(e, n) => format!("[{}; {n}]", e.rust()),
            Ty::ILit => "i32".into(),
            Ty::FLit => "f32".into(),
        }
    }
}

#[derive(Clone, Debug)]
pub enum PK {
    Rag,
    Col,
    Uni,
    Tab,
    /// scratch as long as rag `by` plus `add`
    Scr { by: String, add: u32 },
    Out,
    /// an output slice per item, `len` elements: a host expression over the item's parameters
    Put { len: String },
    /// a shared array the items add into atomically (u32 / i32)
    Acc,
}

#[derive(Clone)]
pub struct Param {
    pub name: String,
    pub kind: PK,
    pub ty: Ty,
    pub sp: Span,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Bin {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    And,
    Or,
    Xor,
    Shl,
    Shr,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    LAnd,
    LOr,
}

impl Bin {
    pub fn cmp(self) -> bool {
        matches!(self, Bin::Eq | Bin::Ne | Bin::Lt | Bin::Le | Bin::Gt | Bin::Ge)
    }
    pub fn logic(self) -> bool {
        matches!(self, Bin::LAnd | Bin::LOr)
    }
    pub fn shift(self) -> bool {
        matches!(self, Bin::Shl | Bin::Shr)
    }
    pub fn sym(self) -> &'static str {
        match self {
            Bin::Add => "+",
            Bin::Sub => "-",
            Bin::Mul => "*",
            Bin::Div => "/",
            Bin::Rem => "%",
            Bin::And => "&",
            Bin::Or => "|",
            Bin::Xor => "^",
            Bin::Shl => "<<",
            Bin::Shr => ">>",
            Bin::Eq => "==",
            Bin::Ne => "!=",
            Bin::Lt => "<",
            Bin::Le => "<=",
            Bin::Gt => ">",
            Bin::Ge => ">=",
            Bin::LAnd => "&&",
            Bin::LOr => "||",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Un {
    Neg,
    Not,
}

#[derive(Clone)]
pub struct Expr {
    pub k: EK,
    pub ty: Ty,
    pub sp: Span,
}

#[derive(Clone)]
pub enum EK {
    Int(u64),
    /// the literal's digits (no suffix): both targets round from the same text
    Float(String),
    Bool(bool),
    /// a name; the checker resolves it: `Local(id)` or `Param(index)`
    Name(String),
    Local(usize),
    Param(usize),
    Bin(Bin, Box<Expr>, Box<Expr>),
    Un(Un, Box<Expr>),
    Cast(Box<Expr>, Ty),
    Index(Box<Expr>, Box<Expr>),
    Method(Box<Expr>, String, Vec<Expr>),
    /// helper function (index into Kernel::fns after checking) or a path such as `f32::from_bits`
    Call(String, Vec<Expr>),
    If(Box<Expr>, Block, Block),
    Rep(Box<Expr>, u32),
    List(Vec<Expr>),
}

#[derive(Clone)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    pub tail: Option<Box<Expr>>,
}

#[derive(Clone)]
pub enum Stmt {
    Let { name: String, id: usize, ty: Option<Ty>, init: Expr, sp: Span },
    Assign { place: Expr, op: Option<Bin>, val: Expr },
    If { cond: Expr, then: Block, els: Option<Block> },
    While { cond: Expr, body: Block },
    Loop { body: Block },
    For { name: String, id: usize, lo: Expr, hi: Expr, body: Block, sp: Span },
    Break,
    Continue,
    Return(Option<Expr>, Span),
    Expr(Expr),
}

#[derive(Clone)]
pub struct Fn {
    pub name: String,
    pub params: Vec<(String, Ty, usize)>,
    pub ret: Ty,
    pub body: Block,
    pub sp: Span,
    /// locals: id -> type (filled by the checker)
    pub locals: Vec<Ty>,
}

#[derive(Clone)]
pub struct Kernel {
    pub name: String,
    /// `math = fast`: the device's own `/` and `sqrt`, f64 as pairs of f32 (pair.rs)
    pub fast: bool,
    pub vis: proc_macro::TokenStream,
    pub params: Vec<Param>,
    pub body: Block,
    pub fns: Vec<Fn>,
    pub locals: Vec<Ty>,
    pub sp: Span,
}

pub struct Error(pub String, pub Span);
pub type Res<T> = Result<T, Error>;

pub fn err<T>(sp: Span, m: impl Into<String>) -> Res<T> {
    Err(Error(m.into(), sp))
}
