schema seq 1
table chrom "one FASTA record"
  name   str        "first word of the header"
  len    u64        "bases"
  md5    bytes      "MD5 of the upper-case sequence (16 bytes)"
  bits   list(u8)   "2-bit, A0 C1 G2 T3, LSB first: base i at bits 2 (i % 4)"
  nrun   list(u32)  "N runs, half-open (start, end) pairs"
  soft   list(u32)  "lower-case runs, half-open (start, end) pairs"
