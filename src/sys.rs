//! System stats, Wake-on-LAN, and allowlisted power actions over `koyuki.sys`.

use anyhow::{Context, Result, anyhow};
use futures_util::{SinkExt, StreamExt};
use koyuki_ipc::IpcClient;
use serde::{Deserialize, Serialize};
use std::net::UdpSocket;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tracing::{info, warn};

pub const CHANNEL_SYS: &str = "koyuki.sys";

fn default_sys_channel() -> String {
    CHANNEL_SYS.to_string()
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PowerAction {
    Lock,
    Unlock,
    Sleep,
    Hibernate,
    ScreenOff,
    Reboot,
    Shutdown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WolTarget {
    pub mac: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub broadcast: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SysCommand {
    StatsRequest {
        request_id: String,
        #[serde(default = "default_sys_channel")]
        reply_channel: String,
    },
    WakeOnLan {
        mac: String,
        #[serde(default)]
        broadcast: Option<String>,
    },
    Power {
        action: PowerAction,
    },
    CapsRequest {
        request_id: String,
        #[serde(default = "default_sys_channel")]
        reply_channel: String,
    },
    WallpaperRequest {
        request_id: String,
        #[serde(default = "default_sys_channel")]
        reply_channel: String,
        #[serde(default = "default_wallpaper_dim")]
        max_dim: u32,
    },
}

fn default_wallpaper_dim() -> u32 {
    480
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BridgeCaps {
    pub version: String,
    pub os: String,
    pub can_unlock: bool,
    pub features: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wol_targets: Vec<WolTarget>,
}

/// PowerShell without the console window that flashes up when a desktop app starts it.
#[cfg(target_os = "windows")]
pub(crate) fn powershell() -> std::process::Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = std::process::Command::new("powershell");
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

/// Detect local active physical network adapter MAC addresses for Wake-on-LAN.
pub fn detect_wol_targets() -> Vec<WolTarget> {
    if cfg!(test) {
        return Vec::new();
    }
    static CACHED: std::sync::OnceLock<Vec<WolTarget>> = std::sync::OnceLock::new();
    CACHED
        .get_or_init(|| {
            let mut out = Vec::new();
            #[cfg(target_os = "windows")]
            {
                let script = "Get-NetAdapter -Physical -ErrorAction SilentlyContinue | \
                    Where-Object { $_.MacAddress -and $_.MacAddress -ne '00-00-00-00-00-00' } | \
                    ForEach-Object { $_.MacAddress }";
                if let Ok(res) = powershell()
                    .args(["-NoProfile", "-NonInteractive", "-Command", script])
                    .output()
                    && res.status.success()
                {
                    let txt = String::from_utf8_lossy(&res.stdout);
                    for line in txt.lines() {
                        let mac = line.trim().replace('-', ":").to_ascii_uppercase();
                        if build_wol_packet(&mac).is_ok() && !out.iter().any(|t: &WolTarget| t.mac == mac) {
                            out.push(WolTarget {
                                mac,
                                broadcast: Some("255.255.255.255".into()),
                            });
                        }
                    }
                }
            }
            #[cfg(target_os = "linux")]
            {
                if let Ok(rd) = std::fs::read_dir("/sys/class/net") {
                    for entry in rd.flatten() {
                        let name = entry.file_name().to_string_lossy().to_string();
                        if name == "lo" || name.starts_with("docker") || name.starts_with("br-") || name.starts_with("veth") || name.starts_with("virbr") {
                            continue;
                        }
                        if let Ok(raw) = std::fs::read_to_string(entry.path().join("address")) {
                            let mac = raw.trim().to_ascii_uppercase();
                            if mac != "00:00:00:00:00:00"
                                && build_wol_packet(&mac).is_ok()
                                && !out.iter().any(|t: &WolTarget| t.mac == mac)
                            {
                                out.push(WolTarget {
                                    mac,
                                    broadcast: Some("255.255.255.255".into()),
                                });
                            }
                        }
                    }
                }
            }
            out
        })
        .clone()
}

pub fn detect_device_kind() -> String {
    if let Some(override_kind) = crate::config::load_settings().device_kind {
        return override_kind;
    }
    static DETECTED: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    DETECTED
        .get_or_init(|| {
            #[cfg(target_os = "linux")]
            {
                let has_bat = std::fs::read_dir("/sys/class/power_supply")
                    .ok()
                    .map(|mut rd| {
                        rd.any(|e| {
                            e.ok()
                                .and_then(|x| x.file_name().into_string().ok())
                                .is_some_and(|n| n.starts_with("BAT"))
                        })
                    })
                    .unwrap_or(false);
                if has_bat { "laptop".into() } else { "desktop".into() }
            }
            #[cfg(target_os = "windows")]
            {
                let out = powershell()
                    .args([
                        "-NoProfile",
                        "-NonInteractive",
                        "-Command",
                        "(Get-CimInstance Win32_Battery -ErrorAction SilentlyContinue | Measure-Object).Count",
                    ])
                    .output()
                    .ok();
                let count: u32 = out
                    .and_then(|o| String::from_utf8(o.stdout).ok())
                    .and_then(|s| s.trim().parse().ok())
                    .unwrap_or(0);
                if count > 0 { "laptop".into() } else { "desktop".into() }
            }
            #[cfg(not(any(target_os = "linux", target_os = "windows")))]
            {
                "desktop".into()
            }
        })
        .clone()
}

pub fn local_caps() -> BridgeCaps {
    let mut features = vec![
        "clip",
        "clip_image",
        "clip_history",
        "drop_resume",
        "fs_explorer",
        "photo_explorer",
        "photo_backup",
        "photo_thumb",
        "remote_shot",
        "remote_peek_delta",
        "remote_media",
        "volume",
        "now_playing",
        "remote_input",
        "wallpaper",
        "power_lock",
        "power_sleep",
        "power_hibernate",
        "power_screen_off",
        "power_reboot",
        "power_shutdown",
        "wol",
        "device_chat",
        "app_launch",
        "app_notify",
        "app_ring",
        "ring_stop",
        "ssh_tunnel",
        "theme_sync",
    ];
    let can_unlock = cfg!(target_os = "linux");
    if can_unlock {
        features.push("unlock");
    }
    if crate::config::load_settings().enable_screen_share
        && crate::screen::is_capture_tool_available()
    {
        features.push("remote_screen");
    }
    BridgeCaps {
        version: env!("CARGO_PKG_VERSION").to_string(),
        os: std::env::consts::OS.to_string(),
        can_unlock,
        features: features.into_iter().map(String::from).collect(),
        device_kind: Some(detect_device_kind()),
        wol_targets: detect_wol_targets(),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SysStats {
    pub os: String,
    pub hostname: String,
    pub cpu_info: String,
    pub ram_used_mb: u64,
    pub ram_total_mb: u64,
    pub disk_free_gb: u64,
    pub disk_total_gb: u64,
    pub battery_percent: Option<u8>,
    pub gpu: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_kind: Option<String>,
}

static SYS_SEQ: AtomicU64 = AtomicU64::new(1);

fn new_request_id() -> String {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let seq = SYS_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("sys-{}-{ms}-{seq}", std::process::id())
}

pub fn reply_channel_for(request_id: &str) -> String {
    format!("{CHANNEL_SYS}.{request_id}")
}

/// Build a 102-byte Wake-on-LAN magic packet from `AA:BB:CC:DD:EE:FF` or `AA-BB-CC-DD-EE-FF`.
pub fn build_wol_packet(mac: &str) -> Result<[u8; 102]> {
    let parts: Vec<&str> = mac.split([':', '-']).collect();
    if parts.len() != 6 {
        return Err(anyhow!("invalid MAC address '{mac}' (expected 6 hex octets)"));
    }
    let mut addr = [0u8; 6];
    for (i, part) in parts.iter().enumerate() {
        if part.len() != 2 {
            return Err(anyhow!("invalid MAC octet '{part}' in '{mac}'"));
        }
        addr[i] = u8::from_str_radix(part, 16)
            .with_context(|| format!("invalid hex octet '{part}' in '{mac}'"))?;
    }
    let mut pkt = [0xFFu8; 102];
    for i in 0..16 {
        let start = 6 + i * 6;
        pkt[start..start + 6].copy_from_slice(&addr);
    }
    Ok(pkt)
}

/// Broadcast a Wake-on-LAN magic packet over UDP ports 9 and 7.
pub fn send_wol(mac: &str, broadcast: Option<&str>) -> Result<()> {
    let pkt = build_wol_packet(mac)?;
    let target = broadcast.unwrap_or("255.255.255.255");
    let sock = UdpSocket::bind("0.0.0.0:0")?;
    sock.set_broadcast(true)?;
    let mut sent = 0usize;
    let mut last_err = None;
    for port in [9u16, 7u16] {
        match sock.send_to(&pkt, (target, port)) {
            Ok(_) => sent += 1,
            Err(e) => last_err = Some(e),
        }
        if target != "255.255.255.255" {
            let _ = sock.send_to(&pkt, ("255.255.255.255", port));
        }
    }
    if sent == 0 {
        return Err(anyhow!(
            "failed to send WoL packet to {target}: {:?}",
            last_err
        ));
    }
    info!(mac = %mac, broadcast = %target, "sent Wake-on-LAN magic packet");
    Ok(())
}

#[cfg(target_os = "windows")]
fn windows_turn_screen_off() -> Result<()> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        HWND_BROADCAST, PostMessageW, SC_MONITORPOWER, WM_SYSCOMMAND,
    };
    let ok = unsafe { PostMessageW(HWND_BROADCAST, WM_SYSCOMMAND, SC_MONITORPOWER as usize, 2) };
    if ok != 0 {
        Ok(())
    } else {
        Err(anyhow!("PostMessageW(SC_MONITORPOWER) failed"))
    }
}

#[cfg(target_os = "windows")]
fn windows_modern_standby() -> bool {
    use windows_sys::Win32::System::Power::{GetPwrCapabilities, SYSTEM_POWER_CAPABILITIES};
    let mut caps: SYSTEM_POWER_CAPABILITIES = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetPwrCapabilities(&mut caps) };
    ok && caps.AoAc && !caps.SystemS3
}

#[cfg(target_os = "windows")]
fn windows_suspend(hibernate: bool) -> Result<()> {
    use windows_sys::Win32::System::Power::SetSuspendState;
    if !hibernate && windows_modern_standby() {
        return windows_turn_screen_off();
    }
    let ok = unsafe { SetSuspendState(hibernate, false, false) };
    if ok {
        Ok(())
    } else if !hibernate {
        warn!("SetSuspendState(sleep) returned false — falling back to display off");
        windows_turn_screen_off()
    } else {
        Err(anyhow!("Windows Hibernate failed (check if hibernation is enabled via powercfg /h on)"))
    }
}

/// Execute an allowlisted local power action.
pub fn execute_power_action(action: PowerAction) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        match action {
            PowerAction::Lock => {
                let status = std::process::Command::new("rundll32.exe")
                    .arg("user32.dll,LockWorkStation")
                    .creation_flags(CREATE_NO_WINDOW)
                    .status()?;
                if status.success() {
                    Ok(())
                } else {
                    Err(anyhow!("lock command exited with {status}"))
                }
            }
            PowerAction::Unlock => Err(anyhow!(
                "unlock action is not supported on Windows due to OS lock screen security"
            )),
            PowerAction::Sleep => windows_suspend(false),
            PowerAction::Hibernate => windows_suspend(true),
            PowerAction::ScreenOff => windows_turn_screen_off(),
            PowerAction::Reboot => {
                std::process::Command::new("shutdown.exe")
                    .args(["/r", "/t", "3"])
                    .creation_flags(CREATE_NO_WINDOW)
                    .spawn()?;
                Ok(())
            }
            PowerAction::Shutdown => {
                std::process::Command::new("shutdown.exe")
                    .args(["/s", "/t", "3"])
                    .creation_flags(CREATE_NO_WINDOW)
                    .spawn()?;
                Ok(())
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        if matches!(action, PowerAction::ScreenOff) {
            let ok = std::process::Command::new("hyprctl")
                .args(["dispatch", "dpms", "off"])
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
                || std::process::Command::new("xset")
                    .args(["dpms", "force", "off"])
                    .status()
                    .map(|s| s.success())
                    .unwrap_or(false);
            return if ok {
                Ok(())
            } else {
                Err(anyhow!("screen_off failed (requires hyprctl or xset)"))
            };
        }
        let (cmd, args): (&str, &[&str]) = match action {
            PowerAction::Lock => ("loginctl", &["lock-session"]),
            PowerAction::Unlock => ("loginctl", &["unlock-session"]),
            PowerAction::Sleep => ("systemctl", &["suspend"]),
            PowerAction::Hibernate => ("systemctl", &["hibernate"]),
            PowerAction::Reboot => ("systemctl", &["reboot"]),
            PowerAction::Shutdown => ("systemctl", &["poweroff"]),
            PowerAction::ScreenOff => unreachable!(),
        };
        let status = std::process::Command::new(cmd).args(args).status()?;
        if !status.success() {
            return Err(anyhow!("power command `{cmd}` exited with {status}"));
        }
        Ok(())
    }

    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    return Err(anyhow!("power action {action:?} unsupported on this OS"));
}

fn query_nvidia_gpu() -> Option<String> {
    let out = std::process::Command::new("nvidia-smi")
        .args([
            "--query-gpu=name,temperature.gpu,utilization.gpu",
            "--format=csv,noheader",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).lines().next()?.trim().to_string();
    if s.is_empty() { None } else { Some(s) }
}

fn resolve_hostname(env_computername: Option<&str>, env_hostname: Option<&str>, etc_hostname: Option<&str>) -> String {
    env_computername
        .or(env_hostname)
        .or(etc_hostname)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown")
        .to_string()
}

/// Collect a lightweight local system stats snapshot using built-in OS tools.
pub fn collect_stats() -> Result<SysStats> {
    let gpu = query_nvidia_gpu();
    let custom_name = crate::config::load_settings().device_name;
    let computername = std::env::var("COMPUTERNAME").ok();
    let env_host = std::env::var("HOSTNAME").ok();
    let etc_host = std::fs::read_to_string("/etc/hostname").ok();
    let hostname = custom_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            resolve_hostname(
                computername.as_deref(),
                env_host.as_deref(),
                etc_host.as_deref(),
            )
        });

    #[cfg(target_os = "linux")]
    {
        let meminfo = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
        let mut total_kb = 0u64;
        let mut avail_kb = 0u64;
        for line in meminfo.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                total_kb = rest.split_whitespace().next().and_then(|v| v.parse().ok()).unwrap_or(0);
            } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
                avail_kb = rest.split_whitespace().next().and_then(|v| v.parse().ok()).unwrap_or(0);
            }
        }
        let ram_total_mb = total_kb / 1024;
        let ram_used_mb = total_kb.saturating_sub(avail_kb) / 1024;

        let loadavg = std::fs::read_to_string("/proc/loadavg")
            .ok()
            .and_then(|s| s.split_whitespace().next().map(|v| format!("load {v}")))
            .unwrap_or_else(|| "unknown".into());

        let (disk_total_gb, disk_free_gb) = std::process::Command::new("df")
            .args(["-Pk", "/"])
            .output()
            .ok()
            .and_then(|out| {
                let txt = String::from_utf8_lossy(&out.stdout);
                let cols: Vec<&str> = txt.lines().nth(1)?.split_whitespace().collect();
                let total_kb: u64 = cols.get(1)?.parse().ok()?;
                let avail_kb: u64 = cols.get(3)?.parse().ok()?;
                Some((total_kb / 1_048_576, avail_kb / 1_048_576))
            })
            .unwrap_or((0, 0));

        let battery_percent = std::fs::read_dir("/sys/class/power_supply")
            .ok()
            .and_then(|mut entries| {
                entries.find_map(|e| {
                    let p = e.ok()?.path();
                    if p.file_name()?.to_string_lossy().starts_with("BAT") {
                        std::fs::read_to_string(p.join("capacity"))
                            .ok()?
                            .trim()
                            .parse::<u8>()
                            .ok()
                    } else {
                        None
                    }
                })
            });

        Ok(SysStats {
            os: "linux".into(),
            hostname,
            cpu_info: loadavg,
            ram_used_mb,
            ram_total_mb,
            disk_free_gb,
            disk_total_gb,
            battery_percent,
            gpu,
            device_kind: Some(detect_device_kind()),
        })
    }

    #[cfg(target_os = "windows")]
    {
        let script = "$os=Get-CimInstance Win32_OperatingSystem; \
            $cpu=(Get-CimInstance Win32_Processor | Measure-Object -Property LoadPercentage -Average).Average; \
            $d=Get-CimInstance Win32_LogicalDisk -Filter \"DeviceID='C:'\"; \
            $bat=(Get-CimInstance Win32_Battery -ErrorAction SilentlyContinue | Select-Object -First 1).EstimatedChargeRemaining; \
            @{cpu=[math]::Round($cpu); \
              ram_total_mb=[math]::Round($os.TotalVisibleMemorySize/1024); \
              ram_used_mb=[math]::Round(($os.TotalVisibleMemorySize-$os.FreePhysicalMemory)/1024); \
              disk_total_gb=[math]::Round($d.Size/1GB); \
              disk_free_gb=[math]::Round($d.FreeSpace/1GB); \
              battery=$bat} | ConvertTo-Json -Compress";
        let out = powershell()
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .output()
            .context("failed to collect Windows system stats")?;
        if !out.status.success() {
            return Err(anyhow!("PowerShell stats query exited with {}", out.status));
        }
        let v: serde_json::Value = serde_json::from_slice(&out.stdout)?;
        Ok(SysStats {
            os: "windows".into(),
            hostname,
            cpu_info: format!("{}%", v["cpu"].as_u64().unwrap_or(0)),
            ram_used_mb: v["ram_used_mb"].as_u64().unwrap_or(0),
            ram_total_mb: v["ram_total_mb"].as_u64().unwrap_or(0),
            disk_free_gb: v["disk_free_gb"].as_u64().unwrap_or(0),
            disk_total_gb: v["disk_total_gb"].as_u64().unwrap_or(0),
            battery_percent: v["battery"].as_u64().map(|b| b.min(100) as u8),
            gpu,
            device_kind: Some(detect_device_kind()),
        })
    }

    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        Ok(SysStats {
            os: std::env::consts::OS.into(),
            hostname,
            cpu_info: "unknown".into(),
            ram_used_mb: 0,
            ram_total_mb: 0,
            disk_free_gb: 0,
            disk_total_gb: 0,
            battery_percent: None,
            gpu,
            device_kind: Some(detect_device_kind()),
        })
    }
}

