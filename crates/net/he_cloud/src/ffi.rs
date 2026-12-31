//! The part of `cfapi.h` that is used, for 64 bits.
#![allow(clippy::upper_case_acronyms)]
use std::ffi::c_void;

pub type Handle = *mut c_void;
pub type Hr = i32;

#[repr(C)]
pub struct CallbackInfo {
    pub size: u32,
    pub connection: i64,
    pub context: *const c_void,
    pub volume_guid: *const u16,
    pub volume_dos: *const u16,
    pub volume_serial: u32,
    pub root_id: i64,
    pub root_identity: *const u8,
    pub root_identity_len: u32,
    pub file_id: i64,
    pub file_size: i64,
    pub identity: *const u8,
    pub identity_len: u32,
    pub path: *const u16,
    pub transfer: i64,
    pub priority: u8,
    pub correlation: *const c_void,
    pub process: *const c_void,
    pub request: i64,
}

/// The union begins with flags everywhere; then for data: offset, length (required), offset, length (optional); for a rename: the
/// target as a pointer in the first of them.
#[repr(C)]
pub struct CallbackParams {
    pub size: u32,
    pub flags: u64,
    pub rest: [i64; 4],
}

pub type Callback = unsafe extern "system" fn(*const CallbackInfo, *const CallbackParams);

#[repr(C)]
pub struct Registration {
    pub kind: u32,
    pub f: Option<Callback>,
}

pub const FETCH_DATA: u32 = 0;
pub const FETCH_PLACEHOLDERS: u32 = 3;
pub const NOTIFY_DELETE: u32 = 9;
pub const NOTIFY_RENAME: u32 = 11;
pub const NONE: u32 = u32::MAX;

#[repr(C)]
pub struct OpInfo {
    pub size: u32,
    pub kind: u32,
    pub connection: i64,
    pub transfer: i64,
    pub correlation: *const c_void,
    pub status: *const c_void,
    pub request: i64,
}

pub const TRANSFER_DATA: u32 = 0;
pub const TRANSFER_PLACEHOLDERS: u32 = 4;
pub const ACK_DELETE: u32 = 6;
pub const ACK_RENAME: u32 = 7;

/// data: a = buffer, b = offset, c = length; placeholders: a = how many in all, b = the array, c = how many here | how many were done << 32
#[repr(C)]
pub struct OpParams {
    pub size: u32,
    /// the union begins at 8
    pub gap: u32,
    pub flags: u32,
    pub status: i32,
    pub a: i64,
    pub b: i64,
    pub c: i64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct FsMeta {
    pub created: i64,
    pub accessed: i64,
    pub written: i64,
    pub changed: i64,
    pub attributes: u32,
    pub size: i64,
}

#[repr(C)]
pub struct Create {
    pub name: *const u16,
    pub meta: FsMeta,
    pub identity: *const u8,
    pub identity_len: u32,
    pub flags: u32,
    pub result: Hr,
    pub usn: i64,
}

#[repr(C)]
pub struct Basic {
    pub pin: u32,
    pub in_sync: u32,
    pub file_id: i64,
    pub root_id: i64,
    pub identity_len: u32,
    pub identity: [u8; 260],
}

#[repr(C)]
pub struct Found {
    pub attributes: u32,
    pub rest: [u32; 10],
    pub name: [u16; 260],
    pub short: [u16; 14],
}

#[link(name = "cldapi", kind = "raw-dylib")]
extern "system" {
    pub fn CfConnectSyncRoot(path: *const u16, table: *const Registration, context: *const c_void, flags: u32, key: *mut i64) -> Hr;
    pub fn CfDisconnectSyncRoot(key: i64) -> Hr;
    pub fn CfExecute(info: *const OpInfo, params: *mut OpParams) -> Hr;
    pub fn CfOpenFileWithOplock(path: *const u16, flags: u32, h: *mut Handle) -> Hr;
    pub fn CfCloseHandle(h: Handle);
    pub fn CfConvertToPlaceholder(h: Handle, identity: *const u8, len: u32, flags: u32, usn: *mut i64, overlapped: *mut c_void) -> Hr;
    pub fn CfUpdatePlaceholder(h: Handle, meta: *const FsMeta, identity: *const u8, len: u32, ranges: *const c_void, count: u32, flags: u32, usn: *mut i64, overlapped: *mut c_void) -> Hr;
    pub fn CfHydratePlaceholder(h: Handle, at: i64, len: i64, flags: u32, overlapped: *mut c_void) -> Hr;
    pub fn CfDehydratePlaceholder(h: Handle, at: i64, len: i64, flags: u32, overlapped: *mut c_void) -> Hr;
    pub fn CfGetPlaceholderInfo(h: Handle, class: u32, buffer: *mut c_void, len: u32, used: *mut u32) -> Hr;
}

#[link(name = "ntdll", kind = "raw-dylib")]
extern "system" {
    pub fn RtlSetProcessPlaceholderCompatibilityMode(mode: i8) -> i8;
}

#[link(name = "advapi32", kind = "raw-dylib")]
extern "system" {
    pub fn GetKernelObjectSecurity(h: Handle, what: u32, sd: *mut u8, len: u32, need: *mut u32) -> i32;
    pub fn SetKernelObjectSecurity(h: Handle, what: u32, sd: *const u8) -> i32;
}

#[link(name = "kernel32", kind = "raw-dylib")]
extern "system" {
    pub fn FindFirstFileExW(what: *const u16, level: u32, found: *mut Found, op: u32, filter: *const c_void, flags: u32) -> Handle;
    pub fn FindNextFileW(h: Handle, found: *mut Found) -> i32;
    pub fn FindClose(h: Handle) -> i32;
    pub fn ReadDirectoryChangesW(dir: Handle, buffer: *mut c_void, len: u32, below: i32, filter: u32, used: *mut u32, overlapped: *mut c_void, done: *const c_void) -> i32;
}

const _: () = {
    assert!(size_of::<CallbackInfo>() == 152 && size_of::<CallbackParams>() == 48);
    assert!(size_of::<OpInfo>() == 48 && size_of::<OpParams>() == 40 && std::mem::offset_of!(OpParams, status) == 12 && size_of::<Create>() == 88 && size_of::<FsMeta>() == 48 && size_of::<Found>() == 592);
};
