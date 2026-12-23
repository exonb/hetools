//! An array a program holds either as its own vector or as a slice of a mapped bundle. A value is computed into a vector, written to
//! the bundle and read back mapped (`Writer::reader`): from then on the OS holds its pages (one copy, evictable), the heap none.
use crate::pod::Pod;
use crate::read::Reader;
use std::sync::Arc;

pub struct Arr<T: Pod> {
    v: Inner<T>,
}

enum Inner<T> {
    Own(Vec<T>),
    /// a slice of the reader's mapped bytes; the reader keeps them mapped
    Map(Arc<Reader>, *const T, usize),
}

// SAFETY: the mapped bytes are read-only and live as long as the reader the array holds; T is plain data
unsafe impl<T: Pod> Send for Arr<T> {}
unsafe impl<T: Pod> Sync for Arr<T> {}

impl<T: Pod> Arr<T> {
    /// A slice of `r`'s bytes (a column it holds) kept mapped by `r`.
    pub fn mapped(r: &Arc<Reader>, s: &[T]) -> Arr<T> {
        let b = r.bytes();
        let (lo, hi) = (b.as_ptr() as usize, b.as_ptr() as usize + b.len());
        let p = s.as_ptr() as usize;
        assert!(s.is_empty() || (p >= lo && p + std::mem::size_of_val(s) <= hi), "a mapped array outside its reader");
        Arr { v: Inner::Map(r.clone(), s.as_ptr(), s.len()) }
    }
    pub fn is_mapped(&self) -> bool {
        matches!(self.v, Inner::Map(..))
    }
    /// The values as an owned vector (a copy when mapped).
    pub fn into_vec(self) -> Vec<T> {
        match self.v {
            Inner::Own(v) => v,
            Inner::Map(..) => self.to_vec(),
        }
    }
    /// The values to change: a mapped array becomes an owned copy first.
    pub fn make_mut(&mut self) -> &mut Vec<T> {
        if let Inner::Map(..) = self.v {
            self.v = Inner::Own(self.to_vec());
        }
        match &mut self.v {
            Inner::Own(v) => v,
            Inner::Map(..) => unreachable!("made owned above"),
        }
    }
}

impl<T: Pod> std::ops::Deref for Arr<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        match &self.v {
            Inner::Own(v) => v,
            // SAFETY: n values at p inside the reader's mapping (checked in `mapped`), alive while the reader is
            Inner::Map(_, p, n) => unsafe { std::slice::from_raw_parts(*p, *n) },
        }
    }
}

impl<T: Pod> From<Vec<T>> for Arr<T> {
    fn from(v: Vec<T>) -> Arr<T> {
        Arr { v: Inner::Own(v) }
    }
}

impl<T: Pod> Default for Arr<T> {
    fn default() -> Arr<T> {
        Arr { v: Inner::Own(Vec::new()) }
    }
}

impl<T: Pod> Clone for Arr<T> {
    /// an owned array is copied, a mapped one shares the mapping
    fn clone(&self) -> Arr<T> {
        match &self.v {
            Inner::Own(v) => Arr { v: Inner::Own(v.clone()) },
            Inner::Map(r, p, n) => Arr { v: Inner::Map(r.clone(), *p, *n) },
        }
    }
}

impl<T: Pod + std::fmt::Debug> std::fmt::Debug for Arr<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Arr({} {}, {} values)", if self.is_mapped() { "mapped" } else { "owned" }, T::TY.name(), self.len())
    }
}

impl<T: Pod + PartialEq> PartialEq for Arr<T> {
    fn eq(&self, o: &Arr<T>) -> bool {
        self[..] == o[..]
    }
}

/// The plain column `name` of `table` as a mapped array.
pub fn col<T: Pod>(r: &Arc<Reader>, table: &str, name: &str) -> crate::Result<Arr<T>> {
    let s: &[T] = r.col(table, name)?;
    Ok(Arr::mapped(r, s))
}
