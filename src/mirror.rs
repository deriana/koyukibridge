//! Phone screen and single-app mirroring on PC/laptop via `scrcpy` over an ADB tunnel
//! multiplexed through `koyuki.term` (`127.0.0.1:<port>` ↔ Koyuki ByteStream ↔ phone `adbd`).

use crate::confirm::send_confirmed;
use crate::term::{CHANNEL_TERM, TermCommand, bridge_tcp_and_ws, new_stream_channel};
use anyhow::{Context, Result, anyhow};
use koyuki_ipc::IpcClient;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::TcpListener;
use tokio::process::{Child, Command};
use tokio::task::{AbortHandle, JoinHandle};
use tracing::{debug, info, warn};

/// Ports 5554..=5585 are scanned by ADB as emulators (causing duplicate devices);
/// ports 27183..=27199 are used by scrcpy itself.
pub fn is_reserved_adb_or_scrcpy_port(port: u16) -> bool {
    (5554..=5585).contains(&port) || (27183..=27199).contains(&port)
}

/// Bind an ephemeral `127.0.0.1` port outside the ADB emulator and scrcpy reserved ranges.
pub async fn bind_safe_adb_port() -> Result<(TcpListener, u16)> {
    let mut held = Vec::new();
    for _ in 0..32 {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .context("failed to bind local loopback port for ADB tunnel")?;
        let port = listener.local_addr()?.port();
        if !is_reserved_adb_or_scrcpy_port(port) {
            return Ok((listener, port));
        }
        held.push(listener);
    }
    Err(anyhow!("could not allocate a local port outside ADB/scrcpy reserved ranges"))
}

/// Validate an Android package name before passing it to `scrcpy --start-app`.
/// Rejects `+`, `?`, spaces, and any non-identifier characters.
pub fn validate_package_name(pkg: &str) -> Result<&str> {
    let trimmed = pkg.trim();
    if trimmed.is_empty() || trimmed.len() > 256 {
        return Err(anyhow!("invalid Android package name '{trimmed}'"));
    }
    if !trimmed.contains('.')
        || trimmed.starts_with('.')
        || trimmed.ends_with('.')
        || trimmed.contains("..")
    {
        return Err(anyhow!("invalid Android package name '{trimmed}'"));
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
    {
        return Err(anyhow!(
            "package name '{trimmed}' contains disallowed characters"
        ));
    }
    Ok(trimmed)
}

/// Build the `scrcpy` argument list (v5.2 compatible) for full-screen or single-app mode.
pub fn build_scrcpy_args(
    serial: &str,
    window_title: &str,
    app_package: Option<&str>,
    low: bool,
) -> Result<Vec<String>> {
    let mut args = vec![
        "-s".to_string(),
        serial.to_string(),
        "--window-title".to_string(),
        window_title.to_string(),
    ];
    if let Some(pkg) = app_package {
        let clean = validate_package_name(pkg)?;
        args.extend([
            "--new-display=1280x960/160".to_string(),
            "--flex-display".to_string(),
            "--keep-active".to_string(),
            "--display-ime-policy=local".to_string(),
            format!("--start-app={clean}"),
        ]);
    }
    if low {
        args.extend([
            "--max-size=1024".to_string(),
            "--max-fps=30".to_string(),
            "--video-bit-rate=2M".to_string(),
            "--no-audio".to_string(),
        ]);
    }
    Ok(args)
}

fn install_hint(tool: &str) -> String {
    #[cfg(target_os = "windows")]
    let cmd = "winget install --exact Genymobile.scrcpy";
    #[cfg(target_os = "linux")]
    let cmd = "sudo pacman -S scrcpy";
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    let cmd = "install scrcpy (which includes adb)";

    format!(
        "`{tool}` not found in PATH or `scrcpy_dir`. Install it with `{cmd}` or set `scrcpy_dir` in bridge.toml."
    )
}

/// Find `adb` or `scrcpy`, checking `scrcpy_dir` first and then `PATH`.
pub fn resolve_tool(tool: &str, scrcpy_dir: Option<&Path>) -> Result<PathBuf> {
    #[cfg(target_os = "windows")]
    let filename = format!("{tool}.exe");
    #[cfg(not(target_os = "windows"))]
    let filename = tool.to_string();

    if let Some(dir) = scrcpy_dir {
        let candidate = dir.join(&filename);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }

    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(&filename);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }

    Err(anyhow!("{}", install_hint(tool)))
}

fn apply_no_window(cmd: &mut Command) {
    #[cfg(target_os = "windows")]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(target_os = "windows"))]
    let _ = cmd;
}

