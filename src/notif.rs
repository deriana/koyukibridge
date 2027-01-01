//! Persistent mirrored phone notification history (`bridge-notifs.json`).

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const MAX_NOTIF_ITEMS: usize = 50;
static NOTIF_IO_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MirroredNotif {
    pub key: String,
    pub app: String,
    #[serde(default)]
    pub package: String,
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub can_reply: bool,
    pub ts_ms: u64,
    pub from_node_id: String,
    pub from_name: String,
}

pub fn default_notifs_path() -> PathBuf {
    koyuki_core::KoyukiPaths::detect()
        .map(|p| p.root.join("bridge-notifs.json"))
        .unwrap_or_else(|_| PathBuf::from("bridge-notifs.json"))
}

fn read_all_unlocked(path: &Path) -> Vec<MirroredNotif> {
    std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice::<Vec<MirroredNotif>>(&b).ok())
        .unwrap_or_default()
}

fn write_all_unlocked(path: &Path, items: &[MirroredNotif]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.part");
    std::fs::write(&tmp, serde_json::to_vec(items)?)?;
    if std::fs::rename(&tmp, path).is_err() {
        std::fs::write(path, serde_json::to_vec(items)?)?;
        let _ = std::fs::remove_file(&tmp);
    }
    Ok(())
}

pub fn record_notif_at(path: &Path, entry: MirroredNotif) {
    let _guard = NOTIF_IO_LOCK.lock().ok();
    let mut items = read_all_unlocked(path);
    if !entry.key.is_empty() {
        items.retain(|n| !(n.from_node_id == entry.from_node_id && n.key == entry.key));
    }
    items.insert(0, entry);
    items.truncate(MAX_NOTIF_ITEMS);
    let _ = write_all_unlocked(path, &items);
}

pub fn record_notif(entry: MirroredNotif) {
    record_notif_at(&default_notifs_path(), entry);
}

pub fn remove_notif_at(path: &Path, from_node_id: &str, key: &str) -> Result<bool> {
    let _guard = NOTIF_IO_LOCK.lock().ok();
    let mut items = read_all_unlocked(path);
    let before = items.len();
    items.retain(|n| {
        if from_node_id.is_empty() {
            n.key != key
        } else {
            !(n.from_node_id == from_node_id && n.key == key)
        }
    });
    let removed = items.len() != before;
    if removed {
        write_all_unlocked(path, &items)?;
    }
    Ok(removed)
}

pub fn remove_notif(from_node_id: &str, key: &str) {
    let _ = remove_notif_at(&default_notifs_path(), from_node_id, key);
}

pub fn load_notifs_at(path: &Path, limit: usize) -> Vec<MirroredNotif> {
    let _guard = NOTIF_IO_LOCK.lock().ok();
    let mut items = read_all_unlocked(path);
    items.sort_by_key(|n| std::cmp::Reverse(n.ts_ms));
    items.truncate(limit.min(MAX_NOTIF_ITEMS));
    items
}

pub fn load_notifs(limit: usize) -> Vec<MirroredNotif> {
    load_notifs_at(&default_notifs_path(), limit)
}

pub fn clear_notifs_at(path: &Path) -> Result<usize> {
    let _guard = NOTIF_IO_LOCK.lock().ok();
    let before = read_all_unlocked(path).len();
    write_all_unlocked(path, &[])?;
    Ok(before)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(key: &str, ts_ms: u64, body: &str) -> MirroredNotif {
        MirroredNotif {
            key: key.into(),
            app: "WhatsApp".into(),
            package: "com.whatsapp".into(),
            title: "Budi".into(),
            body: body.into(),
            category: "msg".into(),
            can_reply: true,
            ts_ms,
            from_node_id: "phone-1".into(),
            from_name: "Pixel".into(),
        }
    }

    #[test]
    fn record_replaces_same_key_caps_at_50_and_removes() {
        let path = std::env::temp_dir().join(format!("koyukibridge-notifs-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);

        record_notif_at(&path, sample("k1", 10, "halo"));
        record_notif_at(&path, sample("k1", 20, "halo lagi"));
        let items = load_notifs_at(&path, 50);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].body, "halo lagi");

        for i in 0..60u64 {
            record_notif_at(&path, sample(&format!("k-{i}"), 100 + i, "msg"));
        }
        let capped = load_notifs_at(&path, 100);
        assert_eq!(capped.len(), 50);
        assert_eq!(capped[0].key, "k-59");

        assert!(remove_notif_at(&path, "phone-1", "k-59").unwrap());
        assert!(!remove_notif_at(&path, "phone-1", "k-59").unwrap());
        assert_eq!(load_notifs_at(&path, 50).len(), 49);

        assert_eq!(clear_notifs_at(&path).unwrap(), 49);
        assert!(load_notifs_at(&path, 50).is_empty());

        let _ = std::fs::remove_file(&path);
    }
}
