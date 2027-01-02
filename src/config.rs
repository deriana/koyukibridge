//! Persistent `bridge.toml` configuration and runtime toggles.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct BridgeSettings {
    pub drop_dir: PathBuf,
    pub backup_dir: PathBuf,
    pub enable_clipboard: bool,
    pub enable_clipboard_images: bool,
    pub auto_otp: bool,
    pub enable_notify: bool,
    pub enable_remote_input: bool,
    pub enable_screen_share: bool,
    pub auto_backup_lan: bool,
    pub auto_backup_peer: Option<String>,
    pub theme_sync: bool,
    pub scrcpy_dir: Option<PathBuf>,
    /// Optional custom display name for this PC/laptop (reported to paired peers).
    pub device_name: Option<String>,
    /// Optional form-factor override for device preview (`"laptop"` or `"desktop"`).
    pub device_kind: Option<String>,
    /// Custom display nicknames for paired peers, keyed by `node_id`.
    #[serde(default)]
    pub peer_aliases: HashMap<String, String>,
    /// Learned Wake-on-LAN MAC addresses for paired peers, keyed by `node_id`.
    #[serde(default)]
    pub peer_wol_macs: HashMap<String, Vec<String>>,
}

impl Default for BridgeSettings {
    fn default() -> Self {
        Self {
            drop_dir: crate::fs::default_drop_dir(),
            backup_dir: crate::photo::default_backup_dir(),
            enable_clipboard: true,
            enable_clipboard_images: true,
            auto_otp: true,
            enable_notify: true,
            enable_remote_input: true,
            enable_screen_share: false,
            auto_backup_lan: false,
            auto_backup_peer: None,
            theme_sync: true,
            scrcpy_dir: None,
            device_name: None,
            device_kind: None,
            peer_aliases: HashMap::new(),
            peer_wol_macs: HashMap::new(),
        }
    }
}

pub fn default_config_path() -> PathBuf {
    koyuki_core::KoyukiPaths::detect()
        .map(|p| p.root.join("bridge.toml"))
        .unwrap_or_else(|_| PathBuf::from("bridge.toml"))
}

pub fn load_settings_from(path: &Path) -> BridgeSettings {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|txt| toml::from_str::<BridgeSettings>(&txt).ok())
        .unwrap_or_default()
}

/// Change `bridge.toml`. A file that can't be read stays as it is, so one typo never costs the
/// user all the other settings.
pub fn update_settings(
    path: &Path,
    change: impl FnOnce(&mut BridgeSettings) -> Result<()>,
) -> Result<BridgeSettings> {
    crate::store::with_lock(path, || {
        let mut settings = if path.exists() {
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("failed to read {}", path.display()))?;
            toml::from_str(&text)
                .with_context(|| format!("fix or delete {} first", path.display()))?
        } else {
            BridgeSettings::default()
        };
        change(&mut settings)?;
        save_settings_to(path, &settings)?;
        Ok(settings)
    })
}

pub fn load_settings() -> BridgeSettings {
    load_settings_from(&default_config_path())
}

pub fn save_settings_to(path: &Path, settings: &BridgeSettings) -> Result<()> {
    crate::store::write_atomic(path, toml::to_string_pretty(settings)?.as_bytes())
}

/// Persist learned WoL MAC addresses for `node_id` in `bridge.toml` when changed.
pub fn record_peer_wol_macs(node_id: &str, macs: &[String]) {
    if cfg!(test) || node_id.trim().is_empty() || macs.is_empty() {
        return;
    }
    let mut clean: Vec<String> = Vec::new();
    for m in macs {
        let norm = m.trim().replace('-', ":").to_ascii_uppercase();
        if crate::sys::build_wol_packet(&norm).is_ok() && !clean.contains(&norm) {
            clean.push(norm);
        }
    }
    if clean.is_empty() {
        return;
    }
    let path = default_config_path();
    if load_settings_from(&path).peer_wol_macs.get(node_id) == Some(&clean) {
        return;
    }
    let saved = update_settings(&path, |settings| {
        settings.peer_wol_macs.insert(node_id.to_string(), clean);
        Ok(())
    });
    if let Err(err) = saved {
        tracing::warn!("Wake-on-LAN address not saved: {err:#}");
    }
}

