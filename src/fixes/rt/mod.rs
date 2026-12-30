//! Ray tracing on DXVK's Vulkan device, when the game runs on DXVK.
//!
//! The shaders in `shaders/` are embedded compiled. Each
//! `<name>.spv` is its `<name>.comp` built by glslang 16.7:
//! `glslang -V --target-env vulkan1.2 <name>.comp -o <name>.spv`, and
//! `point.comp`'s stages 0 to 6 are a file each besides:
//! `glslang -V --target-env vulkan1.2 -DSTAGE=<n> point.comp -o point<n>.spv`.
//! `water_put.vert` and `water_put.frag` are built the first way, into
//! `water_put_vert.spv` and `water_put_frag.spv`.
//! The `.glsl` files are only included by them. The build
//! compiles no shader, so a changed shader or include takes effect only
//! once the `.spv` of every shader it reaches is rebuilt; what the build
//! does compare is the constants both sides hold, read from the sources.

mod gpu;
mod policy;
mod selftest;
pub mod timing;
pub mod view;
mod vulkan;

#[cfg(feature = "autotest")]
pub use gpu::LIVE;

use std::ffi::c_void;
use std::sync::{Once, OnceLock};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

use ash::vk::{self, Handle};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::core::{IUnknown, IUnknown_Vtbl, Interface, interface, w};

use crate::utils::{ModuleInfo, SignatureHook, detour_at, find, log, log_error, log_warn, module_path};

/// DXVK's interface for running Vulkan work on the device behind a D3D11
/// device, with its methods in vtable order.
#[interface("e2ef5fa5-dc21-4af7-90c4-f67ef6a09323")]
unsafe trait IDXGIVkInteropDevice: IUnknown {
    fn get_vulkan_handles(&self, instance: *mut vk::Instance, physical_device: *mut vk::PhysicalDevice, device: *mut vk::Device);
    fn get_submission_queue(&self, queue: *mut vk::Queue, family: *mut u32);
    fn transition_surface_layout(&self, surface: *mut c_void, range: *const vk::ImageSubresourceRange, from: vk::ImageLayout, to: vk::ImageLayout);
    fn flush_rendering_commands(&self);
    fn lock_submission_queue(&self);
    fn release_submission_queue(&self);
}

/// DXVK's device as Vulkan handles, with its interop interface for queue
/// access.
pub struct Interop {
    this: IDXGIVkInteropDevice,
    pub instance: vk::Instance,
    pub physical_device: vk::PhysicalDevice,
    pub device: vk::Device,
    pub queue: vk::Queue,
    pub queue_family: u32,
}

// DXVK counts the interface's references atomically and takes its own locks
// in the methods; the layout and flush calls come from the thread that
// renders, as the game's own D3D11 calls do.
unsafe impl Send for Interop {}
unsafe impl Sync for Interop {}

impl Interop {
    /// ash's functions of DXVK's Vulkan instance.
    pub fn load_instance(&self) -> ash::Instance {
        let static_fn = ash::StaticFn { get_instance_proc_addr: vulkan::get_instance_proc_addr() };
        unsafe { ash::Instance::load(&static_fn, self.instance) }
    }

    /// Runs `f` with DXVK's submission queue to itself.
    pub fn with_queue<T>(&self, f: impl FnOnce() -> T) -> T {
        unsafe { self.this.lock_submission_queue() };
        let result = f();
        unsafe { self.this.release_submission_queue() };
        result
    }

    /// Submits DXVK's recorded D3D11 work, so Vulkan work submitted after it
    /// runs after it.
    fn flush(&self) {
        unsafe { self.this.flush_rendering_commands() };
    }

    /// Has DXVK end the pass it is recording and put every image, `image`
    /// included, in the layout it keeps it in between passes: a layout
    /// request for `image` that asks for no change.
    fn settle(&self, image: &Lent) {
        unsafe { self.this.transition_surface_layout(image.surface as *mut c_void, &image.range(), image.layout, image.layout) };
    }

    /// Records in `cmd` the move of each of `images`, all different, from
    /// the layout DXVK keeps it in to GENERAL, after every command before it
    /// on the queue; with `back`, the move back, after `cmd`'s own commands.
    /// Nothing is recorded for an image DXVK keeps in GENERAL.
    pub fn relayout(d: &ash::Device, cmd: vk::CommandBuffer, images: &[Lent], back: bool) {
        let general = vk::ImageLayout::GENERAL;
        let barriers: Vec<_> = images
            .iter()
            .filter(|image| image.layout != general)
            .map(|image| {
                let (old, new) = if back { (general, image.layout) } else { (image.layout, general) };
                vk::ImageMemoryBarrier::default()
                    .src_access_mask(vk::AccessFlags::MEMORY_WRITE)
                    .dst_access_mask(vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE)
                    .old_layout(old)
                    .new_layout(new)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .image(image.image)
                    .subresource_range(image.range())
            })
            .collect();
        if !barriers.is_empty() {
            let all = vk::PipelineStageFlags::ALL_COMMANDS;
            unsafe { d.cmd_pipeline_barrier(cmd, all, all, vk::DependencyFlags::empty(), &[], &[], &barriers) };
        }
    }

