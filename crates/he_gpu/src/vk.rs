//! The part of Vulkan 1.1 that compute needs, declared by hand and loaded at run time from the system loader
//! (vulkan-1.dll / libvulkan.so.1, shipped with every GPU driver): no crate, no link-time dependency, no SDK.

#![allow(non_snake_case, clippy::upper_case_acronyms)]

use std::ffi::{c_char, c_void};

pub type Res = i32;
pub type Handle = u64; // non-dispatchable handles
pub type Ptr = *mut c_void; // dispatchable handles (instance, physical device, device, queue, command buffer)
type Alloc = *const c_void;

pub const SUCCESS: Res = 0;
pub const TIMEOUT: Res = 2;

pub const ST_APPLICATION_INFO: u32 = 0;
pub const ST_INSTANCE_CREATE_INFO: u32 = 1;
pub const ST_DEVICE_QUEUE_CREATE_INFO: u32 = 2;
pub const ST_DEVICE_CREATE_INFO: u32 = 3;
pub const ST_SUBMIT_INFO: u32 = 4;
pub const ST_MEMORY_ALLOCATE_INFO: u32 = 5;
pub const ST_FENCE_CREATE_INFO: u32 = 8;
pub const ST_BUFFER_CREATE_INFO: u32 = 12;
pub const ST_SHADER_MODULE_CREATE_INFO: u32 = 16;
pub const ST_PIPELINE_SHADER_STAGE_CREATE_INFO: u32 = 18;
pub const ST_COMPUTE_PIPELINE_CREATE_INFO: u32 = 29;
pub const ST_PIPELINE_LAYOUT_CREATE_INFO: u32 = 30;
pub const ST_DESCRIPTOR_SET_LAYOUT_CREATE_INFO: u32 = 32;
pub const ST_DESCRIPTOR_POOL_CREATE_INFO: u32 = 33;
pub const ST_DESCRIPTOR_SET_ALLOCATE_INFO: u32 = 34;
pub const ST_WRITE_DESCRIPTOR_SET: u32 = 35;
pub const ST_COMMAND_POOL_CREATE_INFO: u32 = 39;
pub const ST_COMMAND_BUFFER_ALLOCATE_INFO: u32 = 40;
pub const ST_COMMAND_BUFFER_BEGIN_INFO: u32 = 42;
pub const ST_MEMORY_BARRIER: u32 = 46;

pub const ST_PHYSICAL_DEVICE_MEMORY_PROPERTIES_2: u32 = 1_000_059_006;
pub const ST_MEMORY_BUDGET_PROPERTIES: u32 = 1_000_237_000;

pub const API_1_1: u32 = (1 << 22) | (1 << 12);
pub const DEVICE_TYPE_INTEGRATED: u32 = 1;
pub const DEVICE_TYPE_DISCRETE: u32 = 2;
pub const QUEUE_COMPUTE: u32 = 0x2;
pub const MEM_DEVICE_LOCAL: u32 = 0x1;
pub const HEAP_DEVICE_LOCAL: u32 = 0x1;
pub const MEM_HOST_VISIBLE: u32 = 0x2;
pub const MEM_HOST_COHERENT: u32 = 0x4;
pub const MEM_HOST_CACHED: u32 = 0x8;
pub const BUF_TRANSFER_SRC: u32 = 0x1;
pub const BUF_TRANSFER_DST: u32 = 0x2;
pub const BUF_STORAGE: u32 = 0x20;
pub const DESC_STORAGE_BUFFER: u32 = 7;
pub const STAGE_COMPUTE: u32 = 0x20; // shader stage flag
pub const BIND_COMPUTE: u32 = 1;
pub const PIPE_TRANSFER: u32 = 0x1000;
pub const PIPE_COMPUTE: u32 = 0x800;
pub const PIPE_HOST: u32 = 0x4000;
pub const ACC_SHADER_READ: u32 = 0x20;
pub const ACC_SHADER_WRITE: u32 = 0x40;
pub const ACC_TRANSFER_READ: u32 = 0x800;
pub const ACC_TRANSFER_WRITE: u32 = 0x1000;
pub const ACC_HOST_READ: u32 = 0x2000;
pub const POOL_RESET_BUFFER: u32 = 0x2;
pub const CB_ONE_TIME: u32 = 0x1;
pub const WHOLE: u64 = !0;

