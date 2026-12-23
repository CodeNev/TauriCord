//! TauriCord desktop application.
//!
//! Two windows:
//! * `main` — the native TauriCord shell (Discord launcher, Network,
//!   Proxy Settings, Performance, About), plain HTML/CSS/JS with no
//!   framework, served from the app bundle.
//! * `discord` — the official Discord web application
//!   (https://discord.com/app) in the system WebView (WebView2 on
//!   Windows, WebKitGTK on Linux), with a persistent data directory
//!   so login sessions and the HTTP cache survive restarts. Discord's
//!   code is never modified, injected into, or proxied at the TLS
//!   layer; when the TCPR proxy is enabled the WebView simply uses
//!   TauriCord's loopback SOCKS5 bridge as its proxy.

use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Instant;

use serde::Serialize;
use tauri::{AppHandle, Manager, State, WebviewUrl, WebviewWindowBuilder};
use tauricord_core::{ProxyEntry, Settings, DISCORD_URL};
use tauricord_proxy_client::{start_bridge, test_connection, Bridge};
use tauricord_storage::SettingsStore;
use tokio::sync::Mutex;

struct AppState {
    store: SettingsStore,
    settings: StdMutex<Settings>,
    bridge: Mutex<Option<Bridge>>,
    webview_dir: PathBuf,
    started: Instant,
}

#[derive(Serialize)]
struct StatusReport {
    proxy_enabled: bool,
    active_proxy_id: Option<String>,
    active_proxy_name: Option<String>,
    bridge_status: String,
    bridge_address: Option<String>,
    bytes_sent: u64,
    bytes_received: u64,
    frames_sent: u64,
    frames_received: u64,
    discord_open: bool,
}

#[derive(Serialize)]
struct PerformanceReport {
    version: String,
    uptime_seconds: u64,
    binary_bytes: u64,
    webview_cache_bytes: u64,
    settings_path: String,
    platform: String,
}

fn dir_size(path: &PathBuf) -> u64 {
    let mut total = 0u64;
    if let Ok(entries) = std::fs::read_dir(path) {
        for entry in entries.flatten() {
            if let Ok(meta) = entry.metadata() {
                if meta.is_dir() {
                    total += dir_size(&entry.path());
                } else {
                    total += meta.len();
                }
            }
        }
    }
    total
}

async fn restart_bridge(state: &AppState) -> Result<String, String> {
    let settings = state.settings.lock().unwrap().clone();
    let mut bridge_slot = state.bridge.lock().await;
    if let Some(old) = bridge_slot.take() {
        old.stop();
    }
    if !settings.proxy_enabled {
        return Ok("Proxy disabled; Discord will connect directly.".into());
    }
    let Some(active) = settings.active_proxy().cloned() else {
        return Ok("No proxy selected; Discord will connect directly.".into());
    };
    match start_bridge(active, settings.bridge_port).await {
        Ok(bridge) => {
            let addr = bridge.local_addr.to_string();
            *bridge_slot = Some(bridge);
            Ok(format!("TCPR bridge listening on {addr} (loopback only)."))
        }
        Err(e) => Err(e.to_string()),
    }
}

fn open_discord_window(
    app: &AppHandle,
    state: &AppState,
    proxy_url: Option<String>,
) -> Result<(), String> {
    if let Some(window) = app.get_webview_window("discord") {
        let _ = window.show();
        let _ = window.set_focus();
        return Ok(());
    }
    let url: tauri::Url = DISCORD_URL
        .parse()
        .map_err(|e| format!("bad Discord URL: {e}"))?;
    let mut builder = WebviewWindowBuilder::new(app, "discord", WebviewUrl::External(url))
        .title("TauriCord — Discord")
        .inner_size(1280.0, 800.0)
        .min_inner_size(720.0, 480.0)
        .center()
        // Persistent profile: cookies/session + HTTP cache live here
        // and are reused on every launch, which is what makes warm
        // starts fast. Nothing here touches Discord's own code.
        .data_directory(state.webview_dir.clone());
    if let Some(proxy) = proxy_url {
        let parsed: tauri::Url = proxy.parse().map_err(|e| format!("bad proxy URL: {e}"))?;
        builder = builder.proxy_url(parsed);
    }
    builder.build().map_err(|e| e.to_string())?;
    Ok(())
}

async fn current_proxy_url(state: &AppState) -> Option<String> {
    let bridge_slot = state.bridge.lock().await;
    bridge_slot
        .as_ref()
        .map(|b| format!("socks5://{}", b.local_addr))
}

#[tauri::command]
fn get_settings(state: State<'_, Arc<AppState>>) -> Settings {
    state.settings.lock().unwrap().clone()
}

