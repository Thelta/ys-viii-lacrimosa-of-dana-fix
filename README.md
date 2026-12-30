# Ys VIII: Lacrimosa of DANA Fix
![GitHub Downloads (all assets, all releases)](https://img.shields.io/github/downloads/PolarWizard/ys-viii-lacrimosa-of-dana-fix/total)

This fix targets the Windows game. Running it on Linux through Steam Proton is experimental.

## Fixes
### Ultrawide
- Removes the black bars: the game fills the whole screen and shows more at the sides
- Keeps the HUD, menus and dialogue in the middle of the screen, in their normal 16:9 shape
- Keeps speech bubbles, damage numbers, health bars and lock-on markers on their characters, at the sides too
- Fills the whole screen with maps, loading screens, fades and other full-screen effects

### Graphics
- Plants move: grass, bushes and leaves bend when someone walks through them, lands in them or attacks (optional)
- Grass casts shadows, and sun shadows are sharper
- Ambient occlusion, the soft shading in corners, is sharper at high resolutions
- Characters no longer disappear when the camera gets close, except some large monsters and bosses
- Characters no longer have a round dark spot under them on top of their real shadow
- Renders at any resolution you set, up to 16384 pixels wide or high
- Lets you set the field of view during gameplay in the config. Cutscenes, conversations, fishing and some boss fights keep their own view
- Loading screens show no tips and close as soon as loading is done (optional)

### Ray tracing
Each of these can be turned off in the config.
- **Sun shadows:** sharp close to the object that casts them, softer farther away
- **Fires, torches and lamps:** they cast shadows, which they never do in the original game
- **Water:** reflects the scenery and the sky, including nearby scenery that is off the screen

What it needs:
- A graphics card with ray tracing and an up-to-date driver. Without one, you get the game's own shadows and reflections
- The game's Shadow Casters option turned on, for the sun shadows and for fire and lamp shadows on characters
- Up to about 0.7 GB more video memory at 3840x2160, or 1.1 GB at 7680x2160

On Windows, if the game fails to start or runs slowly (especially on Radeon RX 5000 or 6000 cards), move the fix’s `d3d11.dll` and `dxgi.dll` out of the game folder. Only ray tracing needs them.

### Frame rate
- Decouples the game logic from rendering for a truly uncapped frame rate: the logic always runs at 60 updates a second, while your PC draws as many frames as it can
- Fills the extra frames with real motion: the camera, characters, effects and HUD move smoothly between updates instead of repeating the same picture
- Removes the game's own limits of 60 FPS in menus, 72 while climbing and 200 in the field, and the bugs it has above 60, such as the damage glitch that wipes out bosses. Videos stay at 60, and you can set your own cap in the config
- Draws shadows and the minimap with less work, for more FPS in busy areas
- Uses about 2 GB less memory

### Controls
- Shows Xbox or PlayStation buttons to match your controller
- Fixes the strength of the controller's rumble
- Fixes the second co-op player's analog sticks
- Uses your gamepad even when a wheel or flight stick is also plugged in
- Lets you hold an action that is set to a mouse button, as you can with a key
- Ignores your keyboard, mouse buttons and controller while you are in another window
- No longer counts a button you hold during a loading screen as a new press
- Turns off debug keys left in the game: F7, \ and Right Ctrl

### Bug fixes
- Fixes a crash a few seconds after launch
- Fixes a crash when switching to fullscreen or borderless fails
- Fixes attacks that could hit a large boss far too many times
- Fixes a glitch where loading a save just as you enter a new area put you in the wrong place and left every area exit dead
- Fixes the Ancient Abyss fish that was impossible to catch on the first try, because its button prompts vanished too fast
- Fixes fleeing monsters, which now run straight away from you
- Fixes the Earth Orb, which now blocks the poison from the Savage Wristband and the blindness from the Bravery Bracelet
- Fixes party chatter going silent after a menu or a loading screen
- Fixes the window opening off the screen
- Saves your options whenever the game saves, so a crash does not lose them

### Extras
- Keeps the game running, with sound, while you are in another window (optional)
- Can skip the logos and the title screen and load your autosave (off by default)
- Uses the faster graphics card on laptops that have two

## Download
Choose one zip from [Releases](https://github.com/PolarWizard/ys-viii-lacrimosa-of-dana-fix/releases/latest). Both contain the same ASI build, loader and default config.

- **Windows** — Download the zip ending in `_<version>.zip`. It includes DXVK. Follow `README.txt` inside.
- **Linux with Steam Proton (experimental)** — Download the zip ending in `_<version>_proton.zip`. It uses Proton’s DXVK. The config comment about bundled DXVK DLLs applies only to Windows.

### Install on Steam Proton
1. If switching from the Windows zip, move only the fix’s `d3d11.dll` and `dxgi.dll` out of the game folder. Leave Proton’s files and other mods’ DLLs alone.
2. Extract the Proton zip into the game folder, with `dinput8.dll` beside the game executable and the ASI in `scripts`. Keep your existing config when updating.
3. In Steam, open the game’s **Properties → General → Launch Options** and enter:
   ```text
   WINEDLLOVERRIDES="dinput8=n,b" %command%
   ```
4. Start the game through Steam. If the fix seems inactive, check whether `scripts/ys_viii_lacrimosa_of_dana_fix.log` updated. If it didn’t, recheck the launch option and file locations.

If ray tracing is unavailable, check the log’s `rt:` lines. Without compatible DXVK support and Vulkan ray queries, the game uses its own shadows and reflections. Other fixes can still work. To troubleshoot graphics problems, set `sun_shadows`, `water_reflections` and `point_light_shadows` under `[ray_tracing]` to `false` in the config and restart.

If the log says `IDXGIVkInteropBuffer unavailable or GetVulkanBufferInfo failed`, try **Proton Experimental** in the game’s Steam compatibility settings and restart. In a standalone D3D11 test, Proton 11.0-3 (DXVK 2.7.1-504) passed texture readback but failed buffer sharing, so ray tracing stays off. Proton Experimental (DXVK 3.2.1-11) passed both checks and the ray query test.

## Build and Install on Windows
Requires:
- [Git](https://git-scm.com/downloads/win)
- [Rust](https://www.rust-lang.org/tools/install) (cargo), with the Visual Studio C++ build tools its installer offers
- [Python 3](https://www.python.org/downloads/)

1. Clone:
```ps1
git clone https://github.com/PolarWizard/ys-viii-lacrimosa-of-dana-fix.git
cd ys-viii-lacrimosa-of-dana-fix
```
2. Install [Ultimate ASI Loader](https://github.com/ThirteenAG/Ultimate-ASI-Loader) into the game folder (only needed once):
```ps1
python scripts/loader.py "<path to 'Ys VIII Lacrimosa of Dana' folder>"
```
3. Install [DXVK](https://github.com/doitsujin/dxvk), which the ray tracing runs on, into the game folder (only needed once):
```ps1
python scripts/dxvk.py "<path to 'Ys VIII Lacrimosa of Dana' folder>"
```
4. Build and install the fix:
```ps1
python scripts/install.py "<path to 'Ys VIII Lacrimosa of Dana' folder>"
```
This builds a release DLL with `cargo` and copies it to `<game folder>/scripts/ys_viii_lacrimosa_of_dana_fix.asi`, along with a default config on first install. Pass `--debug` to build and install a debug build instead.

If you're using VS Code, the same steps are wired up as tasks in `.vscode/tasks.json` (`loader`, `dxvk`, `install`, `build and install`) -- edit the game folder path in there to match your install first.

## Configuration
- Edit `<game folder>/scripts/ys_viii_lacrimosa_of_dana_fix.toml`

## Screenshots
| Ultrawide |
| :---: |
| ![Ultrawide demo](images/ys-viii-lacrimosa-of-dana-fix-1.gif) |
| Fix disabled → Fix enabled |

| Sun shadows |
| :---: |
| ![Sun shadows demo](images/ys-viii-lacrimosa-of-dana-fix-2.gif) |
| The game's → Ray traced |

| Water reflections |
| :---: |
| ![Water reflections demo](images/ys-viii-lacrimosa-of-dana-fix-3.gif) |
| Off → Ray traced |

| Campfire shadows |
| :---: |
| ![Campfire shadows demo](images/ys-viii-lacrimosa-of-dana-fix-4.gif) |
| Off → Ray traced |

| Reactive grass |
| :---: |
| ![Reactive grass demo](images/ys-viii-lacrimosa-of-dana-fix-6.webp) |
| Off (left) and on (right): an attack bends the plants around it, then they rise again |

## License
Distributed under the MIT License. See [LICENSE](LICENSE) for more information. Third-party license text for every dependency can be generated with `python scripts/licenses.py`, which writes it out to `LICENSES`. Both zips include the license for Ultimate ASI Loader (MIT, with MinHook under BSD-2-Clause and miniz under MIT built in). The Windows zip also includes the licenses for DXVK (zlib) and the libraries built into its DLLs (MIT, with a BSD-3-Clause part in winpthreads).

## Special Thanks
- Thank you [DXVK](https://github.com/doitsujin/dxvk) for the Vulkan device the ray tracing runs on!
