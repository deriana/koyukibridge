//! URL handoff and desktop notifications over `koyuki.app`.

use anyhow::{Context, Result, anyhow};
use futures_util::{SinkExt, StreamExt};
use koyuki_ipc::IpcClient;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tracing::{info, warn};

pub const CHANNEL_APP: &str = "koyuki.app";
static APP_SEQ: AtomicU64 = AtomicU64::new(1);
static RING_GEN: AtomicU64 = AtomicU64::new(0);

fn new_app_request_id() -> String {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!(
        "app-{}-{ms}-{}",
        std::process::id(),
        APP_SEQ.fetch_add(1, Ordering::Relaxed)
    )
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AppCommand {
    OpenUrl { url: String },
    Notify { title: String, body: String },
    NotifMirror {
        app: String,
        title: String,
        body: String,
        #[serde(default)]
        key: Option<String>,
        #[serde(default)]
        package: Option<String>,
        #[serde(default)]
        category: Option<String>,
        #[serde(default)]
        can_reply: bool,
        #[serde(default)]
        ts_ms: u64,
    },
    NotifRemoved {
        key: String,
    },
    NotifReply {
        key: String,
        text: String,
    },
    NotifDismiss {
        key: String,
    },
    CallState {
        state: String,
        key: String,
        #[serde(default)]
        app: Option<String>,
        #[serde(default)]
        caller: Option<String>,
        #[serde(default)]
        can_decline: bool,
    },
    CallAction {
        key: String,
        action: String,
    },
    Launch { alias: String },
    ListApps { request_id: String, reply_channel: String },
    PhoneApps { request_id: String, reply_channel: String },
    Ring {
        #[serde(default = "default_ring_secs")]
        seconds: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sound: Option<String>,
    },
    RingStop,
    PhoneControlStatus {
        request_id: String,
        reply_channel: String,
    },
    PhoneControl {
        action: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<i32>,
    },
    TypeOnPhone {
        text: String,
    },
    DeckSync {
        pages_json: String,
    },
    ChatNote {
        id: String,
        text: String,
        #[serde(default)]
        ts_ms: u64,
    },
    PhoneMirrorStart {
        stream_channel: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        quality: Option<String>,
    },
    PhoneInput {
        action: String,
        #[serde(default)]
        x: i32,
        #[serde(default)]
        y: i32,
        #[serde(default)]
        x2: i32,
        #[serde(default)]
        y2: i32,
        #[serde(default)]
        duration_ms: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatMessage {
    pub id: String,
    pub peer_node_id: String,
    pub peer_name: String,
    pub text: String,
    pub ts_ms: u64,
    pub outgoing: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PhoneControlStatus {
    pub ring_mode: String,
    pub media_volume: u8,
    pub ring_volume: u8,
    pub dnd: bool,
    pub brightness: u8,
    pub flashlight: bool,
    #[serde(default)]
    pub can_control_flashlight: bool,
    #[serde(default)]
    pub accessibility_enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PhoneAppEntry {
    pub package: String,
    pub label: String,
    #[serde(default)]
    pub icon: String,
}

fn default_ring_secs() -> u32 {
    3
}

fn app_allowlist_path() -> PathBuf {
    koyuki_core::KoyukiPaths::detect()
        .map(|p| p.root.join("bridge-apps.json"))
        .unwrap_or_else(|_| PathBuf::from("bridge-apps.json"))
}

pub fn load_app_allowlist() -> HashMap<String, Vec<String>> {
    if let Ok(bytes) = std::fs::read(app_allowlist_path())
        && let Ok(map) = serde_json::from_slice::<HashMap<String, Vec<String>>>(&bytes)
    {
        return map;
    }
    let mut defaults = HashMap::new();
    #[cfg(target_os = "windows")]
    {
        defaults.insert("notepad".into(), vec!["notepad.exe".into()]);
        defaults.insert("explorer".into(), vec!["explorer.exe".into()]);
        defaults.insert("terminal".into(), vec!["wt.exe".into()]);
    }
    #[cfg(target_os = "linux")]
    {
        defaults.insert("terminal".into(), vec!["kitty".into()]);
        defaults.insert("files".into(), vec!["thunar".into()]);
        defaults.insert("browser".into(), vec!["xdg-open".into(), "https://github.com".into()]);
    }
    defaults
}

pub fn resolve_launch_cmd<'a>(
    allowlist: &'a HashMap<String, Vec<String>>,
    alias: &str,
) -> Result<&'a [String]> {
    let key = alias.trim().to_ascii_lowercase();
    let entry = allowlist
        .get(&key)
        .or_else(|| allowlist.get(alias.trim()))
        .ok_or_else(|| anyhow!("app alias '{alias}' is not in bridge-apps.json allowlist"))?;
    if entry.is_empty() || entry[0].trim().is_empty() {
        return Err(anyhow!("allowlist entry for '{alias}' is empty"));
    }
    Ok(entry.as_slice())
}

pub fn launch_app_local(alias: &str) -> Result<()> {
    let allowlist = load_app_allowlist();
    let cmd = resolve_launch_cmd(&allowlist, alias)?;
    std::process::Command::new(&cmd[0])
        .args(&cmd[1..])
        .spawn()
        .map_err(|err| anyhow!("failed to launch '{}': {err}", cmd[0]))?;
    Ok(())
}

/// Allow only `http://` and `https://` URLs with no whitespace or control characters.
pub fn validate_http_url(url: &str) -> Result<&str> {
    let trimmed = url.trim();
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err(anyhow!("only http:// and https:// URLs are allowed (got '{trimmed}')"));
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(anyhow!("URL contains invalid whitespace or control characters"));
    }
    Ok(trimmed)
}

/// Open a validated HTTP/HTTPS URL in the local default browser without invoking a shell interpreter.
pub fn open_url_local(url: &str) -> Result<()> {
    let safe = validate_http_url(url)?;

    #[cfg(target_os = "windows")]
    let mut child = std::process::Command::new("rundll32.exe")
        .args(["url.dll,FileProtocolHandler", safe])
        .spawn()?;

    #[cfg(target_os = "linux")]
    let mut child = std::process::Command::new("xdg-open").arg(safe).spawn()?;

    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    return Err(anyhow!("open_url unsupported on this OS"));

    #[cfg(any(target_os = "windows", target_os = "linux"))]
    {
        // `xdg-open` can stay around as long as the browser it started, so only wait for an early failure.
        for _ in 0..30 {
            if let Some(status) = child.try_wait()? {
                if !status.success() {
                    return Err(anyhow!("browser launch exited with {status}"));
                }
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        std::thread::spawn(move || child.wait());
        Ok(())
    }
}

/// Show a best-effort local desktop notification (respects `enable_notify` setting).
pub fn notify_local(title: &str, body: &str) {
    if cfg!(test) || !crate::config::load_settings().enable_notify {
        return;
    }
    let t = title.chars().take(120).collect::<String>();
    let b = body.chars().take(300).collect::<String>();

    #[cfg(target_os = "linux")]
    {
        if let Err(err) = std::process::Command::new("notify-send")
            .args(["--app-name=Koyuki", "--", &t, &b])
            .status()
        {
            warn!("notify-send unavailable: {err}");
        }
    }

    #[cfg(target_os = "windows")]
    {
        if let Err(err) = show_windows_toast(&t, &b) {
            warn!("Windows toast notification unavailable: {err:#}");
        }
    }
}

#[cfg(target_os = "windows")]
const KOYUKI_TOAST_AUMID: &str = "Koyuki.Bridge";

#[cfg(target_os = "windows")]
const KOYUKI_TOAST_ICON_PNG: &[u8] = include_bytes!("../desktop/src-tauri/icons/icon.png");

#[cfg(target_os = "windows")]
fn ensure_windows_toast_aumid() {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::sync::Once;
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
        RegCreateKeyExW, RegSetValueExW,
    };

    static INIT: Once = Once::new();
    INIT.call_once(|| {
        let icon_path = koyuki_core::KoyukiPaths::detect()
            .map(|p| p.root.join("koyuki-bridge-icon.png"))
            .ok();
        if let Some(ref path) = icon_path {
            let needs_write = std::fs::metadata(path)
                .map(|m| m.len() != KOYUKI_TOAST_ICON_PNG.len() as u64)
                .unwrap_or(true);
            if needs_write {
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let _ = std::fs::write(path, KOYUKI_TOAST_ICON_PNG);
            }
        }

        let wide = |s: &str| -> Vec<u16> {
            OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
        };
        let subkey = wide(&format!("Software\\Classes\\AppUserModelId\\{KOYUKI_TOAST_AUMID}"));
        let mut hkey: HKEY = std::ptr::null_mut();
        let status = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                0,
                std::ptr::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                std::ptr::null(),
                &mut hkey,
                std::ptr::null_mut(),
            )
        };
        if status != 0 {
            return;
        }

        let set_sz = |name: &str, val: &str| {
            let k = wide(name);
            let v = wide(val);
            unsafe {
                RegSetValueExW(
                    hkey,
                    k.as_ptr(),
                    0,
                    REG_SZ,
                    v.as_ptr() as *const u8,
                    (v.len() * std::mem::size_of::<u16>()) as u32,
                );
            }
        };

        set_sz("DisplayName", "Koyuki Bridge");
        set_sz("IconBackgroundColor", "FF22303F");
        if let Some(ref path) = icon_path
            && let Some(s) = path.to_str()
        {
            set_sz("IconUri", s);
        }
        unsafe {
            RegCloseKey(hkey);
        }
    });
}

#[cfg(target_os = "windows")]
fn show_windows_toast(title: &str, body: &str) -> Result<()> {
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
    use windows::core::HSTRING;

    ensure_windows_toast_aumid();

    let xml_esc = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\'', "&apos;")
    };
    let payload = format!(
        "<toast><visual><binding template=\"ToastGeneric\"><text>{}</text><text>{}</text></binding></visual></toast>",
        xml_esc(title),
        xml_esc(body)
    );
    let doc = XmlDocument::new()?;
    doc.LoadXml(&HSTRING::from(payload))?;
    let toast = ToastNotification::CreateToastNotification(&doc)?;
    let app_id = HSTRING::from(KOYUKI_TOAST_AUMID);
    let notifier = ToastNotificationManager::CreateToastNotifierWithId(&app_id)?;
    notifier.Show(&toast)?;
    Ok(())
}

