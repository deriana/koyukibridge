//! Theme palette sync (`koyuki.theme`) from `koyukishell` (Hyprland).

use anyhow::{Result, anyhow};
use std::path::{Path, PathBuf};
use tracing::info;

pub const CHANNEL_THEME: &str = "koyuki.theme";
pub const MAX_THEME_BYTES: usize = 64 * 1024;

pub fn default_theme_path() -> PathBuf {
    koyuki_core::KoyukiPaths::detect()
        .map(|p| p.root.join("theme.json"))
        .unwrap_or_else(|_| PathBuf::from("theme.json"))
}

/// Validate that `raw` is bounded JSON and save it atomically to `dest`.
pub fn save_theme_json(dest: &Path, raw: &[u8]) -> Result<()> {
    if raw.is_empty() || raw.len() > MAX_THEME_BYTES {
        return Err(anyhow!(
            "theme payload size {} out of range (1..={MAX_THEME_BYTES})",
            raw.len()
        ));
    }
    let val: serde_json::Value = serde_json::from_slice(raw)?;
    if !val.is_object() {
        return Err(anyhow!("theme.json must be a JSON object"));
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = dest.with_extension("json.part");
    std::fs::write(&tmp, raw)?;
    std::fs::rename(&tmp, dest)?;
    Ok(())
}

pub fn handle_theme_message(from_node_id: &str, from_name: &str, raw: &[u8]) -> Result<()> {
    if !crate::config::load_settings().theme_sync {
        return Ok(());
    }
    let dest = default_theme_path();
    save_theme_json(&dest, raw)?;
    info!(
        from = %from_name,
        node_id = %from_node_id,
        path = %dest.display(),
        bytes = raw.len(),
        "synced theme.json"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_theme_validates_object_json() {
        let dest = std::env::temp_dir().join(format!("koyukibridge-theme-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&dest);
        assert!(save_theme_json(&dest, br#"["not-object"]"#).is_err());
        assert!(save_theme_json(&dest, b"").is_err());
        save_theme_json(&dest, br##"{"bg":"#16202b","accent":"#f3c9d2"}"##).unwrap();
        assert!(dest.exists());
        let _ = std::fs::remove_file(&dest);
    }
}
