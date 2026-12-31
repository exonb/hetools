# SRA run (.sra) — on-disk format for a pure-Rust reader

Scope: read a local `.sra` (KAR archive of a KDB database or table, as served by NCBI S3) and produce per
spot READ / QUALITY / READ_LEN / READ_START / READ_TYPE (+ optional NAME), split into mates like
`fasterq-dump --split-files`. Aligned runs (cSRA) add §8.

Citations are `file:line` in NCBI's ncbi-vdb sources (github.com/ncbi/ncbi-vdb, public domain).

Verified on `SRR30424934.sra` (2,028,267,358 bytes, complete): all 2,529 blobs of READ / ALTREAD /
ORIGINAL_QUALITY parse; blobs 0, 1, 777, 1500, 2528 (39,538 spots incl. the last) are byte-identical in
bases and qualities to the FASTQ of libncbi-vdb; he_sra reproduces all 20,716,146 spots byte for byte.

All integers are little-endian unless a byte-order tag says otherwise. Every container below carries
an endian tag `0x05031988`; reading `0x88190305` means "byte-swap everything". NCBI never wrote big-endian
files to S3 in practice; support the swap only if cheap.

---------------------------------------------------------------------------------------------------

## 1. KAR archive

### 1.1 Header (24 bytes) — `interfaces/kfs/sra.h:86-101`, `libs/kfs/sra.c:52-58, 93-147`

| off | size | field |
|---|---|---|
| 0 | 8 | magic `"NCBI.sra"` |
| 8 | 4 | byte order: `0x05031988` (native) / `0x88190305` (swapped); anything else = corrupt |
| 12 | 4 | version, must be `1` (`FS_SRA_CUR_VERSION`, `sra.c:134, 285-305`) |
| 16 | 8 | `file_offset`: start of the data area; must be >= 24+4 |

The TOC occupies bytes `[24, file_offset)` (`sra.c:180-216`). File payload positions in the TOC are
relative to `file_offset` (`tocentry.c:1499-1530`, `offset + foffset`).

### 1.2 PBSTree (persisted binary search tree) — `libs/klib/pbstree-priv.h:63-81`, `pbstree-impl.c:76-133, 343-400, 775-835`

Used by the TOC and by metadata (§2.2).

```
u32 num_nodes            // 0 => empty tree, total size 4 bytes
u32 data_size            // total bytes of node payloads
uW  idx[num_nodes]       // W = 1 if data_size <= 256, 2 if <= 65536, else 4
u8  data[data_size]
```
Node `i` (0-based) payload = `data[idx[i] .. (i+1<n ? idx[i+1] : data_size)]`.
Tree byte size = `8 + num_nodes*W + data_size` (`pbstree-impl.c:78-101`). Nodes are stored sorted by key;
the reader can just iterate them in order.

### 1.3 TOC entries — `libs/kfs/tocentry.c:1412-1460, 1480-1590, 1669-1745`, types `libs/kfs/toc-priv.h:54-62`

The TOC is one PBSTree; each node payload:
```
u16 name_len; u8 name[name_len]      // single path component, no NUL
i64 mtime; u32 access; u8 type
type-specific tail
```
| type | meaning | tail |
|---|---|---|
| 1 dir | directory | the rest of the node payload is a nested PBSTree of its children (`tocentry.c:1480-1495`) |
| 2 file | contiguous file | `u64 offset` (relative to `file_offset`), `u64 size` |
| 3 chunked | sparse file | `u64 size; u32 count; {u64 logical_pos; u64 source_pos(+file_offset); u64 size}[count]` (`tocentry.c:1554-1600`) |
| 4 softlink / 5 hardlink | link | `u16 len; u8 target[len]` |
| 6 emptyfile | zero-length file | none |

Full path = parent path + `/` + name. A file whose `offset+size` exceeds the archive size becomes a
"zombie" (`tocentry.c:1518-1530`) — use this to reject a truncated download.

SRR30424934: `file_offset = 2480`; all payloads are type 2 except `lock` and every `idx0` (type 6).

---------------------------------------------------------------------------------------------------

## 2. Database / table layout

### 2.1 Directory structure — `libs/kdb/kdb-cmn.c:97-115`

A directory containing `tbl/` is a database, one containing `col/` is a table. Two shapes in the wild:

- **database** (all newer loads): `md/cur`, `tbl/SEQUENCE/{md/cur, col/<COL>/..., idx/...}`. Read the
  `SEQUENCE` table.
- **bare table** (older loads): `md/cur`, `col/<COL>/...`, `idx/...` at the root.

Each physical column directory: `idx` (header), `idx0`, `idx1`, `idx2`, `data`, `md/cur`, `md5`.
`md5` files and `lock` are ignored.

SRR30424934 (database, schema `NCBI:SRA:Illumina:db#2`, table `NCBI:SRA:Illumina:tbl:phred:v2#2`,
loader `general-loader 3.0.8` / formatter `sharq 3.0.11`), physical columns:

