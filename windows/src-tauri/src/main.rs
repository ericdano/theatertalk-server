//! TheaterTalk Server for Windows: the same server as the Mac app, with a
//! window, a tray icon, settings that are remembered, starting with Windows,
//! and updates. The window is plain HTML in `../ui`; it asks this side for
//! everything through the commands below.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Mutex;

use mumble_server::{ChannelSpec, ServerHandle, Settings, load_or_create_certificate};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, State, WindowEvent};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};
use tauri_plugin_opener::OpenerExt;
use tauri_plugin_updater::UpdaterExt;

const COFFEE: &str = "https://buymeacoffee.com/ericdannewitz";
/// Given by Windows when it starts the app at sign-in: stay in the tray.
const IN_TRAY: &str = "--in-tray";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SavedChannel {
    id: u32,
    parent: u32,
    name: String,
}

/// Settings kept between launches (settings.json), as in the Mac app.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Saved {
    name: String,
    port: u16,
    password: String,
    welcome_text: String,
    max_users: u32,
    start_at_launch: bool,
    channels: Vec<SavedChannel>,
    /// Network interfaces to serve on ("Ethernet", "Wi-Fi"); empty means all.
    interfaces: Vec<String>,
}

impl Default for Saved {
    fn default() -> Self {
        let ch = |id, name: &str| SavedChannel { id, parent: 0, name: name.into() };
        Self {
            name: "TheaterTalk".into(),
            port: mumble_server::DEFAULT_PORT,
            password: String::new(),
            welcome_text: "Welcome to TheaterTalk!".into(),
            max_users: 50,
            start_at_launch: true,
            channels: vec![ch(1, "Stage"), ch(2, "Backstage"), ch(3, "Booth")],
            interfaces: Vec::new(),
        }
    }
}

impl Saved {
    /// Changes that only take effect when the server starts again.
    fn needs_restart(&self, running: &Saved) -> bool {
        self.name != running.name
            || self.port != running.port
            || self.max_users != running.max_users
            || self.interfaces != running.interfaces
    }
}

struct Running {
    handle: ServerHandle,
    settings: Saved,
}

struct AppState {
    dir: PathBuf,
    saved: Mutex<Saved>,
    running: Mutex<Option<Running>>,
    error: Mutex<String>,
    tray: Mutex<Option<(TrayIcon, MenuItem<tauri::Wry>, MenuItem<tauri::Wry>)>>,
}

impl AppState {
    fn save(&self, s: &Saved) {
        let _ = std::fs::create_dir_all(&self.dir);
        if let Ok(text) = serde_json::to_string_pretty(s) {
            let _ = std::fs::write(self.dir.join("settings.json"), text);
        }
    }

    fn start(&self) -> Result<(), String> {
        let mut running = self.running.lock().unwrap();
        if running.is_some() {
            return Ok(());
        }
        let s = self.saved.lock().unwrap().clone();
        let result = (|| {
            let identity = load_or_create_certificate(&self.dir, &s.name).map_err(|e| e.to_string())?;
            let settings = Settings {
                name: s.name.clone(),
                port: s.port,
                password: Some(s.password.clone()).filter(|p| !p.is_empty()),
                welcome_text: s.welcome_text.clone(),
                max_users: s.max_users.max(1),
                channels: s
                    .channels
                    .iter()
                    .map(|c| ChannelSpec { id: Some(c.id), parent: c.parent, name: c.name.clone() })
                    .collect(),
                interfaces: s.interfaces.clone(),
                // Windows has no Bonjour of its own for apps: the server announces itself.
                advertise: true,
                ..Default::default()
            };
            ServerHandle::start(settings, identity).map_err(|e| e.to_string())
        })();
        match result {
            Ok(handle) => {
                *running = Some(Running { handle, settings: s });
                self.error.lock().unwrap().clear();
                Ok(())
            }
            Err(e) => {
                let e = format!("Could not start the server: {e}");
                *self.error.lock().unwrap() = e.clone();
                Err(e)
            }
        }
    }

    fn stop(&self) {
        if let Some(mut r) = self.running.lock().unwrap().take() {
            r.handle.stop();
        }
    }

