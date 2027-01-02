//! Local IPC client bootstrap and exponential backoff helper for `koyukid`.

use anyhow::{Context, Result, anyhow};
use koyuki_core::KoyukiPaths;
use koyuki_ipc::{IpcClient, PeerView};
use std::pin::Pin;
use std::task::Poll;
use std::time::Duration;
use tokio::task::{JoinError, JoinHandle};

/// A task that ends when its owner stops waiting for it. Without this, a request that times out
/// leaves its reply channel open on `koyukid`.
pub(crate) struct AbortOnDrop<T>(pub JoinHandle<T>);

impl<T> Future for AbortOnDrop<T> {
    type Output = Result<T, JoinError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut self.0).poll(cx)
    }
}

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Build an `IpcClient` from `KOYUKI_IPC_ADDR`/`KOYUKI_IPC_TOKEN` env overrides,
/// falling back to `KoyukiPaths::detect()`.
pub fn build_ipc_client() -> Result<IpcClient> {
    if let (Ok(addr), Ok(token)) = (
        std::env::var("KOYUKI_IPC_ADDR"),
        std::env::var("KOYUKI_IPC_TOKEN"),
    ) {
        let base_url = if addr.starts_with("http://") || addr.starts_with("https://") {
            addr
        } else {
            format!("http://{addr}")
        };
        return Ok(IpcClient::new(base_url, token));
    }

    let paths = KoyukiPaths::detect().context("failed to detect Koyuki config paths")?;
    IpcClient::from_paths(&paths).context("failed to create koyukid IPC client")
}

/// Return trusted peers currently marked `online`.
pub async fn online_peers(client: &IpcClient) -> Result<Vec<PeerView>> {
    let peers = client.peers().await?;
    Ok(peers
        .into_iter()
        .filter(|p| p.presence.state == "online")
        .collect())
}

/// Resolve a peer by exact node_id, case-insensitive name, or unique node_id prefix and require it to be online.
pub fn resolve_online_peer(peers: &[PeerView], query: &str) -> Result<PeerView> {
    let q = query.trim();
    let matched = peers
        .iter()
        .find(|p| p.record.node_id == q)
        .or_else(|| peers.iter().find(|p| p.record.name.eq_ignore_ascii_case(q)))
        .or_else(|| {
            let matches: Vec<_> = peers
                .iter()
                .filter(|p| p.record.node_id.starts_with(q))
                .collect();
            if matches.len() == 1 {
                Some(matches[0])
            } else {
                None
            }
        });

    match matched {
        None => Err(anyhow!(
            "peer '{q}' not found in koyukid roster — check `koyuki peers`"
        )),
        Some(p) if p.presence.state != "online" => Err(anyhow!(
            "peer '{}' ({}) is currently offline (state: {}) — make sure it is online before sending",
            p.record.name,
            p.record.node_id,
            p.presence.state
        )),
        Some(p) => Ok(p.clone()),
    }
}

/// Fetch live peers from `koyukid` and fail fast with a friendly warning if `peer` is offline or unknown.
pub async fn ensure_peer_online(client: &IpcClient, peer: &str) -> Result<PeerView> {
    let peers = client
        .peers()
        .await
        .context("failed to query peers from koyukid — is koyukid running?")?;
    resolve_online_peer(&peers, peer)
}

/// Simple capped exponential backoff for reconnecting to `koyukid`.
#[derive(Debug, Clone)]
pub struct Backoff {
    current: Duration,
    initial: Duration,
    max: Duration,
}

impl Backoff {
    pub fn new(initial: Duration, max: Duration) -> Self {
        Self {
            current: initial,
            initial,
            max,
        }
    }

    pub fn next_delay(&mut self) -> Duration {
        let delay = self.current;
        self.current = self.current.saturating_mul(2).min(self.max);
        delay
    }

    pub fn reset(&mut self) {
        self.current = self.initial;
    }
}

impl Default for Backoff {
    fn default() -> Self {
        Self::new(Duration::from_millis(500), Duration::from_secs(15))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fake_peer(name: &str, node_id: &str, state: &str) -> PeerView {
        serde_json::from_value(serde_json::json!({
            "record": {
                "node_id": node_id,
                "name": name,
                "os": "linux",
                "capabilities": [],
                "status": "trusted",
                "added_at_unix": 0,
                "updated_at_unix": 0
            },
            "presence": {
                "node_id": node_id,
                "state": state,
                "path": "lan",
                "rtt_ms": null,
                "remote_addr": null,
                "last_seen_unix": 0
            }
        }))
        .unwrap()
    }

    #[test]
    fn resolve_online_peer_reports_offline_and_unknown() {
        let peers = vec![
            fake_peer("laptop-hyprland", "2eb5c1a6ed75", "online"),
            fake_peer("pc-win", "aaaa1111bbbb", "offline"),
        ];
        assert!(resolve_online_peer(&peers, "laptop-hyprland").is_ok());
        assert!(resolve_online_peer(&peers, "2eb5c1a6").is_ok());

        let off = resolve_online_peer(&peers, "pc-win").unwrap_err().to_string();
        assert!(off.contains("offline"), "unexpected error: {off}");

        let miss = resolve_online_peer(&peers, "ghost").unwrap_err().to_string();
        assert!(miss.contains("not found"), "unexpected error: {miss}");
    }

    #[test]
    fn backoff_doubles_caps_and_resets() {
        let mut b = Backoff::new(Duration::from_millis(500), Duration::from_secs(3));
        assert_eq!(b.next_delay(), Duration::from_millis(500));
        assert_eq!(b.next_delay(), Duration::from_millis(1000));
        assert_eq!(b.next_delay(), Duration::from_millis(2000));
        assert_eq!(b.next_delay(), Duration::from_millis(3000));
        assert_eq!(b.next_delay(), Duration::from_millis(3000));
        b.reset();
        assert_eq!(b.next_delay(), Duration::from_millis(500));
    }
}
