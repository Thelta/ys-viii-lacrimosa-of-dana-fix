//! Adds Vulkan's ray-tracing extensions to the device DXVK creates.

use std::cell::Cell;
use std::ffi::{CStr, c_char};
use std::sync::OnceLock;

use ash::vk::{self, Handle};
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleHandleExW, GetProcAddress, LoadLibraryW,
};
use windows::core::{PCSTR, PCWSTR, w};

use crate::utils::{ModuleInfo, detour_at, log, log_error, log_warn};

const EXTENSIONS: [&CStr; 4] = [
    ash::khr::acceleration_structure::NAME,
    ash::khr::ray_query::NAME,
    ash::khr::deferred_host_operations::NAME,
    ash::khr::ray_tracing_position_fetch::NAME,
];

static CREATE_DEVICE: OnceLock<vk::PFN_vkCreateDevice> = OnceLock::new();
static ENUMERATE_EXTENSIONS: OnceLock<vk::PFN_vkEnumerateDeviceExtensionProperties> = OnceLock::new();
static GET_FEATURES: OnceLock<vk::PFN_vkGetPhysicalDeviceFeatures2> = OnceLock::new();
static GET_INSTANCE_PROC_ADDR: OnceLock<vk::PFN_vkGetInstanceProcAddr> = OnceLock::new();

// DXVK creates the Vulkan device synchronously. None means outside a game
// call, Some(0) means waiting for its first successful RT creation.
thread_local! {
    static CANDIDATE: Cell<Option<u64>> = const { Cell::new(None) };
}

/// Restores the previous scope even when the adapter attempt fails. The
/// guard must stay on the thread that entered D3D11CreateDevice.
#[must_use]
pub struct DeviceCreation {
    previous: Option<u64>,
    _thread: std::marker::PhantomData<*mut ()>,
}

impl DeviceCreation {
    pub(super) fn begin(enabled: bool) -> Self {
        let previous = CANDIDATE.replace(enabled.then_some(0));
        Self { previous, _thread: std::marker::PhantomData }
    }

    pub(super) fn finish(self) -> Option<u64> {
        CANDIDATE.get().filter(|&handle| handle != 0)
    }
}

impl Drop for DeviceCreation {
    fn drop(&mut self) {
        CANDIDATE.set(self.previous);
    }
}

fn capturing() -> bool {
    CANDIDATE.get() == Some(0)
}

fn capture(handle: u64) {
    CANDIDATE.set(Some(handle));
}

#[cfg(test)]
mod scope_tests {
    use super::*;

    #[test]
    fn failed_adapter_does_not_claim_retry() {
        assert!(!capturing());
        let first = DeviceCreation::begin(true);
        assert!(capturing());
        capture(1);
        assert!(!capturing());
        drop(first);
        assert!(!capturing());

        let retry = DeviceCreation::begin(true);
        assert!(capturing());
        capture(2);
        assert_eq!(retry.finish(), Some(2));
        assert!(!capturing());
    }

    #[test]
    fn capture_is_thread_local_and_restores_outer_scope() {
        let outer = DeviceCreation::begin(true);
        std::thread::spawn(|| assert!(!capturing())).join().unwrap();
        let disabled = DeviceCreation::begin(false);
        assert!(!capturing());
        assert_eq!(disabled.finish(), None);
        assert!(capturing());
        assert_eq!(outer.finish(), None);
    }
}

pub fn get_instance_proc_addr() -> vk::PFN_vkGetInstanceProcAddr {
    *GET_INSTANCE_PROC_ADDR.get().unwrap()
}

/// The first extension ray tracing needs that `device` does not offer, or
/// `None` if it offers them all. A failed enumeration counts as none offered.
fn missing_extension(device: vk::PhysicalDevice) -> Option<&'static CStr> {
    let enumerate = ENUMERATE_EXTENSIONS.get().unwrap();
    let mut count = 0;
    let mut props = Vec::new();
    if unsafe { enumerate(device, std::ptr::null(), &mut count, std::ptr::null_mut()) } == vk::Result::SUCCESS {
        props = vec![vk::ExtensionProperties::default(); count as usize];
        if unsafe { enumerate(device, std::ptr::null(), &mut count, props.as_mut_ptr()) } != vk::Result::SUCCESS {
            props.clear();
        }
    }
    EXTENSIONS.into_iter().find(|want| !props.iter().any(|p| p.extension_name_as_c_str() == Ok(*want)))
}

