//! Deck desktop shell (Tauri 2) — C10b.
//!
//! A pure shell around the Deck server: loads the server URL in a webview
//! (localhost default, overridable at runtime via `--url <value>` or the
//! `DECK_SERVER_URL` env var), a tray icon with a live unread badge, a global
//! hotkey (default CmdOrCtrl+Shift+D) that shows/hides the window, and the
//! internal auto-update scaffolding (NSIS installer + signed updater).
//!
//! See the README section "Desktop (Tauri)" for the release/signing flow and
//! the update-feed expectations. This binary is a separate release unit from
//! deck-server: no path dependency, same HTTP/WS surface a browser uses.
//!
//! The main window is created programmatically in `setup` rather than via
//! tauri.conf.json `app.windows`, because its URL is resolved at runtime
//! (dev: Vite dev server; release: the override chain) and Tauri 2.13 has no
//! API to re-point an already-created webview at another URL.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tauri::image::Image;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Listener, Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};
use tauri_plugin_updater::UpdaterExt;

/// The window the shell manages (label used at creation in `setup`).
const MAIN_WINDOW: &str = "main";
/// Tray id — the unread listener looks the tray up by this id.
const TRAY_ID: &str = "deck-tray";
/// Event name the web bundle emits (web/src/desktop-bridge.ts) with the total
/// unread count, for the tray badge.
const UNREAD_EVENT: &str = "deck:unread";
/// Default hotkey: CmdOrCtrl+Shift+D (Windows: Ctrl+Shift+D, macOS:
/// Cmd+Shift+D). Change it by editing this constant.
const GLOBAL_HOTKEY: &str = "CmdOrCtrl+Shift+D";
/// Committed default server URL (repo rules: localhost placeholders only).
/// Real deployments override at runtime — never edit this constant per host.
const DEFAULT_SERVER_URL: &str = "http://localhost:8080";
/// Window geometry (the window is created in `setup`, not in tauri.conf.json).
const WINDOW_WIDTH: f64 = 1280.0;
const WINDOW_HEIGHT: f64 = 800.0;
const WINDOW_MIN_WIDTH: f64 = 900.0;
const WINDOW_MIN_HEIGHT: f64 = 600.0;

/// 32x32 RGBA tray icon, embedded at compile time (brand teal square with a
/// white 'D', generated with a throwaway Python PNG writer; validated as a
/// decodable 8-bit RGBA PNG). `expect` is safe: it is static bytes in the
/// repo, not a runtime input.
const TRAY_ICON_PNG: &[u8] = include_bytes!("../icons/icon-32.png");

/// Tray title for the unread badge: empty at 0 (no "0 unread" noise in the
/// Windows system tray), "{n} unread" otherwise. Negative counts (a bug
/// would have to deliver one) are treated as 0.
fn format_tray_title(count: i64) -> String {
    if count <= 0 {
        String::new()
    } else {
        format!("{count} unread")
    }
}

/// Tooltip mirrors the badge on platforms without tray titles (Linux),
/// where `set_title` is a no-op.
fn format_tray_tooltip(count: i64) -> String {
    if count <= 0 {
        "Deck".to_string()
    } else {
        format!("Deck — {count} unread")
    }
}

/// Server-URL precedence, as a pure fn for unit testing:
/// explicit `--url <value>` CLI arg > DECK_SERVER_URL env var > default.
/// Empty-string values fall through to the next level (a set-but-empty env
/// var must not blank the URL).
fn resolve_server_url(cli_args: &[String], env_url: Option<&str>) -> String {
    let from_cli = cli_args
        .iter()
        .position(|a| a == "--url")
        .and_then(|i| cli_args.get(i + 1));
    if let Some(u) = from_cli {
        if !u.is_empty() {
            return u.clone();
        }
    }
    if let Some(u) = env_url {
        if !u.is_empty() {
            return u.to_string();
        }
    }
    DEFAULT_SERVER_URL.to_string()
}

/// Global-hotkey behavior: visible -> hide; hidden -> show + focus.
fn toggle_window(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window(MAIN_WINDOW) {
        if window.is_visible().unwrap_or(false) {
            let _ = window.hide();
        } else {
            let _ = window.show();
            let _ = window.set_focus();
        }
    }
}

/// Decode the embedded tray PNG (tauri `image-png` feature). A failure
/// means a corrupted repo asset — the caller falls back to the window icon
/// rather than aborting startup.
fn load_tray_icon() -> Option<Image<'static>> {
    Image::from_bytes(TRAY_ICON_PNG).ok()
}

