//! The data types of the format: column types, record kinds, values, and the manifest records as stored.

/// Bundle kind (header).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    Run = 0,
    Report = 1,
    /// the results of a design model, read beside the run bundle it was computed from
    Model = 2,
}

/// Column type codes (column record byte 16).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ColType {
    U8 = 1,
    U16 = 2,
    U32 = 3,
    U64 = 4,
    I8 = 5,
    I16 = 6,
    I32 = 7,
    I64 = 8,
    F32 = 9,
    F64 = 10,
    /// u8: 0, 1, 255 missing
    Bool = 11,
    /// i16 code: value = zero + code * scale
    Q16 = 12,
    /// u16 = round(1000 * -log10 p)
    Nlog10p = 13,
    /// u8 / u16 / u32 codes (`code`) into the first column of a dictionary table (`link`)
    Dict = 14,
    /// u32 offsets (len + 1) into a child column (`link`)
    Csr = 15,
    /// u32 offsets (len + 1), then the UTF-8 bytes
    Utf8 = 16,
}

impl ColType {
    pub fn from_u8(x: u8) -> Option<ColType> {
        use ColType::*;
        Some(match x {
            1 => U8,
            2 => U16,
            3 => U32,
            4 => U64,
            5 => I8,
            6 => I16,
            7 => I32,
            8 => I64,
            9 => F32,
            10 => F64,
            11 => Bool,
            12 => Q16,
            13 => Nlog10p,
            14 => Dict,
            15 => Csr,
            16 => Utf8,
            _ => return None,
        })
    }

    /// Bytes per stored element (Dict: of its code type, given separately; Csr / Utf8: one u32 offset).
    pub fn width(self) -> usize {
        use ColType::*;
        match self {
            U8 | I8 | Bool => 1,
            U16 | I16 | Q16 | Nlog10p => 2,
            U32 | I32 | F32 | Csr | Utf8 => 4,
            U64 | I64 | F64 => 8,
            Dict => 0,
        }
    }

    pub fn name(self) -> &'static str {
        use ColType::*;
        match self {
            U8 => "u8",
            U16 => "u16",
            U32 => "u32",
            U64 => "u64",
            I8 => "i8",
            I16 => "i16",
            I32 => "i32",
            I64 => "i64",
            F32 => "f32",
            F64 => "f64",
            Bool => "bool",
            Q16 => "q16",
            Nlog10p => "nlog10p",
            Dict => "dict",
            Csr => "csr",
            Utf8 => "utf8",
        }
    }

    /// The default missing sentinel: the max of an integer type, i16::MIN for q16, 255 for bool; 0 where none applies.
    pub fn default_missing(self) -> u64 {
        use ColType::*;
        match self {
            U8 | Bool => u8::MAX as u64,
            U16 | Nlog10p => u16::MAX as u64,
            U32 => u32::MAX as u64,
            U64 => u64::MAX,
            I8 => i8::MAX as u8 as u64,
            I16 => i16::MAX as u16 as u64,
            I32 => i32::MAX as u32 as u64,
            I64 => i64::MAX as u64,
            Q16 => i16::MIN as u16 as u64,
            F32 | F64 | Dict | Csr | Utf8 => 0,
        }
    }
}

/// Blob codecs of bins.
pub mod codec {
    pub const RAW: u8 = 0;
    /// a `he_rec` binary record (its arrays 8-aligned: read back in place, [`crate::rec`])
    pub const REC: u8 = 2;
}

/// A key-value value (header, section or block).
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    U64(u64),
    I64(i64),
    F64(f64),
    Str(String),
    Bool(bool),
}

