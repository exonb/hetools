//! GTF (GFF2 with `key "value";` attributes) as borrowed records over the bytes of the whole file (a memory map or an inflated
//! buffer, `he_zip::whole`): no copies, the file cut into pieces at line breaks and parsed in parallel, file order kept.
//!
//! - [`line`] one line, [`parse`] every line a caller keeps (its closure maps a [`Line`] to its own record, or drops it).
//! - Coordinates stay as written (1-based, closed); [`Line::span0`] gives them 0-based half-open.
//! - [`attrs`] reads the wanted attribute values at once (first occurrence, quotes removed), [`pairs`] walks every
//!   `(key, value)`, [`tags`] the `tag` values (Ensembl / GENCODE / RefSeq transcript tags).
use he_par::prelude::*;

/// One GTF line, borrowed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Line<'a> {
    pub chrom: &'a str,
    pub source: &'a str,
    /// the feature as written (`gene`, `transcript`, `exon`, `CDS`, `five_prime_utr`, `start_codon`, ...)
    pub feature: &'a str,
    /// 1-based, closed, as written
    pub start: u32,
    pub end: u32,
    /// 0 '+', 1 '-', 2 anything else
    pub strand: u8,
    /// 0..2, 3 = '.'
    pub frame: u8,
    /// the attribute column (a trailing '\r' removed)
    pub attrs: &'a str,
}

impl Line<'_> {
    /// 0-based half-open
    pub fn span0(&self) -> (u32, u32) {
        (self.start.saturating_sub(1), self.end)
    }
}

fn num(s: &[u8]) -> Option<u32> {
    if s.is_empty() {
        return None;
    }
    let mut v: u32 = 0;
    for &c in s {
        if !c.is_ascii_digit() {
            return None;
        }
        v = v.checked_mul(10)?.checked_add((c - b'0') as u32)?;
    }
    Some(v)
}

/// One line (without its '\n'); None for comments and lines that are not GTF.
pub fn line(l: &[u8]) -> Option<Line<'_>> {
    if l.first() == Some(&b'#') {
        return None;
    }
    let mut it = l.splitn(9, |&c| c == b'\t');
    let chrom = it.next()?;
    let source = it.next()?;
    let feature = it.next()?;
    let start = num(it.next()?)?;
    let end = num(it.next()?)?;
    let _score = it.next()?;
    let strand = match it.next()? {
        b"+" => 0,
        b"-" => 1,
        _ => 2,
    };
    let frame = match it.next()? {
        b"0" => 0,
        b"1" => 1,
        b"2" => 2,
        _ => 3,
    };
    let attrs = it.next()?;
    let attrs = attrs.strip_suffix(b"\r").unwrap_or(attrs);
    Some(Line {
        chrom: std::str::from_utf8(chrom).ok()?,
        source: std::str::from_utf8(source).ok()?,
        feature: std::str::from_utf8(feature).ok()?,
        start,
        end,
        strand,
        frame,
        attrs: std::str::from_utf8(attrs).unwrap_or(""),
    })
}

/// `b` cut into about `n` pieces of at least 1 MiB, each ending at a line break.
pub fn line_chunks(b: &[u8], n: usize) -> Vec<&[u8]> {
    let step = (b.len() / n.max(1)).max(1 << 20);
    let mut out = Vec::new();
    let mut a = 0;
    while a < b.len() {
        let mut e = (a + step).min(b.len());
        if e < b.len() {
            e = b[e..].iter().position(|&c| c == b'\n').map_or(b.len(), |i| e + i + 1);
        }
        out.push(&b[a..e]);
        a = e;
    }
    out
}

/// Every line `keep` maps to a record, in file order (pieces parsed in parallel on the process's pool).
pub fn parse<'a, T: Send>(b: &'a [u8], keep: impl Fn(Line<'a>) -> Option<T> + Sync) -> Vec<T> {
    let chunks = line_chunks(b, he_par::width() * 8);
    let parts: Vec<Vec<T>> = chunks.par().map(|c| c.split(|&x| x == b'\n').filter_map(line).filter_map(&keep).collect()).collect();
    let mut out = Vec::with_capacity(parts.iter().map(|p| p.len()).sum());
    for p in parts {
        out.extend(p);
    }
    out
}

/// Every `(key, value)` of an attribute column, in order; a quoted value without its quotes, a bare one trimmed.
pub fn pairs(s: &str) -> Pairs<'_> {
    Pairs(s)
}

pub struct Pairs<'a>(&'a str);

impl<'a> Iterator for Pairs<'a> {
    type Item = (&'a str, &'a str);
    fn next(&mut self) -> Option<(&'a str, &'a str)> {
        let t = self.0.trim_start_matches([' ', ';']);
        let sp = t.find(' ')?;
        let key = &t[..sp];
        let after = &t[sp + 1..];
        let (val, next) = if let Some(q) = after.strip_prefix('"') {
            match q.find('"') {
                Some(e) => (&q[..e], &q[e + 1..]),
                None => (q, ""),
            }
        } else {
            match after.find(';') {
                Some(e) => (after[..e].trim(), &after[e..]),
                None => (after.trim(), ""),
            }
        };
        self.0 = next;
        Some((key, val))
    }
}

/// The values of `keys` (first occurrence; "" when absent).
pub fn attrs<'a, const N: usize>(s: &'a str, keys: [&str; N]) -> [&'a str; N] {
    let mut out = [""; N];
    for (key, val) in pairs(s) {
        if let Some(i) = keys.iter().position(|k| *k == key) {
            if out[i].is_empty() {
                out[i] = val;
            }
        }
    }
    out
}

/// The value of one attribute (first occurrence).
pub fn attr<'a>(s: &'a str, key: &str) -> Option<&'a str> {
    pairs(s).find(|(k, _)| *k == key).map(|(_, v)| v)
}

/// The `tag` values, in order.
pub fn tags(s: &str) -> impl Iterator<Item = &str> {
    pairs(s).filter(|(k, _)| *k == "tag").map(|(_, v)| v)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lines_and_attrs() {
        let s = r#"gene_id "G1"; transcript_id "T1"; db_xref "GeneID:1"; db_xref "HGNC:2"; exon_number 3; tag "basic"; tag "MANE_Select";"#;
        assert_eq!(attrs(s, ["transcript_id", "db_xref", "nope"]), ["T1", "GeneID:1", ""]);
        assert_eq!(attr(s, "exon_number"), Some("3"));
        assert_eq!(tags(s).collect::<Vec<_>>(), ["basic", "MANE_Select"]);
        let l = line(b"1\thavana\texon\t10\t20\t.\t-\t.\tgene_id \"G\";\r").unwrap();
        assert_eq!((l.start, l.end, l.strand, l.frame, l.attrs, l.span0()), (10, 20, 1, 3, "gene_id \"G\";", (9, 20)));
        let b = b"#c\n1\ts\tgene\t1\t5\t.\t+\t.\tgene_id \"A\";\n1\ts\texon\t1\t5\t.\t+\t.\tgene_id \"A\";\n";
        let v = parse(b, |l| (l.feature == "exon").then_some(l.start));
        assert_eq!(v, [1]);
    }
}
