macro_rules! eprintln {
    () => {{
        roblox_logging::emit(String::new());
    }};
    ($($arg:tt)*) => {{
        roblox_logging::emit(format!($($arg)*));
    }};
}

mod apk_update;
mod app;
mod client;
mod client_settings;
mod desktop;
mod gamepad;
mod host_window;
mod input;
mod join_watchdog;
mod settings;
mod startup;
mod text_overlay;
mod webview;

use std::path::PathBuf;
use winit::event_loop::EventLoop;

fn main() {
    if let Err(error) = run() {
        roblox_logging::emit_error(format!("rusty-blox: {error}"));
        std::process::exit(1);
    }
    std::process::exit(0);
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let raw_args = std::env::args_os().skip(1).collect::<Vec<_>>();
    let open_launcher_by_default = raw_args.is_empty();
    let mut args = raw_args.iter().cloned();
    let mut apk_arg = None;
    let mut fast_flags_path = None;
    let mut client_settings = None;
    let mut settings_mode = false;
    let mut launch_immediately = false;
    let mut update_apk = false;
    let mut import_sober = false;
    let mut session_name: Option<String> = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--help" | "-h") => {
                println!(
                    "Usage: rusty-blox [--settings] [--update-apk|--import-sober] [--session NAME|--add-session NAME] [--fast-flags FILE] [--client-settings FILE] [APK]\n\
                     With no arguments, opens the launcher. Choose Play to save settings and start Roblox.\n\
                     --update-apk installs Sober's signed APK when available, otherwise downloads the latest x86-64 build from APKPure.\n\
                     --import-sober refreshes the managed APK from Sober's installed build.\n\
                     Without APK, the client uses its managed installation or imports Sober's x86-64 installation.\n\
                     --session NAME selects a saved login profile; if exactly one profile has saved cookies, it is selected automatically. --add-session NAME creates/selects a named profile.\n\
                     Host libc resolution is an ABI-unsafe diagnostic option in --settings."
                );
                return Ok(());
            }
            Some("--settings") => settings_mode = true,
            Some("--launch") => launch_immediately = true,
            Some("--update-apk" | "--download-apk") => update_apk = true,
            Some("--import-sober") => import_sober = true,
            Some("--session") | Some("--add-session") => {
                session_name = Some(
                    args.next()
                        .ok_or("--session needs a name")?
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            Some("--fast-flags") => {
                fast_flags_path = Some(PathBuf::from(
                    args.next().ok_or("--fast-flags needs a path")?,
                ));
            }
            Some("--client-settings") => {
                client_settings = Some(PathBuf::from(
                    args.next().ok_or("--client-settings needs a path")?,
                ));
            }
            Some(value) if value.starts_with('-') => {
                return Err(format!("unknown option: {value}").into());
            }
            _ if apk_arg.is_none() => apk_arg = Some(PathBuf::from(arg)),
            _ => return Err("only one base APK path may be supplied".into()),
        }
    }
    if update_apk && (import_sober || apk_arg.is_some()) {
        return Err("--update-apk cannot be combined with --import-sober or an APK path".into());
    }
    if import_sober && apk_arg.is_some() {
        return Err("--import-sober cannot be combined with an APK path".into());
    }
    if open_launcher_by_default {
        settings_mode = true;
    }
    if launch_immediately {
        settings_mode = false;
    }
    if settings_mode {
        if settings::run_ui().map_err(std::io::Error::other)? {
            // GTK has run its own application loop in this process. Start the
            // Vulkan/Roblox runtime in a fresh process so its native threads,
            // JNI VM, and WebKit host do not inherit GTK's process-global state.
            let executable = std::env::current_exe()?;
            let mut child = std::process::Command::new(executable);
            child.arg("--launch");
            child.args(
                raw_args
                    .iter()
                    .filter(|arg| arg.as_os_str() != "--settings"),
            );
            let status = child.status()?;
            if !status.success() {
                return Err(format!("client process exited with {status}").into());
            }
        }
        return Ok(());
    }
    let lock_root = client::managed_install_dir().ok_or("HOME and XDG_DATA_HOME are unset")?;
    std::fs::create_dir_all(&lock_root)?;
    let instance_lock = lock_root
        .parent()
        .ok_or("managed installation directory has no parent")?
        .join("roblox-instance.lock");
    let _instance_lock = InstanceLock::acquire(&instance_lock)?;
    if update_apk {
        client::migrate_legacy_sessions(&lock_root)?;
        let source = apk_update::update(&lock_root)?;
        println!("Installed Roblox Android x86-64 build from {source}");
        return Ok(());
    }
    let user_settings = settings::load();
    let mut log_categories = user_settings.log_categories.clone();
    if input::diagnostics_enabled_by_environment()
        && !log_categories.iter().any(|category| category == "input")
    {
        log_categories.push("input".to_owned());
    }
    // SAFETY: this runs on the main thread before the runtime, GTK, or any
    // worker threads are started.
    unsafe {
        std::env::set_var("RUSTY_BLOX_LOG_CATEGORIES", log_categories.join(","));
    }
    let session_name = session_name
        .or_else(|| user_settings.session.clone())
        .or_else(|| {
            let sessions =
                roblox_runtime::session::Session::list(&client::sessions_root(&lock_root)).ok()?;
            let mut saved = sessions
                .into_iter()
                .filter(|session| session.directory().join("roblox-cookies").is_file());
            let only_saved_profile = saved.next()?;
            saved
                .next()
                .is_none()
                .then(|| only_saved_profile.name().to_owned())
        });
    let fast_flags_path = fast_flags_path.unwrap_or_else(settings::fast_flags_path);
    if !fast_flags_path.exists() {
        let parent = fast_flags_path
            .parent()
            .ok_or("FastFlags path has no parent")?;
        std::fs::create_dir_all(parent)?;
        std::fs::write(&fast_flags_path, "{}\n")?;
    }
    let mut fast_flags: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&fast_flags_path)?)?;
    if let Some(flags) = fast_flags.as_object_mut() {
        for key in &user_settings.disabled_fast_flags {
            match flags.get(key) {
                Some(serde_json::Value::Bool(_)) => {
                    flags.insert(key.clone(), false.into());
                }
                Some(_) => {
                    flags.remove(key);
                }
                None => {}
            }
        }
    }
    if !user_settings
        .disabled_fast_flags
        .iter()
        .any(|key| key == "DFIntTaskSchedulerTargetFps")
        && let Some(limit) = settings::configured_frame_cap(&user_settings)
    {
        let flags = fast_flags
            .as_object_mut()
            .ok_or("Fast Flags document must be a JSON object")?;
        if limit == 0 {
            flags.remove("DFIntTaskSchedulerTargetFps");
            flags.remove("FFlagTaskSchedulerLimitTargetFpsTo2402");
        } else {
            flags.insert(
                "DFIntTaskSchedulerTargetFps".to_owned(),
                limit.to_string().into(),
            );
            if limit > 240 {
                flags.insert(
                    "FFlagTaskSchedulerLimitTargetFpsTo2402".to_owned(),
                    "False".into(),
                );
            } else {
                flags.remove("FFlagTaskSchedulerLimitTargetFpsTo2402");
            }
        }
    }
    let managed_dir = client::managed_install_dir().ok_or("HOME and XDG_DATA_HOME are unset")?;
    client::migrate_legacy_sessions(&managed_dir)?;
    let imported = if let Some(base) = apk_arg {
        let mut apks = vec![base.clone()];
        let x86_split = base.with_file_name("split_config.x86_64.apk");
        if x86_split.is_file() {
            apks.push(x86_split);
        }
        client::import_apks(&apks, &managed_dir)?
    } else if import_sober {
        apk_update::import_sober(&managed_dir)?
    } else if let Some(installed) = client::load_managed_client(&managed_dir)? {
        installed
    } else if client::discover_sober_apks().is_some() {
        apk_update::import_sober(&managed_dir)?
    } else {
        return Err(
            "no managed APK or Sober x86-64 APK was found; run with --update-apk or provide an APK"
                .into(),
        );
    };
    let client_root = managed_dir
        .parent()
        .ok_or("managed installation directory has no parent")?;
    let data_dir = client_root.join("data");
    let cache_dir = client_root.join("cache");
    let shader_dir = client_root.join("shaders");
    let shader_pack_root = client_root.join("shaderpacks");
    std::fs::create_dir_all(&data_dir)?;
    std::fs::create_dir_all(&cache_dir)?;
    std::fs::create_dir_all(shader_pack_root.join("opengl"))?;
    std::fs::create_dir_all(shader_pack_root.join("vulkan"))?;
    roblox_runtime::graphics::set_shader_capture_dir(&shader_dir);
    roblox_runtime::graphics::set_shader_capture_enabled(user_settings.vulkan_shader_capture);
    let opengl_pack = (!user_settings.opengl_shader_pack.is_empty()).then(|| {
        shader_pack_root
            .join("opengl")
            .join(&user_settings.opengl_shader_pack)
    });
    let vulkan_pack = (!user_settings.vulkan_shader_pack.is_empty()).then(|| {
        shader_pack_root
            .join("vulkan")
            .join(&user_settings.vulkan_shader_pack)
    });
    for error in roblox_runtime::graphics::configure_shader_packs(
        opengl_pack.as_deref(),
        vulkan_pack.as_deref(),
    ) {
        eprintln!("Shader pack disabled: {error}");
    }

    let config = roblox_runtime::RuntimeConfig {
        apk_paths: imported.apk_paths,
        native_lib_dir: imported.native_lib_dir,
        data_dir,
        cache_dir,
        fast_flags,
        options: roblox_runtime::RuntimeOptions {
            client_settings,
            graphics_backend: match user_settings.renderer.as_str() {
                "vulkan" => roblox_runtime::graphics::BackendPreference::Vulkan,
                "opengl" => roblox_runtime::graphics::BackendPreference::OpenGlEs,
                _ => roblox_runtime::graphics::BackendPreference::Automatic,
            },
            present_mode: Some(if user_settings.vsync {
                user_settings.present_mode.clone()
            } else {
                "immediate".into()
            }),
            vulkan_fps_limit: user_settings.vulkan_fps_limit,
            vsync: user_settings.vsync,
            opengl_swap_interval: match user_settings.gl_swap_interval.as_str() {
                "off" => 0,
                "adaptive" => -1,
                _ => 1,
            },
            host_libc: user_settings.host_libc,
        },
        session: session_name
            .as_deref()
            .map(|name| {
                roblox_runtime::session::Session::open(&client_root.join("sessions"), name)
                    .map_err(std::io::Error::other)
            })
            .transpose()?,
    };
    let system_dir = config.prepare_android_environment()?;
    let asset_dir = config.prepare_asset_tree()?;
    let run_dir = config.prepare_engine_working_directory(&asset_dir)?;
    println!("Roblox working directory: {}", run_dir.display());
    println!("Android system files: {}", system_dir.display());
    println!("APK assets: {}", asset_dir.display());
    for apk in &config.apk_paths {
        println!("APK: {}", apk.display());
    }
    println!("Native libraries: {}", config.native_lib_dir.display());

    let event_loop = EventLoop::new()?;
    let mut app = app::ClientApp::new(config, asset_dir, user_settings);
    event_loop.run_app(&mut app)?;
    if let Some(error) = app.take_failure() {
        return Err(error.into());
    }
    Ok(())
}

