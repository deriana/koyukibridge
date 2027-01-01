//! Photo Explorer & LAN auto-backup receiver over `koyuki.photo`.

use crate::fs::{DropMeta, sanitize_filename};
use anyhow::{Context, Result, anyhow};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures_util::{SinkExt, StreamExt};
use koyuki_ipc::client::IpcWsStream;
use koyuki_ipc::{IpcClient, StreamOpenNotice};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::fs::{self, File};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tracing::info;

pub const CHANNEL_PHOTO: &str = "koyuki.photo";
const CHUNK_SIZE: usize = 64 * 1024;
const PHOTO_EXTS: &[&str] = &["jpg", "jpeg", "png", "webp", "heic", "gif"];
static PHOTO_SEQ: AtomicU64 = AtomicU64::new(1);

fn new_photo_request_id() -> String {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!(
        "photo-{}-{ms}-{}",
        std::process::id(),
        PHOTO_SEQ.fetch_add(1, Ordering::Relaxed)
    )
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PhotoCommand {
    List {
        request_id: String,
        reply_channel: String,
        #[serde(default = "default_limit")]
        limit: usize,
    },
    Pull {
        request_id: String,
        reply_channel: String,
        name: String,
    },
    Thumb {
        request_id: String,
        reply_channel: String,
        name: String,
        #[serde(default = "default_thumb_dim")]
        max_dim: u32,
    },
}

fn default_thumb_dim() -> u32 {
    256
}

fn default_limit() -> usize {
    50
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PhotoEntry {
    pub name: String,
    pub size: u64,
    pub modified_unix: u64,
}

pub fn is_photo_filename(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| PHOTO_EXTS.contains(&ext.to_ascii_lowercase().as_str()))
}

pub fn default_pictures_dir() -> PathBuf {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join("Pictures")
}

pub fn default_backup_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("KOYUKIBRIDGE_PHOTO_BACKUP_DIR")
        && !custom.trim().is_empty()
    {
        return PathBuf::from(custom);
    }
    default_pictures_dir().join("KoyukiBackup")
}

/// Receive one incoming `koyuki.photo` backup ByteStream, skipping if identical file size exists.
pub async fn receive_photo_backup(
    notice: StreamOpenNotice,
    mut ws: IpcWsStream,
    backup_dir: &Path,
) -> Result<Option<PathBuf>> {
    fs::create_dir_all(backup_dir).await?;
    let meta: DropMeta = STANDARD
        .decode(&notice.meta_b64)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_else(|| DropMeta {
            name: "photo.jpg".into(),
            size: 0,
        });
    let safe_name = sanitize_filename(&meta.name);
    let dest = backup_dir.join(&safe_name);
    if meta.size > 0
        && let Ok(existing) = fs::metadata(&dest).await
        && existing.len() == meta.size
    {
        let _ = ws.send(WsMessage::Text("skip".into())).await;
        let _ = ws.close(None).await;
        info!(file = %safe_name, "photo backup skipped (already exists with same size)");
        return Ok(None);
    }

    let _ = ws.send(WsMessage::Text("ok".into())).await;
    let part = backup_dir.join(format!("{safe_name}.part"));
    let mut file = File::create(&part).await?;
    let mut total = 0u64;
    let res: Result<()> = async {
        while let Some(frame) = ws.next().await {
            match frame? {
                WsMessage::Binary(b) => {
                    file.write_all(&b).await?;
                    total += b.len() as u64;
                }
                WsMessage::Close(_) => break,
                _ => {}
            }
        }
        file.flush().await?;
        drop(file);
        Ok(())
    }
    .await;
    if let Err(err) = res {
        let _ = fs::remove_file(&part).await;
        return Err(err);
    }
    fs::rename(&part, &dest).await?;
    info!(
        from = %notice.from_name,
        node_id = %notice.from_node_id,
        path = %dest.display(),
        bytes = total,
        "photo backup saved"
    );
    Ok(Some(dest))
}

