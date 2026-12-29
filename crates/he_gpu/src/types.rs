//! What generated host functions hand to `Launch`: the kernel's layout, its arguments, and the value <-> word conversions.

/// A kernel as the macro laid it out (see the macro's spv.rs for the buffers).
pub struct KernelDef {
    pub name: &'static str,
    pub spirv: &'static [u32],
    /// words of an item record: [uniform base, (offset, length) per rag, column words..]
    pub rec: u32,
    pub uni_words: u32,
    pub out_words: u32,
    pub n_tab: u32,
    pub n_acc: u32,
    /// per rag: (record slot, element bytes)
    pub rags: &'static [(u32, u32)],
    /// per column: (record slot, words)
    pub cols: &'static [(u32, u32)],
    /// per scratch: (rag index, extra elements, words per element)
    pub scrs: &'static [(u32, u32, u32)],
    /// per put: (record slot, words per element)
    pub puts: &'static [(u32, u32)],
    pub int64: bool,
    pub float64: bool,
    /// the output word an item that gave back (`give_back()`) sets, u32::MAX: the kernel never gives back
    pub back: u32,
    /// what the audit compares: per output (first word of the item's out record, value), per put its element
    pub outs: &'static [(u32, Val)],
    pub put_vals: &'static [Val],
}

/// How a result's words are compared with the CPU's: `words` of them, scalars of `word`, to `tol * max(1, |CPU|)` (0: the bits).
pub struct Val {
    pub words: u32,
    pub word: Word,
    pub tol: f64,
}
#[derive(Clone, Copy)]
pub enum Word {
    /// integers, bool
    Bits,
    F32,
    F64,
}

pub enum Arg<'a> {
    Rag(&'a (dyn RagSrc + Sync)),
    Col(&'a (dyn ColSrc + Sync)),
    Uni(Vec<u32>),
    /// bytes, elements, resident id (0: uploaded with each dispatch)
    Tab(&'a [u8], usize, u64),
    /// the caller's accumulator, as words added into atomically
    Acc(&'a [std::sync::atomic::AtomicU32]),
    /// the elements of each item's put
    Put(&'a (dyn Fn(usize) -> usize + Sync)),
}

/// The caller's put output, written by items in parallel at disjoint ranges.
pub struct PutPtr<T>(pub *mut T);
// SAFETY: every item writes only its own range of the output (the generated host function hands out the ranges)
unsafe impl<T> Sync for PutPtr<T> {}
unsafe impl<T> Send for PutPtr<T> {}
impl<T> PutPtr<T> {
    /// # Safety
    /// `from..to` lies in the output, and no one else uses it meanwhile
    #[allow(clippy::mut_from_ref)]
    pub unsafe fn range(&self, from: usize, to: usize) -> &mut [T] {
        // SAFETY: the caller's
        unsafe { std::slice::from_raw_parts_mut(self.0.add(from), to - from) }
    }
}

/// A table argument: a slice (uploaded with each dispatch) or a `Resident` (uploaded once).
pub trait TabSrc<T: Pod> {
    fn slice(&self) -> &[T];
    fn resident(&self) -> u64 {
        0
    }
}
impl<T: Pod> TabSrc<T> for [T] {
    fn slice(&self) -> &[T] {
        self
    }
}
impl<T: Pod> TabSrc<T> for Vec<T> {
    fn slice(&self) -> &[T] {
        self
    }
}

/// A table kept on the device from its creation until it is dropped (a genome, an index, a large design).
pub struct Resident<T: Pod> {
    data: Vec<T>,
    id: u64,
}
static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
impl<T: Pod> Resident<T> {
    /// Starts its upload (the lane copies it between dispatches; calls that use it run on the pool until it is up).
    pub fn new(data: Vec<T>) -> Self {
        let id = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // the vector's buffer does not move with the `Resident`, and lives until its drop (which ends the upload)
        crate::lane::upload(id, bytes(&data));
        Resident { data, id }
    }
}
impl<T: Pod> std::ops::Deref for Resident<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        &self.data
    }
}
impl<T: Pod> TabSrc<T> for Resident<T> {
    fn slice(&self) -> &[T] {
        &self.data
    }
    fn resident(&self) -> u64 {
        self.id
    }
}
impl<T: Pod> Drop for Resident<T> {
    fn drop(&mut self) {
        crate::lane::release(self.id);
    }
}

/// A table the caller already holds (an index in mapped memory), uploaded once like `Resident` without a copy on the host;
/// its device copy is freed when it is dropped (which waits for a piece being copied from it).
pub struct ResidentRef<'a, T: Pod> {
    data: &'a [T],
    id: u64,
}
impl<'a, T: Pod> ResidentRef<'a, T> {
    /// Starts its upload, as `Resident::new`.
    pub fn new(data: &'a [T]) -> Self {
        let id = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        crate::lane::upload(id, bytes(data));
        ResidentRef { data, id }
    }
}
impl<T: Pod> std::ops::Deref for ResidentRef<'_, T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        self.data
    }
}
impl<T: Pod> TabSrc<T> for ResidentRef<'_, T> {
    fn slice(&self) -> &[T] {
        self.data
    }
    fn resident(&self) -> u64 {
        self.id
    }
}
impl<T: Pod> Drop for ResidentRef<'_, T> {
    fn drop(&mut self) {
        crate::lane::release(self.id);
    }
}