/// Shared "Check for updates" logic (tray menu + the startup env gate).
///
/// No silent auto-install: an update is only installed after the user
/// confirms in the native dialog (tauri-plugin-dialog). A missing/placeholder
/// signing key or an unreachable feed surfaces as an error dialog — never a
/// crash, never a blocked startup.
async fn check_for_updates(app: &tauri::AppHandle) {
    use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};

    let updater = match app.updater() {
        Ok(u) => u,
        Err(e) => {
            // E.g. the placeholder pubkey in tauri.conf.json not replaced
            // yet (see README "Desktop (Tauri)" -> release flow).
            app.dialog()
                .message(format!("Update check failed: {e}"))
                .title("Deck update")
                .show(|_| {});
            return;
        }
    };
    match updater.check().await {
        Ok(Some(update)) => {
            let version = update.version.clone();
            let app2 = app.clone();
            app.dialog()
                .message(format!("Deck {version} is available. Install it now?"))
                .title("Deck update")
                .buttons(MessageDialogButtons::YesNo)
                .show(move |install_now| {
                    if !install_now {
                        return;
                    }
                    // download_and_install() is async (download, verify
                    // against the configured public key, install); the
                    // dialog callback is sync, so hop onto the app's
                    // singleton runtime. On Windows the plugin exits the
                    // process after launching the installer, so the success
                    // dialog is mainly meaningful on other platforms.
                    tauri::async_runtime::spawn(async move {
                        match update.download_and_install(|_done, _total| {}, || {}).await {
                            Ok(()) => {
                                app2.dialog()
                                    .message("Installed. Restart Deck to run the new version.")
                                    .title("Deck update")
                                    .show(|_| {});
                            }
                            Err(e) => {
                                app2.dialog()
                                    .message(format!("Install failed: {e}"))
                                    .title("Deck update")
                                    .show(|_| {});
                            }
                        }
                    });
                });
        }
        Ok(None) => {
            app.dialog()
                .message("Deck is up to date.")
                .title("Deck update")
                .show(|_| {});
        }
        Err(e) => {
            // Common in dev: the internal feed is unreachable, or the
            // placeholder pubkey in tauri.conf.json has not been replaced.
            app.dialog()
                .message(format!("Update check failed: {e}"))
                .title("Deck update")
                .show(|_| {});
        }
    }
}

/// Background update check at startup — OFF by default: the internal feed
/// may be down, and startup must never block or fail on it. Opt in with
/// DECK_DESKTOP_CHECK_UPDATES=1. Runs on its own thread with a short settle
/// delay so the first dialog never lands before the window is up.
fn maybe_startup_update_check(app: &tauri::AppHandle) {
    let enabled = std::env::var("DECK_DESKTOP_CHECK_UPDATES")
        .map(|v| v == "1")
        .unwrap_or(false);
    if !enabled {
        return;
    }
    let handle = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(2));
        tauri::async_runtime::block_on(check_for_updates(&handle));
    });
}

