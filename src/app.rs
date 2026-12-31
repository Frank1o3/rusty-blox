use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::host_window::SurfaceOwner;
use crate::input::{
    AppliedPointerCapture, CaptureAction, HostCursorVisibility, InputRoutingMode, InputState,
    MotionSource, MouseAcceleration, PointerBackend,
};
use crate::join_watchdog::{JoinWatchEvent, JoinWatchdog};
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::{DeviceEvent, ElementState, Ime, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow};
use winit::keyboard::{KeyCode, ModifiersState, PhysicalKey};
use winit::platform::wayland::WindowAttributesExtWayland;
use winit::platform::x11::{WindowAttributesExtX11, WindowType};
use winit::window::{CursorGrabMode, Window, WindowId};

const WINDOW_APP_ID: &str = "com.franka1oa3.rusty-blox";

#[derive(Default)]
struct InputNatives {
    mouse_move: Option<*mut std::ffi::c_void>,
    mouse_button: Option<*mut std::ffi::c_void>,
    mouse_wheel: Option<*mut std::ffi::c_void>,
    key_event: Option<*mut std::ffi::c_void>,
}

pub(crate) struct ClientApp {
    config: Option<roblox_runtime::RuntimeConfig>,
    asset_dir: PathBuf,
    session_dir: Option<PathBuf>,
    window: Option<Window>,
    surface_owner: Option<SurfaceOwner>,
    engine: Option<roblox_runtime::LoadedEngine>,
    input_natives: InputNatives,
    gamepad: Option<crate::gamepad::GamepadHost>,
    game_activity: Option<i64>,
    failure: Option<String>,
    cursor: (f64, f64),
    modifiers: ModifiersState,
    input_state: InputState,
    cursor_rebase_pending: bool,
    pressed_mouse_buttons: HashSet<i32>,
    cursor_visible_applied: Option<bool>,
    input_diagnostics: bool,
    last_motion_source: Option<MotionSource>,
    textbox_focused: bool,
    text_generation: Option<u32>,
    text_value: String,
    text_cursor: usize,
    text_selection_anchor: Option<usize>,
    forwarded_keys: HashMap<i32, i32>,
    movement_pressed: Vec<KeyCode>,
    movement_active: [Option<KeyCode>; 2],
    settings: crate::settings::Settings,
    game_mode: Option<crate::desktop::GameMode>,
    discord_presence: Option<crate::desktop::DiscordPresence>,
    webview: Option<crate::webview::WebViewHost>,
    join_watchdog: JoinWatchdog,
    next_join_watchdog_poll: Instant,
    next_host_maintenance: Instant,
}

impl ClientApp {
    pub(crate) fn new(
        config: roblox_runtime::RuntimeConfig,
        asset_dir: PathBuf,
        settings: crate::settings::Settings,
    ) -> Self {
        eprintln!("rusty-blox: embedded WebKitGTK web view host enabled");
        let session_dir = config
            .session
            .as_ref()
            .map(|session| session.directory().to_path_buf());
        let input_diagnostics = settings
            .log_categories
            .iter()
            .any(|category| category == "input")
            || crate::input::diagnostics_enabled_by_environment();
        Self {
            config: Some(config),
            asset_dir,
            session_dir,
            window: None,
            surface_owner: None,
            engine: None,
            input_natives: InputNatives::default(),
            gamepad: None,
            game_activity: None,
            failure: None,
            cursor: (0.0, 0.0),
            modifiers: winit::keyboard::ModifiersState::empty(),
            input_state: InputState::new(1, 1),
            cursor_rebase_pending: false,
            pressed_mouse_buttons: HashSet::new(),
            cursor_visible_applied: None,
            input_diagnostics,
            last_motion_source: None,
            textbox_focused: false,
            text_generation: None,
            text_value: String::new(),
            text_cursor: 0,
            text_selection_anchor: None,
            forwarded_keys: HashMap::new(),
            movement_pressed: Vec::new(),
            movement_active: [None, None],
            settings,
            game_mode: None,
            discord_presence: None,
            webview: None,
            join_watchdog: JoinWatchdog::default(),
            next_join_watchdog_poll: Instant::now(),
            next_host_maintenance: Instant::now(),
        }
    }

    pub(crate) fn take_failure(&mut self) -> Option<String> {
        self.failure.take()
    }
}

impl ClientApp {
    fn observe_join_progress(&mut self) {
        let now = Instant::now();
        if now < self.next_join_watchdog_poll {
            return;
        }
        self.next_join_watchdog_poll = now + Duration::from_secs(1);
        let starts = roblox_runtime::jni::game_activity::experiences_started();
        let loads = roblox_runtime::jni::game_activity::games_loaded();
        for event in self.join_watchdog.observe(starts, loads, now) {
            match event {
                JoinWatchEvent::ExperienceStarted { count } => {
                    eprintln!("[runtime] Roblox experience-start callback observed (count {count})")
                }
                JoinWatchEvent::GameLoaded { count } => eprintln!(
                    "[runtime] Roblox game-loaded callback observed (count {count}, place {})",
                    roblox_runtime::jni::game_activity::last_place()
                ),
                JoinWatchEvent::StillWaiting { seconds } => eprintln!(
                    "[runtime] no Roblox game-loaded callback {seconds}s after experience start; inspect the Roblox client log's FLog::Network and GameJoinLoadTime entries"
                ),
            }
        }
    }

    fn launch(&mut self, event_loop: &ActiveEventLoop) -> Result<(), String> {
        // Use Roblox's saved StartScreenSize as the initial window dimensions.
        // The compositor still decides whether the toplevel floats or tiles.
        let base = configured_start_size(
            &self
                .config
                .as_ref()
                .ok_or("runtime config already consumed")?
                .data_dir,
        )
        .unwrap_or_else(|| PhysicalSize::new(1280, 720));
        let size = event_loop
            .primary_monitor()
            .map(|monitor| {
                let available = monitor.size();
                let scale = ((available.width.saturating_sub(64) as f64 / base.width as f64)
                    .min(available.height.saturating_sub(96) as f64 / base.height as f64))
                .min(1.0);
                PhysicalSize::new(
                    (base.width as f64 * scale).round().max(1.0) as u32,
                    (base.height as f64 * scale).round().max(1.0) as u32,
                )
            })
            .unwrap_or(base);
        let attributes = Window::default_attributes()
            .with_title("Roblox")
            .with_resizable(true)
            .with_maximized(false)
            .with_inner_size(size)
            // Dialog toplevels are normally placed as floating windows by
            // X11 window managers. Wayland compositors do not expose a
            // standardized client request to force floating placement.
            .with_x11_window_type(vec![WindowType::Dialog]);
        let attributes =
            WindowAttributesExtX11::with_name(attributes, WINDOW_APP_ID, WINDOW_APP_ID);
        let attributes =
            WindowAttributesExtWayland::with_name(attributes, WINDOW_APP_ID, WINDOW_APP_ID);
        let window = event_loop
            .create_window(attributes)
            .map_err(|error| format!("create host window: {error}"))?;
        // Some window managers restore their previous size after applying the
        // initial attributes. Reassert the requested client size once mapped.
        window.set_maximized(false);
        let _ = window.request_inner_size(size);
        window.set_ime_allowed(true);
        let size = window.inner_size();
        self.input_state.set_window_size(size.width, size.height);
        self.input_state
            .set_absolute_cursor((self.cursor.0, self.cursor.1));
        self.cursor_visible_applied = Some(true);
        let owner = crate::host_window::SurfaceOwner::install(&window, size)?;
        self.window = Some(window);
        self.surface_owner = Some(owner);
        if self.input_diagnostics {
            let relative = self
                .surface_owner
                .as_ref()
                .map(|owner| match owner.relative_pointer_available() {
                    Some(true) => "available",
                    Some(false) => "unavailable",
                    None if owner.pointer_backend() == PointerBackend::Wayland => "not reported",
                    None => "not applicable",
                })
                .unwrap_or("unknown");
            eprintln!(
                "[input] backend initialized backend={:?} relative_pointer={relative}",
                self.pointer_backend(),
            );
        }
        self.log_motion_source_change("window backend initialized");
        let config = self
            .config
            .take()
            .ok_or("runtime config already consumed")?;
        let backend = config
            .prepare_graphics()
            .map_err(|error| format!("prepare graphics: {error}"))?;
        self.game_mode = Some(crate::desktop::GameMode::register(self.settings.gamemode));
        self.discord_presence = Some(crate::desktop::DiscordPresence::connect(
            self.settings.discord_presence,
            &self.settings.discord_application_id,
        ));
        println!(
            "Host window ready: {}x{} ({backend:?})",
            size.width, size.height
        );

        let mut engine = config
            .load_engine()
            .map_err(|error| format!("map libroblox.so: {error}"))?;
        engine
            .prepare_before_constructors()
            .map_err(|error| format!("prepare engine storage: {error}"))?;
        engine
            .run_constructors()
            .map_err(|error| format!("run engine constructors: {error}"))?;
        let jni_version = engine
            .initialize_jni()
            .map_err(|error| format!("initialize engine JNI: {error}"))?;
        println!("JNI_OnLoad returned 0x{jni_version:x}");

        engine
            .prepare_startup_directories()
            .map_err(|error| format!("set Roblox startup directories: {error}"))?;

        let settings = crate::client_settings::load(
            config.options.client_settings.as_deref(),
            &config.cache_dir,
            &config.fast_flags,
        )?;
        engine
            .install_startup_bootstrap(settings, config.fast_flags.to_string())
            .map_err(|error| format!("install GameActivity bootstrap: {error}"))?;

        let internal = crate::startup::config_path(&config, "files");
        let external = crate::startup::config_path(&config, "external");
        if !roblox_runtime::android::looper::prepare_for_current_thread() {
            return Err("prepare Android looper for the GameActivity thread failed".into());
        }
        let game_activity = engine
            .initialize_game_activity(&internal, &internal, &external, size.width, size.height)
            .map_err(|error| format!("initialize GameActivity: {error}"))?;
        println!("GameActivity initialized; handle={game_activity}");
        crate::startup::initialize_client(&engine, &config, &self.asset_dir, game_activity, size)?;
        roblox_runtime::webview::arm(&engine);
        roblox_runtime::permissions::arm(|name| engine.symbol(name));
        self.input_natives = InputNatives {
            mouse_move: engine
                .symbol("Java_com_roblox_engine_jni_NativeInputInterface_nativePassMouseMove"),
            mouse_button: engine
                .symbol("Java_com_roblox_engine_jni_NativeInputInterface_nativePassMouseButton"),
            mouse_wheel: engine
                .symbol("Java_com_roblox_engine_jni_NativeInputInterface_nativePassMouseWheel"),
            key_event: engine
                .symbol("Java_com_roblox_engine_jni_NativeGLInterface_nativePassKeyEvent"),
        };
        self.gamepad = Some(crate::gamepad::GamepadHost::new(&engine));
        self.engine = Some(engine);
        self.game_activity = Some(game_activity);
        Ok(())
    }
}

