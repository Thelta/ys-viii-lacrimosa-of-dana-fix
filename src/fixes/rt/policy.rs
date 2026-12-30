/// Wine prefixes can put DXVK's d3d11.dll in the system directory.
/// The device's DXVK interop interface is only available after creation.
pub(crate) fn should_install_vulkan_hooks(enabled: bool, wine: bool, wrapped: bool) -> bool {
    enabled && (wine || wrapped)
}

#[cfg(test)]
mod tests {
    use super::should_install_vulkan_hooks;

    #[test]
    fn wine_allows_system_directory_d3d11_and_wrappers() {
        assert!(should_install_vulkan_hooks(true, true, false));
        assert!(should_install_vulkan_hooks(true, true, true));
    }

    #[test]
    fn native_windows_requires_a_d3d11_wrapper() {
        assert!(!should_install_vulkan_hooks(true, false, false));
        assert!(should_install_vulkan_hooks(true, false, true));
    }

    #[test]
    fn disabled_ray_tracing_always_skips_hooks() {
        for wine in [false, true] {
            for wrapped in [false, true] {
                assert!(!should_install_vulkan_hooks(false, wine, wrapped));
            }
        }
    }
}
