## Install
Both zips contain the same ASI build, loader and default config. Choose one.
Extract into the Ys VIII Lacrimosa of Dana game folder. Back up any files
another mod placed there before overwriting them. When updating, keep your
scripts/ys_viii_lacrimosa_of_dana_fix.toml. Missing settings use their defaults.

## Windows
Use the zip ending in _<version>.zip. It includes DXVK for ray tracing.
If the game fails to start or runs slowly (especially on Radeon RX 5000 or
6000 cards), move the fix's d3d11.dll and dxgi.dll out of the game folder.
Only ray tracing needs them.

## Linux with Steam Proton (experimental)
Use the zip ending in _<version>_proton.zip. It uses Proton's DXVK.
The config comment about bundled DXVK DLLs applies only to Windows.
1. If switching from the Windows zip, move only the fix's d3d11.dll and
   dxgi.dll out of the game folder. Leave Proton's files and other mods'
   DLLs alone.
2. Extract the Proton zip. Check that dinput8.dll is beside the game
   executable and scripts/ys_viii_lacrimosa_of_dana_fix.asi is in place.
3. In Steam, open the game's Properties > General > Launch Options and enter:
   WINEDLLOVERRIDES="dinput8=n,b" %command%
4. Start the game through Steam. If the fix seems inactive, check whether
   scripts/ys_viii_lacrimosa_of_dana_fix.log updated. If it didn't, recheck
   the launch option and file locations.

## Configuration and troubleshooting
Edit scripts/ys_viii_lacrimosa_of_dana_fix.toml and restart the game.
If ray tracing is unavailable, check the log's "rt:" lines. Without compatible
DXVK support and Vulkan ray queries, the game uses its own shadows and
reflections. Other fixes can still work. To troubleshoot graphics problems,
set sun_shadows, water_reflections and point_light_shadows to false under
[ray_tracing].

On Proton, if the log says
"IDXGIVkInteropBuffer unavailable or GetVulkanBufferInfo failed", try
Proton Experimental in the game's Steam compatibility settings and restart.
In a standalone D3D11 test, Proton 11.0-3 (DXVK 2.7.1-504) passed texture
readback but failed buffer sharing, so ray tracing stays off. Proton
Experimental (DXVK 3.2.1-11) passed both checks and the ray query test.

## Uninstall
- On Proton, remove the dinput8 override you added in Steam.
- On Windows, remove d3d11.dll and dxgi.dll only if this fix supplied them.
- Remove the fix's README.txt, LICENSES and dinput8.dll from the game folder.
  Keep dinput8.dll if another mod uses it. Restore any files you backed up.
- From scripts, remove ys_viii_lacrimosa_of_dana_fix.asi and its .toml and
  .log files. Leave savedata and settings.ini alone. They belong to the game.