    /// Submits `cmd`, which uses `images` in GENERAL between its two
    /// [`Interop::relayout`]s of them, after DXVK's work so far and before
    /// its later work. Returns the submit's result and the CPU time of the
    /// flush and the submit.
    ///
    /// # How it was found
    ///
    /// DXVK 3.2.1's source. DXVK tracks the layout of every image and lists
    /// those not in their default one, the layout `GetVulkanImageInfo`
    /// reports. `TransitionSurfaceLayout` runs `DxvkContext::transformImage`,
    /// which first ends the current pass with `endCurrentPass(false)`, and
    /// that puts every listed image back in its default layout
    /// (`prepareShaderReadableImages`), the image an earlier call moved
    /// included. So of several images DXVK is asked to move to GENERAL, only
    /// the last one is there after the flush. The flush alone ends the pass
    /// as suspended (`endCurrentCommands`) and restores shared images only,
    /// so a bound render target stays in its attachment layout. With
    /// VK_KHR_unified_image_layouts every image's default layout is GENERAL
    /// and DXVK changes none.
    ///
    /// # Why it works
    ///
    /// One layout request before the flush, even for no change, leaves every
    /// image in its default layout at the end of DXVK's submission. `cmd`
    /// runs next on the queue: it moves the images it uses to GENERAL itself
    /// and back before it ends, so DXVK's next work finds each image in the
    /// layout DXVK tracks for it, and a failed submit leaves nothing to undo.
    pub fn submit_after_dxvk(&self, d: &ash::Device, cmd: vk::CommandBuffer, fence: vk::Fence, images: &[Lent]) -> (ash::prelude::VkResult<()>, Duration) {
        for image in images {
            self.settle(image);
        }
        let started = Instant::now();
        self.flush();
        let cmds = [cmd];
        let submitted = self.with_queue(|| unsafe { d.queue_submit(self.queue, &[vk::SubmitInfo::default().command_buffers(&cmds)], fence) });
        (submitted, started.elapsed())
    }
}

/// One of DXVK's images that a pass of ours uses in GENERAL: its
/// `IDXGIVkInteropSurface`, its Vulkan image, the aspects its format has, and
/// its default layout, the one DXVK keeps it in between its passes.
#[derive(Clone, Copy)]
pub struct Lent {
    pub surface: usize,
    pub image: vk::Image,
    pub aspects: vk::ImageAspectFlags,
    pub layout: vk::ImageLayout,
}

impl Lent {
    /// The part of the image the passes use: its first level and layer.
    fn range(&self) -> vk::ImageSubresourceRange {
        vk::ImageSubresourceRange::default().aspect_mask(self.aspects).level_count(1).layer_count(1)
    }
}

static INTEROP: OnceLock<Interop> = OnceLock::new();

/// Bound startup tests even on a stalled queue. On error the caller must
/// retain everything the submission can still access.
fn startup_wait(d: &ash::Device, fence: vk::Fence, what: &'static str) -> Result<(), String> {
    unsafe { d.wait_for_fences(&[fence], true, 5_000_000_000) }.map_err(|e| format!("{what} (5 s limit): {e:?}"))
}

/// For the test harness: the process's use and budget of the GPU's
/// device-local heaps in bytes, as VK_EXT_memory_budget reports them; none
/// without the Vulkan device or when the budget reads 0.
#[cfg(feature = "autotest")]
pub fn vram() -> Option<(u64, u64)> {
    let interop = INTEROP.get()?;
    let instance = interop.load_instance();
    let mut budget = vk::PhysicalDeviceMemoryBudgetPropertiesEXT::default();
    let mut properties = vk::PhysicalDeviceMemoryProperties2::default().push_next(&mut budget);
    unsafe { instance.get_physical_device_memory_properties2(interop.physical_device, &mut properties) };
    let heaps = properties.memory_properties;
    let local = (0..heaps.memory_heap_count as usize).filter(|&i| heaps.memory_heaps[i].flags.contains(vk::MemoryHeapFlags::DEVICE_LOCAL));
    let (used, total) = local.fold((0, 0), |(used, total), i| (used + budget.heap_usage[i], total + budget.heap_budget[i]));
    (total > 0).then_some((used, total))
}

