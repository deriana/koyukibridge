#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use koyuki_ipc::PeerView;
use koyukibridge::app::PhoneAppEntry;
use koyukibridge::clip::{
    ClipHistoryEntry, clear_history_at, default_history_path, delete_history_item_at, load_history,
    pin_history_item_at,
};
use koyukibridge::config::{
    BridgeSettings, apply_setting_kv, default_config_path, load_settings, save_settings_to,
};
use koyukibridge::fs::FsEntry;
use koyukibridge::ipc::build_ipc_client;
use koyukibridge::notif::{
    ActiveCall, MirroredNotif, clear_notifs_at, default_notifs_path, load_active_calls,
    load_notifs, remove_notif_at,
};
use koyukibridge::photo::PhotoEntry;
use koyukibridge::remote::MediaAction;
use koyukibridge::rules::{AutomationRule, default_rules_path, load_rules_from, set_rule_enabled_at};
use koyukibridge::sys::{BridgeCaps, PowerAction, SysStats};
use serde::Serialize;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::Emitter;
use tokio::sync::oneshot;
use tokio::task::AbortHandle;

/// Running SSH proxies by peer name.
#[derive(Default)]
struct SshProxies(Mutex<HashMap<String, (u16, AbortHandle)>>);

#[derive(Clone, Serialize)]
struct MirrorView {
    id: String,
    peer: String,
    label: String,
    app: Option<String>,
    low: bool,
    port: u16,
}

/// Payload of the `mirror-failed` event.
#[derive(Clone, Serialize)]
struct MirrorFailed {
    peer: String,
    error: String,
}

struct MirrorSlot {
    view: MirrorView,
    stop_tx: Option<oneshot::Sender<()>>,
}

