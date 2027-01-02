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
/// Follows the ack when the receiver will send a receipt line.
const CONFIRM_MARK: &str = ";confirm\n";
const RECEIPT_DONE: &str = "done";
/// The peer takes one file at a time, so it may still be busy with another one.
const ACK_TIMEOUT: Duration = Duration::from_secs(30);
const RECEIPT_TIMEOUT: Duration = Duration::from_secs(120);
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
        // Android reads a null as the text "null".
        #[serde(default, skip_serializing_if = "Option::is_none")]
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

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DropMeta {
    pub name: String,
    #[serde(default)]
    pub size: u64,
    /// When the sent file was last changed; 0 from a sender that doesn't say, which never resumes.
    #[serde(default)]
    pub modified_ms: u64,
    /// The sender waits for a receipt once the last byte is out.
    #[serde(default)]
    pub confirm: bool,
    /// Optional relative subfolder inside `KoyukiDrop` when sending a folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// Why a requested file will not come.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The answer to a `list`: what is in the folder, or why it can't be shown.
#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
enum Listing {
    Entries(Vec<FsEntry>),
    Failed { error: String },
}

/// Sanitize a relative subfolder path so it stays strictly inside `drop_dir`.
pub fn sanitize_folder_rel(raw: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for seg in raw.replace('\\', "/").split('/') {
        let cleaned: String = seg
            .chars()
            .filter(|c| !c.is_control() && !matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
            .collect();
        let trimmed = cleaned.trim();
        if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
            continue;
        }
        out.push(trimmed);
    }
    if out.as_os_str().is_empty() { None } else { Some(out) }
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

/// `file.ext` for 0, then `file (1).ext`, `file (2).ext`, ...
pub(crate) fn numbered_name(safe_name: &str, n: u32) -> String {
    if n == 0 {
        return safe_name.to_string();
    }
    let path = Path::new(safe_name);
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("drop");
    match path.extension().and_then(|e| e.to_str()) {
        Some(ext) => format!("{stem} ({n}).{ext}"),
        None => format!("{stem} ({n})"),
    }
}

/// Pick a non-colliding path in `dir` (`file.ext`, `file (1).ext`, ...).
pub fn unique_dest_path(dir: &Path, filename: &str) -> PathBuf {
    let safe = sanitize_filename(filename);
    (0..)
        .map(|n| dir.join(numbered_name(&safe, n)))
        .find(|p| !p.exists())
        .unwrap_or_else(|| dir.join(&safe))
}
pub(crate) fn parse_drop_meta(meta_b64: &str) -> DropMeta {
    STANDARD
        .decode(meta_b64)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<DropMeta>(&bytes).ok())
        .unwrap_or_else(|| DropMeta {
            name: "drop.bin".into(),
            ..DropMeta::default()
        })
}

/// Name of the partial file. It carries the size and time of the sent file, so an interrupted
/// transfer never continues on top of another version of a file with the same name.
fn part_name(safe_name: &str, meta: &DropMeta) -> String {
    if meta.modified_ms == 0 {
        format!("{safe_name}.part")
    } else {
        format!("{safe_name}.{}-{}.part", meta.size, meta.modified_ms)
    }
}

/// The receiver's first answer. A sender that set `confirm` learns that a receipt line follows.
pub(crate) async fn send_ack(ws: &mut IpcWsStream, ack: &str, meta: &DropMeta) -> Result<()> {
    let end = if meta.confirm { CONFIRM_MARK } else { "" };
    ws.send(WsMessage::Binary(format!("{ack}{end}").into_bytes().into()))
        .await?;
    Ok(())
}

/// Write incoming bytes to `file` and check that all of them arrived: a dropped connection ends
/// the stream just like a finished one does. Returns the file's size.
pub(crate) async fn receive_bytes(
    ws: &mut IpcWsStream,
    mut file: File,
    start: u64,
    meta: &DropMeta,
) -> Result<u64> {
    let mut total = start;
    let mut last_pct = 0u64;
    // A sender waiting for a receipt keeps the stream open after its last byte.
    while !(meta.confirm && total >= meta.size) {
        match ws.next().await.transpose()? {
            Some(WsMessage::Binary(bytes)) => {
                file.write_all(&bytes).await?;
                total += bytes.len() as u64;
                if let Some(pct) = (total * 100).checked_div(meta.size).map(|p| p.min(100))
                    && pct >= last_pct + 25
                {
                    last_pct = pct;
                    info!(file = %meta.name, progress_pct = pct, "receive progress");
                }
            }
            Some(WsMessage::Close(_)) | None => break,
            Some(_) => {}
        }
    }
    file.flush().await?;
    // Size 0 without `confirm` means that an older sender didn't say.
    if total != meta.size && (meta.confirm || meta.size > 0) {
        return Err(anyhow!("incomplete transfer: got {total} of {} bytes", meta.size));
    }
    Ok(total)
}

/// Wait until the sender has closed the stream and `koyukid` has let go of it. `koyukid` frees the
/// channel by name at that point, so accepting the next stream any earlier can lose that one, and
/// then nothing arrives on the channel any more. A close frame alone is too early.
pub(crate) async fn wait_closed(ws: &mut IpcWsStream) {
    let _ = tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(Ok(_)) = ws.next().await {}
    })
    .await;
}

