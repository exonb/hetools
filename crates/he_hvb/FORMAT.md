# HVB3

One file holds a run's results or a report's data: typed columnar tables, opaque bins, texts, sections and report blocks.
Every number is little-endian. Nothing is compressed. There is no JSON.

## File

```
offset 0     magic "HVB3" (4 bytes), u32 version = 2 (1: column records of 80 bytes, no text format)
8 ..         blobs; each starts at an offset that is a multiple of 8 (zero padding between)
..           manifest, at a multiple of 8
..           zero padding to a multiple of 8
end - 16     u64 manifest offset, u32 manifest length, magic "HVB3"
```

A memory map starts on a page boundary, so a blob at an 8-aligned offset is aligned in memory for any element type up to
8 bytes and can be viewed in place (`&[f64]`, `Float64Array`).

## Manifest

The header, then the record arrays in this order, then the string area:

| part | bytes per record |
|---|---|
| header | 72 |
| sections | 32 |
| tables | 32 |
| columns | 88 |
| bins | 32 |
| texts | 32 |
| blocks | 24 |
| key-values | 24 |
| string area | (header) |

A string (`str` below) is `u32 offset, u32 length` into the string area, which is UTF-8. An index of `0xFFFFFFFF` means none.
The manifest length equals the sum of its parts exactly.

**Header** (72)

| at | type | field |
|---|---|---|
| 0 | u8 | kind: 0 run, 1 report |
| 1 | 3 bytes | zero |
| 4 | u32 x 7 | counts: sections, tables, columns, bins, texts, blocks, key-values |
| 32 | u32 | string area bytes |
| 36 | u32, u32 | key-values of the bundle: first, count |
| 44 | u32 | zero |
| 48 | str | program |
| 56 | str | version |
| 64 | u64 | created, unix seconds |

**Section** (32): `str name` (0), `str inputs` (8; `name=value` lines, for the log only), `u64 fingerprint` (16),
`u32 kv first` (24), `u32 kv count` (28).

**Table** (32): `str name` (0), `u64 rows` (8), `u32 section` (16), `u32 first column` (20), `u32 column count` (24),
`u32 flags` (28; bit 0: dictionary table). The columns of a table are the contiguous records `first .. first + count`.
Child columns of CSR columns are not in that range.

**Column** (88)

| at | type | field |
|---|---|---|
| 0 | str | name |
| 8 | str | text of a missing value at export (e.g. `NA`; empty by default) |
| 16 | u8 | type (below) |
| 17 | u8 | code type: dict: 1 u8, 2 u16, 3 u32; csr and utf8: 3; else the type itself |
| 18 | u8 | display decimals, 255 none |
| 19 | u8 | flags (0) |
| 20 | u32 | width: values per row (a matrix, row-major); 1 for a plain column |
| 24 | u64 | rows |
| 32 | u64 | blob offset |
| 40 | u64 | blob bytes |
| 48 | f64 | q16 scale |
| 56 | f64 | q16 zero |
| 64 | u64 | missing sentinel: the stored bit pattern, zero-extended |
| 72 | u32 | link: dict: the dictionary table; csr: the child column |
| 76 | u32 | zero |
| 80 | str | text format of the cells: a `he_rec::Fmt` tag (`num`, `fix:4`, `na:list:str`, ...); empty: none (`dp` and the missing text apply) |

**Bin** (32): `str name` (0), `u32 section` (8), `u8 codec` (12; 0 raw, 2 a he_rec binary record whose arrays are 8-aligned from its start), 3 zero bytes,
`u64 offset` (16), `u64 bytes` (24).

**Text** (32): `str name` (0), `u32 section` (8), `u32` zero, `u64 offset` (16), `u64 bytes` (24). UTF-8.

**Block** (24, reports): `u16 type` (0), `u16` zero, `u32 parent` (4), `u32 first child` (8), `u32 child count` (12),
`u32 kv first` (16), `u32 kv count` (20). Blocks are stored breadth first: roots first, and the children of a block are
contiguous. Block types are the report generator's.

**Key-value** (24): `str key` (0), `u8 kind` (8), 7 zero bytes, `u64 value` (16). Kinds: 0 u64, 1 i64, 2 f64 (bits),
3 string (`offset | length << 32` into the string area), 4 bool (0 / 1). The bundle, every section and every block own a
contiguous range of key-values.

## Column types

| code | type | blob | missing |
|---|---|---|---|
| 1 | u8 | rows x width u8 | sentinel (default 255) |
| 2 | u16 | u16 | sentinel (default 65535) |
| 3 | u32 | u32 | sentinel (default 2^32-1) |
| 4 | u64 | u64 | sentinel (default 2^64-1) |
| 5 | i8 | i8 | sentinel (default 127) |
| 6 | i16 | i16 | sentinel (default 32767) |
| 7 | i32 | i32 | sentinel (default 2^31-1) |
| 8 | i64 | i64 | sentinel (default 2^63-1) |
| 9 | f32 | f32 | NaN |
| 10 | f64 | f64 | NaN |
| 11 | bool | u8: 0, 1 | 255 |
| 12 | q16 | i16 code; value = zero + code x scale | -32768 |
| 13 | nlog10p | u16 = round(1000 x -log10 p), 0 and below -> 65534 | 65535 |
| 14 | dict | codes of the code type into the dictionary table (its first column, utf8) | max of the code type |
| 15 | csr | u32 offsets (rows + 1); row i = child elements `offsets[i] .. offsets[i+1]` | - |
| 16 | utf8 | u32 offsets (rows + 1), then the bytes; row i = `bytes[offsets[i] .. offsets[i+1]]` | - |

The sentinel of an integer column is the value at column offset 64; it is the max of the type unless the writer set
another. A dictionary table (table flag bit 0) has one utf8 column `value`; several dict columns may share it. A dict
column's own dictionary is named `<table>#<column>`. A child column (csr) has rows = the parent's last offset; its name is
`<column>.values`.

## Sections and copies

Tables, bins and texts name the section they belong to. A partial recompute copies a whole section from the old bundle:
its record, and the blobs of its tables (with their child columns and any dictionary table not yet present), bins and
texts, byte for byte.

## Writing

The writer appends each blob to `<path>.tmp` as it is given, then writes the manifest and the tail and renames the file
into place. An unfinished writer removes its temporary file.
