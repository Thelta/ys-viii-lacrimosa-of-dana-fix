# Proton release checklist

The standalone D3D11 probe results below cover startup interop only. The full gameplay matrix remains **untested**. Use a release build without `autotest`, which forces foreground behavior. Record pass, fail or blocked per run with the build hash, game version, OS, Proton build, GPU/driver, resolution, refresh rate and active frame limiters.

## Runtime matrix

Confirm the loaded D3D11/DXGI pair and adapter from module traces or renderer logs. A launch option or the DXVK hint on device creation failure alone cannot identify the backend.

- [ ] Windows native D3D11. Request RT and verify game shadows and water still render.
- [ ] Windows bundled DXVK. Compare RT enabled and disabled on supported hardware.
- [ ] Proton stable and Experimental with Proton's DXVK. Run each on AMD and NVIDIA. Record DXVK version and repeat with all three `[ray_tracing]` flags false.
- [ ] DXVK without ray queries. Request RT and verify fallback without device creation failure.
- [ ] Proton WineD3D. Verify startup, ordinary rendering and shutdown with RT requested.
- [ ] Steam Deck in Gamescope at 1280×800. Compare desktop mode, suspend/resume and docking/undocking.

## Checks per run

- [ ] Before relaunch, copy `ys_viii_lacrimosa_of_dana_fix.log` from beside the ASI to a separate run folder. `src/utils.rs` recreates it and silently ignores open failures. Check the version, loaded TOML path, effective settings and unexpected `not applied` lines. Missing or invalid TOML selects defaults, so verify RT flags after restart.
- [ ] Compare automatic and explicit resolution. In `src/config.rs` either zero dimension selects the primary mode. Compare it with the Gamescope game surface. If detection fails, `src/lib.rs` skips all fixes. Retry with both dimensions set.
- [ ] Cycle windowed → borderless → exclusive fullscreen → windowed. In `display.rs` watch for the default adapter retry and a single windowed retry on a null fullscreen buffer. In `resolution.rs` automatic borderless applies only at the default centered 1280×720 coordinates when the outer frame exceeds the primary screen. Verify other visible saved positions persist and fully off-monitor windows recenter.
- [ ] Check prompts, triggers and rumble. Disconnect and reconnect via Steam Input, allowing for the one-second absent-slot cache. Check for duplicate devices, stuck input or unintended co-op joins after focus loss or overlay use.
- [ ] Exercise multi-hit combat, climbing, fishing and menus. Pause at a map trigger and load another save. Verify no stale warp and check voice playback resumes after pause.
- [ ] On cold start record memory and loading time. Both `heap (arena fill): skipped` and `kept` are valid. Warp repeatedly, trigger a cutscene, pause and skip it, then reload. Watch for hangs, distorted maps, missing fades or audio that fails to resume.
- [ ] With decoupled rendering enabled, compare frame times and game speed uncapped and at 30/40/60/90 FPS where supported. Test the fix alone, then Gamescope alone where available. Check menus, hitches and resume. In `fixed_step.rs` expect 60 Hz logic, at most four catch-up steps and no accumulated steps after a map change. Loading raises the internal cap to at least 60 FPS. Movies have a separate target.
- [ ] On RT-capable DXVK, `rt: self-test passed` alone cannot confirm visual effects. Toggle `sun_shadows` (shadow casters enabled), `water_reflections` and `point_light_shadows` (near a torch) individually. Compare the same scenes with RT off and on fallback paths. Check vegetation response and minimap rendering.
- [ ] Quit to desktop and confirm the process exits. Relaunch and check settings persistence. For failures retain the mod and runtime logs plus any dump. Hook panic dumps depend on an already loaded `dbghelp.dll` exporting `MiniDumpWriteDump` in `src/fixes/diagnostics.rs`. Check for `panic: no dump written`.

## DXVK interop audit

The release pins DXVK 3.2.1 in `scripts/dxvk.py`. The renderer uses the device interface in `rt/mod.rs` and the buffer and surface interfaces in `rt/view/tracer.rs`. For each installed Proton build, inspect the embedded version string in `files/lib/wine/dxvk/x86_64-windows/d3d11.dll` and search its bytes for each Rust interface IID in COM byte order (Python `uuid.UUID(iid).bytes_le`).

| DXVK build | Device | Buffer | Surface |
| --- | --- | --- | --- |
| Bundled 3.2.1 (renderer requirements) | required | required | required |
| Proton 11 v2.7.1-504-g4ea31ab2500c3f4 | present | absent | present |
| Experimental v3.2.1-11-g104cf5c72298db7 | present | present | present |

Experimental had already replaced v3.1.1-240-g9e57fa0b2c5b495 when inspected. Its earlier build remains unverified. The installed Proton 11 DLL also lacks the buffer interface type name. Mesh staging needs the Vulkan buffer and byte offset. IID presence alone cannot establish vtable compatibility, successful queries or correct synchronization.

The standalone D3D11 probe passed texture readback on both installed builds. On Proton 11.0-3, buffer interop failed and RT stayed off. On Experimental 3.2.1-11, buffer interop and the ray-query self-test also passed.

- Match the DXVK device to the intercepted Vulkan device. Use its submission queue and family throughout. Flush D3D work before taking DXVK's queue lock, hold it only for submission and wait for completion outside the lock.
- The 3.2.1 layout assumption in `Interop::submit_after_dxvk` is that a same-layout request ends the pass and restores tracked images to their reported layouts. Move borrowed subresources to GENERAL and back on the same queue. Images already in GENERAL still need memory dependencies. A single texture round trip cannot establish that all bound color and depth targets settle together.
- Vulkan handles and `Lent` are borrowed. Keep the D3D owners and Vulkan submission resources alive through fence completion. The tracer retains mesh buffers and textures across submissions. A COM reference alone cannot guarantee an unchanged allocation after a discard map. Exercise resource replacement and repeated map loads separately.

Check for `rt: DXVK interop smoke test passed` before the ray-query self-test. On `rt: DXVK interop smoke test failed, ray tracing off`, record the failure stage and confirm the game continues with ordinary D3D11 rendering.
