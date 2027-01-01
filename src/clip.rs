//! Universal Clipboard + Auto-OTP over `koyuki.clip` with echo anti-loop protection.

use crate::ipc::online_peers;
use anyhow::Result;
use arboard::Clipboard;
use koyuki_ipc::IpcClient;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::watch;
use tracing::{debug, info, warn};

pub const CHANNEL_CLIP: &str = "koyuki.clip";
pub const MAX_CLIP_BYTES: usize = 256 * 1024;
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
}

impl ClipPacket {
    /// Text to place onto the local clipboard (bare OTP code when Auto-OTP matches).
    pub fn clipboard_text(&self) -> &str {
        match self {
            Self::Clip { text, otp, .. } => otp.as_deref().unwrap_or(text),
            Self::Otp { otp, .. } => otp,
        }
    }

    pub fn detected_otp(&self) -> Option<&str> {
        match self {
            Self::Clip { otp, .. } => otp.as_deref(),
            Self::Otp { otp, .. } => Some(otp.as_str()),
        }
    }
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
    if raw.is_empty() || raw.len() > MAX_CLIP_BYTES {
        return None;
    }
    if let Ok(mut pkt) = serde_json::from_slice::<ClipPacket>(raw) {
        if let ClipPacket::Clip { text, otp, .. } = &mut pkt
            && otp.is_none()
        {
            *otp = extract_otp(text);
        }
        return Some(pkt);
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

/// Apply an incoming `koyuki.clip` packet to the local OS clipboard while suppressing echo.
pub fn apply_incoming_clip(
    packet: &ClipPacket,
    from_name: &str,
    from_node_id: &str,
    guard: &Arc<Mutex<LoopGuard>>,
) -> Result<()> {
    let target = packet.clipboard_text();
    if let Ok(mut g) = guard.lock() {
        g.record_remote(target, Instant::now());
    }
    let mut clipboard = Clipboard::new()?;
    clipboard.set_text(target.to_string())?;
    if let Some(otp) = packet.detected_otp() {
        info!(
            from = %from_name,
            node_id = %from_node_id,
            otp = %otp,
            "Auto-OTP received — copied code to clipboard"
        );
        crate::app::notify_local(
            &format!("Koyuki OTP ({from_name})"),
            &format!("Kode {otp} sudah disalin ke clipboard"),
        );
    } else {
        info!(
            from = %from_name,
            node_id = %from_node_id,
            bytes = target.len(),
            "clipboard synced from peer"
        );
    }
    Ok(())
}

/// Poll the local clipboard every 500ms and broadcast changes to online trusted peers.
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

    let mut tick = tokio::time::interval(Duration::from_millis(500));
    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            _ = tick.tick() => {
                let text = tokio::task::spawn_blocking(|| {
                    Clipboard::new().ok().and_then(|mut cb| cb.get_text().ok())
                })
                .await
                .ok()
                .flatten();

                let Some(text) = text else { continue };
                let send = guard
                    .lock()
                    .map(|mut g| g.should_broadcast(&text, Instant::now()))
                    .unwrap_or(false);
                if !send {
                    continue;
                }

                let pkt = ClipPacket::Clip {
                    otp: extract_otp(&text),
                    text,
                    ts_ms: now_ms(),
                    source: Some(self_name.clone()),
                };
                let Ok(payload) = serde_json::to_vec(&pkt) else { continue };
                match online_peers(&client).await {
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
        }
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
}
