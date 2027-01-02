//! Local-network (LAN/Wi-Fi) pairing helper, spoken the same way by `LanPairing.kt` on the phone:
//! - Auto-discovers nearby Koyuki devices on UDP port `47331` (`NearbyDevice`).
//! - Hands over a short-lived `koyuki1:...` pairing ticket over TCP, one JSON object per line:
//!   1. joiner: `hello` with its node id and the SHA-256 of a random nonce
//!   2. host: its node id and its own random nonce
//!   3. joiner: its nonce and, when the user typed the host's 6-digit code, a proof of that code
//!   4. host: the ticket, only after its user pressed Accept
//!
//! Without a code, both screens show a PIN made from both node ids and both nonces. A device in
//! the middle can't get the same PIN on both sides. The ticket works only for the joiner's node
//! id, so that reading it on the way is worth nothing.
//!
//! No external server is required; tickets expire in 120 seconds and are never sent over UDP.

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{Semaphore, oneshot};
use tracing::{debug, info, warn};

pub const LAN_PAIR_UDP_PORT: u16 = 47331;
const PROTOCOL: u8 = 2;
/// How long the host's user has to press Accept.
const ACCEPT_SECS: u64 = 60;
const MAX_PENDING: usize = 3;
const MAX_CONNECTIONS: usize = 16;
/// Wrong codes until the host throws its 6-digit code away.
const MAX_CODE_TRIES: u8 = 5;
const MAX_REQUEST_LINE: u64 = 4 * 1024;
const MAX_TICKET_LINE: u64 = 32 * 1024;
const UPDATE_HINT: &str = "Update the app on the other device, then try again";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NearbyDevice {
    pub node_id: String,
    pub name: String,
    pub os: String,
    pub device_kind: String,
    pub addr: String,
    pub tcp_port: u16,
    /// The device shows a 6-digit code right now.
    #[serde(default)]
    pub has_code: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingPairRequest {
    pub id: String,
    pub from_node_id: String,
    pub from_name: String,
    pub from_os: String,
    /// The PIN to compare on both screens. Empty when the joiner knew our 6-digit code.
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
    /// Addresses of the local networks that this device is in.
    pub lan_ips: Vec<Ipv4Addr>,
}

#[derive(Debug, Clone)]
struct ActiveShortCode {
    code: String,
    expires_at: Instant,
    wrong_tries: u8,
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
        #[serde(default)]
        has_code: bool,
    },
}

