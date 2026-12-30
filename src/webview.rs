//! WebKitGTK host for Roblox's in-app browser requests.
//!
//! WebKitGTK uses the system WebKit libraries and its own web/network
//! processes. The Rusty-blox runtime only supplies Roblox's URL and title; the
//! GTK widget and its event processing stay in this host process.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use gtk4::prelude::*;
use webkit6::prelude::*;

struct LoadState {
    cookie_ready: bool,
    pending_uri: Option<String>,
}

pub(crate) struct WebViewHost {
    window: gtk4::Window,
    view: webkit6::WebView,
    load_state: Rc<RefCell<LoadState>>,
    _content_manager: webkit6::UserContentManager,
    _popup_windows: Rc<RefCell<Vec<gtk4::Window>>>,
}

impl WebViewHost {
    pub(crate) fn new(session_dir: Option<&Path>) -> Result<Self, String> {
        gtk4::init().map_err(|error| format!("initialize GTK for Roblox web view: {error}"))?;

        let network_session = webkit6::NetworkSession::new_ephemeral();
        let content_manager = webkit6::UserContentManager::new();
        let join_shim = webkit6::UserScript::new(
            ROBLOX_SERVER_JOIN_SHIM,
            webkit6::UserContentInjectedFrames::TopFrame,
            webkit6::UserScriptInjectionTime::Start,
            &[],
            &[],
        );
        content_manager.add_script(&join_shim);
        let view = webkit6::WebView::builder()
            .network_session(&network_session)
            .user_content_manager(&content_manager)
            .hexpand(true)
            .vexpand(true)
            .build();

        let window = gtk4::Window::new();
        // Roblox presents the WebView as a full-screen native overlay. This
        // host currently uses a Winit/Vulkan top-level, so use a focused,
        // undecorated GTK surface that covers that viewport while retaining
        // WebKit's native pointer and keyboard handling.
        window.set_default_size(900, 700);
        window.set_decorated(false);
        window.set_modal(true);
        let header = gtk4::HeaderBar::new();
        let back = gtk4::Button::from_icon_name("go-previous-symbolic");
        let back_view = view.clone();
        back.connect_clicked(move |_| back_view.go_back());
        header.pack_start(&back);
        let forward = gtk4::Button::from_icon_name("go-next-symbolic");
        let forward_view = view.clone();
        forward.connect_clicked(move |_| forward_view.go_forward());
        header.pack_start(&forward);
        let reload = gtk4::Button::from_icon_name("view-refresh-symbolic");
        let reload_view = view.clone();
        reload.connect_clicked(move |_| reload_view.reload());
        header.pack_end(&reload);
        let close = gtk4::Button::from_icon_name("window-close-symbolic");
        let close_window = window.downgrade();
        close.connect_clicked(move |_| {
            if let Some(window) = close_window.upgrade() {
                window.unfullscreen();
                window.set_visible(false);
            }
        });
        header.pack_end(&close);
        window.set_titlebar(Some(&header));
        window.set_child(Some(&view));
        window.connect_close_request(|window| {
            window.set_visible(false);
            gtk4::glib::Propagation::Stop
        });

        let load_state = Rc::new(RefCell::new(LoadState {
            cookie_ready: false,
            pending_uri: None,
        }));
        let popup_windows = Rc::new(RefCell::new(Vec::new()));
        install_navigation_policy(&view);
        install_load_diagnostics(&view);
        install_popup_handling(&view, &popup_windows);

        if let Some(cookie) = session_dir.and_then(read_roblox_session_cookie) {
            let manager = network_session
                .cookie_manager()
                .ok_or("WebKitGTK did not provide a cookie manager")?;
            let mut session_cookie =
                webkit6::soup::Cookie::new(".ROBLOSECURITY", &cookie, ".roblox.com", "/", -1);
            session_cookie.set_secure(true);
            session_cookie.set_http_only(true);
            let view_after_cookie = view.clone();
            let state_after_cookie = load_state.clone();
            manager.add_cookie(
                &session_cookie,
                gtk4::gio::Cancellable::NONE,
                move |result| {
                    if result.is_err() {
                        eprintln!("rusty-blox: could not copy the Roblox session into WebKitGTK");
                    }
                    let mut state = state_after_cookie.borrow_mut();
                    state.cookie_ready = true;
                    if let Some(uri) = state.pending_uri.take() {
                        view_after_cookie.load_uri(&uri);
                    }
                },
            );
        } else {
            load_state.borrow_mut().cookie_ready = true;
        }

        Ok(Self {
            window,
            view,
            load_state,
            _content_manager: content_manager,
            _popup_windows: popup_windows,
        })
    }

