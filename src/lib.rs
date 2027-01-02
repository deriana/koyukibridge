pub mod app;
pub mod clip;
pub mod config;
pub mod confirm;
pub mod fs;
pub mod ipc;
pub mod mirror;
pub mod notif;
pub mod pair_lan;
pub mod photo;
pub mod remote;
pub mod rules;
pub mod screen;
pub mod store;
pub mod volume;
pub mod sys;
pub mod theme;
pub mod term;
pub mod timeline;

use anyhow::Result;
use app::{
    AppCommand, CHANNEL_APP, ChatMessage, PhoneAppEntry, PhoneControlStatus, handle_app_message,
    record_chat_message, request_app_list, request_phone_apps, request_phone_control_status,
    validate_http_url,
};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use clip::{CHANNEL_CLIP, LoopGuard, apply_incoming_clip, parse_incoming_clip, run_clipboard_watcher};
use confirm::send_confirmed;
use fs::{
    CHANNEL_FS, FsCommand, FsEntry, collect_drop_files, handle_fs_message,
    receive_drop_stream, request_fs_list, request_fs_pull, send_drop_file_in_folder,
};
use ipc::{Backoff, build_ipc_client};
use koyuki_ipc::{IpcClient, IpcEvent};
use photo::{
    CHANNEL_PHOTO, PhotoAlbum, PhotoEntry, handle_photo_message, receive_photo_backup,
    request_photo_albums, request_photo_list, request_photo_pull, request_photo_thumb,
    run_photo_backup_watcher, send_photo_backup,
};
use remote::{
    CHANNEL_REMOTE, CHANNEL_REMOTE_INPUT, InputAction, MediaAction, NowPlaying, RemoteCommand,
    handle_remote_message, receive_remote_input_stream, request_now_playing, request_screen_peek,
    request_screenshot,
};
use screen::{CHANNEL_REMOTE_SCREEN, receive_remote_screen_stream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use sys::{
    BridgeCaps, CHANNEL_SYS, PowerAction, SysCommand, SysStats, handle_sys_message, request_caps,
    request_sys_stats, request_wallpaper,
};
use term::{CHANNEL_TERM, handle_term_message, run_ssh_proxy, run_ssh_session, run_ssh_stdio};
use theme::{CHANNEL_THEME, handle_theme_message};
use tokio::sync::watch;
use tracing::{error, info, warn};

pub use fs::default_drop_dir as default_bridge_drop_dir;
pub use ipc::ensure_peer_online;

/// Configuration for running the embedded or standalone `koyukibridge` loop.
#[derive(Debug, Clone)]
pub struct BridgeConfig {
    pub drop_dir: PathBuf,
    pub enable_clipboard: bool,
}

impl Default for BridgeConfig {
    fn default() -> Self {
        let s = config::load_settings();
        Self {
            drop_dir: s.drop_dir,
            enable_clipboard: s.enable_clipboard,
        }
    }
}

/// Run the bridge daemon using an existing `IpcClient` (used when embedded inside `koyukid`).
pub async fn run_bridge_with_client(
    client: IpcClient,
    cfg: BridgeConfig,
    mut shutdown: watch::Receiver<bool>,
) -> Result<()> {
    let mut backoff = Backoff::default();
    let guard = Arc::new(Mutex::new(LoopGuard::new()));
    info!(
        drop_dir = %cfg.drop_dir.display(),
        clipboard = cfg.enable_clipboard,
        "koyukibridge started"
    );

    loop {
        if *shutdown.borrow() {
            info!("koyukibridge shutting down");
            return Ok(());
        }

        let self_info = match client.self_info().await {
            Ok(info) => info,
            Err(err) => {
                let wait = backoff.next_delay();
                warn!("koyukid unavailable: {err:#}; retrying in {wait:?}");
                if sleep_or_shutdown(wait, &mut shutdown).await {
                    return Ok(());
                }
                continue;
            }
        };

        backoff.reset();
        info!(
            "connected to koyukid as '{}' ({} trusted peers)",
            self_info.meta.name, self_info.trusted_peers
        );

        let err = run_session(
            client.clone(),
            self_info.meta.name,
            cfg.drop_dir.clone(),
            !cfg.enable_clipboard,
            guard.clone(),
            shutdown.clone(),
        )
        .await;

        if *shutdown.borrow() {
            info!("koyukibridge shutting down");
            return Ok(());
        }
        let wait = backoff.next_delay();
        warn!("IPC session ended ({err:?}); reconnecting in {wait:?}");
        if sleep_or_shutdown(wait, &mut shutdown).await {
            return Ok(());
        }
    }
}

/// Standalone daemon loop that auto-discovers `koyukid` IPC config on every reconnect attempt.
pub async fn run_standalone_daemon(drop_dir: PathBuf, no_clip: bool) -> Result<()> {
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        let _ = shutdown_tx.send(true);
    });

    let mut backoff = Backoff::default();
    let guard = Arc::new(Mutex::new(LoopGuard::new()));
    info!("koyukibridge started (drop_dir={})", drop_dir.display());

    loop {
        if *shutdown_rx.borrow() {
            info!("koyukibridge shutting down");
            return Ok(());
        }

        let client = match build_ipc_client() {
            Ok(c) => c,
            Err(err) => {
                let wait = backoff.next_delay();
                warn!("cannot build IPC client: {err:#}; retrying in {wait:?}");
                if sleep_or_shutdown(wait, &mut shutdown_rx).await {
                    return Ok(());
                }
                continue;
            }
        };

        let self_info = match client.self_info().await {
            Ok(info) => info,
            Err(err) => {
                let wait = backoff.next_delay();
                warn!("koyukid unavailable: {err:#}; retrying in {wait:?}");
                if sleep_or_shutdown(wait, &mut shutdown_rx).await {
                    return Ok(());
                }
                continue;
            }
        };

        backoff.reset();
        info!(
            "connected to koyukid as '{}' ({} trusted peers)",
            self_info.meta.name, self_info.trusted_peers
        );

        let err = run_session(
            client,
            self_info.meta.name,
            drop_dir.clone(),
            no_clip,
            guard.clone(),
            shutdown_rx.clone(),
        )
        .await;

        if *shutdown_rx.borrow() {
            info!("koyukibridge shutting down");
            return Ok(());
        }
        let wait = backoff.next_delay();
        warn!("IPC session ended ({err:?}); reconnecting in {wait:?}");
        if sleep_or_shutdown(wait, &mut shutdown_rx).await {
            return Ok(());
        }
    }
}

pub async fn drop_file_checked(client: &IpcClient, peer: &str, path: &Path) -> Result<(usize, u64)> {
    let target = ensure_peer_online(client, peer).await?;
    let files = collect_drop_files(path)?;
    let root_folder = if path.is_dir() {
        path.file_name().and_then(|n| n.to_str()).map(str::to_string)
    } else {
        None
    };
    let mut total = 0u64;
    for (i, f) in files.iter().enumerate() {
        if i > 0 {
            // Give the peer's sequential accept_stream(koyuki.fs) loop a moment to re-register.
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        }
        let folder = root_folder.as_ref().map(|root| {
            let rel_parent = f
                .strip_prefix(path)
                .ok()
                .and_then(|p| p.parent())
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            if rel_parent.is_empty() {
                root.clone()
            } else {
                format!("{root}/{rel_parent}")
            }
        });
        total += send_drop_file_in_folder(client, &target.record.node_id, f, folder).await?;
    }
    let title = root_folder.clone().unwrap_or_else(|| {
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file")
            .to_string()
    });
    let kind = if root_folder.is_some() { "folder" } else { "file" };
    timeline::record_event(
        kind,
        "out",
        &target.record.node_id,
        &target.record.name,
        title,
        format!(
            "Sent to {} · {} · Files: {}",
            target.record.name,
            timeline::format_bytes_human(total),
            files.len()
        ),
        Some(total),
        Some(path.display().to_string()),
    );
    Ok((files.len(), total))
}

