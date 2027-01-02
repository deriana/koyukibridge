#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use koyuki_ipc::PeerView;
use koyukibridge::app::{
    ChatMessage, PhoneAppEntry, PhoneControlStatus, clear_chat_messages, default_deck_pages_json,
    load_chat_messages, load_deck_pages_json, save_deck_pages_json,
};
use koyukibridge::clip::{
    ClipHistoryEntry, clear_history_at, copy_image_bytes_to_clipboard, default_history_path,
    delete_history_item_at, load_history, pin_history_item_at,
};
use koyukibridge::config::{
    BridgeSettings, apply_setting_kv, default_config_path, load_settings, update_settings,
};
use koyukibridge::fs::FsEntry;
use koyukibridge::ipc::build_ipc_client;
use koyukibridge::notif::{
    ActiveCall, MirroredNotif, clear_notifs_at, default_notifs_path, load_active_calls,
    load_notifs, remove_notif_at,
};
use koyukibridge::pair_lan::{
    LanPairService, LocalIdentity, NearbyDevice, PairAttempt, PendingPairRequest, discover_nearby,
    generate_6digit_code, redeem_short_code,
};
use koyukibridge::photo::{PhotoAlbum, PhotoEntry};
use koyukibridge::remote::{MediaAction, NowPlaying, collect_now_playing};
use koyukibridge::rules::{AutomationRule, default_rules_path, load_rules_from, set_rule_enabled_at};
use koyukibridge::sys::{BridgeCaps, PowerAction, SysStats};
use koyukibridge::timeline::{TimelineEntry, clear_timeline as clear_timeline_store, load_timeline};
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

#[derive(Default)]
struct StandardPhoneMirrors {
    next_id: AtomicU64,
    active: Arc<Mutex<HashMap<String, oneshot::Sender<()>>>>,
}

#[derive(Default)]
struct LanPairState(Arc<tokio::sync::OnceCell<LanPairService>>);

#[derive(Clone, Serialize)]
struct PairSessionView {
    ticket: String,
    short_code: String,
    expires_at_ms: u64,
}

/// A ticket that waits until the user says that both screens show the same PIN.
#[derive(Clone, Serialize)]
struct PairOffer {
    node_id: String,
    ticket: String,
}

#[derive(Clone, Serialize)]
struct PhoneMirrorMetaEvent {
    id: String,
    width: u32,
    height: u32,
}

#[derive(Clone, Serialize)]
struct PhoneMirrorFrameEvent {
    id: String,
    key: bool,
    seq: u32,
    data: String,
}

#[derive(Clone, Serialize)]
struct PhoneMirrorEndedEvent {
    id: String,
    error: Option<String>,
}

fn err_str(e: impl std::fmt::Display) -> String {
    e.to_string()
}

async fn resolve_local_identity() -> Result<LocalIdentity, String> {
    let client = build_ipc_client().map_err(err_str)?;
    let info = client.self_info().await.map_err(err_str)?;
    let settings = load_settings();
    let display_name = settings
        .device_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or(info.meta.name);
    let mut lan_ips: Vec<std::net::Ipv4Addr> = info
        .direct_addrs
        .iter()
        .filter_map(|addr| addr.parse::<std::net::SocketAddrV4>().ok())
        .map(|addr| *addr.ip())
        .filter(|ip| ip.is_private())
        .collect();
    lan_ips.sort_unstable();
    lan_ips.dedup();
    Ok(LocalIdentity {
        lan_ips,
        node_id: info.meta.node_id,
        name: display_name,
        os: std::env::consts::OS.to_string(),
        device_kind: koyukibridge::sys::detect_device_kind(),
    })
}

async fn ensure_lan_pair(holder: &Arc<tokio::sync::OnceCell<LanPairService>>) -> Result<LanPairService, String> {
    let id = resolve_local_identity().await.ok();
    let svc = holder
        .get_or_try_init(|| async { LanPairService::start(id.clone()).await.map_err(err_str) })
        .await?
        .clone();
    if let Some(id) = id {
        svc.set_identity(id);
    }
    Ok(svc)
}

#[tauri::command]
async fn pair_create_session(
    lan_pair: tauri::State<'_, LanPairState>,
    ttl_secs: Option<u64>,
) -> Result<PairSessionView, String> {
    let ttl = ttl_secs.unwrap_or(120).clamp(30, 300);
    let client = build_ipc_client().map_err(err_str)?;
    let resp = client.pair(ttl).await.map_err(err_str)?;
    let short_code = generate_6digit_code();
    let svc = ensure_lan_pair(&lan_pair.0).await?;
    svc.register_short_code(&short_code, ttl);
    let expires_at_ms = koyukibridge::clip::now_ms() + ttl * 1000;
    Ok(PairSessionView {
        ticket: resp.ticket,
        short_code,
        expires_at_ms,
    })
}