    fn with<T>(&self, f: impl FnOnce(&ServerHandle) -> T) -> Option<T> {
        self.running.lock().unwrap().as_ref().map(|r| f(&r.handle))
    }

    /// Saves the live channel tree so it comes back on the next start.
    fn keep_channels(&self) {
        let Some(snap) = self.with(|h| h.snapshot()) else { return };
        let mut saved = self.saved.lock().unwrap();
        saved.channels = snap
            .channels
            .into_iter()
            .filter_map(|c| Some(SavedChannel { id: c.id, parent: c.parent?, name: c.name }))
            .collect();
        self.save(&saved);
    }

    /// The tray's status line and Start/Stop item follow the server.
    fn update_tray(&self) {
        let (text, running) = match self.with(|h| h.snapshot()) {
            Some(snap) => (format!("Running · {} connected", snap.users.len()), true),
            None => ("Stopped".to_string(), false),
        };
        if let Some((tray, status, toggle)) = self.tray.lock().unwrap().as_ref() {
            let _ = status.set_text(&text);
            let _ = toggle.set_text(if running { "Stop server" } else { "Start server" });
            let _ = tray.set_tooltip(Some(format!("TheaterTalk Server: {text}")));
        }
    }
}

/// This computer's IPv4 addresses, by network, for "connect to" hints and
/// the network choice in Settings. Link-local addresses are left out.
fn networks() -> Vec<(String, Vec<String>)> {
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    for i in if_addrs::get_if_addrs().unwrap_or_default() {
        let IpAddr::V4(ip) = i.ip() else { continue };
        if ip.is_loopback() || ip.is_link_local() {
            continue;
        }
        match out.iter_mut().find(|(n, _)| *n == i.name) {
            Some((_, ips)) => ips.push(ip.to_string()),
            None => out.push((i.name.clone(), vec![ip.to_string()])),
        }
    }
    out.sort();
    out
}

#[tauri::command]
fn state(st: State<AppState>) -> Value {
    let saved = st.saved.lock().unwrap().clone();
    let running = st.running.lock().unwrap();
    let (live, port, fingerprint, needs_restart) = match running.as_ref() {
        Some(r) => (
            Some(r.handle.snapshot()),
            r.handle.port(),
            r.handle.certificate_fingerprint().to_string(),
            saved.needs_restart(&r.settings),
        ),
        None => (None, saved.port, String::new(), false),
    };
    let shown = running.as_ref().map_or(&saved.interfaces, |r| &r.settings.interfaces).clone();
    drop(running);
    let addresses: Vec<String> = networks()
        .into_iter()
        .filter(|(n, _)| shown.is_empty() || shown.contains(n))
        .flat_map(|(_, ips)| ips)
        .collect();
    let is_running = live.is_some();
    let (channels, users) = match live {
        Some(snap) => (
            snap.channels.into_iter().map(|c| json!({ "id": c.id, "parent": c.parent, "name": c.name })).collect(),
            snap.users
                .into_iter()
                .map(|u| {
                    json!({
                        "session": u.session, "name": u.name, "channel": u.channel, "talking": u.talking,
                        "selfMute": u.self_mute, "selfDeaf": u.self_deaf,
                        "serverMute": u.server_mute, "serverDeaf": u.server_deaf,
                        "address": u.address, "client": u.client,
                        "udp": u.voice_over_udp, "heldOnTcp": u.voice_held_on_tcp, "onlineSecs": u.online_secs,
                    })
                })
                .collect(),
        ),
        None => {
            let mut c = vec![json!({ "id": 0, "parent": null, "name": saved.name })];
            c.extend(saved.channels.iter().map(|c| json!({ "id": c.id, "parent": c.parent, "name": c.name })));
            (c, Vec::<Value>::new())
        }
    };
    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "settings": saved,
        "running": is_running,
        "needsRestart": needs_restart,
        "port": port,
        "fingerprint": fingerprint,
        "addresses": addresses,
        "channels": channels,
        "users": users,
        "error": st.error.lock().unwrap().clone(),
    })
}