fn missing_feature(device: vk::PhysicalDevice) -> Option<&'static str> {
    let mut addresses = vk::PhysicalDeviceBufferDeviceAddressFeatures::default();
    let mut acceleration = vk::PhysicalDeviceAccelerationStructureFeaturesKHR::default();
    let mut query = vk::PhysicalDeviceRayQueryFeaturesKHR::default();
    let mut fetch = vk::PhysicalDeviceRayTracingPositionFetchFeaturesKHR::default();
    let mut features = vk::PhysicalDeviceFeatures2::default()
        .push_next(&mut addresses)
        .push_next(&mut acceleration)
        .push_next(&mut query)
        .push_next(&mut fetch);
    unsafe { GET_FEATURES.get().unwrap()(device, &mut features) };
    [
        (features.features.shader_storage_image_extended_formats, "shaderStorageImageExtendedFormats"),
        (addresses.buffer_device_address, "bufferDeviceAddress"),
        (acceleration.acceleration_structure, "accelerationStructure"),
        (query.ray_query, "rayQuery"),
        (fetch.ray_tracing_position_fetch, "rayTracingPositionFetch"),
    ].into_iter().find_map(|(bit, name)| (bit != vk::TRUE).then_some(name))
}

/// Keep all copies alive through the synchronous create call. The input must
/// be a valid Vulkan device request, including its chain and extension names.
unsafe fn with_features<T>(
    base: &vk::DeviceCreateInfo,
    create: impl FnOnce(&vk::DeviceCreateInfo) -> T,
) -> Result<T, &'static str> {
    let mut extended = *base;
    let mut names: Vec<*const c_char> = Vec::new();
    for i in 0..base.enabled_extension_count as usize {
        let name = unsafe { *base.pp_enabled_extension_names.add(i) };
        if !names.iter().any(|&n| unsafe { CStr::from_ptr(n) == CStr::from_ptr(name) }) {
            names.push(name);
        }
    }
    for want in EXTENSIONS {
        if !names.iter().any(|&n| unsafe { CStr::from_ptr(n) } == want) {
            names.push(want.as_ptr());
        }
    }
    extended.enabled_extension_count = names.len() as u32;
    extended.pp_enabled_extension_names = names.as_ptr();

    let (mut core2, mut addresses, mut acceleration, mut query, mut fetch) = (false, false, false, false, false);
    let (mut seen11, mut seen13) = (false, false);
    let mut chain = Vec::new();
    let mut next = base.p_next.cast::<vk::BaseInStructure>();
    while let Some(node) = unsafe { next.as_ref() } {
        chain.push(next);
        next = node.p_next;
    }

    // Walk backwards so we only need copies up to the last changed bit.
    // Vulkan doesn't encode node sizes. We can share an opaque suffix, but
    // cannot safely copy an unknown predecessor to redirect its pNext.
    let (mut f2, mut v11, mut v12, mut v13, mut bda, mut accel, mut ray, mut pos);
    extended.p_next = std::ptr::null();
    for ptr in chain.into_iter().rev() {
        let node = unsafe { &*ptr };
        let unchanged = extended.p_next == node.p_next.cast();
        macro_rules! copy_node {
            ($slot:ident, $ty:ty, $seen:ident $(, $($field:ident).+)?) => {{
                let source = unsafe { &*ptr.cast::<$ty>() };
                if std::mem::replace(&mut $seen, true) {
                    return Err("duplicate Vulkan feature structures");
                }
                let needs_copy = !unchanged $(|| source.$($field).+ != vk::TRUE)?;
                if needs_copy {
                    $slot = *source;
                    $($slot.$($field).+ = vk::TRUE;)?
                    $slot.p_next = extended.p_next.cast_mut();
                    extended.p_next = std::ptr::from_ref(&$slot).cast();
                } else {
                    extended.p_next = ptr.cast();
                }
            }};
        }
        use vk::StructureType as S;
        match node.s_type {
            S::PHYSICAL_DEVICE_FEATURES_2 => copy_node!(f2, vk::PhysicalDeviceFeatures2, core2, features.shader_storage_image_extended_formats),
            S::PHYSICAL_DEVICE_VULKAN_1_1_FEATURES => copy_node!(v11, vk::PhysicalDeviceVulkan11Features, seen11),
            S::PHYSICAL_DEVICE_VULKAN_1_2_FEATURES => copy_node!(v12, vk::PhysicalDeviceVulkan12Features, addresses, buffer_device_address),
            S::PHYSICAL_DEVICE_VULKAN_1_3_FEATURES => copy_node!(v13, vk::PhysicalDeviceVulkan13Features, seen13),
            S::PHYSICAL_DEVICE_BUFFER_DEVICE_ADDRESS_FEATURES => copy_node!(bda, vk::PhysicalDeviceBufferDeviceAddressFeatures, addresses, buffer_device_address),
            S::PHYSICAL_DEVICE_ACCELERATION_STRUCTURE_FEATURES_KHR => copy_node!(accel, vk::PhysicalDeviceAccelerationStructureFeaturesKHR, acceleration, acceleration_structure),
            S::PHYSICAL_DEVICE_RAY_QUERY_FEATURES_KHR => copy_node!(ray, vk::PhysicalDeviceRayQueryFeaturesKHR, query, ray_query),
            S::PHYSICAL_DEVICE_RAY_TRACING_POSITION_FETCH_FEATURES_KHR => copy_node!(pos, vk::PhysicalDeviceRayTracingPositionFetchFeaturesKHR, fetch, ray_tracing_position_fetch),
            S::PHYSICAL_DEVICE_BUFFER_DEVICE_ADDRESS_FEATURES_EXT => return Err("incompatible EXT buffer device addresses"),
            _ if unchanged => extended.p_next = ptr.cast(),
            _ => return Err("cannot copy an unknown pNext structure before a disabled feature"),
        }
    }
    let mut core;
    if !core2 {
        core = unsafe { base.p_enabled_features.as_ref() }.copied().unwrap_or_default();
        core.shader_storage_image_extended_formats = vk::TRUE;
        extended.p_enabled_features = &core;
    } else if !base.p_enabled_features.is_null() {
        return Err("both pEnabledFeatures and Features2 supplied");
    }
    if !addresses {
        bda = vk::PhysicalDeviceBufferDeviceAddressFeatures::default().buffer_device_address(true);
        extended = extended.push_next(&mut bda);
    }
    if !acceleration {
        accel = vk::PhysicalDeviceAccelerationStructureFeaturesKHR::default().acceleration_structure(true);
        extended = extended.push_next(&mut accel);
    }
    if !query {
        ray = vk::PhysicalDeviceRayQueryFeaturesKHR::default().ray_query(true);
        extended = extended.push_next(&mut ray);
    }
    if !fetch {
        pos = vk::PhysicalDeviceRayTracingPositionFetchFeaturesKHR::default().ray_tracing_position_fetch(true);
        extended = extended.push_next(&mut pos);
    }
    Ok(create(&extended))
}