fn is_skip_ack(msg: &WsMessage) -> bool {
    match msg {
        WsMessage::Text(txt) => txt.trim() == "skip",
        WsMessage::Binary(bytes) => bytes.trim_ascii() == b"skip",
        _ => false,
    }
}

/// Upload a photo to `peer`'s `koyuki.photo` backup folder over `ByteStream`.
pub async fn send_photo_backup(
    client: &IpcClient,
    peer_node_id: &str,
    photo_path: &Path,
) -> Result<u64> {
    let mut file = File::open(photo_path)
        .await
        .with_context(|| format!("failed to open {}", photo_path.display()))?;
    let size = file.metadata().await?.len();
    let name = photo_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("photo.jpg");
    let meta = serde_json::to_vec(&DropMeta {
        name: sanitize_filename(name),
        size,
    })?;
    let mut ws = client.open_stream(peer_node_id, CHANNEL_PHOTO, &meta).await?;
    if let Ok(Some(Ok(ack))) =
        tokio::time::timeout(Duration::from_secs(5), ws.next()).await
        && is_skip_ack(&ack)
    {
        let _ = ws.close(None).await;
        info!(file = %sanitize_filename(name), "photo backup skipped (already exists on peer)");
        return Ok(0);
    }
    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut sent = 0u64;
    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        ws.send(WsMessage::Binary(buf[..n].to_vec().into())).await?;
        sent += n as u64;
    }
    let _ = ws.close(None).await;
    Ok(sent)
}

/// Handle `koyuki.photo` list requests (reads top-level + `KoyukiBackup` in Pictures).
pub async fn handle_photo_message(
    client: &IpcClient,
    from_node_id: &str,
    from_name: &str,
    raw: &[u8],
) -> Result<()> {
    let cmd: PhotoCommand = serde_json::from_slice(raw)?;
    match cmd {
        PhotoCommand::List {
            request_id,
            reply_channel,
            limit,
        } => {
            let cap = limit.clamp(1, 200);
            let mut entries = Vec::new();
            let pics = default_pictures_dir();
            for dir in [pics.clone(), pics.join("KoyukiBackup")] {
                let Ok(mut rd) = fs::read_dir(&dir).await else { continue };
                while let Ok(Some(item)) = rd.next_entry().await {
                    let name = item.file_name().to_string_lossy().to_string();
                    if !is_photo_filename(&name) {
                        continue;
                    }
                    let Ok(meta) = item.metadata().await else { continue };
                    if !meta.is_file() {
                        continue;
                    }
                    let modified_unix = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    entries.push(PhotoEntry {
                        name,
                        size: meta.len(),
                        modified_unix,
                    });
                }
            }
            entries.sort_by_key(|a| std::cmp::Reverse(a.modified_unix));
            entries.truncate(cap);
            let body = serde_json::to_vec(&entries)?;
            let mut ws = client.open_stream(from_node_id, &reply_channel, &[]).await?;
            ws.send(WsMessage::Binary(body.into())).await?;
            let _ = ws.close(None).await;
            info!(
                to = %from_name,
                node_id = %from_node_id,
                request_id = %request_id,
                count = entries.len(),
                "listed photos for peer"
            );
        }
        PhotoCommand::Pull {
            request_id,
            reply_channel,
            name,
        } => {
            let safe = sanitize_filename(&name);
            let target = find_photo_path(&safe)
                .ok_or_else(|| anyhow!("photo '{safe}' not found in Pictures or KoyukiBackup"))?;
            let mut file = File::open(&target).await?;
            let size = file.metadata().await?.len();
            let meta = serde_json::to_vec(&DropMeta {
                name: safe.clone(),
                size,
            })?;
            let mut ws = client
                .open_stream(from_node_id, &reply_channel, &meta)
                .await?;
            let mut buf = vec![0u8; CHUNK_SIZE];
            loop {
                let n = file.read(&mut buf).await?;
                if n == 0 {
                    break;
                }
                ws.send(WsMessage::Binary(buf[..n].to_vec().into())).await?;
            }
            let _ = ws.close(None).await;
            info!(
                to = %from_name,
                node_id = %from_node_id,
                request_id = %request_id,
                photo = %safe,
                bytes = size,
                "served photo pull"
            );
        }
        PhotoCommand::Thumb {
            request_id,
            reply_channel,
            name,
            max_dim,
        } => {
            let safe = sanitize_filename(&name);
            let target = find_photo_path(&safe)
                .ok_or_else(|| anyhow!("photo '{safe}' not found in Pictures or KoyukiBackup"))?;
            let raw_bytes = fs::read(&target).await?;
            let dim = max_dim.clamp(64, 512);
            let thumb = tokio::task::spawn_blocking(move || generate_png_thumbnail(&raw_bytes, dim))
                .await??;
            let mut ws = client.open_stream(from_node_id, &reply_channel, &[]).await?;
            ws.send(WsMessage::Binary(thumb.into())).await?;
            let _ = ws.close(None).await;
            info!(
                to = %from_name,
                node_id = %from_node_id,
                request_id = %request_id,
                photo = %safe,
                dim = dim,
                "served photo thumbnail"
            );
        }
    }
    Ok(())
}

