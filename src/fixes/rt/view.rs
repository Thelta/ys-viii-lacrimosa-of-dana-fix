//! Ray tracing over the triangles the game draws. Each frame's model draws
//! are captured into a traced scene, which the point-light shadows ([`point`]),
//! which trace the sun for the sun shadows ([`shadow`]) too, and the water
//! reflections ([`water`]) trace. The `[ray_tracing]` config switches each of
//! the three; builds with developer keys also have a key for each and a debug
//! view of the scene.

use std::cell::{Cell, RefCell};
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_PRIOR;

#[cfg(feature = "autotest")]
use self::capture::Instance;
use self::capture::{Draw, capture, record_constants, record_group};
use self::math::shared_view;
use self::tracer::{Camera, Tracer};
use super::INTEROP;
use super::gpu::Res;
use crate::fixes::grass_shadows;
use crate::fixes::window::DevSwitch;
use crate::utils::{ModuleInfo, SignatureHook, find, hook_at, log, log_error, read, rip_target};

mod capture;
#[cfg(feature = "autotest")]
pub(crate) use capture::mats;
mod cutout;
#[cfg(feature = "autotest")]
pub mod hitcheck;
#[cfg(feature = "autotest")]
pub mod lights;
pub mod lean;
mod math;
pub mod point;
pub mod shadow;
pub mod skin;
pub(super) mod smoke;
mod tracer;
pub mod water;

/// The debug view ([`Pass::View`]), switched with Page Up; it exists only in
/// builds with developer keys.
static VIEW: DevSwitch<false> = DevSwitch::new(VK_PRIOR);
/// Whether the draw and constant hooks are in, so ray tracing can run.
static CAPTURING: AtomicBool = AtomicBool::new(false);
/// For the test harness, in the debug view: 1 to 3 paint what each hit's kept
/// vertices hold, 4 its colour before any light, and 5 what shades it.
#[cfg(feature = "autotest")]
pub static SHOW_HITS: AtomicU32 = AtomicU32::new(0);
/// For the test harness: the last HBAO command's raw max view depth (f32
/// bits) and the last traced frame's instance count.
#[cfg(feature = "autotest")]
pub static LAST_MAX_DEPTH: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "autotest")]
pub static LAST_INSTANCES: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "autotest")]
pub static LAST_DROPPED: AtomicU32 = AtomicU32::new(0);
/// For the test harness: the last traced frame's draws left out as cut out.
#[cfg(feature = "autotest")]
pub static LAST_CUT_OUT: AtomicU32 = AtomicU32::new(0);
/// For the test harness: how many of the last traced frame's instances the
/// game did not draw that frame, and how many leaf draws (records) it holds.
#[cfg(feature = "autotest")]
pub static LAST_KEPT: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "autotest")]
pub static LAST_LEAVES: AtomicU32 = AtomicU32::new(0);
/// For the test harness, at the last traced frame: the colour table's
/// entries in use, the textures the frame copies into it, and the records
/// whose first texture has no entry; and since the start, the traced frames
/// and the microseconds their draws took to read their second layers and
/// samplers.
#[cfg(feature = "autotest")]
pub static LAST_COLOURS: [AtomicU32; 5] = [const { AtomicU32::new(0) }; 5];
/// For the test harness, at the last traced frame: the cached meshes and
/// their bottom levels' bytes, the blocks, their bytes and the bytes handed
/// out from them, the bottom levels waiting to be destroyed, and the bytes
/// of the kept vertices' blocks and those handed out from them.
#[cfg(feature = "autotest")]
pub static LAST_POOL: [std::sync::atomic::AtomicU64; 8] = [const { std::sync::atomic::AtomicU64::new(0) }; 8];
/// For the test harness: how many of the last traced frame's instances are
/// group objects', and whether the group objects' draws are left out.
#[cfg(feature = "autotest")]
pub static LAST_GROUPED: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "autotest")]
pub static TEST_NO_GROUPS: AtomicBool = AtomicBool::new(false);
/// For the test harness: leave out of the scene the instances the game did
/// not draw this frame.
#[cfg(feature = "autotest")]
pub static TEST_NO_KEPT: AtomicBool = AtomicBool::new(false);
/// For the test harness, at the last traced frame: the static draws the late
/// passes recorded with another camera than the frame's, and those of them
/// the frame's own passes did not draw too; then, since the start, the
/// instances dropped as undrawn in view that the game drew again at the same
/// pose, and those of them it drew again within 120 frames.
#[cfg(feature = "autotest")]
pub static LAST_LATE: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
/// For the test harness: whether the scene stays the one the last frame
/// built, with no pass of the tracer's own.
#[cfg(feature = "autotest")]
pub static TEST_HOLD_SCENE: AtomicBool = AtomicBool::new(false);
/// For the test harness, while a `swing` or a `moved` is pending, the last frame's draws
/// with its own view against the scene its light mask traced: the skinned
/// ones, those of them whose mesh and world matrix the characters it traced
/// do not hold, and the static ones whose mesh the scene holds only at
/// other places.
#[cfg(feature = "autotest")]
pub static LAST_LAG: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];
/// For the test harness: logs the next frame's late-only static draws.
#[cfg(feature = "autotest")]
pub static TEST_LOG_LATE: AtomicBool = AtomicBool::new(false);
/// Whether the map changed since the last traced frame, which then empties
/// the kept instances and takes none of the late passes' draws recorded
/// before it: set by the hook on the HBAO+ strength check, which runs once
/// per 3D frame with GameMain in RSI, when the map path at GameMain+0x22920
/// is not the frame before's.
///
/// # How it was found
///
/// GameMain+0x22920 holds the path of the map's `.arg` file.
/// `GameMain_Update` (0x140288610) writes the next map's path there and
/// queues its load: in step 1 of a map transition (the step is at
/// CGame+0x2c7068), and for fast travel in step 0x65, once the screen has
/// faded out. `Map_Load` (0x1402f0580, `ys8.exe+0x2f0580`), which the queue
/// runs, releases the old map and copies the path it loads to the same
/// field. Walking from Nostalgia Cape (`mp1116`) into `mp2106` is a load of
/// 1.8 s that leaves the camera some 12 m from where it was, so no camera
/// cut. At the first traced frame after it three instances were still kept:
/// meshes of 72 indices with an identity world matrix, boxes of about
/// 2 x 2 x 0.5 m at the world's origin. The rest had left as the game freed
/// their buffers. After loads with a camera cut none was kept at that frame.
///
/// # Why it works
///
/// An instance whose buffers the game does not free at the load stays kept
/// unless the camera lands far away. The path differs between any two maps,
/// so its change empties the kept instances however short or long the load.
/// In each load measured, the first traced frame to see the new path came
/// after `Map_Load` had freed the old map's buffers, as the counts above show.
static MAP_CHANGED: AtomicBool = AtomicBool::new(false);