/// Tell a sender that asked for it how saving the file went.
pub(crate) async fn send_receipt<T>(ws: &mut IpcWsStream, meta: &DropMeta, res: &Result<T>) {
    if meta.confirm {
        let line = match res {
            Ok(_) => format!("{RECEIPT_DONE}\n"),
            Err(err) => format!("{}\n", format!("{err:#}").replace('\n', " ")),
        };
        let _ = ws.send(WsMessage::Binary(line.into_bytes().into())).await;
    }
}

/// Receive one incoming `koyuki.fs` ByteStream and save it atomically via a `.part` temp file,
/// supporting binary `"resume:<offset>"` handshake for large interrupted transfers.
pub async fn receive_drop_stream(
    notice: StreamOpenNotice,
    mut ws: IpcWsStream,
    drop_dir: &Path,
) -> Result<PathBuf> {
    let meta = parse_drop_meta(&notice.meta_b64);
    let res = store_drop(&notice, &meta, &mut ws, drop_dir).await;
    send_receipt(&mut ws, &meta, &res).await;
    wait_closed(&mut ws).await;
    res
}

async fn store_drop(
    notice: &StreamOpenNotice,
    meta: &DropMeta,
    ws: &mut IpcWsStream,
    drop_dir: &Path,
) -> Result<PathBuf> {
    let target_dir = match meta.folder.as_deref().and_then(sanitize_folder_rel) {
        Some(rel) => drop_dir.join(rel),
        None => drop_dir.to_path_buf(),
    };
    fs::create_dir_all(&target_dir)
        .await
        .with_context(|| format!("failed to create drop dir {}", target_dir.display()))?;
    let safe_name = sanitize_filename(&meta.name);
    let part = target_dir.join(part_name(&safe_name, meta));
    let existing = fs::metadata(&part).await.map(|m| m.len()).unwrap_or(0);
    let resume_offset = if meta.modified_ms > 0 && existing < meta.size {
        existing
    } else {
        0
    };

    let file = if resume_offset > 0 {
        fs::OpenOptions::new().append(true).open(&part).await
    } else {
        File::create(&part).await
    }
    .with_context(|| format!("failed to open temp file {}", part.display()))?;

    let ack = if resume_offset > 0 {
        format!("resume:{resume_offset}")
    } else {
        "ok".to_string()
    };
    send_ack(ws, &ack, meta).await?;
    // On failure the partial file stays, so sending the same file again continues from there.
    let total = receive_bytes(ws, file, resume_offset, meta).await?;

    let dest = unique_dest_path(&target_dir, &safe_name);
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
    let fname = dest
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    let dest_label = match meta.folder.as_deref().and_then(sanitize_folder_rel) {
        Some(rel) => format!("KoyukiDrop/{}", rel.to_string_lossy().replace('\\', "/")),
        None => "Downloads/KoyukiDrop".to_string(),
    };
    crate::timeline::record_event(
        "file",
        "in",
        &notice.from_node_id,
        &notice.from_name,
        fname.clone(),
        format!(
            "Saved from {} · {} · {}",
            notice.from_name,
            crate::timeline::format_bytes_human(total),
            dest_label
        ),
        Some(total),
        Some(dest.display().to_string()),
    );
    crate::app::notify_local(
        &format!("Koyuki Drop ({})", notice.from_name),
        &format!("{fname} ({total} bytes)"),
    );
    Ok(dest)
}