/// Play a local alert sound to locate the device; can be stopped early via [`ring_stop_local`].
pub fn ring_local(seconds: u32) {
    if cfg!(test) {
        return;
    }
    let secs = seconds.clamp(1, 60);
    let ring_id = RING_GEN.fetch_add(1, Ordering::SeqCst) + 1;

    #[cfg(target_os = "windows")]
    {
        unsafe extern "system" {
            fn Beep(dwFreq: u32, dwDuration: u32) -> i32;
        }
        std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(secs as u64);
            while std::time::Instant::now() < deadline && RING_GEN.load(Ordering::SeqCst) == ring_id
            {
                unsafe {
                    Beep(880, 300);
                }
                for _ in 0..7 {
                    if RING_GEN.load(Ordering::SeqCst) != ring_id {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        });
    }

    #[cfg(target_os = "linux")]
    {
        notify_local("Koyuki Ring", &format!("Ringing device ({secs}s)"));
        std::thread::spawn(move || {
            let sound = [
                "/usr/share/sounds/freedesktop/stereo/alarm-clock-elapsed.oga",
                "/usr/share/sounds/freedesktop/stereo/bell.oga",
                "/usr/share/sounds/freedesktop/stereo/complete.oga",
                "/usr/share/sounds/freedesktop/stereo/message-new-instant.oga",
            ]
            .into_iter()
            .find(|p| std::path::Path::new(p).exists());

            let deadline = std::time::Instant::now() + Duration::from_secs(secs as u64);
            while std::time::Instant::now() < deadline && RING_GEN.load(Ordering::SeqCst) == ring_id
            {
                let mut child = if let Some(path) = sound {
                    std::process::Command::new("paplay")
                        .arg(path)
                        .spawn()
                        .or_else(|_| std::process::Command::new("pw-play").arg(path).spawn())
                        .or_else(|_| {
                            std::process::Command::new("canberra-gtk-play")
                                .args(["-i", "alarm-clock-elapsed"])
                                .spawn()
                        })
                } else {
                    std::process::Command::new("canberra-gtk-play")
                        .args(["-i", "alarm-clock-elapsed"])
                        .spawn()
                };

                match child.as_mut() {
                    Ok(proc) => loop {
                        if RING_GEN.load(Ordering::SeqCst) != ring_id {
                            let _ = proc.kill();
                            let _ = proc.wait();
                            return;
                        }
                        if matches!(proc.try_wait(), Ok(Some(_)) | Err(_)) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    },
                    Err(err) => {
                        warn!("no audio player available for ring (tried paplay/pw-play/canberra-gtk-play): {err}");
                        return;
                    }
                }

                for _ in 0..4 {
                    if RING_GEN.load(Ordering::SeqCst) != ring_id {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        });
    }
}

/// Stop an active local ring alert immediately.
pub fn ring_stop_local() {
    RING_GEN.fetch_add(1, Ordering::SeqCst);
}

/// Handle an incoming `koyuki.app` command.
pub async fn handle_app_message(
    client: &IpcClient,
    from_node_id: &str,
    from_name: &str,
    raw: &[u8],
) -> Result<()> {
    let cmd: AppCommand = serde_json::from_slice(raw)?;
    match cmd {
        AppCommand::OpenUrl { url } => {
            let safe = validate_http_url(&url)?;
            info!(
                from = %from_name,
                node_id = %from_node_id,
                url = %safe,
                "opening handed-off URL"
            );
            let safe = safe.to_string();
            let for_log = safe.clone();
            tokio::task::spawn_blocking(move || open_url_local(&safe)).await??;
            crate::timeline::record_event(
                "url",
                "in",
                from_node_id,
                from_name,
                for_log,
                format!("Link opened from {from_name}"),
                None,
                None,
            );
        }
        AppCommand::Notify { title, body } => {
            info!(
                from = %from_name,
                node_id = %from_node_id,
                "showing desktop notification"
            );
            notify_local(&title, &body);
        }
        AppCommand::NotifMirror {
            app,
            title,
            body,
            key,
            package,
            category,
            can_reply,
            ts_ms,
        } => {
            info!(
                from = %from_name,
                node_id = %from_node_id,
                app = %app,
                "mirroring notification"
            );
            let ts = if ts_ms == 0 {
                crate::clip::now_ms()
            } else {
                ts_ms
            };
            let entry_key = key.unwrap_or_else(|| format!("legacy-{ts}"));
            crate::notif::record_notif(crate::notif::MirroredNotif {
                key: entry_key,
                app: app.clone(),
                package: package.unwrap_or_default(),
                title: title.clone(),
                body: body.clone(),
                category: category.unwrap_or_default(),
                can_reply,
                ts_ms: ts,
                from_node_id: from_node_id.to_string(),
                from_name: from_name.to_string(),
            });
            notify_local(&format!("[{app}] {title}"), &body);
        }
        AppCommand::NotifRemoved { key } => {
            crate::notif::remove_notif(from_node_id, &key);
        }
        AppCommand::NotifReply { .. } | AppCommand::NotifDismiss { .. } => {
            return Err(anyhow!(
                "notification reply/dismiss is only handled on phone peers"
            ));
        }
        AppCommand::CallState {
            state,
            key,
            app,
            caller,
            can_decline,
        } => {
            let app_name = app.unwrap_or_else(|| "Telepon".into());
            info!(
                from = %from_name,
                node_id = %from_node_id,
                state = %state,
                app = %app_name,
                "received incoming call state"
            );
            match state.as_str() {
                "ringing" => {
                    let caller_name = caller.unwrap_or_else(|| "Penelepon".into());
                    crate::notif::upsert_call(crate::notif::ActiveCall {
                        key,
                        app: app_name.clone(),
                        caller: caller_name.clone(),
                        can_decline,
                        from_node_id: from_node_id.to_string(),
                        from_name: from_name.to_string(),
                        ts_ms: crate::clip::now_ms(),
                    });
                    notify_local(&app_name, &format!("{caller_name} menelepon"));
                }
                "ended" => {
                    crate::notif::remove_call(from_node_id, &key);
                }
                other => {
                    warn!("ignoring unknown call_state '{other}' from {from_name}");
                }
            }
        }
        AppCommand::CallAction { .. } => {
            return Err(anyhow!("call actions are only handled on phone peers"));
        }
        AppCommand::Launch { alias } => {
            info!(
                from = %from_name,
                node_id = %from_node_id,
                alias = %alias,
                "launching allowlisted app"
            );
            launch_app_local(&alias)?;
            crate::timeline::record_event(
                "app",
                "in",
                from_node_id,
                from_name,
                format!("Launched {alias}"),
                format!("Started by {from_name}"),
                None,
                None,
            );
        }
        AppCommand::ListApps {
            request_id,
            reply_channel,
        } => {
            let mut aliases: Vec<String> = load_app_allowlist().into_keys().collect();
            aliases.sort();
            let body = serde_json::to_vec(&aliases)?;
            let mut ws = client.open_stream(from_node_id, &reply_channel, &[]).await?;
            ws.send(WsMessage::Binary(body.into())).await?;
            let _ = ws.close(None).await;
            info!(to = %from_name, request_id = %request_id, count = aliases.len(), "listed apps");
        }
        AppCommand::PhoneApps { .. } => {
            return Err(anyhow!("phone_apps is only handled on phone peers"));
        }
        AppCommand::Ring { seconds, .. } => {
            info!(from = %from_name, node_id = %from_node_id, seconds = seconds, "ringing device");
            ring_local(seconds);
            crate::timeline::record_event(
                "ring",
                "in",
                from_node_id,
                from_name,
                format!("Rung by {from_name}"),
                format!("Ring alert ({seconds}s)"),
                None,
                None,
            );
        }
        AppCommand::RingStop => {
            info!(from = %from_name, node_id = %from_node_id, "stopping device ring");
            ring_stop_local();
        }
        AppCommand::PhoneControlStatus { .. }
        | AppCommand::PhoneControl { .. }
        | AppCommand::TypeOnPhone { .. }
        | AppCommand::PhoneMirrorStart { .. }
        | AppCommand::PhoneInput { .. } => {
            return Err(anyhow!("phone control commands are only handled on phone peers"));
        }
        AppCommand::DeckSync { pages_json } => {
            let _ = save_deck_pages_json(&pages_json);
            info!(from = %from_name, "saved synced deck pages");
        }
        AppCommand::ChatNote { id, text, ts_ms } => {
            let ts = if ts_ms == 0 { crate::clip::now_ms() } else { ts_ms };
            let clean = text.chars().take(2000).collect::<String>();
            if !clean.trim().is_empty() {
                record_chat_message(ChatMessage {
                    id,
                    peer_node_id: from_node_id.to_string(),
                    peer_name: from_name.to_string(),
                    text: clean.clone(),
                    ts_ms: ts,
                    outgoing: false,
                });
                crate::timeline::record_event(
                    "chat",
                    "in",
                    from_node_id,
                    from_name,
                    clean.clone(),
                    format!("From {from_name} · Chat"),
                    None,
                    None,
                );
                notify_local(&format!("Chat · {from_name}"), &clean);
            }
        }
    }
    Ok(())
}

/// Request allowlisted app aliases from `peer`.
pub async fn request_app_list(client: &IpcClient, peer_node_id: &str) -> Result<Vec<String>> {
    let request_id = new_app_request_id();
    let reply_channel = format!("{CHANNEL_APP}.{request_id}");
    let req = serde_json::to_vec(&AppCommand::ListApps {
        request_id,
        reply_channel: reply_channel.clone(),
    })?;
    let ac = client.clone();
    let ch = reply_channel.clone();
    let accept_task = tokio::spawn(async move { ac.accept_stream(&ch).await });
    tokio::time::sleep(Duration::from_millis(80)).await;
    client.send_message(peer_node_id, CHANNEL_APP, req).await?;

    let (_notice, mut ws) = tokio::time::timeout(Duration::from_secs(10), accept_task)
        .await
        .context("timed out waiting for app list")???;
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

/// Request launcher apps (with 96px PNG base64 icons) from a phone peer.
pub async fn request_phone_apps(client: &IpcClient, peer_node_id: &str) -> Result<Vec<PhoneAppEntry>> {
    let request_id = new_app_request_id();
    let reply_channel = format!("{CHANNEL_APP}.{request_id}");
    let req = serde_json::to_vec(&AppCommand::PhoneApps {
        request_id,
        reply_channel: reply_channel.clone(),
    })?;
    let ac = client.clone();
    let ch = reply_channel.clone();
    let accept_task = tokio::spawn(async move { ac.accept_stream(&ch).await });
    tokio::time::sleep(Duration::from_millis(80)).await;
    client.send_message(peer_node_id, CHANNEL_APP, req).await?;

    let (_notice, mut ws) = tokio::time::timeout(Duration::from_secs(20), accept_task)
        .await
        .context("timed out waiting for phone apps list")???;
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

/// Request live phone control state (ringer mode, volume, DND, flashlight, accessibility).
pub async fn request_phone_control_status(
    client: &IpcClient,
    peer_node_id: &str,
) -> Result<PhoneControlStatus> {
    let request_id = new_app_request_id();
    let reply_channel = format!("{CHANNEL_APP}.{request_id}");
    let req = serde_json::to_vec(&AppCommand::PhoneControlStatus {
        request_id,
        reply_channel: reply_channel.clone(),
    })?;
    let ac = client.clone();
    let ch = reply_channel.clone();
    let accept_task = tokio::spawn(async move { ac.accept_stream(&ch).await });
    tokio::time::sleep(Duration::from_millis(80)).await;
    client.send_message(peer_node_id, CHANNEL_APP, req).await?;

    let (_notice, mut ws) = tokio::time::timeout(Duration::from_secs(10), accept_task)
        .await
        .context("timed out waiting for phone control status")???;
    let mut buf = Vec::new();
    while let Some(frame) = ws.next().await {
        match frame? {
            WsMessage::Binary(b) => buf.extend_from_slice(&b),
            WsMessage::Close(_) => break,
            _ => {}
        }
    }
    if buf.is_empty() {
        return Ok(PhoneControlStatus::default());
    }
    Ok(serde_json::from_slice(&buf)?)
}

fn deck_pages_path() -> PathBuf {
    koyuki_core::KoyukiPaths::detect()
        .map(|p| p.root.join("bridge-deck.json"))
        .unwrap_or_else(|_| PathBuf::from("bridge-deck.json"))
}

pub fn default_deck_pages_json() -> String {
    serde_json::json!([
        {
            "id": "main",
            "name": "Main",
            "tiles": [
                { "id": "t-play", "label": "Play / pause", "sub": "Media key", "kind": "media", "value": "play_pause", "icon": "play_pause" },
                { "id": "t-prev", "label": "Previous", "sub": "Media key", "kind": "media", "value": "prev", "icon": "skip_previous" },
                { "id": "t-next", "label": "Next", "sub": "Media key", "kind": "media", "value": "next", "icon": "skip_next" },
                { "id": "t-vdown", "label": "Volume down", "sub": "-5%", "kind": "media", "value": "vol_down", "icon": "volume_down" },
                { "id": "t-vup", "label": "Volume up", "sub": "+5%", "kind": "media", "value": "vol_up", "icon": "volume_up" },
                { "id": "t-mute", "label": "Mute audio", "sub": "Speaker", "kind": "media", "value": "mute", "icon": "volume_off" },
                { "id": "t-desktop", "label": "Show desktop", "sub": "Win + D", "kind": "combo", "value": "super+d", "icon": "screenshot_monitor" },
                { "id": "t-switch", "label": "Switch window", "sub": "Alt + Tab", "kind": "combo", "value": "alt+tab", "icon": "apps" },
                { "id": "t-shot", "label": "Screenshot", "sub": "Win + Shift + S", "kind": "combo", "value": "super+shift+s", "icon": "photo_camera" },
                { "id": "t-lock", "label": "Lock PC", "sub": "Win + L", "kind": "lock", "value": "", "icon": "lock" }
            ]
        }
    ])
    .to_string()
}

pub fn load_deck_pages_json() -> String {
    std::fs::read_to_string(deck_pages_path())
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(default_deck_pages_json)
}

pub fn save_deck_pages_json(raw: &str) -> Result<()> {
    let _: serde_json::Value = serde_json::from_str(raw).context("invalid deck JSON")?;
    let path = deck_pages_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, raw)?;
    Ok(())
}

fn chat_store_path() -> PathBuf {
    koyuki_core::KoyukiPaths::detect()
        .map(|p| p.root.join("bridge-chat.json"))
        .unwrap_or_else(|_| PathBuf::from("bridge-chat.json"))
}

pub fn load_chat_messages(limit: usize) -> Vec<ChatMessage> {
    let mut items = std::fs::read_to_string(chat_store_path())
        .ok()
        .and_then(|s| serde_json::from_str::<Vec<ChatMessage>>(&s).ok())
        .unwrap_or_default();
    items.sort_by_key(|m| m.ts_ms);
    if items.len() > limit {
        items.split_off(items.len() - limit)
    } else {
        items
    }
}

pub fn record_chat_message(msg: ChatMessage) {
    let mut items = load_chat_messages(200);
    if items.iter().any(|m| m.id == msg.id) {
        return;
    }
    items.push(msg);
    if items.len() > 200 {
        items = items.split_off(items.len() - 200);
    }
    let path = chat_store_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(raw) = serde_json::to_string_pretty(&items) {
        let _ = std::fs::write(path, raw);
    }
}

pub fn clear_chat_messages() -> Result<()> {
    let path = chat_store_path();
    if path.exists() {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_http_url_allows_only_clean_http_links() {
        assert_eq!(
            validate_http_url("https://github.com/deriana/koyuki").unwrap(),
            "https://github.com/deriana/koyuki"
        );
        assert!(validate_http_url("http://127.0.0.1:7331").is_ok());
        assert!(validate_http_url("file:///etc/passwd").is_err());
        assert!(validate_http_url("javascript:alert(1)").is_err());
        assert!(validate_http_url("https://evil.com && calc").is_err());
    }

    #[test]
    fn resolve_launch_cmd_only_allows_listed_aliases() {
        let mut map = HashMap::new();
        map.insert("terminal".into(), vec!["kitty".into()]);
        assert_eq!(resolve_launch_cmd(&map, "Terminal").unwrap(), &["kitty"]);
        assert!(resolve_launch_cmd(&map, "rm").is_err());
    }
}