/// What the debug view paints, the test harness's `SHOW_HITS`, 0 in other
/// builds: each mesh in a tint of its own.
fn hits_view() -> u32 {
    #[cfg(feature = "autotest")]
    return SHOW_HITS.load(Relaxed);
    #[cfg(not(feature = "autotest"))]
    0
}

/// Whether the group objects' draws are captured: while the game draws them
/// into the shadow map, as only then do they cast shadows at all.
fn groups_traced() -> bool {
    #[cfg(feature = "autotest")]
    if TEST_NO_GROUPS.load(Relaxed) {
        return false;
    }
    grass_shadows::casting()
}

// The draws, the scene target and the tracer belong to the thread that
// records the game's commands and replays them, the main thread. They are
// never dropped: at exit the D3D11 objects they hold may outlive DXVK's
// device.
thread_local! {
    /// The model draws since the last HBAO pass.
    static DRAWS: ManuallyDrop<RefCell<Vec<Draw>>> = const { ManuallyDrop::new(RefCell::new(Vec::new())) };
    /// The scene colour: render target 0 of the last captured draw that bound
    /// the main pass's two targets, and that target's view.
    static SCENE: ManuallyDrop<RefCell<Option<ID3D11Texture2D>>> = const { ManuallyDrop::new(RefCell::new(None)) };
    static SCENE_VIEW: Cell<usize> = const { Cell::new(0) };
    static TRACER: ManuallyDrop<RefCell<Option<Tracer>>> = const { ManuallyDrop::new(RefCell::new(None)) };
}

/// In builds with developer keys, switches the debug view on its key. A
/// switch drops the draws captured so far.
#[cfg(feature = "dev-keys")]
fn poll_keys() {
    if let Some(on) = VIEW.poll() {
        DRAWS.with(|d| d.borrow_mut().clear());
        log(&format!("rt: debug view (Page Up) {}", if on { "on" } else { "off" }));
    }
}

/// Turns on each requested effect; each runs once its hooks are in.
pub(super) fn switch_on(shadows: bool, reflections: bool, points: bool) {
    shadow::TRACED.store(shadows, Relaxed);
    water::REFLECT.store(reflections, Relaxed);
    point::switch_on(points);
}

/// The game's Ambient Occlusion option (PC settings +0x4c: 0 off, 1 SSAO,
/// 2 HBAO+) as [`follow_switches_over_ao_option`]'s hook last read it, 2
/// (the game's default) until then.
static AO_OPTION: AtomicU32 = AtomicU32::new(2);

/// Whether the game's HBAO+ darkened this frame's scene.
static HBAO_RAN: AtomicBool = AtomicBool::new(false);

/// A stand-in for the PC settings at `Post_HbaoPlus`'s check of the Ambient
/// Occlusion option (+0x4c), which is HBAO+ in it. The check reads nothing
/// else.
static HBAO_SETTINGS: [u32; 20] = {
    let mut settings = [0; 20];
    settings[0x4c / 4] = 2;
    settings
};

/// Whether a ray-traced pass is on, so the draws are captured.
pub fn tracing() -> bool {
    VIEW.on() || water::reflecting() || point::on()
}

