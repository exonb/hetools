schema anno 2 off32
table chrom "a sequence the annotation lies on (names as in the main GTF)"
  name     str
  len      u64        "from the sequence file; else the largest end"
  gene_lo  u32        "genes of this chromosome: rows gene_lo..gene_hi"
  gene_hi  u32
table gene "sorted by (chrom, start, end, id); the row is the gene id"
  chrom    u32        ref(chrom)
  start    u32        "0-based half-open: the union of the gene's transcripts"
  end      u32
  maxend   u32        "running maximum of end within the chromosome (region lookup)"
  strand   u8         enum(plus=0, minus=1, none=2)
  biotype  u16        ref(biotype)
  source   u16        ref(label) "GTF source column (Ensembl: ensembl / havana / ...; an added gene: the NCBI one)"
  ncbi_biotype u16    ref(biotype) "biotype of the joined NCBI gene (0: none)"
  ncbi_source u16     ref(label) "GTF source of the joined NCBI gene (BestRefSeq, Gnomon, ...)"
  flags    u8         "1 from the main annotation, 2 joined by an added (NCBI) gene, 4 only from the added annotation, 8 symbol from NCBI"
  tx_lo    u32        "transcripts: rows tx_lo..tx_hi"
  tx_hi    u32
  exon_lo  u32        "the gene's distinct exons: rows exon_lo..exon_hi"
  exon_hi  u32
  intron_lo u32       "the gene's distinct introns: rows intron_lo..intron_hi"
  intron_hi u32
  main_tx  u32        "MANE Select, else canonical, else the longest CDS, else the longest transcript (u32::MAX: none)"
  exonic   u32        "bases in the union of the exons"
  id       str        "main gene id (Ensembl; an added-only gene: ncbi:<GeneID>)"
  symbol   str        "gene name (Ensembl gene_name, else the NCBI symbol)"
  ncbi_id  str        "NCBI GeneID of the joined NCBI gene"
  ncbi_symbol str
  desc     str        "description (NCBI)"
  xref     str        "db_xref of the NCBI gene, comma-separated (GeneID:..., MGI:..., HGNC:...)"
  alias    str        "more names, comma-separated: GeneIDs and symbols of further NCBI genes joined to this one"
table tx "grouped by gene, by start within it"
  gene     u32        ref(gene)
  start    u32
  end      u32
  biotype  u16        ref(biotype)
  tags     u16        "1 basic, 2 canonical, 4 MANE Select, 8 MANE Plus Clinical, 16 RefSeq Select, 32 main annotation, 64 NCBI (added or the same intron chain), 128 NCBI predicted (XM / XR)"
  tsl      u16        ref(label) "transcript_support_level as written (1..5, NA, with its note; 0: none)"
  exons    list(u16)  "indices into the gene's exons (exon_lo + i), ascending"
  cds_lo   u32        "CDS pieces: rows cds_lo..cds_hi"
  cds_hi   u32
  cds_s    u32        "span of the CDS records (u32::MAX: none)"
  cds_e    u32
  start_codon_s u32
  start_codon_e u32
  stop_codon_s  u32
  stop_codon_e  u32
  id       str        "transcript id (Ensembl; an added transcript: its NCBI id)"
  name     str
  ncbi_id  str        "NCBI transcript (NM_ / XM_ ...) of the same intron chain, or of this added one"
  protein  str
  ccds     str
  product  str        "NCBI product"
  xref     str        "db_xref of the NCBI transcript, comma-separated"
  alias    str        "more NCBI transcripts of the same intron chain, comma-separated"
  exon_ids str        "the exon ids of the transcript in order, comma-separated, when one differs from the gene's exon table (Ensembl ids follow the phase too); else empty"
table exon "the distinct exons of each gene, by (start, end)"
  start    u32
  end      u32
  flags    u16        "1 coding, 2 nmd, 4 poison, 8 only retained-intron tx, 16 terminal only, 32 terminal over internal, 64 in CDS, 128 terminal, 256 internal"
  id       str        "exon_id (the first one given for these coordinates)"
table cds
  start    u32
  end      u32
  frame    u8         "0..2, 3 none"
table intron "the distinct introns of each gene, by (start, end)"
  start    u32
  end      u32
  flags    u8         "1 first or last intron of every transcript holding it, 2 also next to a terminal-over-internal exon"
table junction "every annotated intron of the file once, by (chrom, start, end)"
  chrom    u32        ref(chrom)
  start    u32
  end      u32
  strand   u8         "1 '+', 2 '-'"
table site "splice sites and exon ends, by (chrom, pos)"
  chrom    u32        ref(chrom)
  pos      u32
  mask     u8         "1 intron start '+', 2 intron start '-', 4 intron end '+', 8 intron end '-', 16 an exon starts, 32 an exon ends"
table name "upper-case lookup keys, sorted"
  key      str
  hits     list(u32)  "kind << 28 | row: kind 1 gene, 2 transcript, 3 exon (by exon id)"
table biotype "the biotype names of the file"
  name     str        "as written (Ensembl gene_biotype / transcript_biotype, NCBI gene_biotype / transcript_biotype)"
  class    u8         "other=0 coding=1 nmd=2 retained_intron=3 lnc=4 (an NCBI mRNA with a CDS: coding)"
table label "short repeated texts: GTF sources, transcript support levels; row 0 is empty"
  name     str
table source "how the file was made"
  key      str
  value    str