| column | type (col `md/cur` `schema@type`) | encoding (`schema@expr`) | data size |
|---|---|---|---|
| READ | `INSDC:2na:packed` | none (raw) | 1.55 GB |
| ALTREAD | `INSDC:4na:bin` | `zip_encoding#1` | 228 KB |
| ORIGINAL_QUALITY | `INSDC:quality:phred` | `zip_encoding#1` | 436 MB |
| SPOT_GROUP | `ascii` | `zip_encoding#1<0,1>` | 2.3 MB |
| NAME_FMT | `ascii` | `zip_encoding#1` | 48 KB |
| X, Y | `INSDC:coord:val` (I32) | `izip_encoding#1` | 37 MB / 1.7 MB |

Static columns (in table metadata, §2.3): PLATFORM=2 (Illumina), RD_FILTER=[0,0], READ_LEN=[150,150],
READ_START=[0,150], READ_TYPE=[1,1], SPOT_FILTER=0, SPOT_NAME=empty. `RNA_FLAG=0`.
STATS/TABLE/SPOT_COUNT = 20,716,146.

### 2.2 Metadata file `md/cur` — `libs/kdb/kdbfmt.h:46-54`, `libs/kdb/rmeta.c:130-205`, `libs/kdb/rmetadatanode.c:82-110, 209-423`

