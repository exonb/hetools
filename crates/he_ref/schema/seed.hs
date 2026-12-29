schema seed 1
table pos "for every valid 32-mer of the genome, the position of its minimizer (the leftmost of its 17 16-mers with the least key: rarer first, then a hash of the code); deduplicated, grouped by 16-mer code, ascending within a code. Positions are on the genome of the sequence file, its records back to back (record c from base 4 * its byte offset)"
  pos    u32
table bits "unary bucket sizes over the 4^16 codes: entry j (in code order) of code c is bit c + j; the bit after the entries of each code is 0"
  w      u64
table base "entries before the first code of each block of 64 codes (4^16 / 64 + 1 rows)"
  n      u32
table heavy "whole-genome counts of the 16-mers occurring at least 1024 times, by code (the minimizer order and the repeat guard)"
  code   u32
  count  u32
