//! Photo Explorer & LAN auto-backup receiver over `koyuki.photo`.

use crate::fs::{
    DropMeta, numbered_name, parse_drop_meta, receive_bytes, sanitize_filename, save_pulled,
    send_ack, send_file, send_receipt, wait_closed,
};
use anyhow::{Context, Result, anyhow};
use futures_util::{SinkExt, StreamExt};
use image::ImageDecoder;
use koyuki_ipc::client::IpcWsStream;
use koyuki_ipc::{IpcClient, StreamOpenNotice};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::fs::{self, File};
use tokio::io::AsyncReadExt;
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
        /// How many of the newest photos to leave out, for loading the next page.
        #[serde(default)]
        offset: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        album: Option<String>,
    },
    Albums {
        request_id: String,
        reply_channel: String,
    },
    Pull {
        request_id: String,
        reply_channel: String,
        name: String,
        #[serde(default)]
        id: Option<String>,
    },
    Thumb {
        request_id: String,
        reply_channel: String,
        name: String,
        #[serde(default)]
        id: Option<String>,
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
    /// Tells photos with the same name apart. Only the peer that made it knows what it means.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub size: u64,
    pub modified_unix: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PhotoAlbum {
    pub name: String,
    pub count: usize,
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

/// `id` of photos that are in the backup folder rather than in Pictures.
const BACKUP_ID: &str = "backup";

/// Where to save a backed up photo: `None` when this name and size is there already, otherwise a
/// free name, so another photo with the same name is never replaced.
fn backup_dest(backup_dir: &Path, safe_name: &str, size: u64) -> Option<PathBuf> {
    let mut n = 0;
    loop {
        let path = backup_dir.join(numbered_name(safe_name, n));
        match std::fs::metadata(&path) {
            Ok(found) if size > 0 && found.len() == size => return None,
            Ok(_) => n += 1,
            Err(_) => return Some(path),
        }
    }
}

/// Receive one incoming `koyuki.photo` backup ByteStream, skipping a photo that is there already.
pub async fn receive_photo_backup(
    notice: StreamOpenNotice,
    mut ws: IpcWsStream,
    backup_dir: &Path,
) -> Result<Option<PathBuf>> {
    let meta = parse_drop_meta(&notice.meta_b64);
    let safe_name = sanitize_filename(&meta.name);
    let Some(dest) = backup_dest(backup_dir, &safe_name, meta.size) else {
        let _ = ws.send(WsMessage::Binary(b"skip".to_vec().into())).await;
        wait_closed(&mut ws).await;
        info!(file = %safe_name, "photo backup skipped (already exists with same size)");
        return Ok(None);
    };

    let res = store_photo(&meta, &mut ws, backup_dir, &dest).await;
    send_receipt(&mut ws, &meta, &res).await;
    wait_closed(&mut ws).await;
    let total = res?;
    info!(
        from = %notice.from_name,
        node_id = %notice.from_node_id,
        path = %dest.display(),
        bytes = total,
        "photo backup saved"
    );
    crate::timeline::record_event(
        "photo",
        "in",
        &notice.from_node_id,
        &notice.from_name,
        dest.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string(),
        format!(
            "Saved from {} · {} · Photo",
            notice.from_name,
            crate::timeline::format_bytes_human(total)
        ),
        Some(total),
        Some(dest.display().to_string()),
    );
    Ok(Some(dest))
}

async fn store_photo(
    meta: &DropMeta,
    ws: &mut IpcWsStream,
    backup_dir: &Path,
    dest: &Path,
) -> Result<u64> {
    fs::create_dir_all(backup_dir).await?;
    let mut part = dest.as_os_str().to_owned();
    part.push(".part");
    let file = File::create(&part).await?;
    send_ack(ws, "ok", meta).await?;
    match receive_bytes(ws, file, 0, meta).await {
        Ok(total) => {
            if meta.modified_ms > 0 {
                // Keeps a backed up roll in the order it was taken. Nice to have, so never fatal.
                let taken = UNIX_EPOCH + Duration::from_millis(meta.modified_ms);
                let _ = std::fs::File::options()
                    .write(true)
                    .open(&part)
                    .and_then(|f| f.set_modified(taken));
            }
            fs::rename(&part, dest).await?;
            Ok(total)
        }
        Err(err) => {
            let _ = fs::remove_file(&part).await;
            Err(err)
        }
    }
}

/// Upload a photo to `peer`'s `koyuki.photo` backup folder over `ByteStream`.
/// Returns 0 when the peer has it already.
pub async fn send_photo_backup(
    client: &IpcClient,
    peer_node_id: &str,
    photo_path: &Path,
) -> Result<u64> {
    let sent = send_file(client, peer_node_id, CHANNEL_PHOTO, photo_path).await?;
    if sent.is_none() {
        info!(file = %photo_path.display(), "photo backup skipped (already exists on peer)");
    }
    Ok(sent.unwrap_or(0))
}

/// Handle `koyuki.photo` list requests (reads the top level of Pictures and of the backup folder).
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
            offset,
            album,
        } => {
            let cap = limit.clamp(1, 200);
            let mut entries = Vec::new();
            for (dir, id) in photo_dirs() {
                let folder_name = if id == Some(BACKUP_ID) { "KoyukiBackup" } else { "Pictures" };
                if let Some(ref want) = album
                    && !want.is_empty()
                    && !want.eq_ignore_ascii_case("All")
                    && !want.eq_ignore_ascii_case(folder_name)
                {
                    continue;
                }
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
                        id: id.map(str::to_string),
                        size: meta.len(),
                        modified_unix,
                        album: Some(folder_name.to_string()),
                    });
                }
            }
            entries.sort_by_key(|a| std::cmp::Reverse(a.modified_unix));
            let entries: Vec<_> = entries.into_iter().skip(offset).take(cap).collect();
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
        PhotoCommand::Albums {
            request_id,
            reply_channel,
        } => {
            let mut albums = Vec::new();
            for (dir, id) in photo_dirs() {
                let folder_name = if id == Some(BACKUP_ID) { "KoyukiBackup" } else { "Pictures" };
                let mut count = 0usize;
                if let Ok(mut rd) = fs::read_dir(&dir).await {
                    while let Ok(Some(item)) = rd.next_entry().await {
                        let name = item.file_name().to_string_lossy().to_string();
                        if is_photo_filename(&name)
                            && item.metadata().await.is_ok_and(|m| m.is_file())
                        {
                            count += 1;
                        }
                    }
                }
                if count > 0 {
                    albums.push(PhotoAlbum {
                        name: folder_name.to_string(),
                        count,
                    });
                }
            }
            let body = serde_json::to_vec(&albums)?;
            let mut ws = client.open_stream(from_node_id, &reply_channel, &[]).await?;
            ws.send(WsMessage::Binary(body.into())).await?;
            let _ = ws.close(None).await;
            info!(to = %from_name, request_id = %request_id, count = albums.len(), "listed photo albums");
        }
        PhotoCommand::Pull {
            request_id,
            reply_channel,
            name,
            id,
        } => {
            let safe = sanitize_filename(&name);
            let target = find_photo_path(&safe, id.as_deref())?;
            let mut file = File::open(&target).await?;
            let size = file.metadata().await?.len();
            let meta = serde_json::to_vec(&DropMeta {
                name: safe.clone(),
                size,
                ..DropMeta::default()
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
            id,
            max_dim,
        } => {
            let safe = sanitize_filename(&name);
            let dim = max_dim.clamp(64, 512);
            let target = find_photo_path(&safe, id.as_deref());
            let thumb = tokio::task::spawn_blocking(move || make_thumbnail(&target?, dim)).await?;
            let mut ws = client.open_stream(from_node_id, &reply_channel, &[]).await?;
            // An empty answer means "no preview", so the peer doesn't wait for a timeout.
            if let Ok(jpeg) = &thumb {
                ws.send(WsMessage::Binary(jpeg.clone().into())).await?;
            }
            let _ = ws.close(None).await;
            thumb?;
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

/// The folders whose photos a peer can see, with the `id` that their entries get.
fn photo_dirs() -> [(PathBuf, Option<&'static str>); 2] {
    [
        (default_pictures_dir(), None),
        (crate::config::load_settings().backup_dir, Some(BACKUP_ID)),
    ]
}

fn find_photo_path(safe_name: &str, id: Option<&str>) -> Result<PathBuf> {
    photo_dirs()
        .into_iter()
        // Peers that don't send ids, and the CLI, get the first match.
        .filter(|(_, dir_id)| id.is_none() || *dir_id == id)
        .map(|(dir, _)| dir.join(safe_name))
        .find(|p| is_photo_filename(safe_name) && p.is_file())
        .ok_or_else(|| anyhow!("photo '{safe_name}' not found in Pictures or the backup folder"))
}

/// A small upright JPEG of a JPEG or PNG file.
fn make_thumbnail(path: &Path, max_dim: u32) -> Result<Vec<u8>> {
    let mut decoder = image::ImageReader::open(path)?
        .with_guessed_format()?
        .into_decoder()?;
    let orientation = decoder.orientation()?;
    let mut img = image::DynamicImage::from_decoder(decoder)?.thumbnail(max_dim, max_dim);
    img.apply_orientation(orientation);
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 80).encode_image(&img.to_rgb8())?;
    Ok(jpeg)
}
/// Send a photo request and accept the stream that the peer answers with.
async fn request(
    client: &IpcClient,
    peer_node_id: &str,
    command: impl FnOnce(String, String) -> PhotoCommand,
) -> Result<(StreamOpenNotice, IpcWsStream)> {
    let request_id = new_photo_request_id();
    let reply_channel = format!("{CHANNEL_PHOTO}.{request_id}");
    let payload = serde_json::to_vec(&command(request_id, reply_channel.clone()))?;
    let accept_client = client.clone();
    let mut accept = tokio::spawn(async move { accept_client.accept_stream(&reply_channel).await });
    // Give `accept_stream` a moment to register the channel on `koyukid`.
    tokio::time::sleep(Duration::from_millis(80)).await;
    let sent = client.send_message(peer_node_id, CHANNEL_PHOTO, payload).await;
    let answer = match sent {
        Ok(()) => tokio::time::timeout(Duration::from_secs(20), &mut accept)
            .await
            .context("the peer did not answer the photo request"),
        Err(err) => Err(err),
    };
    match answer {
        Ok(accepted) => accepted?,
        Err(err) => {
            accept.abort();
            Err(err)
        }
    }
}

async fn read_answer(ws: &mut IpcWsStream) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    while let Some(frame) = ws.next().await {
        match frame? {
            WsMessage::Binary(b) => buf.extend_from_slice(&b),
            WsMessage::Close(_) => break,
            _ => {}
        }
    }
    Ok(buf)
}

/// Pull a photo by basename from `peer` and save it atomically to `out_path`.
pub async fn request_photo_pull(
    client: &IpcClient,
    peer_node_id: &str,
    name: &str,
    id: Option<String>,
    out_path: &Path,
) -> Result<u64> {
    let name = sanitize_filename(name);
    let (notice, mut ws) = request(client, peer_node_id, |request_id, reply_channel| {
        PhotoCommand::Pull { request_id, reply_channel, name, id }
    })
    .await?;
    save_pulled(&notice, &mut ws, out_path).await
}

/// Fetch a small preview image (JPEG, or PNG from an older peer) of a photo on `peer`.
pub async fn request_photo_thumb(
    client: &IpcClient,
    peer_node_id: &str,
    name: &str,
    id: Option<String>,
    max_dim: u32,
) -> Result<Vec<u8>> {
    let name = sanitize_filename(name);
    let (_, mut ws) = request(client, peer_node_id, |request_id, reply_channel| {
        PhotoCommand::Thumb { request_id, reply_channel, name, id, max_dim }
    })
    .await?;
    let image = read_answer(&mut ws).await?;
    if image.is_empty() {
        return Err(anyhow!("the peer has no preview of this photo"));
    }
    Ok(image)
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

#[derive(Deserialize)]
#[serde(untagged)]
enum PhotoListAnswer {
    Photos(Vec<PhotoEntry>),
    Refused { error: String },
}

/// Request a photo list from `peer`, newest first, optionally filtered by `album`.
pub async fn request_photo_list(
    client: &IpcClient,
    peer_node_id: &str,
    limit: usize,
    offset: usize,
    album: Option<String>,
) -> Result<Vec<PhotoEntry>> {
    let (_, mut ws) = request(client, peer_node_id, |request_id, reply_channel| {
        PhotoCommand::List { request_id, reply_channel, limit, offset, album }
    })
    .await?;
    match serde_json::from_slice(&read_answer(&mut ws).await?)? {
        PhotoListAnswer::Photos(photos) => Ok(photos),
        PhotoListAnswer::Refused { error } => Err(anyhow!("{error}")),
    }
}

/// Request gallery album/folder list from `peer`.
pub async fn request_photo_albums(
    client: &IpcClient,
    peer_node_id: &str,
) -> Result<Vec<PhotoAlbum>> {
    let (_, mut ws) = request(client, peer_node_id, |request_id, reply_channel| {
        PhotoCommand::Albums { request_id, reply_channel }
    })
    .await?;
    let raw = read_answer(&mut ws).await?;
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    Ok(serde_json::from_slice(&raw)?)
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
    fn backup_never_replaces_another_photo() {
        let dir = std::env::temp_dir().join(format!("koyukibridge-photo-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        assert_eq!(backup_dest(&dir, "IMG_1.jpg", 3), Some(dir.join("IMG_1.jpg")));
        std::fs::write(dir.join("IMG_1.jpg"), b"aaa").unwrap();
        assert_eq!(backup_dest(&dir, "IMG_1.jpg", 3), None);
        assert_eq!(backup_dest(&dir, "IMG_1.jpg", 4), Some(dir.join("IMG_1 (1).jpg")));
        // The watcher offers every photo again every 30 s, so the renamed copy must count too.
        std::fs::write(dir.join("IMG_1 (1).jpg"), b"bbbb").unwrap();
        assert_eq!(backup_dest(&dir, "IMG_1.jpg", 4), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn thumbnail_keeps_the_aspect_ratio_and_refuses_other_files() {
        let path = std::env::temp_dir().join(format!("koyukibridge-thumb-{}.png", std::process::id()));
        image::RgbaImage::new(400, 200).save(&path).unwrap();
        let thumb = image::load_from_memory(&make_thumbnail(&path, 100).unwrap()).unwrap();
        assert_eq!((thumb.width(), thumb.height()), (100, 50));
        std::fs::write(&path, b"not an image").unwrap();
        assert!(make_thumbnail(&path, 100).is_err());
        let _ = std::fs::remove_file(&path);
    }
}