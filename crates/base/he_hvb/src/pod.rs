//! Fixed-width numbers viewed as bytes and back, little-endian targets only.
use crate::types::ColType;

#[cfg(target_endian = "big")]
compile_error!("he_hvb stores raw little-endian arrays");

/// A fixed-width number type a column stores as is.
///
/// # Safety
/// Implemented only for the primitive integer and float types: no padding, every bit pattern valid.
pub unsafe trait Pod: Copy + Default + Send + Sync + 'static {
    const TY: ColType;
    fn to_u64(self) -> u64;
}

macro_rules! pod {
    ($t:ty, $c:ident, $u:ty) => {
        unsafe impl Pod for $t {
            const TY: ColType = ColType::$c;
            fn to_u64(self) -> u64 {
                self as $u as u64
            }
        }
    };
}
pod!(u8, U8, u8);
pod!(u16, U16, u16);
pod!(u32, U32, u32);
pod!(u64, U64, u64);
pod!(i8, I8, u8);
pod!(i16, I16, u16);
pod!(i32, I32, u32);
pod!(i64, I64, u64);

unsafe impl Pod for f32 {
    const TY: ColType = ColType::F32;
    fn to_u64(self) -> u64 {
        self.to_bits() as u64
    }
}
unsafe impl Pod for f64 {
    const TY: ColType = ColType::F64;
    fn to_u64(self) -> u64 {
        self.to_bits()
    }
}

pub(crate) fn as_bytes<T: Pod>(v: &[T]) -> &[u8] {
    // SAFETY: Pod types have no padding; u8 has alignment 1
    unsafe { std::slice::from_raw_parts(v.as_ptr().cast::<u8>(), std::mem::size_of_val(v)) }
}

/// `b` as `n` values of T, when its length and alignment allow.
pub(crate) fn cast<T: Pod>(b: &[u8], n: usize) -> Option<&[T]> {
    let w = std::mem::size_of::<T>();
    if b.len() < n.checked_mul(w)? || !(b.as_ptr() as usize).is_multiple_of(std::mem::align_of::<T>()) {
        return None;
    }
    // SAFETY: length and alignment checked; every bit pattern is a valid T
    Some(unsafe { std::slice::from_raw_parts(b.as_ptr().cast::<T>(), n) })
}