fn find_photo_path(safe_name: &str) -> Option<PathBuf> {
    let pics = default_pictures_dir();
    [pics.join(safe_name), pics.join("KoyukiBackup").join(safe_name)]
        .into_iter()
        .find(|p| p.is_file())
}

/// Nearest-neighbor PNG thumbnail generator using the already-bundled `png` crate.
pub fn generate_png_thumbnail(png_bytes: &[u8], max_dim: u32) -> Result<Vec<u8>> {
    let (rgba, src_w, src_h) = crate::clip::decode_png_to_rgba(png_bytes)?;
    let scale = (max_dim as f32 / src_w.max(src_h).max(1) as f32).min(1.0);
    let dst_w = ((src_w as f32 * scale).round() as u32).max(1);
    let dst_h = ((src_h as f32 * scale).round() as u32).max(1);
    let mut out_rgba = vec![0u8; (dst_w * dst_h * 4) as usize];
    for y in 0..dst_h {
        let sy = ((y as u64 * src_h as u64) / dst_h as u64) as u32;
        for x in 0..dst_w {
            let sx = ((x as u64 * src_w as u64) / dst_w as u64) as u32;
            let si = ((sy * src_w + sx) * 4) as usize;
            let di = ((y * dst_w + x) * 4) as usize;
            out_rgba[di..di + 4].copy_from_slice(&rgba[si..si + 4]);
        }
    }
    crate::clip::encode_rgba_to_png(&out_rgba, dst_w, dst_h)
}

/// Pull a photo by basename from `peer` and save it atomically to `out_path`.
pub async fn request_photo_pull(
    client: &IpcClient,
    peer_node_id: &str,
    name: &str,
    out_path: &Path,
) -> Result<u64> {
    let request_id = new_photo_request_id();
    let reply_channel = format!("{CHANNEL_PHOTO}.{request_id}");
    let req = serde_json::to_vec(&PhotoCommand::Pull {
        request_id,
        reply_channel: reply_channel.clone(),
        name: sanitize_filename(name),
    })?;
    let ac = client.clone();
    let ch = reply_channel.clone();
    let accept_task = tokio::spawn(async move { ac.accept_stream(&ch).await });
    tokio::time::sleep(Duration::from_millis(80)).await;
    client.send_message(peer_node_id, CHANNEL_PHOTO, req).await?;

    let (_notice, mut ws) = tokio::time::timeout(Duration::from_secs(20), accept_task)
        .await
        .context("timed out waiting for photo pull")???;
    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).await?;
    }
    let part = out_path.with_extension("photo.part");
    let mut file = File::create(&part).await?;
    let mut total = 0u64;
    while let Some(frame) = ws.next().await {
        match frame? {
            WsMessage::Binary(b) => {
                file.write_all(&b).await?;
                total += b.len() as u64;
            }
            WsMessage::Close(_) => break,
            _ => {}
        }
    }
    file.flush().await?;
    drop(file);
    fs::rename(&part, out_path).await?;
    Ok(total)
}

