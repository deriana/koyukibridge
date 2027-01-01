pub mod app;
pub mod clip;
pub mod config;
pub mod fs;
pub mod ipc;
pub mod photo;
pub mod remote;
pub mod rules;
pub mod sys;
pub mod theme;
pub mod term;

use anyhow::Result;
use app::{AppCommand, CHANNEL_APP, handle_app_message, request_app_list, validate_http_url};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use clip::{CHANNEL_CLIP, LoopGuard, apply_incoming_clip, parse_incoming_clip, run_clipboard_watcher};
use fs::{
    CHANNEL_FS, FsCommand, FsEntry, collect_drop_files, handle_fs_message,
    receive_drop_stream, request_fs_list, request_fs_pull, send_drop_file,
};
use ipc::{Backoff, build_ipc_client};
use koyuki_ipc::{IpcClient, IpcEvent};
use photo::{
    CHANNEL_PHOTO, PhotoEntry, default_backup_dir, handle_photo_message, receive_photo_backup,
    request_photo_list, request_photo_pull, run_photo_backup_watcher, send_photo_backup,
};
use remote::{
    CHANNEL_REMOTE, InputAction, MediaAction, RemoteCommand, handle_remote_message,
    request_screen_peek, request_screenshot,
};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use sys::{
    BridgeCaps, CHANNEL_SYS, PowerAction, SysCommand, SysStats, handle_sys_message, request_caps,
    request_sys_stats,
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
    let mut total = 0u64;
    for (i, f) in files.iter().enumerate() {
        if i > 0 {
            // Give the peer's sequential accept_stream(koyuki.fs) loop a moment to re-register.
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        }
        total += send_drop_file(client, &target.record.node_id, f).await?;
    }
    Ok((files.len(), total))
}

pub async fn fs_mkdir_checked(client: &IpcClient, peer: &str, path: &str) -> Result<()> {
    let target = ensure_peer_online(client, peer).await?;
    let payload = serde_json::to_vec(&FsCommand::Mkdir {
        path: path.to_string(),
    })?;
    client
        .send_message(&target.record.node_id, CHANNEL_FS, payload)
        .await
}

pub async fn fs_rename_checked(client: &IpcClient, peer: &str, from: &str, to: &str) -> Result<()> {
    let target = ensure_peer_online(client, peer).await?;
    let payload = serde_json::to_vec(&FsCommand::Rename {
        from: from.to_string(),
        to: to.to_string(),
    })?;
    client
        .send_message(&target.record.node_id, CHANNEL_FS, payload)
        .await
}

pub async fn fs_delete_checked(client: &IpcClient, peer: &str, path: &str) -> Result<()> {
    let target = ensure_peer_online(client, peer).await?;
    let payload = serde_json::to_vec(&FsCommand::Delete {
        path: path.to_string(),
    })?;
    client
        .send_message(&target.record.node_id, CHANNEL_FS, payload)
        .await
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
    request_caps(client, &target.record.node_id).await
}

pub async fn send_wol_checked(
    client: &IpcClient,
    peer: &str,
    mac: &str,
    broadcast: Option<String>,
) -> Result<()> {
    sys::build_wol_packet(mac)?;
    let target = ensure_peer_online(client, peer).await?;
    let payload = serde_json::to_vec(&SysCommand::WakeOnLan {
        mac: mac.to_string(),
        broadcast,
    })?;
    client
        .send_message(&target.record.node_id, CHANNEL_SYS, payload)
        .await
}

pub async fn send_power_checked(
    client: &IpcClient,
    peer: &str,
    action: PowerAction,
) -> Result<()> {
    let target = ensure_peer_online(client, peer).await?;
    let payload = serde_json::to_vec(&SysCommand::Power { action })?;
    client
        .send_message(&target.record.node_id, CHANNEL_SYS, payload)
        .await
}

pub async fn send_open_url_checked(client: &IpcClient, peer: &str, url: &str) -> Result<()> {
    let safe = validate_http_url(url)?;
    let target = ensure_peer_online(client, peer).await?;
    let payload = serde_json::to_vec(&AppCommand::OpenUrl {
        url: safe.to_string(),
    })?;
    client
        .send_message(&target.record.node_id, CHANNEL_APP, payload)
        .await
}

pub async fn send_notify_checked(
    client: &IpcClient,
    peer: &str,
    title: &str,
    body: &str,
) -> Result<()> {
    let target = ensure_peer_online(client, peer).await?;
    let payload = serde_json::to_vec(&AppCommand::Notify {
        title: title.to_string(),
        body: body.to_string(),
    })?;
    client
        .send_message(&target.record.node_id, CHANNEL_APP, payload)
        .await
}

pub async fn send_ring_checked(client: &IpcClient, peer: &str, seconds: u32) -> Result<()> {
    let target = ensure_peer_online(client, peer).await?;
    let payload = serde_json::to_vec(&AppCommand::Ring { seconds })?;
    client
        .send_message(&target.record.node_id, CHANNEL_APP, payload)
        .await
}

