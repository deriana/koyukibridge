//! Koyuki Drop (`koyuki.fs`) file transfer over `koyuki-ipc` QUIC↔WS `ByteStream`.

use anyhow::{Context, Result, anyhow};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures_util::{SinkExt, StreamExt};
use koyuki_ipc::client::IpcWsStream;
use koyuki_ipc::{IpcClient, StreamOpenNotice};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tokio::fs::{self, File};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tracing::info;

pub const CHANNEL_FS: &str = "koyuki.fs";
const CHUNK_SIZE: usize = 64 * 1024;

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

/// Receive one incoming `koyuki.fs` ByteStream and save it atomically via a `.part` temp file.
pub async fn receive_drop_stream(
    notice: StreamOpenNotice,
    mut ws: IpcWsStream,
    drop_dir: &Path,
) -> Result<PathBuf> {
    fs::create_dir_all(drop_dir)
        .await
        .with_context(|| format!("failed to create drop dir {}", drop_dir.display()))?;
    let meta = parse_drop_meta(&notice.meta_b64);
    let dest = unique_dest_path(drop_dir, &meta.name);
    let part = dest.with_extension(format!(
        "{}part",
        dest.extension()
            .and_then(|e| e.to_str())
            .map(|e| format!("{e}."))
            .unwrap_or_default()
    ));

    let mut file = File::create(&part)
        .await
        .with_context(|| format!("failed to create temp file {}", part.display()))?;
    let mut total = 0u64;
    let res: Result<()> = async {
        while let Some(frame) = ws.next().await {
            match frame? {
                WsMessage::Binary(bytes) => {
                    file.write_all(&bytes).await?;
                    total += bytes.len() as u64;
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

    fs::rename(&part, &dest)
        .await
        .with_context(|| format!("failed to finalize drop file {}", dest.display()))?;
    info!(
        from = %notice.from_name,
        node_id = %notice.from_node_id,
        path = %dest.display(),
        bytes = total,
        "Koyuki Drop received"
    );
    crate::app::notify_local(
        &format!("Koyuki Drop ({})", notice.from_name),
        &format!(
            "{} ({total} bytes)",
            dest.file_name().unwrap_or_default().to_string_lossy()
        ),
    );
    Ok(dest)
}

/// Send a local file to `peer` over `koyuki.fs` ByteStream.
pub async fn send_drop_file(client: &IpcClient, peer: &str, file_path: &Path) -> Result<u64> {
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
}