#[derive(Default)]
struct MirrorSessions {
    next_id: AtomicU64,
    active: Arc<Mutex<HashMap<String, MirrorSlot>>>,
}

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
async fn fs_rename(peer: String, from: String, to: String) -> Result<(), String> {
    let client = build_ipc_client().map_err(err_str)?;
    koyukibridge::fs_rename_checked(&client, &peer, &from, &to)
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
async fn list_phone_apps(peer: String) -> Result<Vec<PhoneAppEntry>, String> {
    let client = build_ipc_client().map_err(err_str)?;
    koyukibridge::list_phone_apps_checked(&client, &peer)
        .await
        .map_err(err_str)
}

#[tauri::command]
async fn start_mirror(
    window: tauri::Window,
    mirrors: tauri::State<'_, MirrorSessions>,
    peer: String,
    app: Option<String>,
    label: Option<String>,
    low: bool,
) -> Result<MirrorView, String> {
    let client = build_ipc_client().map_err(err_str)?;
    let mut running = koyukibridge::start_mirror_checked(
        &client,
        &peer,
        app.clone(),
        label.clone(),
        low,
    )
    .await
    .map_err(|e| format!("{e:#}"))?;

    let id = format!(
        "m-{}",
        mirrors.next_id.fetch_add(1, Ordering::Relaxed) + 1
    );
    let view = MirrorView {
        id: id.clone(),
        peer: peer.clone(),
        label: label.or_else(|| app.clone()).unwrap_or_else(|| format!("{peer} screen")),
        app,
        low,
        port: running.port,
    };

    let (stop_tx, mut stop_rx) = oneshot::channel::<()>();
    {
        let mut map = mirrors.active.lock().map_err(err_str)?;
        map.insert(
            id.clone(),
            MirrorSlot {
                view: view.clone(),
                stop_tx: Some(stop_tx),
            },
        );
    }

    let active_map = mirrors.active.clone();
    tokio::spawn(async move {
        let ended = tokio::select! {
            ended = running.wait() => ended,
            _ = &mut stop_rx => Ok(()),
        };
        running.cleanup().await;
        if let Ok(mut map) = active_map.lock() {
            map.remove(&id);
        }
        if let Err(err) = ended {
            let _ = window.emit("mirror-failed", MirrorFailed { peer, error: format!("{err:#}") });
        }
    });

    Ok(view)
}

#[tauri::command]
fn stop_mirror(mirrors: tauri::State<'_, MirrorSessions>, id: String) {
    if let Ok(mut map) = mirrors.active.lock()
        && let Some(mut slot) = map.remove(&id)
        && let Some(tx) = slot.stop_tx.take()
    {
        let _ = tx.send(());
    }
}

#[tauri::command]
fn list_mirrors(mirrors: tauri::State<'_, MirrorSessions>) -> Vec<MirrorView> {
    let Ok(map) = mirrors.active.lock() else {
        return Vec::new();
    };
    map.values().map(|s| s.view.clone()).collect()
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
async fn ring_stop(peer: String) -> Result<(), String> {
    let client = build_ipc_client().map_err(err_str)?;
    koyukibridge::send_ring_stop_checked(&client, &peer)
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
fn list_notifs(limit: usize) -> Vec<MirroredNotif> {
    load_notifs(limit)
}

#[tauri::command]
async fn reply_notif(peer: String, key: String, text: String) -> Result<(), String> {
    let client = build_ipc_client().map_err(err_str)?;
    koyukibridge::send_notif_reply_checked(&client, &peer, &key, &text)
        .await
        .map_err(err_str)
}

#[tauri::command]
async fn dismiss_notif(peer: String, key: String) -> Result<(), String> {
    let client = build_ipc_client().map_err(err_str)?;
    koyukibridge::send_notif_dismiss_checked(&client, &peer, &key)
        .await
        .map_err(err_str)
}

#[tauri::command]
fn remove_local_notif(from_node_id: String, key: String) -> Result<bool, String> {
    remove_notif_at(&default_notifs_path(), &from_node_id, &key).map_err(err_str)
}

#[tauri::command]
fn clear_notifs() -> Result<usize, String> {
    clear_notifs_at(&default_notifs_path()).map_err(err_str)
}

#[tauri::command]
fn list_active_calls() -> Vec<ActiveCall> {
    load_active_calls()
}

#[tauri::command]
async fn send_call_action(peer: String, key: String, action: String) -> Result<(), String> {
    let client = build_ipc_client().map_err(err_str)?;
    koyukibridge::send_call_action_checked(&client, &peer, &key, &action)
        .await
        .map_err(err_str)
}

#[tauri::command]
async fn list_photos(peer: String, limit: usize, offset: usize) -> Result<Vec<PhotoEntry>, String> {
    let client = build_ipc_client().map_err(err_str)?;
    koyukibridge::list_remote_photos_checked(&client, &peer, limit, offset)
        .await
        .map_err(err_str)
}

#[tauri::command]
async fn pull_photo(
    peer: String,
    name: String,
    id: Option<String>,
    out_path: String,
) -> Result<u64, String> {
    let client = build_ipc_client().map_err(err_str)?;
    koyukibridge::pull_remote_photo_checked(&client, &peer, &name, id, &PathBuf::from(out_path))
        .await
        .map_err(err_str)
}

#[tauri::command]
async fn photo_thumb(peer: String, name: String, id: Option<String>) -> Result<String, String> {
    let client = build_ipc_client().map_err(err_str)?;
    let image = koyukibridge::remote_photo_thumb_checked(&client, &peer, &name, id)
        .await
        .map_err(err_str)?;
    Ok(format!("data:image/jpeg;base64,{}", STANDARD.encode(&image)))
}

#[tauri::command]
async fn ssh_proxy_start(
    proxies: tauri::State<'_, SshProxies>,
    peer: String,
    port: u16,
) -> Result<(), String> {
    if ssh_proxy_list(proxies.clone()).contains_key(&peer) {
        return Err(format!("SSH proxy for {peer} is already running"));
    }
    let client = build_ipc_client().map_err(err_str)?;
    let target = peer.clone();
    let mut task =
        tokio::spawn(async move { koyukibridge::ssh_proxy_checked(&client, &target, port).await });
    // The proxy runs until it is stopped, so ending this early means the port or the peer failed.
    match tokio::time::timeout(Duration::from_millis(700), &mut task).await {
        Ok(Ok(Err(err))) => Err(format!("{err:#}")),
        Ok(_) => Err("SSH proxy stopped unexpectedly".into()),
        Err(_) => {
            let mut running = proxies.0.lock().map_err(err_str)?;
            running.insert(peer, (port, task.abort_handle()));
            Ok(())
        }
    }
}

#[tauri::command]
fn ssh_proxy_stop(proxies: tauri::State<'_, SshProxies>, peer: String) {
    if let Ok(mut running) = proxies.0.lock()
        && let Some((_, task)) = running.remove(&peer)
    {
        task.abort();
    }
}

#[tauri::command]
fn ssh_proxy_list(proxies: tauri::State<'_, SshProxies>) -> HashMap<String, u16> {
    let Ok(mut running) = proxies.0.lock() else {
        return HashMap::new();
    };
    running.retain(|_, (_, task)| !task.is_finished());
    running.iter().map(|(peer, (port, _))| (peer.clone(), *port)).collect()
}

#[tauri::command]
fn list_rules() -> Vec<AutomationRule> {
    load_rules_from(&default_rules_path())
}

#[tauri::command]
fn set_rule_enabled(index: usize, name: String, enabled: bool) -> Result<(), String> {
    set_rule_enabled_at(&default_rules_path(), index, &name, enabled).map_err(err_str)
}

/// Where `bridge.toml` and `bridge-rules.json` live on this machine.
#[tauri::command]
fn get_paths() -> (PathBuf, PathBuf) {
    (default_config_path(), default_rules_path())
}

/// Find an entry by content, since a new clipboard entry shifts every index.
fn clip_index(ts_ms: u64, text: &str) -> Result<usize, String> {
    load_history(usize::MAX)
        .iter()
        .position(|e| e.ts_ms == ts_ms && e.text == text)
        .ok_or_else(|| "this entry is no longer in the history".into())
}

#[tauri::command]
fn get_clip_history(limit: usize) -> Vec<ClipHistoryEntry> {
    load_history(limit)
}

#[tauri::command]
fn pin_clip(ts_ms: u64, text: String, pinned: bool) -> Result<(), String> {
    pin_history_item_at(&default_history_path(), clip_index(ts_ms, &text)?, pinned).map_err(err_str)
}

#[tauri::command]
fn rm_clip(ts_ms: u64, text: String) -> Result<(), String> {
    delete_history_item_at(&default_history_path(), clip_index(ts_ms, &text)?).map_err(err_str)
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
        .manage(SshProxies::default())
        .manage(MirrorSessions::default())
        .invoke_handler(tauri::generate_handler![
            list_peers,
            get_sys_stats,
            get_caps,
            list_fs,
            drop_file,
            fs_mkdir,
            fs_rename,
            fs_rm,
            pull_fs,
            take_screenshot,
            send_media,
            send_power,
            open_url,
            list_apps,
            list_phone_apps,
            start_mirror,
            stop_mirror,
            list_mirrors,
            launch_app,
            ring_peer,
            ring_stop,
            send_notify,
            list_notifs,
            reply_notif,
            dismiss_notif,
            remove_local_notif,
            clear_notifs,
            list_active_calls,
            send_call_action,
            list_photos,
            pull_photo,
            photo_thumb,
            ssh_proxy_start,
            ssh_proxy_stop,
            ssh_proxy_list,
            list_rules,
            set_rule_enabled,
            get_paths,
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