/// Whether the d3d11.dll in use is not the system's, so a wrapper such as
/// DXVK is in place.
fn d3d11_is_wrapped() -> bool {
    let Ok(d3d11) = (unsafe { GetModuleHandleW(w!("d3d11.dll")) }) else { return false };
    let mut system = [0u16; 260];
    let system_len = unsafe { GetSystemDirectoryW(Some(&mut system)) } as usize;
    let path = module_path(d3d11).unwrap_or_default().to_lowercase();
    let system = String::from_utf16_lossy(&system[..system_len]).to_lowercase();
    !path.starts_with(&system)
}

/// Whether the config's `[ray_tracing]` traces anything; if not, DXVK's
/// device is created as DXVK asks.
static ENABLED: AtomicBool = AtomicBool::new(false);

/// Called from main with the config's `[ray_tracing]` switches, before the
/// device-creation hook goes in. Enables ray tracing on DXVK's device and
/// turns on each requested effect (sun shadows, water reflections,
/// point-light shadows) from the first frame it can run.
pub fn enable(shadows: bool, reflections: bool, points: bool) {
    ENABLED.store(true, Relaxed);
    view::switch_on(shadows, reflections, points);
    let on = |b: bool| if b { "on" } else { "off" };
    log(&format!(
        "rt: sun shadows {}, water reflections {}, point-light shadows {} ([ray_tracing] in the config)",
        on(shadows),
        on(reflections),
        on(points)
    ));
}

/// Install once, then scope Vulkan capture to one D3D11 adapter attempt.
pub fn before_device_creation() -> vulkan::DeviceCreation {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let enabled = ENABLED.load(Relaxed);
        let wine = enabled && super::diagnostics::wine_version().is_some();
        let wrapped = enabled && !wine && d3d11_is_wrapped();
        if policy::should_install_vulkan_hooks(enabled, wine, wrapped) {
            if wine {
                log("rt: detected Wine, installing Vulkan hooks");
            } else {
                log("rt: detected a d3d11.dll wrapper, installing Vulkan hooks");
            }
            vulkan::install();
        } else if !enabled {
            log("rt: skipping Vulkan hooks, all ray tracing effects are off");
        } else {
            log("rt: skipping Vulkan hooks, no d3d11.dll wrapper detected");
        }
    });
    vulkan::DeviceCreation::begin(ENABLED.load(Relaxed) && INTEROP.get().is_none())
}

/// Called by the device-creation hook with the new D3D11 device: when DXVK's
/// device has ray tracing, takes its Vulkan handles and tests resource
/// interop and ray queries before installing scene capture.
/// With ray tracing enabled and no such device (the system's d3d11.dll,
/// another wrapper, or a GPU without the extensions), logs once that the
/// game's own effects stay.
pub fn after_device_creation(attempt: vulkan::DeviceCreation, device: *mut c_void) {
    let candidate = attempt.finish();
    if device.is_null() || INTEROP.get().is_some() {
        return;
    }
    let Some(candidate) = candidate else {
        static WARNED: AtomicBool = AtomicBool::new(false);
        if ENABLED.load(Relaxed) && !WARNED.swap(true, Relaxed) {
            log_warn("rt: the D3D11 device is not DXVK's with ray tracing, so the game draws its own shadows and water");
        }
        return;
    };
    let Some(this) = unsafe { IUnknown::from_raw_borrowed(&device) }.and_then(|device| device.cast::<IDXGIVkInteropDevice>().ok()) else {
        log_error("rt: the D3D11 device has no DXVK interop interface, ray tracing off");
        return;
    };
    let mut interop = Interop {
        this,
        instance: vk::Instance::null(),
        physical_device: vk::PhysicalDevice::null(),
        device: vk::Device::null(),
        queue: vk::Queue::null(),
        queue_family: vk::QUEUE_FAMILY_IGNORED,
    };
    unsafe {
        interop.this.get_vulkan_handles(&mut interop.instance, &mut interop.physical_device, &mut interop.device);
        interop.this.get_submission_queue(&mut interop.queue, &mut interop.queue_family);
    }
    if interop.device.as_raw() != candidate {
        log_error(&format!("rt: DXVK device {:#x} differs from RT device {candidate:#x}, ray tracing off", interop.device.as_raw()));
        return;
    }
    if interop.instance.is_null() || interop.physical_device.is_null() || interop.device.is_null() || interop.queue.is_null() {
        return log_error("rt: DXVK returned a null Vulkan handle, ray tracing off");
    }
    let instance = interop.load_instance();
    let families = unsafe { instance.get_physical_device_queue_family_properties(interop.physical_device) };
    let required = vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE;
    if !families.get(interop.queue_family as usize).is_some_and(|family| family.queue_flags.contains(required)) {
        return log_error(&format!("rt: DXVK queue family {} unavailable or missing graphics/compute support, ray tracing off", interop.queue_family));
    }
    log(&format!("rt: DXVK device {:#x}, queue family {}", interop.device.as_raw(), interop.queue_family));
    // Claim the device before submitting either test. A timeout must keep
    // the device alive and prevent another attempt, even if capture stays off.
    if INTEROP.set(interop).is_err() {
        return;
    }
    let interop = INTEROP.get().unwrap();
    if let Err(e) = view::smoke::run(interop) {
        return log_error(&format!("rt: DXVK interop smoke test failed, ray tracing off: {e}"));
    }
    log("rt: DXVK interop smoke test passed");
    const AMD: u32 = 0x1002;
    let vendor = unsafe { instance.get_physical_device_properties(interop.physical_device) }.vendor_id;
    gpu::CORNERS_AT_CANDIDATE.store(vendor == AMD, Relaxed);
    // Two hits at distance 1, to within a driver's rounding of the
    // intersection, and two misses, for which the shader writes -1 itself.
    match selftest::run(interop) {
        Ok(t) if t[..2].iter().all(|t| (t - 1.0).abs() < 1e-3) && t[2..] == [-1.0, -1.0] => log(&format!("rt: self-test passed (hit distances {t:?})")),
        Ok(t) => return log_error(&format!("rt: self-test FAILED (hit distances {t:?}, expected [1, 1, -1, -1]), ray tracing off")),
        Err(e) => return log_error(&format!("rt: self-test failed, ray tracing off: {e}")),
    }
    if let Ok(exe) = unsafe { GetModuleHandleW(None) } {
        let module = ModuleInfo::new(exe);
        if !detour_hbao(&module) {
            return log_error("rt: the HBAO+ command is not detoured, ray tracing off -- see the lines above");
        }
        view::capture_scene(&module);
    }
}