pub fn apply_setting_kv(settings: &mut BridgeSettings, key: &str, value: &str) -> Result<()> {
    let parse_bool = |v: &str| -> Result<bool> {
        match v.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "on" | "yes" => Ok(true),
            "false" | "0" | "off" | "no" => Ok(false),
            _ => Err(anyhow::anyhow!("invalid boolean '{v}' (expected true/false)")),
        }
    };
    match key.trim() {
        "drop_dir" => settings.drop_dir = PathBuf::from(value.trim()),
        "backup_dir" => settings.backup_dir = PathBuf::from(value.trim()),
        "enable_clipboard" => settings.enable_clipboard = parse_bool(value)?,
        "enable_clipboard_images" => settings.enable_clipboard_images = parse_bool(value)?,
        "auto_otp" => settings.auto_otp = parse_bool(value)?,
        "enable_notify" => settings.enable_notify = parse_bool(value)?,
        "enable_remote_input" => settings.enable_remote_input = parse_bool(value)?,
        "enable_screen_share" => settings.enable_screen_share = parse_bool(value)?,
        "auto_backup_lan" => settings.auto_backup_lan = parse_bool(value)?,
        "auto_backup_peer" => {
            let v = value.trim();
            settings.auto_backup_peer = if v.is_empty() || v == "none" {
                None
            } else {
                Some(v.to_string())
            };
        }
        "theme_sync" => settings.theme_sync = parse_bool(value)?,
        "scrcpy_dir" => {
            let v = value.trim();
            settings.scrcpy_dir = if v.is_empty() || v == "none" {
                None
            } else {
                Some(PathBuf::from(v))
            };
        }
        "device_name" => {
            let clean: String = value.trim().chars().take(64).collect();
            settings.device_name = if clean.is_empty() { None } else { Some(clean) };
        }
        "device_kind" => {
            let v = value.trim().to_ascii_lowercase();
            settings.device_kind = match v.as_str() {
                "" | "auto" | "none" => None,
                "laptop" | "desktop" => Some(v),
                other => {
                    return Err(anyhow::anyhow!(
                        "invalid device_kind '{other}' (expected auto, laptop, or desktop)"
                    ));
                }
            };
        }
        other if other.starts_with("peer_alias:") => {
            let node_id = other.trim_start_matches("peer_alias:").trim();
            if node_id.is_empty() {
                return Err(anyhow::anyhow!("peer_alias key requires a node_id"));
            }
            let clean: String = value.trim().chars().take(64).collect();
            if clean.is_empty() {
                settings.peer_aliases.remove(node_id);
            } else {
                settings.peer_aliases.insert(node_id.to_string(), clean);
            }
        }
        other => return Err(anyhow::anyhow!("unknown config key '{other}'")),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_roundtrip_and_kv_toggle() {
        let path = std::env::temp_dir().join(format!("koyukibridge-cfg-{}.toml", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut s = BridgeSettings::default();
        apply_setting_kv(&mut s, "auto_otp", "false").unwrap();
        apply_setting_kv(&mut s, "auto_backup_peer", "pc-win").unwrap();
        apply_setting_kv(&mut s, "device_name", "My Gaming PC").unwrap();
        apply_setting_kv(&mut s, "peer_alias:node123", "My Phone").unwrap();
        assert!(!s.auto_otp);
        assert_eq!(s.auto_backup_peer.as_deref(), Some("pc-win"));
        assert_eq!(s.device_name.as_deref(), Some("My Gaming PC"));
        assert_eq!(s.peer_aliases.get("node123").map(String::as_str), Some("My Phone"));
        assert!(apply_setting_kv(&mut s, "unknown_key", "1").is_err());

        save_settings_to(&path, &s).unwrap();
        let loaded = load_settings_from(&path);
        assert!(!loaded.auto_otp);
        assert_eq!(loaded.auto_backup_peer.as_deref(), Some("pc-win"));
        assert_eq!(loaded.device_name.as_deref(), Some("My Gaming PC"));
        assert_eq!(loaded.peer_aliases.get("node123").map(String::as_str), Some("My Phone"));
        let _ = std::fs::remove_file(&path);
    }
}