#[tauri::command]
async fn save_settings(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    settings: Settings,
) -> Result<String, String> {
    let state = state.inner().clone();
    let state = &state;
    let settings = settings.normalized();
    if settings.proxy_enabled {
        if let Some(active) = settings.active_proxy() {
            active.validate_for_connect().map_err(|e| e.to_string())?;
        }
    }
    state.store.save(&settings).map_err(|e| e.to_string())?;
    *state.settings.lock().unwrap() = settings;
    let message = restart_bridge(state).await?;
    // The WebView proxy is fixed at window creation, so switching
    // between direct and proxied recreates the Discord window. The
    // persistent profile keeps the login session and cache.
    if app.get_webview_window("discord").is_some() {
        if let Some(window) = app.get_webview_window("discord") {
            let _ = window.close();
        }
        let proxy_url = current_proxy_url(state).await;
        open_discord_window(&app, state, proxy_url)?;
        return Ok(format!(
            "{message} Discord window reopened with the new network settings."
        ));
    }
    Ok(message)
}

#[tauri::command]
async fn test_proxy(settings: Settings) -> Result<u64, String> {
    let settings = settings.normalized();
    let active = settings
        .active_proxy()
        .ok_or_else(|| "no proxy selected".to_string())?;
    let latency = test_connection(active).await.map_err(|e| e.to_string())?;
    Ok(latency.as_millis() as u64)
}

#[derive(Serialize)]
struct PingResult {
    id: String,
    ms: Option<u64>,
    error: Option<String>,
}

/// Authenticated ping of one proxy (full Noise handshake + Hello +
/// Ping/Pong), exactly like Telegram's proxy ping.
#[tauri::command]
async fn ping_proxy(entry: ProxyEntry) -> Result<u64, String> {
    let latency = test_connection(&entry).await.map_err(|e| e.to_string())?;
    Ok(latency.as_millis() as u64)
}

#[tauri::command]
async fn ping_all_proxies(settings: Settings) -> Vec<PingResult> {
    let settings = settings.normalized();
    let mut tasks = Vec::new();
    for entry in settings.proxies.clone() {
        tasks.push(tokio::spawn(async move {
            match test_connection(&entry).await {
                Ok(latency) => PingResult {
                    id: entry.id.clone(),
                    ms: Some(latency.as_millis() as u64),
                    error: None,
                },
                Err(e) => PingResult {
                    id: entry.id.clone(),
                    ms: None,
                    error: Some(e.to_string()),
                },
            }
        }));
    }
    let mut results = Vec::new();
    for task in tasks {
        if let Ok(result) = task.await {
            results.push(result);
        }
    }
    results
}

async fn apply_and_reopen(app: &AppHandle, state: &AppState) -> Result<String, String> {
    let message = restart_bridge(state).await?;
    if app.get_webview_window("discord").is_some() {
        if let Some(window) = app.get_webview_window("discord") {
            let _ = window.close();
        }
        let proxy_url = current_proxy_url(state).await;
        open_discord_window(app, state, proxy_url)?;
        return Ok(format!(
            "{message} Discord window reopened with the new network settings."
        ));
    }
    Ok(message)
}

/// Telegram-style one-tap connect from the proxy panel.
#[tauri::command]
async fn connect_proxy(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    id: String,
) -> Result<String, String> {
    let state = state.inner().clone();
    let state = &state;
    {
        let mut settings = state.settings.lock().unwrap();
        let entry = settings
            .proxies
            .iter()
            .find(|p| p.id == id)
            .ok_or_else(|| "proxy not found".to_string())?
            .clone();
        entry.validate_for_connect().map_err(|e| e.to_string())?;
        settings.active_proxy_id = Some(id);
        settings.proxy_enabled = true;
        let normalized = settings.clone().normalized();
        *settings = normalized;
        state.store.save(&settings).map_err(|e| e.to_string())?;
    }
    apply_and_reopen(&app, state).await
}

#[tauri::command]
async fn disconnect_proxy(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<String, String> {
    let state = state.inner().clone();
    let state = &state;
    {
        let mut settings = state.settings.lock().unwrap();
        settings.proxy_enabled = false;
        let normalized = settings.clone().normalized();
        *settings = normalized;
        state.store.save(&settings).map_err(|e| e.to_string())?;
    }
    apply_and_reopen(&app, state).await
}

#[tauri::command]
fn window_minimize(app: AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.minimize();
    }
}

#[tauri::command]
fn window_toggle_maximize(app: AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        if window.is_maximized().unwrap_or(false) {
            let _ = window.unmaximize();
        } else {
            let _ = window.maximize();
        }
    }
}

#[tauri::command]
fn window_close(app: AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.close();
    }
}