/// Start the local ADB daemon with detached/null stdio so Windows never stalls on inherited pipes.
async fn ensure_adb_server(adb: &Path) -> Result<()> {
    let mut cmd = Command::new(adb);
    cmd.arg("start-server")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    apply_no_window(&mut cmd);
    let status = tokio::time::timeout(Duration::from_secs(10), cmd.status())
        .await
        .context("timed out starting local adb server")?
        .context("failed to run `adb start-server`")?;
    if !status.success() {
        return Err(anyhow!("`adb start-server` exited with {status}"));
    }
    Ok(())
}

async fn run_adb_output(adb: &Path, args: &[&str], timeout: Duration) -> Result<String> {
    let mut cmd = Command::new(adb);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    apply_no_window(&mut cmd);
    let out = tokio::time::timeout(timeout, cmd.output())
        .await
        .with_context(|| format!("`adb {}` timed out", args.join(" ")))?
        .with_context(|| format!("failed to run `adb {}`", args.join(" ")))?;
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    let err = String::from_utf8_lossy(&out.stderr);
    if !err.trim().is_empty() {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(err.trim());
    }
    Ok(text.trim().to_string())
}

/// Connect ADB to `127.0.0.1:<port>` and verify `adb get-state` reports `device`.
async fn adb_connect_and_wait(adb: &Path, serial: &str) -> Result<()> {
    let reply = run_adb_output(adb, &["connect", serial], Duration::from_secs(10)).await?;
    let lower = reply.to_ascii_lowercase();
    if lower.contains("unable to connect")
        || lower.contains("cannot connect")
        || lower.contains("failed to connect")
        || lower.contains("refused")
    {
        return Err(anyhow!(
            "ADB could not connect to the phone tunnel ({reply}). After a phone restart, plug in USB and run `adb tcpip 5555`."
        ));
    }

    let mut last_state = String::new();
    for _ in 0..20 {
        let state = run_adb_output(adb, &["-s", serial, "get-state"], Duration::from_secs(5))
            .await
            .unwrap_or_default();
        let trimmed = state.trim();
        if trimmed == "device" {
            return Ok(());
        }
        let lower_state = trimmed.to_ascii_lowercase();
        if lower_state.contains("unauthorized") {
            return Err(anyhow!(
                "Phone USB debugging is unauthorized. Tap 'Allow' on the USB debugging prompt on your phone, then try again."
            ));
        }
        last_state = trimmed.to_string();
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
    Err(anyhow!(
        "Phone did not reach ADB 'device' state (last status: '{}'). Verify USB debugging and `adb tcpip 5555` on the phone.",
        if last_state.is_empty() { "offline" } else { &last_state }
    ))
}

pub async fn adb_disconnect(adb: &Path, serial: &str) {
    let _ = run_adb_output(adb, &["disconnect", serial], Duration::from_secs(5)).await;
}

/// Ask the phone peer to verify that the mirror toggle is enabled and local adbd is reachable.
pub async fn check_phone_adb(client: &IpcClient, peer_node_id: &str) -> Result<()> {
    send_confirmed(client, peer_node_id, CHANNEL_TERM, &TermCommand::AdbCheck).await
}

/// Spawn a local loopback TCP listener forwarding each ADB connection over `koyuki.term.*`.
pub fn spawn_adb_tunnel_proxy(
    client: IpcClient,
    peer_node_id: String,
    listener: TcpListener,
) -> AbortHandle {
    let task = tokio::spawn(async move {
        loop {
            let Ok((tcp, _addr)) = listener.accept().await else {
                break;
            };
            let _ = tcp.set_nodelay(true);
            let (request_id, stream_channel) = new_stream_channel("adb");
            let client_c = client.clone();
            let peer_c = peer_node_id.clone();

            tokio::spawn(async move {
                let Ok(req) = serde_json::to_vec(&TermCommand::AdbOpen {
                    request_id,
                    stream_channel: stream_channel.clone(),
                }) else {
                    return;
                };
                let ac = client_c.clone();
                let ch = stream_channel.clone();
                let accept_task = tokio::spawn(async move { ac.accept_stream(&ch).await });
                tokio::time::sleep(Duration::from_millis(80)).await;
                if let Err(err) = client_c.send_message(&peer_c, CHANNEL_TERM, req).await {
                    warn!("adb_open send failed: {err:#}");
                    accept_task.abort();
                    return;
                }
                match tokio::time::timeout(Duration::from_secs(10), accept_task).await {
                    Ok(Ok(Ok((_notice, ws)))) => {
                        bridge_tcp_and_ws(tcp, ws).await;
                    }
                    Ok(Ok(Err(err))) => warn!("ADB tunnel accept failed: {err:#}"),
                    _ => warn!("ADB tunnel timed out waiting for phone"),
                }
            });
        }
    });
    task.abort_handle()
}

/// Reads a tool's stderr until it ends (an unread pipe would freeze the tool) and remembers the
/// line that best explains a failure.
pub(crate) struct StderrReason {
    line: Arc<Mutex<String>>,
    task: JoinHandle<()>,
}

impl StderrReason {
    /// The child must have been spawned with a piped stderr.
    pub(crate) fn watch(child: &mut Child) -> Self {
        let line = Arc::new(Mutex::new(String::new()));
        let kept = line.clone();
        let stderr = child.stderr.take();
        let task = tokio::spawn(async move {
            let Some(stderr) = stderr else { return };
            let mut lines = BufReader::new(stderr).split(b'\n');
            while let Ok(Some(raw)) = lines.next_segment().await {
                let text = String::from_utf8_lossy(&raw);
                debug!("tool: {}", text.trim());
                if let Ok(mut best) = kept.lock() {
                    keep_reason(&mut best, &text);
                }
            }
        });
        Self { line, task }
    }

    /// Call this after the tool has exited. Empty when it printed nothing.
    pub(crate) async fn get(&mut self) -> String {
        // Something that the tool started may still hold the pipe open.
        let _ = tokio::time::timeout(Duration::from_millis(500), &mut self.task).await;
        self.line.lock().map(|l| l.clone()).unwrap_or_default()
    }
}

/// The first line marked ERROR is the cause; without one, the last line says the most.
fn keep_reason(best: &mut String, line: &str) {
    let line = line.trim();
    if !line.is_empty() && !best.contains("ERROR") {
        *best = line.chars().take(300).collect();
    }
}

/// Active scrcpy mirror process + its local ADB tunnel.
pub struct RunningMirror {
    pub serial: String,
    pub port: u16,
    pub adb_path: PathBuf,
    pub tunnel: AbortHandle,
    child: Child,
    stderr: StderrReason,
}

impl RunningMirror {
    /// Wait until the scrcpy window closes. Fails with scrcpy's own reason if it did not end well.
    pub async fn wait(&mut self) -> Result<()> {
        let exit = self
            .child
            .wait()
            .await
            .context("failed waiting for scrcpy process")?;
        if exit.success() {
            return Ok(());
        }
        let reason = self.stderr.get().await;
        if reason.is_empty() {
            return Err(anyhow!("scrcpy exited with {exit}"));
        }
        Err(anyhow!("scrcpy failed: {reason}"))
    }

    pub async fn cleanup(&mut self) {
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
        self.tunnel.abort();
        adb_disconnect(&self.adb_path, &self.serial).await;
    }
}

/// Full startup sequence: verify tools & phone readiness → open loopback ADB tunnel →
/// connect ADB → launch `scrcpy`. Caller owns cleanup via [`RunningMirror::cleanup`].
pub async fn start_mirror_session(
    client: &IpcClient,
    peer_node_id: &str,
    peer_name: &str,
    peer_path: &str,
    app_package: Option<&str>,
    app_label: Option<&str>,
    force_low: bool,
) -> Result<RunningMirror> {
    if let Some(pkg) = app_package {
        validate_package_name(pkg)?;
    }

    let settings = crate::config::load_settings();
    let scrcpy_dir = settings.scrcpy_dir.as_deref();
    let adb_path = resolve_tool("adb", scrcpy_dir)?;
    let scrcpy_path = resolve_tool("scrcpy", scrcpy_dir)?;

    check_phone_adb(client, peer_node_id).await?;

    let (listener, port) = bind_safe_adb_port().await?;
    let serial = format!("127.0.0.1:{port}");
    let tunnel = spawn_adb_tunnel_proxy(client.clone(), peer_node_id.to_string(), listener);

    if let Err(err) = ensure_adb_server(&adb_path).await {
        tunnel.abort();
        return Err(err);
    }
    if let Err(err) = adb_connect_and_wait(&adb_path, &serial).await {
        tunnel.abort();
        adb_disconnect(&adb_path, &serial).await;
        return Err(err);
    }

    let low = force_low || peer_path == "relay";
    let title = match app_label.or(app_package) {
        Some(lbl) => format!("{lbl} · {peer_name}"),
        None => format!("{peer_name} · Koyuki"),
    };
    let args = build_scrcpy_args(&serial, &title, app_package, low)?;

    info!(
        peer = %peer_name,
        port = port,
        low = low,
        has_app = app_package.is_some(),
        "launching scrcpy mirror"
    );

    let mut cmd = Command::new(&scrcpy_path);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    apply_no_window(&mut cmd);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            tunnel.abort();
            adb_disconnect(&adb_path, &serial).await;
            return Err(anyhow!("failed to launch scrcpy: {err}"));
        }
    };

    let stderr = StderrReason::watch(&mut child);
    Ok(RunningMirror {
        serial,
        port,
        adb_path,
        tunnel,
        child,
        stderr,
    })
}

