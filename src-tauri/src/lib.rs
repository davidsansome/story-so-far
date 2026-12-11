mod window_state;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use storysofar_core::config::AppConfig;
use storysofar_core::exporter::{export_sidecar_json, export_sidecar_sqlite};
use storysofar_core::server::{build_router, AppState};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Manager, State, WindowEvent};
use tauri_plugin_opener::OpenerExt;
use tracing::{error, info};
use window_state::{window_state_path, WindowSizeTracker};

struct DesktopState {
    api_base_url: String,
    app_state: AppState,
    needs_window_restore: AtomicBool,
}

fn should_start_minimized<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    args.into_iter().skip(1).any(|arg| {
        matches!(
            arg.as_ref(),
            "--minimized" | "--start-minimized" | "--hidden" | "--tray"
        )
    })
}

fn show_main_window(app: &tauri::AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let desktop = app.state::<DesktopState>();
        if desktop.needs_window_restore.swap(false, Ordering::SeqCst) {
            app.state::<WindowSizeTracker>().restore_window(&win);
        }
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
    }
}

#[tauri::command]
fn get_api_base_url(state: State<'_, DesktopState>) -> String {
    state.api_base_url.clone()
}

#[tauri::command]
fn open_data_dir(app: tauri::AppHandle, state: State<'_, DesktopState>) -> Result<(), String> {
    let dir = state.app_state.config_snapshot().data_dir;
    let _ = std::fs::create_dir_all(&dir);
    app.opener()
        .open_path(dir.to_string_lossy().to_string(), None::<&str>)
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn export_book_sidecar(
    state: State<'_, DesktopState>,
    book_id: String,
    format: String,
    output_path: String,
) -> Result<String, String> {
    if format != "sqlite" && format != "json" {
        return Err("format must be 'json' or 'sqlite'".to_string());
    }
    let db = state.app_state.db.clone();
    let path = PathBuf::from(output_path);
    let written = tauri::async_runtime::spawn_blocking(move || match format.as_str() {
        "sqlite" => export_sidecar_sqlite(&db, &book_id, &path).map_err(|e| e.to_string()),
        "json" => export_sidecar_json(&db, &book_id, &path).map_err(|e| e.to_string()),
        _ => Err("format must be 'json' or 'sqlite'".to_string()),
    })
    .await
    .map_err(|e| e.to_string())??;
    Ok(written.to_string_lossy().to_string())
}

fn find_static_dir() -> Option<PathBuf> {
    // When running in dev or release, serve frontend/dist over LAN if present
    let candidates = [
        PathBuf::from("frontend/dist"),
        PathBuf::from("../frontend/dist"),
    ];
    for c in candidates {
        if c.join("index.html").is_file() {
            return Some(c);
        }
    }
    None
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "storysofar_core=info,storysofar_desktop=info".into()),
        )
        .try_init();

    let config = AppConfig::load_or_default();
    let app_state = AppState::new(config.clone()).expect("Failed to initialize StorySoFar state");
    let bind_host = config.server_host.clone();
    let bind_port = config.server_port;
    let api_base_url = format!("http://127.0.0.1:{bind_port}");

    let server_state = app_state.clone();
    let static_dir = find_static_dir();
    let window_size_tracker = WindowSizeTracker::new(window_state_path());
    let start_minimized = should_start_minimized(std::env::args());

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .manage(DesktopState {
            api_base_url,
            app_state: app_state.clone(),
            needs_window_restore: AtomicBool::new(true),
        })
        .manage(window_size_tracker)
        .invoke_handler(tauri::generate_handler![
            get_api_base_url,
            open_data_dir,
            export_book_sidecar
        ])
        .setup(move |app| {
            // Bind the embedded Axum server synchronously so it is ready before the WebView fetches /api/books
            let addr_str = format!("{bind_host}:{bind_port}");
            let std_listener = match addr_str.parse::<SocketAddr>() {
                Ok(addr) => match std::net::TcpListener::bind(addr) {
                    Ok(listener) => {
                        if let Err(err) = listener.set_nonblocking(true) {
                            error!("Failed to set StorySoFar listener nonblocking: {err}");
                            None
                        } else {
                            info!("StorySoFar embedded server listening on http://{addr}");
                            Some(listener)
                        }
                    }
                    Err(err) => {
                        error!("Failed to bind StorySoFar server to {addr}: {err}");
                        None
                    }
                },
                Err(err) => {
                    error!("Invalid bind address '{addr_str}': {err}");
                    None
                }
            };

            let warmup_state = server_state.clone();
            tauri::async_runtime::spawn(async move {
                // Pre-warm provider detection in the background so it doesn't delay UI startup
                let _ = warmup_state.get_or_detect_providers().await;
            });

            if let Some(std_listener) = std_listener {
                tauri::async_runtime::spawn(async move {
                    let router = build_router(server_state, static_dir);
                    match tokio::net::TcpListener::from_std(std_listener) {
                        Ok(listener) => {
                            if let Err(err) = axum::serve(listener, router).await {
                                error!("Embedded server error: {err}");
                            }
                        }
                        Err(err) => {
                            error!("Failed to convert StorySoFar listener for Tokio: {err}");
                        }
                    }
                });
            }

            // System tray so generation & KOReader Wi-Fi sync can keep running in the background
            let show_item = MenuItem::with_id(app, "show", "Open StorySoFar", true, None::<&str>)?;
            let quit_item = MenuItem::with_id(app, "quit", "Quit StorySoFar", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show_item, &quit_item])?;

            let tray = TrayIconBuilder::with_id("main-tray")
                .icon(tauri::include_image!("icons/32x32.png"))
                .menu(&menu)
                .show_menu_on_left_click(false)
                .tooltip("StorySoFar — Ebook Companion & Sync Server")
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "show" => {
                        show_main_window(app);
                    }
                    "quit" => {
                        let desktop = app.state::<DesktopState>();
                        if !desktop.needs_window_restore.load(Ordering::SeqCst) {
                            let tracker = app.state::<WindowSizeTracker>();
                            if let Some(win) = app.get_webview_window("main") {
                                tracker.record_from_webview_window(&win);
                            }
                            tracker.save();
                        }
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
                        show_main_window(tray.app_handle());
                    }
                })
                .build(app)?;
            app.manage(tray);

            if start_minimized {
                info!("Starting StorySoFar hidden in system tray (--minimized)");
            } else {
                show_main_window(app.handle());
            }

            Ok(())
        })
        .on_window_event(move |window, event| {
            if window.label() != "main" {
                return;
            }
            match event {
                WindowEvent::Resized(size) => {
                    let desktop = window.app_handle().state::<DesktopState>();
                    if !desktop.needs_window_restore.load(Ordering::SeqCst) {
                        let tracker = window.app_handle().state::<WindowSizeTracker>();
                        tracker.record_resize(window, *size);
                    }
                }
                WindowEvent::CloseRequested { api, .. } => {
                    let tracker = window.app_handle().state::<WindowSizeTracker>();
                    tracker.record_from_window(window);
                    tracker.save();

                    let close_to_tray = app_state.config_snapshot().close_to_tray;
                    if close_to_tray {
                        api.prevent_close();
                        let _ = window.hide();
                    }
                }
                WindowEvent::Destroyed => {
                    let tracker = window.app_handle().state::<WindowSizeTracker>();
                    tracker.save();
                }
                _ => {}
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running StorySoFar Tauri application");
}

#[cfg(test)]
mod tests {
    use super::should_start_minimized;

    #[test]
    fn start_minimized_defaults_to_false() {
        assert!(!should_start_minimized(["storysofar-desktop.exe"]));
        assert!(!should_start_minimized([
            "storysofar-desktop.exe",
            "--other-flag"
        ]));
    }

    #[test]
    fn start_minimized_matches_supported_flags() {
        assert!(should_start_minimized([
            "storysofar-desktop.exe",
            "--minimized"
        ]));
        assert!(should_start_minimized([
            "storysofar-desktop.exe",
            "--start-minimized"
        ]));
        assert!(should_start_minimized([
            "storysofar-desktop.exe",
            "--tray"
        ]));
        assert!(should_start_minimized([
            "storysofar-desktop.exe",
            "--hidden"
        ]));
    }

    #[test]
    fn start_minimized_ignores_argv0() {
        assert!(!should_start_minimized(["--minimized"]));
    }
}
