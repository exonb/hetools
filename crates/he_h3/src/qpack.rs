//! Field sections (RFC 9204) without a dynamic table: this side announces none and uses none.
use crate::table::TABLE;
use he_h2::coding::{put_int, put_str, take_int, take_str};
use he_h2::Flaw;

pub type Raw = Vec<(Vec<u8>, Vec<u8>)>;

/// Appends a field section.
pub fn encode<'a>(fields: impl IntoIterator<Item = (&'a str, &'a str)>, out: &mut Vec<u8>) {
    out.extend([0, 0]);
    for (name, value) in fields {
        let same = |f: &(&str, &str)| f.0 == name;
        match TABLE.iter().position(|f| same(f) && f.1 == value) {
            Some(i) => put_int(out, 0xc0, 6, i as u64),
            None => {
                match TABLE.iter().position(same) {
                    Some(i) => put_int(out, 0x50, 4, i as u64),
                    None => put_str(out, 0x20, 3, name.as_bytes(), true),
                }
                put_str(out, 0, 7, value.as_bytes(), true);
            }
        }
    }
}

/// The fields of a whole section. None: they come to more than `most` bytes, each field counted with 32 more.
pub fn decode(mut b: &[u8], most: usize) -> Result<Option<Raw>, Flaw> {
    // entries of a dynamic table that it needs: there are none, so that the base means nothing
    if take_int(&mut b, 8)? != 0 {
        return Err(Flaw::Bad);
    }
    take_int(&mut b, 7)?;
    let (mut all, mut size) = (Raw::new(), 0);
    let entry = |i: u64| usize::try_from(i).ok().and_then(|i| TABLE.get(i)).ok_or(Flaw::Bad);
    while let Some(&c) = b.first() {
        let (mut name, mut value) = (Vec::new(), Vec::new());
        if c & 0xc0 == 0xc0 {
            let f = entry(take_int(&mut b, 6)?)?;
            (name, value) = (f.0.into(), f.1.into());
        } else {
            if c & 0xd0 == 0x50 {
                name = entry(take_int(&mut b, 4)?)?.0.into();
            } else if c & 0xe0 == 0x20 {
                take_str(&mut b, 3, &mut name)?;
            } else {
                // of the dynamic table
                return Err(Flaw::Bad);
            }
            take_str(&mut b, 7, &mut value)?;
        }
        size += name.len() + value.len() + 32;
        if size <= most {
            all.push((name, value));
        }
    }
    Ok((size <= most).then_some(all))
}

/// Instructions of the client's encoder: how many bytes are read. It may only say again that there is no table.
pub fn encoder(mut b: &[u8]) -> Option<usize> {
    let all = b.len();
    while let Some(c) = b.first() {
        match take_int(&mut b, 5) {
            Err(Flaw::Cut) => break,
            Ok(0) if c & 0xe0 == 0x20 => {}
            _ => return None,
        }
    }
    Some(all - b.len())
}

/// Instructions of the client's decoder: it can only give up streams.
pub fn decoder(mut b: &[u8]) -> Option<usize> {
    let all = b.len();
    while let Some(c) = b.first() {
        match (c & 0xc0 == 0x40).then(|| take_int(&mut b, 6))? {
            Err(Flaw::Cut) => break,
            Err(Flaw::Bad) => return None,
            Ok(_) => {}
        }
    }
    Some(all - b.len())
}
