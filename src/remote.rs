//! Remote Screenshot (`koyuki.remote`) using platform-native capture and `ByteStream`.

use anyhow::{Context, Result, anyhow};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures_util::{SinkExt, StreamExt};
use koyuki_ipc::IpcClient;
use serde::{Deserialize, Serialize};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::fs;
use tokio::io::AsyncWriteExt;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tracing::info;

pub const CHANNEL_REMOTE: &str = "koyuki.remote";
const CHUNK_SIZE: usize = 64 * 1024;

fn default_remote_channel() -> String {
    CHANNEL_REMOTE.to_string()
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MediaAction {
    PlayPause,
    Stop,
    Next,
    Prev,
    VolUp,
    VolDown,
    Mute,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InputAction {
    MouseMove { dx: i32, dy: i32 },
    MouseClick { button: String },
    MouseScroll { dy: i32 },
    KeyType { text: String },
    KeyCombo { keys: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RemoteCommand {
    ScreenshotRequest {
        request_id: String,
        #[serde(default = "default_remote_channel")]
        reply_channel: String,
    },
    PeekRequest {
        request_id: String,
        reply_channel: String,
        #[serde(default = "default_peek_frames")]
        frames: u32,
        #[serde(default = "default_peek_interval_ms")]
        interval_ms: u64,
    },
    Media {
        action: MediaAction,
    },
    Input {
        action: InputAction,
    },
}

fn default_peek_frames() -> u32 {
    5
}

fn default_peek_interval_ms() -> u64 {
    1000
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScreenshotMeta {
    #[serde(rename = "type")]
    pub kind: String,
    pub request_id: String,
    pub format: String,
    pub size: u64,
}

static REQ_SEQ: AtomicU64 = AtomicU64::new(1);

fn new_request_id() -> String {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let seq = REQ_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("shot-{}-{ms}-{seq}", std::process::id())
}

pub fn reply_channel_for(request_id: &str) -> String {
    format!("{CHANNEL_REMOTE}.{request_id}")
}

/// Capture the primary screen as PNG bytes using built-in OS tooling (zero extra native crates).
pub fn capture_screen_png() -> Result<Vec<u8>> {
    #[cfg(target_os = "linux")]
    {
        if let Ok(out) = std::process::Command::new("grim").arg("-").output()
            && out.status.success()
            && !out.stdout.is_empty()
        {
            return Ok(out.stdout);
        }
        // X11 fallback when not running under Wayland/Hyprland.
        let out = std::process::Command::new("scrot")
            .arg("-")
            .output()
            .context("neither `grim` (Wayland) nor `scrot` (X11) is available")?;
        if out.status.success() && !out.stdout.is_empty() {
            return Ok(out.stdout);
        }
        Err(anyhow!("screenshot command failed: {}", String::from_utf8_lossy(&out.stderr)))
    }

    #[cfg(target_os = "windows")]
    {
        let tmp = std::env::temp_dir().join(format!("{}.png", new_request_id()));
        let escaped = tmp.to_string_lossy().replace('\'', "''");
        let script = format!(
            "Add-Type -AssemblyName System.Windows.Forms,System.Drawing; \
             $b=[System.Windows.Forms.SystemInformation]::VirtualScreen; \
             $bmp=New-Object System.Drawing.Bitmap($b.Width,$b.Height); \
             $g=[System.Drawing.Graphics]::FromImage($bmp); \
             $g.CopyFromScreen($b.Location,[System.Drawing.Point]::Empty,$b.Size); \
             $bmp.Save('{escaped}',[System.Drawing.Imaging.ImageFormat]::Png); \
             $g.Dispose(); $bmp.Dispose()"
        );
        let status = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .status()
            .context("failed to run PowerShell screenshot capture")?;
        if !status.success() {
            let _ = std::fs::remove_file(&tmp);
            return Err(anyhow!("PowerShell screenshot capture exited with {status}"));
        }
        let bytes = std::fs::read(&tmp).context("failed to read captured screenshot PNG")?;
        let _ = std::fs::remove_file(&tmp);
        Ok(bytes)
    }

    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        Err(anyhow!("remote screenshot not implemented on this OS"))
    }
}

/// Execute an allowlisted local media key command via OS built-ins.
pub fn execute_media_action(action: MediaAction) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        let key_code: u8 = match action {
            MediaAction::PlayPause => 179,
            MediaAction::Stop => 178,
            MediaAction::Next => 176,
            MediaAction::Prev => 177,
            MediaAction::VolUp => 175,
            MediaAction::VolDown => 174,
            MediaAction::Mute => 173,
        };
        let script = format!("(New-Object -ComObject WScript.Shell).SendKeys([char]{key_code})");
        let status = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", &script])
            .status()?;
        if !status.success() {
            return Err(anyhow!("media key command exited with {status}"));
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    {
        let (cmd, args): (&str, &[&str]) = match action {
            MediaAction::PlayPause => ("playerctl", &["play-pause"]),
            MediaAction::Stop => ("playerctl", &["stop"]),
            MediaAction::Next => ("playerctl", &["next"]),
            MediaAction::Prev => ("playerctl", &["previous"]),
            MediaAction::VolUp => ("wpctl", &["set-volume", "@DEFAULT_AUDIO_SINK@", "5%+"]),
            MediaAction::VolDown => ("wpctl", &["set-volume", "@DEFAULT_AUDIO_SINK@", "5%-"]),
            MediaAction::Mute => ("wpctl", &["set-mute", "@DEFAULT_AUDIO_SINK@", "toggle"]),
        };
        let status = std::process::Command::new(cmd)
            .args(args)
            .status()
            .with_context(|| format!("failed to run `{cmd}` for media action {action:?}"))?;
        if !status.success() {
            return Err(anyhow!("`{cmd}` exited with {status}"));
        }
        Ok(())
    }

    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    Err(anyhow!("media action {action:?} unsupported on this OS"))
}

/// Execute a bounded virtual touchpad / keyboard action using OS tools.
pub fn execute_input_action(action: &InputAction) -> Result<()> {
    match action {
        InputAction::KeyType { text } if text.len() > 512 => {
            return Err(anyhow!("key_type text exceeds 512 bytes"));
        }
        InputAction::KeyCombo { keys } => {
            let allowed = ["ctrl+c", "ctrl+v", "alt+tab", "super", "enter", "escape", "space"];
            if !allowed.contains(&keys.to_ascii_lowercase().as_str()) {
                return Err(anyhow!("key combo '{keys}' not in allowlist"));
            }
        }
        _ => {}
    }

    #[cfg(target_os = "linux")]
    {
        match action {
            InputAction::MouseMove { dx, dy } => {
                let _ = std::process::Command::new("ydotool")
                    .args(["mousemove", "--", &dx.to_string(), &dy.to_string()])
                    .status()
                    .or_else(|_| {
                        std::process::Command::new("xdotool")
                            .args(["mousemove_relative", "--", &dx.to_string(), &dy.to_string()])
                            .status()
                    })?;
            }
            InputAction::MouseClick { button } => {
                let btn = match button.as_str() {
                    "right" => "3",
                    "middle" => "2",
                    _ => "1",
                };
                let _ = std::process::Command::new("xdotool")
                    .args(["click", btn])
                    .status()?;
            }
            InputAction::MouseScroll { dy } => {
                let btn = if *dy >= 0 { "4" } else { "5" };
                let _ = std::process::Command::new("xdotool")
                    .args(["click", btn])
                    .status()?;
            }
            InputAction::KeyType { text } => {
                let _ = std::process::Command::new("wtype")
                    .arg(text)
                    .status()
                    .or_else(|_| std::process::Command::new("xdotool").args(["type", "--", text]).status())?;
            }
            InputAction::KeyCombo { keys } => {
                let _ = std::process::Command::new("xdotool")
                    .args(["key", keys])
                    .status()?;
            }
        }
        Ok(())
    }

    #[cfg(target_os = "windows")]
    {
        let script = match action {
            InputAction::MouseMove { dx, dy } => format!(
                "Add-Type -AssemblyName System.Windows.Forms; \
                 $p=[System.Windows.Forms.Cursor]::Position; \
                 [System.Windows.Forms.Cursor]::Position=New-Object System.Drawing.Point(($p.X+{dx}),($p.Y+{dy}))"
            ),
            InputAction::KeyType { text } => {
                let esc = text.replace('\'', "''");
                format!("(New-Object -ComObject WScript.Shell).SendKeys('{esc}')")
            }
            InputAction::KeyCombo { keys } => {
                let sk = match keys.to_ascii_lowercase().as_str() {
                    "ctrl+c" => "^c",
                    "ctrl+v" => "^v",
                    "alt+tab" => "%{TAB}",
                    "super" => "^{ESC}",
                    "enter" => "{ENTER}",
                    "escape" => "{ESC}",
                    "space" => " ",
                    _ => "",
                };
                format!("(New-Object -ComObject WScript.Shell).SendKeys('{sk}')")
            }
            _ => {
                return Err(anyhow!("mouse click/scroll via PowerShell not implemented on Windows"));
            }
        };
        let status = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", &script])
            .status()?;
        if !status.success() {
            return Err(anyhow!("input command exited with {status}"));
        }
        Ok(())
    }

    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    Err(anyhow!("input action unsupported on this OS"))
}

/// Handle an incoming `koyuki.remote` control message.
pub async fn handle_remote_message(
    client: &IpcClient,
    from_node_id: &str,
    from_name: &str,
    raw: &[u8],
) -> Result<()> {
    let cmd: RemoteCommand = serde_json::from_slice(raw)?;
    match cmd {
        RemoteCommand::ScreenshotRequest {
            request_id,
            reply_channel,
        } => {
            info!(
                from = %from_name,
                node_id = %from_node_id,
                request_id = %request_id,
                reply_channel = %reply_channel,
                "capturing remote screenshot"
            );
            let png = tokio::task::spawn_blocking(capture_screen_png).await??;
            let meta = serde_json::to_vec(&ScreenshotMeta {
                kind: "screenshot".into(),
                request_id: request_id.clone(),
                format: "png".into(),
                size: png.len() as u64,
            })?;
            let mut ws = client
                .open_stream(from_node_id, &reply_channel, &meta)
                .await?;
            for chunk in png.chunks(CHUNK_SIZE) {
                ws.send(WsMessage::Binary(chunk.to_vec().into())).await?;
            }
            let _ = ws.close(None).await;
            info!(
                to = %from_name,
                node_id = %from_node_id,
                request_id = %request_id,
                bytes = png.len(),
                "sent remote screenshot"
            );
        }
        RemoteCommand::Media { action } => {
            info!(
                from = %from_name,
                node_id = %from_node_id,
                action = ?action,
                "executing remote media action"
            );
            tokio::task::spawn_blocking(move || execute_media_action(action)).await??;
        }
        RemoteCommand::Input { action } => {
            info!(
                from = %from_name,
                node_id = %from_node_id,
                action = ?action,
                "executing remote input action"
            );
            tokio::task::spawn_blocking(move || execute_input_action(&action)).await??;
        }
        RemoteCommand::PeekRequest {
            request_id,
            reply_channel,
            frames,
            interval_ms,
        } => {
            let count = frames.clamp(1, 30);
            let wait = Duration::from_millis(interval_ms.clamp(250, 5000));
            info!(
                from = %from_name,
                node_id = %from_node_id,
                request_id = %request_id,
                frames = count,
                interval_ms = wait.as_millis() as u64,
                "starting live screen peek (delta-skip enabled)"
            );
            let mut ws = client.open_stream(from_node_id, &reply_channel, &[]).await?;
            let mut last_hash: Option<u64> = None;
            for _ in 0..count {
                let png = tokio::task::spawn_blocking(capture_screen_png).await??;
                let mut h = DefaultHasher::new();
                png.hash(&mut h);
                let hash = h.finish();
                let frame = if last_hash == Some(hash) {
                    // Unchanged frame: send 4-byte zero-length heartbeat instead of full PNG.
                    0u32.to_be_bytes().to_vec()
                } else {
                    last_hash = Some(hash);
                    let mut buf = Vec::with_capacity(4 + png.len());
                    buf.extend_from_slice(&(png.len() as u32).to_be_bytes());
                    buf.extend_from_slice(&png);
                    buf
                };
                if ws.send(WsMessage::Binary(frame.into())).await.is_err() {
                    break;
                }
                tokio::time::sleep(wait).await;
            }
            let _ = ws.close(None).await;
        }
    }
    Ok(())
}

/// Request a bounded live screen peek stream and keep writing the latest frame to `out_dir/peek-latest.png`.
pub async fn request_screen_peek(
    client: &IpcClient,
    peer: &str,
    frames: u32,
    interval_ms: u64,
    out_dir: &Path,
) -> Result<u32> {
    let request_id = new_request_id();
    let reply_channel = reply_channel_for(&request_id);
    let req_bytes = serde_json::to_vec(&RemoteCommand::PeekRequest {
        request_id: request_id.clone(),
        reply_channel: reply_channel.clone(),
        frames,
        interval_ms,
    })?;
    let ac = client.clone();
    let ch = reply_channel.clone();
    let accept_task = tokio::spawn(async move { ac.accept_stream(&ch).await });
    tokio::time::sleep(Duration::from_millis(80)).await;
    client.send_message(peer, CHANNEL_REMOTE, req_bytes).await?;

    let (_notice, mut ws) = tokio::time::timeout(Duration::from_secs(15), accept_task)
        .await
        .context("timed out waiting for screen peek stream")???;
    fs::create_dir_all(out_dir).await?;
    let target = out_dir.join("peek-latest.png");
    let part = out_dir.join("peek-latest.png.part");

    let mut pending = Vec::<u8>::new();
    let mut received = 0u32;
    while let Some(frame) = ws.next().await {
        match frame? {
            WsMessage::Binary(b) => {
                pending.extend_from_slice(&b);
                while pending.len() >= 4 {
                    let len = u32::from_be_bytes([pending[0], pending[1], pending[2], pending[3]]) as usize;
                    if len == 0 {
                        pending.drain(..4);
                        received += 1;
                        info!(request_id = %request_id, frame = received, "peek frame unchanged (skipped)");
                        continue;
                    }
                    if pending.len() < 4 + len {
                        break;
                    }
                    let png = pending.drain(..4 + len).skip(4).collect::<Vec<u8>>();
                    fs::write(&part, &png).await?;
                    fs::rename(&part, &target).await?;
                    received += 1;
                    info!(request_id = %request_id, frame = received, bytes = png.len(), "saved peek frame");
                }
            }
            WsMessage::Close(_) => break,
            _ => {}
        }
    }
    Ok(received)
}

/// Request a screenshot from `peer` on a unique reply channel so concurrent requests never collide.
pub async fn request_screenshot(client: &IpcClient, peer: &str, out_path: &Path) -> Result<u64> {
    let request_id = new_request_id();
    let reply_channel = reply_channel_for(&request_id);
    let req_bytes = serde_json::to_vec(&RemoteCommand::ScreenshotRequest {
        request_id: request_id.clone(),
        reply_channel: reply_channel.clone(),
    })?;

    let accept_client = client.clone();
    let accept_channel = reply_channel.clone();
    let accept_task = tokio::spawn(async move { accept_client.accept_stream(&accept_channel).await });
    // Give `accept_stream` a moment to register the unique channel on `koyukid`.
    tokio::time::sleep(Duration::from_millis(80)).await;
    client
        .send_message(peer, CHANNEL_REMOTE, req_bytes)
        .await
        .context("failed to send screenshot_request")?;

    let (notice, mut ws) = tokio::time::timeout(Duration::from_secs(15), accept_task)
        .await
        .context("timed out waiting for screenshot stream")???;

    if let Ok(meta_bytes) = STANDARD.decode(&notice.meta_b64)
        && let Ok(meta) = serde_json::from_slice::<ScreenshotMeta>(&meta_bytes)
        && meta.request_id != request_id
    {
        return Err(anyhow!(
            "unexpected screenshot request_id: got {}, expected {request_id}",
            meta.request_id
        ));
    }

    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).await?;
    }
    let part = out_path.with_extension("png.part");
    let mut file = fs::File::create(&part).await?;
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
    fs::rename(&part, out_path).await?;
    info!(
        from = %notice.from_name,
        node_id = %notice.from_node_id,
        request_id = %request_id,
        path = %out_path.display(),
        bytes = total,
        "saved remote screenshot"
    );
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_command_roundtrip_defaults_reply_channel() {
        let raw = br#"{"type":"screenshot_request","request_id":"shot-1"}"#;
        let parsed: RemoteCommand = serde_json::from_slice(raw).unwrap();
        assert_eq!(
            parsed,
            RemoteCommand::ScreenshotRequest {
                request_id: "shot-1".into(),
                reply_channel: "koyuki.remote".into(),
            }
        );
    }

    #[test]
    fn unique_reply_channels_avoid_collision() {
        let a = new_request_id();
        let b = new_request_id();
        assert_ne!(a, b);
        assert_ne!(reply_channel_for(&a), reply_channel_for(&b));
        assert!(reply_channel_for(&a).len() <= 128);
    }

    #[test]
    fn media_command_roundtrip() {
        let raw = br#"{"type":"media","action":"play_pause"}"#;
        let parsed: RemoteCommand = serde_json::from_slice(raw).unwrap();
        assert_eq!(
            parsed,
            RemoteCommand::Media {
                action: MediaAction::PlayPause
            }
        );
    }
}