#[tauri::command]
async fn pair_join_ticket(ticket: String, node_id: Option<String>) -> Result<String, String> {
    let clean = ticket.trim();
    if clean.is_empty() {
        return Err("Paste a koyuki1:... ticket first".into());
    }
    let client = build_ipc_client().map_err(err_str)?;
    let rec = match node_id {
        Some(id) => client.join_from(clean, &id).await,
        None => client.join(clean).await,
    }
    .map_err(err_str)?;
    Ok(rec.name)
}

#[tauri::command]
async fn pair_join_short_code(code: String) -> Result<String, String> {
    let me = resolve_local_identity().await?;
    let (host, ticket) = redeem_short_code(&code, &me)
        .await
        .map_err(|err| format!("{err:#}"))?;
    let client = build_ipc_client().map_err(err_str)?;
    let rec = client.join_from(&ticket, &host).await.map_err(err_str)?;
    Ok(rec.name)
}

#[tauri::command]
async fn pair_discover_nearby(
    lan_pair: tauri::State<'_, LanPairState>,
) -> Result<Vec<NearbyDevice>, String> {
    let id = resolve_local_identity().await?;
    let _ = ensure_lan_pair(&lan_pair.0).await;
    discover_nearby(&id, 1300).await.map_err(err_str)
}

#[tauri::command]
async fn pair_request_nearby(
    app: tauri::AppHandle,
    device: NearbyDevice,
) -> Result<PairOffer, String> {
    let me = resolve_local_identity().await?;
    let attempt = PairAttempt::start(&device, &me, None)
        .await
        .map_err(|err| format!("{err:#}"))?;
    app.emit("pair-pin", attempt.pin.clone()).map_err(err_str)?;
    let node_id = attempt.host_node_id.clone();
    let ticket = attempt.ticket().await.map_err(err_str)?;
    Ok(PairOffer { node_id, ticket })
}

#[tauri::command]
async fn pair_list_incoming(
    lan_pair: tauri::State<'_, LanPairState>,
) -> Result<Vec<PendingPairRequest>, String> {
    let svc = ensure_lan_pair(&lan_pair.0).await?;
    Ok(svc.list_pending_requests())
}

#[tauri::command]
async fn pair_respond_incoming(
    lan_pair: tauri::State<'_, LanPairState>,
    id: String,
    accept: bool,
) -> Result<(), String> {
    let svc = ensure_lan_pair(&lan_pair.0).await?;
    if accept {
        let from = svc
            .pending_node_id(&id)
            .ok_or("Pair request already expired")?;
        let client = build_ipc_client().map_err(err_str)?;
        let resp = client.pair_for(120, &from).await.map_err(err_str)?;
        if !svc.respond_pending(&id, Ok(resp.ticket)) {
            return Err("Pair request already expired".into());
        }
    } else {
        svc.respond_pending(&id, Err("Declined by user".into()));
    }
    Ok(())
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
        "sleep" => PowerAction::Sleep,
        "hibernate" => PowerAction::Hibernate,
        "screen_off" => PowerAction::ScreenOff,
        "reboot" => PowerAction::Reboot,
        "shutdown" => PowerAction::Shutdown,
        other => return Err(format!("unsupported UI action: {other}")),
    };
    let client = build_ipc_client().map_err(err_str)?;
    koyukibridge::send_power_checked(&client, &peer, parsed)
        .await
        .map_err(err_str)
}

#[tauri::command]
async fn wake_peer(node_id: String, peer_name: String) -> Result<String, String> {
    let settings = load_settings();
    let macs = settings
        .peer_wol_macs
        .get(&node_id)
        .cloned()
        .unwrap_or_default();
    if macs.is_empty() {
        return Err(format!(
            "No saved MAC address for {peer_name} yet. Connect once while it is online first."
        ));
    }
    let mut local_ok = 0usize;
    for mac in &macs {
        if koyukibridge::sys::send_wol(mac, None).is_ok() {
            local_ok += 1;
        }
    }
    let mut relayed = 0usize;
    if let Ok(client) = build_ipc_client()
        && let Ok(peers) = client.peers().await
    {
        for p in peers {
            if p.record.node_id != node_id && p.presence.state == "online" {
                for mac in &macs {
                    if koyukibridge::send_wol_checked(&client, &p.record.node_id, mac, None)
                        .await
                        .is_ok()
                    {
                        relayed += 1;
                    }
                }
            }
        }
    }
    if local_ok == 0 && relayed == 0 {
        return Err(format!("Failed to send Wake-on-LAN to {peer_name}"));
    }
    koyukibridge::timeline::record_event(
        "power",
        "out",
        &node_id,
        &peer_name,
        "Wake PC (WoL)",
        format!(
            "Sent Wake-on-LAN to {peer_name}{}",
            if relayed > 0 { " (LAN + relay)" } else { " (LAN)" }
        ),
        None,
        None,
    );
    Ok(if relayed > 0 {
        format!("Wake-on-LAN sent to {peer_name} (LAN + relay)")
    } else {
        format!("Wake-on-LAN sent to {peer_name} (LAN)")
    })
}