impl Drop for ClientApp {
    fn drop(&mut self) {
        if let Some(gamepad) = &mut self.gamepad {
            gamepad.disconnect_all();
        }
        if let Some(handle) = self.game_activity {
            if let Err(error) = roblox_runtime::jni::game_activity::window_focus(handle, false) {
                eprintln!("rusty-blox: GameActivity lost-focus callback failed: {error}");
            }
            for native in [
                "onPauseNative",
                "onSurfaceDestroyedNative",
                "onStopNative",
                "terminateNativeCode",
            ] {
                if let Err(error) = roblox_runtime::jni::game_activity::lifecycle(handle, native) {
                    eprintln!(
                        "rusty-blox: GameActivity {native} shutdown callback failed: {error}"
                    );
                }
            }
        }
        if let Some(engine) = &self.engine
            && let Some(session_dir) = &self.session_dir
            && let Err(error) = roblox_runtime::session::save(engine, session_dir)
        {
            eprintln!("rusty-blox: could not save Roblox session: {error}");
        }
        roblox_runtime::graphics::clear_surface();
        drop(self.engine.take());
        drop(self.surface_owner.take());
        drop(self.window.take());
    }
}

impl winit::application::ApplicationHandler for ClientApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() || self.failure.is_some() {
            return;
        }
        if let Err(error) = self.launch(event_loop) {
            self.failure = Some(error);
            event_loop.exit();
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => {
                event_loop.exit();
            }
            WindowEvent::Focused(focused) => {
                let was_focused = self.input_state.focused();
                let previous_route = self.input_state.routing();
                if was_focused && !focused {
                    self.clear_movement_keys(event_loop);
                    self.clear_forwarded_keys(event_loop);
                    self.clear_mouse_buttons(event_loop);
                }
                self.input_state.set_focus(focused);
                if was_focused != focused {
                    self.log_input_transition(if focused {
                        "window focus restored"
                    } else {
                        "window focus lost"
                    });
                }
                self.reconcile_pointer_capture(event_loop, "window focus changed");
                self.log_route_change(previous_route, "window focus changed");
                self.update_system_cursor_visibility();
            }
            WindowEvent::CursorEntered { .. } | WindowEvent::CursorLeft { .. } => {}
            WindowEvent::ModifiersChanged(modifiers) => self.modifiers = modifiers.state(),
            WindowEvent::CursorMoved { position, .. } => {
                let next = (position.x, position.y);
                let delta = (next.0 - self.cursor.0, next.1 - self.cursor.1);
                self.cursor = next;
                self.input_state.set_absolute_cursor(next);
                if self.cursor_rebase_pending {
                    self.cursor_rebase_pending = false;
                    return;
                }
                match self.motion_source() {
                    MotionSource::AbsolutePointer => {
                        self.forward_mouse_move(next, delta, event_loop);
                    }
                    MotionSource::CursorMovedAccelerated => {
                        let delta = (
                            delta.0 * self.mouse_sensitivity(),
                            delta.1 * self.mouse_sensitivity(),
                        );
                        let position = match self.input_state.routing() {
                            InputRoutingMode::CameraLook => self.input_state.mouse_position(),
                            InputRoutingMode::VirtualUiPointer => {
                                self.input_state.move_virtual_cursor(delta)
                            }
                            InputRoutingMode::FreePointer => next,
                        };
                        self.forward_mouse_move(position, delta, event_loop);
                    }
                    MotionSource::RelativeUnaccelerated
                    | MotionSource::RelativeUnacceleratedFallback => {}
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                if let Some(button) = android_mouse_button(button) {
                    let down = state == ElementState::Pressed;
                    let should_forward = if down {
                        self.pressed_mouse_buttons.insert(button)
                    } else {
                        self.pressed_mouse_buttons.remove(&button)
                    };
                    if should_forward {
                        if self.input_diagnostics {
                            eprintln!(
                                "[input] mouse button event button={button:?} down={down} game_request={} desired={:?} applied={:?} route={:?}",
                                self.input_state.game_requests_capture(),
                                self.input_state.desired_ownership(),
                                self.input_state.applied_capture(),
                                self.input_state.routing(),
                            );
                        }
                        let position = self.mouse_position();
                        self.forward_mouse_button(position, down, button, event_loop);
                    }
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let vertical = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y,
                    MouseScrollDelta::PixelDelta(position) => (position.y / 40.0) as f32,
                };
                self.forward_mouse_wheel(self.input_state.mouse_position(), vertical, event_loop);
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if let PhysicalKey::Code(code) = event.physical_key {
                    if code == KeyCode::F8 {
                        if event.state == ElementState::Pressed {
                            let enabled = !self.settings.vulkan_shader_capture;
                            self.settings.vulkan_shader_capture = enabled;
                            roblox_runtime::graphics::set_shader_capture_enabled(enabled);
                            if let Some(window) = &self.window {
                                window.set_title(if enabled {
                                    "Roblox — shader capture ON (F8 to stop)"
                                } else {
                                    "Roblox — shader capture OFF (F8 to start)"
                                });
                            }
                        }
                        return;
                    }
                    if event.state == ElementState::Pressed {
                        if self.modifiers.alt_key() && code == KeyCode::F4 {
                            event_loop.exit();
                            return;
                        }
                        if self.modifiers.control_key() && self.text_shortcut(code) {
                            return;
                        }
                        self.editing_key(code);
                        // `Ime::Commit` covers composed input, but winit's
                        // ordinary key events also carry printable text. On
                        // desktop keyboard layouts that don't activate an IME,
                        // relying on `Ime::Commit` alone leaves Roblox's text
                        // box with no characters (the corresponding game key
                        // is intentionally suppressed below).
                        let text = event
                            .text
                            .as_deref()
                            .or_else(|| event.logical_key.to_text());
                        if roblox_runtime::jni::game_activity::focused_textbox().is_some() {
                            let characters = text
                                .map(|text| text.chars().filter(|ch| !ch.is_control()).count())
                                .unwrap_or(0);
                            eprintln!(
                                "[input] focused text key; printable characters={characters}"
                            );
                        }
                        if let Some(text) = text {
                            let printable: String = text
                                .chars()
                                .filter(|character| !character.is_control())
                                .collect();
                            self.commit_text(&printable);
                        }
                    }
                    let text_box_focused =
                        roblox_runtime::jni::game_activity::focused_textbox().is_some();
                    if text_box_focused
                        && (self.movement_active[0].is_some() || self.movement_active[1].is_some())
                    {
                        self.clear_movement_keys(event_loop);
                    }
                    let movement_key = use_custom_movement(
                        self.settings.wasd_last_pressed,
                        text_box_focused,
                        code,
                    );
                    if movement_key {
                        self.update_movement_key(code, event.state, event_loop);
                    } else if let (Some(key_code), Some(evdev_code)) =
                        (android_key_code(code), evdev_key_code(code))
                    {
                        self.forward_key(
                            event.state == ElementState::Pressed,
                            key_code,
                            evdev_code,
                            event
                                .logical_key
                                .to_text()
                                .and_then(|s| s.chars().next())
                                .map_or(0, |ch| ch as i32),
                            event.repeat,
                            event_loop,
                        );
                    } else if event.state == ElementState::Pressed {
                        eprintln!("[input] key not mapped: {code:?}");
                    }
                }
            }
            WindowEvent::Ime(Ime::Commit(text)) => self.commit_text(&text),
            WindowEvent::Ime(Ime::Enabled) => self.update_ime_cursor_area(),
            WindowEvent::Resized(size) if size.width > 0 && size.height > 0 => {
                self.input_state.set_window_size(size.width, size.height);
                let Some(owner) = &self.surface_owner else {
                    return;
                };
                if let Err(error) = owner.resize(size.width, size.height) {
                    self.failure = Some(error);
                    event_loop.exit();
                    return;
                }
                if let (Some(engine), Some(handle)) = (&self.engine, self.game_activity) {
                    let Some(assets) = self.asset_dir.to_str() else {
                        self.failure = Some("asset directory path is not UTF-8".into());
                        event_loop.exit();
                        return;
                    };
                    if let Err(error) =
                        engine.resize_surface(handle, assets, 1, size.width, size.height)
                    {
                        self.failure = Some(error.to_string());
                        event_loop.exit();
                    }
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        {
            crate::webview::WebViewHost::pump_events();
            if let Some(event) = roblox_runtime::webview::take_event() {
                match event {
                    roblox_runtime::webview::WebViewEvent::Open(request) => {
                        eprintln!("rusty-blox: delivering Roblox web view request to GTK");
                        if self.webview.is_none() {
                            match crate::webview::WebViewHost::new(self.session_dir.as_deref()) {
                                Ok(webview) => self.webview = Some(webview),
                                Err(error) => {
                                    eprintln!("rusty-blox: could not create web view: {error}")
                                }
                            }
                        }
                        if let Some(webview) = &self.webview {
                            webview.open(request);
                        }
                    }
                    roblox_runtime::webview::WebViewEvent::Close => {
                        if let Some(webview) = &self.webview {
                            webview.close();
                            self.focus_game_window();
                        } else {
                            eprintln!(
                                "rusty-blox: Roblox closed a web view before the host opened one"
                            );
                        }
                    }
                    roblox_runtime::webview::WebViewEvent::Join(url) => {
                        eprintln!(
                            "rusty-blox: forwarding Roblox WebView server join to the running client"
                        );
                        match self.engine.as_ref() {
                            Some(engine) => {
                                match roblox_runtime::deeplink::join_from_webview(engine, &url) {
                                    Ok(()) => {
                                        if let Some(webview) = &self.webview {
                                            webview.close();
                                            self.focus_game_window();
                                        }
                                    }
                                    Err(error) => eprintln!(
                                        "rusty-blox: could not join the selected server: {error}"
                                    ),
                                }
                            }
                            None => eprintln!(
                                "rusty-blox: cannot join a server before the Roblox engine is ready"
                            ),
                        }
                    }
                }
            }
        }
        if self.game_activity.is_some() {
            if let Some(gamepad) = &mut self.gamepad {
                gamepad.poll();
            }
            // An active gamepad needs an 8 ms input poll. Keep the other host
            // maintenance at its normal 16 ms cadence so controller support
            // does not double JNI, text-overlay, session, and GC polling.
            let now = Instant::now();
            if now >= self.next_host_maintenance {
                self.next_host_maintenance = now + Duration::from_millis(16);
                self.observe_join_progress();
                let _ = roblox_runtime::android::looper::poll_for_current_thread(0);
                self.refresh_text_focus();
                self.sync_text_overlay();
                self.sync_cursor_lock(event_loop);
                if let Some(engine) = &self.engine
                    && let Some(session_dir) = &self.session_dir
                {
                    roblox_runtime::session::flush_if_due(engine, session_dir);
                }
                roblox_runtime::gc_if_due();
            }
        }
        // This is a host maintenance/input-pump deadline, not a frame
        // scheduler. The runtime does not currently expose a render tick to
        // pace here, so tying wakeups to Roblox's FPS target only burns CPU.
        let poll_interval_ms = self
            .gamepad
            .as_ref()
            .map(crate::gamepad::GamepadHost::poll_interval_ms)
            .unwrap_or(16);
        event_loop.set_control_flow(ControlFlow::WaitUntil(
            std::time::Instant::now() + std::time::Duration::from_millis(poll_interval_ms),
        ));
    }

    fn device_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _device_id: winit::event::DeviceId,
        event: DeviceEvent,
    ) {
        if !self.input_state.focused() || !self.input_state.applied_capture().is_active() {
            return;
        }
        let DeviceEvent::MouseMotion { delta } = event else {
            return;
        };
        if !matches!(
            self.motion_source(),
            MotionSource::RelativeUnaccelerated | MotionSource::RelativeUnacceleratedFallback
        ) {
            return;
        }
        if self.input_state.note_relative_motion() && self.input_diagnostics {
            eprintln!(
                "[input] relative motion delivery observed backend={:?} selected={:?}",
                self.pointer_backend(),
                self.motion_source(),
            );
        }
        let scale = self.window.as_ref().map_or(1.0, |window| {
            self.surface_owner
                .as_ref()
                .map_or(1.0, |owner| owner.raw_mouse_scale(window.scale_factor()))
        });
        let sensitivity = self.mouse_sensitivity();
        let delta = (delta.0 * scale * sensitivity, delta.1 * scale * sensitivity);
        let position = match self.input_state.routing() {
            InputRoutingMode::CameraLook => self.input_state.mouse_position(),
            InputRoutingMode::VirtualUiPointer => self.input_state.move_virtual_cursor(delta),
            InputRoutingMode::FreePointer => return,
        };
        self.forward_mouse_move(position, delta, event_loop);
    }
}

impl ClientApp {
    fn focus_game_window(&self) {
        if let Some(window) = &self.window {
            // The Roblox browser is a separate GTK top-level. Hiding it does
            // not reliably return keyboard focus to the Winit game window on
            // every desktop compositor.
            window.focus_window();
        }
    }

    fn sync_text_overlay(&mut self) {
        let Some(owner) = self.surface_owner.as_mut() else {
            return;
        };
        if !self.textbox_focused {
            owner.hide_text_overlay();
            return;
        }
        let Some(info) = roblox_runtime::jni::game_activity::focused_textbox_info() else {
            owner.hide_text_overlay();
            return;
        };
        let scale = self.window.as_ref().map_or(1.0, Window::scale_factor);
        owner.update_text_overlay(&self.text_value, self.text_cursor, info, scale);
    }

    fn refresh_text_focus(&mut self) {
        let generation = roblox_runtime::jni::game_activity::textbox_generation();
        if self.text_generation == Some(generation) {
            return;
        }
        self.text_generation = Some(generation);
        let is_focused = roblox_runtime::jni::game_activity::focused_textbox().is_some();
        self.textbox_focused = is_focused;
        if is_focused {
            self.text_value = roblox_runtime::jni::game_activity::textbox_text();
            let state_generation = roblox_runtime::jni::game_activity::ime_state_generation();
            let selection = if state_generation != 0 {
                Some(roblox_runtime::jni::game_activity::ime_state_selection())
            } else {
                None
            };
            self.text_cursor = selection
                .map(|(_, end)| end.max(0) as usize)
                .unwrap_or_else(|| self.text_value.chars().count())
                .min(self.text_value.chars().count());
            self.text_selection_anchor = selection.and_then(|(start, end)| {
                let start = start.max(0) as usize;
                (start != end.max(0) as usize).then_some(start)
            });
            self.update_ime_cursor_area();
            eprintln!(
                "[input] text box focused; seeded {} characters",
                self.text_value.chars().count()
            );
        } else {
            self.text_value.clear();
            self.text_cursor = 0;
            self.text_selection_anchor = None;
        }
    }

    fn update_ime_cursor_area(&self) {
        let (Some(window), Some(info)) = (
            self.window.as_ref(),
            roblox_runtime::jni::game_activity::focused_textbox_info(),
        ) else {
            return;
        };
        window.set_ime_cursor_area(
            PhysicalPosition::new(info.x, info.y),
            PhysicalSize::new(info.width.max(1.0), info.height.max(1.0)),
        );
    }

    fn commit_text(&mut self, committed: &str) {
        self.refresh_text_focus();
        if roblox_runtime::jni::game_activity::focused_textbox().is_none() || committed.is_empty() {
            return;
        }
        if let Some((start, end)) = self.selection_range() {
            self.text_value
                .replace_range(self.char_byte_offset(start)..self.char_byte_offset(end), "");
            self.text_cursor = start;
            self.text_selection_anchor = None;
        }
        let byte_cursor = self.char_byte_offset(self.text_cursor);
        self.text_value.insert_str(byte_cursor, committed);
        self.text_cursor += committed.chars().count();
        self.send_text_to_engine();
        eprintln!(
            "[input] committed {} text characters; caret={}",
            committed.chars().count(),
            self.text_cursor
        );
    }

    fn editing_key(&mut self, code: KeyCode) {
        self.refresh_text_focus();
        if roblox_runtime::jni::game_activity::focused_textbox().is_none() {
            return;
        }
        let mut changed = false;
        if let Some((start, end)) = self.selection_range() {
            match code {
                KeyCode::Backspace | KeyCode::Delete => {
                    self.text_value.replace_range(
                        self.char_byte_offset(start)..self.char_byte_offset(end),
                        "",
                    );
                    self.text_cursor = start;
                    self.text_selection_anchor = None;
                    changed = true;
                }
                KeyCode::ArrowLeft | KeyCode::ArrowRight | KeyCode::Home | KeyCode::End => {
                    self.text_cursor = if matches!(code, KeyCode::ArrowLeft | KeyCode::Home) {
                        start
                    } else {
                        end
                    };
                    self.text_selection_anchor = None;
                }
                _ => return,
            }
            if changed
                || matches!(
                    code,
                    KeyCode::ArrowLeft | KeyCode::ArrowRight | KeyCode::Home | KeyCode::End
                )
            {
                self.send_text_to_engine();
            }
            return;
        }
        match code {
            KeyCode::ArrowLeft => {
                self.text_cursor = self.text_cursor.saturating_sub(1);
                self.text_selection_anchor = None;
            }
            KeyCode::ArrowRight => {
                self.text_cursor = (self.text_cursor + 1).min(self.text_value.chars().count());
                self.text_selection_anchor = None;
            }
            KeyCode::Home => {
                self.text_cursor = 0;
                self.text_selection_anchor = None;
            }
            KeyCode::End => {
                self.text_cursor = self.text_value.chars().count();
                self.text_selection_anchor = None;
            }
            KeyCode::Backspace if self.text_cursor > 0 => {
                self.text_cursor -= 1;
                let byte = self
                    .text_value
                    .char_indices()
                    .nth(self.text_cursor)
                    .unwrap()
                    .0;
                self.text_value.remove(byte);
                changed = true;
            }
            KeyCode::Delete if self.text_cursor < self.text_value.chars().count() => {
                let byte = self
                    .text_value
                    .char_indices()
                    .nth(self.text_cursor)
                    .unwrap()
                    .0;
                self.text_value.remove(byte);
                changed = true;
            }
            _ => return,
        }
        if changed
            || matches!(
                code,
                KeyCode::ArrowLeft | KeyCode::ArrowRight | KeyCode::Home | KeyCode::End
            )
        {
            self.send_text_to_engine();
        }
    }

    fn text_shortcut(&mut self, code: KeyCode) -> bool {
        self.refresh_text_focus();
        if roblox_runtime::jni::game_activity::focused_textbox().is_none() {
            return false;
        }
        match code {
            KeyCode::KeyA => {
                self.text_selection_anchor = Some(0);
                self.text_cursor = self.text_value.chars().count();
            }
            KeyCode::KeyC | KeyCode::KeyX => {
                if let Some((start, end)) = self.selection_range() {
                    let selected: String = self
                        .text_value
                        .chars()
                        .skip(start)
                        .take(end - start)
                        .collect();
                    if let Err(error) = clipboard_write(&selected) {
                        eprintln!("rusty-blox: clipboard copy failed: {error}");
                    }
                    if code == KeyCode::KeyX {
                        self.text_value.replace_range(
                            self.char_byte_offset(start)..self.char_byte_offset(end),
                            "",
                        );
                        self.text_cursor = start;
                        self.text_selection_anchor = None;
                        self.send_text_to_engine();
                    }
                }
            }
            KeyCode::KeyV => match clipboard_read() {
                Ok(text) => self.commit_text(&text),
                Err(error) => eprintln!("rusty-blox: clipboard paste failed: {error}"),
            },
            _ => return false,
        }
        true
    }

    fn selection_range(&self) -> Option<(usize, usize)> {
        let anchor = self.text_selection_anchor?;
        (anchor != self.text_cursor)
            .then_some((anchor.min(self.text_cursor), anchor.max(self.text_cursor)))
    }

    fn char_byte_offset(&self, index: usize) -> usize {
        self.text_value
            .char_indices()
            .nth(index)
            .map_or(self.text_value.len(), |(offset, _)| offset)
    }

    fn send_text_to_engine(&self) {
        let Some(engine) = self.engine.as_ref() else {
            return;
        };
        let cursor = self.text_cursor.min(i32::MAX as usize) as i32;
        if let Some(native) = engine.symbol(
            "Java_com_roblox_engine_jni_NativeGLInterface_syncTextboxTextAndCursorPosition2",
        ) {
            // SAFETY: this export belongs to the live loaded engine.
            if let Err(error) = unsafe {
                roblox_runtime::jni::game_activity::sync_textbox(native, &self.text_value, cursor)
            } {
                eprintln!("rusty-blox: synchronize text box failed: {error}");
            }
        } else {
            eprintln!("rusty-blox: text box synchronization native is missing");
        }
        if let Some(handle) = self.game_activity
            && let Err(error) = roblox_runtime::jni::game_activity::text_input(
                handle,
                &self.text_value,
                cursor,
                cursor,
            )
        {
            eprintln!("rusty-blox: GameActivity text update failed: {error}");
        }
    }

    fn sync_cursor_lock(&mut self, event_loop: &ActiveEventLoop) {
        let previous_route = self.input_state.routing();
        self.input_state.set_textbox_focus(self.textbox_focused);
        self.log_route_change(previous_route, "Roblox text focus changed");
        self.log_motion_source_change("input routing updated");
        if self.window.is_none() {
            return;
        }
        let Some(native) = self.engine.as_ref().and_then(|engine| {
            engine.symbol(
                "Java_com_roblox_engine_jni_NativeInputInterface_nativeGetMainWindowIsMouseLockedCenter",
            )
        }) else {
            return;
        };
        // SAFETY: this is the live getter export from the loaded Roblox library.
        let wants_lock = match unsafe {
            roblox_runtime::jni::game_activity::call_static_bare_bool(
                native,
                "com/roblox/engine/jni/NativeInputInterface",
            )
        } {
            Ok(wants_lock) => wants_lock,
            Err(error) => {
                eprintln!("rusty-blox: read Roblox mouse lock request failed: {error}");
                return;
            }
        };
        let old_request = self.input_state.game_requests_capture();
        if old_request && !wants_lock {
            self.clear_mouse_buttons(event_loop);
        }
        let previous_route = self.input_state.routing();
        self.input_state.set_game_capture_request(wants_lock);
        self.reconcile_pointer_capture(event_loop, "Roblox pointer ownership request changed");
        if old_request != wants_lock {
            self.log_input_transition(if wants_lock {
                "Roblox requested pointer capture"
            } else {
                "Roblox requested a free pointer"
            });
        }
        self.log_route_change(previous_route, "Roblox pointer ownership request changed");
        self.update_system_cursor_visibility();
    }

    fn reconcile_pointer_capture(&mut self, _event_loop: &ActiveEventLoop, reason: &str) {
        let Some(action) = self.input_state.take_capture_action() else {
            return;
        };
        let Some(window) = self.window.as_ref() else {
            if action == CaptureAction::Acquire {
                self.input_state.capture_failed();
            }
            return;
        };
        match action {
            CaptureAction::Acquire => {
                self.cursor_rebase_pending = true;
                let preferred_mode = self
                    .surface_owner
                    .as_ref()
                    .map(SurfaceOwner::initial_capture_mode)
                    .unwrap_or(CursorGrabMode::Confined);
                match window.set_cursor_grab(preferred_mode) {
                    Ok(()) => {
                        self.input_state.capture_acquired(match preferred_mode {
                            CursorGrabMode::Locked => AppliedPointerCapture::Locked,
                            CursorGrabMode::Confined => AppliedPointerCapture::Confined,
                            CursorGrabMode::None => unreachable!("capture cannot prefer None"),
                        });
                        self.log_confined_capture_reason(preferred_mode);
                        if self.input_diagnostics {
                            self.log_input_transition(reason);
                        }
                    }
                    Err(preferred_error) if preferred_mode == CursorGrabMode::Locked => {
                        match window.set_cursor_grab(CursorGrabMode::Confined) {
                            Ok(()) => {
                                self.input_state
                                    .capture_acquired(AppliedPointerCapture::Confined);
                                if self.input_diagnostics {
                                    eprintln!(
                                        "[input] backend fallback: locked capture failed ({preferred_error}); confined capture applied"
                                    );
                                    self.log_input_transition(reason);
                                }
                            }
                            Err(confined_error) => {
                                self.input_state.capture_failed();
                                eprintln!(
                                    "rusty-blox: pointer capture failed: locked: {preferred_error}; confined: {confined_error}"
                                );
                            }
                        }
                    }
                    Err(error) => {
                        self.input_state.capture_failed();
                        eprintln!("rusty-blox: pointer capture failed: {error}");
                    }
                }
                self.log_motion_source_change("pointer capture applied");
                self.update_system_cursor_visibility();
            }
            CaptureAction::Release => {
                match window.set_cursor_grab(CursorGrabMode::None) {
                    Ok(()) => {
                        self.input_state.capture_released();
                        self.cursor_rebase_pending = true;
                        if self.input_diagnostics {
                            self.log_input_transition(reason);
                        }
                    }
                    Err(error) => {
                        self.input_state.capture_release_failed();
                        self.cursor_rebase_pending = true;
                        eprintln!("rusty-blox: pointer release failed: {error}");
                    }
                }
                self.log_motion_source_change("pointer capture released");
                self.update_system_cursor_visibility();
            }
        }
    }

    fn log_route_change(&mut self, previous: InputRoutingMode, reason: &str) {
        if previous != self.input_state.routing() && self.input_diagnostics {
            self.log_input_transition(reason);
            self.log_motion_source_change(reason);
        }
    }

    fn log_confined_capture_reason(&self, mode: CursorGrabMode) {
        if mode != CursorGrabMode::Confined || !self.input_diagnostics {
            return;
        }
        let detail = match self.surface_owner.as_ref() {
            Some(owner) if owner.pointer_backend() == PointerBackend::X11 => {
                "Winit X11 has no Locked mode; confined capture uses XI2 relative motion"
            }
            Some(owner) if owner.relative_pointer_available() == Some(false) => {
                "Wayland relative-pointer protocol unavailable; using confined cursor-motion fallback"
            }
            _ => "backend selected confined pointer capture",
        };
        eprintln!("[input] backend capture mode: {detail}");
    }

    fn log_input_transition(&self, reason: &str) {
        if !self.input_diagnostics {
            return;
        }
        let (acquired, released) = self.input_state.counts();
        eprintln!(
            "[input] transition reason={reason:?} focused={} game_request={} desired={:?} applied={:?} route={:?} host_cursor={:?} capture_acquisitions={acquired} capture_releases={released}",
            self.input_state.focused(),
            self.input_state.game_requests_capture(),
            self.input_state.desired_ownership(),
            self.input_state.applied_capture(),
            self.input_state.routing(),
            self.input_state.cursor_visibility(),
        );
    }

    fn log_motion_source_change(&mut self, reason: &str) {
        let source = self.motion_source();
        if self.last_motion_source == Some(source) {
            return;
        }
        self.last_motion_source = Some(source);
        if !self.input_diagnostics {
            return;
        }
        let relative_available = self
            .surface_owner
            .as_ref()
            .map(|owner| match owner.relative_pointer_available() {
                Some(true) => "yes",
                Some(false) => "no",
                None if owner.pointer_backend() == PointerBackend::Wayland => "unknown",
                None => "not-applicable",
            })
            .unwrap_or("unknown");
        eprintln!(
            "[input] motion source changed reason={reason:?} route={:?} selected={source:?} backend={:?} wayland_relative_pointer={relative_available} acceleration={:?} sensitivity={:.3}",
            self.input_state.routing(),
            self.pointer_backend(),
            self.mouse_acceleration(),
            self.mouse_sensitivity(),
        );
    }

    fn pointer_backend(&self) -> PointerBackend {
        self.surface_owner
            .as_ref()
            .map_or(PointerBackend::Other, SurfaceOwner::pointer_backend)
    }

    fn motion_source(&self) -> MotionSource {
        self.input_state.motion_source(
            self.pointer_backend(),
            self.mouse_acceleration(),
            self.surface_owner
                .as_ref()
                .and_then(SurfaceOwner::relative_pointer_available),
        )
    }

    fn mouse_acceleration(&self) -> MouseAcceleration {
        if self.settings.mouse_acceleration == "system" {
            MouseAcceleration::SystemAccelerated
        } else {
            MouseAcceleration::Unaccelerated
        }
    }

    fn mouse_sensitivity(&self) -> f64 {
        self.settings.mouse_sensitivity.clamp(0.05, 4.0)
    }

    fn mouse_position(&self) -> (f64, f64) {
        self.input_state.mouse_position()
    }

    fn clear_mouse_buttons(&mut self, event_loop: &ActiveEventLoop) {
        let position = self.mouse_position();
        let pressed = std::mem::take(&mut self.pressed_mouse_buttons);
        for button in pressed {
            self.forward_mouse_button(position, false, button, event_loop);
        }
    }

    fn update_system_cursor_visibility(&mut self) {
        let visible = self.input_state.cursor_visibility() == HostCursorVisibility::Visible;
        if self.cursor_visible_applied != Some(visible) {
            if let Some(window) = self.window.as_ref() {
                window.set_cursor_visible(visible);
            }
            self.cursor_visible_applied = Some(visible);
        }
    }

    fn forward_mouse_move(
        &mut self,
        position: (f64, f64),
        delta: (f64, f64),
        event_loop: &ActiveEventLoop,
    ) {
        let result = self.input_natives.mouse_move.map(|native| {
            // SAFETY: this export belongs to the live engine library.
            unsafe {
                roblox_runtime::jni::game_activity::pass_mouse_move(
                    native,
                    position.0 as f32,
                    position.1 as f32,
                    delta.0 as f32,
                    delta.1 as f32,
                )
            }
        });
        self.record_input_result(result, event_loop);
    }

    fn forward_mouse_button(
        &mut self,
        position: (f64, f64),
        down: bool,
        button: i32,
        event_loop: &ActiveEventLoop,
    ) {
        let result = self.input_natives.mouse_button.map(|native| {
            // SAFETY: this export belongs to the live engine library.
            unsafe {
                roblox_runtime::jni::game_activity::pass_mouse_button(
                    native,
                    position.0 as f32,
                    position.1 as f32,
                    down,
                    button,
                )
            }
        });
        self.record_input_result(result, event_loop);
    }

    fn forward_mouse_wheel(
        &mut self,
        position: (f64, f64),
        delta: f32,
        event_loop: &ActiveEventLoop,
    ) {
        let result = self.input_natives.mouse_wheel.map(|native| {
            // SAFETY: this export belongs to the live engine library.
            unsafe {
                roblox_runtime::jni::game_activity::pass_mouse_wheel(
                    native,
                    position.0 as f32,
                    position.1 as f32,
                    delta,
                )
            }
        });
        self.record_input_result(result, event_loop);
    }

    fn forward_key(
        &mut self,
        down: bool,
        key_code: i32,
        evdev_code: i32,
        unicode_char: i32,
        repeat: bool,
        event_loop: &ActiveEventLoop,
    ) {
        let text_box_focused = roblox_runtime::jni::game_activity::focused_textbox().is_some();
        let text_key = is_evdev_text_key(evdev_code);
        let forwarded_key_code = forwarded_key_event(
            &mut self.forwarded_keys,
            down,
            key_code,
            evdev_code,
            text_box_focused && text_key,
        );
        let result = forwarded_key_code.and_then(|forwarded_key_code| {
            self.input_natives.key_event.map(|native| {
                // SAFETY: this export belongs to the live engine library.
                unsafe {
                    roblox_runtime::jni::game_activity::pass_key_event(
                        native,
                        down,
                        evdev_code,
                        forwarded_key_code,
                        repeat,
                    )
                }
            })
        });
        if down {
            let native_status = if forwarded_key_code.is_none() {
                "suppressed for text box"
            } else {
                match &result {
                    Some(Ok(())) => "sent",
                    Some(Err(_)) => "failed",
                    None => "export missing",
                }
            };
            eprintln!(
                "[input] key down: Android={key_code} evdev={evdev_code} unicode={unicode_char} NativeInputInterface={native_status}"
            );
        }
        self.record_input_result(result, event_loop);
    }

    fn clear_forwarded_keys(&mut self, event_loop: &ActiveEventLoop) {
        let pressed = take_forwarded_keys(&mut self.forwarded_keys);
        for (scan_code, key_code) in pressed {
            self.forward_key(false, key_code, scan_code, 0, false, event_loop);
        }
    }

    fn update_movement_key(
        &mut self,
        code: KeyCode,
        state: ElementState,
        event_loop: &ActiveEventLoop,
    ) {
        let (transitions, count) = update_movement_state(
            &mut self.movement_pressed,
            &mut self.movement_active,
            code,
            state,
        );
        for (code, down) in transitions.into_iter().flatten().take(count) {
            self.send_movement_key(code, down, event_loop);
        }
    }

    fn clear_movement_keys(&mut self, event_loop: &ActiveEventLoop) {
        for code in clear_movement_state(&mut self.movement_pressed, &mut self.movement_active) {
            self.send_movement_key(code, false, event_loop);
        }
    }

    fn send_movement_key(&mut self, code: KeyCode, down: bool, event_loop: &ActiveEventLoop) {
        let (Some(key_code), Some(evdev_code)) = (android_key_code(code), evdev_key_code(code))
        else {
            return;
        };
        let unicode_char = match code {
            KeyCode::KeyW => 'w',
            KeyCode::KeyA => 'a',
            KeyCode::KeyS => 's',
            KeyCode::KeyD => 'd',
            _ => return,
        } as i32;
        self.forward_key(down, key_code, evdev_code, unicode_char, false, event_loop);
    }

    fn record_input_result(
        &mut self,
        result: Option<Result<(), String>>,
        _event_loop: &ActiveEventLoop,
    ) {
        if let Some(Err(error)) = result {
            eprintln!("rusty-blox: input forwarding failed: {error}");
        }
    }
}

fn configured_start_size(data_dir: &std::path::Path) -> Option<PhysicalSize<u32>> {
    let path = data_dir.join("files/appData/GlobalBasicSettings_13.xml");
    let xml = std::fs::read_to_string(path).ok()?;
    let mut reader = quick_xml::Reader::from_str(&xml);
    let mut in_start_size = false;
    let mut component: Option<u8> = None;
    let mut width = None;
    let mut height = None;

    loop {
        match reader.read_event().ok()? {
            quick_xml::events::Event::Start(element) => {
                if !in_start_size && element.name().as_ref() == "Vector2" {
                    in_start_size = element.attributes().flatten().any(|attribute| {
                        attribute.key.as_ref() == "name"
                            && attribute.value.as_ref() == "StartScreenSize"
                    });
                } else if in_start_size {
                    component = match element.name().as_ref() {
                        "X" => Some(b'X'),
                        "Y" => Some(b'Y'),
                        _ => None,
                    };
                }
            }
            quick_xml::events::Event::Text(text) if in_start_size => {
                if let Ok(value) = text
                    .xml_content(quick_xml::XmlVersion::Implicit1_0)
                    .trim()
                    .parse::<u32>()
                {
                    match component {
                        Some(b'X') => width = Some(value),
                        Some(b'Y') => height = Some(value),
                        _ => {}
                    }
                }
            }
            quick_xml::events::Event::End(element) => match element.name().as_ref() {
                "X" | "Y" => component = None,
                "Vector2" if in_start_size => {
                    in_start_size = false;
                    if let (Some(width), Some(height)) = (width, height)
                        && width > 0
                        && height > 0
                    {
                        return Some(PhysicalSize::new(width, height));
                    }
                }
                _ => {}
            },
            quick_xml::events::Event::Eof => return None,
            _ => {}
        }
    }
}

fn clipboard_write(text: &str) -> Result<(), String> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    for (program, args) in [
        ("wl-copy", vec![]),
        ("xclip", vec!["-selection", "clipboard"]),
        ("xsel", vec!["--clipboard", "--input"]),
    ] {
        let Ok(mut child) = Command::new(program)
            .args(args)
            .stdin(Stdio::piped())
            .spawn()
        else {
            continue;
        };
        if let Some(mut stdin) = child.stdin.take()
            && let Err(error) = stdin.write_all(text.as_bytes())
        {
            return Err(error.to_string());
        }
        return child
            .wait()
            .map_err(|error| error.to_string())?
            .success()
            .then_some(())
            .ok_or_else(|| format!("{program} exited unsuccessfully"));
    }
    Err("no clipboard tool found (install wl-clipboard, xclip, or xsel)".into())
}

