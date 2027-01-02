//! Live PC/laptop screen streaming to a phone over `koyuki.remote.screen` (H.264 Annex B).
//!
//! Protocol:
//! 1. Phone opens stream with meta `{"quality":"high"}` or `{"quality":"low"}`.
//! 2. PC responds with `ok {"width":W,"height":H}\n` once the first frame is captured, or with
//!    `error: <reason>\n`.
//! 3. PC sends framed H.264 Annex B access units: `[len:u32 BE][flags:u8 (1=keyframe)][seq:u32 BE][bytes]`.
//! 4. Phone sends `{"seen":<seq>}\n` every 10 displayed frames; PC drops to the next keyframe or
//!    downgrades quality if the phone falls more than ~1 second behind.

use anyhow::{Context, Result, anyhow};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures_util::{SinkExt, StreamExt};
use koyuki_ipc::StreamOpenNotice;
use serde::Deserialize;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tracing::{info, warn};

pub const CHANNEL_REMOTE_SCREEN: &str = "koyuki.remote.screen";
const FLAG_KEYFRAME: u8 = 1;
const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenQuality {
    Fhd,
    High,
    Low,
    Eco,
}

impl ScreenQuality {
    pub fn from_meta(meta_bytes: &[u8]) -> Self {
        #[derive(Deserialize)]
        struct Meta {
            #[serde(default)]
            quality: String,
        }
        let q = serde_json::from_slice::<Meta>(meta_bytes)
            .ok()
            .map(|m| m.quality.trim().to_ascii_lowercase())
            .unwrap_or_default();
        match q.as_str() {
            "1080p" | "fhd" | "ultra" => Self::Fhd,
            "540p" | "low" => Self::Low,
            "480p" | "eco" => Self::Eco,
            _ => Self::High,
        }
    }

    pub fn params(self) -> (u32, u32, u32, &'static str) {
        match self {
            Self::Fhd => (1920, 1080, 30, "6M"),
            Self::High => (1280, 720, 30, "4M"),
            Self::Low => (960, 540, 20, "1500k"),
            Self::Eco => (854, 480, 15, "900k"),
        }
    }

    pub fn downgrade(self) -> Option<Self> {
        match self {
            Self::Fhd => Some(Self::High),
            Self::High => Some(Self::Low),
            Self::Low => Some(Self::Eco),
            Self::Eco => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowsEncoder {
    H264Amf,
    Libx264,
}

static DETECTED_WIN_ENCODER: OnceLock<Option<WindowsEncoder>> = OnceLock::new();

#[cfg(target_os = "windows")]
fn probe_ffmpeg_encoder(encoder: &str, extra_args: &[&str]) -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = std::process::Command::new("ffmpeg");
    cmd.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x180:rate=30",
        "-frames:v",
        "1",
        "-c:v",
        encoder,
    ])
    .args(extra_args)
    .args(["-f", "null", "-"])
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .creation_flags(CREATE_NO_WINDOW);
    cmd.status().map(|s| s.success()).unwrap_or(false)
}

#[cfg(target_os = "windows")]
pub fn detect_windows_encoder() -> Option<WindowsEncoder> {
    *DETECTED_WIN_ENCODER.get_or_init(|| {
        if probe_ffmpeg_encoder("h264_amf", &["-usage", "ultralowlatency"]) {
            Some(WindowsEncoder::H264Amf)
        } else if probe_ffmpeg_encoder("libx264", &["-preset", "ultrafast"]) {
            Some(WindowsEncoder::Libx264)
        } else {
            None
        }
    })
}

/// Returns true when the OS capture/encoding tool is available for live screen sharing.
pub fn is_capture_tool_available() -> bool {
    #[cfg(target_os = "windows")]
    {
        if cfg!(test) {
            return true;
        }
        detect_windows_encoder().is_some()
    }
    #[cfg(target_os = "linux")]
    {
        if cfg!(test) {
            return true;
        }
        std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).any(|d| d.join("wf-recorder").is_file()))
            .unwrap_or(false)
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        false
    }
}

/// Splits a raw H.264 Annex B byte stream on Access Unit Delimiter (AUD, NAL type 9) boundaries,
/// handling start codes (`00 00 01` and `00 00 00 01`) split across arbitrary read chunks.
#[derive(Debug, Default)]
pub struct AudSplitter {
    buf: Vec<u8>,
    seen_first_aud: bool,
    scan_from: usize,
}

