#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod discovery;
mod engine;
mod job_files;
#[cfg(target_os = "macos")]
mod menu;
mod model;
mod storage;
use anyhow::Context;
use discovery::Discovery;
use engine::{Engine, Snapshot};
use job_files::JobItem;
use serde::Serialize;
use std::sync::{Arc, Mutex};
use tauri::{Manager, State};
struct AppState {
    engine: Arc<Engine>,
    discovery: Arc<Mutex<Discovery>>,
}
#[derive(Serialize)]
struct DesktopSnapshot {
    #[serde(flatten)]
    engine: Snapshot,
    discovery_enabled: bool,
}
#[tauri::command]
async fn snapshot(state: State<'_, AppState>) -> Result<DesktopSnapshot, String> {
    let discovery = state.discovery.clone();
    let engine = state.engine.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let discovery = discovery.lock().map_err(|_| "无法读取附近设备设置")?;
        Ok(DesktopSnapshot {
            engine: engine.snapshot().map_err(|err| err.to_string())?,
            discovery_enabled: discovery.enabled(),
        })
    })
    .await
    .map_err(|_| "无法读取应用状态")?
}
#[tauri::command]
async fn set_discovery(state: State<'_, AppState>, enabled: bool) -> Result<(), String> {
    let discovery = state.discovery.clone();
    tauri::async_runtime::spawn_blocking(move || {
        discovery
            .lock()
            .map_err(|_| "无法读取附近设备设置")?
            .set_enabled(enabled)
            .map_err(|err| err.to_string())
    })
    .await
    .map_err(|_| "无法更改附近设备设置")?
}
#[tauri::command]
async fn transfer_items(state: State<'_, AppState>, id: String) -> Result<Vec<JobItem>, String> {
    let engine = state.engine.clone();
    tauri::async_runtime::spawn_blocking(move || {
        job_files::items(&engine.store, &id).map_err(|err| err.to_string())
    })
    .await
    .map_err(|_| "无法读取传输文件列表")?
}
#[tauri::command]
async fn open_transfer_item(
    state: State<'_, AppState>,
    id: String,
    index: usize,
    reveal: bool,
) -> Result<(), String> {
    let engine = state.engine.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let path = job_files::item_path(&engine.store, &engine.download, &id, index)
            .map_err(|err| err.to_string())?;
        if reveal {
            tauri_plugin_opener::reveal_item_in_dir(&path).context("无法在文件管理器中显示该项目")
        } else {
            tauri_plugin_opener::open_path(&path, None::<&str>)
                .context("无法打开该项目，请确认系统已设置默认应用")
        }
        .map_err(|err| err.to_string())
    })
    .await
    .map_err(|_| "文件操作未完成，请重试")?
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
            let discovery = Arc::new(Mutex::new(Discovery::load(engine.clone())));
            app.manage(AppState { engine, discovery });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            snapshot,
            set_discovery,
            transfer_items,
            open_transfer_item,
            trust,
            forget,
            send,
            pause,
            resume
        ])
        .build(tauri::generate_context!())
        .expect("无法启动 CrossDrop")
        .run(|app, event| {
            if let tauri::RunEvent::Exit = event {
                let state = app.state::<AppState>();
                let Ok(mut discovery) = state.discovery.lock() else {
                    return;
                };
                let _ = discovery.shutdown();
            }
        });
}
