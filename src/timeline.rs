//! Persistent cross-device activity timeline (`bridge-timeline.json`).

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

const MAX_TIMELINE_ENTRIES: usize = 300;
static TIMELINE_LOCK: Mutex<()> = Mutex::new(());
static TIMELINE_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TimelineEntry {
    pub id: String,
    /// `"file" | "folder" | "photo" | "chat" | "url" | "clipboard" | "power" | "ring" | "app"`
    pub kind: String,
    /// `"in" | "out"`
    pub direction: String,
    pub peer_node_id: String,
    pub peer_name: String,
    pub title: String,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub ts_ms: u64,
}

pub fn default_timeline_path() -> PathBuf {
    koyuki_core::KoyukiPaths::detect()
        .map(|p| p.root.join("bridge-timeline.json"))
        .unwrap_or_else(|_| PathBuf::from("bridge-timeline.json"))
}

pub fn format_bytes_human(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let kb = bytes as f64 / 1024.0;
    if kb < 1024.0 {
        return format!("{kb:.0} KB");
    }
    let mb = kb / 1024.0;
    if mb < 1024.0 {
        return format!("{mb:.1} MB");
    }
    format!("{:.2} GB", mb / 1024.0)
}

fn next_id(ts_ms: u64) -> String {
    let seq = TIMELINE_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("tl-{}-{ts_ms}-{seq}", std::process::id())
}

pub fn load_timeline_at(path: &Path, limit: usize) -> Vec<TimelineEntry> {
    let _guard = TIMELINE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    let mut entries = serde_json::from_slice::<Vec<TimelineEntry>>(&bytes).unwrap_or_default();
    entries.sort_by_key(|a| std::cmp::Reverse(a.ts_ms));
    if limit > 0 && entries.len() > limit {
        entries.truncate(limit);
    }
    entries
}

pub fn load_timeline(limit: usize) -> Vec<TimelineEntry> {
    load_timeline_at(&default_timeline_path(), limit)
}

pub fn record_entry_at(path: &Path, mut entry: TimelineEntry) {
    if entry.ts_ms == 0 {
        entry.ts_ms = crate::clip::now_ms();
    }
    if entry.id.is_empty() {
        entry.id = next_id(entry.ts_ms);
    }
    let _guard = TIMELINE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut entries = std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice::<Vec<TimelineEntry>>(&b).ok())
        .unwrap_or_default();
    entries.insert(0, entry);
    entries.sort_by_key(|a| std::cmp::Reverse(a.ts_ms));
    if entries.len() > MAX_TIMELINE_ENTRIES {
        entries.truncate(MAX_TIMELINE_ENTRIES);
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_vec_pretty(&entries) {
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, &json).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        } else {
            let _ = std::fs::write(path, &json);
        }
    }
}

/// Record a timeline event into the default `bridge-timeline.json` (no-op in unit tests).
#[allow(clippy::too_many_arguments)]
pub fn record_event(
    kind: &str,
    direction: &str,
    peer_node_id: &str,
    peer_name: &str,
    title: impl Into<String>,
    detail: impl Into<String>,
    bytes: Option<u64>,
    path: Option<String>,
) {
    if cfg!(test) {
        return;
    }
    let ts_ms = crate::clip::now_ms();
    record_entry_at(
        &default_timeline_path(),
        TimelineEntry {
            id: next_id(ts_ms),
            kind: kind.to_string(),
            direction: direction.to_string(),
            peer_node_id: peer_node_id.to_string(),
            peer_name: peer_name.to_string(),
            title: title.into().chars().take(200).collect(),
            detail: detail.into().chars().take(320).collect(),
            bytes,
            path,
            ts_ms,
        },
    );
}

pub fn clear_timeline_at(path: &Path) -> Result<()> {
    let _guard = TIMELINE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if path.exists() {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

pub fn clear_timeline() -> Result<()> {
    clear_timeline_at(&default_timeline_path())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_load_and_clear_timeline_roundtrip() {
        let dir = std::env::temp_dir().join(format!("koyuki-tl-test-{}", std::process::id()));
        let path = dir.join("timeline.json");
        let _ = std::fs::remove_dir_all(&dir);

        record_entry_at(
            &path,
            TimelineEntry {
                id: String::new(),
                kind: "file".into(),
                direction: "in".into(),
                peer_node_id: "n1".into(),
                peer_name: "infinix".into(),
                title: "photo.jpg".into(),
                detail: "Saved from infinix · 407 KB".into(),
                bytes: Some(416_768),
                path: Some("C:/Downloads/KoyukiDrop/photo.jpg".into()),
                ts_ms: 1000,
            },
        );
        record_entry_at(
            &path,
            TimelineEntry {
                id: String::new(),
                kind: "chat".into(),
                direction: "out".into(),
                peer_node_id: "n1".into(),
                peer_name: "infinix".into(),
                title: "hello".into(),
                detail: "Sent to infinix · Chat".into(),
                bytes: None,
                path: None,
                ts_ms: 2000,
            },
        );

        let all = load_timeline_at(&path, 10);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].title, "hello");
        assert_eq!(all[1].title, "photo.jpg");
        assert_eq!(format_bytes_human(416_768), "407 KB");

        clear_timeline_at(&path).unwrap();
        assert!(load_timeline_at(&path, 10).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