#[tauri::command]
fn save_settings(st: State<AppState>, settings: Saved) {
    st.save(&settings);
    // Live: password and welcome message. The rest waits for a restart.
    st.with(|h| {
        h.set_password(Some(settings.password.clone()).filter(|p| !p.is_empty()));
        h.set_welcome_text(&settings.welcome_text);
    });
    *st.saved.lock().unwrap() = settings;
}

#[tauri::command]
fn start(st: State<AppState>) -> Result<(), String> {
    let r = st.start();
    st.update_tray();
    r
}

#[tauri::command]
fn stop(st: State<AppState>) {
    st.stop();
    st.update_tray();
}

#[tauri::command]
fn restart(st: State<AppState>) -> Result<(), String> {
    st.stop();
    start(st)
}

#[tauri::command]
fn add_channel(st: State<AppState>, parent: u32, name: String) {
    let name = name.trim().to_string();
    if name.is_empty() {
        return;
    }
    if st.with(|h| h.add_channel(parent, &name)).is_some() {
        st.keep_channels();
        return;
    }
    let mut saved = st.saved.lock().unwrap();
    let id = saved.channels.iter().map(|c| c.id).max().unwrap_or(0) + 1;
    saved.channels.push(SavedChannel { id, parent, name });
    st.save(&saved);
}

#[tauri::command]
fn rename_channel(st: State<AppState>, id: u32, name: String) {
    let name = name.trim().to_string();
    if name.is_empty() {
        return;
    }
    if id == 0 {
        // The top channel carries the server's name.
        let mut saved = st.saved.lock().unwrap();
        saved.name = name.clone();
        st.save(&saved);
        drop(saved);
        st.with(|h| h.rename_channel(0, &name));
        return;
    }
    if st.with(|h| h.rename_channel(id, &name)).is_some() {
        st.keep_channels();
        return;
    }
    let mut saved = st.saved.lock().unwrap();
    if let Some(c) = saved.channels.iter_mut().find(|c| c.id == id) {
        c.name = name;
    }
    st.save(&saved);
}

#[tauri::command]
fn remove_channel(st: State<AppState>, id: u32) {
    if id == 0 {
        return;
    }
    if st.with(|h| h.remove_channel(id)).is_some() {
        st.keep_channels();
        return;
    }
    let mut saved = st.saved.lock().unwrap();
    let mut doomed = vec![id];
    loop {
        let more: Vec<u32> = saved
            .channels
            .iter()
            .filter(|c| doomed.contains(&c.parent) && !doomed.contains(&c.id))
            .map(|c| c.id)
            .collect();
        if more.is_empty() {
            break;
        }
        doomed.extend(more);
    }
    saved.channels.retain(|c| !doomed.contains(&c.id));
    st.save(&saved);
}

#[tauri::command]
fn user(st: State<AppState>, session: u32, what: String, channel: Option<u32>, on: Option<bool>, reason: Option<String>) {
    st.with(|h| match what.as_str() {
        "move" => h.move_user(session, channel.unwrap_or(0)),
        "mute" => h.set_server_mute(session, on.unwrap_or(true)),
        "deafen" => h.set_server_deaf(session, on.unwrap_or(true)),
        "kick" => h.kick(session, reason.as_deref().unwrap_or("")),
        _ => false,
    });
}

#[tauri::command]
fn message_everyone(st: State<AppState>, text: String) {
    let text = text.trim();
    if !text.is_empty() {
        st.with(|h| h.broadcast_message(text));
    }
}

#[tauri::command]
fn list_networks() -> Value {
    networks().into_iter().map(|(name, ips)| json!({ "name": name, "ipv4": ips })).collect()
}

#[tauri::command]
fn start_with_windows(app: AppHandle, on: Option<bool>) -> Result<bool, String> {
    let launch = app.autolaunch();
    match on {
        Some(true) => launch.enable().map_err(|e| e.to_string())?,
        Some(false) => launch.disable().map_err(|e| e.to_string())?,
        None => {}
    }
    launch.is_enabled().map_err(|e| e.to_string())
}

