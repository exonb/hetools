//! One Vulkan device with one compute queue: buffers, compute kernels (SPIR-V, storage buffers + push constants), and SLOTS
//! command buffers, each submitted on its own (upload, dispatch, download) and polled. Used from the lane's own thread only.

use crate::vk::{self, check, Handle, Ptr};
use std::cell::Cell;
use std::ffi::c_void;
use std::ptr::{null, null_mut};

/// command buffers (and descriptor sets per kernel) in flight at once
pub const SLOTS: usize = 3;
/// free device memory a device is opened with
const OPEN_FREE: u64 = 512 << 20;
/// a buffer this large asks for the free memory first (a driver may page out other processes' memory instead of failing)
const ASK_FREE: u64 = 16 << 20;

pub struct Gpu {
    pub name: String,
    /// device and driver, as far as a compiled kernel depends on them
    pub id: String,
    pub integrated: bool,
    /// one storage buffer binding may span this many bytes
    pub max_range: u64,
    /// host-visible memory is the device's own (integrated GPU): kernels read the mapped buffers, no copies
    pub direct: bool,
    /// shaderInt64 / shaderFloat64 (enabled when the device has them)
    pub int64: bool,
    pub float64: bool,
    d: vk::Dev,
    dev: Ptr,
    queue: Ptr,
    mem: vk::MemProps,
    pd: Ptr,
    mem2: unsafe extern "system" fn(Ptr, *mut vk::MemProps2),
    /// VK_EXT_memory_budget
    budget: bool,
    /// bytes this process allocated in every heap
    used: Cell<[u64; 16]>,
    cbs: Vec<Ptr>,
    fences: Vec<Handle>,
    /// the number of each slot's last submit, and the mapped words the device writes it to as the submit's last step
    marks: [Cell<u32>; SLOTS],
    mark: Option<Buf>,
}

pub struct Buf {
    pub buf: Handle,
    mem: Handle,
    /// counted in `Gpu::used`
    heap: usize,
    pub size: u64,
    /// mapped (host-visible buffers), else null
    pub ptr: *mut u8,
}

pub struct Kernel {
    layout: Handle,
    pipe: Handle,
    sets: Vec<Handle>,
    n_bind: u32,
}

/// Which device: `HE_GPU` = off / 0 (none), igpu / integrated, dgpu / discrete, or part of the device name; default: a discrete
/// GPU, else an integrated one.
fn pick(inst: &vk::Inst, devs: &[Ptr], want: &str) -> Option<(Ptr, vk::DeviceProps)> {
    let mut all: Vec<(Ptr, vk::DeviceProps)> = devs
        .iter()
        .map(|&p| {
            let mut pr = vk::DeviceProps([0; 1024]);
            // SAFETY: a physical device of this instance, a buffer larger than the structure
            unsafe { (inst.vkGetPhysicalDeviceProperties)(p, &mut pr) };
            (p, pr)
        })
        .collect();
    let w = want.to_ascii_lowercase();
    if w == "list" {
        for (_, pr) in &all {
            eprintln!("he_gpu: {} (type {})", pr.name(), pr.device_type());
        }
    }
    all.retain(|(_, pr)| matches!(pr.device_type(), vk::DEVICE_TYPE_DISCRETE | vk::DEVICE_TYPE_INTEGRATED));
    match w.as_str() {
        "" | "1" | "on" | "auto" | "list" | "dgpu" | "discrete" => all.sort_by_key(|(_, pr)| pr.device_type() != vk::DEVICE_TYPE_DISCRETE),
        "igpu" | "integrated" => all.retain(|(_, pr)| pr.device_type() == vk::DEVICE_TYPE_INTEGRATED),
        _ => all.retain(|(_, pr)| pr.name().to_ascii_lowercase().contains(&w)),
    }
    all.into_iter().next()
}

/// ends the message of a device not opened for want of memory (it is worth telling, unlike no device at all)
pub const SHORT: &str = " (in use by other processes?)";