/// The flag records whether the returned device actually has our features.
unsafe fn create_with_fallback(
    base: &vk::DeviceCreateInfo,
    mut create: impl FnMut(&vk::DeviceCreateInfo) -> vk::Result,
) -> (vk::Result, bool) {
    match unsafe { with_features(base, &mut create) } {
        Ok(vk::Result::SUCCESS) => return (vk::Result::SUCCESS, true),
        Ok(result) => log_warn(&format!("rt: Vulkan creation with ray tracing failed ({result:?}), retrying DXVK's request")),
        Err(why) => log_warn(&format!("rt: creating the Vulkan device without ray tracing: {why}")),
    }
    (create(base), false)
}

unsafe extern "system" fn create_device(
    physical_device: vk::PhysicalDevice,
    info: *const vk::DeviceCreateInfo<'_>,
    allocator: *const vk::AllocationCallbacks<'_>,
    device: *mut vk::Device,
) -> vk::Result {
    let original = CREATE_DEVICE.wait();
    if !capturing() {
        return unsafe { original(physical_device, info, allocator, device) };
    }
    let base = unsafe { &*info };
    let without = if let Some(missing) = missing_extension(physical_device) {
        Some(format!("the GPU's Vulkan driver lacks {}", missing.to_string_lossy()))
    } else {
        missing_feature(physical_device).map(|bit| format!("the GPU lacks {bit}"))
    };
    if let Some(why) = without {
        log_warn(&format!("rt: creating the Vulkan device without ray tracing: {why}"));
        return unsafe { original(physical_device, info, allocator, device) };
    }
    let (result, enabled) = unsafe {
        create_with_fallback(base, |request| original(physical_device, request, allocator, device))
    };
    if enabled {
        let handle = unsafe { *device }.as_raw();
        capture(handle);
        log(&format!("rt: Vulkan device {handle:#x} created with acceleration structures and ray queries"));
    }
    result
}