/// Capture the local desktop wallpaper as a lightweight JPEG thumbnail.
pub fn capture_wallpaper_jpeg(max_dim: u32) -> Result<Vec<u8>> {
    let dim = max_dim.clamp(120, 960);
    let path = find_local_wallpaper_path()
        .ok_or_else(|| anyhow!("no desktop wallpaper image found on this device"))?;
    let mut decoder = image::ImageReader::open(&path)
        .with_context(|| format!("could not open wallpaper {}", path.display()))?
        .with_guessed_format()?
        .into_decoder()?;
    let orientation = image::ImageDecoder::orientation(&mut decoder).ok();
    let mut img = image::DynamicImage::from_decoder(decoder)?.thumbnail(dim, dim);
    if let Some(o) = orientation {
        img.apply_orientation(o);
    }
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 78)
        .encode_image(&img.to_rgb8())?;
    Ok(jpeg)
}

fn find_local_wallpaper_path() -> Option<std::path::PathBuf> {
    #[cfg(target_os = "windows")]
    {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SPI_GETDESKWALLPAPER, SystemParametersInfoW,
        };
        let mut buf = [0u16; 512];
        let ok = unsafe {
            SystemParametersInfoW(
                SPI_GETDESKWALLPAPER,
                buf.len() as u32,
                buf.as_mut_ptr() as *mut _,
                0,
            )
        };
        if ok != 0 {
            let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            if len > 0 {
                let p = std::path::PathBuf::from(OsString::from_wide(&buf[..len]));
                if p.is_file() {
                    return Some(p);
                }
            }
        }
        if let Ok(appdata) = std::env::var("APPDATA") {
            let transcoded = std::path::PathBuf::from(appdata)
                .join("Microsoft")
                .join("Windows")
                .join("Themes")
                .join("TranscodedWallpaper");
            if transcoded.is_file() {
                return Some(transcoded);
            }
        }
        None
    }
    #[cfg(target_os = "linux")]
    {
        // Try swww (Hyprland/Wayland)
        if let Ok(out) = std::process::Command::new("swww").arg("query").output()
            && out.status.success()
        {
            let txt = String::from_utf8_lossy(&out.stdout);
            for line in txt.lines() {
                if let Some(idx) = line.find("image:") {
                    let candidate = std::path::PathBuf::from(line[idx + 6..].trim());
                    if candidate.is_file() {
                        return Some(candidate);
                    }
                }
            }
        }
        // Try hyprpaper active list
        if let Ok(out) = std::process::Command::new("hyprctl")
            .args(["hyprpaper", "listactive"])
            .output()
            && out.status.success()
        {
            let txt = String::from_utf8_lossy(&out.stdout);
            for line in txt.lines() {
                if let Some((_, rhs)) = line.split_once('=') {
                    let candidate = std::path::PathBuf::from(rhs.trim());
                    if candidate.is_file() {
                        return Some(candidate);
                    }
                }
            }
        }
        // Try GNOME gsettings
        if let Ok(out) = std::process::Command::new("gsettings")
            .args(["get", "org.gnome.desktop.background", "picture-uri-dark"])
            .output()
            .or_else(|_| {
                std::process::Command::new("gsettings")
                    .args(["get", "org.gnome.desktop.background", "picture-uri"])
                    .output()
            })
            && out.status.success()
        {
            let raw = String::from_utf8_lossy(&out.stdout)
                .trim()
                .trim_matches('\'')
                .to_string();
            let stripped = raw.strip_prefix("file://").unwrap_or(&raw);
            let candidate = std::path::PathBuf::from(stripped);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        None
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        None
    }
}

