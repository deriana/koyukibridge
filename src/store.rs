//! Small JSON and TOML files that the CLI, the daemon and the desktop app all write.

use anyhow::{Context, Result};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tracing::warn;

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    path.with_file_name(name)
}

/// Run a read-change-write of `path` while no other thread or process does the same.
/// Never nest two calls for one path: the inner one would wait forever.
pub fn with_lock<T>(path: &Path, run: impl FnOnce() -> T) -> T {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let lock = File::create(sibling(path, ".lock")).and_then(|file| file.lock().map(|()| file));
    if let Err(err) = &lock {
        warn!("no lock for {}: {err}", path.display());
    }
    run()
}

/// Replace `path` in one step, so that nobody ever reads half a file.
pub fn write_atomic(path: &Path, body: &[u8]) -> Result<()> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = sibling(path, &format!(".{}-{seq}.tmp", std::process::id()));
    let done = std::fs::write(&tmp, body).and_then(|()| std::fs::rename(&tmp, path));
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    done.with_context(|| format!("failed to write {}", path.display()))
}

/// Read a JSON list. A file that doesn't parse is kept as `<name>.bad` before the list starts
/// over, so a later write can't wipe it.
pub fn read_list<T: DeserializeOwned>(path: &Path) -> Vec<T> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    match serde_json::from_slice(&bytes) {
        Ok(items) => items,
        Err(err) => {
            let bad = sibling(path, ".bad");
            warn!("{} is damaged ({err}), kept as {}", path.display(), bad.display());
            let _ = std::fs::copy(path, bad);
            Vec::new()
        }
    }
}

pub fn write_list<T: Serialize>(path: &Path, items: &[T]) -> Result<()> {
    write_atomic(path, &serde_json::to_vec_pretty(items)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parallel_writers_lose_nothing_and_damaged_files_are_kept() {
        let dir = std::env::temp_dir().join(format!("koyuki-store-{}", std::process::id()));
        let path = dir.join("list.json");
        let _ = std::fs::remove_dir_all(&dir);
        std::thread::scope(|scope| {
            for n in 0..8u32 {
                let path = &path;
                scope.spawn(move || {
                    with_lock(path, || {
                        let mut items = read_list::<u32>(path);
                        items.push(n);
                        write_list(path, &items).unwrap();
                    })
                });
            }
        });
        let mut items = read_list::<u32>(&path);
        items.sort_unstable();
        assert_eq!(items, (0..8).collect::<Vec<_>>());

        std::fs::write(&path, b"[1, 2").unwrap();
        assert!(read_list::<u32>(&path).is_empty());
        assert_eq!(std::fs::read(dir.join("list.json.bad")).unwrap(), b"[1, 2");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
