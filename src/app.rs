//! URL handoff and desktop notifications over `koyuki.app`.

use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use tracing::{info, warn};

pub const CHANNEL_APP: &str = "koyuki.app";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AppCommand {
    OpenUrl { url: String },
    Notify { title: String, body: String },
    Launch { alias: String },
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
    let status = std::process::Command::new("rundll32.exe")
        .args(["url.dll,FileProtocolHandler", safe])
        .status()?;

    #[cfg(target_os = "linux")]
    let status = std::process::Command::new("xdg-open").arg(safe).status()?;

    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    return Err(anyhow!("open_url unsupported on this OS"));

    #[cfg(any(target_os = "windows", target_os = "linux"))]
    {
        if !status.success() {
            return Err(anyhow!("browser launch exited with {status}"));
        }
        Ok(())
    }
}

/// Show a best-effort local desktop notification (never fails the daemon if unavailable).
pub fn notify_local(title: &str, body: &str) {
    let t = title.chars().take(120).collect::<String>();
    let b = body.chars().take(300).collect::<String>();

    #[cfg(target_os = "linux")]
    {
        if let Err(err) = std::process::Command::new("notify-send")
            .args(["--app-name=Koyuki", &t, &b])
            .status()
        {
            warn!("notify-send unavailable: {err}");
        }
    }

    #[cfg(target_os = "windows")]
    {
        let title_esc = t.replace('\'', "''");
        let body_esc = b.replace('\'', "''");
        let script = format!(
            "Add-Type -AssemblyName System.Windows.Forms,System.Drawing; \
             $n=New-Object System.Windows.Forms.NotifyIcon; \
             $n.Icon=[System.Drawing.SystemIcons]::Information; \
             $n.Visible=$true; \
             $n.ShowBalloonTip(4000,'{title_esc}','{body_esc}',[System.Windows.Forms.ToolTipIcon]::Info); \
             Start-Sleep -Seconds 5; $n.Dispose()"
        );
        if let Err(err) = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", &script])
            .spawn()
        {
            warn!("Windows notification unavailable: {err}");
        }
    }
}

/// Handle an incoming `koyuki.app` command.
pub fn handle_app_message(from_node_id: &str, from_name: &str, raw: &[u8]) -> Result<()> {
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
            open_url_local(safe)?;
        }
        AppCommand::Notify { title, body } => {
            info!(
                from = %from_name,
                node_id = %from_node_id,
                title = %title,
                "showing desktop notification"
            );
            notify_local(&title, &body);
        }
        AppCommand::Launch { alias } => {
            info!(
                from = %from_name,
                node_id = %from_node_id,
                alias = %alias,
                "launching allowlisted app"
            );
            launch_app_local(&alias)?;
        }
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