    pub(crate) fn open(&self, request: roblox_runtime::webview::WebViewRequest) {
        if !webview_uri_allowed(&request.url) {
            eprintln!("rusty-blox: blocked an unsafe Roblox web view URL");
            return;
        }
        eprintln!("rusty-blox: presenting Roblox web view window");
        self.window.set_title(Some(&request.title));
        self.window.present();
        self.window.fullscreen();
        // Keep keyboard and pointer focus in WebKit while this separate GTK
        // top-level covers the game window. The game input path is driven by
        // Winit, so it naturally stops receiving events while GTK owns focus.
        self.view.grab_focus();
        let mut state = self.load_state.borrow_mut();
        if state.cookie_ready {
            self.view.load_uri(&request.url);
        } else {
            state.pending_uri = Some(request.url);
        }
    }

    pub(crate) fn close(&self) {
        self.window.unfullscreen();
        self.window.set_visible(false);
        eprintln!("rusty-blox: Roblox web view overlay hidden");
    }

    pub(crate) fn pump_events() {
        if gtk4::glib::MainContext::default().pending() {
            let _ = gtk4::glib::MainContext::default().iteration(false);
        }
    }
}

fn install_navigation_policy(view: &webkit6::WebView) {
    view.connect_decide_policy(|view, decision, kind| {
        if kind != webkit6::PolicyDecisionType::NavigationAction
            && kind != webkit6::PolicyDecisionType::NewWindowAction
        {
            return false;
        }
        let Some(navigation) = decision.downcast_ref::<webkit6::NavigationPolicyDecision>() else {
            return false;
        };
        let uri = navigation
            .navigation_action()
            .and_then(|action| action.request())
            .and_then(|request| request.uri())
            .map(|uri| uri.to_string())
            .unwrap_or_default();
        let current_host = view
            .uri()
            .map(|uri| uri.to_string())
            .and_then(|uri| uri_host(&uri));
        if (uri.starts_with("roblox://experiences/start?")
            || uri
                .get(.."roblox-player:".len())
                .is_some_and(|scheme| scheme.eq_ignore_ascii_case("roblox-player:")))
            && current_host.as_deref().is_some_and(is_roblox_host)
        {
            roblox_runtime::webview::request_join(uri);
            decision.ignore();
            return true;
        }
        // WebKit may request a target=_blank/window.open page before the page
        // assigns its URL. Let that empty popup be created; its later
        // navigation is checked by this same policy on the child WebView.
        let deferred_popup = kind == webkit6::PolicyDecisionType::NewWindowAction && uri.is_empty();
        if webview_uri_allowed(&uri) || deferred_popup {
            if deferred_popup {
                eprintln!("rusty-blox: allowing a deferred WebView popup (no initial URL)");
            }
            decision.use_();
        } else {
            eprintln!(
                "rusty-blox: blocked WebView {kind:?} to {}",
                uri_label(&uri)
            );
            decision.ignore();
        }
        true
    });
}

// The Roblox website's game launch function is also used by the Servers tab.
// In our standalone WebKit view there is no Android intent handler, so pass the
// selected place and recognized launch fields back through a custom scheme.
// The runtime validates every value again before publishing the link to the
// client.
const ROBLOX_SERVER_JOIN_SHIM: &str = r#"(() => {
  const install = () => {
    try {
      const game = window.Roblox && window.Roblox.Hybrid && window.Roblox.Hybrid.Game;
      if (!game || typeof game.launchGame !== 'function' || game.launchGame.__rustyBloxJoin) return false;
      const original = game.launchGame;
      const wrapped = function(payload, ...rest) {
        try {
          const data = typeof payload === 'string' ? JSON.parse(payload) : payload;
          const placeId = String(data && data.placeId || '');
          if (/^[0-9]{1,20}$/.test(placeId)) {
            let url = 'roblox://experiences/start?placeId=' + placeId;
            const fields = [
              ['gameInstanceId', data.gameInstanceId || data.instanceId || data.gameId],
              ['accessCode', data.accessCode],
              ['linkCode', data.linkCode],
              ['reservedServerAccessCode', data.reservedServerAccessCode],
              ['launchData', data.launchData],
              ['joinAttemptId', data.joinAttemptId],
              ['joinAttemptOrigin', data.joinAttemptOrigin],
              ['referralPage', data.referralPage]
            ];
            for (const [key, value] of fields) {
              if ((typeof value === 'string' || typeof value === 'number') && value !== '') {
                url += '&' + key + '=' + encodeURIComponent(String(value));
              }
            }
            window.location.href = url;
            return;
          }
        } catch (_) {}
        return original.apply(this, [payload, ...rest]);
      };
      wrapped.__rustyBloxJoin = true;
      game.launchGame = wrapped;
      return true;
    } catch (_) { return false; }
  };
  if (!install()) {
    let attempts = 0;
    const timer = setInterval(() => {
      if (install() || ++attempts >= 240) clearInterval(timer);
    }, 50);
  }
})();"#;