impl AudSplitter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Append a chunk of H.264 Annex B bytes and return all complete frames emitted before the latest AUD.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<Vec<u8>> {
        self.buf.extend_from_slice(chunk);
        let mut frames = Vec::new();

        loop {
            let Some((pos, header_len)) = find_aud_start(&self.buf, self.scan_from) else {
                // Keep up to 4 trailing bytes for split start codes, without stepping back past
                // the current frame's own AUD header.
                self.scan_from = self.scan_from.max(self.buf.len().saturating_sub(4));
                break;
            };

            if !self.seen_first_aud {
                // Discard any bytes before the first AUD.
                if pos > 0 {
                    self.buf.drain(..pos);
                }
                self.seen_first_aud = true;
                self.scan_from = header_len.min(self.buf.len());
            } else {
                // Everything in `0..pos` is one complete access unit.
                let frame: Vec<u8> = self.buf.drain(..pos).collect();
                if !frame.is_empty() && frame.len() <= MAX_FRAME_BYTES {
                    frames.push(frame);
                }
                self.scan_from = header_len.min(self.buf.len());
            }
        }

        if self.buf.len() > MAX_FRAME_BYTES * 2 {
            // Guard against runaway memory if a broken encoder never emits AUD.
            self.buf.clear();
            self.seen_first_aud = false;
            self.scan_from = 0;
        }
        frames
    }
}

/// Find the byte offset and header length (4 or 5) of the next Annex B start code
/// (`00 00 01` or `00 00 00 01`) followed by an AUD NAL unit (`(byte & 0x1F) == 9`).
fn find_aud_start(data: &[u8], from: usize) -> Option<(usize, usize)> {
    let mut i = from;
    while i + 3 < data.len() {
        if data[i] == 0 && data[i + 1] == 0 {
            if data[i + 2] == 1 && i + 3 < data.len() {
                if (data[i + 3] & 0x1F) == 9 {
                    return Some((i, 4));
                }
                i += 3;
                continue;
            }
            if data[i + 2] == 0 && i + 4 < data.len() && data[i + 3] == 1 {
                if (data[i + 4] & 0x1F) == 9 {
                    return Some((i, 5));
                }
                i += 4;
                continue;
            }
        }
        i += 1;
    }
    None
}

/// Return true if an Annex B access unit contains an IDR slice (NAL unit type 5).
pub fn is_keyframe_annex_b(frame: &[u8]) -> bool {
    let mut i = 0;
    while i + 3 < frame.len() {
        if frame[i] == 0 && frame[i + 1] == 0 {
            if frame[i + 2] == 1 && i + 3 < frame.len() {
                if (frame[i + 3] & 0x1F) == 5 {
                    return true;
                }
                i += 3;
                continue;
            }
            if frame[i + 2] == 0 && i + 4 < frame.len() && frame[i + 3] == 1 {
                if (frame[i + 4] & 0x1F) == 5 {
                    return true;
                }
                i += 4;
                continue;
            }
        }
        i += 1;
    }
    false
}