```
u32 endian (0x05031988); u32 version (1 or 2)
PBSTree of top-level nodes
```
- **v1 node** (`rmetadatanode.c:209-262`): payload = `name\0` + value bytes. Flat (no children).
- **v2 node** (`rmetadatanode.c:354-423`): payload =
  `u8 bits` — `name_len = (bits >> 2) + 1`, bit0 = has attributes, bit1 = has children;
  `name[name_len]`; then if bit0 an attribute PBSTree (each attr payload = `name\0value`);
  then if bit1 a child PBSTree (each child is again a v2 node); the remaining bytes are the value
  (`rmetadatanode.c:265-352`: each nested tree's byte size is consumed before the value).

Integer values are stored with their natural width; `ReadAsI64/U64` accept 1, 2, 4 or 8 bytes,
sign-extending for I64 (`libs/kdb/metanode-base.c:405-500`). Examples: `start_id = 01`,
`row_count = 72 1a 3c 01`.

Nodes used:
- db `md/cur`: `schema` (attr `name`, value = schema text), `SOFTWARE/loader@name` etc.
- table `md/cur`: `schema@name` (table type), `schema` value (full schema text, 27 KB here),
  `col/<NAME>/...` (static columns), `STATS/TABLE/{SPOT_COUNT,SPOT_MIN,SPOT_MAX,BASE_COUNT,...}` (u64),
  `RNA_FLAG` (ascii "0"/"1"), `.seq/spot` (legacy sequence).
- column `md/cur`: `schema` node with attrs `type` (element type) and `expr` (encoding, absent when
  unencoded); value = schema text declaring the encoding; optional `row-len` (fixed row length).

### 2.3 Static columns — `libs/vdb/phys-cmn.c:184-240, 517-600`

A column with no `col/<NAME>/` directory may live in the table metadata as `col/<NAME>` (attr
`type`, e.g. `INSDC:coord:len`) with children:
- `row`: the single row value, raw element bytes (LE). Optional child `size` = row length in **bits**
  (else `bytes*8`).
- `start_id`, `row_count`: id range; if `start_id` is absent the range is `1 .. .seq/spot`
  (`phys-cmn.c:216-238`, `rmeta.c:407-430`), else 1..1.

Every row in the range has this same value. Element widths: `INSDC:coord:len` U32,
`INSDC:coord:zero` I32, `INSDC:SRA:xread_type` U8, `INSDC:SRA:read_filter` U8, `INSDC:SRA:platform_id` U8.
A physical column takes precedence only outside the static range (`phys-cmn.c:603-620`); in practice a
column is either static or physical.

### 2.4 Recognizing aligned runs (cSRA, read as in §8)

Any of: db `md/cur` `schema@name` starts with `NCBI:align:db:` (`interfaces/align/align.vschema:1311-1355`);
the database has `tbl/PRIMARY_ALIGNMENT` or `tbl/REFERENCE`; the SEQUENCE table has a physical `CMP_READ`
(`interfaces/align/seq.vschema:110`) or `PRIMARY_ALIGNMENT_ID` column instead of `READ`.

---------------------------------------------------------------------------------------------------

## 3. Column index

### 3.1 `idx` header (v2+) — `libs/kdb/colfmt.h:219-300`, `libs/kdb/rcolidx1.c:239-385`

Read `idx1` first 8 bytes (`KDBHdr`): if its version is 1 the whole v1 header is in `idx1`
(`rcolidx1.c:270-295`); otherwise read the header from `idx`:

| off | v1 (in idx1) | v2 | v3 (current, `KCOL_CURRENT_VERSION 3`) |
|---|---|---|---|
| 0 | endian u32, version u32 | same | same |
| 8 | data_eof u64 | data_eof u64 | data_eof u64 |
| 16 | idx2_eof u64 | idx2_eof u64 | idx2_eof u64 |
| 24 | num_blocks u32 | ignore u32 | idx0_count u32 |
| 28 | page_size u32 | num_blocks u32 | num_blocks u32 |
| 32 | checksum u8 (+7 pad) | page_size u32 | page_size u32 |
| 36 | | checksum u8 (+3 pad) | checksum u8 (+3 pad) |

checksum: 0 none, 1 CRC32, 2 MD5 (`interfaces/kdb/column.h:58-60`). Versions accepted 1..3.
v1: `idx1` block array starts after the 40-byte v1 header; v2/v3: after the 8-byte KDBHdr of `idx1`
(`rcolidx1.c:317`). v1/v2 have no idx0_count: idx0 entry count = file size / 24 (`rcolidx0.c:260-290`).

**Trailers**: files written in MD5 append mode end with a 100-byte `"MD5CNTXT..."` context
(`libs/kfs/md5.c:964-1000`). Seen on every `idx1`, `idx2`, `data` of SRR30424934. Always bound reads by
`num_blocks`, `idx2_eof`, `data_eof`, never by file size.

SRR30424934: version 3, page_size 1, checksum 0, idx0 empty; READ: data_eof 1,551,464,354, 2 blocks.

### 3.2 Locators — `libs/kdb/colfmt.h:43-90`

24-byte record used by idx0 and idx1:
```
u64 pg; u32 gen; u32 id_range; i64 start_id
```
- blob locator (idx0): `size = gen & 0x7fffffff`, bit31 = remove flag.
- block locator (idx1): `size = gen & 0x07ffffff`, `id_type = (gen>>27)&3`, `pg_type = (gen>>29)&3`,
  `compressed = gen>>31` (must be 0; `rcolidx2.c:164`).

Types (`colfmt.h:161-166`): 0 Random, 1 Uniform, 2 Magnitude, 3 Predictable.

### 3.3 Row id -> blob — `libs/kdb/rcolidx.c:215-245`

1. **idx0** (journal; usually empty): array of blob locators; later entries with the same
   (start_id, id_range) overwrite earlier ones (`rcolidx0.c:108-145`). If a locator covers the id, use it.
2. **idx1**: sorted block locators; find the block with `start_id <= id < start_id+id_range`
   (`rcolidx1.c:677-760`).
3. **idx2**: decode the block (§3.4) and find the entry covering `id`.

Result: `(start_id, id_count, pg, size)`. Blob bytes = `data[pg*page_size .. +size]`
(`rcoldata.c:128-145`); if checksum is on, the last 4 (CRC32) / 16 (MD5) bytes of `size` are the
checksum and are not part of the blob (`RColumnBlob.cpp:89-95`, `rcolumn.c:155-165`).

### 3.4 idx2 block — `libs/kdb/ridxblk.c:95-305, 390-575, 575-700`, `rcolidx2.c:156-223`

Block bytes `idx2[bloc.pg .. +len]`. If both types are Predictable, `len = 12` and the entry count is
`bloc.size` (`ridxblk.c:575-590`); otherwise `len = bloc.size` and

```
count = (len - id_hdr - pg_hdr) / (id_d + id_s + pg_d + pg_s)
```
with per-type sizes (`ridxblk.c:390-470`):

| type | hdr | d (u64/entry) | s (u32/entry) |
|---|---|---|---|
| 0 Random | 0 | 8 | 4 |
| 1 Uniform | 4 (u32 span/size) | 8 | 0 |
| 2 Magnitude | 8 (u64 first id/pg) | 0 | 4 |
| 3 Predictable | id: 0 / pg: 12 (`u64 pg0; u32 size`) | 0 | 0 |

On-disk order: `id_hdr, pg_hdr, id_d[], pg_d[], id_s[], pg_s[]` (`ridxblk.c:478-490`); sizes must add
up exactly to `len`.

Expansion to per-entry (start, span) and (pg, size):
- Random: `start=d[i]`, `span=s[i]`.
- Uniform: `start=d[i]`, `span=hdr`.
- Magnitude: `start[0]=hdr`, `start[i]=start[i-1]+s[i-1]`, `span[i]=s[i]` (`ridxblk.c:307-385`).
- Predictable id: `ids_per = bloc.id_range / count`; entry i covers `bloc.start_id + i*ids_per`, span
  `ids_per` (`ridxblk.c:228-255`).
- Predictable pg: `pg = pg0 + size*i`, size constant (`ridxblk.c:293-300`).

SRR30424934 (every column): block 0 = (id Predictable, pg Magnitude), 2528 blobs of 8192 rows,
10120-byte block (`8 + 2528*4`); block 1 = (Predictable, Predictable), one blob of 6770 rows.

---------------------------------------------------------------------------------------------------

## 4. Blob format

A KDB blob is a byte string. VDB wraps it into a blob of `id_count` rows: `prod-expr.c:925-960`
builds the chain `kcolumn -> Serial2Blob -> [decode function of the encoding] -> byteswap`;
Serial2Blob is `VBlobCreateFromData` (`prod-cmn.c:230-260`, `blob.c:942-966`). Byte 0 bit 7 selects
the header version.

### 4.1 v1 header (bit7 = 0) — `libs/vdb/blob.c:523-600`, writer `blob.c:248-306`

```
byte0: bits0-1 byte order (0 none, 1 native, 2 LE, 3 BE; interfaces/vdb/xform.h:389-395)
       bits2-4 adjust = unused bits in the last data byte
       bits5-6 rls: 0 -> 1-byte row_len, 1 -> 2, 2 -> 4, 3 -> no field, row_len = 1
row_len (LE, rls bytes)
data
```
`data_bits = (bytes-after-header)*8 - adjust`. Fixed row length `row_len` for all `id_count` rows,
no repeats. If `rls` = 4 bytes and `row_len*rows != elems`, use `elems/rows` (`blob.c:567-582`).
Written whenever there are no transform headers and the page map is simple (`blob.c:871-895`).

### 4.2 v2 header (bit7 = 1) — `libs/vdb/blob.c:137-246, 451-520`, writer `blob.c:308-380`

```
byte0: bits0-2 = data_bits & 7 (adjust = (8 - v) & 7)
       bit3 byte order (1 = big-endian)
       bits4-5 variant;  bits6-7 must be 2
variant 0: u8 hdr_size, u8 map_size                      (3 bytes total)
variant 1: u8 hdr_size, u16 map_size                     (4)
variant 2: u8 hdr_size, u32 map_size                     (6)
variant 3: u32 hdr_size, u32 map_size                    (9)
headers[hdr_size]  page_map[map_size]  data[...]
```
`data_bits = len(data)*8 - adjust`.

### 4.3 Transform headers — `libs/vdb/blob-headers.c:210-232, 300-385`, writer `233-299, 388-413`

```
u8 0                         // serialization version
repeat until end:            // one frame per encoding stage, outermost first
  u8 flags; u8 version
  svlen fmt; svlen osize; svlen op_count; svlen arg_count
  u8 ops[op_count]; svlen args[arg_count]
```
`osize` = decoded size in bytes. `flags & 1` = "compression skipped": the stage output is the input
bytes unchanged (`prod-cmn.c:1241-1246`) — 27 of 2529 ALTREAD blobs in SRR30424934 are stored like
this. `version` and ops/args are interpreted by the decode function (§5). When a blob has no headers
(v1, or v2 with hdr_size 0) a stage gets a dummy header with version 0 and
`osize = rows * row_len` bytes (`prod-cmn.c:1218-1230`).

**svlen** (signed, `libs/klib/vlen-encode.c:187-275`): byte0 bit7 = continue, bit6 = sign, bits0-5 =
top bits; following bytes bit7 = continue, 7 payload bits; big-endian groups; max 10 bytes.
Example `81 96 80 00` = 2,457,600.

### 4.4 Page map — `libs/kdb/page-map.c:1058-1240` (writer), `1264-1530` (reader), semantics `431-465`

Maps each of the blob's rows to (offset, length) in elements of the decoded data. Absent
(`map_size = 0` in v2) means: v1 fixed `row_len`, or for a v2 blob without page map the row length
comes from the decoded data size / rows (fixed).

```
u8 h: variant = h & 3, version = h >> 2  (0 plain, 1 body deflated, 2 deflated + random access)
variant 0: uvlen row_len                               // fixed length, every row distinct
variant 1: uvlen row_len, uvlen data_recs, data_run[data_recs]
variant 2: uvlen leng_recs, length[leng_recs], leng_run[leng_recs]
variant 3: uvlen leng_recs, uvlen data_recs, length[], leng_run[], data_run[]
version 2 (random access) appends data_offset[rows] to variants 0 and 2
```
For version 1/2 everything after the uvlen header fields is one raw-deflate stream (window -15) of the
concatenated arrays (`page-map.c:1402-1500`); version 1 + variant 0 has no body.
Arrays are **uvlen** (`page-map.c:999-1056`, `vlen-encode.c:555-620`): big-endian 7-bit groups,
bit7 = continue.

Semantics (`PageMapGetData_HW`, `page-map.c:431-465`):
- row lengths: `length[k]` repeated `leng_run[k]` times (variants 0/1: `row_len` for all rows).
- data records: consecutive rows share one copy of data; `data_run[j]` = rows sharing record j
  (variants 0/2: every row its own record). Records are packed back-to-back; a record's size is the
  length of its first row. Offset of row r = sum of lengths of all earlier records.
- random access: `data_offset[r]` is given directly.

SRR30424934 READ blob 0: `05 82 2c bf 76 <deflate>` = version 1, variant 1, row_len 300,
8182 records for 8192 rows (identical consecutive spots stored once). ALTREAD uses variant 3
(row lengths 0, 292, 298, 300 ...).

### 4.5 Element order and byte order

Packed bit types (2na `B1[2]`, 4na packed `B1[4]`, `B1`) are MSB-first within each byte: 2na byte `b`
holds bases `b>>6, b>>4, b>>2, b` (& 3) (confirmed on SRR30424934). Multi-byte elements follow the
blob's byte-order flag; a stage swaps when it differs from native (`prod-cmn.c:1410-1480`).

### 4.6 Checksums — `libs/kdb/ColumnBlob.hpp:300-440`, `libs/klib/crc32.c:37-95`

CRC32 = MSB-first CRC, polynomial `0x04C11DB7`, init 0, no reflection, no final xor
(`checksum = (checksum<<8) ^ T[(checksum>>24) ^ byte]`), over the blob bytes without the checksum;
stored u32 in file byte order. MD5 = standard MD5 of the blob. Validation is optional (fasterq-dump
does not validate by default). Not exercised by SRR30424934 (checksum = none).

---------------------------------------------------------------------------------------------------

## 5. Transforms

Decode dispatch is by the column's `md/cur` `schema@expr` (§2.2). Data flow per stage:
input = blob data bytes, output size = header `osize` bytes; the page map passes through unchanged
(`prod-cmn.c:1288-1331`, "blob funcs are not allowed to change page maps").

| expr | decode | used by SRR30424934 |
|---|---|---|
| (none) | raw: data is the elements | READ |
| `zip_encoding` | unzip | ALTREAD, ORIGINAL_QUALITY, SPOT_GROUP, NAME_FMT |
| `izip_encoding` | iunzip | X, Y |
| `delta_izip_encoding` | iunzip then undelta | no |
| `delta_zip_encoding` | unzip then undelta | no |
| `bzip_encoding` / `zstd_encoding` | bunzip / unzstd | no |
| `fzip_encoding`, Illumina SIGNAL/INTENSITY/NOISE, 454, color space | out of scope | no |

(`interfaces/vdb/vdb.vschema:561-773`.)

### 5.1 unzip — `libs/vxf/unzip.c:100-210`, writer `libs/vxf/zip.c:133-175`

- header flags & 1: output = input (see §4.3; izip blobs too, then without ops and args).
- header version 1: output = raw inflate (window bits -15, no zlib header) of the whole data area;
  output length = `osize`.
- version 2: `args[0]` = `trailing` = valid bits in the last byte of the original; inflate, then if
  `trailing != 0` drop `8 - trailing` bits from the element count (`unzip.c:112-140`). Occurs only for
  bit-packed inputs whose size is not a multiple of 8 bits.
- legacy `NCBI:unzip` (v1-era tables, `ncbi.vschema:169`): data = `u32 bit_count` + zlib stream with
  header (window 15) (`unzip.c:143-185`). Out of scope unless an old run needs it.

### 5.2 iunzip (izip #2.1) — dispatcher `libs/vxf/irzip.c:425-465`, decoder `libs/vxf/irzip.impl.h:315-480`

Element type T from the column type (U8..I64). By header version:

**versions 1-3** (current writer, `irzip.c:270-300`): `ops[0] = planes` (bit k set => byte plane k
present); `args = [min0, slope0]` or `[min0, slope0, min1, slope1]` (two series). Decode:
1. `Y[i] = 0`. For k = 0..7 with plane bit k set: inflate (raw, -15) the next stream from the data
   (streams are concatenated; each consumes exactly its compressed bytes) into N bytes `s`;
   `Y[i] |= (T)s[i] << 8k`.
2. Single series (`irzip.impl.h:446-475`), with `DELTA_POS = 0x7ffffffffffffff0`,
   `DELTA_NEG = ...f1`, `DELTA_BOTH = ...f2`:
   - `min==0 && slope==0`: Y as is.
   - `DELTA_POS`: `Y[0]=min; Y[i]=Y[i-1]+Y[i]`. `DELTA_NEG`: `Y[i]=Y[i-1]-Y[i]`.
   - `DELTA_BOTH`: `Y[0]=min`; for i>=1, `v=(unsigned)Y[i]>>1`; `Y[i] = Y[i-1] - v` if `Y[i]&1` else `+ v`.
   - `slope == 0`: `Y[i] += min`.
   - otherwise linear: `Y[i] += min; min += slope` (per element).
3. Two series (`irzip.impl.h:416-444`): bit0 of each raw value selects the series (0 main, 1 secondary),
   `v = (unsigned)Y[i] >> 1`; each series keeps its own "last" and applies its own DELTA_POS/NEG
   (`last ± v`) or BOTH (`last + (v>>1)` if `v&1==0` else `last - (v>>1)`); the first element of a series
   starts from its `min` before applying v. (NCBI keeps the index, not the value, of the last element: a value 0 does not
   restart the series.)

SRR30424934 X blob 0: version 2, planes = 0b11, min 7148, slope DELTA_BOTH.

**version 0** (legacy izip, `libs/vxf/iunzip.c:212-600`, `izip-decode.impl.h:28-160`, structs
`izip-common.h:27-195`): `u8 flags; u32 data_count`; `flags & 3`:
1 = zipped (raw inflate to data_count elements, width = bytes*8/data_count must be 8/16/32/64 and match
`(flags>>2)&3` as log2 bytes), 2 = packed + `i64 min` (stored values + min), 3 = packed+zipped,
0 = "izipped" line-segment model: `u32 data_flags, segments, outliers, type_size, diff_size, length_size,
dy_size, dx_size, a_size, outlier_size; i64 min_diff, min_length, min_dy, min_dx, min_a, min_outlier`
then the present arrays in order type, diff, length, dy, dx, a, outlier; each array's 4-bit flag in
`data_flags` (shift 0,4,..24) is 1 constant (all zero + min), 2 zipped, 3 absent, else stored raw; each
array is unsigned of width bytes*8/count plus its min; `type` is a bit vector (LSB first) of
outlier/line per segment. Output: for each segment of `length` n, either copy n outliers, or line
`Y[k] = diff[k] + (T)(a + j*dy/dx)` (double arithmetic). Needed only for old runs; implement after v1-3.

### 5.3 Other small functions (from the embedded table schema)

- `trim<0,0>` (encode side of ALTREAD): removes **leading** zeros (`side==0` is left trim,
  `libs/vxf/trim.c:63-91, 163`).
- `bit_or<1>(A, B)` (`libs/vxf/bit_or.c:59-110`): result length = longer input; the shorter input is
  OR-ed into the **tail** of the longer (align == 1 copies the excess head first).
- `map<from,to>`: element-wise table lookup; with a second argument, elements not in `from` take the
  second argument's value.
- `NCBI:SRA:useRnaFlag` (`libs/sraxf/use-rna-flag.c:30-90`, `rna-flag-common.c:58-125`): if table
  metadata `RNA_FLAG` = "1", output text 'T' -> 'U'; else unchanged.
- `NCBI:SRA:syn_quality_read<30,3>` (`libs/sraxf/syn_quality.c:87-126, 183-196`): when no quality column
  exists: every base = 30; bases of biological reads whose READ_FILTER != PASS(0) = 3.
- `NCBI:log_odds_to_phred` (`interfaces/ncbi/seq.vschema:800-842`): clip to [-6, 40], then
  `phred = to_phred[lo + 6]` with `to_phred = [0,1,1,2,2,3,3,4,4,5,5,6,7,8,9,10,10,11,...,40]`
  (table at `seq.vschema:820-828`).
- `unpack`, `pack`: 2na/4na bit packing (MSB first, §4.5).

### 5.4 READ (bases) — `NCBI:tbl:base_space#3`(`interfaces/ncbi/seq.vschema:302-412`)

```
out_2na_packed = .READ                                     // raw 2na, row length = spot length
out_4na_bin    = bit_or<1>( map[0,1,2,3]->[1,2,4,8](2na), .ALTREAD )
READ (text)    = map 4na -> ".ACMGRSVTWYHKDBN"  then useRnaFlag
```
`.ALTREAD` is written as `trim<0,0>(map 4na -> [15,0,0,3,0,5,6,7,0,9,10,11,12,13,14,15])`: A/C/G/T -> 0,
N and '.' -> 15, other IUPAC codes kept. So for each spot: 4na = one-hot of the 2na base; if the ALTREAD
row has k > 0 elements, OR them into the **last** k positions. ALTREAD rows of length 0 mean "no
ambiguity". (2na under an N is arbitrary; OR with 15 yields N.)

Older v1 tables (`NCBI:tbl:base_space#1.0.3` with `NCBI:tbl:phred_quality#1.0.1` /
`log_odds_quality#1.0.1`, `seq.vschema:65-70, 256-275, 698-735, 845-870`) have no ALTREAD: a base is N
iff its phred quality is 0 (log-odds: -6). Recognize by the table schema text containing
`n_encoding`/`read_ndecode`.

### 5.5 QUALITY — `NCBI:tbl:phred_quality#2.0.6` (`interfaces/ncbi/seq.vschema:742-790`)

```
phred = .ORIGINAL_QUALITY | .QUALITY | syn_quality_read<30,3> | syn_quality<30,3> | 30
fastq char = phred + 33
```
First existing physical column wins. `.QUALITY` typed `INSDC:quality:log_odds`
(`NCBI:tbl:log_odds_quality`, GenericFastqLogOdds, old Illumina q1) needs `log_odds_to_phred`. Old
Illumina 4-channel `NCBI:SRA:qual4_encoding` (`interfaces/sra/illumina.vschema:139-200`) is out of
scope. **SRA Lite** files have no quality column: use `syn_quality_read` (30 => '?', 3 => '$').

### 5.6 Spot descriptors — `NCBI:SRA:tbl:spotdesc_nophys#1.1`, `interfaces/ncbi/sra.vschema:348-420`

READ_LEN (U32[nreads]), READ_START (I32[nreads]), READ_TYPE (U8[nreads]), RD_FILTER (U8[nreads]):
static (§2.3) or physical (`izip_encoding` for LEN/START, `zip_encoding` for TYPE/FILTER). Fallbacks:
`.READ_SEG` (U16[2] pairs start,len, legacy; `fix_read_seg`). The reference reader ignores READ_START and uses
the running sum of READ_LEN, which is equivalent for all loads seen. Spot length = READ row length =
sum(READ_LEN).

READ_TYPE bits (`interfaces/insdc/insdc.h:330-342`): bit0 BIOLOGICAL (else technical), bit1 FORWARD,
bit2 REVERSE. READ_FILTER (`insdc.h:350-356`): 0 PASS, 1 REJECT, 2 CRITERIA, 3 REDACTED.

### 5.7 NAME (optional) — `INSDC:SRA:tbl:spotname#1.1`, `NCBI:SRA:tbl:skeyname#3.1` (embedded schema)

```
NAME = format_spot_name(name_fmt, X, Y, spot_name) | format_spot_name(name_fmt, X, Y)
     | format_spot_name_no_coord(name_fmt) | .SPOT_NAME | .RAW_NAME
name_fmt = idx:text:project<'skey'>(.NAME_FMT)
```
- `format_spot_name` (`libs/sraxf/format-spot-name.c:70-200`): copy `name_fmt`, replacing `$X`/`$x` by
  decimal X, `$Y`/`$y` by decimal Y (optional suffix `%d` adds `d*24*1024`), `$Q` by 454 base-36 of
  `(X<<12)|Y`, `$R` by the row id; empty name_fmt => verbatim spot_name.
- `idx:text:project` (`libs/vdb/index_project.c:60-150`): if the `.NAME_FMT` row is non-empty use it,
  else look the row id up in the text index `idx/skey` (a persisted trie, `libs/kdb/rtrieidx-v2.c`,
  `libs/klib/ptrie.c`, ~3k lines of C). SRR30424934 stores NAME_FMT empty for rows 1..106,496 and
  plain values (`A00877:720:H3NJNDSX2:2:1105:$X:$Y`) elsewhere, so exact names need the trie.
  Default fastq deflines do not need NAME (§6); leave this for a later phase.

---------------------------------------------------------------------------------------------------

## 6. Forming mates (fasterq-dump --split-files semantics)

The behaviour below is that of a reader through libncbi-vdb (`READ`, `QUALITY` as phred_33 text, `READ_LEN`,
`READ_TYPE`) whose FASTQ he_sra reproduces byte for byte:

1. For spot `s`, cumulative offsets of READ_LEN give each read's slice of READ text and QUALITY
   (READ_START should equal these offsets).
2. Keep reads with `READ_TYPE & 1` (biological) and `READ_LEN > 0`. Technical reads are dropped
   (fasterq-dump default `--skip-technical`). READ_FILTER is not applied.
3. Paired layout (two biological reads in the static/typical descriptor): biological read #1 -> `_1`,
   #2 -> `_2`. A spot with != 2 kept reads is an orphan (dropped; fasterq-dump `--split-3`
   would write it to the unpaired file, `--split-files` to `_1` only).