fn install_load_diagnostics(view: &webkit6::WebView) {
    view.connect_load_changed(|view, event| {
        let uri = view.uri().map(|uri| uri.to_string()).unwrap_or_default();
        let host = uri_host(&uri).unwrap_or_else(|| "unknown host".to_owned());
        eprintln!("rusty-blox: WebView load {event:?} ({host})");
    });
    view.connect_load_failed(|_, event, failing_uri, error| {
        let host = uri_host(failing_uri).unwrap_or_else(|| "unknown host".to_owned());
        eprintln!("rusty-blox: WebView load failed during {event:?} ({host}): {error}");
        false
    });
    view.connect_resource_load_started(|_, resource, request| {
        let uri = request
            .uri()
            .map(|uri| uri.to_string())
            .or_else(|| resource.uri().map(|uri| uri.to_string()))
            .unwrap_or_default();
        let host = uri_host(&uri).unwrap_or_else(|| "unknown host".to_owned());
        let path = uri_path(&uri).unwrap_or_else(|| "/".to_owned());
        resource.connect_failed(move |_, error| {
            // WebKit reports cancellations for replaced requests during
            // redirects and normal page teardown. Keep those out of the
            // failure log so actual network errors stand out.
            if error.matches(webkit6::NetworkError::Cancelled) {
                return;
            }
            eprintln!("rusty-blox: WebView resource failed ({host}{path}): {error}");
        });
    });
    view.connect_web_process_terminated(|_, reason| {
        eprintln!("rusty-blox: WebKit web process terminated ({reason:?})");
    });
}

fn uri_host(uri: &str) -> Option<String> {
    gtk4::glib::Uri::parse(uri, gtk4::glib::UriFlags::NONE)
        .ok()
        .and_then(|uri| uri.host().map(|host| host.to_string()))
}

fn uri_path(uri: &str) -> Option<String> {
    gtk4::glib::Uri::parse(uri, gtk4::glib::UriFlags::NONE)
        .ok()
        .map(|uri| uri.path().to_string())
}

fn uri_label(uri: &str) -> String {
    let Ok(parsed) = gtk4::glib::Uri::parse(uri, gtk4::glib::UriFlags::NONE) else {
        return "an unparseable URL".to_owned();
    };
    if parsed.scheme().eq_ignore_ascii_case("about") {
        return format!("about:{} URL", parsed.path());
    }
    match (parsed.scheme(), parsed.host()) {
        (scheme, Some(host)) => format!("{scheme}://{host}"),
        (scheme, None) if !scheme.is_empty() => format!("{scheme}: URL"),
        _ => "an empty URL".to_owned(),
    }
}

fn install_popup_handling(
    parent: &webkit6::WebView,
    popup_windows: &Rc<RefCell<Vec<gtk4::Window>>>,
) {
    let popup_windows = popup_windows.clone();
    parent.connect_create(move |parent_view, action| {
        let uri = action
            .request()
            .and_then(|request| request.uri())
            .map(|uri| uri.to_string())
            .unwrap_or_default();
        // A blank window is a normal WebKit popup pattern. The child WebView
        // still runs the HTTPS-only navigation policy before loading anything.
        if !uri.is_empty() && !webview_uri_allowed(&uri) {
            eprintln!("rusty-blox: blocked a Roblox web view popup URL");
            return None;
        }
        if uri.is_empty() {
            eprintln!("rusty-blox: creating a deferred Roblox WebView popup");
        }

        let popup = webkit6::WebView::builder()
            .related_view(parent_view)
            .hexpand(true)
            .vexpand(true)
            .build();
        install_navigation_policy(&popup);
        install_load_diagnostics(&popup);
        install_popup_handling(&popup, &popup_windows);

        let window = gtk4::Window::new();
        window.set_default_size(760, 600);
        window.set_title(Some("Roblox"));
        window.set_child(Some(&popup));
        let windows = popup_windows.clone();
        window.connect_close_request(move |window| {
            window.set_visible(false);
            windows.borrow_mut().retain(|open| open != window);
            gtk4::glib::Propagation::Stop
        });
        let shown_window = window.downgrade();
        let shown_view = popup.clone();
        popup.connect_ready_to_show(move |_| {
            let uri = shown_view
                .uri()
                .map(|uri| uri.to_string())
                .unwrap_or_default();
            if let Some(window) = shown_window.upgrade() {
                if let Some(host) = gtk4::glib::Uri::parse(&uri, gtk4::glib::UriFlags::NONE)
                    .ok()
                    .and_then(|uri| uri.host().map(|host| host.to_string()))
                {
                    window.set_title(Some(&host));
                }
                window.present();
            }
        });
        let closing_window = window.downgrade();
        popup.connect_close(move |_| {
            if let Some(window) = closing_window.upgrade() {
                window.close();
            }
        });
        popup_windows.borrow_mut().push(window);
        Some(popup.upcast())
    });
}