/// Whether the HBAO+ command is recorded whatever the game's option and the
/// area's strength: while anything traces and, in builds with developer keys,
/// always, as most of the ray tracing's keys are read at that command.
fn records_hbao() -> bool {
    cfg!(feature = "dev-keys") || tracing()
}

/// Whether a pass reads the surface at its rays' hits: the debug view, and
/// the water where it shades its reflections' hits. Only then are the
/// static meshes' vertices kept.
fn hits_shaded() -> bool {
    VIEW.on() || water::shades_hits()
}

/// Makes the `[ray_tracing]` switches, not the game's Ambient Occlusion
/// option or the area's occlusion strength, decide whether the traced passes
/// run. While any of them traces, the HBAO+ command they run from is
/// recorded whatever the option and the strength. HBAO+ itself runs only
/// where the game would run it ([`around_hbao`]), and the game's SSAO is left
/// alone.
///
/// # How it was found
///
/// The option is the PC settings' +0x4c, PC-system +0x124:
/// `PcSystem_GetSettings` (0x1401af650) returns PC-system +0xd8. A scan of
/// every function that calls `PcSystem_GetSettings` for a read of +0x4c
/// through its result, and of every read of +0x124, finds the Options
/// menu's getter and setter (0x1401af5f0, 0x1401b3660), settings.ini's
/// reader and writer (0x1401afbb0, 0x1401b31d0), and five checks in the 3D
/// pass. Each check is a `CMP dword [RAX+0x4c],n` on the settings the call
/// before it returned, then a `JNZ` to the function's epilogue:
///
/// * `Post_SsaoBuf_Generate` (0x1402870c0) renders the SSAO buffer and
///   `Post_SsaoBuf_Filter` (0x140277780) blurs it, only at 1 (checks at
///   0x1402870d9 and 0x14027779f, `ys8.exe+0x2870d9`, `+0x27779f`).
/// * `Post_HbaoPlus` (0x140282720) records the HBAO+ command, type 0x14,
///   only at 2 (check at 0x140282759, `ys8.exe+0x282759`).
/// * `Pass_CompositeSSAO` (0x140286cd0) darkens the scene by the SSAO
///   buffer, only at 1 (check at 0x140286ce9, `ys8.exe+0x286ce9`).
/// * `Mesh_BuildDrawConstants` (0x1403040b0) has the model pixel shaders
///   write what the option's reader expects into the normals target: normals
///   at 2 (check at 0x1403042a4, `ys8.exe+0x3042a4`), else the share of the
///   colour the fog leaves in its blue.
///
/// `Game_Draw3DPass` (0x14028e4b0) calls generate, filter and
/// `Post_HbaoPlus` in that order under the profiler marker `DRAWSSAOBUF`,
/// and the composite later under `DRAWSSAO`. After the check in
/// `Post_HbaoPlus`, on either path, RAX is written before it is read again, or
/// the function returns.
///
/// Past their option checks, the SSAO generate, filter and composite and
/// `Post_HbaoPlus` also return where the current area's occlusion strength
/// is 0 or below. The current area is GameMain + 0x1ce0 times the index at
/// GameMain+0x1df4, and its strength is at the area's +0x2d0. In
/// `Post_HbaoPlus`, `MOVSS XMM7,[RDI+0x2d0]` at 0x140282786,
/// `COMISS XMM6,XMM7` with XMM6 zero, then `JNC` at 0x140282791
/// (`ys8.exe+0x282791`) to the epilogue. The command's payload then takes
/// XMM7 as HBAO+'s strength (+0x98). The map's `[SSAO]` section sets the
/// strength, its second value, blend (chunk 0x401e of the map's `.arb`,
/// `Arg_RunChunks` 0x140426500), and the default is 0.7
/// (`Map_BuildNodeLists` 0x14026f4f0). The event scripts' `SetSSAOParam`
/// sets it too. A scan of every `.arb` in the game folder finds a 0 blend in
/// two maps, `mp1201v1` (an event-only map of Castaway Village) and
/// `mp6409v1` (Temple of the Great Tree - Front, fast-travel crystal 39).
/// Three event scripts set 0 for the length of the event (`EV_M00S010` on
/// the Lombardia, `EV_M07S000` in Castaway Village, `EV_M06S230` at Octus
/// Overlook).
///
/// # Why it works
///
/// The option's hook sits on the check in `Post_HbaoPlus` and, while anything
/// traces, points RAX at a stand-in whose option is 2, so the player's value
/// is never written, and settings.ini and the Options menu keep it. The other
/// four checks read the player's option, so the normals target holds what
/// that option's reader expects and SSAO runs only when chosen. The hook
/// keeps the player's option in [`AO_OPTION`], by which [`around_hbao`] skips
/// HBAO+ where it was not chosen, and logs each change. It runs every 3D
/// frame before the command is recorded, so the command replays later in the
/// frame under the option it was recorded with.
///
/// While anything traces, the hook on the strength's `JNC` sets the carry
/// flag, as `COMISS` does when the strength is above 0, so the command is
/// recorded there too. XMM7 keeps the area's strength, so the payload
/// carries it, and [`around_hbao`] does not run HBAO+ where it is 0 or
/// below: the area stays as undarkened as the game leaves it, while the
/// shadows and the water reflections trace. The SSAO passes keep their own
/// strength checks. The hook logs each time the strength crosses 0.
///
/// As it runs once per 3D frame with GameMain in RSI, the strength hook
/// also compares the map path at GameMain+0x22920 with the one it last read
/// and sets [`MAP_CHANGED`] when they differ.
fn follow_switches_over_ao_option(module: &ModuleInfo) {
    const STRENGTH_CHECK_SIG: &str = "F3 0F 10 BF D0 02 00 00    0F 2F F7    0F 83";
    const CF: u64 = 1;
    /// GameMain's map path: the current map's `.arg` file, or the next
    /// map's while its load is queued.
    const MAP_PATH: usize = 0x22920;
    // The hook runs on the one thread that records the 3D pass.
    thread_local!(static MAP: std::cell::Cell<[u8; 32]> = const { std::cell::Cell::new([0; 32]) });
    /// Whether the area's occlusion strength, as the hook last read it, is 0
    /// or below.
    static NO_STRENGTH: AtomicBool = AtomicBool::new(false);
    // shortcut: without the option's hook no HBAO+ command runs at SSAO or
    // Off: the shadows stay the game's and the water reflects the last traced
    // scene. Without the strength's the same holds in an area of strength 0.
    // Gate tracing() on both if a game update breaks one.
    let tag = "rt (HBAO+ strength check)";
    // The JNC, after the MOVSS and the COMISS.
    if let Some(at) = find(module, &SignatureHook { tag, signature: STRENGTH_CHECK_SIG, offset: 11 }) {
        hook_at(module, tag, at, |ctx| {
            let map = unsafe { read::<[u8; 32]>(ctx.rsi as usize + MAP_PATH) };
            if MAP.replace(map) != map {
                MAP_CHANGED.store(true, Relaxed);
            }
            let none = ctx.xmm7.f32()[0] <= 0.0;
            if NO_STRENGTH.swap(none, Relaxed) != none {
                log(if none {
                    "rt: this area's ambient occlusion strength is 0, so the game darkens nothing here"
                } else {
                    "rt: this area's ambient occlusion strength is above 0"
                });
            }
            if records_hbao() {
                ctx.rflags |= CF;
            }
        });
    }
    let tag = "rt (HBAO+ option check)";
    const OPTION_CHECK_SIG: &str = "83 78 4C 02    0F 85 ?? ?? ?? ??    F3 44 0F 10 05";
    if let Some(at) = find(module, &SignatureHook { tag, signature: OPTION_CHECK_SIG, offset: 0 }) {
        hook_at(module, tag, at, |ctx| {
            let option = unsafe { read::<u32>(ctx.rax as usize + 0x4c) };
            if AO_OPTION.swap(option, Relaxed) != option {
                let name = ["off", "SSAO", "HBAO+"].get(option as usize).unwrap_or(&"unknown");
                log(&format!("rt: the game's Ambient Occlusion option is {name}"));
            }
            if records_hbao() {
                ctx.rax = HBAO_SETTINGS.as_ptr() as u64;
            }
        });
    }
}

