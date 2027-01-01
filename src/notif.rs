//! Persistent mirrored phone notification history (`bridge-notifs.json`).

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const MAX_NOTIF_ITEMS: usize = 50;
const ACTIVE_CALL_TTL_MS: u64 = 120_000;
static NOTIF_IO_LOCK: Mutex<()> = Mutex::new(());
static CALL_IO_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActiveCall {
    pub key: String,
    pub app: String,
    pub caller: String,
    #[serde(default)]
    pub can_decline: bool,
    pub from_node_id: String,
    pub from_name: String,
    pub ts_ms: u64,
}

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

pub fn default_calls_path() -> PathBuf {
    koyuki_core::KoyukiPaths::detect()
        .map(|p| p.root.join("bridge-calls.json"))
        .unwrap_or_else(|_| PathBuf::from("bridge-calls.json"))
}

fn read_calls_unlocked(path: &Path) -> Vec<ActiveCall> {
    std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice::<Vec<ActiveCall>>(&b).ok())
        .unwrap_or_default()
}

fn write_calls_unlocked(path: &Path, items: &[ActiveCall]) -> Result<()> {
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

pub fn upsert_call_at(path: &Path, call: ActiveCall) {
    let _guard = CALL_IO_LOCK.lock().ok();
    let mut items = read_calls_unlocked(path);
    items.retain(|c| !(c.from_node_id == call.from_node_id && c.key == call.key));
    items.insert(0, call);
    let _ = write_calls_unlocked(path, &items);
}

pub fn upsert_call(call: ActiveCall) {
    upsert_call_at(&default_calls_path(), call);
}

pub fn remove_call_at(path: &Path, from_node_id: &str, key: &str) {
    let _guard = CALL_IO_LOCK.lock().ok();
    let mut items = read_calls_unlocked(path);
    let before = items.len();
    items.retain(|c| !(c.from_node_id == from_node_id && c.key == key));
    if items.len() != before {
        let _ = write_calls_unlocked(path, &items);
    }
}

pub fn remove_call(from_node_id: &str, key: &str) {
    remove_call_at(&default_calls_path(), from_node_id, key);
}

pub fn clear_calls_for_peer_at(path: &Path, from_node_id: &str) {
    let _guard = CALL_IO_LOCK.lock().ok();
    let mut items = read_calls_unlocked(path);
    let before = items.len();
    items.retain(|c| c.from_node_id != from_node_id);
    if items.len() != before {
        let _ = write_calls_unlocked(path, &items);
    }
}

pub fn clear_calls_for_peer(from_node_id: &str) {
    clear_calls_for_peer_at(&default_calls_path(), from_node_id);
}

pub fn load_active_calls_at(path: &Path, now_ms: u64) -> Vec<ActiveCall> {
    let _guard = CALL_IO_LOCK.lock().ok();
    let mut items = read_calls_unlocked(path);
    let before = items.len();
    items.retain(|c| now_ms.saturating_sub(c.ts_ms) <= ACTIVE_CALL_TTL_MS);
    if items.len() != before {
        let _ = write_calls_unlocked(path, &items);
    }
    items
}

pub fn load_active_calls() -> Vec<ActiveCall> {
    load_active_calls_at(&default_calls_path(), crate::clip::now_ms())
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

    #[test]
    fn active_calls_upsert_remove_ttl_and_clear_peer() {
        let path = std::env::temp_dir().join(format!("koyukibridge-calls-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);

        upsert_call_at(
            &path,
            ActiveCall {
                key: "c1".into(),
                app: "Telepon".into(),
                caller: "Budi".into(),
                can_decline: true,
                from_node_id: "phone-1".into(),
                from_name: "Pixel".into(),
                ts_ms: 1000,
            },
        );
        assert_eq!(load_active_calls_at(&path, 50_000).len(), 1);
        clear_calls_for_peer_at(&path, "phone-1");
        assert!(load_active_calls_at(&path, 50_000).is_empty());

        upsert_call_at(
            &path,
            ActiveCall {
                key: "c2".into(),
                app: "WhatsApp".into(),
                caller: "Ani".into(),
                can_decline: true,
                from_node_id: "phone-1".into(),
                from_name: "Pixel".into(),
                ts_ms: 1000,
            },
        );
        // Stale call older than TTL is pruned automatically.
        assert!(load_active_calls_at(&path, 200_000).is_empty());

        let _ = std::fs::remove_file(&path);
    }
}