pub async fn fs_mkdir_checked(client: &IpcClient, peer: &str, path: &str) -> Result<()> {
    let target = ensure_peer_online(client, peer).await?;
    let command = FsCommand::Mkdir {
        path: path.to_string(),
    };
    send_confirmed(client, &target.record.node_id, CHANNEL_FS, &command).await
}

pub async fn fs_rename_checked(client: &IpcClient, peer: &str, from: &str, to: &str) -> Result<()> {
    let target = ensure_peer_online(client, peer).await?;
    let command = FsCommand::Rename {
        from: from.to_string(),
        to: to.to_string(),
    };
    send_confirmed(client, &target.record.node_id, CHANNEL_FS, &command).await
}

pub async fn fs_delete_checked(client: &IpcClient, peer: &str, path: &str) -> Result<()> {
    let target = ensure_peer_online(client, peer).await?;
    let command = FsCommand::Delete {
        path: path.to_string(),
    };
    send_confirmed(client, &target.record.node_id, CHANNEL_FS, &command).await
}

pub async fn request_screenshot_checked(client: &IpcClient, peer: &str, out: &Path) -> Result<u64> {
    let target = ensure_peer_online(client, peer).await?;
    request_screenshot(client, &target.record.node_id, out).await
}

pub async fn request_sys_stats_checked(client: &IpcClient, peer: &str) -> Result<SysStats> {
    let target = ensure_peer_online(client, peer).await?;
    request_sys_stats(client, &target.record.node_id).await
}

pub async fn request_caps_checked(client: &IpcClient, peer: &str) -> Result<BridgeCaps> {
    let target = ensure_peer_online(client, peer).await?;
    let caps = request_caps(client, &target.record.node_id).await?;
    if !caps.wol_targets.is_empty() {
        let macs: Vec<String> = caps.wol_targets.iter().map(|t| t.mac.clone()).collect();
        config::record_peer_wol_macs(&target.record.node_id, &macs);
    }
    Ok(caps)
}

pub async fn request_wallpaper_checked(
    client: &IpcClient,
    peer: &str,
    max_dim: u32,
) -> Result<Vec<u8>> {
    let target = ensure_peer_online(client, peer).await?;
    request_wallpaper(client, &target.record.node_id, max_dim).await
}

pub async fn request_now_playing_checked(client: &IpcClient, peer: &str) -> Result<NowPlaying> {
    let target = ensure_peer_online(client, peer).await?;
    request_now_playing(client, &target.record.node_id).await
}

pub async fn send_wol_checked(
    client: &IpcClient,
    peer: &str,
    mac: &str,
    broadcast: Option<String>,
) -> Result<()> {
    sys::build_wol_packet(mac)?;
    let target = ensure_peer_online(client, peer).await?;
    let command = SysCommand::WakeOnLan {
        mac: mac.to_string(),
        broadcast,
    };
    send_confirmed(client, &target.record.node_id, CHANNEL_SYS, &command).await?;
    timeline::record_event(
        "power",
        "out",
        &target.record.node_id,
        &target.record.name,
        format!("Wake PC ({mac})"),
        format!("Wake-on-LAN relayed via {}", target.record.name),
        None,
        None,
    );
    Ok(())
}

pub async fn send_power_checked(
    client: &IpcClient,
    peer: &str,
    action: PowerAction,
) -> Result<()> {
    let target = ensure_peer_online(client, peer).await?;
    let command = SysCommand::Power { action };
    send_confirmed(client, &target.record.node_id, CHANNEL_SYS, &command).await?;
    let label = match action {
        PowerAction::Lock => "Lock screen",
        PowerAction::Unlock => "Unlock screen",
        PowerAction::Sleep => "Sleep",
        PowerAction::Hibernate => "Hibernate",
        PowerAction::ScreenOff => "Screen off",
        PowerAction::Reboot => "Restart",
        PowerAction::Shutdown => "Shut down",
    };
    timeline::record_event(
        "power",
        "out",
        &target.record.node_id,
        &target.record.name,
        label,
        format!("Sent power action to {}", target.record.name),
        None,
        None,
    );
    Ok(())
}

pub async fn send_open_url_checked(client: &IpcClient, peer: &str, url: &str) -> Result<()> {
    let safe = validate_http_url(url)?;
    let target = ensure_peer_online(client, peer).await?;
    let command = AppCommand::OpenUrl {
        url: safe.to_string(),
    };
    send_confirmed(client, &target.record.node_id, CHANNEL_APP, &command).await?;
    timeline::record_event(
        "url",
        "out",
        &target.record.node_id,
        &target.record.name,
        safe,
        format!("Opened link on {}", target.record.name),
        None,
        None,
    );
    Ok(())
}

pub async fn send_notify_checked(
    client: &IpcClient,
    peer: &str,
    title: &str,
    body: &str,
) -> Result<()> {
    let target = ensure_peer_online(client, peer).await?;
    let command = AppCommand::Notify {
        title: title.to_string(),
        body: body.to_string(),
    };
    send_confirmed(client, &target.record.node_id, CHANNEL_APP, &command).await
}

pub async fn send_ring_checked(client: &IpcClient, peer: &str, seconds: u32) -> Result<()> {
    send_ring_with_sound_checked(client, peer, seconds, None).await
}

pub async fn send_ring_with_sound_checked(
    client: &IpcClient,
    peer: &str,
    seconds: u32,
    sound: Option<String>,
) -> Result<()> {
    let target = ensure_peer_online(client, peer).await?;
    let command = AppCommand::Ring { seconds, sound };
    send_confirmed(client, &target.record.node_id, CHANNEL_APP, &command).await?;
    timeline::record_event(
        "ring",
        "out",
        &target.record.node_id,
        &target.record.name,
        format!("Ring {}", target.record.name),
        format!("Rang device for {seconds}s"),
        None,
        None,
    );
    Ok(())
}

pub async fn request_phone_control_status_checked(
    client: &IpcClient,
    peer: &str,
) -> Result<PhoneControlStatus> {
    let target = ensure_peer_online(client, peer).await?;
    request_phone_control_status(client, &target.record.node_id).await
}

pub async fn send_phone_control_checked(
    client: &IpcClient,
    peer: &str,
    action: &str,
    value: Option<i32>,
) -> Result<()> {
    let target = ensure_peer_online(client, peer).await?;
    let command = AppCommand::PhoneControl {
        action: action.to_string(),
        value,
    };
    send_confirmed(client, &target.record.node_id, CHANNEL_APP, &command).await
}

pub async fn send_type_on_phone_checked(client: &IpcClient, peer: &str, text: &str) -> Result<()> {
    let target = ensure_peer_online(client, peer).await?;
    let command = AppCommand::TypeOnPhone {
        text: text.to_string(),
    };
    send_confirmed(client, &target.record.node_id, CHANNEL_APP, &command).await
}