fn clipboard_read() -> Result<String, String> {
    use std::process::Command;
    for (program, args) in [
        ("wl-paste", vec!["--no-newline"]),
        ("xclip", vec!["-selection", "clipboard", "-o"]),
        ("xsel", vec!["--clipboard", "--output"]),
    ] {
        let Ok(output) = Command::new(program).args(args).output() else {
            continue;
        };
        if output.status.success() {
            return String::from_utf8(output.stdout).map_err(|error| error.to_string());
        }
    }
    Err("no readable clipboard tool found (install wl-clipboard, xclip, or xsel)".into())
}

fn android_mouse_button(button: MouseButton) -> Option<i32> {
    match button {
        MouseButton::Left => Some(0),
        MouseButton::Right => Some(1),
        MouseButton::Middle => Some(2),
        _ => None,
    }
}

fn movement_axis(code: KeyCode) -> Option<usize> {
    match code {
        KeyCode::KeyA | KeyCode::KeyD => Some(0),
        KeyCode::KeyW | KeyCode::KeyS => Some(1),
        _ => None,
    }
}

fn use_custom_movement(enabled: bool, text_box_focused: bool, code: KeyCode) -> bool {
    enabled && !text_box_focused && movement_axis(code).is_some()
}

fn forwarded_key_event(
    forwarded: &mut HashMap<i32, i32>,
    down: bool,
    key_code: i32,
    scan_code: i32,
    suppressed: bool,
) -> Option<i32> {
    if down {
        if suppressed {
            return None;
        }
        forwarded.insert(scan_code, key_code);
        Some(key_code)
    } else {
        forwarded.remove(&scan_code)
    }
}