fn main() {
    // Runtime URL override (see resolve_server_url). The committed
    // tauri.conf.json only carries the localhost default; the real server
    // address is a per-machine value, read here at startup.
    let cli_args: Vec<String> = std::env::args().skip(1).collect();
    let env_url = std::env::var("DECK_SERVER_URL")
        .ok()
        .filter(|s| !s.is_empty());

    let builder = tauri::Builder::default()
        // Plugins: global hotkey, signed updater, native dialogs. All three
        // are driven from Rust — the web bundle never invokes them, so the
        // capability file only grants core:default (see capabilities/).
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_dialog::init())
        .setup(move |app| {
            // Tray-resident lifecycle: closing the window HIDES it; only the
            // tray "Quit" menu item exits the process (flag + app.exit).
            app.manage(Arc::new(AtomicBool::new(false)));

            // The main window, created here so its URL can be resolved at
            // runtime (see the module docs for why not tauri.conf.json).
            let webview_url = if cfg!(dev) {
                // Dev: Vite dev server (devUrl), whose proxy forwards the
                // API/WS to the local deck server.
                WebviewUrl::App("index.html".into())
            } else {
                // Release: resolved server URL. An unparseable override
                // falls back to the default instead of failing to start.
                let url_str = resolve_server_url(&cli_args, env_url.as_deref());
                println!("deck-desktop: server URL {url_str}");
                let parsed = tauri::Url::parse(&url_str).unwrap_or_else(|e| {
                    eprintln!(
                        "deck-desktop: ignoring invalid server URL {url_str}: {e}; \
                             falling back to {DEFAULT_SERVER_URL}"
                    );
                    // The constant is a valid URL by construction.
                    tauri::Url::parse(DEFAULT_SERVER_URL).expect("default URL is valid")
                });
                WebviewUrl::External(parsed)
            };
            let _main = WebviewWindowBuilder::new(app, MAIN_WINDOW, webview_url)
                .title("Deck")
                .inner_size(WINDOW_WIDTH, WINDOW_HEIGHT)
                .min_inner_size(WINDOW_MIN_WIDTH, WINDOW_MIN_HEIGHT)
                .build()?;

            // Tray: the unread badge rides on `deck:unread` events emitted by
            // the web bundle (web/src/desktop-bridge.ts, from Shell.tsx).
            let tray_icon = load_tray_icon().or_else(|| app.default_window_icon().cloned());
            let Some(tray_icon) = tray_icon else {
                // Embedded PNG undecodable AND no bundle icon — nothing to
                // show in the tray, so refuse to half-start.
                return Err("deck-desktop: no tray icon available".into());
            };
            let open = MenuItem::with_id(app, "open", "Open Deck", true, None::<&str>)?;
            let check = MenuItem::with_id(
                app,
                "check-updates",
                "Check for updates",
                true,
                None::<&str>,
            )?;
            let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open, &check, &quit])?;
            let _tray = TrayIconBuilder::with_id(TRAY_ID)
                .icon(tray_icon)
                .tooltip("Deck")
                .menu(&menu)
                // Left-click = toggle the window (not "open the menu"); the
                // menu is right-click / "Open Deck".
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "open" => {
                        if let Some(window) = app.get_webview_window(MAIN_WINDOW) {
                            let _ = window.show();
                            let _ = window.set_focus();
                        }
                    }
                    "check-updates" => {
                        let handle = app.clone();
                        tauri::async_runtime::spawn(async move {
                            check_for_updates(&handle).await;
                        });
                    }
                    "quit" => {
                        // Set the lifecycle flag first so the close handler
                        // lets the window actually close (see below).
                        app.state::<Arc<AtomicBool>>().store(true, Ordering::SeqCst);
                        app.exit(0);
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        let app = tray.app_handle();
                        toggle_window(app);
                    }
                })
                .build(app)?;

            // Unread badge: title (Windows) + tooltip (fallback platforms).
            // Clone: app.handle() borrows, but the listener closure is 'static.
            let handle = app.handle().clone();
            // Tauri 2.13 delivers the payload as a JSON string
            // (tauri::Event::payload -> &str), so parse it; a malformed
            // payload degrades to a 0 badge instead of dropping the
            // listener.
            app.listen(UNREAD_EVENT, move |event: tauri::Event| {
                let count = serde_json::from_str::<serde_json::Value>(event.payload())
                    .ok()
                    .and_then(|v| v.get("count").and_then(|c| c.as_i64()))
                    .unwrap_or(0);
                if let Some(tray) = handle.tray_by_id(TRAY_ID) {
                    let _ = tray.set_title(Some(&format_tray_title(count)));
                    let _ = tray.set_tooltip(Some(&format_tray_tooltip(count)));
                }
            });

            // Global hotkey — registered at ready (setup runs on
            // RunEvent::Ready). Toggle semantics live in toggle_window.
            app.global_shortcut()
                .on_shortcut(GLOBAL_HOTKEY, move |app, _shortcut, event| {
                    if event.state == ShortcutState::Pressed {
                        toggle_window(app);
                    }
                })?;

            maybe_startup_update_check(app.handle());

            Ok(())
        })
        .on_window_event(|window, event| {
            // Hide-instead-of-quit (tray-resident). The flag is only set by
            // the tray "Quit" menu item, which also calls app.exit(0).
            if let WindowEvent::CloseRequested { api, .. } = event {
                if !window
                    .app_handle()
                    .state::<Arc<AtomicBool>>()
                    .load(Ordering::SeqCst)
                {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        });

    // No single-instance behavior: one shell per user session is enough for
    // a single-company desktop, and a second launch should just open another
    // window rather than being silently absorbed.
    if let Err(e) = builder.run(tauri::generate_context!()) {
        eprintln!("deck-desktop: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_title_is_empty_at_zero() {
        assert_eq!(format_tray_title(0), "");
    }

    #[test]
    fn tray_title_counts_up() {
        assert_eq!(format_tray_title(1), "1 unread");
        assert_eq!(format_tray_title(99), "99 unread");
        assert_eq!(format_tray_title(1000), "1000 unread");
    }

    #[test]
    fn tray_title_never_shows_negative_counts() {
        assert_eq!(format_tray_title(-5), "");
    }

    #[test]
    fn tray_tooltip_falls_back_to_plain_name_at_zero() {
        assert_eq!(format_tray_tooltip(0), "Deck");
        assert_eq!(format_tray_tooltip(7), "Deck — 7 unread");
    }

    #[test]
    fn url_default_without_args_or_env() {
        assert_eq!(resolve_server_url(&[], None), "http://localhost:8080");
    }

    #[test]
    fn url_env_beats_default() {
        assert_eq!(
            resolve_server_url(&[], Some("http://deck.example.com:9000/")),
            "http://deck.example.com:9000/"
        );
    }

    #[test]
    fn url_cli_arg_beats_env() {
        let args = vec!["--url".to_string(), "http://cli-host:1234/".to_string()];
        assert_eq!(
            resolve_server_url(&args, Some("http://env-host:4321/")),
            "http://cli-host:1234/"
        );
    }

    #[test]
    fn url_empty_values_fall_through() {
        // Set-but-empty env must not blank the URL...
        assert_eq!(resolve_server_url(&[], Some("")), DEFAULT_SERVER_URL);
        // ...and a --url with no value after it must not either.
        let args = vec!["--url".to_string()];
        assert_eq!(
            resolve_server_url(&args, Some("http://env-host:1/")),
            "http://env-host:1/"
        );
        let args = vec!["--url".to_string(), String::new()];
        assert_eq!(resolve_server_url(&args, None), DEFAULT_SERVER_URL);
    }

    #[test]
    fn url_unknown_args_are_ignored() {
        let args = vec!["--other".to_string(), "value".to_string()];
        assert_eq!(resolve_server_url(&args, None), DEFAULT_SERVER_URL);
    }
}