pub async fn send_deck_sync_checked(
    client: &IpcClient,
    peer: &str,
    pages_json: &str,
) -> Result<()> {
    let target = ensure_peer_online(client, peer).await?;
    let command = AppCommand::DeckSync {
        pages_json: pages_json.to_string(),
    };
    send_confirmed(client, &target.record.node_id, CHANNEL_APP, &command).await
}

pub async fn send_chat_note_checked(
    client: &IpcClient,
    peer: &str,
    text: &str,
) -> Result<ChatMessage> {
    let target = ensure_peer_online(client, peer).await?;
    let ts_ms = clip::now_ms();
    let id = format!("chat-{}-{ts_ms}", std::process::id());
    let clean: String = text.trim().chars().take(2000).collect();
    if clean.is_empty() {
        anyhow::bail!("chat message cannot be empty");
    }
    let command = AppCommand::ChatNote {
        id: id.clone(),
        text: clean.clone(),
        ts_ms,
    };
    send_confirmed(client, &target.record.node_id, CHANNEL_APP, &command).await?;
    let saved = ChatMessage {
        id,
        peer_node_id: target.record.node_id.clone(),
        peer_name: target.record.name.clone(),
        text: clean.clone(),
        ts_ms,
        outgoing: true,
    };
    record_chat_message(saved.clone());
    timeline::record_event(
        "chat",
        "out",
        &target.record.node_id,
        &target.record.name,
        clean,
        format!("Sent to {} · Chat", target.record.name),
        None,
        None,
    );
    Ok(saved)
}

pub async fn send_phone_mirror_start_checked(
    client: &IpcClient,
    peer: &str,
    stream_channel: &str,
    quality: Option<String>,
) -> Result<()> {
    let target = ensure_peer_online(client, peer).await?;
    let command = AppCommand::PhoneMirrorStart {
        stream_channel: stream_channel.to_string(),
        quality,
    };
    send_confirmed(client, &target.record.node_id, CHANNEL_APP, &command).await
}

#[allow(clippy::too_many_arguments)]
pub async fn send_phone_input_checked(
    client: &IpcClient,
    peer: &str,
    action: &str,
    x: i32,
    y: i32,
    x2: i32,
    y2: i32,
    duration_ms: u32,
    text: Option<String>,
) -> Result<()> {
    let target = ensure_peer_online(client, peer).await?;
    let command = AppCommand::PhoneInput {
        action: action.to_string(),
        x,
        y,
        x2,
        y2,
        duration_ms,
        text,
    };
    client
        .send_message(&target.record.node_id, CHANNEL_APP, serde_json::to_vec(&command)?)
        .await
}

pub async fn send_ring_stop_checked(client: &IpcClient, peer: &str) -> Result<()> {
    let target = ensure_peer_online(client, peer).await?;
    let command = AppCommand::RingStop;
    send_confirmed(client, &target.record.node_id, CHANNEL_APP, &command).await
}

pub async fn send_notif_reply_checked(
    client: &IpcClient,
    peer: &str,
    key: &str,
    text: &str,
) -> Result<()> {
    let target = ensure_peer_online(client, peer).await?;
    let command = AppCommand::NotifReply {
        key: key.to_string(),
        text: text.to_string(),
    };
    send_confirmed(client, &target.record.node_id, CHANNEL_APP, &command).await
}

pub async fn send_notif_dismiss_checked(client: &IpcClient, peer: &str, key: &str) -> Result<()> {
    let target = ensure_peer_online(client, peer).await?;
    let command = AppCommand::NotifDismiss {
        key: key.to_string(),
    };
    send_confirmed(client, &target.record.node_id, CHANNEL_APP, &command).await?;
    notif::remove_notif(&target.record.node_id, key);
    Ok(())
}

pub async fn send_call_action_checked(
    client: &IpcClient,
    peer: &str,
    key: &str,
    action: &str,
) -> Result<()> {
    let target = ensure_peer_online(client, peer).await?;
    let command = AppCommand::CallAction {
        key: key.to_string(),
        action: action.to_string(),
    };
    send_confirmed(client, &target.record.node_id, CHANNEL_APP, &command).await?;
    if action.eq_ignore_ascii_case("decline") {
        notif::remove_call(&target.record.node_id, key);
    }
    Ok(())
}

pub async fn list_remote_apps_checked(client: &IpcClient, peer: &str) -> Result<Vec<String>> {
    let target = ensure_peer_online(client, peer).await?;
    request_app_list(client, &target.record.node_id).await
}

pub async fn list_phone_apps_checked(
    client: &IpcClient,
    peer: &str,
) -> Result<Vec<PhoneAppEntry>> {
    let target = ensure_peer_online(client, peer).await?;
    request_phone_apps(client, &target.record.node_id).await
}

pub async fn mirror_phone_cli_checked(
    client: &IpcClient,
    peer: &str,
    app: Option<String>,
    low: bool,
) -> Result<()> {
    let target = ensure_peer_online(client, peer).await?;
    mirror::run_mirror_cli(
        client,
        &target.record.node_id,
        &target.record.name,
        &target.presence.path,
        app.as_deref(),
        low,
    )
    .await
}

pub async fn start_mirror_checked(
    client: &IpcClient,
    peer: &str,
    app: Option<String>,
    label: Option<String>,
    low: bool,
) -> Result<mirror::RunningMirror> {
    let target = ensure_peer_online(client, peer).await?;
    mirror::start_mirror_session(
        client,
        &target.record.node_id,
        &target.record.name,
        &target.presence.path,
        app.as_deref(),
        label.as_deref(),
        low,
    )
    .await
}

pub async fn send_media_checked(
    client: &IpcClient,
    peer: &str,
    action: MediaAction,
) -> Result<()> {
    let target = ensure_peer_online(client, peer).await?;
    let command = RemoteCommand::Media { action };
    send_confirmed(client, &target.record.node_id, CHANNEL_REMOTE, &command).await
}

pub async fn send_input_checked(
    client: &IpcClient,
    peer: &str,
    action: InputAction,
) -> Result<()> {
    let target = ensure_peer_online(client, peer).await?;
    let command = RemoteCommand::Input { action };
    send_confirmed(client, &target.record.node_id, CHANNEL_REMOTE, &command).await
}

pub async fn send_launch_checked(client: &IpcClient, peer: &str, alias: &str) -> Result<()> {
    let target = ensure_peer_online(client, peer).await?;
    let command = AppCommand::Launch {
        alias: alias.to_string(),
    };
    send_confirmed(client, &target.record.node_id, CHANNEL_APP, &command).await
}

pub async fn list_remote_fs_checked(
    client: &IpcClient,
    peer: &str,
    path: Option<String>,
) -> Result<Vec<FsEntry>> {
    let target = ensure_peer_online(client, peer).await?;
    request_fs_list(client, &target.record.node_id, path).await
}

pub async fn pull_remote_fs_checked(
    client: &IpcClient,
    peer: &str,
    remote_path: &str,
    out_path: &Path,
) -> Result<u64> {
    let target = ensure_peer_online(client, peer).await?;
    let bytes = request_fs_pull(client, &target.record.node_id, remote_path, out_path).await?;
    let title = out_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(remote_path)
        .to_string();
    timeline::record_event(
        "file",
        "in",
        &target.record.node_id,
        &target.record.name,
        title,
        format!(
            "Downloaded from {} · {}",
            target.record.name,
            timeline::format_bytes_human(bytes)
        ),
        Some(bytes),
        Some(out_path.display().to_string()),
    );
    Ok(bytes)
}