fn take_forwarded_keys(forwarded: &mut HashMap<i32, i32>) -> Vec<(i32, i32)> {
    std::mem::take(forwarded).into_iter().collect()
}

fn update_movement_state(
    pressed: &mut Vec<KeyCode>,
    active: &mut [Option<KeyCode>; 2],
    code: KeyCode,
    state: ElementState,
) -> ([Option<(KeyCode, bool)>; 4], usize) {
    if state == ElementState::Pressed {
        // A repeat must not reorder a direction behind a newer opposite key.
        if !pressed.contains(&code) {
            pressed.push(code);
        }
    } else {
        pressed.retain(|pressed| *pressed != code);
    }

    let mut transitions = [None; 4];
    let mut count = 0;
    for (axis, active_key) in active.iter_mut().enumerate() {
        let next = pressed
            .iter()
            .rev()
            .copied()
            .find(|pressed| movement_axis(*pressed) == Some(axis));
        if *active_key == next {
            continue;
        }
        let previous = std::mem::replace(active_key, next);
        if let Some(previous) = previous {
            transitions[count] = Some((previous, false));
            count += 1;
        }
        if let Some(next) = next {
            transitions[count] = Some((next, true));
            count += 1;
        }
    }
    (transitions, count)
}

fn clear_movement_state(
    pressed: &mut Vec<KeyCode>,
    active: &mut [Option<KeyCode>; 2],
) -> Vec<KeyCode> {
    pressed.clear();
    std::mem::take(active).into_iter().flatten().collect()
}