/// Split the receiver's first answer into the ack and, when a receipt line will follow, whatever
/// of that line came along already.
fn split_ack(raw: &[u8]) -> (String, Option<Vec<u8>>) {
    let mark = CONFIRM_MARK.as_bytes();
    match raw.windows(mark.len()).position(|w| w == mark) {
        Some(at) => (
            String::from_utf8_lossy(&raw[..at]).into_owned(),
            Some(raw[at + mark.len()..].to_vec()),
        ),
        None => (String::from_utf8_lossy(raw).into_owned(), None),
    }
}

/// Offset to send from, or `None` when the peer has the file already.
fn parse_ack(ack: &str) -> Result<Option<u64>> {
    match ack.trim() {
        "skip" => Ok(None),
        "ok" => Ok(Some(0)),
        other => match other.strip_prefix("resume:").map(str::parse) {
            Some(Ok(offset)) => Ok(Some(offset)),
            _ => Err(anyhow!("the peer refused the file: {other}")),
        },
    }
}

/// Open a stream and read the receiver's first answer. Nothing may be sent without it: the peer
/// may be about to continue a partial file. Right after another file the peer isn't accepting
/// again yet, so a stream that closes without an answer gets another try.
async fn open_accepted(
    client: &IpcClient,
    peer: &str,
    channel: &str,
    meta: &[u8],
) -> Result<(IpcWsStream, Vec<u8>)> {
    for attempt in 1..=3 {
        let mut ws = client.open_stream(peer, channel, meta).await?;
        match tokio::time::timeout(ACK_TIMEOUT, ws.next())
            .await
            .context("the peer did not accept the file in time")?
        {
            Some(Ok(WsMessage::Binary(b))) => return Ok((ws, b.to_vec())),
            Some(Ok(WsMessage::Text(t))) => return Ok((ws, t.as_bytes().to_vec())),
            _ => tokio::time::sleep(Duration::from_millis(300 * attempt)).await,
        }
    }
    Err(anyhow!("the peer is not accepting files right now"))
}

/// Wait for the receiver's receipt line; anything but `done` is the reason it failed.
async fn wait_receipt(ws: &mut IpcWsStream, mut line: Vec<u8>) -> Result<()> {
    while !line.contains(&b'\n') {
        match tokio::time::timeout(RECEIPT_TIMEOUT, ws.next())
            .await
            .context("the peer did not confirm the file in time")?
            .transpose()?
        {
            Some(WsMessage::Binary(bytes)) => line.extend_from_slice(&bytes),
            Some(WsMessage::Close(_)) | None => {
                return Err(anyhow!("connection lost before the peer confirmed the file"));
            }
            Some(_) => {}
        }
    }
    match String::from_utf8_lossy(&line).trim() {
        RECEIPT_DONE => Ok(()),
        reason => Err(anyhow!("the peer could not save the file: {reason}")),
    }
}

/// Send a file on `channel`, optionally preserving a relative subfolder inside `KoyukiDrop`.
pub(crate) async fn send_file_in_folder(
    client: &IpcClient,
    peer: &str,
    channel: &str,
    file_path: &Path,
    folder: Option<String>,
) -> Result<Option<u64>> {
    use tokio::io::AsyncSeekExt;
    let mut file = File::open(file_path)
        .await
        .with_context(|| format!("failed to open {}", file_path.display()))?;
    let info = file.metadata().await?;
    let size = info.len();
    let name = file_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| anyhow!("invalid filename for {}", file_path.display()))?;
    let meta = serde_json::to_vec(&DropMeta {
        name: sanitize_filename(name),
        size,
        modified_ms: info
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0),
        confirm: true,
        folder,
        error: None,
    })?;

    let (mut ws, raw) = open_accepted(client, peer, channel, &meta).await?;
    let (ack, receipt) = split_ack(&raw);
    let Some(start) = parse_ack(&ack)? else {
        let _ = ws.close(None).await;
        return Ok(None);
    };
    let start = start.min(size);
    if start > 0 {
        file.seek(std::io::SeekFrom::Start(start)).await?;
        info!(file = %name, offset = start, "resuming transfer");
    }

    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut sent = start;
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
            info!(file = %name, progress_pct = pct, "send progress");
        }
    }
    if sent != size {
        return Err(anyhow!("{name} changed while it was being sent"));
    }
    if let Some(line) = receipt {
        wait_receipt(&mut ws, line).await?;
    }
    let _ = ws.close(None).await;
    Ok(Some(sent))
}