4. Defline `@{ACC}.{spot} {spot} length={len}`, `+`, quality = phred + 33. Bases from §5.4 including
   IUPAC codes (N for ambiguous). With no stored quality: '?' (reference reader) / syn quality (§5.5).

SRR30424934: READ_LEN [150,150], READ_TYPE [1,1] static -> R1 = bases 0..150, R2 = 150..300.

---------------------------------------------------------------------------------------------------

## 7. Decode plan

### 7.1 Minimal: SRR30424934 end to end

1. KAR header + TOC (§1) -> path -> (offset, size).
2. Metadata v2 parser (§2.2): table `md/cur` for static READ_LEN/READ_START/READ_TYPE, `RNA_FLAG`,
   `STATS/TABLE/SPOT_COUNT`; column `md/cur` `schema@expr` for dispatch; db `schema@name` for the
   cSRA refusal.
3. Column index v3 (§3): idx header, idx1 blocks, idx2 types Predictable / Magnitude (implement all
   four, ~same cost), idx0 empty.
4. Blob v2 header variants 0-3, header frames, page map (variants 0-3, versions 0-2, raw inflate)
   (§4); v1 header for completeness.
5. unzip v1 + "skipped" flag (§5.1).
6. Spot assembly (§5.4-5.6) + mates/fastq (§6).

