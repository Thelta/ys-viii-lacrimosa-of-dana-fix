mod config;
mod fixes;
mod utils;

use std::ffi::c_void;
use std::panic::catch_unwind;
use std::path::PathBuf;

use utils::{ModuleInfo, init_log_file, log, log_error};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::LibraryLoader::GetModuleHandleA;
use windows::Win32::System::SystemServices::DLL_PROCESS_ATTACH;

/// The file `name` beside this DLL, or in the working directory if this
/// DLL's own directory cannot be resolved.
fn beside_dll(this_module: HMODULE, name: &str) -> PathBuf {
    config::module_dir(this_module).map_or_else(|| name.into(), |dir| dir.join(name))
}

/// Opens the log next to this DLL and records what is being patched.
fn log_open(this_module: HMODULE, module: &ModuleInfo) {
    init_log_file(beside_dll(this_module, "ys_viii_lacrimosa_of_dana_fix.log"));

    // The features name a test build left installed, whose keys and save guard are live.
    let features = [
        ("dev-keys", cfg!(feature = "dev-keys")),
        ("autotest", cfg!(feature = "autotest")),
        ("quickboot", cfg!(feature = "quickboot")),
    ];
    let build: Vec<&str> = std::iter::once(if cfg!(debug_assertions) { "debug" } else { "release" })
        .chain(features.into_iter().filter_map(|(name, on)| on.then_some(name)))
        .collect();
    log("-------------------------------------");
    log(&format!("Version: {}-{} ({})", env!("CARGO_PKG_VERSION"), env!("GIT_HASH"), build.join(", ")));
    log(&format!("Rustc: {}", env!("RUSTC_VERSION")));
    fixes::diagnostics::log_runtime();
    fixes::diagnostics::log_graphics_modules("startup");
    log(&format!("Module Name: {}", module.name));
    log(&format!("Module Path: {}", module.path));
    log(&format!("Module Addr: {:#x}", module.address.0 as usize));
    log(&format!("File Size: {:#x} ({} bytes)", module.size, module.size));
    log("-------------------------------------");
}

/// Logs whether `fix` applied, and returns `applied`.
fn report(fix: &str, applied: bool) -> bool {
    if applied {
        log(&format!("main: {fix} applied"));
    } else {
        log_error(&format!("main: {fix} not applied -- see the lines above"));
    }
    applied
}

/// The fit rect `(x, y, w, h)` for an output wider than 16:9, with the same
/// arithmetic as `FUN_1401b3690`: full height, `w = (int)(h / 0.5625)`,
/// centred with integer division.
fn hud_region(w: i32, h: i32) -> (i32, i32, i32, i32) {
    let region_w = (h as f32 / 0.5625) as i32;
    ((w - region_w) / 2, 0, region_w, h)
}

