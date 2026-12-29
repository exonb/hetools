//! Kernels written once, run on a GPU or on the pool (DESIGN.md).
//!
//! `#[he_gpu::kernel]` turns a function in the kernel subset into a host function; calling it runs every item on the GPU when
//! one is there and the call is worth it, else on the he_par pool, with the same results. The GPU is reached through the
//! Vulkan loader of its driver, opened at run time (vk.rs); the kernel's SPIR-V comes from the macro. `HE_GPU` = off keeps
//! everything on the pool; igpu / dgpu or part of a device name picks the device; list prints the devices.

extern crate self as he_gpu;

mod audit;
mod dev;
mod lane;
mod probe;
mod types;
mod vk;
pub mod sw;

pub use he_gpu_macro::kernel;
pub use audit::Raw;
pub use lane::{device, device_only, pool_only, present, tally, Got, Launch};
pub use sw::{sw_batch, Scoring};
pub use types::{atomic_words, view, Arg, Bits, ColSrc, Cols, KernelDef, Pod, PutPtr, RagSrc, Rags, Resident, ResidentRef, TabSrc, Val, View32, Word, __word, bytes};