/// A newer version on GitHub, as `{ version, notes }`, or null.
#[tauri::command]
async fn check_for_update(app: AppHandle) -> Result<Value, String> {
    let update = app.updater().map_err(|e| e.to_string())?.check().await.map_err(|e| e.to_string())?;
    Ok(update.map_or(Value::Null, |u| json!({ "version": u.version, "notes": u.body.unwrap_or_default() })))
}

/// Downloads and installs the newer version, then starts it.
#[tauri::command]
async fn install_update(app: AppHandle) -> Result<(), String> {
    let update = app.updater().map_err(|e| e.to_string())?.check().await.map_err(|e| e.to_string())?;
    let Some(update) = update else { return Ok(()) };
    // Stop first, so devices are told goodbye and the port is free.
    app.state::<AppState>().stop();
    update.download_and_install(|_, _| {}, || {}).await.map_err(|e| e.to_string())?;
    app.restart();
}

#[tauri::command]
fn buy_coffee(app: AppHandle) {
    let _ = app.opener().open_url(COFFEE, None::<&str>);
}

fn show_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

fn main() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new("info"))
        .with_ansi(false)
        .try_init();
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| show_window(app)))
        .plugin(tauri_plugin_autostart::init(MacosLauncher::LaunchAgent, Some(vec![IN_TRAY])))
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            let dir = app.path().app_data_dir()?;
            let saved = std::fs::read_to_string(dir.join("settings.json"))
                .ok()
                .and_then(|t| serde_json::from_str::<Saved>(&t).ok())
                .unwrap_or_default();
            let start_now = saved.start_at_launch;
            app.manage(AppState {
                dir,
                saved: Mutex::new(saved),
                running: Mutex::new(None),
                error: Mutex::new(String::new()),
                tray: Mutex::new(None),
            });

            let status = MenuItem::with_id(app, "status", "Stopped", false, None::<&str>)?;
            let toggle = MenuItem::with_id(app, "toggle", "Start server", true, None::<&str>)?;
            let open = MenuItem::with_id(app, "open", "Open window", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Quit TheaterTalk Server", true, None::<&str>)?;
            let sep = PredefinedMenuItem::separator(app)?;
            let menu = Menu::with_items(app, &[&status, &toggle, &open, &sep, &quit])?;
            let tray = TrayIconBuilder::with_id("main")
                .icon(app.default_window_icon().cloned().ok_or("no icon")?)
                .tooltip("TheaterTalk Server")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, e| match e.id().as_ref() {
                    "toggle" => {
                        let st = app.state::<AppState>();
                        if st.running.lock().unwrap().is_some() {
                            st.stop();
                        } else {
                            let _ = st.start();
                        }
                        st.update_tray();
                    }
                    "open" => show_window(app),
                    "quit" => {
                        app.state::<AppState>().stop();
                        app.exit(0);
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, e| {
                    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                        show_window(tray.app_handle());
                    }
                })
                .build(app)?;
            *app.state::<AppState>().tray.lock().unwrap() = Some((tray, status, toggle));

            let st = app.state::<AppState>();
            if start_now {
                let _ = st.start();
            }
            st.update_tray();
            // Started by Windows at sign-in: run in the tray only.
            if !std::env::args().any(|a| a == IN_TRAY) {
                show_window(app.handle());
            }

            // Keep the tray's count current.
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(2));
                    handle.state::<AppState>().update_tray();
                }
            });

            // Look for a newer version once, shortly after starting.
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                tokio_sleep(5).await;
                if let Ok(Value::Object(u)) = check_for_update(handle.clone()).await {
                    let _ = handle.emit("update-available", Value::Object(u));
                }
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            // Closing the window keeps the server running in the tray.
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .invoke_handler(tauri::generate_handler![
            state,
            save_settings,
            start,
            stop,
            restart,
            add_channel,
            rename_channel,
            remove_channel,
            user,
            message_everyone,
            list_networks,
            start_with_windows,
            check_for_update,
            install_update,
            buy_coffee,
        ])
        .run(tauri::generate_context!())
        .expect("TheaterTalk Server failed to start");
}

async fn tokio_sleep(secs: u64) {
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(secs));
        let _ = tx.send(());
    });
    let _ = tauri::async_runtime::spawn_blocking(move || rx.recv()).await;
}
