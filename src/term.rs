//! SSH TCP tunnel over `koyuki.term` (`ByteStream` ↔ `127.0.0.1:22`).

use anyhow::{Context, Result, anyhow};
use futures_util::{SinkExt, StreamExt};
use koyuki_ipc::IpcClient;
use koyuki_ipc::client::IpcWsStream;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tracing::{info, warn};

pub const CHANNEL_TERM: &str = "koyuki.term";
pub const SSH_PORT: u16 = 22;
const CHUNK_SIZE: usize = 64 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TermCommand {
    SshOpen {
        request_id: String,
        stream_channel: String,
        #[serde(default = "default_ssh_port")]
        target_port: u16,
    },
    AdbCheck,
    AdbOpen {
        request_id: String,
        stream_channel: String,
    },
}

fn default_ssh_port() -> u16 {
    SSH_PORT
}

static TERM_SEQ: AtomicU64 = AtomicU64::new(1);

fn new_request_id() -> String {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let seq = TERM_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("ssh-{}-{ms}-{seq}", std::process::id())
}

pub fn stream_channel_for(request_id: &str) -> String {
    format!("{CHANNEL_TERM}.{request_id}")
}

/// Only allow tunneling to local OpenSSH port 22 (no arbitrary port pivoting).
pub fn validate_target_port(port: u16) -> Result<u16> {
    if port != SSH_PORT {
        return Err(anyhow!(
            "port {port} rejected — only SSH port {SSH_PORT} is allowlisted"
        ));
    }
    Ok(port)
}

pub(crate) fn new_stream_channel(prefix: &str) -> (String, String) {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let seq = TERM_SEQ.fetch_add(1, Ordering::Relaxed);
    let req_id = format!("{prefix}-{}-{ms}-{seq}", std::process::id());
    let channel = stream_channel_for(&req_id);
    (req_id, channel)
}

pub(crate) async fn bridge_tcp_and_ws(tcp: TcpStream, ws: IpcWsStream) {
    let (mut tcp_r, mut tcp_w) = tcp.into_split();
    let (mut ws_tx, mut ws_rx) = ws.split();

    let tcp_to_ws = tokio::spawn(async move {
        let mut buf = vec![0u8; CHUNK_SIZE];
        loop {
            match tcp_r.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if ws_tx
                        .send(WsMessage::Binary(buf[..n].to_vec().into()))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            }
        }
        let _ = ws_tx.close().await;
    });

    let ws_to_tcp = tokio::spawn(async move {
        while let Some(Ok(frame)) = ws_rx.next().await {
            match frame {
                WsMessage::Binary(bytes) => {
                    if tcp_w.write_all(&bytes).await.is_err() {
                        break;
                    }
                }
                WsMessage::Close(_) => break,
                _ => {}
            }
        }
        let _ = tcp_w.shutdown().await;
    });

    let _ = tokio::join!(tcp_to_ws, ws_to_tcp);
}

/// Handle an incoming `koyuki.term` request by connecting to local `127.0.0.1:22`.
pub async fn handle_term_message(
    client: &IpcClient,
    from_node_id: &str,
    from_name: &str,
    raw: &[u8],
) -> Result<()> {
    let cmd: TermCommand = serde_json::from_slice(raw)?;
    match cmd {
        TermCommand::SshOpen {
            request_id,
            stream_channel,
            target_port,
        } => {
            let port = validate_target_port(target_port)?;
            info!(
                from = %from_name,
                node_id = %from_node_id,
                request_id = %request_id,
                port = port,
                "opening local SSH tunnel"
            );
            let tcp = TcpStream::connect(("127.0.0.1", port))
                .await
                .with_context(|| format!("local SSH server 127.0.0.1:{port} unreachable"))?;
            let ws = client
                .open_stream(from_node_id, &stream_channel, &[])
                .await?;
            bridge_tcp_and_ws(tcp, ws).await;
        }
        TermCommand::AdbCheck | TermCommand::AdbOpen { .. } => {
            return Err(anyhow!(
                "adb tunnel commands are only handled by phone peers"
            ));
        }
    }
    Ok(())
}

/// Bridge stdin/stdout directly to `peer`'s `127.0.0.1:22` for OpenSSH `ProxyCommand` (`scp`/VS Code Remote-SSH).
pub async fn run_ssh_stdio(client: &IpcClient, peer_node_id: &str) -> Result<()> {
    let req_id = new_request_id();
    let stream_channel = stream_channel_for(&req_id);
    let req = serde_json::to_vec(&TermCommand::SshOpen {
        request_id: req_id,
        stream_channel: stream_channel.clone(),
        target_port: SSH_PORT,
    })?;

    let ac = client.clone();
    let ch = stream_channel.clone();
    let accept_task = tokio::spawn(async move { ac.accept_stream(&ch).await });
    tokio::time::sleep(Duration::from_millis(80)).await;
    client.send_message(peer_node_id, CHANNEL_TERM, req).await?;

    let (_notice, ws) = tokio::time::timeout(Duration::from_secs(10), accept_task)
        .await
        .context("timed out waiting for SSH stdio stream")???;
    let (mut ws_tx, mut ws_rx) = ws.split();
    let mut stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();

    let in_task = tokio::spawn(async move {
        let mut buf = vec![0u8; CHUNK_SIZE];
        loop {
            match stdin.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if ws_tx
                        .send(WsMessage::Binary(buf[..n].to_vec().into()))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            }
        }
        let _ = ws_tx.close().await;
    });

    let out_task = tokio::spawn(async move {
        while let Some(Ok(frame)) = ws_rx.next().await {
            match frame {
                WsMessage::Binary(b) => {
                    if stdout.write_all(&b).await.is_err() {
                        break;
                    }
                    let _ = stdout.flush().await;
                }
                WsMessage::Close(_) => break,
                _ => {}
            }
        }
    });

    let _ = tokio::join!(in_task, out_task);
    Ok(())
}