fn android_key_code(code: KeyCode) -> Option<i32> {
    Some(match code {
        KeyCode::Digit0 => 7,
        KeyCode::Digit1 => 8,
        KeyCode::Digit2 => 9,
        KeyCode::Digit3 => 10,
        KeyCode::Digit4 => 11,
        KeyCode::Digit5 => 12,
        KeyCode::Digit6 => 13,
        KeyCode::Digit7 => 14,
        KeyCode::Digit8 => 15,
        KeyCode::Digit9 => 16,
        KeyCode::Numpad0 => 144,
        KeyCode::Numpad1 => 145,
        KeyCode::Numpad2 => 146,
        KeyCode::Numpad3 => 147,
        KeyCode::Numpad4 => 148,
        KeyCode::Numpad5 => 149,
        KeyCode::Numpad6 => 150,
        KeyCode::Numpad7 => 151,
        KeyCode::Numpad8 => 152,
        KeyCode::Numpad9 => 153,
        KeyCode::NumpadDivide => 154,
        KeyCode::NumpadMultiply => 155,
        KeyCode::NumpadSubtract => 156,
        KeyCode::NumpadAdd => 157,
        KeyCode::NumpadDecimal => 158,
        KeyCode::NumpadComma => 159,
        KeyCode::NumpadEqual => 161,
        KeyCode::KeyA => 29,
        KeyCode::KeyB => 30,
        KeyCode::KeyC => 31,
        KeyCode::KeyD => 32,
        KeyCode::KeyE => 33,
        KeyCode::KeyF => 34,
        KeyCode::KeyG => 35,
        KeyCode::KeyH => 36,
        KeyCode::KeyI => 37,
        KeyCode::KeyJ => 38,
        KeyCode::KeyK => 39,
        KeyCode::KeyL => 40,
        KeyCode::KeyM => 41,
        KeyCode::KeyN => 42,
        KeyCode::KeyO => 43,
        KeyCode::KeyP => 44,
        KeyCode::KeyQ => 45,
        KeyCode::KeyR => 46,
        KeyCode::KeyS => 47,
        KeyCode::KeyT => 48,
        KeyCode::KeyU => 49,
        KeyCode::KeyV => 50,
        KeyCode::KeyW => 51,
        KeyCode::KeyX => 52,
        KeyCode::KeyY => 53,
        KeyCode::KeyZ => 54,
        KeyCode::Comma => 55,
        KeyCode::Period => 56,
        KeyCode::AltLeft => 57,
        KeyCode::AltRight => 58,
        KeyCode::ShiftLeft => 59,
        KeyCode::ShiftRight => 60,
        KeyCode::Tab => 61,
        KeyCode::Space => 62,
        KeyCode::Enter => 66,
        KeyCode::NumpadEnter => 160,
        KeyCode::Backspace => 67,
        KeyCode::Backquote => 68,
        KeyCode::Minus => 69,
        KeyCode::Equal => 70,
        KeyCode::BracketLeft => 71,
        KeyCode::BracketRight => 72,
        KeyCode::Backslash => 73,
        KeyCode::Semicolon => 74,
        KeyCode::Quote => 75,
        KeyCode::Slash => 76,
        KeyCode::ContextMenu => 82,
        KeyCode::PageUp => 92,
        KeyCode::PageDown => 93,
        KeyCode::Escape => 111,
        KeyCode::Delete => 112,
        KeyCode::ControlLeft => 113,
        KeyCode::ControlRight => 114,
        KeyCode::CapsLock => 115,
        KeyCode::Home => 3,
        KeyCode::ArrowUp => 19,
        KeyCode::ArrowDown => 20,
        KeyCode::ArrowLeft => 21,
        KeyCode::ArrowRight => 22,
        KeyCode::End => 123,
        KeyCode::Insert => 124,
        KeyCode::F1 => 131,
        KeyCode::F2 => 132,
        KeyCode::F3 => 133,
        KeyCode::F4 => 134,
        KeyCode::F5 => 135,
        KeyCode::F6 => 136,
        KeyCode::F7 => 137,
        KeyCode::F8 => 138,
        KeyCode::F9 => 139,
        KeyCode::F10 => 140,
        KeyCode::F11 => 141,
        KeyCode::F12 => 142,
        _ => return None,
    })
}