/// What a traced frame draws.
enum Pass {
    /// The debug view: one ray per pixel from the eye, with HBAO+'s
    /// projection, into an image of the scene colour's size, which a Vulkan
    /// blit then writes over the scene colour after HBAO+, converting it to
    /// the scene's format, so the late effects, post-processing and HUD still
    /// draw on top.
    View,
    /// The scene alone, for the light mask ([`point`]) and the water
    /// reflections; HBAO+ runs as the game runs it.
    // shortcut: with the shadows alone, still allocates the full-size colour image of the other passes (about 66 MB at 7680x2160); skip it if memory matters.
    Scene,
    /// For the test harness: the scene, then the light census ([`lights`])
    /// over a copy of the scene colour, with the points of `depth`.
    #[cfg(feature = "autotest")]
    Lights { depth: ID3D11Texture2D },
    /// For the test harness: the scene, then the hit shading's check
    /// ([`hitcheck`]) over a copy of the scene colour, with the points of
    /// `depth` and the fog's share of `normals`.
    #[cfg(feature = "autotest")]
    HitCheck { depth: ID3D11Texture2D, normals: ID3D11Texture2D },
}

/// Runs `pass`, the game's HBAO pass for command `entry`, with ray tracing:
/// with the debug view on, the frame's model draws are traced over the scene
/// colour after it; with only the shadows (the point lights' or the sun's) or
/// the water reflections on, the scene is built for them after it. A command
/// 0x14 that is one of the water pass's markers runs that pass instead. Ray
/// tracing's detour of `Cmd14_HBAO` ([`super::detour_hbao`]) calls this around
/// the original. While anything traces, the command is recorded whatever the
/// game's Ambient Occlusion option and the area's occlusion strength
/// ([`follow_switches_over_ao_option`]), so `pass` runs only while that option
/// is HBAO+ and the strength is above 0, as in the game.
///
/// The scene is built from the model draws recorded since the last HBAO
/// command. Those the late passes drew after it carry the view of the frame
/// before, not the one most of the frame's draws share ([`shared_view`]): of
/// them the static draws go into the scene and the skinned ones are left
/// out. In the first traced frame after a map change the static ones are
/// left out too.
///
/// # How it was found
///
/// Command 0x14 (`Cmd14_HBAO`, 0x1400175e0) runs HBAO+ once the main pass is
/// drawn. Its payload holds the views of the depth texture (+0), the normals
/// target (+8) and the target HBAO+ multiplies its occlusion into (+0x10),
/// the frame's projection at +0x18 (row-major), the occlusion scale (+0x98)
/// and a view depth (+0x9c). `Post_HbaoPlus` (0x140282720) records the
/// projection from the scene's +0x1e18, the scale from the area's occlusion
/// strength, and the depth from the area's active fog sets, the least of
/// their distances, or 2000 where none is active; below 1000 HBAO+ fades its
/// occlusion out linearly up to that depth.
///
/// The warp crystal at Nostalgia Cape (two draws, of 504 and 204 indices) and
/// three leaf draws there are drawn only in the late passes. With every draw
/// recorded with another view left out, they left the scene on each frame
/// the camera moved and came back when it stood still: over a few slow pans 86
/// instances dropped as undrawn were drawn again at the same pose, 79 of
/// them within 120 frames.
///
/// # Why it works
///
/// A static draw lies where its world matrix puts it whichever camera
/// recorded it, so the late passes' static draws are in the scene with the
/// camera moving as they are with it still. A skinned draw recorded with
/// another view holds the pose of the frame before. The recorded draws wait
/// for the next HBAO command, and a map's load runs none, so the late
/// passes' draws of a map's last frame are still there in the first frame
/// of the next map, where they would stand at the old map's poses; while
/// [`MAP_CHANGED`] is set, which [`Tracer::keep`] clears later in the same
/// frame, only the draws recorded with the frame's own view are the new
/// map's.
pub fn around_hbao(renderer: usize, entry: usize, pass: impl FnOnce() -> usize) -> usize {
    if water::is_marker(entry) {
        water::run_marker(entry);
        return 0;
    }
    if !CAPTURING.load(Relaxed) {
        return pass();
    }
    #[cfg(feature = "autotest")]
    unsafe {
        lights::at_hbao(renderer)
    };
    let payload = unsafe { read::<usize>(entry + 8) };
    #[cfg(feature = "autotest")]
    LAST_MAX_DEPTH.store(unsafe { read::<u32>(payload + 0x9c) }, Relaxed);
    let occluded = !(unsafe { read::<f32>(payload + 0x98) } <= 0.0);
    HBAO_RAN.store(false, Relaxed);
    let pass = move || {
        if AO_OPTION.load(Relaxed) != 2 || !occluded {
            return 0;
        }
        HBAO_RAN.store(true, Relaxed);
        pass()
    };
    static FRAMES: AtomicU32 = AtomicU32::new(0);
    let frame = FRAMES.fetch_add(1, Relaxed);
    skin::next_frame();
    #[cfg(feature = "dev-keys")]
    poll_keys();
    shadow::after_main_pass(renderer);
    point::after_main_pass(renderer);
    let work = SCENE.with(|s| s.borrow_mut().take()).and_then(|target| {
        if VIEW.on() {
            return Some((target, Pass::View));
        }
        if !water::reflecting() && !point::on() {
            return None;
        }
        #[cfg(feature = "autotest")]
        if let Some(depth) = unsafe { lights::wanted_depth(payload) } {
            return Some((target, Pass::Lights { depth }));
        }
        #[cfg(feature = "autotest")]
        if let Some([depth, normals]) = unsafe { hitcheck::wanted_inputs(payload) } {
            return Some((target, Pass::HitCheck { depth, normals }));
        }
        Some((target, Pass::Scene))
    });
    #[cfg(feature = "autotest")]
    {
        DRAWS.with(|d| {
            if !crate::fixes::autotest::swinging() {
                return;
            }
            TRACER.with(|t| {
                let (d, t) = (d.borrow(), t.borrow());
                let Some(t) = t.as_ref() else { return };
                let view = shared_view(&d);
                let own = || d.iter().filter(|draw| view.is_none_or(|view| draw.matrices[16..32] == view));
                let skinned = own().filter(|draw| draw.bones.is_some());
                let moved = own().filter(|draw| draw.bones.is_none() && draw.group.is_none() && !draw.foliage);
                let moved = moved.filter(|draw| !t.kept.contains_key(&draw.instance()) && t.kept.keys().any(|(key, _)| *key == draw.key()));
                let lag = [skinned.clone().count(), skinned.filter(|draw| !point::holds(draw.key(), &draw.matrices[..16])).count(), moved.count()];
                for (last, n) in LAST_LAG.iter().zip(lag) {
                    last.store(n as u32, Relaxed);
                }
            })
        });
        if TEST_HOLD_SCENE.load(Relaxed) {
            DRAWS.with(|d| d.borrow_mut().clear());
            return pass();
        }
    }
    let Some((target, work)) = work else {
        // Untraced, the captured draws, the kept instances and the cached
        // meshes would hold buffers the game frees.
        DRAWS.with(|d| d.borrow_mut().clear());
        TRACER.with(|slot| {
            if let Some(tracer) = slot.borrow_mut().as_mut()
                && tracer.wait().is_ok()
            {
                tracer.kept.clear();
                tracer.skins.release();
                point::release_characters();
                let dead = tracer.dead.len();
                tracer.evict_freed();
                tracer.dead_untraced |= tracer.dead.len() > dead;
            }
        });
        return pass();
    };
    let projection = unsafe { read::<[f32; 16]>(payload + 0x18) };
    let result = pass();
    let mut draws = DRAWS.with(|d| std::mem::take(&mut *d.borrow_mut()));
    // The next frame records about as many, so its list grows once, not from empty.
    DRAWS.with(|d| d.borrow_mut().reserve(draws.len()));
    // Draws after the last HBAO pass, in the late passes, were recorded with
    // the camera of the frame before. A static one lies where its world
    // matrix puts it whichever camera recorded it, unless the map changed
    // since; a skinned one holds the pose of the frame before and is left
    // out.
    #[cfg(feature = "autotest")]
    let total = draws.len();
    let view = shared_view(&draws);
    #[cfg(feature = "autotest")]
    if let Some(view) = view {
        let fixed = |d: &&Draw| !d.foliage && d.bones.is_none() && d.group.is_none();
        let on_time: std::collections::HashSet<Instance> = draws.iter().filter(fixed).filter(|d| d.matrices[16..32] == view).map(Draw::instance).collect();
        let late: Vec<&Draw> = draws.iter().filter(fixed).filter(|d| d.matrices[16..32] != view).collect();
        let only: Vec<&&Draw> = late.iter().filter(|d| !on_time.contains(&d.instance())).collect();
        LAST_LATE[0].store(late.len() as u32, Relaxed);
        LAST_LATE[1].store(only.len() as u32, Relaxed);
        if !only.is_empty() && TEST_LOG_LATE.swap(false, Relaxed) {
            for d in only.iter().take(24) {
                log(&format!("rt: late-only static draw: {} indices, stride {}, at {:?}, leaf only {}, texture {}", d.indices, d.stride, &d.matrices[12..15], d.leaf_only, d.texture.is_some()));
            }
        }
    }
    let same_map = !MAP_CHANGED.load(Relaxed);
    if let Some(view) = view {
        draws.retain(|d| (same_map && d.bones.is_none()) || d.matrices[16..32] == view);
    }
    #[cfg(feature = "autotest")]
    LAST_DROPPED.store((total - draws.len()) as u32, Relaxed);
    TRACER.with(|slot| {
        let mut slot = slot.borrow_mut();
        let traced = (|| -> Res<()> {
            let interop = INTEROP.get().ok_or_else(|| "no DXVK interop".to_string())?;
            if slot.is_none() {
                *slot = Some(Tracer::new(interop)?);
            }
            let tracer = slot.as_mut().unwrap();
            // The CPU time of the frame's tracing, past the tracer's creation.
            let started = Instant::now();
            // Draws cut out by their textures, such as grass clumps, are left
            // out, as their whole quads would block rays, or become leaves; of
            // those whose texture this frame measures, the GPU takes out the
            // ones placed as the wrong kind.
            tracer.wait()?;
            tracer.cutouts.classify(&tracer.device, &mut draws);
            tracer.cutouts.colours(&tracer.device, &mut draws);
            #[cfg(feature = "autotest")]
            {
                let [used, copies] = tracer.cutouts.colour_counts();
                LAST_COLOURS[0].store(used, Relaxed);
                LAST_COLOURS[1].store(copies, Relaxed);
                LAST_COLOURS[3].fetch_add(1, Relaxed);
                LAST_COLOURS[4].store((capture::LAYER_NS.load(Relaxed) / 1000) as u32, Relaxed);
            }
            #[cfg(feature = "autotest")]
            LAST_CUT_OUT.store(tracer.cutouts.left_out, Relaxed);
            tracer.frame(interop, &Camera { frame, view, projection }, draws, &target, &work)?;
            if let Some(timing) = &mut tracer.timing {
                timing.cpu(started.elapsed());
            }
            Ok(())
        })();
        if let Err(e) = traced {
            log_error(&format!("rt: ray tracing off: {e}"));
            #[cfg(feature = "dev-keys")]
            VIEW.set(false);
            point::off();
            water::REFLECT.store(false, Relaxed);
            if let (Some(tracer), Some(interop)) = (slot.take(), INTEROP.get()) {
                tracer.shut(interop);
            }
        }
    });
    result
}