/// Send a file on `channel` without a subfolder.
pub(crate) async fn send_file(
    client: &IpcClient,
    peer: &str,
    channel: &str,
    file_path: &Path,
) -> Result<Option<u64>> {
    send_file_in_folder(client, peer, channel, file_path, None).await
}

/// Send a local file to `peer` over `koyuki.fs` ByteStream (supports resume & progress logs).
pub async fn send_drop_file(client: &IpcClient, peer: &str, file_path: &Path) -> Result<u64> {
    Ok(send_file_in_folder(client, peer, CHANNEL_FS, file_path, None)
        .await?
        .unwrap_or(0))
}

/// Send a local file preserving a relative subfolder inside the peer's drop directory.
pub async fn send_drop_file_in_folder(
    client: &IpcClient,
    peer: &str,
    file_path: &Path,
    folder: Option<String>,
) -> Result<u64> {
    Ok(send_file_in_folder(client, peer, CHANNEL_FS, file_path, folder)
        .await?
        .unwrap_or(0))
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

/// Like `resolve_under_home`, but never the home directory itself, so an empty path or `.`
/// can't delete or move everything in it.
fn resolve_entry_under_home(home: &Path, requested: &str) -> Result<PathBuf> {
    let target = resolve_under_home(home, Some(requested))?;
    if target == std::fs::canonicalize(home)? {
        return Err(anyhow!("access denied: '{requested}' is the home directory itself"));
    }
    Ok(target)
}

/// Resolve a path that may not exist yet, strictly inside the user's home directory.
fn resolve_new_under_home(home: &Path, requested: &str) -> Result<PathBuf> {
    use std::path::Component;
    let relative = Path::new(requested.trim().trim_start_matches(['/', '\\']));
    // A drive (`C:\x`) would replace the home directory when joined, and `..` would climb out of it.
    if !relative
        .components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return Err(anyhow!("access denied: '{requested}' is not a path inside the home directory"));
    }
    if !relative.components().any(|c| matches!(c, Component::Normal(_))) {
        return Err(anyhow!("path is empty"));
    }
    let canon_home = std::fs::canonicalize(home)
        .with_context(|| format!("failed to canonicalize home {}", home.display()))?;
    let target = canon_home.join(relative);
    // A link inside home may point outside it, so check the nearest folder that exists.
    let existing = target
        .ancestors()
        .find(|p| p.exists())
        .ok_or_else(|| anyhow!("home directory not found"))?;
    if !std::fs::canonicalize(existing)?.starts_with(&canon_home) {
        return Err(anyhow!("access denied: '{requested}' is outside home directory"));
    }
    Ok(target)
}

/// Resolve both ends of a rename, refusing to replace something that already exists.
fn resolve_rename(home: &Path, from: &str, to: &str) -> Result<(PathBuf, PathBuf)> {
    let src = resolve_entry_under_home(home, from)?;
    let dst = resolve_new_under_home(home, to)?;
    // The same entry under another case (`a.txt` -> `A.txt`) is fine on Windows.
    if dst.exists() && std::fs::canonicalize(&dst)? != src {
        return Err(anyhow!("'{to}' already exists"));
    }
    Ok((src, dst))
}

fn user_home_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