// Roblox's nativePassKeyEvent takes both the Linux evdev scan code and the
// corresponding Android keycode.
fn evdev_key_code(code: KeyCode) -> Option<i32> {
    Some(match code {
        KeyCode::Digit1 => 2,
        KeyCode::Digit2 => 3,
        KeyCode::Digit3 => 4,
        KeyCode::Digit4 => 5,
        KeyCode::Digit5 => 6,
        KeyCode::Digit6 => 7,
        KeyCode::Digit7 => 8,
        KeyCode::Digit8 => 9,
        KeyCode::Digit9 => 10,
        KeyCode::Digit0 => 11,
        KeyCode::Numpad1 => 79,
        KeyCode::Numpad2 => 80,
        KeyCode::Numpad3 => 81,
        KeyCode::Numpad4 => 75,
        KeyCode::Numpad5 => 76,
        KeyCode::Numpad6 => 77,
        KeyCode::Numpad7 => 71,
        KeyCode::Numpad8 => 72,
        KeyCode::Numpad9 => 73,
        KeyCode::Numpad0 => 82,
        KeyCode::NumpadDecimal => 83,
        KeyCode::NumpadAdd => 78,
        KeyCode::NumpadSubtract => 74,
        KeyCode::NumpadMultiply => 55,
        KeyCode::NumpadDivide => 98,
        KeyCode::NumpadComma => 121,
        KeyCode::NumpadEqual => 117,
        KeyCode::KeyQ => 16,
        KeyCode::KeyW => 17,
        KeyCode::KeyE => 18,
        KeyCode::KeyR => 19,
        KeyCode::KeyT => 20,
        KeyCode::KeyY => 21,
        KeyCode::KeyU => 22,
        KeyCode::KeyI => 23,
        KeyCode::KeyO => 24,
        KeyCode::KeyP => 25,
        KeyCode::KeyA => 30,
        KeyCode::KeyS => 31,
        KeyCode::KeyD => 32,
        KeyCode::KeyF => 33,
        KeyCode::KeyG => 34,
        KeyCode::KeyH => 35,
        KeyCode::KeyJ => 36,
        KeyCode::KeyK => 37,
        KeyCode::KeyL => 38,
        KeyCode::KeyZ => 44,
        KeyCode::KeyX => 45,
        KeyCode::KeyC => 46,
        KeyCode::KeyV => 47,
        KeyCode::KeyB => 48,
        KeyCode::KeyN => 49,
        KeyCode::KeyM => 50,
        KeyCode::Escape => 1,
        KeyCode::Tab => 15,
        KeyCode::Enter => 28,
        KeyCode::NumpadEnter => 96,
        KeyCode::Backspace => 14,
        KeyCode::Space => 57,
        KeyCode::ShiftLeft => 42,
        KeyCode::ShiftRight => 54,
        KeyCode::ControlLeft => 29,
        KeyCode::ControlRight => 97,
        KeyCode::AltLeft => 56,
        KeyCode::AltRight => 100,
        KeyCode::ArrowUp => 103,
        KeyCode::ArrowDown => 108,
        KeyCode::ArrowLeft => 105,
        KeyCode::ArrowRight => 106,
        KeyCode::F1 => 59,
        KeyCode::F2 => 60,
        KeyCode::F3 => 61,
        KeyCode::F4 => 62,
        KeyCode::F5 => 63,
        KeyCode::F6 => 64,
        KeyCode::F7 => 65,
        KeyCode::F8 => 66,
        KeyCode::F9 => 67,
        KeyCode::F10 => 68,
        KeyCode::F11 => 87,
        KeyCode::F12 => 88,
        _ => return None,
    })
}