/// Free bytes of every memory heap: what the driver says this process may still take, or without VK_EXT_memory_budget half
/// the heap less what the process has there.
fn free_memory(mem2: unsafe extern "system" fn(Ptr, *mut vk::MemProps2), pd: Ptr, budget: bool, used: &[u64; 16]) -> [u64; 16] {
    // SAFETY: plain structures of integers; the budget is chained only where the device has the extension
    let (mem, b) = unsafe {
        let mut b: vk::MemBudget = std::mem::zeroed();
        b.s_type = vk::ST_MEMORY_BUDGET_PROPERTIES;
        let mut m: vk::MemProps2 = std::mem::zeroed();
        m.s_type = vk::ST_PHYSICAL_DEVICE_MEMORY_PROPERTIES_2;
        if budget {
            m.next = &mut b as *mut vk::MemBudget as *mut c_void;
        }
        mem2(pd, &mut m);
        (m.mem, b)
    };
    let n = (mem.n_heaps as usize).min(16);
    std::array::from_fn(|i| match (i < n, budget) {
        (false, _) => 0,
        (_, true) => b.budget[i].saturating_sub(b.usage[i]),
        _ => (mem.heaps[i].size / 2).saturating_sub(used[i]),
    })
}

impl Gpu {
    pub fn open(want: &str) -> Result<Gpu, String> {
        let get = vk::loader().ok_or("no Vulkan loader")?;
        // SAFETY: Vulkan calls with structures built here; every pointer outlives the call that reads it
        unsafe {
            let create: vk::CreateInstance =
                std::mem::transmute(get(null_mut(), c"vkCreateInstance".as_ptr()).ok_or("no vkCreateInstance")?);
            let app = vk::ApplicationInfo {
                s_type: vk::ST_APPLICATION_INFO,
                next: null(),
                app_name: c"he_gpu".as_ptr(),
                app_version: 1,
                engine_name: c"he_gpu".as_ptr(),
                engine_version: 1,
                api_version: vk::API_1_1,
            };
            let ci = vk::InstanceCreateInfo { s_type: vk::ST_INSTANCE_CREATE_INFO, next: null(), flags: 0, app: &app, n_layers: 0, layers: null(), n_ext: 0, ext: null() };
            let mut inst: Ptr = null_mut();
            check(create(&ci, null(), &mut inst), "vkCreateInstance")?;
            let it = vk::Inst::load(get, inst)?;
            let mut n = 0u32;
            check((it.vkEnumeratePhysicalDevices)(inst, &mut n, null_mut()), "vkEnumeratePhysicalDevices")?;
            let mut devs = vec![null_mut(); n as usize];
            check((it.vkEnumeratePhysicalDevices)(inst, &mut n, devs.as_mut_ptr()), "vkEnumeratePhysicalDevices")?;
            devs.truncate(n as usize);
            let (pd, props) = pick(&it, &devs, want).ok_or("no GPU")?;
            let mut nq = 0u32;
            (it.vkGetPhysicalDeviceQueueFamilyProperties)(pd, &mut nq, null_mut());
            let mut fams = vec![vk::QueueFamily::default(); nq as usize];
            (it.vkGetPhysicalDeviceQueueFamilyProperties)(pd, &mut nq, fams.as_mut_ptr());
            let fam = fams.iter().position(|f| f.flags & vk::QUEUE_COMPUTE != 0).ok_or("no compute queue")? as u32;
            let mut mem: vk::MemProps = std::mem::zeroed();
            (it.vkGetPhysicalDeviceMemoryProperties)(pd, &mut mem);
            mem.n_types = mem.n_types.min(32);
            mem.n_heaps = mem.n_heaps.min(16);
            let mut ne = 0u32;
            let mut exts = Vec::new();
            if (it.vkEnumerateDeviceExtensionProperties)(pd, null(), &mut ne, null_mut()) == vk::SUCCESS {
                exts = vec![vk::ExtProps { name: [0; 256], version: 0 }; ne as usize];
                (it.vkEnumerateDeviceExtensionProperties)(pd, null(), &mut ne, exts.as_mut_ptr());
            }
            let budget = exts.iter().any(|e| e.name.starts_with(b"VK_EXT_memory_budget\0"));
            let integrated = props.device_type() == vk::DEVICE_TYPE_INTEGRATED;
            // an integrated GPU may call only a small carve-out its own, and works in the system's memory as well
            let free = free_memory(it.vkGetPhysicalDeviceMemoryProperties2, pd, budget, &[0; 16]);
            let free = (0..mem.n_heaps as usize).filter(|&i| integrated || mem.heaps[i].flags & vk::HEAP_DEVICE_LOCAL != 0).map(|i| free[i]).max().unwrap_or(0);
            if free < OPEN_FREE {
                return Err(format!("{}: {} MB of its memory free, {} needed{}", props.name(), free >> 20, OPEN_FREE >> 20, SHORT));
            }
            let mut have = [0u32; 55];
            (it.vkGetPhysicalDeviceFeatures)(pd, &mut have);
            let mut feat = [0u32; 55];
            feat[vk::FEAT_FLOAT64] = have[vk::FEAT_FLOAT64];
            feat[vk::FEAT_INT64] = have[vk::FEAT_INT64];
            let prio = 1.0f32;
            let qci = vk::QueueCreateInfo { s_type: vk::ST_DEVICE_QUEUE_CREATE_INFO, next: null(), flags: 0, family: fam, count: 1, priorities: &prio };
            let dci = vk::DeviceCreateInfo {
                s_type: vk::ST_DEVICE_CREATE_INFO,
                next: null(),
                flags: 0,
                n_queues: 1,
                queues: &qci,
                n_layers: 0,
                layers: null(),
                n_ext: 0,
                ext: null(),
                features: feat.as_ptr() as *const c_void,
            };
            let mut dev: Ptr = null_mut();
            check((it.vkCreateDevice)(pd, &dci, null(), &mut dev), "vkCreateDevice")?;
            let d = vk::Dev::load(it.vkGetDeviceProcAddr, dev)?;
            let mut queue: Ptr = null_mut();
            (d.vkGetDeviceQueue)(dev, fam, 0, &mut queue);
            let pci = vk::CmdPoolCreateInfo { s_type: vk::ST_COMMAND_POOL_CREATE_INFO, next: null(), flags: vk::POOL_RESET_BUFFER, family: fam };
            let mut pool: Handle = 0;
            check((d.vkCreateCommandPool)(dev, &pci, null(), &mut pool), "vkCreateCommandPool")?;
            let cai = vk::CmdBufAllocInfo { s_type: vk::ST_COMMAND_BUFFER_ALLOCATE_INFO, next: null(), pool, level: 0, count: SLOTS as u32 };
            let mut cbs: Vec<Ptr> = vec![null_mut(); SLOTS];
            check((d.vkAllocateCommandBuffers)(dev, &cai, cbs.as_mut_ptr()), "vkAllocateCommandBuffers")?;
            let fci = vk::FenceCreateInfo { s_type: vk::ST_FENCE_CREATE_INFO, next: null(), flags: 0 };
            let mut fences: Vec<Handle> = vec![0; SLOTS];
            for f in &mut fences {
                check((d.vkCreateFence)(dev, &fci, null(), f), "vkCreateFence")?;
            }
            let shared = vk::MEM_DEVICE_LOCAL | vk::MEM_HOST_VISIBLE | vk::MEM_HOST_COHERENT;
            let direct = integrated && mem.types[..mem.n_types as usize].iter().any(|t| t.flags & shared == shared);
            let mut g = Gpu {
                name: props.name(),
                id: props.id(),
                integrated,
                max_range: props.max_storage_range() as u64,
                direct,
                int64: feat[vk::FEAT_INT64] != 0,
                float64: feat[vk::FEAT_FLOAT64] != 0,
                d,
                dev,
                queue,
                mem,
                pd,
                mem2: it.vkGetPhysicalDeviceMemoryProperties2,
                budget,
                used: Cell::new([0; 16]),
                cbs,
                fences,
                marks: Default::default(),
                mark: None,
            };
            let b = g.buffer(SLOTS as u64 * 4, true)?;
            std::ptr::write_bytes(b.ptr, 0, SLOTS * 4);
            g.mark = Some(b);
            Ok(g)
        }
    }