#[tauri::command]
fn list_chat_messages(limit: usize) -> Vec<ChatMessage> {
    load_chat_messages(limit)
}

#[tauri::command]
async fn send_chat_note(peer: String, text: String) -> Result<ChatMessage, String> {
    let client = build_ipc_client().map_err(err_str)?;
    koyukibridge::send_chat_note_checked(&client, &peer, &text)
        .await
        .map_err(err_str)
}

#[tauri::command]
fn clear_chat() -> Result<(), String> {
    clear_chat_messages().map_err(err_str)
}

#[tauri::command]
fn list_timeline(limit: usize) -> Vec<TimelineEntry> {
    load_timeline(limit)
}

#[tauri::command]
fn clear_timeline() -> Result<(), String> {
    clear_timeline_store().map_err(err_str)
}

#[tauri::command]
fn clear_everything() -> Result<(), String> {
    let mut errs = Vec::new();
    if let Err(e) = clear_timeline_store() {
        errs.push(format!("timeline: {e}"));
    }
    if let Err(e) = clear_chat_messages() {
        errs.push(format!("chat: {e}"));
    }
    if let Err(e) = clear_history_at(&default_history_path(), false) {
        errs.push(format!("clipboard: {e}"));
    }
    if let Err(e) = clear_notifs_at(&default_notifs_path()) {
        errs.push(format!("notifications: {e}"));
    }
    if errs.is_empty() {
        Ok(())
    } else {
        Err(errs.join("; "))
    }
}