fn is_evdev_text_key(code: i32) -> bool {
    matches!(code, 2..=13 | 16..=27 | 30..=41 | 44..=55 | 57 | 71..=83 | 98 | 117 | 121)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn movement_update(
        pressed: &mut Vec<KeyCode>,
        active: &mut [Option<KeyCode>; 2],
        key: KeyCode,
        state: ElementState,
    ) -> Vec<(KeyCode, bool)> {
        let (transitions, count) = update_movement_state(pressed, active, key, state);
        transitions.into_iter().flatten().take(count).collect()
    }

    #[test]
    fn test_movement_axes() {
        assert_eq!(movement_axis(KeyCode::KeyA), Some(0));
        assert_eq!(movement_axis(KeyCode::KeyD), Some(0));
        assert_eq!(movement_axis(KeyCode::KeyW), Some(1));
        assert_eq!(movement_axis(KeyCode::KeyS), Some(1));
        assert_eq!(movement_axis(KeyCode::Space), None);
    }

    #[test]
    fn test_mouse_buttons() {
        assert_eq!(android_mouse_button(MouseButton::Left), Some(0));
        assert_eq!(android_mouse_button(MouseButton::Right), Some(1));
        assert_eq!(android_mouse_button(MouseButton::Middle), Some(2));
        assert_eq!(android_mouse_button(MouseButton::Back), None);
    }

    #[test]
    fn test_key_mappings_consistency() {
        let keys = [
            KeyCode::KeyW,
            KeyCode::KeyA,
            KeyCode::KeyS,
            KeyCode::KeyD,
            KeyCode::Space,
            KeyCode::Enter,
            KeyCode::Escape,
            KeyCode::Backspace,
            KeyCode::Tab,
        ];
        for key in keys {
            assert!(
                android_key_code(key).is_some(),
                "Expected android_key_code for {key:?}"
            );
            assert!(
                evdev_key_code(key).is_some(),
                "Expected evdev_key_code for {key:?}"
            );
        }
        for (key, android, evdev) in [
            (KeyCode::KeyW, 51, 17),
            (KeyCode::KeyA, 29, 30),
            (KeyCode::KeyS, 47, 31),
            (KeyCode::KeyD, 32, 32),
        ] {
            assert_eq!(android_key_code(key), Some(android));
            assert_eq!(evdev_key_code(key), Some(evdev));
        }
    }

    #[test]
    fn test_evdev_text_keys() {
        assert!(is_evdev_text_key(2)); // Key 1
        assert!(is_evdev_text_key(17)); // Key W
        assert!(is_evdev_text_key(57)); // Space
        assert!(!is_evdev_text_key(1)); // Escape
        assert!(!is_evdev_text_key(59)); // F1
    }

    #[test]
    fn movement_key_down_up_and_repeat_are_idempotent() {
        let mut pressed = Vec::new();
        let mut active = [None, None];
        assert_eq!(
            movement_update(
                &mut pressed,
                &mut active,
                KeyCode::KeyW,
                ElementState::Pressed
            ),
            [(KeyCode::KeyW, true)]
        );
        assert!(
            movement_update(
                &mut pressed,
                &mut active,
                KeyCode::KeyW,
                ElementState::Pressed
            )
            .is_empty()
        );
        assert_eq!(
            movement_update(
                &mut pressed,
                &mut active,
                KeyCode::KeyW,
                ElementState::Released
            ),
            [(KeyCode::KeyW, false)]
        );
        assert_eq!(
            movement_update(
                &mut pressed,
                &mut active,
                KeyCode::KeyW,
                ElementState::Pressed
            ),
            [(KeyCode::KeyW, true)]
        );
    }

    #[test]
    fn simultaneous_movement_keys_switch_opposites_and_preserve_other_axis() {
        let mut pressed = Vec::new();
        let mut active = [None, None];
        assert_eq!(
            movement_update(
                &mut pressed,
                &mut active,
                KeyCode::KeyW,
                ElementState::Pressed
            ),
            [(KeyCode::KeyW, true)]
        );
        assert_eq!(
            movement_update(
                &mut pressed,
                &mut active,
                KeyCode::KeyD,
                ElementState::Pressed
            ),
            [(KeyCode::KeyD, true)]
        );
        assert_eq!(
            movement_update(
                &mut pressed,
                &mut active,
                KeyCode::KeyS,
                ElementState::Pressed
            ),
            [(KeyCode::KeyW, false), (KeyCode::KeyS, true)]
        );
        assert_eq!(
            movement_update(
                &mut pressed,
                &mut active,
                KeyCode::KeyS,
                ElementState::Released
            ),
            [(KeyCode::KeyS, false), (KeyCode::KeyW, true)]
        );
        assert_eq!(active, [Some(KeyCode::KeyD), Some(KeyCode::KeyW)]);
    }

    #[test]
    fn focus_loss_releases_forwarded_and_custom_keys_before_focus_returns() {
        let mut forwarded = HashMap::new();
        assert_eq!(
            forwarded_key_event(&mut forwarded, true, 51, 17, false),
            Some(51)
        );
        assert_eq!(
            forwarded_key_event(&mut forwarded, true, 32, 32, false),
            Some(32)
        );
        let released = take_forwarded_keys(&mut forwarded);
        assert_eq!(released.len(), 2);
        assert!(forwarded.is_empty());

        let mut pressed = Vec::new();
        let mut active = [None, None];
        movement_update(
            &mut pressed,
            &mut active,
            KeyCode::KeyW,
            ElementState::Pressed,
        );
        movement_update(
            &mut pressed,
            &mut active,
            KeyCode::KeyD,
            ElementState::Pressed,
        );
        assert_eq!(
            clear_movement_state(&mut pressed, &mut active),
            [KeyCode::KeyD, KeyCode::KeyW]
        );
        assert!(pressed.is_empty());
        assert_eq!(active, [None, None]);
        assert_eq!(
            movement_update(
                &mut pressed,
                &mut active,
                KeyCode::KeyW,
                ElementState::Pressed
            ),
            [(KeyCode::KeyW, true)]
        );
    }

    #[test]
    fn movement_setting_and_text_focus_select_the_correct_input_path() {
        assert!(use_custom_movement(true, false, KeyCode::KeyW));
        assert!(!use_custom_movement(false, false, KeyCode::KeyW));
        assert!(!use_custom_movement(true, true, KeyCode::KeyW));
        assert!(!use_custom_movement(true, false, KeyCode::Space));

        let mut forwarded = HashMap::new();
        assert_eq!(
            forwarded_key_event(&mut forwarded, true, 51, 17, true),
            None
        );
        assert_eq!(
            forwarded_key_event(&mut forwarded, false, 51, 17, false),
            None
        );
        assert!(forwarded.is_empty());
        assert_eq!(
            forwarded_key_event(&mut forwarded, true, 51, 17, false),
            Some(51)
        );
        assert_eq!(
            forwarded_key_event(&mut forwarded, false, 0, 17, false),
            Some(51)
        );
    }
}