    /// The memory types a buffer may take, best first. A discrete GPU stays with the best one (its kernels would crawl through
    /// system memory); an integrated one goes on to the next heap when the first is full.
    fn mem_types(&self, bits: u32, prefs: &[u32]) -> Vec<u32> {
        let ts = &self.mem.types[..self.mem.n_types as usize];
        let mut v: Vec<u32> = Vec::new();
        for &want in prefs {
            // flags above HOST_CACHED: lazily allocated, protected, vendors' own; none is for a plain buffer
            let ok = |i: &u32| bits & (1 << i) != 0 && ts[*i as usize].flags & want == want && ts[*i as usize].flags < 0x10;
            v.extend((0..ts.len() as u32).filter(ok));
        }
        let mut seen = 0u32;
        v.retain(|i| {
            let new = seen & (1 << i) == 0;
            seen |= 1 << i;
            new
        });
        v.truncate(if self.integrated { 32 } else { 1 });
        v
    }

    /// `size` bytes of the first memory type with room: (memory, heap).
    fn alloc(&self, types: &[u32], size: u64) -> Result<(Handle, usize), String> {
        let mut err = String::from("no memory type");
        let free = (size >= ASK_FREE).then(|| free_memory(self.mem2, self.pd, self.budget, &self.used.get()));
        for &ti in types {
            let heap = self.mem.types[ti as usize].heap as usize;
            let counted = self.integrated || self.mem.heaps[heap].flags & vk::HEAP_DEVICE_LOCAL != 0;
            if let Some(f) = free.filter(|f| counted && f[heap] < size) {
                err = format!("{} MB of device memory free, {} needed", f[heap] >> 20, size >> 20);
                continue;
            }
            let mai = vk::MemAllocInfo { s_type: vk::ST_MEMORY_ALLOCATE_INFO, next: null(), size, type_index: ti };
            let mut mem: Handle = 0;
            // SAFETY: a Vulkan call on this device; the structure outlives it
            match unsafe { (self.d.vkAllocateMemory)(self.dev, &mai, null(), &mut mem) } {
                vk::SUCCESS => return Ok((mem, heap)),
                r => err = format!("vkAllocateMemory {size} bytes: VkResult {r}"),
            }
        }
        Err(err)
    }

