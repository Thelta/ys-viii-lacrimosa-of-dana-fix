//! The graphics adapter and the display mode.

use std::ffi::c_void;
use std::sync::OnceLock;

use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, IDXGIAdapter1, IDXGIFactory6,
};
use windows::core::{HRESULT, Interface};

use crate::utils::{ModuleInfo, SignatureHook, detour_at, find, hook_import, log, log_error, log_warn, read};

/// `D3D11CreateDevice`, with every pointer argument passed through untyped.
type CreateDeviceFn = unsafe extern "system" fn(
    *mut c_void,
    i32,
    *mut c_void,
    u32,
    *const c_void,
    u32,
    u32,
    *mut c_void,
    *mut c_void,
    *mut c_void,
) -> HRESULT;

static CREATE_DEVICE: OnceLock<CreateDeviceFn> = OnceLock::new();

/// `D3D_DRIVER_TYPE_UNKNOWN`, required with an explicit adapter.
const DRIVER_TYPE_UNKNOWN: i32 = 0;

/// The first adapter in high-performance order and its name, or why there is
/// none.
fn high_performance_adapter() -> Result<(IDXGIAdapter1, String), String> {
    let factory: IDXGIFactory6 = unsafe { CreateDXGIFactory1() }.map_err(|e| format!("no IDXGIFactory6: {e}"))?;
    let adapter: IDXGIAdapter1 = unsafe { factory.EnumAdapterByGpuPreference(0, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE) }
        .map_err(|e| format!("no adapter: {e}"))?;
    let desc = unsafe { adapter.GetDesc1() }.map_err(|e| format!("no adapter description: {e}"))?;
    let len = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
    let name = format!(
        "{} ({} MB dedicated)",
        String::from_utf16_lossy(&desc.Description[..len]),
        desc.DedicatedVideoMemory >> 20
    );
    if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
        return Err(format!("{name} is a software adapter"));
    }
    Ok((adapter, name))
}

/// Creates the device as [`create_device_on_preferred`] does, with the ray
/// tracing hooks around it.
#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn create_device(
    adapter: *mut c_void,
    driver_type: i32,
    software: *mut c_void,
    flags: u32,
    levels: *const c_void,
    num_levels: u32,
    sdk: u32,
    device: *mut c_void,
    level: *mut c_void,
    context: *mut c_void,
) -> HRESULT {
    let hr = unsafe {
        create_device_on_preferred(adapter, driver_type, software, flags, levels, num_levels, sdk, device, level, context)
    };
    super::diagnostics::log_graphics_modules("after D3D11CreateDevice");
    hr
}

/// Creates the device on the high-performance adapter when the caller names
/// none, else, or if that fails, makes the call unchanged. Logs a failure of
/// that call: the game exits after it without a message.
#[allow(clippy::too_many_arguments)]
unsafe fn create_device_on_preferred(
    adapter: *mut c_void,
    driver_type: i32,
    software: *mut c_void,
    flags: u32,
    levels: *const c_void,
    num_levels: u32,
    sdk: u32,
    device: *mut c_void,
    level: *mut c_void,
    context: *mut c_void,
) -> HRESULT {
    let original = CREATE_DEVICE.get().unwrap();
    // Adapter enumeration and failed attempts must not supply a Vulkan
    // device to the next call. A null output only probes feature support.
    let create = |adapter, driver_type, software| {
        let attempt = (!device.is_null()).then(super::rt::before_device_creation);
        let hr = unsafe { original(adapter, driver_type, software, flags, levels, num_levels, sdk, device, level, context) };
        if let Some(attempt) = attempt {
            if hr.is_ok() {
                super::rt::after_device_creation(attempt, unsafe { read::<*mut c_void>(device as usize) });
            }
        }
        hr
    };
    if adapter.is_null() {
        match high_performance_adapter() {
            Ok((gpu, name)) => {
                let hr = create(gpu.as_raw(), DRIVER_TYPE_UNKNOWN, software);
                if hr.is_ok() {
                    log(&format!("display (GPU): created the device on {name}"));
                    return hr;
                }
                log_warn(&format!("display (GPU): {name} failed ({:#010x}), using the default adapter", hr.0 as u32));
            }
            Err(why) => log_warn(&format!("display (GPU): {why}, using the default adapter")),
        }
    }
    let hr = create(adapter, driver_type, software);
    if hr.is_err() {
        log_error(&format!(
            "display (GPU): no D3D11 device ({:#010x}). Check the selected adapter, graphics driver, \
             and loaded graphics module paths in this log",
            hr.0 as u32
        ));
    }
    hr
}