/// Encode one framed screen packet: `[len:u32 BE][flags:u8][seq:u32 BE][payload]`.
pub fn encode_screen_frame(seq: u32, is_keyframe: bool, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(9 + payload.len());
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.push(if is_keyframe { FLAG_KEYFRAME } else { 0 });
    out.extend_from_slice(&seq.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameDecision {
    Send,
    Drop,
    DowngradeQuality,
}

/// Tracks viewer `seen` feedback so slow links never accumulate unbounded latency.
/// Drops delta frames until the next keyframe once lag exceeds ~1 second, and requests a
/// quality downgrade when congestion persists across multiple keyframe intervals. Hiccups that are
/// followed by [`HEALTHY_SECS`] of smooth streaming are forgotten.
#[derive(Debug)]
pub struct LagController {
    lag_threshold: u32,
    sent_seq: u32,
    seen_seq: u32,
    dropping_until_keyframe: bool,
    drop_episodes: u32,
    sent_since_episode: u32,
    can_downgrade: bool,
}

const HEALTHY_SECS: u32 = 30;

impl LagController {
    pub fn new(fps: u32, initial_seq: u32, can_downgrade: bool) -> Self {
        Self {
            lag_threshold: fps.max(15),
            sent_seq: initial_seq,
            seen_seq: initial_seq,
            dropping_until_keyframe: false,
            drop_episodes: 0,
            sent_since_episode: 0,
            can_downgrade,
        }
    }

    pub fn record_seen(&mut self, seq: u32) {
        if seq > self.seen_seq {
            self.seen_seq = seq;
        }
    }

    pub fn on_frame(&mut self, is_keyframe: bool) -> FrameDecision {
        let lag = self.sent_seq.saturating_sub(self.seen_seq);
        if !self.dropping_until_keyframe && lag > self.lag_threshold {
            self.dropping_until_keyframe = true;
            self.sent_since_episode = 0;
            self.drop_episodes += 1;
            if self.can_downgrade && self.drop_episodes >= 3 {
                return FrameDecision::DowngradeQuality;
            }
            if !is_keyframe {
                return FrameDecision::Drop;
            }
        }

        if self.dropping_until_keyframe {
            if !is_keyframe {
                return FrameDecision::Drop;
            }
            if lag > self.lag_threshold * 2 {
                self.drop_episodes += 1;
                if self.can_downgrade && self.drop_episodes >= 3 {
                    return FrameDecision::DowngradeQuality;
                }
                return FrameDecision::Drop;
            }
            self.dropping_until_keyframe = false;
        }

        self.sent_since_episode = self.sent_since_episode.saturating_add(1);
        // The threshold is about one second of frames.
        if self.sent_since_episode >= self.lag_threshold * HEALTHY_SECS {
            self.drop_episodes = 0;
        }
        self.sent_seq = self.sent_seq.wrapping_add(1);
        FrameDecision::Send
    }

    pub fn current_seq(&self) -> u32 {
        self.sent_seq
    }
}

struct ViewerSlot {
    id: u64,
    node_id: String,
    cancel_tx: watch::Sender<bool>,
}

static VIEWER_SEQ: AtomicU64 = AtomicU64::new(1);
static ACTIVE_VIEWER: Mutex<Option<ViewerSlot>> = Mutex::new(None);

struct ViewerGuard {
    id: u64,
}

impl Drop for ViewerGuard {
    fn drop(&mut self) {
        if let Ok(mut slot) = ACTIVE_VIEWER.lock()
            && slot.as_ref().is_some_and(|v| v.id == self.id)
        {
            *slot = None;
        }
    }
}

/// Acquire the single-viewer screen share slot. Same peer replaces its previous session;
/// a different peer is rejected.
fn acquire_viewer(node_id: &str) -> Result<(ViewerGuard, watch::Receiver<bool>)> {
    let mut slot = ACTIVE_VIEWER
        .lock()
        .map_err(|_| anyhow!("screen share viewer lock poisoned"))?;
    if let Some(existing) = slot.as_ref() {
        if existing.node_id != node_id {
            return Err(anyhow!(
                "another device is already viewing this screen"
            ));
        }
        let _ = existing.cancel_tx.send(true);
    }
    let id = VIEWER_SEQ.fetch_add(1, Ordering::Relaxed);
    let (cancel_tx, cancel_rx) = watch::channel(false);
    *slot = Some(ViewerSlot {
        id,
        node_id: node_id.to_string(),
        cancel_tx,
    });
    Ok((ViewerGuard { id }, cancel_rx))
}

#[cfg(target_os = "windows")]
fn spawn_capture_process(quality: ScreenQuality) -> Result<(Child, u32, u32, u32)> {
    let encoder = detect_windows_encoder()
        .ok_or_else(|| anyhow!("ffmpeg with h264_amf or libx264 was not found in PATH"))?;
    let (w, h, fps, bitrate) = quality.params();
    let gop = (fps * 2).to_string();

    let mut cmd = Command::new("ffmpeg");
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.args(["-hide_banner", "-loglevel", "error", "-f", "lavfi"]);

    match encoder {
        WindowsEncoder::H264Amf => {
            let filter = format!(
                "ddagrab=framerate={fps},hwdownload,format=bgra,scale={w}:{h},format=nv12"
            );
            cmd.args([
                "-i",
                &filter,
                "-c:v",
                "h264_amf",
                "-usage",
                "ultralowlatency",
                "-forced_idr",
                "1",
                "-force_key_frames",
                "expr:gte(t,n_forced*2)",
                "-bf",
                "0",
                "-b:v",
                bitrate,
                "-flush_packets",
                "1",
                "-f",
                "h264",
                "pipe:1",
            ]);
        }
        WindowsEncoder::Libx264 => {
            let filter = format!(
                "ddagrab=framerate={fps},hwdownload,format=bgra,scale={w}:{h},format=yuv420p"
            );
            cmd.args([
                "-i",
                &filter,
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-tune",
                "zerolatency",
                "-threads",
                "3",
                "-x264-params",
                "sliced-threads=0",
                "-g",
                &gop,
                "-keyint_min",
                &gop,
                "-bsf:v",
                "h264_metadata=aud=insert",
                "-b:v",
                bitrate,
                "-flush_packets",
                "1",
                "-f",
                "h264",
                "pipe:1",
            ]);
        }
    }

    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let child = cmd.spawn().context("failed to start ffmpeg screen capture")?;
    Ok((child, w, h, fps))
}

/// Arguments that make `wf-recorder` write raw H.264 that [`AudSplitter`] can cut into frames.
pub fn wf_recorder_args(quality: ScreenQuality, monitor: Option<&str>) -> Vec<String> {
    let (w, h, fps, bitrate) = quality.params();
    let mut args: Vec<String> = ["-c", "libx264", "-x", "yuv420p", "-m", "h264"]
        .map(String::from)
        .into();
    for param in [
        "preset=ultrafast".to_string(),
        "tune=zerolatency".to_string(),
        "threads=1".to_string(),
        // Without delimiters no frame can be told apart from the next.
        "aud=1".to_string(),
        format!("g={}", fps * 2),
        // wf-recorder sets crf=20 by itself, which would win over the bitrate.
        "crf=-1".to_string(),
        format!("b={bitrate}"),
    ] {
        args.extend(["-p".to_string(), param]);
    }
    args.extend(["-F".to_string(), format!("scale={w}:{h}")]);
    args.extend(["-r".to_string(), fps.to_string()]);
    // Record a still screen too: a frame is only complete once the next one starts.
    args.push("-D".to_string());
    if let Some(name) = monitor {
        // With several monitors it would otherwise ask which one on stdin.
        args.extend(["-o".to_string(), name.to_string()]);
    }
    args.extend(["-f".to_string(), "/dev/stdout".to_string()]);
    args
}

#[cfg(target_os = "linux")]
fn spawn_capture_process(quality: ScreenQuality) -> Result<(Child, u32, u32, u32)> {
    let (w, h, fps, _bitrate) = quality.params();
    let monitor = crate::remote::focused_hyprland_monitor_name();
    let mut cmd = Command::new("wf-recorder");
    cmd.args(wf_recorder_args(quality, monitor.as_deref()))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let child = cmd.spawn().context(
        "screen share on Linux/Hyprland requires `wf-recorder` (with WAYLAND_DISPLAY set)",
    )?;
    Ok((child, w, h, fps))
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
fn spawn_capture_process(_quality: ScreenQuality) -> Result<(Child, u32, u32, u32)> {
    Err(anyhow!("live screen share is not supported on this OS"))
}

fn parse_seen_lines(buf: &mut Vec<u8>) -> Vec<u32> {
    #[derive(Deserialize)]
    struct SeenMsg {
        seen: u32,
    }
    let mut out = Vec::new();
    while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
        let line: Vec<u8> = buf.drain(..=pos).collect();
        if let Ok(msg) = serde_json::from_slice::<SeenMsg>(&line[..pos]) {
            out.push(msg.seen);
        }
    }
    if buf.len() > 4096 {
        buf.clear();
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamEnd {
    Closed,
    CaptureEnded,
    Downgrade,
}

/// Core streaming pump over an already-accepted WebSocket and an external H.264 Annex B frame channel.
/// Exposed so unit/E2E tests can verify framing, lag control, and `seen` feedback without `ffmpeg`.
#[allow(clippy::too_many_arguments)]
pub async fn stream_h264_frames<S>(
    ws: &mut S,
    width: u32,
    height: u32,
    fps: u32,
    seq_cursor: &mut u32,
    send_header: bool,
    can_downgrade: bool,
    mut frame_rx: mpsc::Receiver<Vec<u8>>,
    mut cancel_rx: watch::Receiver<bool>,
    check_setting: bool,
) -> Result<StreamEnd>
where
    S: futures_util::Stream<Item = Result<WsMessage, tokio_tungstenite::tungstenite::Error>>
        + futures_util::Sink<WsMessage, Error = tokio_tungstenite::tungstenite::Error>
        + Unpin,
{
    // Sent together with the first frame, so that a capture that never starts can still say why.
    let mut header =
        send_header.then(|| format!("ok {{\"width\":{width},\"height\":{height}}}\n"));
    let mut lag = LagController::new(fps, *seq_cursor, can_downgrade);
    let mut feedback_buf = Vec::<u8>::new();
    let mut setting_tick = tokio::time::interval(Duration::from_secs(1));
    let outcome;

    loop {
        tokio::select! {
            _ = cancel_rx.changed() => {
                outcome = StreamEnd::Closed;
                break;
            }
            _ = setting_tick.tick(), if check_setting => {
                if !crate::config::load_settings().enable_screen_share {
                    info!("enable_screen_share turned off — stopping active screen stream");
                    outcome = StreamEnd::Closed;
                    break;
                }
            }
            incoming = ws.next() => {
                match incoming {
                    Some(Ok(WsMessage::Binary(bytes))) => {
                        feedback_buf.extend_from_slice(&bytes);
                        for seen in parse_seen_lines(&mut feedback_buf) {
                            lag.record_seen(seen);
                        }
                    }
                    Some(Ok(WsMessage::Close(_))) | None | Some(Err(_)) => {
                        outcome = StreamEnd::Closed;
                        break;
                    }
                    _ => {}
                }
            }
            maybe_frame = frame_rx.recv() => {
                let Some(frame) = maybe_frame else {
                    outcome = StreamEnd::CaptureEnded;
                    break;
                };
                let key = is_keyframe_annex_b(&frame);
                match lag.on_frame(key) {
                    FrameDecision::Drop => continue,
                    FrameDecision::DowngradeQuality => {
                        outcome = StreamEnd::Downgrade;
                        break;
                    }
                    FrameDecision::Send => {
                        if let Some(line) = header.take() {
                            ws.send(WsMessage::Binary(line.into_bytes().into())).await?;
                        }
                        let pkt = encode_screen_frame(lag.current_seq(), key, &frame);
                        if ws.send(WsMessage::Binary(pkt.into())).await.is_err() {
                            outcome = StreamEnd::Closed;
                            break;
                        }
                    }
                }
            }
        }
    }
    *seq_cursor = lag.current_seq();
    Ok(outcome)
}

async fn send_screen_error<S>(ws: &mut S, reason: &str)
where
    S: futures_util::Sink<WsMessage, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
{
    let msg = format!("error: {reason}\n");
    let _ = ws.send(WsMessage::Binary(msg.into_bytes().into())).await;
    let _ = ws.close().await;
}

/// Serve an incoming `koyuki.remote.screen` viewer stream.
pub async fn receive_remote_screen_stream<S>(notice: StreamOpenNotice, mut ws: S) -> Result<()>
where
    S: futures_util::Stream<Item = Result<WsMessage, tokio_tungstenite::tungstenite::Error>>
        + futures_util::Sink<WsMessage, Error = tokio_tungstenite::tungstenite::Error>
        + Unpin,
{
    if !crate::config::load_settings().enable_screen_share {
        send_screen_error(&mut ws, "screen sharing is disabled in bridge.toml").await;
        return Err(anyhow!("screen sharing is disabled in bridge.toml"));
    }

    let (_guard, cancel_rx) = match acquire_viewer(&notice.from_node_id) {
        Ok(v) => v,
        Err(err) => {
            send_screen_error(&mut ws, &err.to_string()).await;
            return Err(err);
        }
    };

    let meta_bytes = STANDARD.decode(&notice.meta_b64).unwrap_or_default();
    let mut quality = ScreenQuality::from_meta(&meta_bytes);

    info!(
        from = %notice.from_name,
        node_id = %notice.from_node_id,
        quality = ?quality,
        "starting live screen share"
    );
    crate::app::notify_local(
        "Koyuki Screen Share",
        &format!("{} melihat layar ini", notice.from_name),
    );

    let mut retries = 0u32;
    let mut seq_cursor = 0u32;
    loop {
        // The header goes out with the first frame.
        let header_sent = seq_cursor > 0;
        if *cancel_rx.borrow() || !crate::config::load_settings().enable_screen_share {
            break;
        }
        let (mut child, width, height, fps) = match spawn_capture_process(quality) {
            Ok(p) => p,
            Err(err) => {
                if !header_sent {
                    send_screen_error(&mut ws, &format!("{err:#}")).await;
                }
                return Err(err);
            }
        };

        let Some(mut stdout) = child.stdout.take() else {
            let _ = child.kill().await;
            if !header_sent {
                send_screen_error(&mut ws, "capture stdout unavailable").await;
            }
            return Err(anyhow!("capture stdout unavailable"));
        };

        let mut stderr = crate::mirror::StderrReason::watch(&mut child);

        let (frame_tx, frame_rx) = mpsc::channel::<Vec<u8>>(8);
        let reader_task = tokio::spawn(async move {
            let mut splitter = AudSplitter::new();
            let mut chunk = vec![0u8; 64 * 1024];
            loop {
                match stdout.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        for frame in splitter.push(&chunk[..n]) {
                            if frame_tx.send(frame).await.is_err() {
                                return;
                            }
                        }
                    }
                }
            }
        });

        let start_seq = seq_cursor;
        let outcome = stream_h264_frames(
            &mut ws,
            width,
            height,
            fps,
            &mut seq_cursor,
            !header_sent,
            quality.downgrade().is_some(),
            frame_rx,
            cancel_rx.clone(),
            true,
        )
        .await;

        reader_task.abort();
        let _ = child.kill().await;
        let _ = child.wait().await;

        match outcome {
            Ok(StreamEnd::Downgrade) if quality.downgrade().is_some() => {
                if let Some(lower) = quality.downgrade() {
                    warn!("screen viewer lagged repeatedly — stepping down to {lower:?}");
                    quality = lower;
                    retries = 0;
                    continue;
                }
                break;
            }
            Ok(StreamEnd::CaptureEnded) => {
                if *cancel_rx.borrow() || !crate::config::load_settings().enable_screen_share {
                    break;
                }
                // `ddagrab` can exit on lock screen / UAC; retry briefly while viewer is connected.
                if seq_cursor > start_seq {
                    retries = 0;
                }
                retries += 1;
                let reason = stderr.get().await;
                warn!("screen capture ended by itself: {reason}");
                if retries > 3 {
                    if seq_cursor == 0 {
                        let text = format!("screen capture failed: {reason}");
                        send_screen_error(&mut ws, &text).await;
                        return Err(anyhow!(text));
                    }
                    break;
                }
                tokio::time::sleep(Duration::from_millis(1200)).await;
                continue;
            }
            _ => break,
        }
    }

    let _ = ws.close().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aud_splitter_handles_arbitrary_chunk_boundaries_and_detects_keyframes() {
        // AUD (00 00 00 01 09 10) + SPS (00 00 00 01 67 AA) + IDR (00 00 00 01 65 BB CC)
        let frame1 = [
            0, 0, 0, 1, 0x09, 0x10, 0, 0, 0, 1, 0x67, 0xAA, 0, 0, 0, 1, 0x65, 0xBB, 0xCC,
        ];
        // AUD (00 00 01 09 30) + non-IDR slice (00 00 01 41 DD EE)
        let frame2 = [0, 0, 1, 0x09, 0x30, 0, 0, 1, 0x41, 0xDD, 0xEE];
        // Trailing AUD marker so frame2 flushes
        let tail_aud = [0, 0, 0, 1, 0x09, 0x10];

        let mut raw = vec![0xFF, 0xEE]; // junk before first AUD must be dropped
        raw.extend_from_slice(&frame1);
        raw.extend_from_slice(&frame2);
        raw.extend_from_slice(&tail_aud);

        // Feed 1 byte at a time to stress start-code split handling.
        let mut splitter = AudSplitter::new();
        let mut out = Vec::new();
        for b in raw.chunks(1) {
            out.extend(splitter.push(b));
        }

        assert_eq!(out.len(), 2);
        assert_eq!(out[0], frame1);
        assert_eq!(out[1], frame2);
        assert!(is_keyframe_annex_b(&out[0]));
        assert!(!is_keyframe_annex_b(&out[1]));
    }

    #[test]
    fn lag_controller_drops_until_keyframe_and_eventually_downgrades() {
        let mut lag = LagController::new(30, 0, true);
        // Send 31 frames without `seen` advancing -> still within/at threshold on 31st.
        for _ in 0..31 {
            assert_eq!(lag.on_frame(false), FrameDecision::Send);
        }
        // 32nd frame exceeds lag=30 -> enters drop-until-keyframe mode!
        assert_eq!(lag.on_frame(false), FrameDecision::Drop);
        assert_eq!(lag.on_frame(false), FrameDecision::Drop);
        // Next keyframe resumes sending once lag <= 2*threshold.
        assert_eq!(lag.on_frame(true), FrameDecision::Send);

        // Advance seen partially, then trigger two more lag episodes -> DowngradeQuality.
        lag.record_seen(10);
        for _ in 0..10 {
            let _ = lag.on_frame(false);
        }
        assert_eq!(lag.on_frame(false), FrameDecision::Drop);
        assert_eq!(lag.on_frame(true), FrameDecision::Send);
        assert_eq!(lag.on_frame(false), FrameDecision::DowngradeQuality);
    }

    #[test]
    fn rare_hiccups_are_forgotten_but_steady_lag_still_downgrades() {
        let mut lag = LagController::new(30, 0, true);
        let stall = |lag: &mut LagController| {
            (0..32).map(|_| lag.on_frame(false)).last().unwrap()
        };
        for _ in 0..5 {
            assert_eq!(stall(&mut lag), FrameDecision::Drop);
            lag.record_seen(lag.current_seq());
            for i in 0..30 * HEALTHY_SECS {
                assert_eq!(lag.on_frame(i == 0), FrameDecision::Send);
                lag.record_seen(lag.current_seq());
            }
        }
        // The same three stalls close together are a link that is too slow.
        let mut last = FrameDecision::Send;
        for _ in 0..3 {
            last = stall(&mut lag);
            lag.record_seen(lag.current_seq());
            if last == FrameDecision::Drop {
                assert_eq!(lag.on_frame(true), FrameDecision::Send);
                lag.record_seen(lag.current_seq());
            }
        }
        assert_eq!(last, FrameDecision::DowngradeQuality);
    }

    #[test]
    fn wf_recorder_args_follow_the_quality_and_monitor() {
        let has = |args: &[String], flag: &str, value: &str| {
            args.windows(2).any(|w| w[0] == flag && w[1] == value)
        };
        let low = wf_recorder_args(ScreenQuality::Low, Some("eDP-1"));
        assert!(has(&low, "-p", "aud=1"));
        assert!(has(&low, "-p", "g=40"));
        assert!(has(&low, "-p", "b=1500k"));
        assert!(has(&low, "-F", "scale=960:540"));
        assert!(has(&low, "-r", "20"));
        assert!(has(&low, "-o", "eDP-1"));

        let high = wf_recorder_args(ScreenQuality::High, None);
        assert!(has(&high, "-p", "b=4M"));
        assert!(has(&high, "-F", "scale=1280:720"));
        assert!(!high.contains(&"-o".to_string()));
    }

    #[test]
    fn encode_screen_frame_writes_big_endian_header() {
        let pkt = encode_screen_frame(42, true, b"abc");
        assert_eq!(&pkt[0..4], &3u32.to_be_bytes());
        assert_eq!(pkt[4], 1);
        assert_eq!(&pkt[5..9], &42u32.to_be_bytes());
        assert_eq!(&pkt[9..], b"abc");
    }

    #[test]
    fn screen_quality_parses_resolutions_and_steps_down() {
        assert_eq!(ScreenQuality::from_meta(br#"{"quality":"1080p"}"#), ScreenQuality::Fhd);
        assert_eq!(ScreenQuality::from_meta(br#"{"quality":"720p"}"#), ScreenQuality::High);
        assert_eq!(ScreenQuality::from_meta(br#"{"quality":"540p"}"#), ScreenQuality::Low);
        assert_eq!(ScreenQuality::from_meta(br#"{"quality":"480p"}"#), ScreenQuality::Eco);
        assert_eq!(ScreenQuality::Fhd.downgrade(), Some(ScreenQuality::High));
        assert_eq!(ScreenQuality::High.downgrade(), Some(ScreenQuality::Low));
        assert_eq!(ScreenQuality::Low.downgrade(), Some(ScreenQuality::Eco));
        assert_eq!(ScreenQuality::Eco.downgrade(), None);
    }
}