pub async fn peek_screen_checked(
    client: &IpcClient,
    peer: &str,
    frames: u32,
    interval_ms: u64,
    out_dir: &Path,
) -> Result<u32> {
    let target = ensure_peer_online(client, peer).await?;
    request_screen_peek(client, &target.record.node_id, frames, interval_ms, out_dir).await
}

pub async fn list_remote_photos_checked(
    client: &IpcClient,
    peer: &str,
    limit: usize,
    offset: usize,
) -> Result<Vec<PhotoEntry>> {
    list_remote_photos_in_album_checked(client, peer, limit, offset, None).await
}

pub async fn list_remote_photos_in_album_checked(
    client: &IpcClient,
    peer: &str,
    limit: usize,
    offset: usize,
    album: Option<String>,
) -> Result<Vec<PhotoEntry>> {
    let target = ensure_peer_online(client, peer).await?;
    request_photo_list(client, &target.record.node_id, limit, offset, album).await
}

pub async fn list_remote_photo_albums_checked(
    client: &IpcClient,
    peer: &str,
) -> Result<Vec<PhotoAlbum>> {
    let target = ensure_peer_online(client, peer).await?;
    request_photo_albums(client, &target.record.node_id).await
}

pub async fn remote_photo_thumb_checked(
    client: &IpcClient,
    peer: &str,
    name: &str,
    id: Option<String>,
) -> Result<Vec<u8>> {
    let target = ensure_peer_online(client, peer).await?;
    request_photo_thumb(client, &target.record.node_id, name, id, 320).await
}

pub async fn pull_remote_photo_checked(
    client: &IpcClient,
    peer: &str,
    name: &str,
    id: Option<String>,
    out_path: &Path,
) -> Result<u64> {
    let target = ensure_peer_online(client, peer).await?;
    let bytes = request_photo_pull(client, &target.record.node_id, name, id, out_path).await?;
    timeline::record_event(
        "photo",
        "in",
        &target.record.node_id,
        &target.record.name,
        name,
        format!(
            "Saved from {} · {} · Photo",
            target.record.name,
            timeline::format_bytes_human(bytes)
        ),
        Some(bytes),
        Some(out_path.display().to_string()),
    );
    Ok(bytes)
}

pub async fn backup_photo_checked(client: &IpcClient, peer: &str, file: &Path) -> Result<u64> {
    let target = ensure_peer_online(client, peer).await?;
    let bytes = send_photo_backup(client, &target.record.node_id, file).await?;
    if bytes > 0 {
        let title = file
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("photo")
            .to_string();
        timeline::record_event(
            "photo",
            "out",
            &target.record.node_id,
            &target.record.name,
            title,
            format!(
                "Backed up to {} · {} · Photo",
                target.record.name,
                timeline::format_bytes_human(bytes)
            ),
            Some(bytes),
            Some(file.display().to_string()),
        );
    }
    Ok(bytes)
}

pub async fn ssh_proxy_checked(client: &IpcClient, peer: &str, local_port: u16) -> Result<()> {
    let target = ensure_peer_online(client, peer).await?;
    run_ssh_proxy(client, &target.record.node_id, local_port).await
}

pub async fn ssh_checked(client: &IpcClient, peer: &str, user: Option<&str>) -> Result<()> {
    let target = ensure_peer_online(client, peer).await?;
    run_ssh_session(client, &target.record.node_id, user).await
}

pub async fn ssh_stdio_checked(client: &IpcClient, peer: &str) -> Result<()> {
    let target = ensure_peer_online(client, peer).await?;
    run_ssh_stdio(client, &target.record.node_id).await
}

async fn sleep_or_shutdown(dur: std::time::Duration, shutdown: &mut watch::Receiver<bool>) -> bool {
    tokio::select! {
        _ = tokio::time::sleep(dur) => false,
        _ = shutdown.changed() => true,
    }
}