    /// A storage buffer of `size` bytes: host-visible and mapped (`host`), else device-local.
    pub fn buffer(&self, size: u64, host: bool) -> Result<Buf, String> {
        let size = size.max(16);
        // SAFETY: Vulkan calls on this device; the structures outlive the calls
        unsafe {
            let bci = vk::BufferCreateInfo {
                s_type: vk::ST_BUFFER_CREATE_INFO,
                next: null(),
                flags: 0,
                size,
                usage: vk::BUF_STORAGE | vk::BUF_TRANSFER_SRC | vk::BUF_TRANSFER_DST,
                sharing: 0,
                n_families: 0,
                families: null(),
            };
            let mut buf: Handle = 0;
            check((self.d.vkCreateBuffer)(self.dev, &bci, null(), &mut buf), "vkCreateBuffer")?;
            let mut req = vk::MemReq::default();
            (self.d.vkGetBufferMemoryRequirements)(self.dev, buf, &mut req);
            let hc = vk::MEM_HOST_VISIBLE | vk::MEM_HOST_COHERENT;
            let prefs: &[u32] = if host {
                if self.direct {
                    &[hc | vk::MEM_DEVICE_LOCAL, hc]
                } else {
                    &[hc | vk::MEM_HOST_CACHED, hc]
                }
            } else {
                &[vk::MEM_DEVICE_LOCAL, 0]
            };
            let (mem, heap) = match self.alloc(&self.mem_types(req.type_bits, prefs), req.size) {
                Ok(x) => x,
                Err(e) => {
                    (self.d.vkDestroyBuffer)(self.dev, buf, null());
                    return Err(e);
                }
            };
            check((self.d.vkBindBufferMemory)(self.dev, buf, mem, 0), "vkBindBufferMemory")?;
            let mut ptr: *mut c_void = null_mut();
            if host {
                check((self.d.vkMapMemory)(self.dev, mem, 0, vk::WHOLE, 0, &mut ptr), "vkMapMemory")?;
            }
            let mut used = self.used.get();
            used[heap] += size;
            self.used.set(used);
            Ok(Buf { buf, mem, heap, size, ptr: ptr as *mut u8 })
        }
    }

