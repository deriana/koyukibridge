//! Koyuki Drop (`koyuki.fs`) file transfer over `koyuki-ipc` QUIC↔WS `ByteStream`.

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

pub const CHANNEL_FS: &str = "koyuki.fs";
const CHUNK_SIZE: usize = 64 * 1024;
static FS_SEQ: AtomicU64 = AtomicU64::new(1);

fn new_fs_request_id() -> String {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!(
        "fs-{}-{ms}-{}",
        std::process::id(),
        FS_SEQ.fetch_add(1, Ordering::Relaxed)
    )
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FsCommand {
    List {
        request_id: String,
        reply_channel: String,
        #[serde(default)]
        path: Option<String>,
    },
    Pull {
        request_id: String,
        reply_channel: String,
        path: String,
    },
    Mkdir {
        path: String,
    },
    Rename {
        from: String,
        to: String,
    },
    Delete {
        path: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FsEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified_unix: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DropMeta {
    pub name: String,
    #[serde(default)]
    pub size: u64,
}

/// Default folder for incoming Koyuki Drop files.
pub fn default_drop_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("KOYUKIBRIDGE_DROP_DIR")
        && !custom.trim().is_empty()
    {
        return PathBuf::from(custom);
    }
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from);
    match home {
        Some(h) => h.join("Downloads").join("KoyukiDrop"),
        None => PathBuf::from("KoyukiDrop"),
    }
}

/// Strip directory traversal, drive letters, and control characters so files stay inside `drop_dir`.
pub fn sanitize_filename(raw: &str) -> String {
    let normalized = raw.replace('\\', "/");
    let base = normalized
        .split('/')
        .rev()
        .find(|part| !part.is_empty())
        .unwrap_or("");
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        "drop.bin".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Pick a non-colliding path in `dir` (`file.ext`, `file (1).ext`, ...).
pub fn unique_dest_path(dir: &Path, filename: &str) -> PathBuf {
    let safe = sanitize_filename(filename);
    let candidate = dir.join(&safe);
    if !candidate.exists() {
        return candidate;
    }
    let path = Path::new(&safe);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("drop");
    let ext = path.extension().and_then(|e| e.to_str());
    for n in 1..10_000 {
        let name = match ext {
            Some(e) => format!("{stem} ({n}).{e}"),
            None => format!("{stem} ({n})"),
        };
        let p = dir.join(name);
        if !p.exists() {
            return p;
        }
    }
    dir.join(format!("{stem}-overflow"))
}

fn parse_drop_meta(meta_b64: &str) -> DropMeta {
    STANDARD
        .decode(meta_b64)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<DropMeta>(&bytes).ok())
        .unwrap_or_else(|| DropMeta {
            name: "drop.bin".into(),
            size: 0,
        })
}

/// Receive one incoming `koyuki.fs` ByteStream and save it atomically via a `.part` temp file,
/// supporting binary `"resume:<offset>"` handshake for large interrupted transfers.
pub async fn receive_drop_stream(
    notice: StreamOpenNotice,
    mut ws: IpcWsStream,
    drop_dir: &Path,
) -> Result<PathBuf> {
    fs::create_dir_all(drop_dir)
        .await
        .with_context(|| format!("failed to create drop dir {}", drop_dir.display()))?;
    let meta = parse_drop_meta(&notice.meta_b64);
    let safe_name = sanitize_filename(&meta.name);
    let part = drop_dir.join(format!("{safe_name}.part"));
    let existing_offset = fs::metadata(&part).await.map(|m| m.len()).unwrap_or(0);
    let resume_offset = if meta.size > 0 && existing_offset > 0 && existing_offset < meta.size {
        existing_offset
    } else {
        0
    };
    let dest = unique_dest_path(drop_dir, &safe_name);

    let ack = if resume_offset > 0 {
        format!("resume:{resume_offset}")
    } else {
        "ok".to_string()
    };
    let _ = ws.send(WsMessage::Binary(ack.into_bytes().into())).await;

    let mut file = if resume_offset > 0 {
        tokio::fs::OpenOptions::new()
            .append(true)
            .open(&part)
            .await?
    } else {
        File::create(&part)
            .await
            .with_context(|| format!("failed to create temp file {}", part.display()))?
    };
    let mut total = resume_offset;
    let mut last_pct = 0u64;
    let res: Result<()> = async {
        while let Some(frame) = ws.next().await {
            match frame? {
                WsMessage::Binary(bytes) => {
                    file.write_all(&bytes).await?;
                    total += bytes.len() as u64;
                    if let Some(pct) = (total * 100).checked_div(meta.size).map(|p| p.min(100))
                        && pct >= last_pct + 25
                    {
                        last_pct = pct;
                        info!(file = %safe_name, progress_pct = pct, "Koyuki Drop progress");
                    }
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

    res?;

    fs::rename(&part, &dest)
        .await
        .with_context(|| format!("failed to finalize drop file {}", dest.display()))?;
    info!(
        from = %notice.from_name,
        node_id = %notice.from_node_id,
        path = %dest.display(),
        bytes = total,
        resumed_from = resume_offset,
        "Koyuki Drop received"
    );
    crate::rules::fire_rules(crate::rules::RuleTrigger::DropReceived);
    crate::app::notify_local(
        &format!("Koyuki Drop ({})", notice.from_name),
        &format!(
            "{} ({total} bytes)",
            dest.file_name().unwrap_or_default().to_string_lossy()
        ),
    );
    Ok(dest)
}

/// Send a local file to `peer` over `koyuki.fs` ByteStream (supports resume & progress logs).
pub async fn send_drop_file(client: &IpcClient, peer: &str, file_path: &Path) -> Result<u64> {
    use tokio::io::AsyncSeekExt;
    let mut file = File::open(file_path)
        .await
        .with_context(|| format!("failed to open {}", file_path.display()))?;
    let size = file.metadata().await?.len();
    let name = file_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| anyhow!("invalid filename for {}", file_path.display()))?;
    let meta = serde_json::to_vec(&DropMeta {
        name: sanitize_filename(name),
        size,
    })?;

    let mut ws = client.open_stream(peer, CHANNEL_FS, &meta).await?;
    let mut start_offset = 0u64;
    if let Ok(Some(Ok(frame))) = tokio::time::timeout(Duration::from_secs(5), ws.next()).await {
        let ack = match frame {
            WsMessage::Binary(b) => String::from_utf8_lossy(&b).to_string(),
            WsMessage::Text(t) => t.to_string(),
            _ => String::new(),
        };
        if let Some(off) = ack.strip_prefix("resume:")
            && let Ok(parsed) = off.parse::<u64>()
        {
            start_offset = parsed.min(size);
            file.seek(std::io::SeekFrom::Start(start_offset)).await?;
            info!(file = %name, offset = start_offset, "resuming Koyuki Drop");
        }
    }

    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut sent = start_offset;
    let mut last_pct = 0u64;
    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        ws.send(WsMessage::Binary(buf[..n].to_vec().into())).await?;
        sent += n as u64;
        if let Some(pct) = (sent * 100).checked_div(size).map(|p| p.min(100))
            && pct >= last_pct + 25
        {
            last_pct = pct;
            info!(file = %name, progress_pct = pct, "Koyuki Drop upload");
        }
    }
    let _ = ws.close(None).await;
    Ok(sent)
}

/// Recursively collect files inside a folder (for multi-drop / folder transfer).
pub fn collect_drop_files(path: &Path) -> Result<Vec<PathBuf>> {
    if path.is_file() {
        return Ok(vec![path.to_path_buf()]);
    }
    let mut out = Vec::new();
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let p = entry?.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.is_file() {
                out.push(p);
            }
        }
    }
    out.sort();
    Ok(out)
}

/// Resolve a path strictly inside the user's home directory (blocks traversal outside home).
pub fn resolve_under_home(home: &Path, requested: Option<&str>) -> Result<PathBuf> {
    let canon_home = std::fs::canonicalize(home)
        .with_context(|| format!("failed to canonicalize home {}", home.display()))?;
    let raw = match requested.map(str::trim).filter(|s| !s.is_empty()) {
        None => return Ok(canon_home),
        Some(p) => PathBuf::from(p),
    };
    let candidate = if raw.is_absolute() {
        raw
    } else {
        canon_home.join(raw)
    };
    let canon = std::fs::canonicalize(&candidate)
        .with_context(|| format!("path not found: {}", candidate.display()))?;
    if !canon.starts_with(&canon_home) {
        return Err(anyhow!(
            "access denied: '{}' is outside home directory",
            canon.display()
        ));
    }
    Ok(canon)
}

fn user_home_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Handle an incoming `koyuki.fs` control message (`list` or `pull`).
pub async fn handle_fs_message(
    client: &IpcClient,
    from_node_id: &str,
    from_name: &str,
    raw: &[u8],
) -> Result<()> {
    let cmd: FsCommand = serde_json::from_slice(raw)?;
    let home = user_home_dir();
    match cmd {
        FsCommand::List {
            request_id,
            reply_channel,
            path,
        } => {
            let dir = resolve_under_home(&home, path.as_deref())?;
            let mut entries = Vec::new();
            let mut rd = fs::read_dir(&dir).await?;
            while let Some(item) = rd.next_entry().await? {
                let meta = item.metadata().await?;
                let modified_unix = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                entries.push(FsEntry {
                    name: item.file_name().to_string_lossy().to_string(),
                    is_dir: meta.is_dir(),
                    size: meta.len(),
                    modified_unix,
                });
            }
            entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.cmp(&b.name)));
            let body = serde_json::to_vec(&entries)?;
            let mut ws = client.open_stream(from_node_id, &reply_channel, &[]).await?;
            ws.send(WsMessage::Binary(body.into())).await?;
            let _ = ws.close(None).await;
            info!(
                to = %from_name,
                node_id = %from_node_id,
                request_id = %request_id,
                dir = %dir.display(),
                count = entries.len(),
                "listed directory for peer"
            );
        }
        FsCommand::Pull {
            request_id,
            reply_channel,
            path,
        } => {
            let target = resolve_under_home(&home, Some(&path))?;
            if !target.is_file() {
                return Err(anyhow!("not a regular file: {}", target.display()));
            }
            let mut file = File::open(&target).await?;
            let size = file.metadata().await?.len();
            let name = target
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file.bin")
                .to_string();
            let meta = serde_json::to_vec(&DropMeta { name, size })?;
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
                path = %target.display(),
                bytes = size,
                "served file pull"
            );
        }
        FsCommand::Mkdir { path } => {
            if Path::new(&path)
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
            {
                return Err(anyhow!("access denied: '..' not allowed in mkdir path"));
            }
            let candidate = user_home_dir().join(path.trim_start_matches(['/', '\\']));
            fs::create_dir_all(&candidate).await?;
            info!(from = %from_name, path = %candidate.display(), "created directory for peer");
        }
        FsCommand::Rename { from, to } => {
            if Path::new(&to)
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
            {
                return Err(anyhow!("access denied: '..' not allowed in rename destination"));
            }
            let src = resolve_under_home(&home, Some(&from))?;
            let dst = user_home_dir().join(to.trim_start_matches(['/', '\\']));
            fs::rename(&src, &dst).await?;
            info!(from = %from_name, src = %src.display(), dst = %dst.display(), "renamed path for peer");
        }
        FsCommand::Delete { path } => {
            let target = resolve_under_home(&home, Some(&path))?;
            if target.is_dir() {
                fs::remove_dir_all(&target).await?;
            } else {
                fs::remove_file(&target).await?;
            }
            info!(from = %from_name, path = %target.display(), "deleted path for peer");
        }
    }
    Ok(())
}