/// Hooks the game's command recording so that each frame's model draws are
/// captured into the traced scene while any traced effect is on: the vertex
/// constants as the game records them, the draws as it replays them, and the
/// instance records of the grass shaders' group objects. Then installs the
/// other hooks the traced effects need: the bone palettes ([`skin`]), the
/// water ([`water`]), the game's occlusion option
/// ([`follow_switches_over_ao_option`]) and the draws of the sun shadows
/// and the point-light shadows ([`shadow`]).
///
/// # How it was found
///
/// Model draws are command type 0 of the game's command stream, run by
/// `Cmd00_DrawIndexed` (0x1400173a0, `RCX` the renderer, `[RDX+8]` the
/// payload: index count +0, primitive byte +4, vertex stride +8, vertex offset
/// +0xc, `ID3D11Buffer*` index buffer +0x10 and vertex buffer +0x18). Indices
/// are 32-bit triangle lists from index 0; positions are three floats at the
/// start of each vertex. The vertex shader's cb0 starts with the world, view
/// and projection matrices (row-vector, translation in row 3); map meshes have
/// an identity world matrix. The game writes cb0 into a mapped ring buffer and
/// records the binding with `Gfx_RecordSetCB` (0x14001e8d0, `(R, stage, slot,
/// firstConst, size)`), which reads the bound buffer from `g_CBForNextRecord`
/// (0x1406a0ad0); `Gfx_AllocCB` (0x140023140) hands out `g_CurCBMapped`
/// (0x14069f128) + offset. The ring is unmapped before the commands run. The
/// bound vertex shader is entry `R+0x1ec8` of the shader table `**(R+0x4098)`
/// (0x48 bytes per entry, file name first). The main pass draws into an MRT
/// whose target 0 is the scene colour (R8G8B8A8) and target 1 the normals; by
/// the HBAO command a linear-depth pass has bound other targets, and other
/// passes before it bind one target of other sizes, so the scene colour is
/// target 0 of captured draws that bind two. All of it was checked against
/// RenderDoc captures: the matrices applied to the vertex buffers reproduce
/// the vertex shaders' clip positions. Within one frame the draws' cb0 copies
/// hold more than one view matrix, so no single one of them is the frame's
/// camera.
///
/// The grass shaders' vertex shaders read a per-instance 4x3 from stream 1
/// (`45_vv`: TEXCOORD5..7 times the vertex, then the world matrix); the
/// replayed draw binds `R+0x648f0` (buffer), `+0x648f8` (stride, 0x34) and
/// `+0x648fc` (instance count) for it, and map nodes bind
/// `g_IdentityInstanceVB` 0x1406cb620 there. Each 0x34-byte record holds three
/// float4 columns of a 4x3 placement and an alpha that fades the instance out
/// with distance. The records reach the buffer through
/// `GpuBuffer_UpdateHolder` 0x14002faa0 (RDX the holder, whose first field is
/// the buffer, R8 the records, R9D their size), whose three callers pass the
/// identity stream's one record and the group objects' batches of at most 300
/// records (`GroupObj_DrawMap` 0x1404a83d0, right before it binds each
/// holder).
///
/// # Why it works
///
/// The matrices are copied when the game records them, keyed by buffer and
/// first constant, and found again at draw time through the context's bound
/// cb0. Each mesh is built once into a bottom-level acceleration structure
/// from copies of DXVK's buffers, so DXVK's own buffers are never changed;
/// each frame's top level places one instance per draw in view space, by that
/// draw's own world matrix and the frame's view matrix, so each mesh lies
/// where it was drawn; draws of the late passes after HBAO+ land in the next
/// frame's list with the camera of the frame before, so the frame's view is
/// the most common view matrix of its draws; a static draw recorded with
/// another lies where its world matrix puts it all the same, and a skinned
/// one, holding the pose of the frame before, is left out. The game draws only
/// what its view frustum holds, so the instances, by mesh and world matrix,
/// are kept after their last draw and placed by the current view: a mesh just
/// outside the view still blocks rays as the camera turns.
/// The host reads each new mesh's vertex bounds from the build input once the
/// build is done. A kept instance is dropped when its bounds do not lie wholly
/// outside the frustum and the game did not draw it, as the game's frustum
/// test passes every mesh with a part in view, so it is hidden, gone or moved;
/// when the game drew its mesh this frame, at a pose it did not draw the frame
/// before, within half the mesh's diagonal of it, as the same object moved, so
/// a door or lift leaves no trail of poses; when the camera has moved for a
/// minute in all since its last draw, as a still camera sees nothing kept
/// again; when its mesh leaves the cache, which holds each mesh's buffers, so
/// their addresses stay its own, and lets the mesh go once the game has
/// released them; and, all of them, when the camera jumps 50 m or the map
/// changes. A pause in the traced frames, such as an open menu, drops none:
/// in a throne room with 126 of its 170 instances behind the camera, a scene
/// without those leaves the picture 6 levels of 255 lighter. Past the top
/// level's 16384 instances the least recently drawn go first. Skinned meshes,
/// such as characters, join the scene from their bone palettes (see
/// [`skin`]), never kept past the frame that drew them.
///
/// The scene takes the static, skinned and grass shaders' draws; shadow and 2D
/// shaders, and instanced shaders other than the grass ones (below), are
/// skipped. Water draws go to a scene of their own, for the reflections
/// ([`water`]). Other draws that write no depth, and two-sided static ones
/// that are not leaves, are left out (a character's two-sided parts, cloth and
/// some skin, are in it), and so are draws whose colour texture cuts their
/// surface away and that are not leaves ([`cutout`]).
///
/// The grass shaders always draw instanced: a map node with the one-instance
/// identity stream ([`grass_shadows::identity_buffer`]), which is one leaf,
/// and a group object (grass clumps, blades, palms) with a stream of its own.
/// The hook on `GpuBuffer_UpdateHolder` keeps a copy of each buffer's records,
/// since the buffer itself is write-only; the copy is taken at the write the
/// draw reads, so an instance's box in the scene is where its triangles are
/// drawn. A group draw of `45` then becomes one instance per record whose
/// alpha is at least a half, each the record's placement times the draw's
/// world matrix, all sharing the draw's mesh, bottom level and record; at
/// most 4096 a frame, in the room the other instances leave, the nearest the
/// eye first. Group draws are captured only while the game draws grass into
/// its shadow map ([`grass_shadows::casting`]), and `45r`'s never, as the game
/// casts no shadow from them otherwise.
pub fn capture_scene(module: &ModuleInfo) {
    const RECORD_CB_SIG: &str = "48 89 5C 24 08    48 89 74 24 10    48 89 7C 24 18    41 56    48 83 EC 40    44 8B 54 24 70    \
         4C 8B D9    41 81 C2 FF 00 00 00    80 3D ?? ?? ?? ?? 00    74 0E    41 8B C2    25 00 FF FF FF    01 05 ?? ?? ?? ??    \
         48 63 89 D8 44 06 00    48 8B 05 ?? ?? ?? ??";
    const ALLOC_CB_SIG: &str = "48 89 5C 24 08    57    48 83 EC 40    80 3D ?? ?? ?? ?? 00    49 8B D8    8B FA    0F 85 ?? ?? ?? ??    \
         3B 15 ?? ?? ?? ??    77 2C    E8 ?? ?? ?? ??    48 8B 05 ?? ?? ?? ??    33 FF    48 89 05 ?? ?? ?? ??    89 3B    \
         48 8B 05 ?? ?? ?? ??";
    const DRAW_SIG: &str = "48 89 5C 24 18    48 89 74 24 20    57    48 83 EC 60    48 8B 72 08    48 8B D9    0F B6 4E 04    \
         85 C9    74 ??    83 E9 01    74 ??    83 E9 03    74 ??";
    const UPDATE_HOLDER_SIG: &str = "48 8B 02    48 85 C0    74 15    83 7A 08 00    7E 0F    48 81 C1 A0 40 00 00    48 8B D0    E9";
    const CASTER_MASK_SIG: &str = "84 C0    B9 00 00 00 40    0F 44 ??";
    fn sig(tag: &'static str, signature: &'static str) -> SignatureHook {
        SignatureHook { tag, signature, offset: 0 }
    }
    fn not_applied() {
        log_error("rt: scene capture not applied, ray tracing off -- see the lines above");
    }
    let (Some(record), Some(alloc), Some(draw)) = (
        find(module, &sig("rt (constant record)", RECORD_CB_SIG)),
        find(module, &sig("rt (constant allocation)", ALLOC_CB_SIG)),
        find(module, &sig("rt (draw)", DRAW_SIG)),
    ) else {
        return not_applied();
    };
    // MOV RAX,[g_CurCBMapped] at +0x3b; MOV RAX,[g_CBForNextRecord] at +0x42.
    let mapped = rip_target(alloc + 0x3b, 3, 7);
    let next = rip_target(record + 0x42, 3, 7);
    let hooked = hook_at(module, "rt (constant record)", record, move |ctx| unsafe { record_constants(ctx, mapped, next) })
        && hook_at(module, "rt (draw)", draw, |ctx| {
            #[cfg(feature = "autotest")]
            unsafe {
                lights::census_draw(ctx.rcx as usize)
            };
            if tracing() {
                unsafe { capture(ctx.rcx as usize, ctx.rdx as usize) };
            }
        });
    CAPTURING.store(hooked, Relaxed);
    if !hooked {
        // The constant hook may be in without the draw hook: with every
        // effect off it copies nothing.
        switch_on(false, false, false);
        return not_applied();
    }
    // Without both, the grass shaders' draws stay out of the scene.
    if grass_shadows::find_identity(module)
        && let Some(update) = find(module, &sig("rt (instance records)", UPDATE_HOLDER_SIG))
    {
        hook_at(module, "rt (instance records)", update, |ctx| {
            if tracing() && groups_traced() {
                unsafe { record_group(ctx) };
            }
        });
    }
    // Without it every mesh stops the sun's rays on every map.
    if let Some(mask) = find(module, &sig("rt (caster mask)", CASTER_MASK_SIG)) {
        hook_at(module, "rt (caster mask)", mask, capture::begin_casters);
    }
    // Without the palette hook, static meshes still trace and skinned draws find no palette.
    skin::hook(module);
    water::install(module);
    follow_switches_over_ao_option(module);
    shadow::install(module);
    log("rt: scene capture applied");
}