    pub fn free(&self, b: Buf) {
        let mut used = self.used.get();
        used[b.heap] = used[b.heap].saturating_sub(b.size);
        self.used.set(used);
        // SAFETY: no submitted work uses `b` (submits are waited for); freeing the memory unmaps it
        unsafe {
            (self.d.vkDestroyBuffer)(self.dev, b.buf, null());
            (self.d.vkFreeMemory)(self.dev, b.mem, null());
        }
    }

    /// A compute kernel: SPIR-V with entry `main`, `n_bind` storage buffers at bindings 0.., `push` bytes of push constants.
    pub fn kernel(&self, words: &[u32], n_bind: u32, push: u32) -> Result<Kernel, String> {
        // SAFETY: Vulkan calls on this device; the structures outlive the calls
        unsafe {
            let smci = vk::ShaderModuleCreateInfo { s_type: vk::ST_SHADER_MODULE_CREATE_INFO, next: null(), flags: 0, code_size: words.len() * 4, code: words.as_ptr() };
            let mut module: Handle = 0;
            check((self.d.vkCreateShaderModule)(self.dev, &smci, null(), &mut module), "vkCreateShaderModule")?;
            let binds: Vec<vk::SetLayoutBinding> = (0..n_bind)
                .map(|b| vk::SetLayoutBinding { binding: b, desc_type: vk::DESC_STORAGE_BUFFER, count: 1, stages: vk::STAGE_COMPUTE, samplers: null() })
                .collect();
            let slci = vk::SetLayoutCreateInfo { s_type: vk::ST_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, next: null(), flags: 0, n: n_bind, bindings: binds.as_ptr() };
            let mut sl: Handle = 0;
            check((self.d.vkCreateDescriptorSetLayout)(self.dev, &slci, null(), &mut sl), "vkCreateDescriptorSetLayout")?;
            let pr = vk::PushRange { stages: vk::STAGE_COMPUTE, offset: 0, size: push };
            let plci = vk::PipelineLayoutCreateInfo {
                s_type: vk::ST_PIPELINE_LAYOUT_CREATE_INFO,
                next: null(),
                flags: 0,
                n_sets: 1,
                sets: &sl,
                n_push: u32::from(push > 0),
                push: &pr,
            };
            let mut layout: Handle = 0;
            check((self.d.vkCreatePipelineLayout)(self.dev, &plci, null(), &mut layout), "vkCreatePipelineLayout")?;
            let cpci = vk::ComputePipelineCreateInfo {
                s_type: vk::ST_COMPUTE_PIPELINE_CREATE_INFO,
                next: null(),
                flags: 0,
                stage: vk::StageCreateInfo {
                    s_type: vk::ST_PIPELINE_SHADER_STAGE_CREATE_INFO,
                    next: null(),
                    flags: 0,
                    stage: vk::STAGE_COMPUTE,
                    module,
                    name: c"main".as_ptr(),
                    spec: null(),
                },
                layout,
                base: 0,
                base_index: -1,
            };
            let mut pipe: Handle = 0;
            check((self.d.vkCreateComputePipelines)(self.dev, 0, 1, &cpci, null(), &mut pipe), "vkCreateComputePipelines")?;
            let ps = vk::PoolSize { desc_type: vk::DESC_STORAGE_BUFFER, count: n_bind.max(1) * SLOTS as u32 };
            let dpci = vk::DescPoolCreateInfo { s_type: vk::ST_DESCRIPTOR_POOL_CREATE_INFO, next: null(), flags: 0, max_sets: SLOTS as u32, n_sizes: 1, sizes: &ps };
            let mut pool: Handle = 0;
            check((self.d.vkCreateDescriptorPool)(self.dev, &dpci, null(), &mut pool), "vkCreateDescriptorPool")?;
            let layouts = [sl; SLOTS];
            let dsai = vk::DescSetAllocInfo { s_type: vk::ST_DESCRIPTOR_SET_ALLOCATE_INFO, next: null(), pool, n: SLOTS as u32, layouts: layouts.as_ptr() };
            let mut sets: Vec<Handle> = vec![0; SLOTS];
            check((self.d.vkAllocateDescriptorSets)(self.dev, &dsai, sets.as_mut_ptr()), "vkAllocateDescriptorSets")?;
            Ok(Kernel { layout, pipe, sets, n_bind })
        }
    }