/// Handle an incoming `koyuki.sys` message.
pub async fn handle_sys_message(
    client: &IpcClient,
    from_node_id: &str,
    from_name: &str,
    raw: &[u8],
) -> Result<()> {
    let cmd: SysCommand = serde_json::from_slice(raw)?;
    match cmd {
        SysCommand::StatsRequest {
            request_id,
            reply_channel,
        } => {
            let stats = tokio::task::spawn_blocking(collect_stats).await??;
            let body = serde_json::to_vec(&stats)?;
            let mut ws = client.open_stream(from_node_id, &reply_channel, &[]).await?;
            ws.send(WsMessage::Binary(body.into())).await?;
            let _ = ws.close(None).await;
            info!(
                to = %from_name,
                node_id = %from_node_id,
                request_id = %request_id,
                "sent system stats"
            );
        }
        SysCommand::WakeOnLan { mac, broadcast } => {
            send_wol(&mac, broadcast.as_deref())?;
            info!(
                from = %from_name,
                node_id = %from_node_id,
                mac = %mac,
                "relayed Wake-on-LAN packet"
            );
        }
        SysCommand::Power { action } => {
            info!(
                from = %from_name,
                node_id = %from_node_id,
                action = ?action,
                "executing allowlisted power action"
            );
            if matches!(
                action,
                PowerAction::Sleep
                    | PowerAction::Hibernate
                    | PowerAction::Reboot
                    | PowerAction::Shutdown
            ) {
                // The connection goes down with the device, so let the answer out first.
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    match tokio::task::spawn_blocking(move || execute_power_action(action)).await {
                        Ok(Ok(())) => {}
                        Ok(Err(err)) => warn!("{action:?} failed: {err:#}"),
                        Err(err) => warn!("{action:?} task panicked: {err}"),
                    }
                });
            } else {
                tokio::task::spawn_blocking(move || execute_power_action(action)).await??;
            }
        }
        SysCommand::CapsRequest {
            request_id,
            reply_channel,
        } => {
            let body = serde_json::to_vec(&tokio::task::spawn_blocking(local_caps).await?)?;
            let mut ws = client.open_stream(from_node_id, &reply_channel, &[]).await?;
            ws.send(WsMessage::Binary(body.into())).await?;
            let _ = ws.close(None).await;
            info!(to = %from_name, request_id = %request_id, "sent bridge capabilities");
        }
        SysCommand::WallpaperRequest {
            request_id,
            reply_channel,
            max_dim,
        } => {
            let jpeg = tokio::task::spawn_blocking(move || capture_wallpaper_jpeg(max_dim)).await?;
            let mut ws = client.open_stream(from_node_id, &reply_channel, &[]).await?;
            if let Ok(bytes) = jpeg {
                ws.send(WsMessage::Binary(bytes.into())).await?;
            }
            let _ = ws.close(None).await;
            info!(to = %from_name, request_id = %request_id, "served wallpaper preview");
        }
    }
    Ok(())
}