pub async fn list_remote_apps_checked(client: &IpcClient, peer: &str) -> Result<Vec<String>> {
    let target = ensure_peer_online(client, peer).await?;
    request_app_list(client, &target.record.node_id).await
}

pub async fn send_media_checked(
    client: &IpcClient,
    peer: &str,
    action: MediaAction,
) -> Result<()> {
    let target = ensure_peer_online(client, peer).await?;
    let payload = serde_json::to_vec(&RemoteCommand::Media { action })?;
    client
        .send_message(&target.record.node_id, CHANNEL_REMOTE, payload)
        .await
}

pub async fn send_input_checked(
    client: &IpcClient,
    peer: &str,
    action: InputAction,
) -> Result<()> {
    let target = ensure_peer_online(client, peer).await?;
    let payload = serde_json::to_vec(&RemoteCommand::Input { action })?;
    client
        .send_message(&target.record.node_id, CHANNEL_REMOTE, payload)
        .await
}

pub async fn send_launch_checked(client: &IpcClient, peer: &str, alias: &str) -> Result<()> {
    let target = ensure_peer_online(client, peer).await?;
    let payload = serde_json::to_vec(&AppCommand::Launch {
        alias: alias.to_string(),
    })?;
    client
        .send_message(&target.record.node_id, CHANNEL_APP, payload)
        .await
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
    request_fs_pull(client, &target.record.node_id, remote_path, out_path).await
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
) -> Result<Vec<PhotoEntry>> {
    let target = ensure_peer_online(client, peer).await?;
    request_photo_list(client, &target.record.node_id, limit).await
}

pub async fn pull_remote_photo_checked(
    client: &IpcClient,
    peer: &str,
    name: &str,
    out_path: &Path,
) -> Result<u64> {
    let target = ensure_peer_online(client, peer).await?;
    request_photo_pull(client, &target.record.node_id, name, out_path).await
}

pub async fn backup_photo_checked(client: &IpcClient, peer: &str, file: &Path) -> Result<u64> {
    let target = ensure_peer_online(client, peer).await?;
    send_photo_backup(client, &target.record.node_id, file).await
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
    let backup_dir = default_backup_dir();
    let mut photo_stop = stop_rx;
    let photo_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = photo_stop.changed() => break,
                res = photo_client.accept_stream(CHANNEL_PHOTO) => {
                    match res {
                        Ok((notice, ws)) => {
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

    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            ev = events.recv() => {
                let Some(ev) = ev else { break };
                match ev {
                    IpcEvent::Presence(p) if p.state == "online" && p.path == "lan" => {
                        rules::fire_rules(rules::RuleTrigger::LanConnected);
                    }
                    IpcEvent::Message { from_node_id, from_name, channel, payload_b64, .. } => {
                        let Ok(raw) = STANDARD.decode(&payload_b64) else { continue };
                        match channel.as_str() {
                            CHANNEL_CLIP => {
                                if let Some(pkt) = parse_incoming_clip(&raw) {
                                    let clip_guard = guard.clone();
                                    let src_name = from_name.clone();
                                    let src_id = from_node_id.clone();
                                    match tokio::task::spawn_blocking(move || {
                                        apply_incoming_clip(&pkt, &src_name, &src_id, &clip_guard)
                                    })
                                    .await
                                    {
                                        Ok(Ok(())) => {}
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
                                    if let Err(err) = handle_remote_message(&remote_client, &from_node_id, &from_name, &raw).await {
                                        warn!("remote request from '{from_name}' ({from_node_id}) failed: {err:#}");
                                    }
                                });
                            }
                            CHANNEL_SYS => {
                                let sys_client = client.clone();
                                tokio::spawn(async move {
                                    if let Err(err) = handle_sys_message(&sys_client, &from_node_id, &from_name, &raw).await {
                                        warn!("sys request from '{from_name}' ({from_node_id}) failed: {err:#}");
                                    }
                                });
                            }
                            CHANNEL_APP => {
                                let app_client = client.clone();
                                tokio::spawn(async move {
                                    if let Err(err) = handle_app_message(&app_client, &from_node_id, &from_name, &raw).await {
                                        warn!("app command from '{from_name}' ({from_node_id}) failed: {err:#}");
                                    }
                                });
                            }
                            CHANNEL_FS => {
                                let fs_client = client.clone();
                                tokio::spawn(async move {
                                    if let Err(err) = handle_fs_message(&fs_client, &from_node_id, &from_name, &raw).await {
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
                                    if let Err(err) = handle_term_message(&term_client, &from_node_id, &from_name, &raw).await {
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
                    _ => {}
                }
            }
        }
    }

    let _ = stop_tx.send(true);
    fs_task.abort();
    photo_task.abort();
    Ok(())
}
