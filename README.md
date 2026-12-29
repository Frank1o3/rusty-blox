# rusty-blox

`rusty-blox` is the desktop client and bootstrapper for `roblox-runtime`.
It owns APK discovery/import, managed files, host window creation and desktop
input forwarding.

Run `rusty-blox` with no arguments (or `cargo run --release`) to open the
launcher. The Home screen can download or update Roblox; **Play Roblox** saves
the current options and starts the client. Settings, sessions, and FastFlags
are available in the launcher, so normal startup does not require CLI flags.

`roblox-runtime` owns Android compatibility, game startup, Android input
translation and graphics backend selection. The client supplies the runtime
with the APK/native-library locations, data and cache paths, configuration and
a renderable host surface. The runtime does not discover APKs or create the
client's top-level window.

The current binary accepts a base APK path, reuses its managed installation,
or looks for Sober's x86-64 `base.apk` and `split_config.x86_64.apk`, then
copies them and extracts `lib/x86_64/*.so` from the APK set into
`$XDG_DATA_HOME/rusty-blox/roblox` (or `~/.local/share/rusty-blox/roblox`).
Unchanged APK source files are reused on later starts.
Run `rusty-blox --update-apk` to install Sober's current x86-64 build when
Sober is installed. Otherwise it downloads the latest x86-64 build from
APKPure. Both sources are checked against Roblox's pinned APK signing
certificate before they can replace the managed installation. Roblox does not
provide a public generic Android APK download endpoint; use `--import-sober` to
explicitly refresh from Sober, or supply an APK path.
The client builds a `RuntimeConfig` from those managed APK, library, data and
cache paths, prepares Android filesystem and asset views, then creates a winit
window on X11 or Wayland. For Wayland it owns a `wl_egl_window` for as long as
the runtime surface is installed. It asks the runtime to map the engine, run
its deferred constructors, initialise JNI and GameActivity, perform the
app-bridge startup calls, and deliver the first surface. Resize events update
both the host EGL window and Roblox's surface callbacks. Mouse, a mapped
keyboard subset, and committed text for focused Roblox text boxes are
forwarded to the runtime. A manual release-build run on 2026-11-15 reached an
experience and ran it. The equivalent debug build was reported to fail during
game loading; that difference has not been diagnosed. Shutdown remains rough:
the observed release process exited with SIGSEGV.

Pass a base APK as the positional argument, use Sober's installed build, or run
`--update-apk`. Use `--import-sober` to refresh an existing managed build from
Sober. The client also accepts `--fast-flags FILE` and `--client-settings FILE`
and passes those inputs in `RuntimeConfig`. The General tab's host-libc checkbox
opts into the ABI-unsafe diagnostic symbol resolver; it is off by default.

Without `--fast-flags`, the client loads `fast-flags.json` beside its settings
file (`$XDG_CONFIG_HOME/rusty-blox`, or `~/.config/rusty-blox`). The FastFlags
tab edits that JSON directly. The Game tab's in-game frame target is independent
of Vulkan's presentation mode: the game can target 110 FPS while Mailbox with
VSync presents at the display refresh rate (60 Hz on a 60 Hz display). The Game
tab saves its target to Roblox's settings XML and the target-FPS FastFlag.
FastFlags changes are saved by the Settings window; the running client does not write its startup snapshot
back on exit. The Game tab exposes common Roblox settings as checkboxes
and sliders backed by `data/files/appData/GlobalBasicSettings_13.xml`, without
launching Roblox.
The client uses `StartScreenSize` for its initial window size, limited to fit
the display. On X11 it requests a floating dialog window; on Wayland, the
compositor controls whether the window floats or tiles.
Focused Roblox text boxes support Ctrl+A, Ctrl+C, Ctrl+X, and Ctrl+V; the system
clipboard uses `wl-clipboard`, `xclip`, or `xsel` when available.
Linux controllers are discovered through `/dev/input/js*` and support common
Xbox and PlayStation button and stick layouts. The current Roblox build requires
a controller type integer, but its Xbox/PlayStation glyph ordinals are not
published; the client uses type `0` by default, so button prompts may show the
wrong controller brand while input still works. Set `RUSTY_BLOX_GAMEPAD_TYPE`
to try a different integer. Set `RUSTY_BLOX_GAMEPAD=0` to disable controller
input. The desktop event pump runs host maintenance work every 16 ms when idle
and every 8 ms with a connected controller, independently of the game's frame
target; the target is consumed by Roblox and graphics presentation.

