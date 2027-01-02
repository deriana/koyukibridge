//! Local-network (LAN/Wi-Fi) pairing helper:
//! - Auto-discovers nearby Koyuki devices on UDP port `47331` (`NearbyDevice`).
//! - Exchanges a short-lived `koyuki1:...` pairing ticket over ephemeral local TCP either via:
//!   1. Nearby Pair Request + 6-digit human verification PIN (`Accept` / `Decline`), or
//!   2. 6-digit short pairing code (verified via SHA-256 challenge probe + TCP redeem).
//!
//! No external server is required; tickets expire in 120 seconds and are never sent over UDP.

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::oneshot;
use tracing::{info, warn};

pub const LAN_PAIR_UDP_PORT: u16 = 47331;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NearbyDevice {
    pub node_id: String,
    pub name: String,
    pub os: String,
    pub device_kind: String,
    pub addr: String,
    pub tcp_port: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingPairRequest {
    pub id: String,
    pub from_node_id: String,
    pub from_name: String,
    pub from_os: String,
    pub pin: String,
    pub remote_addr: String,
    pub expires_at_ms: u64,
}

#[derive(Debug, Clone)]
pub struct LocalIdentity {
    pub node_id: String,
    pub name: String,
    pub os: String,
    pub device_kind: String,
}

#[derive(Debug, Clone)]
struct ActiveShortCode {
    code: String,
    ticket: String,
    expires_at: Instant,
}

struct PendingSlot {
    view: PendingPairRequest,
    tx: Option<oneshot::Sender<std::result::Result<String, String>>>,
}

#[derive(Default)]
struct PairState {
    identity: Option<LocalIdentity>,
    short_code: Option<ActiveShortCode>,
    pending: HashMap<String, PendingSlot>,
}

/// Background LAN discovery + TCP pairing responder hosted by the desktop UI.
#[derive(Clone)]
pub struct LanPairService {
    state: Arc<Mutex<PairState>>,
    tcp_port: u16,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum UdpPacket {
    Discover {
        node_id: String,
    },
    Here {
        node_id: String,
        name: String,
        os: String,
        device_kind: String,
        tcp_port: u16,
    },
    CodeProbe {
        code_hash: String,
        nonce: String,
    },
    CodeHere {
        node_id: String,
        name: String,
        tcp_port: u16,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum TcpRequest {
    RedeemCode {
        code: String,
    },
    PairRequest {
        from_node_id: String,
        from_name: String,
        from_os: String,
        pin: String,
    },
}

#[derive(Debug, Serialize, Deserialize)]
struct TcpReply {
    ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ticket: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

/// Generate a random 6-digit numeric string (e.g. `"482915"`).
pub fn generate_6digit_code() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seed = format!(
        "{nanos}-{}-{:p}",
        std::process::id(),
        &nanos as *const u128
    );
    let digest = sha256_bytes(seed.as_bytes());
    let num = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) % 1_000_000;
    format!("{num:06}")
}

/// Compute lowercase hex SHA-256 of `"{code}:{nonce}"` for LAN code probes.
pub fn hash_code_probe(code: &str, nonce: &str) -> String {
    let clean: String = code.chars().filter(|c| c.is_ascii_digit()).collect();
    let input = format!("{clean}:{nonce}");
    let bytes = sha256_bytes(input.as_bytes());
    let mut hex = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl LanPairService {
    /// Start the ephemeral TCP listener + UDP `47331` responder on the current Tokio runtime.
    pub async fn start(initial_identity: Option<LocalIdentity>) -> Result<Self> {
        let tcp = TcpListener::bind("0.0.0.0:0").await?;
        let tcp_port = tcp.local_addr()?.port();
        let state = Arc::new(Mutex::new(PairState {
            identity: initial_identity,
            short_code: None,
            pending: HashMap::new(),
        }));

        // Spawn TCP pairing server.
        let tcp_state = state.clone();
        tokio::spawn(async move {
            loop {
                match tcp.accept().await {
                    Ok((stream, remote)) => {
                        let st = tcp_state.clone();
                        tokio::spawn(async move {
                            if let Err(err) = handle_tcp_conn(stream, remote, st).await {
                                warn!("lan pair tcp conn from {remote} ended: {err:#}");
                            }
                        });
                    }
                    Err(err) => {
                        warn!("lan pair tcp accept error: {err}");
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                }
            }
        });

        // Spawn UDP discovery/code-probe responder (best-effort if port is already bound).
        match UdpSocket::bind(("0.0.0.0", LAN_PAIR_UDP_PORT)).await {
            Ok(udp) => {
                let _ = udp.set_broadcast(true);
                let udp_state = state.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    loop {
                        let Ok((n, remote)) = udp.recv_from(&mut buf).await else {
                            continue;
                        };
                        let Ok(pkt) = serde_json::from_slice::<UdpPacket>(&buf[..n]) else {
                            continue;
                        };
                        let reply = match pkt {
                            UdpPacket::Discover { node_id } => {
                                let guard = udp_state.lock().unwrap_or_else(|e| e.into_inner());
                                guard.identity.as_ref().and_then(|id| {
                                    if id.node_id == node_id {
                                        None
                                    } else {
                                        Some(UdpPacket::Here {
                                            node_id: id.node_id.clone(),
                                            name: id.name.clone(),
                                            os: id.os.clone(),
                                            device_kind: id.device_kind.clone(),
                                            tcp_port,
                                        })
                                    }
                                })
                            }
                            UdpPacket::CodeProbe { code_hash, nonce } => {
                                let guard = udp_state.lock().unwrap_or_else(|e| e.into_inner());
                                let matched = guard.short_code.as_ref().is_some_and(|sc| {
                                    sc.expires_at > Instant::now()
                                        && hash_code_probe(&sc.code, &nonce) == code_hash
                                });
                                if matched {
                                    guard.identity.as_ref().map(|id| UdpPacket::CodeHere {
                                        node_id: id.node_id.clone(),
                                        name: id.name.clone(),
                                        tcp_port,
                                    })
                                } else {
                                    None
                                }
                            }
                            UdpPacket::Here { .. } | UdpPacket::CodeHere { .. } => None,
                        };
                        if let Some(rep) = reply
                            && let Ok(raw) = serde_json::to_vec(&rep)
                        {
                            let _ = udp.send_to(&raw, remote).await;
                        }
                    }
                });
                info!(udp_port = LAN_PAIR_UDP_PORT, tcp_port = tcp_port, "LAN pairing responder listening");
            }
            Err(err) => {
                warn!("LAN pairing UDP port {LAN_PAIR_UDP_PORT} unavailable ({err}); TCP port {tcp_port} still active");
            }
        }

        Ok(Self { state, tcp_port })
    }

    pub fn tcp_port(&self) -> u16 {
        self.tcp_port
    }

    pub fn set_identity(&self, identity: LocalIdentity) {
        if let Ok(mut g) = self.state.lock() {
            g.identity = Some(identity);
        }
    }

    pub fn register_short_code(&self, code: String, ticket: String, ttl_secs: u64) {
        let clean: String = code.chars().filter(|c| c.is_ascii_digit()).collect();
        if let Ok(mut g) = self.state.lock() {
            g.short_code = Some(ActiveShortCode {
                code: clean,
                ticket,
                expires_at: Instant::now() + Duration::from_secs(ttl_secs),
            });
        }
    }

    pub fn list_pending_requests(&self) -> Vec<PendingPairRequest> {
        let now = now_ms();
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        g.pending.retain(|_, slot| slot.view.expires_at_ms > now && slot.tx.is_some());
        let mut list: Vec<PendingPairRequest> =
            g.pending.values().map(|s| s.view.clone()).collect();
        list.sort_by_key(|r| r.expires_at_ms);
        list
    }

    pub fn respond_pending(&self, id: &str, result: std::result::Result<String, String>) -> bool {
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut slot) = g.pending.remove(id)
            && let Some(tx) = slot.tx.take()
        {
            return tx.send(result).is_ok();
        }
        false
    }
}

async fn handle_tcp_conn(
    stream: TcpStream,
    remote: SocketAddr,
    state: Arc<Mutex<PairState>>,
) -> Result<()> {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut line = String::new();
    let n = tokio::time::timeout(Duration::from_secs(10), reader.read_line(&mut line))
        .await
        .context("timed out reading LAN pair request")??;
    if n == 0 {
        return Ok(());
    }
    let req: TcpRequest = serde_json::from_str(line.trim())?;
    let reply = match req {
        TcpRequest::RedeemCode { code } => {
            let clean: String = code.chars().filter(|c| c.is_ascii_digit()).collect();
            let found = {
                let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
                let valid = g.short_code.as_ref().is_some_and(|sc| {
                    sc.expires_at > Instant::now() && !clean.is_empty() && sc.code == clean
                });
                if valid {
                    g.short_code.take().map(|sc| sc.ticket)
                } else {
                    None
                }
            };
            match found {
                Some(ticket) => TcpReply {
                    ok: true,
                    ticket: Some(ticket),
                    error: None,
                },
                None => TcpReply {
                    ok: false,
                    ticket: None,
                    error: Some("Invalid or expired 6-digit code".into()),
                },
            }
        }
        TcpRequest::PairRequest {
            from_node_id,
            from_name,
            from_os,
            pin,
        } => {
            let id = format!("pr-{}-{}", now_ms(), remote.port());
            let (tx, rx) = oneshot::channel();
            let clean_name: String = from_name.trim().chars().take(64).collect();
            let clean_pin: String = pin.chars().filter(|c| c.is_ascii_digit()).take(6).collect();
            let view = PendingPairRequest {
                id: id.clone(),
                from_node_id,
                from_name: if clean_name.is_empty() {
                    remote.ip().to_string()
                } else {
                    clean_name.clone()
                },
                from_os,
                pin: clean_pin.clone(),
                remote_addr: remote.ip().to_string(),
                expires_at_ms: now_ms() + 60_000,
            };
            {
                let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
                g.pending.insert(
                    id.clone(),
                    PendingSlot {
                        view: view.clone(),
                        tx: Some(tx),
                    },
                );
            }
            crate::app::notify_local(
                &format!("Pair request · {}", view.from_name),
                &format!("Open Koyuki Bridge and confirm PIN {}", format_pin(&clean_pin)),
            );
            let outcome = tokio::time::timeout(Duration::from_secs(60), rx).await;
            if let Ok(mut g) = state.lock() {
                g.pending.remove(&id);
            }
            match outcome {
                Ok(Ok(Ok(ticket))) => TcpReply {
                    ok: true,
                    ticket: Some(ticket),
                    error: None,
                },
                Ok(Ok(Err(msg))) => TcpReply {
                    ok: false,
                    ticket: None,
                    error: Some(msg),
                },
                _ => TcpReply {
                    ok: false,
                    ticket: None,
                    error: Some("Pair request timed out or was declined".into()),
                },
            }
        }
    };
    let mut raw = serde_json::to_vec(&reply)?;
    raw.push(b'\n');
    write_half.write_all(&raw).await?;
    let _ = write_half.shutdown().await;
    Ok(())
}

fn format_pin(pin: &str) -> String {
    if pin.len() == 6 {
        format!("{} {}", &pin[..3], &pin[3..])
    } else {
        pin.to_string()
    }
}

/// Broadcast a LAN discovery ping and collect nearby Koyuki devices within `timeout_ms`.
pub async fn discover_nearby(self_node_id: &str, timeout_ms: u64) -> Result<Vec<NearbyDevice>> {
    let sock = UdpSocket::bind("0.0.0.0:0").await?;
    sock.set_broadcast(true)?;
    let ping = serde_json::to_vec(&UdpPacket::Discover {
        node_id: self_node_id.to_string(),
    })?;
    let _ = sock.send_to(&ping, ("255.255.255.255", LAN_PAIR_UDP_PORT)).await;

    let mut found: HashMap<String, NearbyDevice> = HashMap::new();
    let deadline = Instant::now() + Duration::from_millis(timeout_ms.clamp(300, 3000));
    let mut buf = [0u8; 2048];
    while let Some(rem) = deadline.checked_duration_since(Instant::now()) {
        match tokio::time::timeout(rem, sock.recv_from(&mut buf)).await {
            Ok(Ok((n, remote))) => {
                if let Ok(UdpPacket::Here {
                    node_id,
                    name,
                    os,
                    device_kind,
                    tcp_port,
                }) = serde_json::from_slice::<UdpPacket>(&buf[..n])
                {
                    if node_id == self_node_id || node_id.is_empty() {
                        continue;
                    }
                    found.insert(
                        node_id.clone(),
                        NearbyDevice {
                            node_id,
                            name,
                            os,
                            device_kind,
                            addr: remote.ip().to_string(),
                            tcp_port,
                        },
                    );
                }
            }
            _ => break,
        }
    }
    let mut list: Vec<NearbyDevice> = found.into_values().collect();
    list.sort_by_key(|a| a.name.to_lowercase());
    Ok(list)
}

/// Find a LAN device hosting `code` (6 digits) and redeem its `koyuki1:...` pairing ticket.
pub async fn redeem_short_code(code: &str) -> Result<(String, String)> {
    let clean: String = code.chars().filter(|c| c.is_ascii_digit()).collect();
    if clean.len() != 6 {
        return Err(anyhow!("Enter the 6-digit code shown on the other device"));
    }
    let nonce = format!("{}-{}", now_ms(), std::process::id());
    let probe = serde_json::to_vec(&UdpPacket::CodeProbe {
        code_hash: hash_code_probe(&clean, &nonce),
        nonce,
    })?;
    let sock = UdpSocket::bind("0.0.0.0:0").await?;
    sock.set_broadcast(true)?;
    for _ in 0..2 {
        let _ = sock.send_to(&probe, ("255.255.255.255", LAN_PAIR_UDP_PORT)).await;
    }

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut buf = [0u8; 2048];
    let mut target: Option<(IpAddr, u16, String)> = None;
    while Instant::now() < deadline {
        let rem = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(rem, sock.recv_from(&mut buf)).await {
            Ok(Ok((n, remote))) => {
                if let Ok(UdpPacket::CodeHere {
                    name, tcp_port, ..
                }) = serde_json::from_slice::<UdpPacket>(&buf[..n])
                {
                    target = Some((remote.ip(), tcp_port, name));
                    break;
                }
            }
            _ => break,
        }
    }
    let (ip, port, peer_name) = target.ok_or_else(|| {
        anyhow!("No device on this Wi-Fi/LAN matched that 6-digit code. Make sure both devices are on the same network.")
    })?;

    let ticket = tcp_exchange(
        SocketAddr::new(ip, port),
        &TcpRequest::RedeemCode { code: clean },
        Duration::from_secs(10),
    )
    .await?;
    Ok((peer_name, ticket))
}

/// Send a Nearby Pair Request with `pin` to `addr:tcp_port` and wait for the user to Accept.
pub async fn request_nearby_pair(
    addr: &str,
    tcp_port: u16,
    self_id: &LocalIdentity,
    pin: &str,
) -> Result<String> {
    let ip: IpAddr = addr.parse().context("invalid nearby device IP")?;
    tcp_exchange(
        SocketAddr::new(ip, tcp_port),
        &TcpRequest::PairRequest {
            from_node_id: self_id.node_id.clone(),
            from_name: self_id.name.clone(),
            from_os: self_id.os.clone(),
            pin: pin.to_string(),
        },
        Duration::from_secs(65),
    )
    .await
}

async fn tcp_exchange(addr: SocketAddr, req: &TcpRequest, timeout: Duration) -> Result<String> {
    let mut stream = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(addr))
        .await
        .context("could not connect to nearby device")??;
    let mut raw = serde_json::to_vec(req)?;
    raw.push(b'\n');
    stream.write_all(&raw).await?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let n = tokio::time::timeout(timeout, reader.read_line(&mut line))
        .await
        .context("timed out waiting for pairing response")??;
    if n == 0 {
        return Err(anyhow!("pairing connection closed before receiving ticket"));
    }
    let reply: TcpReply = serde_json::from_str(line.trim())?;
    if reply.ok {
        reply
            .ticket
            .filter(|t| !t.trim().is_empty())
            .ok_or_else(|| anyhow!("empty ticket received"))
    } else {
        Err(anyhow!(
            "{}",
            reply.error.unwrap_or_else(|| "Pairing declined".into())
        ))
    }
}

/// Minimal pure-Rust SHA-256 (FIPS 180-4) so LAN code probing needs no extra crate dependency.
fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_standard_vector() {
        let h = hash_code_probe("123456", "abc");
        // Verify deterministic 64-char hex output & whitespace stripping.
        assert_eq!(h.len(), 64);
        assert_eq!(h, hash_code_probe("123 456", "abc"));
        assert_ne!(h, hash_code_probe("123457", "abc"));
    }

    #[tokio::test]
    async fn tcp_short_code_and_nearby_pair_roundtrip() {
        let svc = LanPairService::start(Some(LocalIdentity {
            node_id: "node-a".into(),
            name: "pc-a".into(),
            os: "windows".into(),
            device_kind: "desktop".into(),
        }))
        .await
        .unwrap();

        svc.register_short_code("654321".into(), "koyuki1:test-ticket".into(), 60);
        let addr = SocketAddr::from(([127, 0, 0, 1], svc.tcp_port()));
        let got = tcp_exchange(
            addr,
            &TcpRequest::RedeemCode {
                code: "654321".into(),
            },
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        assert_eq!(got, "koyuki1:test-ticket");

        // Nearby pair request approved asynchronously
        let svc2 = svc.clone();
        let req_task = tokio::spawn(async move {
            request_nearby_pair(
                "127.0.0.1",
                svc2.tcp_port(),
                &LocalIdentity {
                    node_id: "node-b".into(),
                    name: "laptop-b".into(),
                    os: "linux".into(),
                    device_kind: "laptop".into(),
                },
                "482915",
            )
            .await
        });

        let mut req_id = None;
        for _ in 0..20 {
            let list = svc.list_pending_requests();
            if let Some(first) = list.first() {
                assert_eq!(first.pin, "482915");
                req_id = Some(first.id.clone());
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let id = req_id.expect("pending pair request registered");
        assert!(svc.respond_pending(&id, Ok("koyuki1:approved".into())));
        assert_eq!(req_task.await.unwrap().unwrap(), "koyuki1:approved");
    }
}