/// Creates the D3D11 device on the high-performance GPU, so a laptop with
/// integrated and dedicated graphics renders on the dedicated one.
///
/// # How it was found
///
/// The graphics init `FUN_140023350` creates the device once, through the
/// import thunk `FUN_1404cc88c` (`JMP [D3D11.DLL!D3D11CreateDevice]`):
///
/// ```text
/// MOV  dword ptr [RSP+0x28],0x1        ; one feature level
/// XOR  R9D,R9D                         ; Flags = 0
/// XOR  R8D,R8D                         ; Software = NULL
/// LEA  EDX,[R13+0x1]                   ; DriverType = HARDWARE
/// MOV  dword ptr [RBP+0x40190],0xb000  ; the level: 11_0
/// XOR  ECX,ECX                         ; pAdapter = NULL
/// ...
/// CALL FUN_1404cc88c                   ; at 0x1400236a2
/// ```
///
/// With no adapter, D3D11 takes the first adapter in DXGI's default order,
/// which on a hybrid laptop is the integrated GPU unless a driver profile or
/// the Windows graphics setting for the exe says otherwise. The exe has no
/// export table, so it exports neither `NvOptimusEnablement` nor
/// `AmdPowerXpressRequestHighPerformance`, and it never enumerates adapters
/// for the device. The swap chain follows the device: `FUN_1400156d0` takes
/// its factory from the device (`IDXGIDevice::GetAdapter`, then
/// `GetParent(IDXGIFactory)`).
///
/// # Why it works
///
/// The imported slot is redirected, so only the game's own call is affected.
/// When it passes no adapter, the hook asks an `IDXGIFactory6` for adapter 0
/// in `DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE` order and creates the device on
/// it, with `D3D_DRIVER_TYPE_UNKNOWN` as D3D11 requires for an explicit
/// adapter. With one GPU that is the same adapter the default order gives.
/// `FUN_14002a820` reads the display-mode list from adapter 0 of its own
/// `CreateDXGIFactory` factory, in the default order, so on a hybrid laptop
/// the list comes from the integrated GPU that drives the panel. If there
/// is no `IDXGIFactory6` (Windows 10 before 1803), adapter 0 is a software
/// adapter, or creating the device on it fails, the hook makes the original
/// call unchanged. The log names the adapter it used, and says so if no
/// adapter gives a device, as with DXVK on a GPU without Vulkan 1.4.
///
/// Each adapter attempt with a device output opens its own Vulkan capture
/// scope in `rt::before_device_creation`. On success `rt::after_device_creation`
/// checks the DXVK device against that attempt's captured Vulkan handle.
/// Failed attempts discard the handle before trying another adapter.
pub fn prefer_high_performance_gpu(module: &ModuleInfo) -> bool {
    let hook = create_device as CreateDeviceFn;
    hook_import(module, "display (GPU)", "d3d11.dll", "D3D11CreateDevice", hook, &CREATE_DEVICE)
}

/// `FUN_1401b2d60(pc_system, mode, w, h, x, y, remember)`, the display-mode
/// apply.
type ApplyDisplayModeFn = unsafe extern "system" fn(usize, i32, i32, i32, i32, i32, u8);

static APPLY_DISPLAY_MODE: OnceLock<ApplyDisplayModeFn> = OnceLock::new();

/// The back-buffer render-target view, `[[R+0x1cf8]+8]` with R the renderer
/// at PC-system +0x0.
fn back_buffer_view(pc_system: usize) -> usize {
    unsafe { read::<usize>(read::<usize>(read::<usize>(pc_system) + 0x1cf8) + 8) }
}