impl Value {
    pub fn kind(&self) -> u8 {
        match self {
            Value::U64(_) => 0,
            Value::I64(_) => 1,
            Value::F64(_) => 2,
            Value::Str(_) => 3,
            Value::Bool(_) => 4,
        }
    }
    pub fn as_f64(&self) -> Option<f64> {
        match *self {
            Value::U64(x) => Some(x as f64),
            Value::I64(x) => Some(x as f64),
            Value::F64(x) => Some(x),
            Value::Bool(b) => Some(b as u8 as f64),
            Value::Str(_) => None,
        }
    }
    pub fn as_bool(&self) -> Option<bool> {
        match *self {
            Value::Bool(b) => Some(b),
            Value::U64(x) => Some(x != 0),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }
}

impl From<f64> for Value {
    fn from(x: f64) -> Value {
        Value::F64(x)
    }
}
impl From<u64> for Value {
    fn from(x: u64) -> Value {
        Value::U64(x)
    }
}
impl From<usize> for Value {
    fn from(x: usize) -> Value {
        Value::U64(x as u64)
    }
}
impl From<i64> for Value {
    fn from(x: i64) -> Value {
        Value::I64(x)
    }
}
impl From<bool> for Value {
    fn from(x: bool) -> Value {
        Value::Bool(x)
    }
}
impl From<&str> for Value {
    fn from(x: &str) -> Value {
        Value::Str(x.into())
    }
}
impl From<String> for Value {
    fn from(x: String) -> Value {
        Value::Str(x)
    }
}

/// No index (section of a table, link of a column, parent of a block).
pub const NONE: u32 = u32::MAX;
/// No display decimals.
pub const NO_DP: u8 = u8::MAX;

/// Table flag: a dictionary table (one utf8 column), not shown as a table of its own.
pub const TABLE_DICT: u32 = 1;

// ------------------------------------------------------------------------------------------------ records as stored

/// A string of the string area: (offset, length).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Str {
    pub off: u32,
    pub len: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Header {
    pub kind: u8,
    pub program: Str,
    pub version: Str,
    pub created: u64,
    pub kv_first: u32,
    pub kv_count: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SectionRec {
    pub name: Str,
    pub inputs: Str,
    pub fingerprint: u64,
    pub kv_first: u32,
    pub kv_count: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TableRec {
    pub name: Str,
    pub rows: u64,
    pub section: u32,
    pub col_first: u32,
    pub col_count: u32,
    pub flags: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ColRec {
    pub name: Str,
    /// text of a missing value at export
    pub na: Str,
    pub ty: u8,
    /// Dict: the code type (U8, U16, U32); Csr / Utf8: U32
    pub code: u8,
    /// display decimals, [`NO_DP`] none
    pub dp: u8,
    pub flags: u8,
    /// values per row (a matrix stored row-major); 1 for a plain column
    pub width: u32,
    /// rows
    pub len: u64,
    pub offset: u64,
    pub bytes: u64,
    pub scale: f64,
    pub zero: f64,
    /// missing sentinel, the bit pattern of the stored type zero-extended
    pub missing: u64,
    /// Dict: dictionary table index; Csr: child column index
    pub link: u32,
    /// the text format of the cells (a `he_rec::Fmt` tag; empty: none, the export uses `dp` / `na`)
    pub fmt: Str,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BinRec {
    pub name: Str,
    pub section: u32,
    pub codec: u8,
    pub offset: u64,
    pub bytes: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TextRec {
    pub name: Str,
    pub section: u32,
    pub offset: u64,
    pub bytes: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BlockRec {
    pub ty: u16,
    pub parent: u32,
    pub first_child: u32,
    pub child_count: u32,
    pub kv_first: u32,
    pub kv_count: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct KvRec {
    pub key: Str,
    pub kind: u8,
    /// u64 / i64 / f64 bits / bool, or a string as (offset | len << 32)
    pub value: u64,
}

/// The decoded manifest: records and the string area.
#[derive(Clone, Debug, PartialEq)]
pub struct Manifest {
    pub header: Header,
    pub sections: Vec<SectionRec>,
    pub tables: Vec<TableRec>,
    pub columns: Vec<ColRec>,
    pub bins: Vec<BinRec>,
    pub texts: Vec<TextRec>,
    pub blocks: Vec<BlockRec>,
    pub kvs: Vec<KvRec>,
    pub strings: Vec<u8>,
}
