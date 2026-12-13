#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod common;
mod converter;
mod downloader;

use common::*;
use converter::{ConvOpts, Target, ToolInfo};
use downloader::{Engine, Opts, PlaylistInfo};
use std::{collections::HashMap, path::PathBuf, sync::{Arc, Mutex}};
use tauri::{AppHandle, Emitter as _, State};
use tauri_plugin_dialog::DialogExt;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct Conv {
    tokens: Mutex<HashMap<u32, CancellationToken>>,
}

#[derive(Clone, serde::Serialize)]
struct Progress {
    id: u32,
    percent: Option<f64>,
    line: String,
}

fn emitter(app: &AppHandle, event: &'static str, id: u32) -> Emitter {
    let app = app.clone();
    Arc::new(move |percent, line| {
        let _ = app.emit(event, Progress { id, percent, line });
    })
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(f).await.map_err(|e| e.to_string())
}

// ---------- التحميل ----------
#[tauri::command]
async fn download(app: AppHandle, engine: State<'_, Engine>, id: u32, opts: Opts) -> Result<(), String> {
    engine.run(emitter(&app, "progress", id), id, opts).await
}

#[tauri::command]
fn pause(engine: State<'_, Engine>, id: u32) {
    engine.pause(id);
}

#[tauri::command]
async fn expand_playlist(engine: State<'_, Engine>, url: String, cookies: String) -> Result<PlaylistInfo, String> {
    engine.expand_playlist(&url, &cookies).await
}

#[tauri::command]
fn open_folder() -> Result<(), String> {
    downloader::open_dir(&downloads_dir())
}

#[tauri::command]
fn open_converted() -> Result<(), String> {
    downloader::open_dir(&converted_dir())
}

#[tauri::command]
async fn update_engine(app: AppHandle, engine: State<'_, Engine>) -> Result<String, String> {
    engine.update_engine(&emitter(&app, "engine-log", 0)).await
}

#[tauri::command]
fn tools_status() -> Vec<ToolInfo> {
    converter::tools_status()
}

// ---------- الإعدادات ----------
#[tauri::command]
fn get_settings() -> serde_json::Value {
    serde_json::json!({
        "downloadDir": downloads_dir().to_string_lossy(),
        "defaultDir": default_downloads_dir().to_string_lossy(),
        "version": env!("CARGO_PKG_VERSION"),
    })
}

#[tauri::command]
fn set_download_dir(path: String) -> Result<(), String> {
    set_downloads_dir(PathBuf::from(path))
}

#[tauri::command]
async fn pick_folder(app: AppHandle) -> Result<Option<String>, String> {
    blocking(move || app.dialog().file().blocking_pick_folder().and_then(|p| p.into_path().ok()).map(|p| p.to_string_lossy().into_owned())).await
}

// ---------- ملفات / جلسات ----------
#[derive(serde::Serialize)]
struct TextFile {
    name: String,
    text: String,
}

#[tauri::command]
async fn pick_text_file(app: AppHandle) -> Result<Option<TextFile>, String> {
    let p = blocking(move || app.dialog().file().add_filter("نص", &["txt"]).blocking_pick_file().and_then(|p| p.into_path().ok())).await?;
    match p {
        Some(p) => Ok(Some(TextFile {
            name: p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            text: std::fs::read_to_string(&p).map_err(|e| e.to_string())?,
        })),
        None => Ok(None),
    }
}

#[tauri::command]
fn read_text_file(path: String) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| e.to_string())
}

#[tauri::command]
async fn save_session(app: AppHandle, json: String) -> Result<Option<String>, String> {
    let p = blocking(move || {
        app.dialog().file().add_filter("جلسة كيميت", &["kemet"]).set_file_name("kemet-session.kemet").blocking_save_file().and_then(|p| p.into_path().ok())
    })
    .await?;
    match p {
        Some(p) => {
            std::fs::write(&p, json).map_err(|e| e.to_string())?;
            Ok(Some(p.to_string_lossy().into_owned()))
        }
        None => Ok(None),
    }
}

#[tauri::command]
async fn open_session(app: AppHandle) -> Result<Option<String>, String> {
    let p = blocking(move || app.dialog().file().add_filter("جلسة كيميت", &["kemet", "json"]).blocking_pick_file().and_then(|p| p.into_path().ok())).await?;
    match p {
        Some(p) => Ok(Some(std::fs::read_to_string(p).map_err(|e| e.to_string())?)),
        None => Ok(None),
    }
}

fn autosave_path() -> PathBuf {
    app_dir().join("session.kemet")
}

#[tauri::command]
fn autosave_write(json: String) -> Result<(), String> {
    std::fs::create_dir_all(app_dir()).map_err(|e| e.to_string())?;
    let tmp = autosave_path().with_extension("tmp");
    std::fs::write(&tmp, json).map_err(|e| e.to_string())?;
    std::fs::rename(tmp, autosave_path()).map_err(|e| e.to_string())
}

#[tauri::command]
fn autosave_read() -> Option<String> {
    std::fs::read_to_string(autosave_path()).ok()
}

// ---------- التحويلات ----------
#[derive(serde::Serialize)]
struct FileInfo {
    path: String,
    name: String,
    size: u64,
    ext: String,
}

fn info_of(p: &str) -> Option<FileInfo> {
    let pb = PathBuf::from(p);
    let md = std::fs::metadata(&pb).ok().filter(|m| m.is_file())?;
    Some(FileInfo { path: p.to_string(), name: pb.file_name()?.to_string_lossy().into_owned(), size: md.len(), ext: converter::ext_of(&pb) })
}

#[tauri::command]
fn file_info(paths: Vec<String>) -> Vec<FileInfo> {
    paths.iter().filter_map(|p| info_of(p)).collect()
}

#[tauri::command]
async fn pick_convert_files(app: AppHandle) -> Result<Vec<FileInfo>, String> {
    let ps = blocking(move || app.dialog().file().blocking_pick_files()).await?;
    Ok(ps.unwrap_or_default().into_iter().filter_map(|p| p.into_path().ok()).filter_map(|p| info_of(&p.to_string_lossy())).collect())
}

#[tauri::command]
async fn convert_targets(ext: String) -> Result<Vec<Target>, String> {
    blocking(move || converter::targets_for(&ext)).await
}

#[tauri::command]
async fn convert(app: AppHandle, st: State<'_, Conv>, id: u32, path: String, target: String, opts: ConvOpts) -> Result<String, String> {
    let token = CancellationToken::new();
    st.tokens.lock().unwrap().insert(id, token.clone());
    let r = converter::convert(emitter(&app, "conv-progress", id), token, PathBuf::from(path), target, opts).await;
    st.tokens.lock().unwrap().remove(&id);
    r.map(|p| p.to_string_lossy().into_owned())
}

#[tauri::command]
fn convert_cancel(st: State<'_, Conv>, id: u32) {
    if let Some(t) = st.tokens.lock().unwrap().remove(&id) {
        t.cancel();
    }
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(Engine::new())
        .manage(Conv::default())
        .setup(|_| {
            load_settings();
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            download, pause, expand_playlist, open_folder, open_converted, update_engine, tools_status, get_settings, set_download_dir,
            pick_folder, pick_text_file, read_text_file, save_session, open_session, autosave_write, autosave_read, file_info,
            pick_convert_files, convert_targets, convert, convert_cancel
        ])
        .run(tauri::generate_context!())
        .expect("error while running Kemet Download");
}
