//! Answers for one-way commands (`mkdir`, `launch`, `lock`, ...), so a sender learns whether the
//! peer really did it. The sender adds an `ack_channel` field that an older peer ignores.

use anyhow::{Context, Result, anyhow};
use futures_util::{SinkExt, StreamExt};
use koyuki_ipc::IpcClient;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tracing::warn;

const ACK_PREFIX: &str = "koyuki.ack.";
const ACK_TIMEOUT: Duration = Duration::from_secs(15);
static ACK_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Deserialize)]
struct AckRequest {
    #[serde(default)]
    ack_channel: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Ack {
    /// Why the command failed, or `None` when it worked.
    error: Option<String>,
}

/// Send a command and wait until the peer says that it worked.
pub async fn send_confirmed<T: Serialize>(
    client: &IpcClient,
    peer_node_id: &str,
    channel: &str,
    command: &T,
) -> Result<()> {
    let ack_channel = format!(
        "{ACK_PREFIX}{}-{}-{}",
        std::process::id(),
        crate::clip::now_ms(),
        ACK_SEQ.fetch_add(1, Ordering::Relaxed)
    );
    let mut body = serde_json::to_value(command)?;
    body["ack_channel"] = ack_channel.clone().into();
    let payload = serde_json::to_vec(&body)?;

    let accept_client = client.clone();
    let mut accept =
        tokio::spawn(async move { accept_client.accept_stream(&ack_channel).await });
    // Give `accept_stream` a moment to register the channel on `koyukid`.
    tokio::time::sleep(Duration::from_millis(80)).await;
    if let Err(err) = client.send_message(peer_node_id, channel, payload).await {
        accept.abort();
        return Err(err);
    }

    let (_notice, mut ws) = match tokio::time::timeout(ACK_TIMEOUT, &mut accept).await {
        Ok(accepted) => accepted??,
        Err(_) => {
            accept.abort();
            return Err(anyhow!(
                "no answer from the peer, so the command may not have run (is koyukibridge up to date there?)"
            ));
        }
    };
    let mut answer = Vec::new();
    while let Some(WsMessage::Binary(bytes)) = tokio::time::timeout(ACK_TIMEOUT, ws.next())
        .await
        .context("the peer's answer did not arrive")?
        .transpose()?
    {
        answer.extend_from_slice(&bytes);
    }
    match serde_json::from_slice::<Ack>(&answer)?.error {
        None => Ok(()),
        Some(reason) => Err(anyhow!("{reason}")),
    }
}

/// Answer a command that asked for it with how it went.
pub async fn reply(client: &IpcClient, peer_node_id: &str, raw: &[u8], res: &Result<()>) {
    let Ok(AckRequest { ack_channel: Some(channel) }) = serde_json::from_slice(raw) else {
        return;
    };
    // Only ever answer on an ack channel, never on one that means something else to the peer.
    if !channel.starts_with(ACK_PREFIX) {
        return;
    }
    let ack = Ack { error: res.as_ref().err().map(|err| format!("{err:#}")) };
    let sent: Result<()> = async {
        let mut ws = client.open_stream(peer_node_id, &channel, &[]).await?;
        ws.send(WsMessage::Binary(serde_json::to_vec(&ack)?.into())).await?;
        ws.close(None).await?;
        Ok(())
    }
    .await;
    if let Err(err) = sent {
        warn!("could not answer a command from {peer_node_id}: {err:#}");
    }
}