#[tauri::command]
async fn get_status(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<StatusReport, String> {
    let state = state.inner().clone();
    let state = &state;
    let settings = state.settings.lock().unwrap().clone();
    let bridge_slot = state.bridge.lock().await;
    let (bridge_status, bridge_address, stats) = match bridge_slot.as_ref() {
        Some(bridge) => {
            let stats = bridge
                .stats()
                .await
                .map(|s| s.snapshot())
                .unwrap_or((0, 0, 0, 0));
            (
                bridge.status().label(),
                Some(bridge.local_addr.to_string()),
                stats,
            )
        }
        None => {
            if settings.proxy_enabled {
                ("Not running".to_string(), None, (0, 0, 0, 0))
            } else {
                (
                    "Direct connection (proxy disabled)".to_string(),
                    None,
                    (0, 0, 0, 0),
                )
            }
        }
    };
    Ok(StatusReport {
        proxy_enabled: settings.proxy_enabled,
        active_proxy_id: settings.active_proxy_id.clone(),
        active_proxy_name: settings.active_proxy().map(|p| p.display_name()),
        bridge_status,
        bridge_address,
        bytes_sent: stats.0,
        bytes_received: stats.1,
        frames_sent: stats.2,
        frames_received: stats.3,
        discord_open: app.get_webview_window("discord").is_some(),
    })
}

#[tauri::command]
async fn open_discord(app: AppHandle, state: State<'_, Arc<AppState>>) -> Result<(), String> {
    let state = state.inner().clone();
    let state = &state;
    // Make sure the bridge is up before Discord starts loading, so
    // the first gateway connection already goes through the proxy.
    {
        let settings = state.settings.lock().unwrap().clone();
        let bridge_missing = state.bridge.lock().await.is_none();
        if settings.proxy_enabled && bridge_missing {
            restart_bridge(state).await?;
        }
    }
    let proxy_url = current_proxy_url(state).await;
    open_discord_window(&app, state, proxy_url)
}

#[tauri::command]
fn close_discord(app: AppHandle) {
    if let Some(window) = app.get_webview_window("discord") {
        let _ = window.close();
    }
}

#[tauri::command]
fn get_performance(state: State<'_, Arc<AppState>>) -> PerformanceReport {
    let binary_bytes = std::env::current_exe()
        .and_then(|p| std::fs::metadata(p))
        .map(|m| m.len())
        .unwrap_or(0);
    PerformanceReport {
        version: env!("CARGO_PKG_VERSION").to_string(),
        uptime_seconds: state.started.elapsed().as_secs(),
        binary_bytes,
        webview_cache_bytes: dir_size(&state.webview_dir),
        settings_path: state.store.path().display().to_string(),
        platform: format!("{} / {}", std::env::consts::OS, std::env::consts::ARCH),
    }
}

/// Delete the WebView profile (cache *and* Discord session). The
/// Discord window is closed first; the user will need to log in
/// again afterwards. Exposed deliberately, never automatic.
#[tauri::command]
async fn clear_webview_profile(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<String, String> {
    let state = state.inner().clone();
    let state = &state;
    if let Some(window) = app.get_webview_window("discord") {
        let _ = window.close();
        // Give WebView2/WebKit a moment to release file locks.
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    }
    if state.webview_dir.exists() {
        std::fs::remove_dir_all(&state.webview_dir).map_err(|e| e.to_string())?;
    }
    Ok("WebView cache and Discord session cleared. You will need to log in again.".into())
}

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            let data_dir = app
                .path()
                .app_data_dir()
                .expect("application data directory must be available");
            std::fs::create_dir_all(&data_dir).ok();
            let store = SettingsStore::new(data_dir.join("settings.json"));
            let settings = store.load().unwrap_or_default().normalized();
            let webview_dir = data_dir.join("webview");
            std::fs::create_dir_all(&webview_dir).ok();
            let open_on_start = settings.open_discord_on_start;
            let proxy_enabled = settings.proxy_enabled;
            app.manage(Arc::new(AppState {
                store,
                settings: StdMutex::new(settings),
                bridge: Mutex::new(None),
                webview_dir,
                started: Instant::now(),
            }));
            if proxy_enabled || open_on_start {
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    let state = handle.state::<Arc<AppState>>().inner().clone();
                    if proxy_enabled {
                        if let Err(e) = restart_bridge(&state).await {
                            tracing::warn!(error = %e, "could not start TCPR bridge");
                        }
                    }
                    if open_on_start {
                        let proxy_url = current_proxy_url(&state).await;
                        if let Err(e) = open_discord_window(&handle, &state, proxy_url) {
                            tracing::warn!(error = %e, "could not open Discord window");
                        }
                    }
                });
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_settings,
            save_settings,
            test_proxy,
            ping_proxy,
            ping_all_proxies,
            connect_proxy,
            disconnect_proxy,
            window_minimize,
            window_toggle_maximize,
            window_close,
            get_status,
            open_discord,
            close_discord,
            get_performance,
            clear_webview_profile
        ])
        .run(tauri::generate_context!())
        .expect("error while running TauriCord");
}