/// Periodically back up new photos in `~/Pictures` when connected over LAN to `auto_backup_peer`.
pub async fn run_photo_backup_watcher(
    client: IpcClient,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) {
    let mut tick = tokio::time::interval(Duration::from_secs(30));
    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            _ = tick.tick() => {
                let settings = crate::config::load_settings();
                if !settings.auto_backup_lan {
                    continue;
                }
                let Some(target_name) = settings.auto_backup_peer else { continue };
                let Ok(peers) = crate::ipc::online_peers(&client).await else { continue };
                let Some(peer) = peers.into_iter().find(|p| {
                    p.presence.path == "lan"
                        && (p.record.name.eq_ignore_ascii_case(&target_name)
                            || p.record.node_id == target_name)
                }) else {
                    continue;
                };
                let Ok(mut rd) = fs::read_dir(default_pictures_dir()).await else { continue };
                while let Ok(Some(item)) = rd.next_entry().await {
                    let name = item.file_name().to_string_lossy().to_string();
                    if !is_photo_filename(&name) {
                        continue;
                    }
                    let path = item.path();
                    if path.is_file() {
                        let _ = send_photo_backup(&client, &peer.record.node_id, &path).await;
                    }
                }
            }
        }
    }
}

/// Request a recent photo list from `peer`.
pub async fn request_photo_list(
    client: &IpcClient,
    peer_node_id: &str,
    limit: usize,
) -> Result<Vec<PhotoEntry>> {
    let request_id = new_photo_request_id();
    let reply_channel = format!("{CHANNEL_PHOTO}.{request_id}");
    let req = serde_json::to_vec(&PhotoCommand::List {
        request_id,
        reply_channel: reply_channel.clone(),
        limit,
    })?;
    let ac = client.clone();
    let ch = reply_channel.clone();
    let accept_task = tokio::spawn(async move { ac.accept_stream(&ch).await });
    tokio::time::sleep(Duration::from_millis(80)).await;
    client.send_message(peer_node_id, CHANNEL_PHOTO, req).await?;

    let (_notice, mut ws) = tokio::time::timeout(Duration::from_secs(15), accept_task)
        .await
        .context("timed out waiting for photo list")???;
    let mut buf = Vec::new();
    while let Some(frame) = ws.next().await {
        match frame? {
            WsMessage::Binary(b) => buf.extend_from_slice(&b),
            WsMessage::Close(_) => break,
            _ => {}
        }
    }
    Ok(serde_json::from_slice(&buf)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_photo_filename_filters_image_extensions() {
        assert!(is_photo_filename("IMG_001.JPG"));
        assert!(is_photo_filename("shot.webp"));
        assert!(is_photo_filename("frame.png"));
        assert!(!is_photo_filename("notes.pdf"));
        assert!(!is_photo_filename("script.sh"));
    }

    #[test]
    fn is_skip_ack_handles_text_and_binary_frames() {
        assert!(is_skip_ack(&WsMessage::Text("skip".into())));
        assert!(is_skip_ack(&WsMessage::Binary(b"skip".to_vec().into())));
        assert!(!is_skip_ack(&WsMessage::Text("ok".into())));
        assert!(!is_skip_ack(&WsMessage::Binary(b"ok".to_vec().into())));
        assert!(!is_skip_ack(&WsMessage::Close(None)));
    }

    #[test]
    fn generate_png_thumbnail_downscales() {
        let rgba = vec![100u8; 4 * 4 * 4];
        let src = crate::clip::encode_rgba_to_png(&rgba, 4, 4).unwrap();
        let thumb = generate_png_thumbnail(&src, 2).unwrap();
        let (_, w, h) = crate::clip::decode_png_to_rgba(&thumb).unwrap();
        assert_eq!((w, h), (2, 2));
    }
}