/// Request a small JPEG thumbnail of the peer's current wallpaper.
pub async fn request_wallpaper(client: &IpcClient, peer: &str, max_dim: u32) -> Result<Vec<u8>> {
    let request_id = new_request_id();
    let reply_channel = reply_channel_for(&request_id);
    let req = serde_json::to_vec(&SysCommand::WallpaperRequest {
        request_id,
        reply_channel: reply_channel.clone(),
        max_dim,
    })?;
    let ac = client.clone();
    let ch = reply_channel.clone();
    let accept_task = crate::ipc::AbortOnDrop(tokio::spawn(async move { ac.accept_stream(&ch).await }));
    tokio::time::sleep(Duration::from_millis(80)).await;
    client.send_message(peer, CHANNEL_SYS, req).await?;

    let (_notice, mut ws) = tokio::time::timeout(Duration::from_secs(12), accept_task)
        .await
        .context("timed out waiting for wallpaper stream")???;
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

/// Request engine capabilities and version from an online peer.
pub async fn request_caps(client: &IpcClient, peer: &str) -> Result<BridgeCaps> {
    let request_id = new_request_id();
    let reply_channel = reply_channel_for(&request_id);
    let req = serde_json::to_vec(&SysCommand::CapsRequest {
        request_id,
        reply_channel: reply_channel.clone(),
    })?;
    let ac = client.clone();
    let ch = reply_channel.clone();
    let accept_task = crate::ipc::AbortOnDrop(tokio::spawn(async move { ac.accept_stream(&ch).await }));
    tokio::time::sleep(Duration::from_millis(80)).await;
    client.send_message(peer, CHANNEL_SYS, req).await?;

    let (_notice, mut ws) = tokio::time::timeout(Duration::from_secs(10), accept_task)
        .await
        .context("timed out waiting for caps stream")???;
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

/// Request live system stats from an online peer over a unique reply channel.
pub async fn request_sys_stats(client: &IpcClient, peer: &str) -> Result<SysStats> {
    let request_id = new_request_id();
    let reply_channel = reply_channel_for(&request_id);
    let req_bytes = serde_json::to_vec(&SysCommand::StatsRequest {
        request_id,
        reply_channel: reply_channel.clone(),
    })?;

    let accept_client = client.clone();
    let accept_channel = reply_channel.clone();
    let accept_task = crate::ipc::AbortOnDrop(tokio::spawn(async move { accept_client.accept_stream(&accept_channel).await }));
    tokio::time::sleep(Duration::from_millis(80)).await;
    client.send_message(peer, CHANNEL_SYS, req_bytes).await?;

    let (_notice, mut ws) = tokio::time::timeout(Duration::from_secs(15), accept_task)
        .await
        .context("timed out waiting for system stats stream")???;

    let mut buf = Vec::new();
    while let Some(frame) = ws.next().await {
        match frame? {
            WsMessage::Binary(bytes) => buf.extend_from_slice(&bytes),
            WsMessage::Close(_) => break,
            _ => {}
        }
    }
    Ok(serde_json::from_slice(&buf)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_wol_packet_formats_102_bytes_correctly() {
        let pkt = build_wol_packet("AA:BB:CC:DD:EE:FF").unwrap();
        assert_eq!(&pkt[..6], &[0xFF; 6]);
        for i in 0..16 {
            assert_eq!(
                &pkt[6 + i * 6..6 + (i + 1) * 6],
                &[0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]
            );
        }
        assert!(build_wol_packet("aa-bb-cc-dd-ee-ff").is_ok());
        assert!(build_wol_packet("bad-mac").is_err());
        assert!(build_wol_packet("ZZ:00:00:00:00:00").is_err());
    }

    #[test]
    fn sys_reply_channel_is_unique_and_valid_len() {
        let a = new_request_id();
        let b = new_request_id();
        assert_ne!(a, b);
        assert!(reply_channel_for(&a).len() <= 128);
    }

    #[test]
    fn resolve_hostname_falls_back_to_etc_hostname() {
        assert_eq!(
            resolve_hostname(None, None, Some("cachyos-x8664\n")),
            "cachyos-x8664"
        );
        assert_eq!(
            resolve_hostname(None, Some("my-host"), Some("other\n")),
            "my-host"
        );
        assert_eq!(
            resolve_hostname(Some("WIN-PC"), Some("linux"), Some("etc\n")),
            "WIN-PC"
        );
        assert_eq!(resolve_hostname(None, None, Some("   \n")), "unknown");
        assert_eq!(resolve_hostname(None, None, None), "unknown");
    }
}
