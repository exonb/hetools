//! A directory whose files lie somewhere else and are fetched when somebody opens them, as Windows 10 and 11 have it built in (Cloud
//! Files): what was fetched stays on the disk until it is given back, by the system or by hand. No driver, no administrator.
//!
//! [`register`] once, then [`Root::connect`] with a [`Source`] as long as the program runs. What is changed in the directory comes from
//! [`watch`]; the program brings it to where it belongs and says so with [`mark`]. Every file carries a tag of the program's own, by
//! which it knows the version. A file that was changed here and not brought away yet (`in_sync` false) is never thrown away by
//! [`update`] or [`give_back`].
//!
//! Only on Windows; elsewhere this crate is empty. Written from the documentation and header of the Cloud Files API.
#[cfg(windows)]
mod ffi;
#[cfg(windows)]
mod root;
#[cfg(windows)]
mod shell;

#[cfg(windows)]
pub use root::*;
#[cfg(windows)]
pub use shell::{register, unregister};