    /// Submit on `slot` (whose previous work is done): copy `up` (host -> device: source, destination, bytes, destination
    /// offset), run `k` over `groups` workgroups on `binds` if given, copy `down` (device -> host, bytes). `done` says when it has
    /// finished.
    #[allow(clippy::too_many_arguments)]
    pub fn submit(&self, slot: usize, k: Option<&Kernel>, binds: &[&Buf], push: &[u8], groups: u32, up: &[(&Buf, &Buf, u64, u64)], down: &[(&Buf, &Buf, u64)]) -> Result<(), String> {
        let barrier = |src: u32, dst: u32| vk::MemBarrier { s_type: vk::ST_MEMORY_BARRIER, next: null(), src, dst };
        let (d, cb) = (&self.d, self.cbs[slot]);
        let mark = self.mark.as_ref().ok_or("no buffer for marks")?;
        // SAFETY: Vulkan calls on this device; the slot's previous submit has finished (`done`), so its descriptor sets and
        // command buffer are free
        unsafe {
            if let Some(k) = k {
                if binds.len() as u32 != k.n_bind {
                    return Err(format!("{} buffers for a kernel of {}", binds.len(), k.n_bind));
                }
                let infos: Vec<vk::DescBufferInfo> = binds.iter().map(|b| vk::DescBufferInfo { buffer: b.buf, offset: 0, range: vk::WHOLE }).collect();
                let writes: Vec<vk::WriteDescSet> = infos
                    .iter()
                    .zip(0..)
                    .map(|(info, i)| vk::WriteDescSet {
                        s_type: vk::ST_WRITE_DESCRIPTOR_SET,
                        next: null(),
                        set: k.sets[slot],
                        binding: i,
                        element: 0,
                        count: 1,
                        desc_type: vk::DESC_STORAGE_BUFFER,
                        images: null(),
                        buffers: info,
                        views: null(),
                    })
                    .collect();
                (d.vkUpdateDescriptorSets)(self.dev, writes.len() as u32, writes.as_ptr(), 0, null());
            }
            check((d.vkResetCommandBuffer)(cb, 0), "vkResetCommandBuffer")?;
            let bi = vk::CmdBufBeginInfo { s_type: vk::ST_COMMAND_BUFFER_BEGIN_INFO, next: null(), flags: vk::CB_ONE_TIME, inherit: null() };
            check((d.vkBeginCommandBuffer)(cb, &bi), "vkBeginCommandBuffer")?;
            for (src, dst, n, at) in up.iter().filter(|x| x.2 > 0) {
                let r = vk::BufferCopy { src: 0, dst: *at, size: *n };
                (d.vkCmdCopyBuffer)(cb, src.buf, dst.buf, 1, &r);
            }
            if !up.is_empty() {
                let b = barrier(vk::ACC_TRANSFER_WRITE, vk::ACC_SHADER_READ | vk::ACC_SHADER_WRITE);
                (d.vkCmdPipelineBarrier)(cb, vk::PIPE_TRANSFER, vk::PIPE_COMPUTE, 0, 1, &b, 0, null(), 0, null());
            }
            if let Some(k) = k {
                (d.vkCmdBindPipeline)(cb, vk::BIND_COMPUTE, k.pipe);
                (d.vkCmdBindDescriptorSets)(cb, vk::BIND_COMPUTE, k.layout, 0, 1, &k.sets[slot], 0, null());
                if !push.is_empty() {
                    (d.vkCmdPushConstants)(cb, k.layout, vk::STAGE_COMPUTE, 0, push.len() as u32, push.as_ptr() as *const c_void);
                }
                (d.vkCmdDispatch)(cb, groups, 1, 1);
            }
            if !down.is_empty() {
                let b = barrier(vk::ACC_SHADER_WRITE, vk::ACC_TRANSFER_READ);
                (d.vkCmdPipelineBarrier)(cb, vk::PIPE_COMPUTE, vk::PIPE_TRANSFER, 0, 1, &b, 0, null(), 0, null());
                for (src, dst, n) in down.iter().filter(|x| x.2 > 0) {
                    let r = vk::BufferCopy { src: 0, dst: 0, size: *n };
                    (d.vkCmdCopyBuffer)(cb, src.buf, dst.buf, 1, &r);
                }
            }
            // the submit's number, written after all the rest (`done`)
            let no = self.marks[slot].get().wrapping_add(1);
            self.marks[slot].set(no);
            let b = barrier(vk::ACC_SHADER_WRITE | vk::ACC_TRANSFER_WRITE, vk::ACC_TRANSFER_WRITE);
            (d.vkCmdPipelineBarrier)(cb, vk::PIPE_COMPUTE | vk::PIPE_TRANSFER, vk::PIPE_TRANSFER, 0, 1, &b, 0, null(), 0, null());
            (d.vkCmdFillBuffer)(cb, mark.buf, slot as u64 * 4, 4, no);
            let b = barrier(vk::ACC_SHADER_WRITE | vk::ACC_TRANSFER_WRITE, vk::ACC_HOST_READ);
            (d.vkCmdPipelineBarrier)(cb, vk::PIPE_COMPUTE | vk::PIPE_TRANSFER, vk::PIPE_HOST, 0, 1, &b, 0, null(), 0, null());
            check((d.vkEndCommandBuffer)(cb), "vkEndCommandBuffer")?;
            let si = vk::SubmitInfo {
                s_type: vk::ST_SUBMIT_INFO,
                next: null(),
                n_wait: 0,
                wait: null(),
                wait_stages: null(),
                n_cb: 1,
                cbs: &cb,
                n_signal: 0,
                signal: null(),
            };
            check((d.vkQueueSubmit)(self.queue, 1, &si, self.fences[slot]), "vkQueueSubmit")
        }
    }