/// Applies the display mode; if a fullscreen mode leaves no back buffer,
/// applies windowed mode at the same size instead.
unsafe extern "system" fn apply_display_mode(pc_system: usize, mode: i32, w: i32, h: i32, x: i32, y: i32, remember: u8) {
    let apply = APPLY_DISPLAY_MODE.get().unwrap();
    unsafe { apply(pc_system, mode, w, h, x, y, remember) };
    if mode == 0 || back_buffer_view(pc_system) != 0 {
        return;
    }
    log_error(&format!("display (windowed fallback): window mode {mode} at {w}x{h} left no back buffer, switching to windowed"));
    unsafe { apply(pc_system, 0, w, h, x, y, remember) };
    if back_buffer_view(pc_system) == 0 {
        log_error("display (windowed fallback): windowed mode left no back buffer either");
    }
}

/// Falls back to windowed mode when switching to exclusive fullscreen or
/// borderless leaves the swap chain without a back buffer, which would crash
/// the next frame and, because the failed mode is saved, every later start.
///
/// # How it was found
///
/// Every swap-chain resize goes through the display-mode apply
/// `FUN_1401b2d60` (startup, `WM_SIZE`, `WM_ACTIVATEAPP`,
/// `WM_EXITSIZEMOVE`, the options menu) into `FUN_14002a820`. After
/// `ResizeTarget` succeeds, that releases the back-buffer view (0x14002aa04)
/// and clears its pointer (0x14002aa0e), then rebuilds it only if
/// `ResizeBuffers` (0x14002aa53), `SetFullscreenState(mode == 1)` (0x14002aa70),
/// `GetBuffer` and `CreateRenderTargetView` all succeed. It reports no
/// failure, and the caller records the new mode at PC-system +0x44 anyway.
/// The Present command then reads the view with no null check:
///
/// ```text
/// MOV  RAX,[RBX+0x1cf8]
/// ...
/// MOV  RCX,[RAX+0x8]          ; back-buffer view, null after a failed resize
/// MOV  RAX,[RCX]              ; access violation at 0x1400187df
/// CALL [RAX+0x38]             ; GetResource
/// ```
///
/// `SetFullscreenState(TRUE)` fails, for example, with
/// `DXGI_ERROR_NOT_CURRENTLY_AVAILABLE` when the window is not in front at
/// that moment. The game writes the recorded mode to settings.ini as
/// `WindowMode` on `WM_CLOSE`, and `FUN_14002ade0` applies it at every start.
///
/// # Why it works
///
/// The detour runs the original, then reads the view. If a mode other than
/// windowed left it null, which is the path that crashes at the next
/// Present, it calls the original again with mode 0 and the same size and
/// position. The windowed branch leaves exclusive mode first when that is
/// the recorded mode (a resize at the client size with
/// `SetFullscreenState(FALSE)`), sets the windowed style, resizes at the
/// requested size and records mode 0, so the view is rebuilt and
/// settings.ini saves windowed. A successful switch, and any windowed
/// apply, runs unchanged. It applies at every aspect ratio, as the failure
/// does not depend on it.
pub fn fall_back_to_windowed(module: &ModuleInfo) -> bool {
    const APPLY_DISPLAY_MODE_SIG: &str =
        "40 55    53    57    41 55    41 56    41 57    48 8D 6C 24 ??    48 81 EC ?? ?? ?? ??    C6 41 60 01    8B FA";

    let tag = "display (windowed fallback)";
    let Some(entry) = find(module, &SignatureHook { tag, signature: APPLY_DISPLAY_MODE_SIG, offset: 0 }) else {
        return false;
    };
    let Some(original) = detour_at(module, tag, entry, apply_display_mode as *const u8) else {
        return false;
    };
    let _ = APPLY_DISPLAY_MODE.set(unsafe { std::mem::transmute::<usize, ApplyDisplayModeFn>(original) });
    true
}