Each blob covers 8192 spots; READ (~600 KB), ALTREAD (~100 B) and ORIGINAL_QUALITY (~180 KB) blobs
share the same row ranges here, but do not assume aligned ranges across columns in general — look up
each column by row id. Blobs are independent: parallelize by row ranges.

### 7.2 Then, for other common unaligned runs

| need | when | part |
|---|---|---|
| physical READ_LEN / READ_START / READ_TYPE / RD_FILTER | variable-length or trimmed fastq loads | iunzip v1-3 (§5.2), unzip |
| `.QUALITY` instead of `.ORIGINAL_QUALITY` | older loads | same unzip |
| no quality column | SRA Lite (`.sralite`) | syn_quality_read (§5.5) |
| bare table at archive root | pre-database loads | §2.1 |
| iunzip v0 | old izip columns | §5.2 v0 |
| log-odds quality | GenericFastqLogOdds, old Illumina q1 | §5.3 |
| v1 N encoding (no ALTREAD) | very old Illumina/v1 tables | §5.4 |
| RNA_FLAG = 1 | RNA-typed loads | T -> U |
| CRC32 / MD5 blob checksums | columns with checksum != 0 | §4.6 (optional) |
| delta_* / bzip / zstd encodings | rare | §5 table |
| NAME | only if real read names are wanted | §5.7 incl. skey trie |
| byte swap | big-endian archives | §1.1, §3.1, §4 |