struct InstanceLock {
    _file: std::fs::File,
}
impl InstanceLock {
    fn acquire(path: &std::path::Path) -> Result<Self, Box<dyn std::error::Error>> {
        use std::io::{Read, Seek, SeekFrom, Write};
        use std::os::fd::AsRawFd;

        // Keep the inode in place and let the kernel own the lock. Removing a
        // PID file on shutdown races with another launcher creating a fresh
        // one, while a crash between create_new and write leaves an empty file
        // that the old PID-only check misread as a live instance forever.
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(|error| format!("open instance lock: {error}"))?;
        // SAFETY: `as_raw_fd` is a live descriptor owned by `file`; flock does
        // not take ownership and the descriptor remains open for the lock's
        // lifetime.
        let locked = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if locked != 0 {
            let error = std::io::Error::last_os_error();
            if error
                .raw_os_error()
                .is_some_and(|code| code == libc::EWOULDBLOCK || code == libc::EAGAIN)
            {
                return Err("a rusty-blox Roblox instance is already running".into());
            }
            return Err(format!("lock instance file: {error}").into());
        }

        // Honor a PID marker left by a build that predates flock, but only
        // when /proc confirms that PID is actually rusty-blox. The old code
        // used the PID file as its lock, so it may still be running while this
        // build is upgraded.
        let mut previous = String::new();
        file.read_to_string(&mut previous)?;
        if previous
            .trim()
            .parse::<u32>()
            .is_ok_and(legacy_rusty_blox_process_is_live)
        {
            return Err("a rusty-blox Roblox instance is already running".into());
        }

        file.set_len(0)?;
        file.seek(SeekFrom::Start(0))?;
        writeln!(file, "{}", std::process::id())?;
        file.sync_data()?;
        Ok(Self { _file: file })
    }
}

fn legacy_rusty_blox_process_is_live(pid: u32) -> bool {
    let Ok(command) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
        return false;
    };
    let Some(executable) = command
        .split(|byte| *byte == 0)
        .next()
        .filter(|arg| !arg.is_empty())
    else {
        return false;
    };
    executable == b"rusty-blox" || executable.ends_with(b"/rusty-blox")
}
