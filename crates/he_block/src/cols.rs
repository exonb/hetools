//! Column views used by generated schema code: strings / byte strings and
//! lists (offsets + pool), and fixed-width matrices (rows x dim).
//!
//! Offsets are `u64` (or `u32`, schema option `off32`), `rows + 1` of them,
//! starting at 0. Readers check them once (non-decreasing, inside the pool),
//! so later access cannot go out of bounds; writers append in row order.

use crate::BlockError;

fn bad(what: &str) -> BlockError {
    BlockError::Col(what.to_string())
}

/// An offset type: `u64`, or `u32` for pools under 4 GiB.
pub trait Off: crate::Elem + Default + 'static {
    fn at(self) -> usize;
    fn of(n: usize) -> Option<Self>;
}

impl Off for u64 {
    #[inline]
    fn at(self) -> usize {
        self as usize
    }
    #[inline]
    fn of(n: usize) -> Option<Self> {
        Some(n as u64)
    }
}

impl Off for u32 {
    #[inline]
    fn at(self) -> usize {
        self as usize
    }
    #[inline]
    fn of(n: usize) -> Option<Self> {
        u32::try_from(n).ok()
    }
}

fn check_off<O: Off>(off: &[O], pool: usize, name: &str) -> Result<(), BlockError> {
    if off.first().is_some_and(|&o| o.at() != 0) || off.windows(2).any(|w| w[0].at() > w[1].at()) {
        return Err(bad(name));
    }
    if off.last().is_some_and(|&o| o.at() > pool) {
        return Err(bad(name));
    }
    Ok(())
}

/// Variable-length items: row `i` is `items[off[i]..off[i + 1]]`.
#[derive(Clone, Copy)]
pub struct Lists<'a, T, O: Off = u64> {
    off: &'a [O],
    items: &'a [T],
}

impl<'a, T, O: Off> Lists<'a, T, O> {
    pub fn new(off: &'a [O], items: &'a [T], name: &str) -> Result<Self, BlockError> {
        if off.is_empty() {
            return Err(bad(name));
        }
        check_off(off, items.len(), name)?;
        Ok(Lists { off, items })
    }

    pub fn len(&self) -> usize {
        self.off.len() - 1
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn get(&self, i: usize) -> &'a [T] {
        &self.items[self.off[i].at()..self.off[i + 1].at()]
    }

    pub fn offsets(&self) -> &'a [O] {
        self.off
    }

    pub fn items(&self) -> &'a [T] {
        self.items
    }
}

/// Strings: UTF-8 is checked when read; invalid text reads as "".
pub type Strs<'a, O = u64> = Lists<'a, u8, O>;

impl<'a, O: Off> Lists<'a, u8, O> {
    pub fn str(&self, i: usize) -> &'a str {
        std::str::from_utf8(self.get(i)).unwrap_or("")
    }
}

/// Appends rows in order. Space is planned beforehand.
pub struct ListsMut<'a, T, O: Off = u64> {
    off: &'a mut [O],
    items: &'a mut [T],
    n: usize,
}

pub type StrsMut<'a, O = u64> = ListsMut<'a, u8, O>;

impl<'a, T: Copy, O: Off> ListsMut<'a, T, O> {
    pub fn new(off: &'a mut [O], items: &'a mut [T], name: &str) -> Result<Self, BlockError> {
        let first = off.first_mut().ok_or_else(|| bad(name))?;
        *first = O::default();
        Ok(ListsMut { off, items, n: 0 })
    }

    /// Rows written so far.
    pub fn len(&self) -> usize {
        self.n
    }

    pub fn is_empty(&self) -> bool {
        self.n == 0
    }

    /// Append the next row; fails when rows or item space run out.
    pub fn push(&mut self, v: &[T]) -> Result<(), BlockError> {
        let at = self.off[self.n].at();
        let end = at + v.len();
        if self.n + 1 >= self.off.len() || end > self.items.len() {
            return Err(bad("list space"));
        }
        self.items[at..end].copy_from_slice(v);
        self.n += 1;
        self.off[self.n] = O::of(end).ok_or_else(|| bad("offset over the offset type"))?;
        Ok(())
    }

    /// Append the next row as the concatenation of `parts` (no buffer in between).
    pub fn push_parts<P: AsRef<[T]>>(&mut self, parts: impl IntoIterator<Item = P>) -> Result<(), BlockError> {
        if self.n + 1 >= self.off.len() {
            return Err(bad("list space"));
        }
        let mut end = self.off[self.n].at();
        for p in parts {
            let p = p.as_ref();
            let to = end + p.len();
            if to > self.items.len() {
                return Err(bad("list space"));
            }
            self.items[end..to].copy_from_slice(p);
            end = to;
        }
        self.n += 1;
        self.off[self.n] = O::of(end).ok_or_else(|| bad("offset over the offset type"))?;
        Ok(())
    }
}

impl<O: Off> ListsMut<'_, u8, O> {
    pub fn push_str(&mut self, s: &str) -> Result<(), BlockError> {
        self.push(s.as_bytes())
    }
}

/// `rows x width` values, row-major.
#[derive(Clone, Copy)]
pub struct Mat<'a, T> {
    pub data: &'a [T],
    pub width: usize,
}

impl<'a, T> Mat<'a, T> {
    pub fn new(data: &'a [T], width: usize, name: &str) -> Result<Self, BlockError> {
        if width == 0 && !data.is_empty() || width != 0 && !data.len().is_multiple_of(width) {
            return Err(bad(name));
        }
        Ok(Mat { data, width })
    }

    pub fn row(&self, i: usize) -> &'a [T] {
        &self.data[i * self.width..(i + 1) * self.width]
    }
}

pub struct MatMut<'a, T> {
    pub data: &'a mut [T],
    pub width: usize,
}

impl<'a, T> MatMut<'a, T> {
    pub fn new(data: &'a mut [T], width: usize, name: &str) -> Result<Self, BlockError> {
        if width == 0 && !data.is_empty() || width != 0 && !data.len().is_multiple_of(width) {
            return Err(bad(name));
        }
        Ok(MatMut { data, width })
    }

    pub fn row(&mut self, i: usize) -> &mut [T] {
        &mut self.data[i * self.width..(i + 1) * self.width]
    }
}