/// Bind an ephemeral local port, tunnel it over `koyuki.term` to `peer`'s port 22,
/// and launch an interactive `ssh` session in the same terminal.
pub async fn run_ssh_session(
    client: &IpcClient,
    peer_node_id: &str,
    user: Option<&str>,
) -> Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let port = listener.local_addr()?.port();
    let client_bg = client.clone();
    let peer_bg = peer_node_id.to_string();

    let proxy_task = tokio::spawn(async move {
        while let Ok((tcp, _addr)) = listener.accept().await {
            let req_id = new_request_id();
            let stream_channel = stream_channel_for(&req_id);
            let client_c = client_bg.clone();
            let peer_c = peer_bg.clone();
            tokio::spawn(async move {
                let Ok(req) = serde_json::to_vec(&TermCommand::SshOpen {
                    request_id: req_id,
                    stream_channel: stream_channel.clone(),
                    target_port: SSH_PORT,
                }) else {
                    return;
                };
                let ac = client_c.clone();
                let ch = stream_channel.clone();
                let accept_task = tokio::spawn(async move { ac.accept_stream(&ch).await });
                tokio::time::sleep(Duration::from_millis(80)).await;
                if client_c.send_message(&peer_c, CHANNEL_TERM, req).await.is_err() {
                    accept_task.abort();
                    return;
                }
                if let Ok(Ok(Ok((_notice, ws)))) =
                    tokio::time::timeout(Duration::from_secs(10), accept_task).await
                {
                    bridge_tcp_and_ws(tcp, ws).await;
                }
            });
        }
    });

    let target = match user.map(str::trim).filter(|u| !u.is_empty()) {
        Some(u) => format!("{u}@127.0.0.1"),
        None => "127.0.0.1".to_string(),
    };
    let host_alias = format!("koyuki-{peer_node_id}");
    let status = tokio::process::Command::new("ssh")
        .args([
            "-p",
            &port.to_string(),
            "-o",
            &format!("HostKeyAlias={host_alias}"),
            "-o",
            "StrictHostKeyChecking=accept-new",
            &target,
        ])
        .status()
        .await
        .context("failed to launch `ssh` — make sure OpenSSH client is installed")?;

    proxy_task.abort();
    if !status.success() {
        return Err(anyhow!("ssh exited with {status}"));
    }
    Ok(())
}

/// Listen on `127.0.0.1:<local_port>` and tunnel each connection to `peer`'s `127.0.0.1:22`.
pub async fn run_ssh_proxy(client: &IpcClient, peer_node_id: &str, local_port: u16) -> Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", local_port))
        .await
        .with_context(|| format!("failed to bind 127.0.0.1:{local_port}"))?;
    info!(
        local = %format!("127.0.0.1:{local_port}"),
        peer = %peer_node_id,
        "SSH proxy listening — connect with: ssh -p {local_port} <user>@127.0.0.1"
    );

    loop {
        let (tcp, addr) = listener.accept().await?;
        let req_id = new_request_id();
        let stream_channel = stream_channel_for(&req_id);
        let client_c = client.clone();
        let peer_c = peer_node_id.to_string();

        tokio::spawn(async move {
            let req = match serde_json::to_vec(&TermCommand::SshOpen {
                request_id: req_id.clone(),
                stream_channel: stream_channel.clone(),
                target_port: SSH_PORT,
            }) {
                Ok(b) => b,
                Err(_) => return,
            };

            let accept_c = client_c.clone();
            let chan_c = stream_channel.clone();
            let accept_task = tokio::spawn(async move { accept_c.accept_stream(&chan_c).await });
            tokio::time::sleep(Duration::from_millis(80)).await;

            if let Err(err) = client_c.send_message(&peer_c, CHANNEL_TERM, req).await {
                warn!("SSH open request failed for {addr}: {err:#}");
                accept_task.abort();
                return;
            }
            match tokio::time::timeout(Duration::from_secs(10), accept_task).await {
                Ok(Ok(Ok((_notice, ws)))) => {
                    info!(client = %addr, request_id = %req_id, "SSH tunnel established");
                    bridge_tcp_and_ws(tcp, ws).await;
                }
                Ok(Ok(Err(err))) => warn!("SSH tunnel accept failed: {err:#}"),
                _ => warn!("SSH tunnel timed out waiting for peer"),
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_target_port_allows_only_ssh() {
        assert_eq!(validate_target_port(22).unwrap(), 22);
        assert!(validate_target_port(80).is_err());
        assert!(validate_target_port(3389).is_err());
    }

    #[test]
    fn stream_channel_is_unique_and_within_limit() {
        let a = new_request_id();
        let b = new_request_id();
        assert_ne!(a, b);
        assert!(stream_channel_for(&a).len() <= 128);
    }
}