Before Roblox starts, the runtime keeps the newest ten Roblox log files and ten
`memProfStorage*.json` files, then removes empty directories under its data and
cache roots. It leaves `rbx-storage` directories, content blobs, database files,
settings, and session data intact.

Open the launcher and use the Sessions tab to create a named login profile.
Select it and use **Save & Play** to save it as the default for later launches.
A new profile signs in through Roblox on its first launch and saves its cookies
when the client exits. `--session NAME` overrides the selected profile for one
launch. If no profile is selected and exactly one profile has saved cookies,
`--launch` selects it automatically. For older profiles that have cookies but
no saved account identity, the runtime asks Roblox's authenticated-user API for
the minimal identity needed at app startup and stores that identity alongside
the profile. For this identity lookup, the cookie goes only to Roblox's fixed
HTTPS endpoint and is never logged. An expired or invalid cookie falls through
to Roblox's normal login screen. `--settings` is still available to open the
same launcher explicitly. Only one Roblox process can run at a time because the engine and
JNI state are process-global.

Roblox website server joins are routed through the running client's
`Game.launch` message. The bridge keeps the place, selected server,
private-server access, launch data, and join-attempt fields that the client
recognizes, drops the one-time desktop browser ticket, and keeps the client's
`gameInstanceId` field name. Zword analysis found that the previous mapping to
`gameId` caused the client to reject `Game.launch` with an unexpected-key
error. Logs record the place and payload keys only, and the corrected WebView
route needs another live join. After Roblox reports an experience start, the
host reports every 30 seconds until a game-loaded callback includes a nonzero
place id; Roblox also sends place-zero callbacks for Home/app-shell transitions.
Use the Roblox client log's `FLog::Network` and `GameJoinLoadTime` records to see
where the engine-side handshake stopped. A host publish-return line alone does
not confirm that Roblox accepted the message; an in-app Home join is a separate
path.

Engine ELF loading and the primary JavaVM/`JNI_OnLoad` path use Rust. The runtime
also builds a companion C++ JNI VM and still owns many Android, GameActivity,
service, and audio hooks in C++; runtime and client builds therefore still
require the runtime's CMake/Clang toolchain. This is an active migration, not a
Rust-only build yet. The OpenGL ES swap interval
can be set to off (0), on (1), or adaptive (-1, if the host driver supports it).
These settings apply on the next launch. The General tab also has independent
log category checkboxes for base, runtime, JNI/JNI VM, linker, stubs, input,
WebView, and session messages. Base and runtime messages are enabled by default.
The General tab can enable shader capture at startup. While Roblox runs,
press **F8** to toggle capture; the window title shows whether it is active.
Vulkan shader modules are saved as raw SPIR-V files in
`~/.local/share/rusty-blox/shaders` (or `$XDG_DATA_HOME/rusty-blox/shaders`).
Files use a capture sequence and content hash because Vulkan shader modules do
not carry Roblox shader names. The binaries are compiled SPIR-V; they do not
contain the original GLSL/HLSL source or shader replacement behavior.
On OpenGL ES runs, the same toggle saves the source passed to `glShaderSource`
as stage-suffixed `.vert`, `.frag`, `.comp`, or related GLSL files, with an
`opengl-shader-capture.jsonl` index. OpenGL ES source is useful for inspection,
but may use different semantics and interfaces from the Vulkan shader; it must
be made Vulkan-compatible before compiling replacement SPIR-V.
The runtime also writes a per-run `pipeline-capture-*.jsonl` while capture is active. Its
records connect newly captured module files to successful graphics or compute
pipelines, including shader stage, entry point, and graphics render-pass handle.
It also writes `pipeline-usage-*.jsonl` batches with draw, indexed-draw, and
compute-dispatch counts for submitted command buffers. These counts help rank
which captured pipelines are exercised; they are not GPU timings and do not
include the actual images and buffers bound to descriptor sets. Disable capture
with **F8** after a session to flush the final partial batch. For a useful
pipeline-to-usage link, enable capture in Settings before starting Roblox, keep
it on while entering and playing an experience, then press **F8** to stop and
flush the data.
Run `python3 tools/analyze_vulkan_shaders.py` to produce decompiled GLSL,
SPIR-V assembly, reflection JSON for declared inputs/outputs and resources, and
a ranked static-cost inventory plus `pipeline-usage.csv` in the shader
directory's `analysis/` folder.
The ranking counts image reads/samples and writes plus static arithmetic and
control flow as a triage aid; it is not a GPU timing profile.
The analyzer requires `spirv-dis` and Khronos `spirv-cross` on `PATH`; pass
`--spirv-cross /path/to/spirv-cross` if needed.
This reports declared bindings; it does not yet record the actual descriptor
images/buffers bound at each draw.
Shader packs can be placed in `~/.local/share/rusty-blox/shaderpacks/opengl`
and `~/.local/share/rusty-blox/shaderpacks/vulkan`, then selected in Settings.
Packs are ZIP files with a `shaderpack.json` manifest and digest-keyed
replacements. They are loaded in memory and applied when Roblox submits a
matching shader. See [docs/shaderpacks.md](docs/shaderpacks.md) for the format
and compatibility requirements. Pack changes apply on the next client launch.
The WASD option
lets the most recently pressed key win when opposite directions are held; when
it is released, a still-held opposite key resumes immediately.

