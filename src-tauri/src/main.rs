#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod discovery;
mod engine;
#[cfg(target_os = "macos")]
mod menu;
mod model;
mod storage;
use engine::{Engine, Snapshot};
use std::sync::Arc;
use tauri::{Manager, State};
struct AppState {
    engine: Arc<Engine>,
    _discovery: Option<mdns_sd::ServiceDaemon>,
}
#[tauri::command]
fn snapshot(state: State<'_, AppState>) -> Result<Snapshot, String> {
    state.engine.snapshot().map_err(|e| e.to_string())
}
#[tauri::command]
fn trust(state: State<'_, AppState>, id: String, fingerprint: String) -> Result<(), String> {
    state
        .engine
        .trust(&id, &fingerprint)
        .map_err(|e| e.to_string())
}
#[tauri::command]
fn forget(state: State<'_, AppState>, id: String) -> Result<(), String> {
    state.engine.store.forget(&id).map_err(|e| e.to_string())
}
#[tauri::command]
async fn send(
    state: State<'_, AppState>,
    peer_id: String,
    paths: Vec<String>,
) -> Result<String, String> {
    state
        .engine
        .clone()
        .send(peer_id, paths)
        .await
        .map_err(|e| e.to_string())
}
#[tauri::command]
fn pause(state: State<'_, AppState>, id: String) {
    state.engine.pause(id)
}
#[tauri::command]
fn resume(state: State<'_, AppState>, id: String) -> Result<(), String> {
    state.engine.clone().resume(id).map_err(|e| e.to_string())
}
fn main() {
    let app = tauri::Builder::default();
    #[cfg(target_os = "macos")]
    let app = app.menu(menu::chinese);
    app.plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let root = app.path().app_data_dir()?;
            let download = directories::UserDirs::new()
                .and_then(|d| d.download_dir().map(|p| p.to_path_buf()))
                .unwrap_or(root.clone())
                .join("CrossDrop");
            let name = std::env::var("COMPUTERNAME")
                .or_else(|_| std::env::var("HOSTNAME"))
                .unwrap_or_else(|_| match std::env::consts::OS {
                    "macos" => "Mac 电脑".into(),
                    "windows" => "Windows 电脑".into(),
                    _ => "本机电脑".into(),
                });
            let engine = tauri::async_runtime::block_on(Engine::new(root, download, name))?;
            let discovery = match discovery::start(engine.clone()) {
                Ok(d) => Some(d),
                Err(e) => {
                    *engine.discovery_error.lock().unwrap() = e.to_string();
                    None
                }
            };
            app.manage(AppState {
                engine,
                _discovery: discovery,
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            snapshot, trust, forget, send, pause, resume
        ])
        .run(tauri::generate_context!())
        .expect("无法启动 CrossDrop");
}