#[repr(C)]
pub struct ApplicationInfo {
    pub s_type: u32,
    pub next: *const c_void,
    pub app_name: *const c_char,
    pub app_version: u32,
    pub engine_name: *const c_char,
    pub engine_version: u32,
    pub api_version: u32,
}
#[repr(C)]
pub struct InstanceCreateInfo {
    pub s_type: u32,
    pub next: *const c_void,
    pub flags: u32,
    pub app: *const ApplicationInfo,
    pub n_layers: u32,
    pub layers: *const *const c_char,
    pub n_ext: u32,
    pub ext: *const *const c_char,
}
/// VkPhysicalDeviceProperties (824 bytes), read by offset
#[repr(C, align(8))]
pub struct DeviceProps(pub [u8; 1024]);
impl DeviceProps {
    fn u32_at(&self, o: usize) -> u32 {
        u32::from_ne_bytes(std::array::from_fn(|i| self.0[o + i]))
    }
    pub fn device_type(&self) -> u32 {
        self.u32_at(16)
    }
    pub fn name(&self) -> String {
        let s = &self.0[20..276];
        String::from_utf8_lossy(&s[..s.iter().position(|&c| c == 0).unwrap_or(256)]).into_owned()
    }
    /// name, vendor, device, driver version, API version and pipeline cache UUID: what a compiled kernel depends on
    pub fn id(&self) -> String {
        let uuid: String = self.0[276..292].iter().map(|b| format!("{b:02x}")).collect();
        format!("{} {:04x}:{:04x} driver {:#x} api {:#x} {uuid}", self.name(), self.u32_at(8), self.u32_at(12), self.u32_at(4), self.u32_at(0))
    }
    /// limits.maxStorageBufferRange (limits at 296, the 8th u32)
    pub fn max_storage_range(&self) -> u32 {
        self.u32_at(296 + 28)
    }
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct QueueFamily {
    pub flags: u32,
    pub count: u32,
    pub ts_bits: u32,
    pub gran: [u32; 3],
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct MemType {
    pub flags: u32,
    pub heap: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct MemHeap {
    pub size: u64,
    pub flags: u32,
}
#[repr(C)]
pub struct MemProps {
    pub n_types: u32,
    pub types: [MemType; 32],
    pub n_heaps: u32,
    pub heaps: [MemHeap; 16],
}
/// VkPhysicalDeviceMemoryProperties2, VkPhysicalDeviceMemoryBudgetPropertiesEXT
#[repr(C)]
pub struct MemProps2 {
    pub s_type: u32,
    pub next: *mut c_void,
    pub mem: MemProps,
}
#[repr(C)]
pub struct MemBudget {
    pub s_type: u32,
    pub next: *mut c_void,
    pub budget: [u64; 16],
    pub usage: [u64; 16],
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ExtProps {
    pub name: [u8; 256],
    pub version: u32,
}
#[repr(C)]
pub struct QueueCreateInfo {
    pub s_type: u32,
    pub next: *const c_void,
    pub flags: u32,
    pub family: u32,
    pub count: u32,
    pub priorities: *const f32,
}
/// VkPhysicalDeviceFeatures: 55 VkBool32 in declaration order
pub const FEAT_FLOAT64: usize = 39;
pub const FEAT_INT64: usize = 40;

#[repr(C)]
pub struct DeviceCreateInfo {
    pub s_type: u32,
    pub next: *const c_void,
    pub flags: u32,
    pub n_queues: u32,
    pub queues: *const QueueCreateInfo,
    pub n_layers: u32,
    pub layers: *const *const c_char,
    pub n_ext: u32,
    pub ext: *const *const c_char,
    pub features: *const c_void,
}
#[repr(C)]
pub struct BufferCreateInfo {
    pub s_type: u32,
    pub next: *const c_void,
    pub flags: u32,
    pub size: u64,
    pub usage: u32,
    pub sharing: u32,
    pub n_families: u32,
    pub families: *const u32,
}
#[repr(C)]
#[derive(Default)]
pub struct MemReq {
    pub size: u64,
    pub align: u64,
    pub type_bits: u32,
}
#[repr(C)]
pub struct MemAllocInfo {
    pub s_type: u32,
    pub next: *const c_void,
    pub size: u64,
    pub type_index: u32,
}
#[repr(C)]
pub struct ShaderModuleCreateInfo {
    pub s_type: u32,
    pub next: *const c_void,
    pub flags: u32,
    pub code_size: usize,
    pub code: *const u32,
}
#[repr(C)]
pub struct SetLayoutBinding {
    pub binding: u32,
    pub desc_type: u32,
    pub count: u32,
    pub stages: u32,
    pub samplers: *const c_void,
}
#[repr(C)]
pub struct SetLayoutCreateInfo {
    pub s_type: u32,
    pub next: *const c_void,
    pub flags: u32,
    pub n: u32,
    pub bindings: *const SetLayoutBinding,
}
#[repr(C)]
pub struct PushRange {
    pub stages: u32,
    pub offset: u32,
    pub size: u32,
}
#[repr(C)]
pub struct PipelineLayoutCreateInfo {
    pub s_type: u32,
    pub next: *const c_void,
    pub flags: u32,
    pub n_sets: u32,
    pub sets: *const Handle,
    pub n_push: u32,
    pub push: *const PushRange,
}
#[repr(C)]
pub struct StageCreateInfo {
    pub s_type: u32,
    pub next: *const c_void,
    pub flags: u32,
    pub stage: u32,
    pub module: Handle,
    pub name: *const c_char,
    pub spec: *const c_void,
}
#[repr(C)]
pub struct ComputePipelineCreateInfo {
    pub s_type: u32,
    pub next: *const c_void,
    pub flags: u32,
    pub stage: StageCreateInfo,
    pub layout: Handle,
    pub base: Handle,
    pub base_index: i32,
}
#[repr(C)]
pub struct PoolSize {
    pub desc_type: u32,
    pub count: u32,
}
#[repr(C)]
pub struct DescPoolCreateInfo {
    pub s_type: u32,
    pub next: *const c_void,
    pub flags: u32,
    pub max_sets: u32,
    pub n_sizes: u32,
    pub sizes: *const PoolSize,
}
#[repr(C)]
pub struct DescSetAllocInfo {
    pub s_type: u32,
    pub next: *const c_void,
    pub pool: Handle,
    pub n: u32,
    pub layouts: *const Handle,
}
#[repr(C)]
pub struct DescBufferInfo {
    pub buffer: Handle,
    pub offset: u64,
    pub range: u64,
}
#[repr(C)]
pub struct WriteDescSet {
    pub s_type: u32,
    pub next: *const c_void,
    pub set: Handle,
    pub binding: u32,
    pub element: u32,
    pub count: u32,
    pub desc_type: u32,
    pub images: *const c_void,
    pub buffers: *const DescBufferInfo,
    pub views: *const c_void,
}
#[repr(C)]
pub struct CmdPoolCreateInfo {
    pub s_type: u32,
    pub next: *const c_void,
    pub flags: u32,
    pub family: u32,
}
#[repr(C)]
pub struct CmdBufAllocInfo {
    pub s_type: u32,
    pub next: *const c_void,
    pub pool: Handle,
    pub level: u32,
    pub count: u32,
}
#[repr(C)]
pub struct CmdBufBeginInfo {
    pub s_type: u32,
    pub next: *const c_void,
    pub flags: u32,
    pub inherit: *const c_void,
}
#[repr(C)]
pub struct BufferCopy {
    pub src: u64,
    pub dst: u64,
    pub size: u64,
}
#[repr(C)]
pub struct MemBarrier {
    pub s_type: u32,
    pub next: *const c_void,
    pub src: u32,
    pub dst: u32,
}
#[repr(C)]
pub struct SubmitInfo {
    pub s_type: u32,
    pub next: *const c_void,
    pub n_wait: u32,
    pub wait: *const Handle,
    pub wait_stages: *const u32,
    pub n_cb: u32,
    pub cbs: *const Ptr,
    pub n_signal: u32,
    pub signal: *const Handle,
}
#[repr(C)]
pub struct FenceCreateInfo {
    pub s_type: u32,
    pub next: *const c_void,
    pub flags: u32,
}

type Pfn = unsafe extern "system" fn();

macro_rules! table {
    ($name:ident, $obj:ty, { $($f:ident: fn($($a:ty),*) $(-> $r:ty)?;)* }) => {
        #[allow(non_snake_case)]
        pub struct $name { $(pub $f: unsafe extern "system" fn($($a),*) $(-> $r)?,)* }
        impl $name {
            /// SAFETY: `get` is the loader's proc-address function for `obj`.
            pub unsafe fn load(get: unsafe extern "system" fn($obj, *const c_char) -> Option<Pfn>, obj: $obj) -> Result<Self, String> {
                Ok($name { $($f: {
                    let p = get(obj, concat!(stringify!($f), "\0").as_ptr() as *const c_char).ok_or(concat!("missing ", stringify!($f)))?;
                    std::mem::transmute::<Pfn, unsafe extern "system" fn($($a),*) $(-> $r)?>(p)
                },)* })
            }
        }
    };
}

table!(Inst, Ptr, {
    vkEnumeratePhysicalDevices: fn(Ptr, *mut u32, *mut Ptr) -> Res;
    vkGetPhysicalDeviceProperties: fn(Ptr, *mut DeviceProps);
    vkGetPhysicalDeviceQueueFamilyProperties: fn(Ptr, *mut u32, *mut QueueFamily);
    vkGetPhysicalDeviceMemoryProperties: fn(Ptr, *mut MemProps);
    vkGetPhysicalDeviceMemoryProperties2: fn(Ptr, *mut MemProps2);
    vkEnumerateDeviceExtensionProperties: fn(Ptr, *const c_char, *mut u32, *mut ExtProps) -> Res;
    vkGetPhysicalDeviceFeatures: fn(Ptr, *mut [u32; 55]);
    vkCreateDevice: fn(Ptr, *const DeviceCreateInfo, Alloc, *mut Ptr) -> Res;
    vkGetDeviceProcAddr: fn(Ptr, *const c_char) -> Option<Pfn>;
});

table!(Dev, Ptr, {
    vkGetDeviceQueue: fn(Ptr, u32, u32, *mut Ptr);
    vkCreateBuffer: fn(Ptr, *const BufferCreateInfo, Alloc, *mut Handle) -> Res;
    vkDestroyBuffer: fn(Ptr, Handle, Alloc);
    vkGetBufferMemoryRequirements: fn(Ptr, Handle, *mut MemReq);
    vkAllocateMemory: fn(Ptr, *const MemAllocInfo, Alloc, *mut Handle) -> Res;
    vkFreeMemory: fn(Ptr, Handle, Alloc);
    vkBindBufferMemory: fn(Ptr, Handle, Handle, u64) -> Res;
    vkMapMemory: fn(Ptr, Handle, u64, u64, u32, *mut *mut c_void) -> Res;
    vkCreateShaderModule: fn(Ptr, *const ShaderModuleCreateInfo, Alloc, *mut Handle) -> Res;
    vkCreateDescriptorSetLayout: fn(Ptr, *const SetLayoutCreateInfo, Alloc, *mut Handle) -> Res;
    vkCreatePipelineLayout: fn(Ptr, *const PipelineLayoutCreateInfo, Alloc, *mut Handle) -> Res;
    vkCreateComputePipelines: fn(Ptr, Handle, u32, *const ComputePipelineCreateInfo, Alloc, *mut Handle) -> Res;
    vkCreateDescriptorPool: fn(Ptr, *const DescPoolCreateInfo, Alloc, *mut Handle) -> Res;
    vkAllocateDescriptorSets: fn(Ptr, *const DescSetAllocInfo, *mut Handle) -> Res;
    vkUpdateDescriptorSets: fn(Ptr, u32, *const WriteDescSet, u32, *const c_void);
    vkCreateCommandPool: fn(Ptr, *const CmdPoolCreateInfo, Alloc, *mut Handle) -> Res;
    vkAllocateCommandBuffers: fn(Ptr, *const CmdBufAllocInfo, *mut Ptr) -> Res;
    vkBeginCommandBuffer: fn(Ptr, *const CmdBufBeginInfo) -> Res;
    vkEndCommandBuffer: fn(Ptr) -> Res;
    vkResetCommandBuffer: fn(Ptr, u32) -> Res;
    vkCmdCopyBuffer: fn(Ptr, Handle, Handle, u32, *const BufferCopy);
    vkCmdFillBuffer: fn(Ptr, Handle, u64, u64, u32);
    vkCmdPipelineBarrier: fn(Ptr, u32, u32, u32, u32, *const MemBarrier, u32, *const c_void, u32, *const c_void);
    vkCmdBindPipeline: fn(Ptr, u32, Handle);
    vkCmdBindDescriptorSets: fn(Ptr, u32, Handle, u32, u32, *const Handle, u32, *const u32);
    vkCmdPushConstants: fn(Ptr, Handle, u32, u32, u32, *const c_void);
    vkCmdDispatch: fn(Ptr, u32, u32, u32);
    vkQueueSubmit: fn(Ptr, u32, *const SubmitInfo, Handle) -> Res;
    vkCreateFence: fn(Ptr, *const FenceCreateInfo, Alloc, *mut Handle) -> Res;
    vkWaitForFences: fn(Ptr, u32, *const Handle, u32, u64) -> Res;
    vkResetFences: fn(Ptr, u32, *const Handle) -> Res;
});

#[cfg(windows)]
mod os {
    use std::ffi::{c_char, c_void};
    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryA(name: *const c_char) -> *mut c_void;
        fn GetProcAddress(m: *mut c_void, name: *const c_char) -> *mut c_void;
    }
    pub fn open() -> Option<*mut c_void> {
        // SAFETY: a NUL-terminated name
        let h = unsafe { LoadLibraryA(c"vulkan-1.dll".as_ptr()) };
        (!h.is_null()).then_some(h)
    }
    pub fn sym(h: *mut c_void, name: &std::ffi::CStr) -> *mut c_void {
        // SAFETY: a module handle from `open`, a NUL-terminated name
        unsafe { GetProcAddress(h, name.as_ptr()) }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod os {
    use std::ffi::{c_char, c_int, c_void};
    #[link(name = "dl")]
    extern "C" {
        fn dlopen(name: *const c_char, flags: c_int) -> *mut c_void;
        fn dlsym(h: *mut c_void, name: *const c_char) -> *mut c_void;
    }
    pub fn open() -> Option<*mut c_void> {
        [c"libvulkan.so.1", c"libvulkan.so"].iter().find_map(|n| {
            // SAFETY: a NUL-terminated name; RTLD_NOW = 2
            let h = unsafe { dlopen(n.as_ptr(), 2) };
            (!h.is_null()).then_some(h)
        })
    }
    pub fn sym(h: *mut c_void, name: &std::ffi::CStr) -> *mut c_void {
        // SAFETY: a handle from `open`, a NUL-terminated name
        unsafe { dlsym(h, name.as_ptr()) }
    }
}

#[cfg(not(any(windows, all(unix, not(target_os = "macos")))))]
mod os {
    use std::ffi::c_void;
    pub fn open() -> Option<*mut c_void> {
        None
    }
    pub fn sym(_: *mut c_void, _: &std::ffi::CStr) -> *mut c_void {
        std::ptr::null_mut()
    }
}

pub type GetInstanceProcAddr = unsafe extern "system" fn(Ptr, *const c_char) -> Option<Pfn>;
pub type CreateInstance = unsafe extern "system" fn(*const InstanceCreateInfo, Alloc, *mut Ptr) -> Res;

/// The loader's vkGetInstanceProcAddr, None without a Vulkan driver.
pub fn loader() -> Option<GetInstanceProcAddr> {
    let h = os::open()?;
    let p = os::sym(h, c"vkGetInstanceProcAddr");
    // SAFETY: the loader exports vkGetInstanceProcAddr with this signature (the library stays loaded for the process)
    (!p.is_null()).then(|| unsafe { std::mem::transmute::<*mut c_void, GetInstanceProcAddr>(p) })
}

pub fn check(r: Res, what: &str) -> Result<(), String> {
    if r == SUCCESS {
        Ok(())
    } else {
        Err(format!("{what}: VkResult {r}"))
    }
}