## Mini FastFlags list for low end devices

```json
{
  "FFlagDebugGraphicsPreferVulkan": true,
  "DFFlagDebugRenderForceTechnologyVoxel": true,
  "DFFlagDebugPauseVoxelizer": false,
  "DFIntCSGLevelOfDetailSwitchingDistance": 50,
  "DFIntCSGLevelOfDetailSwitchingDistanceL12": 75,
  "DFIntCSGLevelOfDetailSwitchingDistanceL23": 100,
  "DFIntCSGLevelOfDetailSwitchingDistanceL34": 150,
  "DFIntDebugFRMQualityLevelOverride": 1,
  "DFIntTaskSchedulerTargetFps": 120,
  "FFlagDisablePostFx": true,
  "FIntDebugForceMSAASamples": 0,
  "FIntFRMMaxGrassDistance": 0,
  "FIntFRMMinGrassDistance": 0,
  "FIntRenderGrassDetailStrands": 0,
  "FIntRenderGrassHeightScaler": 0,
  "FIntRenderLocalLightFadeInMs": 0,
  "FIntRenderLocalLightUpdatesMax": 1,
  "FIntRenderLocalLightUpdatesMin": 1,
  "FIntRenderShadowIntensity": 0,
  "DFFlagUseVisBugChecks": true,
  "DFFlagRenderBeamOcclusionCulling": true,
  "DFFlagRenderEmitterOcclusionCulling": true,
  "DFFlagRenderFastClusterOcclusionCulling4": true,
  "FFlagLightOcclusionCull5": true,
  "FFlagRenderEnableGlobalInstancingGPUWhitelistAndroid": true,
  "DFIntPerformanceControlTextureQualityBestUtility": -1,
  "FFlagAutomaticDRS4": true,
  "FFlagAutomaticDRSUseGpuTime2": true,
  "FFlagAutomaticDRSEnableLowDPI": true,
  "FFlagRenderDynamicResolutionScale12": true,
  "FFlagNewLightAttenuation3": true
}
```

For development, `./dev.sh` replaces `rusty-blox.log` with the combined output
while also showing it in the terminal. Enable host-libc in Settings to use the
ABI-unsafe diagnostic resolver for that run.


## License

Rusty Blox is licensed under **GPL-3.0-or-later**. See [LICENSE](LICENSE) for the full license text and [docs/provenance-audit.md](docs/provenance-audit.md) for the recorded third-party code provenance and attribution notes.

## Contributing and community

Read [CONTRIBUTING.md](CONTRIBUTING.md), the [Code of Conduct](CODE_OF_CONDUCT.md), and [SECURITY.md](SECURITY.md) before participating or reporting an issue.