/// Applies every fix, synchronously, from `DllMain`.
///
/// The settings parse, the render-size clamp and the first fit-rect
/// computation all run once during startup, and Ultimate ASI Loader maps the
/// plugin before the game reaches them (the settings hook fires at startup), so
/// patching here guarantees they are in place. Nothing here is unsafe under
/// the loader lock: no `LoadLibrary`, no waiting on other threads; only file
/// I/O, a display-mode query, pattern scans, byte patches, hook installs
/// and, in an autotest build, thread starts.
///
/// A panic while the fixes are applied is caught and logged, and the fixes
/// after it are skipped. A panic inside a hook at run time ends the process,
/// because Rust cannot unwind out of the `extern` functions the hooks run
/// in; the panic hook logs it first and writes a minidump beside the log
/// ([`fixes::diagnostics::dump_panic`]).
fn main(this_module: HMODULE) {
    // Route a panic's message and location to the log file rather than letting it vanish.
    std::panic::set_hook(Box::new(|info| log_error(&format!("panic: {info}"))));

    let result = catch_unwind(|| {
        let handle = unsafe { GetModuleHandleA(None) }.expect("failed to get module handle");
        let module = ModuleInfo::new(handle);
        log_open(this_module, &module);

        #[cfg(feature = "autotest")]
        if fixes::autotest::refuse_outside_harness() {
            log_error("main: nothing applied, the process ends when the message box is closed");
            return;
        }
        // An autotest build without its save guard must not reach the game's autosave.
        #[cfg(feature = "autotest")]
        if !fixes::autotest::install(&module) {
            log_error("main: autotest not applied, ending the process -- see the lines above");
            use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
            let _ = unsafe { TerminateProcess(GetCurrentProcess(), 1) };
        }

        let config = config::load(this_module);
        if !config.super_enable {
            log("main: super_enable is false in the config, mod not applied");
            return;
        }
        let Some((w, h)) = config::resolve_resolution(&config) else {
            log_error("main: no resolution to work with, the remaining fixes are not applied");
            return;
        };
        report("resolution", fixes::resolution::force_resolution(&module, w, h));
        report("resolution (render size cap)", fixes::resolution::cap_render_size(&module));
        report("resolution (window position)", fixes::resolution::restore_window_position(&module));
        let rt = &config.ray_tracing;
        if rt.sun_shadows || rt.water_reflections || rt.point_light_shadows {
            fixes::rt::enable(rt.sun_shadows, rt.water_reflections, rt.point_light_shadows);
        }
        report("display (GPU)", fixes::display::prefer_high_performance_gpu(&module));
        report("display (windowed fallback)", fixes::display::fall_back_to_windowed(&module));
        report("prompts", fixes::prompts::match_controller(&module));
        report("shadows (blobs)", fixes::shadows::remove_blob_shadows(&module));
        report("characters (near fade)", fixes::characters::keep_near_characters(&module));
        if config.field_of_view.degrees != 75.0 {
            report("scene (field of view)", fixes::scene::set_field_of_view(&module, config.field_of_view.degrees));
        }
        report("grass shadows", fixes::grass_shadows::cast_grass_shadows(&module));
        if config.reactive_grass.enable {
            report("grass sway", fixes::grass_sway::react(&module));
        }
        if config.run_in_background.enable || cfg!(feature = "autotest") {
            report("window (background pause)", fixes::window::keep_running_unfocused(&module));
        }
        report("window (background input)", fixes::window::ignore_input_unfocused(&module));
        report("fixed step", fixes::fixed_step::install(&module, config.decoupled_rendering.enable, config.decoupled_rendering.cap));
        // Quick start's per-frame step runs from the fixed step's limiter hook; without it nothing is skipped.
        if config.quick_start.enable || cfg!(feature = "quickboot") {
            report("quick start", fixes::fixed_step::frame_hook_in() && fixes::quickboot::install(&module));
        }
        report("window (debug keys)", fixes::window::ignore_debug_keys(&module));
        report("pad (rumble strength)", fixes::pad::fix_rumble_strength(&module));
        report("pad (trigger threshold)", fixes::pad::apply_trigger_threshold(&module));
        report("pad (partner dead zone)", fixes::pad::match_partner_dead_zone(&module));
        report("pad (partner background input)", fixes::pad::ignore_partner_unfocused(&module));
        report("pad (empty slots)", fixes::pad::skip_empty_slots(&module));
        report("pad (gamepads first)", fixes::pad::open_gamepads_first(&module));
        report("input (mouse binds)", fixes::input::hold_mouse_binds(&module));
        report("input (held buttons)", fixes::input::keep_held_buttons_held(&module));
        report("combat (re-hit eviction)", fixes::combat::evict_oldest_rehit(&module));
        report("ai (flee heading)", fixes::ai::flee_straight_away(&module));
        report("combat (Earth Orb curses)", fixes::combat::orb_blocks_curses(&module));
        report("fishing (prompt time)", fixes::fishing::hold_prompts(&module));
        report("events (pending map entry)", fixes::events::reset_entry_on_load(&module));
        report("loading (thread stop)", fixes::loading::wait_for_loading_thread(&module));
        if config.fast_loading.enable {
            report("loading (tips)", fixes::loading::skip_tips(&module));
            report("loading (minimum time)", fixes::loading::drop_minimum_time(&module));
        }
        report("events (queue overflow)", fixes::events::refuse_full_queue(&module));
        report("active voice (pause)", fixes::active_voice::resume_after_pause(&module));
        report("diagnostics (engine log)", fixes::diagnostics::log_engine_messages(&module));
        report("diagnostics (crash dumps)", fixes::diagnostics::write_full_crash_dumps(&module));
        report("settings (written with the system save)", fixes::settings::save_with_system_save(&module));
        report("settings (beside the exe)", fixes::settings::keep_beside_exe(&module));
        report("heap (arena fill)", fixes::heap::skip_arena_zero_fill(&module));
        #[cfg(feature = "dev-keys")]
        report("profile", fixes::profile::install(&module));
        report("gpu (shadow depth only, minimap)", fixes::gpu::install(&module));
        report("occlusion (late queries)", fixes::occlusion::read_late(&module));
        report("ssao (render size)", fixes::ssao::match_render_size(&module));
        report("swap chain (flip model)", fixes::swap_chain::use_flip_model(&module));

        // At 16:9 and narrower the game's own layout is already right, the world map's aspect aside.
        let (w, h) = (w as i32, h as i32);
        if w * 9 <= h * 16 {
            if w * 9 < h * 16 {
                report("menus (world map proportions)", fixes::warp_menu::keep_proportions(&module));
            }
            log(&format!("main: {w}x{h} is not wider than 16:9, the widescreen fixes are not needed"));
            return;
        }
        let aspect = w as f32 / h as f32;
        let region = hud_region(w, h);

        report("menus (journal page turn)", fixes::menus::fix_journal_page_turn(&module, h));

        // The 3D goes wide only once all it relies on is in place, each part
        // only after the ones before it: the map fog held at 16:9, since a
        // wide camera overruns the fog's vertex buffer, then the composite
        // across the whole screen, after the hook that holds the 2D pass in
        // the fit rect (or, with the HUD stretched, the fit rect spanning the
        // screen), and last the render size and the camera aspect, byte
        // patches that are found before the composite goes in and written
        // after it. A miss leaves the vanilla 16:9 image.
        let fog = report("hud (map fog)", fixes::hud::fix_map_fog_extent(&module));
        let render_size = fixes::scene::unclamp_render_size(&module);
        let camera_aspect = fixes::scene::fix_camera_aspect(&module, aspect);
        let composite = fog
            && render_size.is_some()
            && camera_aspect.is_some()
            && if config.hud.enable {
                fixes::commands::init(&module)
                    && report("hud (viewport)", fixes::hud::fix_hud_viewport(&module, region))
                    && report("scene (viewport)", fixes::scene::fix_scene_viewport(&module, w, h))
            } else {
                log("main: hud.enable is false in the config, the HUD is stretched across the screen");
                report("hud (fit rect)", fixes::hud::fill_fit_rect(&module, h as f32 / w as f32))
            };
        let (true, Some(unclamp_render_size), Some(fix_camera_aspect)) = (composite, render_size, camera_aspect) else {
            log_error("main: the 3D stays 16:9, the widescreen fixes are not applied -- see the lines above");
            return;
        };
        unclamp_render_size();
        fix_camera_aspect();
        report("scene (haze height)", fixes::scene::fix_haze_height(&module));

        if !config.hud.enable {
            report("scene (title aspect)", fixes::scene::fix_title_aspect(&module, aspect));
            return;
        }
        report("scene (screen copy)", fixes::scene::fix_screen_copy_uv(&module, w, h));
        report("scene (title)", fixes::scene::fix_title_scene(&module, aspect, w, h, region));
        if report("hud (world-anchored UI)", fixes::hud::fix_world_anchored_ui(&module, region)) {
            report("hud (side areas)", fixes::hud::show_world_ui_in_side_areas(&module, w, h, region));
        }
        report("hud (fishing speed lines)", fixes::hud::widen_fishing_speed_lines(&module, w, h, region));
        report("menus (wide world map)", fixes::warp_menu::widen(&module, w, h));
        report("cutscenes (subtitle band)", fixes::cutscenes::stretch_subtitle_band(&module, w, h, region));
        report("cutscenes (pause tint)", fixes::cutscenes::stretch_pause_tint(&module, w, h, region));
        report("scene (screen captures)", fixes::scene::capture_full_screen(&module, w, h));
        report("scene (full-screen map)", fixes::scene::fix_full_map(&module, w, h, region));
        report("cutscenes (crossfade)", fixes::cutscenes::widen_crossfade(&module, w, h, region));
        report("cutscenes (fades)", fixes::cutscenes::stretch_fades(&module, w, h, region));
        report("cutscenes (pause screen)", fixes::cutscenes::stretch_pause_screen(&module, w, h, region));
        report("cutscenes (picture dim)", fixes::cutscenes::stretch_picture_dim(&module, w, h, region));
        report("cutscenes (fall fade)", fixes::cutscenes::stretch_fall_fade(&module, w, h, region));
        report("cutscenes (fast-forward band)", fixes::cutscenes::stretch_fast_forward_band(&module, w, h, region));
        report("cutscenes (script fades)", fixes::cutscenes::stretch_script_fades(&module, w, h, region));
        report("cutscenes (effect tints)", fixes::cutscenes::stretch_effect_tints(&module, w, h, region));
        report("loading (full screen)", fixes::loading::widen_loading_screen(&module, w, h));
    });

    if result.is_err() {
        log_error("main: panicked -- see the panic line above in this log for details");
    }

    // From here a panic comes from a hook, which ends the process, or in an autotest build from the
    // harness's command thread: keep a dump of it as well.
    let dump = beside_dll(this_module, "ys_viii_lacrimosa_of_dana_fix.dmp");
    std::panic::set_hook(Box::new(move |info| {
        log_error(&format!("panic: {info}"));
        fixes::diagnostics::dump_panic(&dump);
    }));
}

/// Entry point of the DLL.
#[unsafe(no_mangle)]
extern "system" fn DllMain(hinst: HMODULE, reason: u32, _reserved: *mut c_void) -> i32 {
    if reason == DLL_PROCESS_ATTACH {
        main(hinst);
    }
    1
}