fn export<T>(module: windows::Win32::Foundation::HMODULE, name: &CStr) -> Option<T> {
    let f = unsafe { GetProcAddress(module, PCSTR(name.as_ptr() as *const u8)) }?;
    Some(unsafe { std::mem::transmute_copy::<unsafe extern "system" fn() -> isize, T>(&f) })
}

/// Adds the ray-tracing extensions to the Vulkan device DXVK creates.
///
/// # How it was found
///
/// DXVK (3.2.1) loads `vulkan-1.dll`, takes `vkGetInstanceProcAddr` from its
/// exports and asks it for `vkCreateDevice`. The Khronos loader answers that
/// name with its own exported entry point, so a detour on the export sees
/// DXVK's call whenever DXVK looked it up. DXVK enables no ray-tracing
/// extension (its log lists the enabled ones) and enables buffer device
/// addresses for its descriptor buffers.
///
/// # Why it works
///
/// Query all required features before extending DXVK's request. The shadow
/// passes use r8 and rg32ui storage images, requiring extended formats.
/// Keep the original request available for a retry if creation fails.
pub fn install() {
    let Ok(vulkan) = (unsafe { LoadLibraryW(w!("vulkan-1.dll")) }) else {
        log_warn("rt: no vulkan-1.dll, ray tracing off");
        return;
    };
    let (Some(gipa), Some(enumerate), Some(features), Some(create)) = (
        export::<vk::PFN_vkGetInstanceProcAddr>(vulkan, c"vkGetInstanceProcAddr"),
        export::<vk::PFN_vkEnumerateDeviceExtensionProperties>(vulkan, c"vkEnumerateDeviceExtensionProperties"),
        export::<vk::PFN_vkGetPhysicalDeviceFeatures2>(vulkan, c"vkGetPhysicalDeviceFeatures2"),
        export::<usize>(vulkan, c"vkCreateDevice"),
    ) else {
        log_error("rt: vulkan-1.dll lacks an expected export, ray tracing off");
        return;
    };
    let _ = GET_INSTANCE_PROC_ADDR.set(gipa);
    let _ = ENUMERATE_EXTENSIONS.set(enumerate);
    let _ = GET_FEATURES.set(features);
    // Wine can forward vulkan-1's export into winevulkan.dll. Log the RVA
    // against the DLL containing the code while detouring the same address.
    let flags = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
    let mut owner = vulkan;
    if unsafe { GetModuleHandleExW(flags, PCWSTR(create as *const u16), &mut owner) }.is_err() {
        owner = vulkan;
    }
    let module = ModuleInfo::new(owner);
    let Some(original) = detour_at(&module, "rt (vkCreateDevice)", create, create_device as *const u8) else { return };
    let _ = CREATE_DEVICE.set(unsafe { std::mem::transmute::<usize, vk::PFN_vkCreateDevice>(original) });
}

#[cfg(test)]
mod feature_tests {
    use super::*;