/// u32 / i32 accumulators as words the CPU target adds into atomically.
pub trait AccWord: Pod {}
impl AccWord for u32 {}
impl AccWord for i32 {}
pub fn atomic_words<T: AccWord>(s: &mut [T]) -> &[std::sync::atomic::AtomicU32] {
    // SAFETY: u32 / i32 and AtomicU32 have the same size and alignment; the exclusive borrow makes the atomic view the only one
    unsafe { std::slice::from_raw_parts(s.as_mut_ptr() as *const std::sync::atomic::AtomicU32, s.len()) }
}

/// Plain element types of rags and tables (any bit pattern valid, no padding).
///
/// # Safety
/// Implemented only for the primitive types below.
pub unsafe trait Pod: Copy + Sync + 'static {}
unsafe impl Pod for u8 {}
unsafe impl Pod for u16 {}
unsafe impl Pod for u32 {}
unsafe impl Pod for i32 {}
unsafe impl Pod for f32 {}
unsafe impl Pod for u64 {}
unsafe impl Pod for i64 {}
unsafe impl Pod for f64 {}

pub fn bytes<T: Pod>(s: &[T]) -> &[u8] {
    // SAFETY: Pod types have no padding and no invalid bit patterns
    unsafe { std::slice::from_raw_parts(s.as_ptr() as *const u8, std::mem::size_of_val(s)) }
}

/// Packed word `w` of a u8 / u16 slice (4 / 2 elements, little-endian), zero past the end: the CPU side of `x.word(w)`.
pub fn __word<T: Pod>(s: &[T], w: u32) -> u32 {
    let b = bytes(s);
    let at = w as usize * 4;
    (0..4).fold(0u32, |acc, i| acc | (*b.get(at + i).unwrap_or(&0) as u32) << (8 * i))
}

/// The items' slices of one rag parameter.
pub trait RagSrc {
    fn bytes(&self, i: usize) -> &[u8];
    fn elems(&self, i: usize) -> usize;
}
pub struct Rags<'a, T, R>(pub &'a [R], pub std::marker::PhantomData<T>);
impl<T: Pod, R: AsRef<[T]>> RagSrc for Rags<'_, T, R> {
    fn bytes(&self, i: usize) -> &[u8] {
        bytes(self.0[i].as_ref())
    }
    fn elems(&self, i: usize) -> usize {
        self.0[i].as_ref().len()
    }
}

/// The items' values of one column parameter.
pub trait ColSrc {
    fn put(&self, i: usize, out: &mut [u32]);
}
pub struct Cols<'a, T>(pub &'a [T]);
impl<T: Bits> ColSrc for Cols<'_, T> {
    fn put(&self, i: usize, out: &mut [u32]) {
        self.0[i].put(out)
    }
}

/// A value as 32-bit words (64-bit: low word first; bool: 0 / 1; arrays element by element).
pub trait Bits: Copy + Send + Sync + 'static {
    const WORDS: usize;
    fn get(w: &[u32]) -> Self;
    fn put(&self, w: &mut [u32]);
    fn words(&self) -> Vec<u32> {
        let mut v = vec![0; Self::WORDS];
        self.put(&mut v);
        v
    }
}
macro_rules! bits32 {
    ($($t:ty),*) => {$(
        impl Bits for $t {
            const WORDS: usize = 1;
            fn get(w: &[u32]) -> Self { <$t>::from_ne_bytes(w[0].to_ne_bytes()) }
            fn put(&self, w: &mut [u32]) { w[0] = u32::from_ne_bytes(self.to_ne_bytes()) }
        }
    )*};
}
bits32!(u32, i32, f32);
macro_rules! bits64 {
    ($($t:ty),*) => {$(
        impl Bits for $t {
            const WORDS: usize = 2;
            fn get(w: &[u32]) -> Self { <$t>::from_ne_bytes(((w[0] as u64) | (w[1] as u64) << 32).to_ne_bytes()) }
            fn put(&self, w: &mut [u32]) {
                let x = u64::from_ne_bytes(self.to_ne_bytes());
                w[0] = x as u32;
                w[1] = (x >> 32) as u32;
            }
        }
    )*};
}
bits64!(u64, i64, f64);
impl Bits for bool {
    const WORDS: usize = 1;
    fn get(w: &[u32]) -> Self {
        w[0] != 0
    }
    fn put(&self, w: &mut [u32]) {
        w[0] = *self as u32
    }
}
impl<T: Bits, const N: usize> Bits for [T; N] {
    const WORDS: usize = T::WORDS * N;
    fn get(w: &[u32]) -> Self {
        std::array::from_fn(|i| T::get(&w[i * T::WORDS..]))
    }
    fn put(&self, w: &mut [u32]) {
        for (i, x) in self.iter().enumerate() {
            x.put(&mut w[i * T::WORDS..]);
        }
    }
}

/// Types whose device words are the values themselves: a put of them is viewed in place (`NAME_with`).
///
/// # Safety
/// 32-bit plain types (and arrays of them) only.
pub unsafe trait View32: Copy {}
unsafe impl View32 for u32 {}
unsafe impl View32 for i32 {}
unsafe impl View32 for f32 {}
unsafe impl<T: View32, const N: usize> View32 for [T; N] {}

/// Device words as the values they hold.
pub fn view<T: View32>(w: &[u32]) -> &[T] {
    let n = std::mem::size_of_val(w) / std::mem::size_of::<T>();
    // SAFETY: T is made of 32-bit plain values (any bit pattern valid, u32 alignment)
    unsafe { std::slice::from_raw_parts(w.as_ptr() as *const T, n) }
}