fn is_allowed_host(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    let allowed_suffixes = [
        "roblox.com",
        "apis.roblox.com",
        "rbxcdn.com",
        "arkoselabs.com",
        "funcaptcha.com",
        "recaptcha.net",
        "js.stripe.com",
    ];
    allowed_suffixes
        .iter()
        .any(|&suffix| host == suffix || host.ends_with(&format!(".{suffix}")))
}

fn is_roblox_host(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    host == "roblox.com" || host.ends_with(".roblox.com")
}

fn webview_uri_allowed(uri: &str) -> bool {
    let Ok(parsed) = gtk4::glib::Uri::parse(uri, gtk4::glib::UriFlags::NONE) else {
        return false;
    };
    let scheme = parsed.scheme();
    if scheme.eq_ignore_ascii_case("about") {
        // Embedded frames commonly use these browser-internal documents.
        // Other about: pages are not allowed, and these must not carry an
        // authority or query that could disguise an external navigation.
        return parsed.host().is_none()
            && parsed.userinfo().is_none()
            && parsed.port() == -1
            && parsed.query().is_none()
            && matches!(parsed.path().as_str(), "blank" | "srcdoc");
    }
    scheme.eq_ignore_ascii_case("https")
        && parsed.host().is_some_and(|host| is_allowed_host(&host))
        && parsed.userinfo().is_none()
        && (parsed.port() == -1 || parsed.port() == 443)
}

fn read_roblox_session_cookie(session_dir: &Path) -> Option<String> {
    let contents = std::fs::read_to_string(session_dir.join("roblox-cookies")).ok()?;
    for line in contents.lines().filter(|line| !line.starts_with('#')) {
        let Some((_, encoded_cookies)) = line.split_once('\t') else {
            continue;
        };
        let cookies = roblox_runtime::session::unescape_cookies(encoded_cookies);
        for cookie in cookies.split("; ") {
            let Some((name, value)) = cookie.split_once('=') else {
                continue;
            };
            if name == ".ROBLOSECURITY" && !value.is_empty() {
                return Some(value.to_owned());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_webview_uri_allowed() {
        assert!(webview_uri_allowed("https://www.roblox.com/login"));
        assert!(webview_uri_allowed("https://auth.roblox.com/v1/login"));
        assert!(webview_uri_allowed("https://roblox.com"));
        assert!(webview_uri_allowed("https://client-telemetry.roblox.com"));
        assert!(webview_uri_allowed("https://t6.rbxcdn.com/test"));
        assert!(webview_uri_allowed(
            "https://client-api.arkoselabs.com/fc/api"
        ));
        assert!(webview_uri_allowed("about:blank"));
        assert!(webview_uri_allowed("about:srcdoc"));

        // Disallowed schemes
        assert!(!webview_uri_allowed("http://www.roblox.com"));
        assert!(!webview_uri_allowed("file:///etc/passwd"));
        assert!(!webview_uri_allowed("javascript:alert(1)"));
        assert!(!webview_uri_allowed("about:config"));

        // Disallowed hosts
        assert!(!webview_uri_allowed("https://evil.com"));
        assert!(!webview_uri_allowed("https://not-roblox.com"));
        assert!(!webview_uri_allowed("https://roblox.com.attacker.com"));

        // Disallowed credentials or custom ports
        assert!(!webview_uri_allowed("https://user:pass@www.roblox.com"));
        assert!(!webview_uri_allowed("https://www.roblox.com:8080"));
    }
}