async fn list_dir(home: &Path, path: Option<&str>) -> Result<Vec<FsEntry>> {
    let dir = resolve_under_home(home, path)?;
    let mut entries = Vec::new();
    let mut rd = fs::read_dir(&dir).await?;
    while let Some(item) = rd.next_entry().await? {
        // One entry that can't be read, such as a broken link, must not hide the others.
        let Ok(meta) = item.metadata().await else { continue };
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
    Ok(entries)
}

async fn open_for_pull(home: &Path, path: &str) -> Result<(PathBuf, File, u64)> {
    let target = resolve_under_home(home, Some(path))?;
    if !target.is_file() {
        return Err(anyhow!("not a regular file: {}", target.display()));
    }
    let file = File::open(&target).await?;
    let size = file.metadata().await?.len();
    Ok((target, file, size))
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
            let listing = match list_dir(&home, path.as_deref()).await {
                Ok(entries) => Listing::Entries(entries),
                Err(err) => Listing::Failed { error: format!("{err:#}") },
            };
            let body = serde_json::to_vec(&listing)?;
            let mut ws = client.open_stream(from_node_id, &reply_channel, &[]).await?;
            ws.send(WsMessage::Binary(body.into())).await?;
            let _ = ws.close(None).await;
            info!(
                to = %from_name,
                node_id = %from_node_id,
                request_id = %request_id,
                path = path.as_deref().unwrap_or("~"),
                "listed directory for peer"
            );
        }
        FsCommand::Pull {
            request_id,
            reply_channel,
            path,
        } => {
            let opened = open_for_pull(&home, &path).await;
            let (target, mut file, size) = match opened {
                Ok(found) => found,
                Err(err) => {
                    let meta = serde_json::to_vec(&DropMeta {
                        error: Some(format!("{err:#}")),
                        ..DropMeta::default()
                    })?;
                    let mut ws = client
                        .open_stream(from_node_id, &reply_channel, &meta)
                        .await?;
                    let _ = ws.close(None).await;
                    return Err(err);
                }
            };
            let name = target
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file.bin")
                .to_string();
            let meta = serde_json::to_vec(&DropMeta {
                name,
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
                path = %target.display(),
                bytes = size,
                "served file pull"
            );
        }
        FsCommand::Mkdir { path } => {
            let candidate = resolve_new_under_home(&home, &path)?;
            fs::create_dir_all(&candidate).await?;
            info!(from = %from_name, path = %candidate.display(), "created directory for peer");
        }
        FsCommand::Rename { from, to } => {
            let (src, dst) = resolve_rename(&home, &from, &to)?;
            fs::rename(&src, &dst).await?;
            info!(from = %from_name, src = %src.display(), dst = %dst.display(), "renamed path for peer");
        }
        FsCommand::Delete { path } => {
            let target = resolve_entry_under_home(&home, &path)?;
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
    let accept_task = crate::ipc::AbortOnDrop(tokio::spawn(async move { ac.accept_stream(&ch).await }));
    tokio::time::sleep(Duration::from_millis(80)).await;
    client.send_message(peer_node_id, CHANNEL_FS, req).await?;

    let (_notice, mut ws) = tokio::time::timeout(Duration::from_secs(15), accept_task)
        .await
        .context("the device did not answer; update Koyuki on it if it is an older version")???;
    let mut buf = Vec::new();
    while let Some(frame) = ws.next().await {
        match frame? {
            WsMessage::Binary(b) => buf.extend_from_slice(&b),
            WsMessage::Close(_) => break,
            _ => {}
        }
    }
    match serde_json::from_slice(&buf)? {
        Listing::Entries(entries) => Ok(entries),
        Listing::Failed { error } => Err(anyhow!(error)),
    }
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
    let accept_task = crate::ipc::AbortOnDrop(tokio::spawn(async move { ac.accept_stream(&ch).await }));
    tokio::time::sleep(Duration::from_millis(80)).await;
    client.send_message(peer_node_id, CHANNEL_FS, req).await?;

    let (notice, mut ws) = tokio::time::timeout(Duration::from_secs(20), accept_task)
        .await
        .context("timed out waiting for pulled file")???;
    save_pulled(&notice, &mut ws, out_path).await
}

/// Save a pulled file atomically, leaving `out_path` alone unless all of it arrived.
pub(crate) async fn save_pulled(
    notice: &StreamOpenNotice,
    ws: &mut IpcWsStream,
    out_path: &Path,
) -> Result<u64> {
    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).await?;
    }
    let meta = parse_drop_meta(&notice.meta_b64);
    if let Some(reason) = meta.error {
        return Err(anyhow!(reason));
    }
    let part = out_path.with_extension("pull.part");
    let file = File::create(&part).await?;
    match receive_bytes(ws, file, 0, &meta).await {
        Ok(total) => {
            fs::rename(&part, out_path).await?;
            Ok(total)
        }
        Err(err) => {
            let _ = fs::remove_file(&part).await;
            Err(err)
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listing_is_a_plain_list_or_the_reason_it_failed() {
        let top = FsCommand::List {
            request_id: "r".into(),
            reply_channel: "koyuki.fs.r".into(),
            path: None,
        };
        assert!(!serde_json::to_string(&top).unwrap().contains("path"));
        // The phone writes the same two shapes by hand (`PhoneFiles.kt`).
        let list = r#"[{"name":"KoyukiDrop","is_dir":true,"size":0,"modified_unix":0}]"#;
        match serde_json::from_str(list).unwrap() {
            Listing::Entries(entries) => assert_eq!(entries[0].name, "KoyukiDrop"),
            Listing::Failed { error } => panic!("{error}"),
        }
        match serde_json::from_str(r#"{"error":"not shared"}"#).unwrap() {
            Listing::Failed { error } => assert_eq!(error, "not shared"),
            Listing::Entries(_) => panic!("an error is not a list"),
        }
    }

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

    #[test]
    fn partial_files_belong_to_one_version_of_a_file() {
        let meta = |size, modified_ms| DropMeta { name: "a.txt".into(), size, modified_ms, confirm: true, folder: None, error: None };
        assert_ne!(part_name("a.txt", &meta(10, 1)), part_name("a.txt", &meta(10, 2)));
        assert_ne!(part_name("a.txt", &meta(10, 1)), part_name("a.txt", &meta(11, 1)));
        assert_eq!(part_name("a.txt", &meta(10, 0)), "a.txt.part");
    }

    #[test]
    fn acks_from_old_and_new_peers() {
        assert_eq!(split_ack(b"ok"), ("ok".into(), None));
        assert_eq!(split_ack(b"resume:5;confirm\n"), ("resume:5".into(), Some(vec![])));
        // An empty file's receipt can arrive glued to the ack.
        assert_eq!(split_ack(b"ok;confirm\ndone\n"), ("ok".into(), Some(b"done\n".to_vec())));
        assert_eq!(parse_ack("ok").unwrap(), Some(0));
        assert_eq!(parse_ack("resume:5").unwrap(), Some(5));
        assert_eq!(parse_ack("skip").unwrap(), None);
        assert!(parse_ack("failed to create drop dir").is_err());
    }

    #[test]
    fn delete_and_rename_never_target_home_itself() {
        let home = std::env::temp_dir().join(format!("koyukibridge-entry-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("docs")).unwrap();
        std::fs::write(home.join("a.txt"), b"a").unwrap();
        std::fs::write(home.join("b.txt"), b"b").unwrap();

        for path in ["", "  ", ".", "./", "docs/.."] {
            assert!(resolve_entry_under_home(&home, path).is_err(), "{path:?} must be refused");
        }
        let absolute = home.to_string_lossy().to_string();
        assert!(resolve_entry_under_home(&home, &absolute).is_err());
        assert!(resolve_entry_under_home(&home, "docs").is_ok());

        assert!(resolve_rename(&home, ".", "moved").is_err());
        assert!(resolve_rename(&home, "a.txt", "b.txt").is_err(), "must not replace b.txt");
        assert!(resolve_rename(&home, "a.txt", "docs/a.txt").is_ok());

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn new_paths_stay_inside_home() {
        let home = std::env::temp_dir().join(format!("koyukibridge-new-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let canon = std::fs::canonicalize(&home).unwrap();

        assert_eq!(resolve_new_under_home(&home, "a/b").unwrap(), canon.join("a/b"));
        assert_eq!(resolve_new_under_home(&home, "/a").unwrap(), canon.join("a"));
        for path in ["", "/", ".", "../x", "a/../../x"] {
            assert!(resolve_new_under_home(&home, path).is_err(), "{path:?} must be refused");
        }
        #[cfg(windows)]
        for path in [r"C:\x", "C:x", r"/C:\x", r"a\..\..\x"] {
            assert!(resolve_new_under_home(&home, path).is_err(), "{path:?} must be refused");
        }

        let _ = std::fs::remove_dir_all(&home);
    }
}