#[tauri::command]
fn reveal_path(path: String) -> Result<(), String> {
    let target = PathBuf::from(&path);
    if !target.exists() {
        return Err("File or folder no longer exists on disk".into());
    }
    #[cfg(target_os = "windows")]
    {
        if target.is_file() {
            std::process::Command::new("explorer.exe")
                .args(["/select,", &path])
                .spawn()
                .map_err(err_str)?;
        } else {
            std::process::Command::new("explorer.exe")
                .arg(&path)
                .spawn()
                .map_err(err_str)?;
        }
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        let dir = if target.is_file() {
            target.parent().unwrap_or(&target)
        } else {
            &target
        };
        std::process::Command::new("xdg-open")
            .arg(dir)
            .spawn()
            .map_err(err_str)?;
        Ok(())
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        Err("Reveal in folder is unsupported on this OS".into())
    }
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
async fn ring_peer(peer: String, seconds: u32, sound: Option<String>) -> Result<(), String> {
    let client = build_ipc_client().map_err(err_str)?;
    koyukibridge::send_ring_with_sound_checked(&client, &peer, seconds, sound)
        .await
        .map_err(err_str)
}

#[tauri::command]
async fn get_wallpaper(peer: String, max_dim: Option<u32>) -> Result<String, String> {
    let client = build_ipc_client().map_err(err_str)?;
    let bytes = koyukibridge::request_wallpaper_checked(&client, &peer, max_dim.unwrap_or(480))
        .await
        .map_err(err_str)?;
    if bytes.is_empty() {
        return Ok(String::new());
    }
    Ok(format!("data:image/jpeg;base64,{}", STANDARD.encode(&bytes)))
}

#[tauri::command]
async fn get_now_playing(peer: String) -> Result<NowPlaying, String> {
    let client = build_ipc_client().map_err(err_str)?;
    koyukibridge::request_now_playing_checked(&client, &peer)
        .await
        .map_err(err_str)
}

#[tauri::command]
async fn get_local_now_playing() -> NowPlaying {
    tokio::task::spawn_blocking(collect_now_playing)
        .await
        .unwrap_or_default()
}

#[tauri::command]
async fn get_phone_controls(peer: String) -> Result<PhoneControlStatus, String> {
    let client = build_ipc_client().map_err(err_str)?;
    koyukibridge::request_phone_control_status_checked(&client, &peer)
        .await
        .map_err(err_str)
}

#[tauri::command]
async fn set_phone_control(peer: String, action: String, value: Option<i32>) -> Result<(), String> {
    let client = build_ipc_client().map_err(err_str)?;
    koyukibridge::send_phone_control_checked(&client, &peer, &action, value)
        .await
        .map_err(err_str)
}

#[tauri::command]
async fn type_on_phone(peer: String, text: String) -> Result<(), String> {
    let client = build_ipc_client().map_err(err_str)?;
    koyukibridge::send_type_on_phone_checked(&client, &peer, &text)
        .await
        .map_err(err_str)
}

#[tauri::command]
fn get_deck_pages() -> String {
    load_deck_pages_json()
}

#[tauri::command]
async fn save_deck_pages(pages_json: String, peer: Option<String>) -> Result<(), String> {
    save_deck_pages_json(&pages_json).map_err(err_str)?;
    if let Some(p) = peer
        && !p.is_empty()
    {
        let client = build_ipc_client().map_err(err_str)?;
        koyukibridge::send_deck_sync_checked(&client, &p, &pages_json)
            .await
            .map_err(|err| format!("Saved on this PC, but not on {p}: {err}"))?;
    }
    Ok(())
}

#[tauri::command]
fn default_deck_pages() -> String {
    default_deck_pages_json()
}

#[tauri::command]
async fn start_standard_phone_mirror(
    window: tauri::Window,
    sessions: tauri::State<'_, StandardPhoneMirrors>,
    peer: String,
    quality: Option<String>,
) -> Result<String, String> {
    let client = build_ipc_client().map_err(err_str)?;
    let id = format!("pm-{}", sessions.next_id.fetch_add(1, Ordering::Relaxed) + 1);
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    {
        let mut map = sessions.active.lock().map_err(err_str)?;
        // Replace any existing session cleanly.
        for (_, tx) in map.drain() {
            let _ = tx.send(());
        }
        map.insert(id.clone(), stop_tx);
    }

    let active_map = sessions.active.clone();
    let sid = id.clone();
    tokio::spawn(async move {
        let win_meta = window.clone();
        let id_meta = sid.clone();
        let win_frame = window.clone();
        let id_frame = sid.clone();
        let res = koyukibridge::mirror::run_standard_phone_mirror(
            client,
            peer,
            quality,
            stop_rx,
            move |width, height| {
                let _ = win_meta.emit(
                    "phone-mirror-meta",
                    PhoneMirrorMetaEvent {
                        id: id_meta.clone(),
                        width,
                        height,
                    },
                );
            },
            move |key, seq, h264| {
                let _ = win_frame.emit(
                    "phone-mirror-frame",
                    PhoneMirrorFrameEvent {
                        id: id_frame.clone(),
                        key,
                        seq,
                        data: STANDARD.encode(h264),
                    },
                );
            },
        )
        .await;
        if let Ok(mut map) = active_map.lock() {
            map.remove(&sid);
        }
        let _ = window.emit(
            "phone-mirror-ended",
            PhoneMirrorEndedEvent {
                id: sid,
                error: res.err().map(|e| format!("{e:#}")),
            },
        );
    });

    Ok(id)
}

#[tauri::command]
fn stop_standard_phone_mirror(sessions: tauri::State<'_, StandardPhoneMirrors>, id: String) {
    if let Ok(mut map) = sessions.active.lock()
        && let Some(tx) = map.remove(&id)
    {
        let _ = tx.send(());
    }
}

#[allow(clippy::too_many_arguments)]
#[tauri::command]
async fn send_phone_input(
    peer: String,
    action: String,
    x: Option<i32>,
    y: Option<i32>,
    x2: Option<i32>,
    y2: Option<i32>,
    duration_ms: Option<u32>,
    text: Option<String>,
) -> Result<(), String> {
    let client = build_ipc_client().map_err(err_str)?;
    koyukibridge::send_phone_input_checked(
        &client,
        &peer,
        &action,
        x.unwrap_or(0),
        y.unwrap_or(0),
        x2.unwrap_or(0),
        y2.unwrap_or(0),
        duration_ms.unwrap_or(260),
        text,
    )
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
async fn list_photo_albums(peer: String) -> Result<Vec<PhotoAlbum>, String> {
    let client = build_ipc_client().map_err(err_str)?;
    koyukibridge::list_remote_photo_albums_checked(&client, &peer)
        .await
        .map_err(err_str)
}

#[tauri::command]
async fn list_photos(
    peer: String,
    limit: usize,
    offset: usize,
    album: Option<String>,
) -> Result<Vec<PhotoEntry>, String> {
    let client = build_ipc_client().map_err(err_str)?;
    koyukibridge::list_remote_photos_in_album_checked(&client, &peer, limit, offset, album)
        .await
        .map_err(err_str)
}

#[tauri::command]
async fn photo_preview(peer: String, name: String, id: Option<String>) -> Result<String, String> {
    let client = build_ipc_client().map_err(err_str)?;
    let ext = std::path::Path::new(&name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("jpg")
        .to_ascii_lowercase();
    let mime = match ext.as_str() {
        "png" => "image/png",
        "webp" => "image/webp",
        "gif" => "image/gif",
        _ => "image/jpeg",
    };
    let seq = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = std::env::temp_dir().join(format!("koyuki-preview-{}-{seq}.{ext}", std::process::id()));
    // Looking at a photo is not saving it, so this skips the timeline.
    let res = match koyukibridge::ensure_peer_online(&client, &peer).await {
        Ok(target) => {
            let node_id = &target.record.node_id;
            koyukibridge::photo::request_photo_pull(&client, node_id, &name, id, &tmp).await
        }
        Err(err) => Err(err),
    };
    if let Err(err) = res {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(err.to_string());
    }
    let bytes = tokio::fs::read(&tmp).await.map_err(err_str)?;
    let _ = tokio::fs::remove_file(&tmp).await;
    Ok(format!("data:{mime};base64,{}", STANDARD.encode(&bytes)))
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

fn decode_data_url_bytes(data_url: &str) -> Result<Vec<u8>, String> {
    let b64 = data_url
        .split_once(",")
        .map(|(_, rest)| rest)
        .unwrap_or(data_url)
        .trim();
    STANDARD.decode(b64).map_err(err_str)
}

#[tauri::command]
async fn copy_image_to_clipboard(data_url: String) -> Result<(u32, u32), String> {
    let bytes = decode_data_url_bytes(&data_url)?;
    tokio::task::spawn_blocking(move || copy_image_bytes_to_clipboard(&bytes))
        .await
        .map_err(err_str)?
        .map_err(err_str)
}

#[tauri::command]
async fn save_data_url(data_url: String, out_path: String) -> Result<u64, String> {
    let bytes = decode_data_url_bytes(&data_url)?;
    tokio::fs::write(&out_path, &bytes).await.map_err(err_str)?;
    Ok(bytes.len() as u64)
}

#[tauri::command]
fn get_settings() -> BridgeSettings {
    load_settings()
}

#[tauri::command]
fn set_setting(key: String, value: String) -> Result<BridgeSettings, String> {
    update_settings(&default_config_path(), |s| apply_setting_kv(s, &key, &value))
        .map_err(|err| format!("{err:#}"))
}

#[tauri::command]
fn set_peer_alias(node_id: String, alias: String) -> Result<BridgeSettings, String> {
    let key = format!("peer_alias:{node_id}");
    update_settings(&default_config_path(), |s| apply_setting_kv(s, &key, &alias))
        .map_err(|err| format!("{err:#}"))
}

fn main() {
    let lan_pair_state = LanPairState::default();
    let lan_pair_boot = lan_pair_state.0.clone();
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(SshProxies::default())
        .manage(MirrorSessions::default())
        .manage(StandardPhoneMirrors::default())
        .manage(lan_pair_state)
        .setup(move |_app| {
            tauri::async_runtime::spawn(async move {
                let _ = ensure_lan_pair(&lan_pair_boot).await;
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            pair_create_session,
            pair_join_ticket,
            pair_join_short_code,
            pair_discover_nearby,
            pair_request_nearby,
            pair_list_incoming,
            pair_respond_incoming,
            list_peers,
            get_sys_stats,
            get_caps,
            get_wallpaper,
            get_now_playing,
            get_local_now_playing,
            get_phone_controls,
            set_phone_control,
            type_on_phone,
            get_deck_pages,
            save_deck_pages,
            default_deck_pages,
            start_standard_phone_mirror,
            stop_standard_phone_mirror,
            send_phone_input,
            list_fs,
            drop_file,
            fs_mkdir,
            fs_rename,
            fs_rm,
            pull_fs,
            take_screenshot,
            send_media,
            send_power,
            wake_peer,
            list_chat_messages,
            send_chat_note,
            clear_chat,
            list_timeline,
            clear_timeline,
            clear_everything,
            reveal_path,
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
            list_photo_albums,
            list_photos,
            pull_photo,
            photo_thumb,
            photo_preview,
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
            copy_image_to_clipboard,
            save_data_url,
            get_settings,
            set_setting,
            set_peer_alias,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Koyuki Lynk desktop UI");
}