    /// Whether the slot's submit has finished (then its fence is reset for the next one). A driver that was reset (a submit past
    /// the system's watchdog) may signal the fence of the submit it killed, whose buffers then hold what they held before: only a
    /// submit that has written its mark has finished.
    pub fn done(&self, slot: usize) -> Result<bool, String> {
        // SAFETY: the slot's fence, signalled by its one submit
        unsafe {
            let r = (self.d.vkWaitForFences)(self.dev, 1, &self.fences[slot], 1, 0);
            if r == vk::TIMEOUT {
                return Ok(false);
            }
            check(r, "vkWaitForFences")?;
            check((self.d.vkResetFences)(self.dev, 1, &self.fences[slot]), "vkResetFences")?;
        }
        // SAFETY: a mapped word of the mark buffer; the device writes it before the fence is signalled
        let got = self.mark.as_ref().map(|b| unsafe { (b.ptr as *const u32).add(slot).read_volatile() });
        if got == Some(self.marks[slot].get()) { Ok(true) } else { Err("the driver was reset while a chunk was running".into()) }
    }

    /// Wait until one of `slots` (submitted) has finished, or `ns` nanoseconds.
    pub fn wait_any(&self, slots: &[usize], ns: u64) -> Result<(), String> {
        let f: Vec<Handle> = slots.iter().map(|&s| self.fences[s]).collect();
        // SAFETY: fences of submitted slots
        let r = unsafe { (self.d.vkWaitForFences)(self.dev, f.len() as u32, f.as_ptr(), 0, ns) };
        if r == vk::TIMEOUT {
            return Ok(());
        }
        check(r, "vkWaitForFences")
    }
}