    #[test]
    fn failed_creation_retries_original_core_features_and_names() {
        let names = [c"VK_KHR_ray_query".as_ptr(), EXTENSIONS[1].as_ptr(), c"VK_other".as_ptr()];
        let core = vk::PhysicalDeviceFeatures::default().geometry_shader(true);
        let base = vk::DeviceCreateInfo::default().enabled_features(&core).enabled_extension_names(&names);
        let mut calls = 0;
        let (result, enabled) = unsafe {
            create_with_fallback(&base, |info| {
                calls += 1;
                if calls == 1 {
                    assert_eq!(info.enabled_extension_count, 5);
                    assert_eq!((*info.p_enabled_features).geometry_shader, vk::TRUE);
                    assert_eq!((*info.p_enabled_features).shader_storage_image_extended_formats, vk::TRUE);
                    return vk::Result::ERROR_FEATURE_NOT_PRESENT;
                }
                assert!(std::ptr::eq(info, &base));
                assert!(info.p_next.is_null());
                assert_eq!(info.pp_enabled_extension_names, names.as_ptr());
                assert_eq!((*info.p_enabled_features).shader_storage_image_extended_formats, vk::FALSE);
                vk::Result::SUCCESS
            })
        };
        assert_eq!(calls, 2);
        assert!(result == vk::Result::SUCCESS && !enabled);
    }

    #[test]
    fn features2_and_existing_nodes_are_copied_once() {
        let mut core = vk::PhysicalDeviceFeatures2::default();
        let mut v12 = vk::PhysicalDeviceVulkan12Features::default().timeline_semaphore(true);
        let mut query = vk::PhysicalDeviceRayQueryFeaturesKHR::default();
        let base = vk::DeviceCreateInfo::default().push_next(&mut query).push_next(&mut v12).push_next(&mut core);
        unsafe {
            with_features(&base, |info| {
                assert!(info.p_enabled_features.is_null());
                assert_eq!(info.enabled_extension_count, EXTENSIONS.len() as u32);
                let mut types = Vec::new();
                let mut next = info.p_next.cast::<vk::BaseInStructure>();
                while let Some(node) = next.as_ref() {
                    use vk::StructureType as S;
                    assert!(!types.contains(&node.s_type));
                    types.push(node.s_type);
                    match node.s_type {
                        S::PHYSICAL_DEVICE_FEATURES_2 => assert_eq!((*next.cast::<vk::PhysicalDeviceFeatures2>()).features.shader_storage_image_extended_formats, vk::TRUE),
                        S::PHYSICAL_DEVICE_VULKAN_1_2_FEATURES => {
                            let features = &*next.cast::<vk::PhysicalDeviceVulkan12Features>();
                            assert_eq!(features.timeline_semaphore, vk::TRUE);
                            assert_eq!(features.buffer_device_address, vk::TRUE);
                        }
                        S::PHYSICAL_DEVICE_RAY_QUERY_FEATURES_KHR => assert_eq!((*next.cast::<vk::PhysicalDeviceRayQueryFeaturesKHR>()).ray_query, vk::TRUE),
                        S::PHYSICAL_DEVICE_ACCELERATION_STRUCTURE_FEATURES_KHR | S::PHYSICAL_DEVICE_RAY_TRACING_POSITION_FETCH_FEATURES_KHR => {}
                        _ => panic!("unexpected feature structure"),
                    }
                    next = node.p_next;
                }
                assert_eq!(types.len(), 5);
            }).unwrap();
        }
        assert_eq!(core.features.shader_storage_image_extended_formats, vk::FALSE);
        assert_eq!(v12.buffer_device_address, vk::FALSE);
        assert_eq!(query.ray_query, vk::FALSE);
    }

    #[test]
    fn unknown_prefix_before_disabled_feature_passes_through() {
        let mut bda = vk::PhysicalDeviceBufferDeviceAddressFeatures::default();
        let mut prefix = vk::PhysicalDeviceDynamicRenderingFeatures::default();
        let base = vk::DeviceCreateInfo::default().push_next(&mut bda).push_next(&mut prefix);
        let (result, enabled) = unsafe {
            create_with_fallback(&base, |info| {
                assert!(std::ptr::eq(info, &base));
                vk::Result::ERROR_INITIALIZATION_FAILED
            })
        };
        assert!(result == vk::Result::ERROR_INITIALIZATION_FAILED && !enabled);
        assert_eq!(bda.buffer_device_address, vk::FALSE);
    }
}