#[derive(Debug, Serialize, Deserialize)]
struct Hello {
    op: String,
    v: u8,
    node_id: String,
    name: String,
    os: String,
    /// SHA-256 of the joiner's nonce. It is fixed before the host's nonce is known, so that
    /// nobody can search for a nonce that gives a wanted PIN.
    commit: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct Reveal {
    nonce: String,
    /// Proof that the joiner's user typed our 6-digit code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    proof: Option<String>,
}

/// Both answers of the host: first its node id and nonce, in the end the ticket.
#[derive(Debug, Default, Serialize, Deserialize)]
struct HostReply {
    ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    nonce: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ticket: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).expect("the system has no random numbers");
    bytes
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn digits(raw: &str) -> String {
    raw.chars().filter(|c| c.is_ascii_digit()).collect()
}

fn six_digits(hash: &[u8; 32]) -> String {
    let num = u32::from_be_bytes([hash[0], hash[1], hash[2], hash[3]]) % 1_000_000;
    format!("{num:06}")
}

/// Generate a random 6-digit numeric string (e.g. `"482915"`).
pub fn generate_6digit_code() -> String {
    format!("{:06}", u32::from_be_bytes(random_bytes()) % 1_000_000)
}

fn commitment(nonce: &str) -> String {
    hex(&sha256_bytes(nonce.as_bytes()))
}

/// The PIN that both screens show.
fn pair_pin(joiner: &str, host: &str, joiner_nonce: &str, host_nonce: &str) -> String {
    let all = format!("koyuki-pair-v2\n{joiner}\n{host}\n{joiner_nonce}\n{host_nonce}");
    six_digits(&sha256_bytes(all.as_bytes()))
}

fn code_proof(
    code: &str,
    joiner: &str,
    host: &str,
    joiner_nonce: &str,
    host_nonce: &str,
) -> String {
    let all = format!("koyuki-code-v2\n{code}\n{joiner}\n{host}\n{joiner_nonce}\n{host_nonce}");
    hex(&sha256_bytes(all.as_bytes()))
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
            ..Default::default()
        }));

        let tcp_state = state.clone();
        tokio::spawn(async move {
            let free = Arc::new(Semaphore::new(MAX_CONNECTIONS));
            loop {
                match tcp.accept().await {
                    Ok((stream, remote)) => {
                        // Over the limit the connection just closes.
                        let Ok(permit) = free.clone().try_acquire_owned() else {
                            continue;
                        };
                        let st = tcp_state.clone();
                        tokio::spawn(async move {
                            let _permit = permit;
                            if let Err(err) = handle_tcp_conn(stream, remote, st).await {
                                debug!("lan pair connection from {remote} ended: {err:#}");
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

        // Spawn UDP discovery responder (best-effort if port is already bound).
        match UdpSocket::bind(("0.0.0.0", LAN_PAIR_UDP_PORT)).await {
            Ok(udp) => {
                let _ = udp.set_broadcast(true);
                let udp_state = state.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    loop {
                        let Ok((n, remote)) = udp.recv_from(&mut buf).await else {
                            // Windows reports here that an earlier answer found nobody.
                            tokio::time::sleep(Duration::from_millis(20)).await;
                            continue;
                        };
                        let Ok(UdpPacket::Discover { node_id }) =
                            serde_json::from_slice::<UdpPacket>(&buf[..n])
                        else {
                            continue;
                        };
                        let reply = {
                            let guard = udp_state.lock().unwrap_or_else(|e| e.into_inner());
                            guard.identity.as_ref().and_then(|id| {
                                (id.node_id != node_id).then(|| UdpPacket::Here {
                                    node_id: id.node_id.clone(),
                                    name: id.name.clone(),
                                    os: id.os.clone(),
                                    device_kind: id.device_kind.clone(),
                                    tcp_port,
                                    has_code: guard
                                        .short_code
                                        .as_ref()
                                        .is_some_and(|sc| sc.expires_at > Instant::now()),
                                })
                            })
                        };
                        if let Some(rep) = reply
                            && let Ok(raw) = serde_json::to_vec(&rep)
                        {
                            let _ = udp.send_to(&raw, remote).await;
                        }
                    }
                });
                info!(
                    udp_port = LAN_PAIR_UDP_PORT,
                    tcp_port = tcp_port,
                    "LAN pairing responder listening"
                );
            }
            Err(err) => {
                warn!(
                    "LAN pairing UDP port {LAN_PAIR_UDP_PORT} unavailable ({err}); TCP port {tcp_port} still active"
                );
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

    pub fn register_short_code(&self, code: &str, ttl_secs: u64) {
        if let Ok(mut g) = self.state.lock() {
            g.short_code = Some(ActiveShortCode {
                code: digits(code),
                expires_at: Instant::now() + Duration::from_secs(ttl_secs),
                wrong_tries: 0,
            });
        }
    }

    pub fn list_pending_requests(&self) -> Vec<PendingPairRequest> {
        let now = now_ms();
        let g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut list: Vec<PendingPairRequest> = g
            .pending
            .values()
            .filter(|slot| slot.view.expires_at_ms > now)
            .map(|slot| slot.view.clone())
            .collect();
        list.sort_by_key(|r| r.expires_at_ms);
        list
    }

    /// The device that a pending request comes from, for a ticket that only it can use.
    pub fn pending_node_id(&self, id: &str) -> Option<String> {
        let g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        g.pending.get(id).map(|slot| slot.view.from_node_id.clone())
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

/// Read one line of at most `limit` bytes.
async fn read_line<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    limit: u64,
    timeout: Duration,
) -> Result<Vec<u8>> {
    let mut line = Vec::new();
    tokio::time::timeout(timeout, reader.take(limit).read_until(b'\n', &mut line))
        .await
        .context("timed out waiting for the other device")??;
    if line.pop() != Some(b'\n') {
        return Err(anyhow!("the other device closed the connection"));
    }
    Ok(line)
}

async fn write_line(out: &mut OwnedWriteHalf, value: &impl Serialize) -> Result<()> {
    let mut raw = serde_json::to_vec(value)?;
    raw.push(b'\n');
    out.write_all(&raw).await?;
    Ok(())
}

async fn handle_tcp_conn(
    stream: TcpStream,
    remote: SocketAddr,
    state: Arc<Mutex<PairState>>,
) -> Result<()> {
    let (read_half, mut out) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let reply = match host_pairing(&mut reader, &mut out, remote, &state).await {
        Ok(ticket) => HostReply {
            ok: true,
            ticket: Some(ticket),
            ..Default::default()
        },
        Err(err) => HostReply {
            error: Some(format!("{err:#}")),
            ..Default::default()
        },
    };
    write_line(&mut out, &reply).await?;
    let _ = out.shutdown().await;
    Ok(())
}

/// The host's side. An error goes to the joiner as its reason.
async fn host_pairing(
    reader: &mut BufReader<OwnedReadHalf>,
    out: &mut OwnedWriteHalf,
    remote: SocketAddr,
    state: &Arc<Mutex<PairState>>,
) -> Result<String> {
    let step = Duration::from_secs(10);
    let raw = read_line(reader, MAX_REQUEST_LINE, step).await?;
    let hello: Hello = serde_json::from_slice(&raw)
        .ok()
        .filter(|h: &Hello| h.op == "hello" && h.v == PROTOCOL)
        .ok_or_else(|| anyhow!("Update the app on both devices, then try again"))?;
    let host_id = {
        let g = state.lock().unwrap_or_else(|e| e.into_inner());
        let me = g.identity.as_ref().map(|id| id.node_id.clone());
        me.ok_or_else(|| anyhow!("This device is not ready yet, try again"))?
    };
    let is_node_id = hello.node_id.len() == 64
        && hello.node_id.bytes().all(|b| b.is_ascii_hexdigit())
        && hello.node_id != host_id;
    if !is_node_id {
        return Err(anyhow!("Invalid pairing request"));
    }

    let host_nonce = hex(&random_bytes::<16>());
    let first = HostReply {
        ok: true,
        node_id: Some(host_id.clone()),
        nonce: Some(host_nonce.clone()),
        ..Default::default()
    };
    write_line(out, &first).await?;

    let raw = read_line(reader, MAX_REQUEST_LINE, step).await?;
    let reveal: Reveal = serde_json::from_slice(&raw).context("Invalid pairing request")?;
    if commitment(&reveal.nonce) != hello.commit {
        return Err(anyhow!("Invalid pairing request"));
    }
    let pin = match &reveal.proof {
        Some(proof) => {
            check_code(state, proof, &hello.node_id, &host_id, &reveal.nonce, &host_nonce)?;
            String::new()
        }
        None => pair_pin(&hello.node_id, &host_id, &reveal.nonce, &host_nonce),
    };

    let id = format!("pr-{}", hex(&random_bytes::<8>()));
    let remote_ip = remote.ip().to_string();
    let name: String = hello
        .name
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect();
    let view = PendingPairRequest {
        id: id.clone(),
        from_node_id: hello.node_id,
        from_name: if name.is_empty() {
            remote_ip.clone()
        } else {
            name
        },
        from_os: hello.os.chars().take(16).collect(),
        pin: pin.clone(),
        remote_addr: remote_ip.clone(),
        expires_at_ms: now_ms() + ACCEPT_SECS * 1000,
    };
    let (tx, rx) = oneshot::channel();
    {
        let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
        // A device that asks again replaces its own request.
        g.pending
            .retain(|_, slot| slot.view.remote_addr != remote_ip);
        if g.pending.len() >= MAX_PENDING {
            return Err(anyhow!("Too many pair requests, try again in a minute"));
        }
        let slot = PendingSlot {
            view: view.clone(),
            tx: Some(tx),
        };
        g.pending.insert(id.clone(), slot);
    }
    let hint = if pin.is_empty() {
        "It knows your 6-digit code. Open the app to accept it.".to_string()
    } else {
        format!(
            "Open the app and compare the code {} {}",
            &pin[..3],
            &pin[3..]
        )
    };
    crate::app::notify_local(&format!("Pair request \u{b7} {}", view.from_name), &hint);

    let mut rest = Vec::new();
    let mut from_joiner = reader.take(1);
    let outcome = tokio::select! {
        answer = tokio::time::timeout(Duration::from_secs(ACCEPT_SECS), rx) => match answer {
            Ok(Ok(Ok(ticket))) => Ok(ticket),
            Ok(Ok(Err(reason))) => Err(anyhow!("{reason}")),
            _ => Err(anyhow!("The other device did not accept in time")),
        },
        // The joiner sends nothing more, so this ends only when it is gone.
        _ = from_joiner.read_to_end(&mut rest) => Err(anyhow!("cancelled")),
    };
    let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
    g.pending.remove(&id);
    outcome
}

/// A right code works once. Too many wrong ones throw it away.
fn check_code(
    state: &Arc<Mutex<PairState>>,
    proof: &str,
    joiner: &str,
    host: &str,
    joiner_nonce: &str,
    host_nonce: &str,
) -> Result<()> {
    let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
    let active = g
        .short_code
        .as_mut()
        .filter(|sc| sc.expires_at > Instant::now())
        .ok_or_else(|| anyhow!("That code has expired. Make a new one on the other device."))?;
    if code_proof(&active.code, joiner, host, joiner_nonce, host_nonce) == proof {
        g.short_code = None;
        return Ok(());
    }
    active.wrong_tries += 1;
    if active.wrong_tries >= MAX_CODE_TRIES {
        g.short_code = None;
        return Err(anyhow!(
            "Too many wrong codes. Make a new one on the other device."
        ));
    }
    Err(anyhow!("Wrong code"))
}

/// Broadcast a LAN discovery ping and collect nearby Koyuki devices within `timeout_ms`.
pub async fn discover_nearby(me: &LocalIdentity, timeout_ms: u64) -> Result<Vec<NearbyDevice>> {
    let wait = Duration::from_millis(timeout_ms.clamp(300, 3000));
    // A broadcast leaves through one network only, so send one from each network's address.
    let mut from = vec![Ipv4Addr::UNSPECIFIED];
    from.extend(me.lan_ips.iter().copied());
    let scans = from.into_iter().map(|ip| discover_from(ip, me, wait));
    let mut found: HashMap<String, NearbyDevice> = HashMap::new();
    for device in futures_util::future::join_all(scans)
        .await
        .into_iter()
        .filter_map(Result::ok)
        .flatten()
    {
        found.entry(device.node_id.clone()).or_insert(device);
    }
    let mut list: Vec<NearbyDevice> = found.into_values().collect();
    list.sort_by_key(|a| a.name.to_lowercase());
    Ok(list)
}

async fn discover_from(
    ip: Ipv4Addr,
    me: &LocalIdentity,
    wait: Duration,
) -> Result<Vec<NearbyDevice>> {
    let sock = UdpSocket::bind((ip, 0)).await?;
    sock.set_broadcast(true)?;
    let ping = serde_json::to_vec(&UdpPacket::Discover {
        node_id: me.node_id.clone(),
    })?;
    sock.send_to(&ping, ("255.255.255.255", LAN_PAIR_UDP_PORT))
        .await?;

    let mut found = Vec::new();
    let deadline = Instant::now() + wait;
    let mut buf = [0u8; 2048];
    while let Some(rem) = deadline.checked_duration_since(Instant::now()) {
        let Ok(Ok((n, remote))) = tokio::time::timeout(rem, sock.recv_from(&mut buf)).await else {
            break;
        };
        if let Ok(UdpPacket::Here {
            node_id,
            name,
            os,
            device_kind,
            tcp_port,
            has_code,
        }) = serde_json::from_slice::<UdpPacket>(&buf[..n])
            && node_id != me.node_id
            && !node_id.is_empty()
        {
            found.push(NearbyDevice {
                node_id,
                name,
                os,
                device_kind,
                addr: remote.ip().to_string(),
                tcp_port,
                has_code,
            });
        }
    }
    Ok(found)
}

/// A pair request that waits for the other device's user.
pub struct PairAttempt {
    /// The only device whose ticket may be used.
    pub host_node_id: String,
    /// The PIN that the other device must show too.
    pub pin: String,
    reader: BufReader<OwnedReadHalf>,
    _out: OwnedWriteHalf,
}

impl PairAttempt {
    /// Ask the device at `addr:tcp_port` to pair. `code` is the 6-digit code that it shows, if any.
    pub async fn start(
        device: &NearbyDevice,
        me: &LocalIdentity,
        code: Option<&str>,
    ) -> Result<Self> {
        let ip: IpAddr = device.addr.parse().context("invalid nearby device IP")?;
        let connect = TcpStream::connect(SocketAddr::new(ip, device.tcp_port));
        let stream = tokio::time::timeout(Duration::from_secs(5), connect)
            .await
            .context("could not connect to nearby device")??;
        let (read_half, mut out) = stream.into_split();
        let mut reader = BufReader::new(read_half);

        let nonce = hex(&random_bytes::<16>());
        let hello = Hello {
            op: "hello".into(),
            v: PROTOCOL,
            node_id: me.node_id.clone(),
            name: me.name.clone(),
            os: me.os.clone(),
            commit: commitment(&nonce),
        };
        write_line(&mut out, &hello).await?;
        // An app from before this protocol just closes the connection.
        let first = read_reply(&mut reader, MAX_REQUEST_LINE, Duration::from_secs(10))
            .await
            .context(UPDATE_HINT)?;
        let (host, host_nonce) = first
            .node_id
            .zip(first.nonce)
            .ok_or_else(|| anyhow!("{UPDATE_HINT}"))?;
        if host != device.node_id {
            return Err(anyhow!("Another device answered. Scan again."));
        }
        let proof =
            code.map(|c| code_proof(&digits(c), &me.node_id, &host, &nonce, &host_nonce));
        let pin = pair_pin(&me.node_id, &host, &nonce, &host_nonce);
        write_line(&mut out, &Reveal { nonce, proof }).await?;
        Ok(Self {
            host_node_id: host,
            pin,
            reader,
            _out: out,
        })
    }

    /// Wait until the other device's user accepts.
    pub async fn ticket(mut self) -> Result<String> {
        let wait = Duration::from_secs(ACCEPT_SECS + 10);
        read_reply(&mut self.reader, MAX_TICKET_LINE, wait)
            .await?
            .ticket
            .filter(|t| !t.trim().is_empty())
            .ok_or_else(|| anyhow!("empty ticket received"))
    }
}

async fn read_reply(
    reader: &mut BufReader<OwnedReadHalf>,
    limit: u64,
    timeout: Duration,
) -> Result<HostReply> {
    let raw = read_line(reader, limit, timeout).await?;
    let reply: HostReply = serde_json::from_slice(&raw)?;
    if reply.ok {
        return Ok(reply);
    }
    let reason = reply.error.unwrap_or_else(|| "Pairing declined".into());
    Err(anyhow!("{reason}"))
}

/// Find the device that shows `code` and get its ticket. Returns its node id with it.
pub async fn redeem_short_code(code: &str, me: &LocalIdentity) -> Result<(String, String)> {
    let clean = digits(code);
    if clean.len() != 6 {
        return Err(anyhow!("Enter the 6-digit code shown on the other device"));
    }
    let hosts = discover_nearby(me, 1500).await?;
    let mut last = anyhow!(
        "No device on this Wi-Fi shows a code right now. Make sure both devices are on the same network."
    );
    for device in hosts.iter().filter(|d| d.has_code) {
        let attempt = async {
            let attempt = PairAttempt::start(device, me, Some(&clean)).await?;
            let host = attempt.host_node_id.clone();
            Ok::<_, anyhow::Error>((host, attempt.ticket().await?))
        };
        match attempt.await {
            Ok(done) => return Ok(done),
            Err(err) => last = err.context(device.name.clone()),
        }
    }
    Err(last)
}
/// Minimal pure-Rust SHA-256 (FIPS 180-4) so LAN pairing needs no extra crate dependency.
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

    const HOST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const JOINER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn identity(node_id: &str, name: &str) -> LocalIdentity {
        LocalIdentity {
            node_id: node_id.into(),
            name: name.into(),
            os: "linux".into(),
            device_kind: "laptop".into(),
            lan_ips: vec![],
        }
    }

    async fn host() -> (LanPairService, NearbyDevice) {
        let svc = LanPairService::start(Some(identity(HOST, "pc-a")))
            .await
            .unwrap();
        let device = NearbyDevice {
            node_id: HOST.into(),
            name: "pc-a".into(),
            os: "windows".into(),
            device_kind: "desktop".into(),
            addr: "127.0.0.1".into(),
            tcp_port: svc.tcp_port(),
            has_code: true,
        };
        (svc, device)
    }

    async fn wait_pending(svc: &LanPairService) -> PendingPairRequest {
        for _ in 0..80 {
            if let Some(first) = svc.list_pending_requests().into_iter().next() {
                return first;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("no pending request");
    }

    /// `LanPairing.kt` must give the same results for these.
    #[test]
    fn hashes_match_the_phone() {
        assert_eq!(
            commitment("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let pin = pair_pin("j", "h", "1", "2");
        assert_eq!(pin.len(), 6);
        assert_ne!(pin, pair_pin("j", "x", "1", "2"));
        assert_ne!(pin, pair_pin("x", "h", "1", "2"));
    }

    #[tokio::test]
    async fn nearby_pairing_shows_the_same_pin_and_needs_accept() {
        let (svc, device) = host().await;
        let me = identity(JOINER, "laptop-b");

        let attempt = PairAttempt::start(&device, &me, None).await.unwrap();
        let pending = wait_pending(&svc).await;
        assert_eq!(attempt.pin, pending.pin);
        assert_eq!(attempt.host_node_id, HOST);
        assert_eq!(svc.pending_node_id(&pending.id).as_deref(), Some(JOINER));
        assert!(svc.respond_pending(&pending.id, Ok("koyuki1:approved".into())));
        assert_eq!(attempt.ticket().await.unwrap(), "koyuki1:approved");

        let declined = PairAttempt::start(&device, &me, None).await.unwrap();
        let pending = wait_pending(&svc).await;
        assert!(svc.respond_pending(&pending.id, Err("Declined by user".into())));
        let err = declined.ticket().await.unwrap_err();
        assert_eq!(err.to_string(), "Declined by user");

        // A joiner that gives up takes its request away.
        let gone = PairAttempt::start(&device, &me, None).await.unwrap();
        wait_pending(&svc).await;
        drop(gone);
        for _ in 0..80 {
            if svc.list_pending_requests().is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("the request stayed after its joiner left");
    }

    #[tokio::test]
    async fn short_code_needs_accept_and_dies_after_wrong_tries() {
        let (svc, device) = host().await;
        let me = identity(JOINER, "laptop-b");

        svc.register_short_code("654 321", 60);
        let wrong = PairAttempt::start(&device, &me, Some("111111")).await.unwrap();
        assert_eq!(wrong.ticket().await.unwrap_err().to_string(), "Wrong code");
        let right = PairAttempt::start(&device, &me, Some("654321")).await.unwrap();
        let pending = wait_pending(&svc).await;
        assert!(pending.pin.is_empty());
        assert!(svc.respond_pending(&pending.id, Ok("koyuki1:code".into())));
        assert_eq!(right.ticket().await.unwrap(), "koyuki1:code");

        svc.register_short_code("654321", 60);
        for _ in 0..MAX_CODE_TRIES {
            let wrong = PairAttempt::start(&device, &me, Some("000000")).await.unwrap();
            assert!(wrong.ticket().await.is_err());
        }
        let late = PairAttempt::start(&device, &me, Some("654321")).await.unwrap();
        assert!(late.ticket().await.is_err(), "the code must be gone");
    }

    #[tokio::test]
    async fn old_and_oversized_requests_are_refused() {
        let (svc, _) = host().await;
        for request in [
            b"{\"op\":\"redeem_code\",\"code\":\"654321\"}\n".to_vec(),
            vec![b'x'; 8 * 1024],
        ] {
            let addr = SocketAddr::from(([127, 0, 0, 1], svc.tcp_port()));
            let mut stream = TcpStream::connect(addr).await.unwrap();
            stream.write_all(&request).await.unwrap();
            let mut answer = Vec::new();
            let read = stream.read_to_end(&mut answer);
            // Closing with unread bytes may reset the connection instead.
            let _ = tokio::time::timeout(Duration::from_secs(3), read)
                .await
                .expect("the host must end the connection");
            assert!(!String::from_utf8_lossy(&answer).contains("koyuki1:"));
        }
        assert!(svc.list_pending_requests().is_empty());
    }
}
