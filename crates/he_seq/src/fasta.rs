//! FASTA records over the bytes of the whole file.
use std::borrow::Cow;

/// One record, borrowed: the header line without '>' and the raw body (lines with their breaks).
#[derive(Clone, Copy, Debug)]
pub struct Record<'a> {
    pub header: &'a str,
    pub body: &'a [u8],
}

impl<'a> Record<'a> {
    /// the first word of the header
    pub fn name(&self) -> &'a str {
        self.header.split_whitespace().next().unwrap_or("")
    }
    /// the sequence: the body without line breaks or other whitespace (borrowed when the body is one line)
    pub fn seq(&self) -> Cow<'a, [u8]> {
        let b = self.body;
        let b = b.strip_suffix(b"\n").unwrap_or(b);
        let b = b.strip_suffix(b"\r").unwrap_or(b);
        if !b.iter().any(|c| c.is_ascii_whitespace()) {
            return Cow::Borrowed(b);
        }
        let mut s = Vec::with_capacity(b.len());
        for line in b.split(|&c| c == b'\n') {
            let l = line.strip_suffix(b"\r").unwrap_or(line);
            if l.iter().all(|c| !c.is_ascii_whitespace()) {
                s.extend_from_slice(l);
            } else {
                s.extend(l.iter().filter(|c| !c.is_ascii_whitespace()));
            }
        }
        Cow::Owned(s)
    }
}

/// Offsets of the records ('>' at the start of a line), found in parallel pieces of the bytes.
pub fn starts(b: &[u8]) -> Vec<usize> {
    let n = b.len();
    let piece = (n / (he_par::width() * 4).max(1)).max(1 << 22);
    let parts = he_par::map_range(n.div_ceil(piece), |k| {
        let (lo, hi) = (k * piece, ((k + 1) * piece).min(n));
        let mut v = Vec::new();
        let mut i = lo;
        while let Some(j) = b[i..hi].iter().position(|&c| c == b'>') {
            let at = i + j;
            if at == 0 || b[at - 1] == b'\n' {
                v.push(at);
            }
            i = at + 1;
        }
        v
    });
    parts.concat()
}

/// Every record in file order.
pub fn records(b: &[u8]) -> Vec<Record<'_>> {
    let mut at = starts(b);
    at.push(b.len());
    at.windows(2)
        .map(|w| {
            let r = &b[w[0]..w[1]];
            let hl = r.iter().position(|&c| c == b'\n').unwrap_or(r.len());
            let head = &r[1..hl];
            let head = head.strip_suffix(b"\r").unwrap_or(head);
            Record { header: std::str::from_utf8(head).unwrap_or(""), body: &r[(hl + 1).min(r.len())..] }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn records() {
        let b = b">c1 desc\nACGT\nac\n>c2\r\nNN>A\n";
        let r = super::records(b);
        assert_eq!(r.len(), 2);
        assert_eq!((r[0].name(), r[0].header, &r[0].seq()[..]), ("c1", "c1 desc", &b"ACGTac"[..]));
        assert_eq!((r[1].name(), &r[1].seq()[..]), ("c2", &b"NN>A"[..]));
    }
}
