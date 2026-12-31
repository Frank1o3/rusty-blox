# Pointer input architecture

## State and transitions

`src/input.rs` owns separate state for the Roblox capture request, window
focus, desired pointer ownership, Winit's applied capture mode, input routing,
host cursor visibility, and the virtual cursor. Camera and UI routing updates
do not request a new OS capture. A capture attempt is made once per ownership
transition. Focus loss requests a release; focus restoration requests one
acquisition if Roblox still wants capture. Mouse buttons do not change pointer
ownership or motion setup.

The current Roblox bridge exposes `nativeGetMainWindowIsMouseLockedCenter` as
its ownership request and focused text-box state as its UI signal. While the
game requests capture, text-box focus selects `VirtualUiPointer`; otherwise it
selects `CameraLook`. When Roblox requests an unlocked pointer, or the host
loses focus, routing becomes `FreePointer` and capture is released. There is no
generic Roblox camera-versus-UI signal in the current bridge, so other UI
interactions that Roblox marks unlocked use the free pointer route.
Roblox exposes the lock value as a getter rather than a change callback, so the
host maintenance pass reads it every 16 ms. A connected controller can wake the
event loop every 8 ms for gamepad input without doubling the JNI, text-overlay,
session, and GC maintenance work. Cursor-grab calls happen only when the
resulting desired ownership changes.

The logical pointer starts at the window center after the first successful
capture. Relative UI motion updates it with floating-point coordinates and
clamps it to the current physical window bounds. Mouse buttons and wheel events
use the coordinate associated with the active route. Hardware cursor movement
is not warped to the center.

## Linux backends

The project currently uses Winit 0.30.13. Its Wayland implementation binds
`zwp_relative_pointer_manager_v1` when the compositor advertises it, and maps
relative events to `DeviceEvent::MouseMotion` using `dx_unaccel` and
`dy_unaccel`. The app checks that registry global once when installing a
Wayland surface. It requests a persistent locked pointer when relative motion
is available. Without the global it starts with a persistent confined pointer
and uses cursor movement as the bounded fallback. Pointer constraints keep the
locked or confined request persistent until release; they do not require
periodic center warps. See the [relative pointer protocol](https://wayland.app/protocols/relative-pointer-unstable-v1)
and [pointer constraints protocol](https://wayland.app/protocols/pointer-constraints-unstable-v1).

Winit 0.30.13 does not expose the accelerated Wayland `dx`/`dy` pair alongside
the unaccelerated values; it emits only `dx_unaccel`/`dy_unaccel`. Its X11
backend does not support `CursorGrabMode::Locked`, so this app uses a persistent
confined grab there. Winit's XInput2 `MouseMotion` path reads raw valuators,
which are independent of the visible pointer's accelerated position. Camera
look uses those relative events even though the absolute pointer is confined.

The accelerated Wayland deltas are not available through Winit's public event
API. A separate Wayland connection cannot reuse Winit's private `wl_pointer`
and `wl_surface` objects, so it cannot simply add a second listener for the
same focused pointer. A complete direct path would need a Winit backend change
or maintained fork, plus event-loop integration for the extra stream. Winit
already supplies the unaccelerated source used for captured camera input, so
maintaining that additional backend path is not justified for this preference
alone.

The **System accelerated** preference uses Winit cursor movement for the
virtual UI pointer on X11. Camera look keeps the unaccelerated relative source
because Winit exposes no accelerated relative delta on either supported Linux
backend. On Wayland, the locked pointer also suppresses absolute pointer-motion
events, so the app reports an unaccelerated fallback for captured UI routing.
The app does not change desktop pointer settings.

## Precision and scaling

Winit device deltas stay `f64` through routing and sensitivity scaling; the
existing Roblox JNI bridge accepts `f32`, so conversion happens only at that
boundary. Wayland relative deltas use surface-local coordinates and are
converted to physical window pixels with Winit's scale factor. X11 XI2 raw
values remain in device units and are not multiplied by the display scale.
The configurable mouse sensitivity multiplier is independent of reported DPI.

Unaccelerated motion is not necessarily a hardware event stream. The Wayland
protocol describes it as motion before acceleration and other transformations,
and explicitly says it does not represent raw device events. Under libinput,
unaccelerated coordinates remain device units; device DPI metadata may be
missing and runtime DPI changes are generally not discoverable. See libinput's
[relative motion normalization notes](https://wayland.freedesktop.org/libinput/doc/latest/normalization-of-relative-motion.html).
The app therefore does not assume a fixed DPI or claim to detect the G102's
active hardware DPI setting.

## Diagnostics and verification

Enable **Input** under General → Log categories to record state transitions,
capture acquisition/release counts, backend, selected motion source, protocol
availability, fallback reasons, and accepted mouse-button events. Set
`RUSTY_BLOX_INPUT_TRACE=1` when launching the app to enable the same trace for
one session without changing saved settings. Mouse-motion events themselves
are not logged.

The installed Roblox build exposes `nativeGetMainWindowIsMouseLockedCenter`.
Inspection of this JNI export shows it reads the current center-lock behavior;
it does not report whether the camera is in first person. The engine contains
`CameraMode`, `CameraMinZoomDistance`, `CameraMaxZoomDistance`, and
`FirstPersonTransition` reflection metadata, but this build exposes no native
host API for reading the live local player or camera state. A direct internal
object hook would depend on private, build-specific object layout and lifetime,
so it is not used as a capture signal. The current capture request therefore
continues to follow Roblox's exported mouse-lock state.

`cargo test --bin rusty-blox` covers the ownership transitions, no-recapture
camera/UI route changes, focus release/reacquisition, failed acquisition
suppression, precision-preserving cursor accumulation, bounds, and backend
source selection. These tests do not replace interactive checks. First-person
camera continuity, ADS, Roblox zoom unlock/relock, actual UI selection, high
polling-rate delivery, 8000-DPI behavior, and accelerated/unaccelerated feel
still require a Roblox session and physical-device testing on Wayland and X11.