Out of scope: 454 / Ion Torrent flow signals, ABI SOLiD color space,
PacBio / nanopore signal tables, qual4 4-channel quality, pre-2009 `NCBI:SRA:...v0` legacy formats
(`libs/sraxf/v0-decompress.c`). Unknown `expr` -> refuse with the expression in the error.

### 7.3 Uncertain / unverified

- fasterq-dump's own rules (orphan handling, defline default when NAME exists) come from a libncbi-vdb reader and
  general knowledge, not from sra-tools source.
- CRC32 orientation verified only against the C code, not against a checksummed column.
- v1 blob header, page-map versions 0/2, idx2 types Random/Uniform, iunzip v0, chunked
  TOC entries, byte-swapped archives: specified from source, not seen in SRR30424934.
- The exact physical layout of SRA Lite and of older Illumina loads (static vs physical descriptors,
  `.QUALITY` vs `.ORIGINAL_QUALITY`) should be confirmed on one sample file each.

---------------------------------------------------------------------------------------------------

## 8. Aligned runs (cSRA)

Seen in SRR36627304 (mouse, 40,473,783 pairs, 77.7 M alignments). Three ranges (spots 1..200,000, 20,000,001..20,200,000 and the last
73,783) are byte-identical in bases and qualities to the FASTQ of libncbi-vdb.