/// Run a foreground CLI mirror session until the `scrcpy` window closes, then clean up ADB + tunnel.
pub async fn run_mirror_cli(
    client: &IpcClient,
    peer_node_id: &str,
    peer_name: &str,
    peer_path: &str,
    app_package: Option<&str>,
    force_low: bool,
) -> Result<()> {
    let mut session = start_mirror_session(
        client,
        peer_node_id,
        peer_name,
        peer_path,
        app_package,
        None,
        force_low,
    )
    .await?;

    let ended = session.wait().await;
    session.cleanup().await;
    ended
}

/// Receive a Standard Phone Mirror H.264 stream (MediaProjection on Android, zero USB debugging)
/// over `koyuki.phone.screen.<id>`, invoking `on_meta(width, height)` and `on_frame(key, seq, h264)`.
pub async fn run_standard_phone_mirror<FM, FF>(
    client: IpcClient,
    peer: String,
    quality: Option<String>,
    mut stop_rx: tokio::sync::oneshot::Receiver<()>,
    mut on_meta: FM,
    mut on_frame: FF,
) -> Result<()>
where
    FM: FnMut(u32, u32) + Send,
    FF: FnMut(bool, u32, &[u8]) + Send,
{
    use futures_util::StreamExt;
    use tokio_tungstenite::tungstenite::Message as WsMessage;

    let target = crate::ipc::ensure_peer_online(&client, &peer).await?;
    let seq = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let stream_channel = format!("koyuki.phone.screen.{}-{seq}", std::process::id());

    let ac = client.clone();
    let ch = stream_channel.clone();
    let mut accept_task = tokio::spawn(async move { ac.accept_stream(&ch).await });
    tokio::time::sleep(Duration::from_millis(80)).await;

    crate::send_phone_mirror_start_checked(&client, &target.record.node_id, &stream_channel, quality)
        .await?;

    let (_notice, mut ws) = tokio::select! {
        _ = &mut stop_rx => {
            accept_task.abort();
            return Ok(());
        }
        res = tokio::time::timeout(Duration::from_secs(90), &mut accept_task) => {
            res.context("nobody approved the screen share on the phone. Open the notification on it, then try again")???
        }
    };

    let mut pending: Vec<u8> = Vec::with_capacity(256 * 1024);
    let mut header_done = false;

    loop {
        let next = tokio::select! {
            _ = &mut stop_rx => break,
            frame = ws.next() => frame,
        };
        let Some(frame) = next else { break };
        match frame? {
            WsMessage::Binary(bytes) => {
                pending.extend_from_slice(&bytes);
                if !header_done {
                    let Some(nl) = pending.iter().position(|&b| b == b'\n') else {
                        if pending.len() > 4096 {
                            return Err(anyhow!("malformed phone mirror header"));
                        }
                        continue;
                    };
                    let line = String::from_utf8_lossy(&pending[..nl]).trim().to_string();
                    pending.drain(..=nl);
                    if let Some(reason) = line.strip_prefix("err ") {
                        return Err(anyhow!("{reason}"));
                    }
                    let json_str = line
                        .strip_prefix("ok ")
                        .ok_or_else(|| anyhow!("unexpected phone mirror response: {line}"))?;
                    let meta: serde_json::Value = serde_json::from_str(json_str)?;
                    let w = meta["width"].as_u64().unwrap_or(720) as u32;
                    let h = meta["height"].as_u64().unwrap_or(1280) as u32;
                    on_meta(w, h);
                    header_done = true;
                }
                while pending.len() >= 9 {
                    let len = u32::from_be_bytes([pending[0], pending[1], pending[2], pending[3]]) as usize;
                    if len == 0 || len > 8 * 1024 * 1024 {
                        return Err(anyhow!("invalid phone mirror frame size ({len} bytes)"));
                    }
                    if pending.len() < 9 + len {
                        break;
                    }
                    let flags = pending[4];
                    let fseq = u32::from_be_bytes([pending[5], pending[6], pending[7], pending[8]]);
                    let payload = pending[9..9 + len].to_vec();
                    pending.drain(..9 + len);
                    on_frame((flags & 1) != 0, fseq, &payload);
                }
            }
            WsMessage::Close(_) => break,
            _ => {}
        }
    }
    let _ = ws.close(None).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserved_ports_cover_adb_and_scrcpy_ranges() {
        assert!(is_reserved_adb_or_scrcpy_port(5554));
        assert!(is_reserved_adb_or_scrcpy_port(5555));
        assert!(is_reserved_adb_or_scrcpy_port(5585));
        assert!(!is_reserved_adb_or_scrcpy_port(5553));
        assert!(!is_reserved_adb_or_scrcpy_port(5586));

        assert!(is_reserved_adb_or_scrcpy_port(27183));
        assert!(is_reserved_adb_or_scrcpy_port(27199));
        assert!(!is_reserved_adb_or_scrcpy_port(27182));
        assert!(!is_reserved_adb_or_scrcpy_port(27200));
    }

    #[test]
    fn validate_package_name_blocks_scrcpy_prefixes_and_invalid_chars() {
        assert_eq!(validate_package_name("com.whatsapp").unwrap(), "com.whatsapp");
        assert_eq!(
            validate_package_name("org.telegram.messenger_1").unwrap(),
            "org.telegram.messenger_1"
        );
        assert!(validate_package_name("+com.whatsapp").is_err());
        assert!(validate_package_name("?com.whatsapp").is_err());
        assert!(validate_package_name("com.bad app").is_err());
        assert!(validate_package_name("singleword").is_err());
        assert!(validate_package_name("com..whatsapp").is_err());
        assert!(validate_package_name(".com.whatsapp").is_err());
    }

    #[test]
    fn build_scrcpy_args_handles_full_app_and_low_modes() {
        let full = build_scrcpy_args("127.0.0.1:41000", "HP", None, false).unwrap();
        assert_eq!(full, vec!["-s", "127.0.0.1:41000", "--window-title", "HP"]);

        let app_low = build_scrcpy_args("127.0.0.1:41000", "WA", Some("com.whatsapp"), true).unwrap();
        assert!(app_low.contains(&"--new-display=1280x960/160".to_string()));
        assert!(app_low.contains(&"--start-app=com.whatsapp".to_string()));
        assert!(app_low.contains(&"--max-size=1024".to_string()));
        assert!(app_low.contains(&"--no-audio".to_string()));

        assert!(build_scrcpy_args("127.0.0.1:41000", "Bad", Some("+com.whatsapp"), false).is_err());
    }

    #[test]
    fn keep_reason_prefers_the_first_error_over_later_lines() {
        let mut best = String::new();
        for line in ["INFO: starting\r", "", "WARN: slow"] {
            keep_reason(&mut best, line);
        }
        assert_eq!(best, "WARN: slow");
        for line in ["[server] ERROR: no such app", "ERROR: Server connection failed", "bye"] {
            keep_reason(&mut best, line);
        }
        assert_eq!(best, "[server] ERROR: no such app");
    }

    #[tokio::test]
    async fn a_noisy_tool_neither_freezes_nor_hides_its_error() {
        #[cfg(target_os = "windows")]
        let (shell, flag, script) = (
            "cmd",
            "/c",
            "(for /l %i in (1,1,6000) do @echo ERROR: line %i of a long log) 1>&2 & exit 3",
        );
        #[cfg(not(target_os = "windows"))]
        let (shell, flag, script) = (
            "sh",
            "-c",
            "for i in $(seq 1 6000); do echo \"ERROR: line $i of a long log\"; done 1>&2; exit 3",
        );
        let mut child = Command::new(shell)
            .args([flag, script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut stderr = StderrReason::watch(&mut child);
        let exit = tokio::time::timeout(Duration::from_secs(20), child.wait())
            .await
            .expect("a full stderr pipe must not block the tool")
            .unwrap();
        assert_eq!(exit.code(), Some(3));
        assert_eq!(stderr.get().await, "ERROR: line 1 of a long log");
    }

    #[tokio::test]
    async fn bind_safe_adb_port_avoids_reserved_ranges() {
        let (_listener, port) = bind_safe_adb_port().await.unwrap();
        assert!(!is_reserved_adb_or_scrcpy_port(port));
        assert!(port > 0);
    }
}