async fn run_session(
    client: IpcClient,
    self_name: String,
    drop_dir: PathBuf,
    no_clip: bool,
    guard: Arc<Mutex<LoopGuard>>,
    mut shutdown: watch::Receiver<bool>,
) -> Result<()> {
    let mut events = client
        .subscribe_events(&[
            CHANNEL_CLIP,
            CHANNEL_REMOTE,
            CHANNEL_SYS,
            CHANNEL_APP,
            CHANNEL_FS,
            CHANNEL_PHOTO,
            CHANNEL_TERM,
            CHANNEL_THEME,
        ])
        .await?;

    let (stop_tx, stop_rx) = watch::channel(false);

    if !no_clip {
        let clip_client = client.clone();
        let clip_guard = guard.clone();
        let clip_stop = stop_rx.clone();
        tokio::spawn(async move {
            run_clipboard_watcher(clip_client, self_name, clip_guard, clip_stop).await;
        });
    }

    let backup_watcher_client = client.clone();
    let backup_watcher_stop = stop_rx.clone();
    tokio::spawn(async move {
        run_photo_backup_watcher(backup_watcher_client, backup_watcher_stop).await;
    });

    // Sequential accept loop avoids unregister_stream_channel races in koyukid.
    let fs_client = client.clone();
    let mut fs_stop = stop_rx.clone();
    let fs_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = fs_stop.changed() => break,
                res = fs_client.accept_stream(CHANNEL_FS) => {
                    match res {
                        Ok((notice, ws)) => {
                            if let Err(err) = receive_drop_stream(notice, ws, &drop_dir).await {
                                error!("drop receive failed: {err:#}");
                            }
                        }
                        Err(err) => {
                            warn!("fs accept_stream ended: {err:#}");
                            break;
                        }
                    }
                }
            }
        }
    });

    let photo_client = client.clone();
    let mut photo_stop = stop_rx.clone();
    let photo_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = photo_stop.changed() => break,
                res = photo_client.accept_stream(CHANNEL_PHOTO) => {
                    match res {
                        Ok((notice, ws)) => {
                            let backup_dir = config::load_settings().backup_dir;
                            if let Err(err) = receive_photo_backup(notice, ws, &backup_dir).await {
                                error!("photo backup receive failed: {err:#}");
                            }
                        }
                        Err(err) => {
                            warn!("photo accept_stream ended: {err:#}");
                            break;
                        }
                    }
                }
            }
        }
    });

    let input_client = client.clone();
    let mut input_stop = stop_rx.clone();
    let input_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = input_stop.changed() => break,
                res = input_client.accept_stream(CHANNEL_REMOTE_INPUT) => {
                    match res {
                        Ok((notice, ws)) => {
                            tokio::spawn(async move {
                                if let Err(err) = receive_remote_input_stream(notice, ws).await {
                                    warn!("remote input stream ended with error: {err:#}");
                                }
                            });
                        }
                        Err(err) => {
                            warn!("remote input accept_stream ended: {err:#}");
                            break;
                        }
                    }
                }
            }
        }
    });

    let screen_client = client.clone();
    let mut screen_stop = stop_rx;
    let screen_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = screen_stop.changed() => break,
                res = screen_client.accept_stream(CHANNEL_REMOTE_SCREEN) => {
                    match res {
                        Ok((notice, ws)) => {
                            tokio::spawn(async move {
                                if let Err(err) = receive_remote_screen_stream(notice, ws).await {
                                    warn!("remote screen stream ended: {err:#}");
                                }
                            });
                        }
                        Err(err) => {
                            warn!("remote screen accept_stream ended: {err:#}");
                            break;
                        }
                    }
                }
            }
        }
    });

    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            ev = events.recv() => {
                let Some(ev) = ev else { break };
                match ev {
                    IpcEvent::Presence(p) => {
                        if p.state == "online" && p.path == "lan" {
                            rules::fire_rules(rules::RuleTrigger::LanConnected);
                        } else if p.state != "online" {
                            notif::clear_calls_for_peer(&p.node_id);
                        }
                    }
                    IpcEvent::Message { from_node_id, from_name, channel, payload_b64, .. } => {
                        let Ok(raw) = STANDARD.decode(&payload_b64) else { continue };
                        match channel.as_str() {
                            CHANNEL_CLIP => {
                                if let Some(pkt) = parse_incoming_clip(&raw) {
                                    let clip_guard = guard.clone();
                                    let src_name = from_name.clone();
                                    let src_id = from_node_id.clone();
                                    let preview = match &pkt {
                                        clip::ClipPacket::Clip { text, .. } => {
                                            if pkt.detected_otp().is_some() {
                                                "OTP code".to_string()
                                            } else {
                                                text.trim().chars().take(120).collect::<String>()
                                            }
                                        }
                                        clip::ClipPacket::Otp { .. } => "OTP code".to_string(),
                                        clip::ClipPacket::Image { .. } => "Image clipboard".to_string(),
                                    };
                                    match tokio::task::spawn_blocking(move || {
                                        apply_incoming_clip(&pkt, &src_name, &src_id, &clip_guard)
                                    })
                                    .await
                                    {
                                        // Nothing to log when the user turned the sync off.
                                        Ok(Ok(changed)) => {
                                            if changed && !preview.is_empty() {
                                                timeline::record_event(
                                                    "clipboard",
                                                    "in",
                                                    &from_node_id,
                                                    &from_name,
                                                    preview,
                                                    format!("Clipboard synced from {from_name}"),
                                                    None,
                                                    None,
                                                );
                                            }
                                        }
                                        Ok(Err(err)) => {
                                            warn!("failed to apply clip from '{from_name}' ({from_node_id}): {err:#}");
                                        }
                                        Err(err) => warn!("clip task panicked: {err}"),
                                    }
                                }
                            }
                            CHANNEL_REMOTE => {
                                let remote_client = client.clone();
                                tokio::spawn(async move {
                                    let res = handle_remote_message(&remote_client, &from_node_id, &from_name, &raw).await;
                                    confirm::reply(&remote_client, &from_node_id, &raw, &res).await;
                                    if let Err(err) = res {
                                        warn!("remote request from '{from_name}' ({from_node_id}) failed: {err:#}");
                                    }
                                });
                            }
                            CHANNEL_SYS => {
                                let sys_client = client.clone();
                                tokio::spawn(async move {
                                    let res = handle_sys_message(&sys_client, &from_node_id, &from_name, &raw).await;
                                    confirm::reply(&sys_client, &from_node_id, &raw, &res).await;
                                    if let Err(err) = res {
                                        warn!("sys request from '{from_name}' ({from_node_id}) failed: {err:#}");
                                    }
                                });
                            }
                            CHANNEL_APP => {
                                let app_client = client.clone();
                                tokio::spawn(async move {
                                    let res = handle_app_message(&app_client, &from_node_id, &from_name, &raw).await;
                                    confirm::reply(&app_client, &from_node_id, &raw, &res).await;
                                    if let Err(err) = res {
                                        warn!("app command from '{from_name}' ({from_node_id}) failed: {err:#}");
                                    }
                                });
                            }
                            CHANNEL_FS => {
                                let fs_client = client.clone();
                                tokio::spawn(async move {
                                    let res = handle_fs_message(&fs_client, &from_node_id, &from_name, &raw).await;
                                    confirm::reply(&fs_client, &from_node_id, &raw, &res).await;
                                    if let Err(err) = res {
                                        warn!("fs request from '{from_name}' ({from_node_id}) failed: {err:#}");
                                    }
                                });
                            }
                            CHANNEL_PHOTO => {
                                let photo_client = client.clone();
                                tokio::spawn(async move {
                                    if let Err(err) = handle_photo_message(&photo_client, &from_node_id, &from_name, &raw).await {
                                        warn!("photo request from '{from_name}' ({from_node_id}) failed: {err:#}");
                                    }
                                });
                            }
                            CHANNEL_TERM => {
                                let term_client = client.clone();
                                tokio::spawn(async move {
                                    let res = handle_term_message(&term_client, &from_node_id, &from_name, &raw).await;
                                    confirm::reply(&term_client, &from_node_id, &raw, &res).await;
                                    if let Err(err) = res {
                                        warn!("term request from '{from_name}' ({from_node_id}) failed: {err:#}");
                                    }
                                });
                            }
                            CHANNEL_THEME => {
                                if let Err(err) = handle_theme_message(&from_node_id, &from_name, &raw) {
                                    warn!("theme sync from '{from_name}' ({from_node_id}) failed: {err:#}");
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
    }

    let _ = stop_tx.send(true);
    fs_task.abort();
    photo_task.abort();
    input_task.abort();
    screen_task.abort();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::SinkExt;
    use koyuki_core::{KoyukiNode, KoyukiPaths, LocalIdentity};
    use koyuki_ipc::{IpcServerHandle, start_ipc_server};
    use std::time::Duration;
    use tokio_tungstenite::tungstenite::Message as WsMessage;

    struct Device {
        client: IpcClient,
        node: KoyukiNode,
        server: IpcServerHandle,
    }

    impl Device {
        async fn start(root: &Path, name: &str) -> Self {
            let paths = KoyukiPaths::from_dir(root.join(name));
            LocalIdentity::init(&paths, Some(name.into()), vec![], true).unwrap();
            let token = paths.load_or_create_ipc_token().unwrap();
            let node = KoyukiNode::start_local_only(&paths).await.unwrap();
            let server = start_ipc_server(node.clone(), token.clone(), "127.0.0.1:0", None)
                .await
                .unwrap();
            let client = IpcClient::new(format!("http://{}", server.local_addr), token);
            Self { client, node, server }
        }

        async fn stop(self) {
            self.server.shutdown();
            self.node.shutdown().await;
        }
    }

    /// Two paired devices on real nodes, and an empty folder for the test's files.
    async fn pair(tag: &str) -> (PathBuf, Device, Device) {
        let root = std::env::temp_dir().join(format!("koyukibridge-e2e-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("out")).unwrap();
        let receiver = Device::start(&root, &format!("{tag}-receiver")).await;
        let sender = Device::start(&root, &format!("{tag}-sender")).await;
        let ticket = receiver.client.pair(60).await.unwrap().ticket;
        sender.client.join(&ticket).await.unwrap();
        sender.client.ping(&format!("{tag}-receiver")).await.unwrap();
        (root, receiver, sender)
    }

    /// Run the bridge on `device` as `koyukid` does, without the clipboard.
    async fn run_bridge(device: &Device, drop_dir: PathBuf) -> watch::Sender<bool> {
        let (stop, stopped) = watch::channel(false);
        let guard = Arc::new(Mutex::new(LoopGuard::new()));
        tokio::spawn(run_session(device.client.clone(), "test".into(), drop_dir, true, guard, stopped));
        tokio::time::sleep(Duration::from_millis(500)).await;
        stop
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn folder_drop_and_command_answers_e2e() {
        let (root, receiver, sender) = pair("drop").await;
        let drop_dir = root.join("in");
        let stop = run_bridge(&receiver, drop_dir.clone()).await;

        let big: Vec<u8> = (0..700_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(root.join("out/big.bin"), &big).unwrap();
        std::fs::write(root.join("out/empty.txt"), b"").unwrap();
        std::fs::write(root.join("out/note.txt"), b"halo").unwrap();
        let sent = drop_file_checked(&sender.client, "drop-receiver", &root.join("out")).await.unwrap();
        // The sender only returns once the peer has saved everything, so no waiting here.
        assert_eq!(sent, (3, 700_004));
        assert_eq!(names(&drop_dir), ["out"]);
        assert_eq!(names(&drop_dir.join("out")), ["big.bin", "empty.txt", "note.txt"]);
        assert_eq!(std::fs::read(drop_dir.join("out/big.bin")).unwrap(), big);

        send_notify_checked(&sender.client, "drop-receiver", "t", "b").await.unwrap();
        let refused = send_launch_checked(&sender.client, "drop-receiver", "no-such-app").await;
        assert!(refused.unwrap_err().to_string().contains("allowlist"));
        let refused = fs_mkdir_checked(&sender.client, "drop-receiver", "../outside").await;
        assert!(refused.unwrap_err().to_string().contains("access denied"));

        let _ = stop.send(true);
        sender.stop().await;
        receiver.stop().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cut_off_drop_is_not_saved_and_resumes_e2e() {
        let (root, receiver, sender) = pair("cut").await;
        let drop_dir = root.join("in");
        let stop = run_bridge(&receiver, drop_dir.clone()).await;

        let data: Vec<u8> = (0..300_000u32).map(|i| (i % 241) as u8).collect();
        let file = root.join("out/video.bin");
        std::fs::write(&file, &data).unwrap();
        let modified = std::fs::metadata(&file).unwrap().modified().unwrap();
        let modified_ms = modified.duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;

        // A sender that disappears after 100,000 bytes.
        let meta = serde_json::to_vec(&fs::DropMeta {
            name: "video.bin".into(),
            size: data.len() as u64,
            modified_ms,
            confirm: false,
            folder: None,
            error: None,
        })
        .unwrap();
        let mut ws = sender.client.open_stream("cut-receiver", CHANNEL_FS, &meta).await.unwrap();
        futures_util::StreamExt::next(&mut ws).await.unwrap().unwrap();
        ws.send(WsMessage::Binary(data[..100_000].to_vec().into())).await.unwrap();
        ws.close(None).await.unwrap();
        drop(ws);
        tokio::time::sleep(Duration::from_secs(1)).await;
        let left = names(&drop_dir);
        assert_eq!(left.len(), 1);
        assert!(left[0].ends_with(".part"), "a cut off file must stay partial: {left:?}");
        assert_eq!(std::fs::metadata(drop_dir.join(&left[0])).unwrap().len(), 100_000);

        fs::send_drop_file(&sender.client, "cut-receiver", &file).await.unwrap();
        assert_eq!(names(&drop_dir), ["video.bin"]);
        assert_eq!(std::fs::read(drop_dir.join("video.bin")).unwrap(), data);

        let _ = stop.send(true);
        sender.stop().await;
        receiver.stop().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn photo_backup_keeps_both_and_keeps_accepting_e2e() {
        let (root, receiver, sender) = pair("photo").await;
        let backup = root.join("backup");
        let accept_client = receiver.client.clone();
        let accept_dir = backup.clone();
        let accepting = tokio::spawn(async move {
            loop {
                let (notice, ws) = accept_client.accept_stream(CHANNEL_PHOTO).await.unwrap();
                receive_photo_backup(notice, ws, &accept_dir).await.unwrap();
            }
        });
        tokio::time::sleep(Duration::from_millis(300)).await;

        let photo = root.join("out/IMG_1.jpg");
        std::fs::write(&photo, b"first").unwrap();
        assert_eq!(send_photo_backup(&sender.client, "photo-receiver", &photo).await.unwrap(), 5);
        // Skips used to lose the channel, which stopped every later backup.
        for _ in 0..3 {
            assert_eq!(send_photo_backup(&sender.client, "photo-receiver", &photo).await.unwrap(), 0);
        }
        std::fs::write(&photo, b"another photo").unwrap();
        assert_eq!(send_photo_backup(&sender.client, "photo-receiver", &photo).await.unwrap(), 13);
        assert_eq!(names(&backup), ["IMG_1 (1).jpg", "IMG_1.jpg"]);
        assert_eq!(std::fs::read(backup.join("IMG_1.jpg")).unwrap(), b"first");

        accepting.abort();
        sender.stop().await;
        receiver.stop().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    /// What koyukimobile does: it has the node itself instead of koyukid's IPC, so it reads and
    /// writes the raw streams. Keep this in step with its `PhotoBridge.kt`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn phone_gallery_and_backup_e2e() {
        let (root, pc, phone) = pair("phone").await;
        let mut messages = phone.node.subscribe_messages();
        let node = phone.node.clone();
        let serving = tokio::spawn(async move {
            while let Ok(msg) = messages.recv().await {
                let req: serde_json::Value = serde_json::from_slice(&msg.payload).unwrap();
                let (meta, body): (&str, &str) = match req["type"].as_str().unwrap() {
                    "list" if req["offset"] == 0 => {
                        ("", r#"[{"id":"7","name":"IMG_1.jpg","size":5,"modified_unix":1}]"#)
                    }
                    "list" => ("", r#"{"error":"photo access is off"}"#),
                    "thumb" if req["id"] == "7" => ("", "jpeg"),
                    "thumb" => ("", ""),
                    "pull" => (r#"{"name":"IMG_1.jpg","size":5}"#, "photo"),
                    other => panic!("unexpected request {other}"),
                };
                let channel = req["reply_channel"].as_str().unwrap();
                let mut stream =
                    node.open_byte_stream(&msg.from_node_id, channel, meta.into()).await.unwrap();
                stream.send.write_all(body.as_bytes()).await.unwrap();
                stream.send.finish().unwrap();
                while let Ok(Some(_)) = stream.recv.read(&mut [0; 64]).await {}
            }
        });

        let peer = "phone-sender";
        let photos = list_remote_photos_checked(&pc.client, peer, 50, 0).await.unwrap();
        assert_eq!((photos[0].name.as_str(), photos[0].id.as_deref()), ("IMG_1.jpg", Some("7")));
        let refused = list_remote_photos_checked(&pc.client, peer, 50, 50).await;
        assert_eq!(refused.unwrap_err().to_string(), "photo access is off");
        let id = photos[0].id.clone();
        let thumb = remote_photo_thumb_checked(&pc.client, peer, "IMG_1.jpg", id.clone()).await;
        assert_eq!(thumb.unwrap(), b"jpeg");
        assert!(remote_photo_thumb_checked(&pc.client, peer, "IMG_1.jpg", None).await.is_err());
        let pulled = root.join("pulled.jpg");
        pull_remote_photo_checked(&pc.client, peer, "IMG_1.jpg", id, &pulled).await.unwrap();
        assert_eq!(std::fs::read(&pulled).unwrap(), b"photo");

        let backup = root.join("backup");
        let accept_client = pc.client.clone();
        let accept_dir = backup.clone();
        let accepting = tokio::spawn(async move {
            loop {
                let (notice, ws) = accept_client.accept_stream(CHANNEL_PHOTO).await.unwrap();
                receive_photo_backup(notice, ws, &accept_dir).await.unwrap();
            }
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        let meta = br#"{"name":"IMG_2.jpg","size":4,"modified_ms":1700000000000,"confirm":true}"#;
        for expected in ["ok;confirm\n", "skip"] {
            let mut buf = [0; 64];
            let mut stream = loop {
                // Right after another photo the PC isn't accepting again yet.
                let mut stream =
                    phone.node.open_byte_stream("phone-receiver", CHANNEL_PHOTO, meta.to_vec()).await.unwrap();
                if let Ok(Some(n)) = stream.recv.read(&mut buf).await {
                    assert_eq!(std::str::from_utf8(&buf[..n]).unwrap(), expected);
                    break stream;
                }
                tokio::time::sleep(Duration::from_millis(300)).await;
            };
            if expected != "skip" {
                stream.send.write_all(b"data").await.unwrap();
                let n = stream.recv.read(&mut buf).await.unwrap().unwrap();
                assert_eq!(&buf[..n], b"done\n");
            }
            stream.send.finish().unwrap();
        }
        assert_eq!(names(&backup), ["IMG_2.jpg"]);
        let taken = std::fs::metadata(backup.join("IMG_2.jpg")).unwrap().modified().unwrap();
        assert_eq!(taken.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs(), 1_700_000_000);

        accepting.abort();
        serving.abort();
        phone.stop().await;
        pc.stop().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn phone_caps_stats_and_ring_e2e() {
        let (root, pc, phone) = pair("phone-ring").await;
        let mut messages = phone.node.subscribe_messages();
        let node = phone.node.clone();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_clone = seen.clone();
        let serving = tokio::spawn(async move {
            while let Ok(msg) = messages.recv().await {
                let req: serde_json::Value = serde_json::from_slice(&msg.payload).unwrap();
                let kind = req["type"].as_str().unwrap().to_string();
                seen_clone.lock().unwrap().push(kind.clone());
                let (channel, body): (String, String) = match kind.as_str() {
                    "caps_request" => (
                        req["reply_channel"].as_str().unwrap().into(),
                        r#"{"version":"0.3.0","os":"android","can_unlock":false,"features":["app_ring","ring_stop"]}"#.into(),
                    ),
                    "stats_request" => (
                        req["reply_channel"].as_str().unwrap().into(),
                        r#"{"os":"android","hostname":"Pixel 9","cpu_info":"Android 15","ram_used_mb":3000,"ram_total_mb":8000,"disk_free_gb":40,"disk_total_gb":128,"battery_percent":82,"gpu":null}"#.into(),
                    ),
                    "list_apps" => (
                        req["reply_channel"].as_str().unwrap().into(),
                        "[]".into(),
                    ),
                    "ring" | "ring_stop" => (
                        req["ack_channel"].as_str().unwrap().into(),
                        r#"{"error":null}"#.into(),
                    ),
                    other => panic!("unexpected phone request {other}"),
                };
                let mut stream =
                    node.open_byte_stream(&msg.from_node_id, &channel, Vec::new()).await.unwrap();
                stream.send.write_all(body.as_bytes()).await.unwrap();
                stream.send.finish().unwrap();
                while let Ok(Some(_)) = stream.recv.read(&mut [0; 64]).await {}
            }
        });

        let peer = "phone-ring-sender";
        let caps = request_caps_checked(&pc.client, peer).await.unwrap();
        assert_eq!(caps.os, "android");
        assert!(caps.features.contains(&"ring_stop".to_string()));
        let stats = request_sys_stats_checked(&pc.client, peer).await.unwrap();
        assert_eq!(stats.hostname, "Pixel 9");
        assert_eq!(stats.battery_percent, Some(82));
        assert!(list_remote_apps_checked(&pc.client, peer).await.unwrap().is_empty());

        send_ring_checked(&pc.client, peer, 60).await.unwrap();
        send_ring_stop_checked(&pc.client, peer).await.unwrap();
        assert_eq!(
            *seen.lock().unwrap(),
            vec!["caps_request", "stats_request", "list_apps", "ring", "ring_stop"]
        );

        serving.abort();
        phone.stop().await;
        pc.stop().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn phone_notif_reply_and_dismiss_e2e() {
        let (root, pc, phone) = pair("phone-notif").await;
        let mut messages = phone.node.subscribe_messages();
        let node = phone.node.clone();
        let received = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let received_clone = received.clone();
        let serving = tokio::spawn(async move {
            while let Ok(msg) = messages.recv().await {
                let req: serde_json::Value = serde_json::from_slice(&msg.payload).unwrap();
                let kind = req["type"].as_str().unwrap().to_string();
                let key = req["key"].as_str().unwrap_or("").to_string();
                received_clone.lock().unwrap().push((kind.clone(), key));
                let ack_body = if kind == "notif_reply" && req["text"] == "gone" {
                    r#"{"error":"notification already dismissed"}"#
                } else {
                    r#"{"error":null}"#
                };
                let ack = req["ack_channel"].as_str().unwrap();
                let mut stream = node.open_byte_stream(&msg.from_node_id, ack, Vec::new()).await.unwrap();
                stream.send.write_all(ack_body.as_bytes()).await.unwrap();
                stream.send.finish().unwrap();
                while let Ok(Some(_)) = stream.recv.read(&mut [0; 64]).await {}
            }
        });

        let peer = "phone-notif-sender";
        send_notif_reply_checked(&pc.client, peer, "0|com.whatsapp|1", "Jam 7").await.unwrap();
        let err = send_notif_reply_checked(&pc.client, peer, "0|com.whatsapp|1", "gone")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("already dismissed"));
        send_notif_dismiss_checked(&pc.client, peer, "0|com.whatsapp|1").await.unwrap();

        assert_eq!(
            *received.lock().unwrap(),
            vec![
                ("notif_reply".into(), "0|com.whatsapp|1".into()),
                ("notif_reply".into(), "0|com.whatsapp|1".into()),
                ("notif_dismiss".into(), "0|com.whatsapp|1".into()),
            ]
        );

        serving.abort();
        phone.stop().await;
        pc.stop().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn phone_deck_input_stream_e2e() {
        let (root, pc, phone) = pair("deck").await;
        let stop = run_bridge(&pc, root.join("in")).await;

        let mut stream = phone
            .node
            .open_byte_stream("deck-receiver", CHANNEL_REMOTE_INPUT, Vec::new())
            .await
            .unwrap();
        let mut buf = [0u8; 256];
        let n = stream.recv.read(&mut buf).await.unwrap().unwrap();
        assert_eq!(&buf[..n], b"ok\n");
        // Send split chunks: move, unicode text, drag start, then a line that is no action.
        stream
            .send
            .write_all(b"{\"kind\":\"mouse_move\",\"dx\":10,\"dy\":-5}\n{\"kind\":\"key_type\",\"text\":\"a+b (50%)\"}\n{\"kind\":\"mouse_button\",\"button\":\"left\",\"down\":true}\n")
            .await
            .unwrap();
        stream.send.write_all(b"not-json\n").await.unwrap();
        let reason = tokio::time::timeout(Duration::from_secs(5), stream.recv.read(&mut buf)).await;
        let n = reason.unwrap().unwrap().unwrap();
        let reason = String::from_utf8_lossy(&buf[..n]);
        assert!(reason.starts_with("error: malformed InputAction"), "{reason}");

        let _ = stop.send(true);
        phone.stop().await;
        pc.stop().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn phone_call_action_e2e() {
        let (root, pc, phone) = pair("phone-call").await;
        let mut messages = phone.node.subscribe_messages();
        let node = phone.node.clone();
        let actions = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let actions_clone = actions.clone();
        let serving = tokio::spawn(async move {
            while let Ok(msg) = messages.recv().await {
                let req: serde_json::Value = serde_json::from_slice(&msg.payload).unwrap();
                assert_eq!(req["type"].as_str().unwrap(), "call_action");
                actions_clone.lock().unwrap().push((
                    req["key"].as_str().unwrap().into(),
                    req["action"].as_str().unwrap().into(),
                ));
                let ack = req["ack_channel"].as_str().unwrap();
                let mut stream = node.open_byte_stream(&msg.from_node_id, ack, Vec::new()).await.unwrap();
                stream.send.write_all(br#"{"error":null}"#).await.unwrap();
                stream.send.finish().unwrap();
                while let Ok(Some(_)) = stream.recv.read(&mut [0; 64]).await {}
            }
        });

        let peer = "phone-call-sender";
        send_call_action_checked(&pc.client, peer, "call-1", "silence").await.unwrap();
        send_call_action_checked(&pc.client, peer, "call-1", "decline").await.unwrap();
        assert_eq!(
            *actions.lock().unwrap(),
            vec![
                ("call-1".into(), "silence".into()),
                ("call-1".into(), "decline".into()),
            ]
        );

        serving.abort();
        phone.stop().await;
        pc.stop().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn phone_mirror_adb_check_and_apps_e2e() {
        let (root, pc, phone) = pair("phone-mirror").await;
        let stop = run_bridge(&pc, root.join("in")).await;

        // PC bridge must reject incoming adb_check commands.
        let rejected = mirror::check_phone_adb(&phone.client, "phone-mirror-receiver").await;
        assert!(rejected.unwrap_err().to_string().contains("phone peers"));

        // Simulate phone answering adb_check and phone_apps.
        let mut messages = phone.node.subscribe_messages();
        let node = phone.node.clone();
        let serving = tokio::spawn(async move {
            while let Ok(msg) = messages.recv().await {
                let req: serde_json::Value = serde_json::from_slice(&msg.payload).unwrap();
                let (channel, body): (String, String) = match req["type"].as_str().unwrap() {
                    "adb_check" => (
                        req["ack_channel"].as_str().unwrap().into(),
                        r#"{"error":null}"#.into(),
                    ),
                    "phone_apps" => (
                        req["reply_channel"].as_str().unwrap().into(),
                        r#"[{"package":"com.whatsapp","label":"WhatsApp","icon":"iVBORw0K"}]"#.into(),
                    ),
                    other => panic!("unexpected mirror request {other}"),
                };
                let mut stream =
                    node.open_byte_stream(&msg.from_node_id, &channel, Vec::new()).await.unwrap();
                stream.send.write_all(body.as_bytes()).await.unwrap();
                stream.send.finish().unwrap();
                while let Ok(Some(_)) = stream.recv.read(&mut [0; 64]).await {}
            }
        });

        let peer = "phone-mirror-sender";
        let target = ensure_peer_online(&pc.client, peer).await.unwrap();
        mirror::check_phone_adb(&pc.client, &target.record.node_id).await.unwrap();
        let apps = list_phone_apps_checked(&pc.client, peer).await.unwrap();
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].package, "com.whatsapp");
        assert_eq!(apps[0].label, "WhatsApp");

        serving.abort();
        let _ = stop.send(true);
        phone.stop().await;
        pc.stop().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn phone_screen_share_fake_source_e2e() {
        let (root, pc, phone) = pair("screen").await;
        let accept_client = pc.client.clone();
        let server_task = tokio::spawn(async move {
            let (_notice, mut ws) = accept_client
                .accept_stream(CHANNEL_REMOTE_SCREEN)
                .await
                .unwrap();
            let (tx, rx) = tokio::sync::mpsc::channel(4);
            let (_cancel_tx, cancel_rx) = watch::channel(false);
            let producer = tokio::spawn(async move {
                // Fake Annex B keyframe (AUD + IDR) followed by a delta frame (AUD + non-IDR).
                let key = vec![0, 0, 0, 1, 0x09, 0x10, 0, 0, 0, 1, 0x65, 0x11, 0x22];
                let delta = vec![0, 0, 0, 1, 0x09, 0x30, 0, 0, 0, 1, 0x41, 0x33];
                tx.send(key).await.unwrap();
                tx.send(delta).await.unwrap();
                tokio::time::sleep(Duration::from_millis(100)).await;
            });
            let mut seq = 0u32;
            let outcome = screen::stream_h264_frames(
                &mut ws,
                1280,
                720,
                30,
                &mut seq,
                true,
                false,
                rx,
                cancel_rx,
                false,
            )
            .await
            .unwrap();
            assert_eq!(outcome, screen::StreamEnd::CaptureEnded);
            let _ = producer.await;
        });
        tokio::time::sleep(Duration::from_millis(120)).await;

        let mut stream = phone
            .node
            .open_byte_stream(
                "screen-receiver",
                CHANNEL_REMOTE_SCREEN,
                br#"{"quality":"high"}"#.to_vec(),
            )
            .await
            .unwrap();

        let mut all = Vec::new();
        let mut buf = [0u8; 4096];
        while let Ok(Some(n)) = stream.recv.read(&mut buf).await {
            all.extend_from_slice(&buf[..n]);
            if all.len() >= 60 {
                let _ = stream.send.write_all(b"{\"seen\":2}\n").await;
            }
        }
        let nl = all.iter().position(|&b| b == b'\n').unwrap();
        assert_eq!(&all[..nl], br#"ok {"width":1280,"height":720}"#);
        let body = &all[nl + 1..];
        // Frame 1: keyframe (len 13, flags 1, seq 1)
        let len1 = u32::from_be_bytes(body[0..4].try_into().unwrap()) as usize;
        assert_eq!(len1, 13);
        assert_eq!(body[4], 1);
        assert_eq!(u32::from_be_bytes(body[5..9].try_into().unwrap()), 1);
        // Frame 2: delta (len 12, flags 0, seq 2)
        let f2 = &body[9 + len1..];
        let len2 = u32::from_be_bytes(f2[0..4].try_into().unwrap()) as usize;
        assert_eq!(len2, 12);
        assert_eq!(f2[4], 0);
        assert_eq!(u32::from_be_bytes(f2[5..9].try_into().unwrap()), 2);

        server_task.await.unwrap();
        phone.stop().await;
        pc.stop().await;
        let _ = std::fs::remove_dir_all(&root);
    }
}