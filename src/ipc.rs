//! Local IPC client bootstrap and exponential backoff helper for `koyukid`.

use anyhow::{Context, Result};
use koyuki_core::KoyukiPaths;
use koyuki_ipc::{IpcClient, PeerView};
use std::time::Duration;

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