/// Request a directory listing from `peer`.
pub async fn request_fs_list(
    client: &IpcClient,
    peer_node_id: &str,
    path: Option<String>,
) -> Result<Vec<FsEntry>> {
    let request_id = new_fs_request_id();
    let reply_channel = format!("{CHANNEL_FS}.{request_id}");
    let req = serde_json::to_vec(&FsCommand::List {
        request_id,
        reply_channel: reply_channel.clone(),
        path,
    })?;
    let ac = client.clone();
    let ch = reply_channel.clone();
    let accept_task = tokio::spawn(async move { ac.accept_stream(&ch).await });
    tokio::time::sleep(Duration::from_millis(80)).await;
    client.send_message(peer_node_id, CHANNEL_FS, req).await?;

    let (_notice, mut ws) = tokio::time::timeout(Duration::from_secs(15), accept_task)
        .await
        .context("timed out waiting for directory listing")???;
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

/// Pull a remote file from `peer` and save it atomically to `out_path`.
pub async fn request_fs_pull(
    client: &IpcClient,
    peer_node_id: &str,
    remote_path: &str,
    out_path: &Path,
) -> Result<u64> {
    let request_id = new_fs_request_id();
    let reply_channel = format!("{CHANNEL_FS}.{request_id}");
    let req = serde_json::to_vec(&FsCommand::Pull {
        request_id,
        reply_channel: reply_channel.clone(),
        path: remote_path.to_string(),
    })?;
    let ac = client.clone();
    let ch = reply_channel.clone();
    let accept_task = tokio::spawn(async move { ac.accept_stream(&ch).await });
    tokio::time::sleep(Duration::from_millis(80)).await;
    client.send_message(peer_node_id, CHANNEL_FS, req).await?;

    let (_notice, mut ws) = tokio::time::timeout(Duration::from_secs(20), accept_task)
        .await
        .context("timed out waiting for pulled file")???;

    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).await?;
    }
    let part = out_path.with_extension("pull.part");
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
    fs::rename(&part, out_path).await?;
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_filename_blocks_traversal_and_bad_chars() {
        assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_filename(r"C:\Windows\System32\cmd.exe"), "cmd.exe");
        assert_eq!(sanitize_filename(".."), "drop.bin");
        assert_eq!(sanitize_filename(""), "drop.bin");
        assert_eq!(sanitize_filename("a<b>:c.txt"), "abc.txt");
    }

    #[test]
    fn unique_dest_path_appends_counter_on_collision() {
        let dir = std::env::temp_dir().join(format!("koyukibridge-drop-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let p1 = unique_dest_path(&dir, "note.txt");
        assert_eq!(p1.file_name().unwrap(), "note.txt");
        std::fs::write(&p1, b"first").unwrap();

        let p2 = unique_dest_path(&dir, "note.txt");
        assert_eq!(p2.file_name().unwrap(), "note (1).txt");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_under_home_blocks_traversal_escape() {
        let root = std::env::temp_dir().join(format!("koyukibridge-home-test-{}", std::process::id()));
        let home = root.join("home");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("ok.txt"), b"ok").unwrap();
        std::fs::write(root.join("secret.txt"), b"no").unwrap();

        assert!(resolve_under_home(&home, Some("ok.txt")).is_ok());
        assert!(resolve_under_home(&home, Some("../secret.txt")).is_err());

        let _ = std::fs::remove_dir_all(&root);
    }
}