type Command = unsafe extern "system" fn(usize, usize, usize, usize) -> usize;

/// `Cmd14_HBAO` past the detour; none when the detour did not go in.
static HBAO: OnceLock<Option<Command>> = OnceLock::new();

unsafe extern "system" fn hbao(renderer: usize, entry: usize, c: usize, d: usize) -> usize {
    // A command replayed while the install still runs waits for it to store the original.
    let original = HBAO.wait().expect("rt: detoured without an original");
    let command = || view::around_hbao(renderer, entry, || unsafe { original(renderer, entry, c, d) });
    #[cfg(feature = "dev-keys")]
    let command = || super::profile::time_hbao(command);
    command()
}

/// Detours the game's HBAO+ command, once, so every replayed command of type
/// 0x14 goes through [`view::around_hbao`]: the traced passes run there, and
/// the water markers are taken there. Returns whether the detour is in. No
/// other ray-tracing hook goes in without it.
///
/// # How it was found
///
/// `CmdCue_Execute` (0x14001dd70) replays the recorded commands on the main
/// thread and has the one call of `Cmd14_HBAO` (0x1400175e0,
/// `ys8.exe+0x175e0`), at 0x14001e5cf, for each command of type 0x14, with
/// the renderer in RCX and the command's entry in RDX. `Cmd14_HBAO` reads
/// the payload through `[RDX+8]` (0x1400175fa) and takes the payload's first
/// eight bytes as the depth view it hands to HBAO+ (`MOV RAX,[RBX]` at
/// 0x1400176d3), with the normals view, the target and the matrices up to
/// payload +0x9c after it. `Post_HbaoPlus` (0x140282720) records the command
/// once per 3D frame, after the main pass's draws and before the late
/// passes, so at replay the main pass is drawn and its depth and normals are
/// complete. The signature is the function's first four instructions and
/// matches once in `.text`; no branch lands inside them.
///
/// # Why it works
///
/// The water markers are commands of type 0x14 with a 16-byte payload that
/// starts with a non-canonical value; `Cmd14_HBAO` itself would hand that
/// value to HBAO+ as a view and read past the payload. With the detour in,
/// [`view::around_hbao`] takes each marker and never passes it on, and the
/// game's own command reaches `Cmd14_HBAO` only where HBAO+ is to run. The
/// hooks that record markers, capture the draws and stand in for the Ambient
/// Occlusion option are installed only after this returns true, so without
/// the detour the game records and runs what it does unmodified.
pub fn detour_hbao(module: &ModuleInfo) -> bool {
    const HBAO_SIG: &str = "48 89 5C 24 08 48 89 7C 24 10 55 48 8D AC 24 F0 FE FF FF";
    let tag = "rt (HBAO+ command)";
    HBAO.get_or_init(|| {
        let at = find(module, &SignatureHook { tag, signature: HBAO_SIG, offset: 0 })?;
        let original = detour_at(module, tag, at, hbao as *const u8)?;
        Some(unsafe { std::mem::transmute::<usize, Command>(original) })
    })
    .is_some()
}
