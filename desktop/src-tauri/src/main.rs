#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use koyuki_ipc::PeerView;
use koyukibridge::clip::{
    ClipHistoryEntry, clear_history_at, default_history_path, delete_history_item_at, load_history,
    pin_history_item_at,
};
use koyukibridge::config::{
    BridgeSettings, apply_setting_kv, default_config_path, load_settings, save_settings_to,
};
use koyukibridge::fs::FsEntry;
use koyukibridge::ipc::build_ipc_client;
use koyukibridge::photo::PhotoEntry;
use koyukibridge::remote::MediaAction;
use koyukibridge::sys::{BridgeCaps, PowerAction, SysStats};
use std::path::PathBuf;

fn err_str(e: impl std::fmt::Display) -> String {
    e.to_string()
}

#[tauri::command]
async fn list_peers() -> Result<Vec<PeerView>, String> {
    let client = build_ipc_client().map_err(err_str)?;
    client.peers().await.map_err(err_str)
}

#[tauri::command]
async fn get_sys_stats(peer: String) -> Result<SysStats, String> {
    let client = build_ipc_client().map_err(err_str)?;
    koyukibridge::request_sys_stats_checked(&client, &peer)
        .await
        .map_err(err_str)
}

#[tauri::command]
async fn get_caps(peer: String) -> Result<BridgeCaps, String> {
    let client = build_ipc_client().map_err(err_str)?;
    koyukibridge::request_caps_checked(&client, &peer)
        .await
        .map_err(err_str)
}

#[tauri::command]
async fn list_fs(peer: String, path: Option<String>) -> Result<Vec<FsEntry>, String> {
    let client = build_ipc_client().map_err(err_str)?;
    koyukibridge::list_remote_fs_checked(&client, &peer, path)
        .await
        .map_err(err_str)
}

#[tauri::command]
async fn drop_file(peer: String, file_path: String) -> Result<(usize, u64), String> {
    let client = build_ipc_client().map_err(err_str)?;
    koyukibridge::drop_file_checked(&client, &peer, &PathBuf::from(file_path))
        .await
        .map_err(err_str)
}

#[tauri::command]
async fn fs_mkdir(peer: String, path: String) -> Result<(), String> {
    let client = build_ipc_client().map_err(err_str)?;
    koyukibridge::fs_mkdir_checked(&client, &peer, &path)
        .await
        .map_err(err_str)
}

#[tauri::command]
async fn fs_rm(peer: String, path: String) -> Result<(), String> {
    let client = build_ipc_client().map_err(err_str)?;
    koyukibridge::fs_delete_checked(&client, &peer, &path)
        .await
        .map_err(err_str)
}

#[tauri::command]
async fn pull_fs(peer: String, remote_path: String, out_path: String) -> Result<u64, String> {
    let client = build_ipc_client().map_err(err_str)?;
    koyukibridge::pull_remote_fs_checked(&client, &peer, &remote_path, &PathBuf::from(out_path))
        .await
        .map_err(err_str)
}

#[tauri::command]
async fn take_screenshot(peer: String) -> Result<String, String> {
    let client = build_ipc_client().map_err(err_str)?;
    let tmp = std::env::temp_dir().join(format!("koyuki-ui-shot-{}.png", std::process::id()));
    koyukibridge::request_screenshot_checked(&client, &peer, &tmp)
        .await
        .map_err(err_str)?;
    let bytes = tokio::fs::read(&tmp).await.map_err(err_str)?;
    let _ = tokio::fs::remove_file(&tmp).await;
    Ok(format!("data:image/png;base64,{}", STANDARD.encode(&bytes)))
}

#[tauri::command]
async fn send_media(peer: String, action: String) -> Result<(), String> {
    let parsed = match action.as_str() {
        "play_pause" => MediaAction::PlayPause,
        "stop" => MediaAction::Stop,
        "next" => MediaAction::Next,
        "prev" => MediaAction::Prev,
        "vol_up" => MediaAction::VolUp,
        "vol_down" => MediaAction::VolDown,
        "mute" => MediaAction::Mute,
        other => return Err(format!("unknown media action: {other}")),
    };
    let client = build_ipc_client().map_err(err_str)?;
    koyukibridge::send_media_checked(&client, &peer, parsed)
        .await
        .map_err(err_str)
}