**SEQUENCE**: `CMP_READ` / `CMP_ALTREAD` instead of `READ` / `ALTREAD` hold only the bases of the unaligned reads of a spot, one read after
the other. `PRIMARY_ALIGNMENT_ID` (I64 per read): row in PRIMARY_ALIGNMENT, 0 = not aligned. `READ_LEN`, `READ_TYPE` are columns.
Qualities are whole and in the read's own direction.

**PRIMARY_ALIGNMENT**, bases in the direction of the reference:

| column | meaning |
|---|---|
| GLOBAL_REF_START (U64) | `(REFERENCE row - 1) * MAX_SEQ_LEN + offset` of the first base |
| HAS_REF_OFFSET (bit per base), REF_OFFSET (I32 per set bit) | before this base the reference position moves by the offset: > 0 deletion / intron, < 0 insertion or left soft clip |
| HAS_MISMATCH (bit per base), MISMATCH (4na per set bit) | the base is this one, not the reference's |

`bool_encoding` = zip over bits, first element in the high bit. Restore: walk the bases, the position moves by one per base; take the
reference's base or the mismatch; when the read's READ_TYPE has REVERSE (4), reverse and complement.

**REFERENCE**: rows of MAX_SEQ_LEN (5000) bases, sequence after sequence (`SEQ_ID`). A row's position is its number within the
sequence x 5000: `SEQ_START` (1-based) is 0 on rows without a base (the N at a chromosome's start). The bases are in `CMP_READ`
when the sequence was submitted with the run, else in a file named by the accession (`NC_000067.6`): a KAR of a bare table with rows
of 5000 bases in `READ` / `ALTREAD` (N). `prefetch` puts these files beside the `.sra`.
