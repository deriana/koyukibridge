//! Universal Clipboard + Auto-OTP over `koyuki.clip` with echo anti-loop protection.

use crate::ipc::online_peers;
use crate::store::{read_list, with_lock, write_list};
use anyhow::{Result, anyhow};
use arboard::{Clipboard, ImageData};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use koyuki_ipc::IpcClient;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::VecDeque;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::watch;
use tracing::{debug, info, warn};

pub const CHANNEL_CLIP: &str = "koyuki.clip";
pub const MAX_CLIP_BYTES: usize = 256 * 1024;
pub const MAX_IMAGE_PNG_BYTES: usize = 2 * 1024 * 1024;
const MAX_HISTORY_ITEMS: usize = 50;
const ECHO_TTL: Duration = Duration::from_secs(10);
const MAX_RECENT_HASHES: usize = 32;

const OTP_KEYWORDS: &[&str] = &[
    "otp",
    "kode",
    "verifikasi",
    "verification",
    "code",
    "pin",
    "2fa",
    "passcode",
    "token",
    "sandi",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClipPacket {
    Clip {
        text: String,
        #[serde(default)]
        ts_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        otp: Option<String>,
    },
    Otp {
        otp: String,
        #[serde(default)]
        ts_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
    Image {
        png_b64: String,
        width: u32,
        height: u32,
        #[serde(default)]
        ts_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClipHistoryEntry {
    pub text: String,
    pub ts_ms: u64,
    pub source: String,
    pub is_otp: bool,
    #[serde(default)]
    pub pinned: bool,
}

impl ClipPacket {
    /// Text to place onto the local clipboard (bare OTP code when Auto-OTP matches).
    pub fn clipboard_text(&self) -> &str {
        match self {
            Self::Clip { text, otp, .. } => otp.as_deref().unwrap_or(text),
            Self::Otp { otp, .. } => otp,
            Self::Image { .. } => "",
        }
    }

    pub fn detected_otp(&self) -> Option<&str> {
        match self {
            Self::Clip { otp, .. } => otp.as_deref(),
            Self::Otp { otp, .. } => Some(otp.as_str()),
            Self::Image { .. } => None,
        }
    }
}

pub fn default_history_path() -> PathBuf {
    #[cfg(target_os = "windows")]
    let base = std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    #[cfg(not(target_os = "windows"))]
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("koyukibridge").join("history.json")
}

pub fn record_history_at(path: &Path, entry: ClipHistoryEntry) {
    if entry.text.trim().is_empty() {
        return;
    }
    let saved = with_lock(path, || {
        let mut items = read_list::<ClipHistoryEntry>(path);
        if items.first().is_some_and(|head| head.text == entry.text) {
            return Ok(());
        }
        items.insert(0, entry);
        // Pinned items stay, however old they are.
        while items.len() > MAX_HISTORY_ITEMS {
            let Some(oldest) = items.iter().rposition(|e| !e.pinned) else { break };
            items.remove(oldest);
        }
        write_list(path, &items)
    });
    if let Err(err) = saved {
        warn!("clipboard history not saved: {err:#}");
    }
}

/// Read history in display order (pinned first, then newest), which is what history indexes refer to.
fn read_history_sorted(path: &Path) -> Vec<ClipHistoryEntry> {
    let mut items = read_list::<ClipHistoryEntry>(path);
    items.sort_by_key(|e| (!e.pinned, std::cmp::Reverse(e.ts_ms)));
    items
}

pub fn load_history(limit: usize) -> Vec<ClipHistoryEntry> {
    let mut items = read_history_sorted(&default_history_path());
    items.truncate(limit.min(MAX_HISTORY_ITEMS));
    items
}

pub fn pin_history_item_at(path: &Path, index: usize, pinned: bool) -> Result<()> {
    with_lock(path, || {
        let mut items = read_history_sorted(path);
        let len = items.len();
        let entry = items
            .get_mut(index)
            .ok_or_else(|| anyhow!("history index {index} out of range (len={len})"))?;
        entry.pinned = pinned;
        write_list(path, &items)
    })
}

pub fn delete_history_item_at(path: &Path, index: usize) -> Result<()> {
    with_lock(path, || {
        let mut items = read_history_sorted(path);
        if index >= items.len() {
            return Err(anyhow!("history index {index} out of range (len={})", items.len()));
        }
        items.remove(index);
        write_list(path, &items)
    })
}

pub fn clear_history_at(path: &Path, keep_pinned: bool) -> Result<usize> {
    with_lock(path, || {
        let items = read_list::<ClipHistoryEntry>(path);
        let before = items.len();
        let kept: Vec<_> = if keep_pinned {
            items.into_iter().filter(|e| e.pinned).collect()
        } else {
            Vec::new()
        };
        write_list(path, &kept)?;
        Ok(before.saturating_sub(kept.len()))
    })
}

pub fn encode_rgba_to_png(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(rgba)?;
    }
    if out.len() > MAX_IMAGE_PNG_BYTES {
        return Err(anyhow!(
            "clipboard image too large ({} bytes > {MAX_IMAGE_PNG_BYTES})",
            out.len()
        ));
    }
    Ok(out)
}

pub fn decode_png_to_rgba(png_bytes: &[u8]) -> Result<(Vec<u8>, u32, u32)> {
    if png_bytes.len() > MAX_IMAGE_PNG_BYTES {
        return Err(anyhow!("incoming PNG exceeds {MAX_IMAGE_PNG_BYTES} bytes"));
    }
    let mut decoder = png::Decoder::new(std::io::Cursor::new(png_bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info()?;
    let mut buf = vec![0u8; reader.output_buffer_size().ok_or_else(|| anyhow!("unknown PNG size"))?];
    let info = reader.next_frame(&mut buf)?;
    buf.truncate(info.buffer_size());
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for px in buf.as_chunks::<3>().0 {
                out.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
            out
        }
        other => return Err(anyhow!("unsupported PNG color type: {other:?}")),
    };
    Ok((rgba, info.width, info.height))
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Normalize CRLF -> LF so Windows/Linux clipboard line-ending differences don't cause echo loops.
fn hash_text(s: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    for line in s.split('\n') {
        line.trim_end_matches('\r').hash(&mut hasher);
        '\n'.hash(&mut hasher);
    }
    hasher.finish()
}

/// Parse a `koyuki.clip` payload (JSON `ClipPacket` or plain UTF-8 fallback from `koyuki send`).
pub fn parse_incoming_clip(raw: &[u8]) -> Option<ClipPacket> {
    if raw.is_empty() || raw.len() > (MAX_IMAGE_PNG_BYTES * 2) {
        return None;
    }
    if let Ok(mut pkt) = serde_json::from_slice::<ClipPacket>(raw) {
        if let ClipPacket::Clip { text, otp, .. } = &mut pkt {
            if text.len() > MAX_CLIP_BYTES {
                return None;
            }
            if otp.is_none() {
                *otp = extract_otp(text);
            }
        }
        return Some(pkt);
    }
    if raw.len() > MAX_CLIP_BYTES {
        return None;
    }
    let text = std::str::from_utf8(raw).ok()?.to_string();
    if text.trim().is_empty() {
        return None;
    }
    let otp = extract_otp(&text);
    Some(ClipPacket::Clip {
        text,
        ts_ms: now_ms(),
        source: None,
        otp,
    })
}

/// Extract a 4–8 digit OTP code only from short OTP-like messages (never long docs/prompts).
pub fn extract_otp(text: &str) -> Option<String> {
    if text.len() > 200 || text.lines().count() > 3 {
        return None;
    }
    let lower = text.to_ascii_lowercase();
    let keyword_pos = OTP_KEYWORDS.iter().filter_map(|kw| lower.find(kw)).min()?;

    // Prefer the first valid code after the keyword; otherwise check the whole message.
    find_otp_token(&text[keyword_pos..]).or_else(|| find_otp_token(text))
}

fn find_otp_token(slice: &str) -> Option<String> {
    let bytes = slice.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        let len = i - start;
        if !(4..=8).contains(&len) {
            continue;
        }
        let prev = start.checked_sub(1).map(|idx| bytes[idx]);
        let next = bytes.get(i).copied();
        let next_after = bytes.get(i + 1).copied();
        // Skip phone numbers (`+62...`), dates (`2026-01`), decimals (`1234.56`), or currency (`$1234`, `Rp1234`).
        if matches!(prev, Some(b'+' | b'$' | b'.' | b',' | b'-')) {
            continue;
        }
        if start >= 2 && bytes[start - 2..start].eq_ignore_ascii_case(b"rp") {
            continue;
        }
        if matches!(next, Some(b'-' | b'/' | b',' | b'.'))
            && next_after.is_some_and(|b| b.is_ascii_digit())
        {
            continue;
        }
        return Some(slice[start..i].to_string());
    }
    None
}

/// Anti-loop guard that suppresses re-broadcasting text just received from a peer.
#[derive(Debug, Default)]
pub struct LoopGuard {
    last_local_hash: Option<u64>,
    /// The image on the clipboard that peers already have, or that came from one.
    last_image_hash: Option<u64>,
    recent_remote: VecDeque<(u64, Instant)>,
}

impl LoopGuard {
    pub fn new() -> Self {
        Self::default()
    }

    fn prune(&mut self, now: Instant) {
        while let Some((_, at)) = self.recent_remote.front() {
            if now.duration_since(*at) > ECHO_TTL {
                self.recent_remote.pop_front();
            } else {
                break;
            }
        }
    }

    pub fn record_remote(&mut self, text: &str, now: Instant) {
        self.prune(now);
        let h = hash_text(text);
        self.last_local_hash = Some(h);
        if self.recent_remote.len() >= MAX_RECENT_HASHES {
            self.recent_remote.pop_front();
        }
        self.recent_remote.push_back((h, now));
    }

    pub fn should_broadcast(&mut self, text: &str, now: Instant) -> bool {
        self.prune(now);
        if text.trim().is_empty() || text.len() > MAX_CLIP_BYTES {
            return false;
        }
        let h = hash_text(text);
        if self.last_local_hash == Some(h) {
            return false;
        }
        self.last_local_hash = Some(h);
        !self.recent_remote.iter().any(|(rh, _)| *rh == h)
    }
}

fn hash_image(image: &ImageData<'_>) -> u64 {
    let mut hasher = DefaultHasher::new();
    image.width.hash(&mut hasher);
    image.height.hash(&mut hasher);
    image.bytes.hash(&mut hasher);
    hasher.finish()
}

/// Decode an image the right way up: a phone often only notes the rotation in the file.
fn decode_upright(bytes: &[u8]) -> Result<image::RgbaImage> {
    let mut decoder = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()?
        .into_decoder()?;
    let orientation = image::ImageDecoder::orientation(&mut decoder).ok();
    let mut img = image::DynamicImage::from_decoder(decoder)?;
    if let Some(orientation) = orientation {
        img.apply_orientation(orientation);
    }
    Ok(img.to_rgba8())
}

/// Decode any supported image bytes (PNG/JPEG/WebP/GIF) and place them onto the OS clipboard.
pub fn copy_image_bytes_to_clipboard(bytes: &[u8]) -> Result<(u32, u32)> {
    let rgba = decode_upright(bytes)?;
    let (width, height) = rgba.dimensions();
    let mut clipboard = Clipboard::new()?;
    clipboard.set_image(ImageData {
        width: width as usize,
        height: height as usize,
        bytes: Cow::Owned(rgba.into_raw()),
    })?;
    Ok((width, height))
}

/// Apply an incoming `koyuki.clip` packet (text, OTP, or PNG image) while suppressing echo.
/// Returns whether it changed the clipboard; the user can turn the sync off.
pub fn apply_incoming_clip(
    packet: &ClipPacket,
    from_name: &str,
    from_node_id: &str,
    guard: &Arc<Mutex<LoopGuard>>,
) -> Result<bool> {
    let settings = crate::config::load_settings();
    if !settings.enable_clipboard {
        return Ok(false);
    }
    if let ClipPacket::Image { png_b64, .. } = packet {
        if !settings.enable_clipboard_images {
            return Ok(false);
        }
        let png_bytes = STANDARD.decode(png_b64)?;
        let (rgba, width, height) = decode_png_to_rgba(&png_bytes)?;
        let mut clipboard = Clipboard::new()?;
        // The watcher compares against this, so it has to wait until the hash is known.
        let mut guard = guard.lock().unwrap_or_else(|e| e.into_inner());
        clipboard.set_image(ImageData {
            width: width as usize,
            height: height as usize,
            bytes: Cow::Owned(rgba),
        })?;
        // The OS may store the pixels a bit differently, so hash what it gives back.
        guard.last_image_hash = clipboard.get_image().ok().map(|img| hash_image(&img));
        info!(
            from = %from_name,
            node_id = %from_node_id,
            width = width,
            height = height,
            bytes = png_bytes.len(),
            "clipboard image synced from peer"
        );
        return Ok(true);
    }

    let effective_target = if settings.auto_otp {
        packet.clipboard_text()
    } else {
        match packet {
            ClipPacket::Clip { text, .. } => text.as_str(),
            other => other.clipboard_text(),
        }
    };
    if let Ok(mut g) = guard.lock() {
        g.record_remote(effective_target, Instant::now());
    }
    let mut clipboard = Clipboard::new()?;
    clipboard.set_text(effective_target.to_string())?;
    let is_otp = settings.auto_otp && packet.detected_otp().is_some();
    record_history_at(
        &default_history_path(),
        ClipHistoryEntry {
            text: effective_target.to_string(),
            ts_ms: now_ms(),
            source: from_name.to_string(),
            is_otp,
            pinned: false,
        },
    );
    if is_otp && let Some(otp) = packet.detected_otp() {
        info!(
            from = %from_name,
            node_id = %from_node_id,
            "Auto-OTP received — copied code to clipboard"
        );
        crate::rules::fire_rules(crate::rules::RuleTrigger::OtpReceived);
        crate::app::notify_local(
            &format!("Koyuki OTP ({from_name})"),
            &format!("Kode {otp} sudah disalin ke clipboard"),
        );
    } else {
        info!(
            from = %from_name,
            node_id = %from_node_id,
            bytes = effective_target.len(),
            "clipboard synced from peer"
        );
    }
    Ok(true)
}

/// Poll the local clipboard every 500ms (text + PNG image) and broadcast changes to online peers.
pub async fn run_clipboard_watcher(
    client: IpcClient,
    self_name: String,
    guard: Arc<Mutex<LoopGuard>>,
    mut shutdown: watch::Receiver<bool>,
) {
    // Seed initial clipboard hash so startup doesn't blast whatever was already copied.
    if let Ok(mut cb) = Clipboard::new()
        && let Ok(text) = cb.get_text()
        && let Ok(mut g) = guard.lock()
    {
        g.record_remote(&text, Instant::now());
    }
    if let Ok(mut cb) = Clipboard::new()
        && let Ok(img) = cb.get_image()
        && let Ok(mut g) = guard.lock()
    {
        g.last_image_hash = Some(hash_image(&img));
    }

    let mut tick = tokio::time::interval(Duration::from_millis(500));
    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            _ = tick.tick() => {
                let settings = crate::config::load_settings();
                if !settings.enable_clipboard {
                    continue;
                }

                let text = tokio::task::spawn_blocking(|| {
                    Clipboard::new().ok().and_then(|mut cb| cb.get_text().ok())
                })
                .await
                .ok()
                .flatten();

                if let Some(text) = text {
                    let send = guard
                        .lock()
                        .map(|mut g| g.should_broadcast(&text, Instant::now()))
                        .unwrap_or(false);
                    if send {
                        let otp = if settings.auto_otp { extract_otp(&text) } else { None };
                        let is_otp = otp.is_some();
                        let pkt = ClipPacket::Clip {
                            otp,
                            text: text.clone(),
                            ts_ms: now_ms(),
                            source: Some(self_name.clone()),
                        };
                        record_history_at(
                            &default_history_path(),
                            ClipHistoryEntry {
                                text,
                                ts_ms: now_ms(),
                                source: self_name.clone(),
                                is_otp,
                                pinned: false,
                            },
                        );
                        if let Ok(payload) = serde_json::to_vec(&pkt) {
                            broadcast_clip(&client, payload).await;
                        }
                    }
                    continue;
                }

                if settings.enable_clipboard_images {
                    let img = tokio::task::spawn_blocking(|| {
                        Clipboard::new().ok().and_then(|mut cb| cb.get_image().ok())
                    })
                    .await
                    .ok()
                    .flatten();
                    if let Some(img) = img {
                        let hash = hash_image(&img);
                        let known = guard
                            .lock()
                            .map(|mut g| g.last_image_hash.replace(hash) == Some(hash))
                            .unwrap_or(true);
                        if known {
                            continue;
                        }
                        if let Ok(png) = encode_rgba_to_png(&img.bytes, img.width as u32, img.height as u32) {
                            let pkt = ClipPacket::Image {
                                png_b64: STANDARD.encode(&png),
                                width: img.width as u32,
                                height: img.height as u32,
                                ts_ms: now_ms(),
                                source: Some(self_name.clone()),
                            };
                            if let Ok(payload) = serde_json::to_vec(&pkt) {
                                broadcast_clip(&client, payload).await;
                            }
                        }
                    }
                }
            }
        }
    }
}

async fn broadcast_clip(client: &IpcClient, payload: Vec<u8>) {
    match online_peers(client).await {
        Ok(peers) if peers.is_empty() => {
            warn!("clipboard changed locally, but no trusted peers are online — skipped sync");
        }
        Ok(peers) => {
            for peer in peers {
                if let Err(err) = client
                    .send_message(&peer.record.node_id, CHANNEL_CLIP, payload.clone())
                    .await
                {
                    warn!(
                        peer = %peer.record.name,
                        node_id = %peer.record.node_id,
                        "clip send failed: {err:#}"
                    );
                }
            }
        }
        Err(err) => debug!("clip watcher could not list peers: {err:#}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_otp_matches_english_and_indonesian() {
        assert_eq!(
            extract_otp("Your verification code is 482913. Do not share."),
            Some("482913".into())
        );
        assert_eq!(
            extract_otp("Kode OTP masuk Anda: 9042 (berlaku 5 menit)"),
            Some("9042".into())
        );
        assert_eq!(
            extract_otp("731842 is your 2FA passcode"),
            Some("731842".into())
        );
        assert_eq!(extract_otp("Belanja kopi Rp25000 pakai QRIS"), None);
        assert_eq!(extract_otp("Call +628123456789 for OTP"), None);
        assert_eq!(extract_otp("OTP code expires on 2026-01-02"), None);
        assert_eq!(extract_otp("Your verification code is 1234.56"), None);
        let long_prompt = format!("{} Kode OTP v0.2 test: 842619", "lorem ipsum ".repeat(25));
        assert_eq!(extract_otp(&long_prompt), None);
        let multi_line = "line 1\nline 2\nline 3\nKode OTP: 842619";
        assert_eq!(extract_otp(multi_line), None);
    }

    #[test]
    fn parse_incoming_supports_json_and_plain_text() {
        let plain = parse_incoming_clip(b"https://github.com/deriana/koyuki").unwrap();
        assert_eq!(plain.clipboard_text(), "https://github.com/deriana/koyuki");
        assert_eq!(plain.detected_otp(), None);

        let otp_json = br#"{"type":"otp","otp":"654321","ts_ms":1}"#;
        let otp = parse_incoming_clip(otp_json).unwrap();
        assert_eq!(otp.clipboard_text(), "654321");
        assert_eq!(otp.detected_otp(), Some("654321"));

        let otp_plain = parse_incoming_clip(b"Kode OTP masuk Anda: 482913").unwrap();
        assert_eq!(otp_plain.clipboard_text(), "482913");
        assert_eq!(otp_plain.detected_otp(), Some("482913"));

        assert!(parse_incoming_clip(b"").is_none());
        assert!(parse_incoming_clip(&vec![b'a'; MAX_CLIP_BYTES + 1]).is_none());
    }

    #[test]
    fn loop_guard_suppresses_remote_echo_and_crlf_variants() {
        let mut g = LoopGuard::new();
        let t0 = Instant::now();

        g.record_remote("line1\nline2", t0);
        // Same content with Windows CRLF must not echo back.
        assert!(!g.should_broadcast("line1\r\nline2", t0 + Duration::from_secs(1)));

        // New local text broadcasts once, then suppresses repeats.
        assert!(g.should_broadcast("brand new", t0 + Duration::from_secs(1)));
        assert!(!g.should_broadcast("brand new", t0 + Duration::from_secs(2)));

        // After TTL expires, previously received remote text may broadcast again if user copies it.
        assert!(g.should_broadcast("line1\nline2", t0 + ECHO_TTL + Duration::from_secs(1)));
    }

    #[test]
    fn png_roundtrip_and_history_dedup() {
        let rgba = [255, 0, 0, 255, 0, 255, 0, 255];
        let png = encode_rgba_to_png(&rgba, 2, 1).unwrap();
        let (decoded, w, h) = decode_png_to_rgba(&png).unwrap();
        assert_eq!((w, h), (2, 1));
        assert_eq!(decoded, rgba);

        let path = std::env::temp_dir().join(format!("koyukibridge-hist-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let entry = ClipHistoryEntry {
            text: "hello".into(),
            ts_ms: 1,
            source: "pc-win".into(),
            is_otp: false,
            pinned: false,
        };
        record_history_at(&path, entry.clone());
        record_history_at(&path, entry);
        pin_history_item_at(&path, 0, true).unwrap();
        let saved: Vec<ClipHistoryEntry> =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved.len(), 1);
        assert!(saved[0].pinned);
        assert_eq!(clear_history_at(&path, true).unwrap(), 0);
        delete_history_item_at(&path, 0).unwrap();
        assert!(std::fs::read(&path).unwrap() == b"[]");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn history_indexes_follow_display_order_after_pinning() {
        let path = std::env::temp_dir().join(format!("koyukibridge-hist-order-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        for (ts_ms, text) in [(1, "old"), (2, "mid"), (3, "new")] {
            record_history_at(&path, ClipHistoryEntry {
                text: text.into(),
                ts_ms,
                source: "pc-win".into(),
                is_otp: false,
                pinned: false,
            });
        }
        // Shown as new, mid, old. Pinning "old" moves it to the top: old, new, mid.
        pin_history_item_at(&path, 2, true).unwrap();
        delete_history_item_at(&path, 1).unwrap();
        let left: Vec<String> = read_history_sorted(&path).into_iter().map(|e| e.text).collect();
        assert_eq!(left, ["old", "mid"]);
        let _ = std::fs::remove_file(&path);
    }
}