#[tauri::command]
async fn send_power(peer: String, action: String) -> Result<(), String> {
    let parsed = match action.as_str() {
        "lock" => PowerAction::Lock,
        "unlock" => PowerAction::Unlock,
        other => return Err(format!("unsupported UI action: {other}")),
    };
    let client = build_ipc_client().map_err(err_str)?;
    koyukibridge::send_power_checked(&client, &peer, parsed)
        .await
        .map_err(err_str)
}

#[tauri::command]
async fn open_url(peer: String, url: String) -> Result<(), String> {
    let client = build_ipc_client().map_err(err_str)?;
    koyukibridge::send_open_url_checked(&client, &peer, &url)
        .await
        .map_err(err_str)
}

#[tauri::command]
async fn list_apps(peer: String) -> Result<Vec<String>, String> {
    let client = build_ipc_client().map_err(err_str)?;
    koyukibridge::list_remote_apps_checked(&client, &peer)
        .await
        .map_err(err_str)
}

#[tauri::command]
async fn launch_app(peer: String, alias: String) -> Result<(), String> {
    let client = build_ipc_client().map_err(err_str)?;
    koyukibridge::send_launch_checked(&client, &peer, &alias)
        .await
        .map_err(err_str)
}

#[tauri::command]
async fn ring_peer(peer: String, seconds: u32) -> Result<(), String> {
    let client = build_ipc_client().map_err(err_str)?;
    koyukibridge::send_ring_checked(&client, &peer, seconds)
        .await
        .map_err(err_str)
}

#[tauri::command]
async fn send_notify(peer: String, title: String, body: String) -> Result<(), String> {
    let client = build_ipc_client().map_err(err_str)?;
    koyukibridge::send_notify_checked(&client, &peer, &title, &body)
        .await
        .map_err(err_str)
}

#[tauri::command]
async fn list_photos(peer: String, limit: usize) -> Result<Vec<PhotoEntry>, String> {
    let client = build_ipc_client().map_err(err_str)?;
    koyukibridge::list_remote_photos_checked(&client, &peer, limit)
        .await
        .map_err(err_str)
}

#[tauri::command]
fn get_clip_history(limit: usize) -> Vec<ClipHistoryEntry> {
    load_history(limit)
}

#[tauri::command]
fn pin_clip(index: usize, pinned: bool) -> Result<(), String> {
    pin_history_item_at(&default_history_path(), index, pinned).map_err(err_str)
}

#[tauri::command]
fn rm_clip(index: usize) -> Result<(), String> {
    delete_history_item_at(&default_history_path(), index).map_err(err_str)
}

#[tauri::command]
fn clear_clip(all: bool) -> Result<usize, String> {
    clear_history_at(&default_history_path(), !all).map_err(err_str)
}

#[tauri::command]
fn get_settings() -> BridgeSettings {
    load_settings()
}

#[tauri::command]
fn set_setting(key: String, value: String) -> Result<BridgeSettings, String> {
    let path = default_config_path();
    let mut settings = load_settings();
    apply_setting_kv(&mut settings, &key, &value).map_err(err_str)?;
    save_settings_to(&path, &settings).map_err(err_str)?;
    Ok(settings)
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            list_peers,
            get_sys_stats,
            get_caps,
            list_fs,
            drop_file,
            fs_mkdir,
            fs_rm,
            pull_fs,
            take_screenshot,
            send_media,
            send_power,
            open_url,
            list_apps,
            launch_app,
            ring_peer,
            send_notify,
            list_photos,
            get_clip_history,
            pin_clip,
            rm_clip,
            clear_clip,
            get_settings,
            set_setting,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Koyuki Bridge desktop UI");
}
