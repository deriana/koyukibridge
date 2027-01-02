// Clean 3-in-1 Pair Device modal:
// 1. Show QR Code & 6-Digit LAN Code (for pairing a Phone via QR or a Laptop/PC via 6-digit code)
// 2. Connect to a Device: Nearby auto-discovery on Wi-Fi (6-digit PIN confirm) + 6-digit code + koyuki1: fallback
import { useCallback, useEffect, useState } from "react";
import type { FormEvent, ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import QRCode from "qrcode";
import { Btn, Icon, deviceIcon } from "../ui";

interface PairSessionView {
  ticket: string;
  short_code: string;
  expires_at_ms: number;
}

interface NearbyDevice {
  node_id: string;
  name: string;
  os: string;
  device_kind: string;
  addr: string;
  tcp_port: number;
  has_code: boolean;
}

/** A pair request that we sent, with the PIN once both devices know it. */
interface Outgoing {
  name: string;
  pin?: string;
  /** Set when the other device accepted. Pairing goes on only after the user compared the PIN. */
  offer?: { node_id: string; ticket: string };
}

export interface PendingPairRequest {
  id: string;
  from_node_id: string;
  from_name: string;
  from_os: string;
  /** Empty when the other device typed our 6-digit code. */
  pin: string;
  remote_addr: string;
  expires_at_ms: number;
}

export const fmt6 = (code: string) => (code.length === 6 ? `${code.slice(0, 3)} ${code.slice(3)}` : code);

export function PairModal({
  requests,
  pairedNodeIds,
  onPaired,
  onNotify,
  onClose,
}: {
  /** Incoming pair requests: this window covers the page that shows them otherwise. */
  requests: ReactNode;
  pairedNodeIds: Set<string>;
  onPaired: () => void;
  onNotify: (kind: "ok" | "err" | "info", text: string) => void;
  onClose: () => void;
}) {
  const [mode, setMode] = useState<"invite" | "join">("invite");
  const [session, setSession] = useState<PairSessionView | null>(null);
  const [qrUrl, setQrUrl] = useState<string>("");
  const [creating, setCreating] = useState(false);
  const [secsLeft, setSecsLeft] = useState(0);
  const [showTicket, setShowTicket] = useState(false);

  const [nearby, setNearby] = useState<NearbyDevice[]>([]);
  const [scanning, setScanning] = useState(false);
  const [outgoing, setOutgoing] = useState<Outgoing | null>(null);
  const [codeInput, setCodeInput] = useState("");
  const [joiningCode, setJoiningCode] = useState(false);
  const [showManualTicket, setShowManualTicket] = useState(false);
  const [ticketInput, setTicketInput] = useState("");
  const [joiningTicket, setJoiningTicket] = useState(false);

  const createSession = useCallback(async () => {
    setCreating(true);
    try {
      const s = await invoke<PairSessionView>("pair_create_session", { ttlSecs: 120 });
      setSession(s);
      const dataUrl = await QRCode.toDataURL(s.ticket, {
        width: 220,
        margin: 2,
        color: { dark: "#0B111A", light: "#FFFFFF" },
      });
      setQrUrl(dataUrl);
    } catch (err) {
      onNotify("err", `Could not start pairing: ${err}`);
    } finally {
      setCreating(false);
    }
  }, [onNotify]);

  const scanNearby = useCallback(async () => {
    setScanning(true);
    try {
      const list = await invoke<NearbyDevice[]>("pair_discover_nearby");
      setNearby(list);
    } catch {
      // ignore transient UDP scan errors
    } finally {
      setScanning(false);
    }
  }, []);

  useEffect(() => {
    if (mode === "invite" && !session) {
      void createSession();
    }
  }, [mode, session, createSession]);

  useEffect(() => {
    if (mode !== "join") return;
    void scanNearby();
    const timer = window.setInterval(() => void scanNearby(), 3000);
    return () => window.clearInterval(timer);
  }, [mode, scanNearby]);

  useEffect(() => {
    if (!session) return;
    const tick = () => setSecsLeft(Math.max(0, Math.ceil((session.expires_at_ms - Date.now()) / 1000)));
    tick();
    const timer = window.setInterval(tick, 1000);
    return () => window.clearInterval(timer);
  }, [session]);

  const copyTicket = () => {
    if (!session) return;
    void navigator.clipboard.writeText(session.ticket).then(
      () => onNotify("ok", "Copied koyuki1:... ticket"),
      (err) => onNotify("err", `Copy failed: ${err}`),
    );
  };

  const pairNearby = async (dev: NearbyDevice) => {
    setOutgoing({ name: dev.name });
    const stop = await listen<string>("pair-pin", (e) =>
      setOutgoing((now) => now && { ...now, pin: e.payload }),
    );
    try {
      const offer = await invoke<Outgoing["offer"]>("pair_request_nearby", { device: dev });
      setOutgoing((now) => now && { ...now, offer });
    } catch (err) {
      onNotify("err", String(err));
      setOutgoing(null);
    } finally {
      stop();
    }
  };

  const confirmOffer = async (offer: NonNullable<Outgoing["offer"]>) => {
    setOutgoing(null);
    try {
      const peerName = await invoke<string>("pair_join_ticket", { ticket: offer.ticket, nodeId: offer.node_id });
      onNotify("ok", `Paired with ${peerName}`);
      onPaired();
      onClose();
    } catch (err) {
      onNotify("err", String(err));
    }
  };

  const submitCode = async (e: FormEvent) => {
    e.preventDefault();
    const digits = codeInput.replace(/\D/g, "");
    if (digits.length !== 6) return;
    setJoiningCode(true);
    try {
      const peerName = await invoke<string>("pair_join_short_code", { code: digits });
      onNotify("ok", `Paired with ${peerName}`);
      onPaired();
      onClose();
    } catch (err) {
      onNotify("err", String(err));
    } finally {
      setJoiningCode(false);
    }
  };

  const submitTicket = async (e: FormEvent) => {
    e.preventDefault();
    if (!ticketInput.trim()) return;
    setJoiningTicket(true);
    try {
      const peerName = await invoke<string>("pair_join_ticket", { ticket: ticketInput.trim() });
      onNotify("ok", `Paired with ${peerName}`);
      onPaired();
      onClose();
    } catch (err) {
      onNotify("err", String(err));
    } finally {
      setJoiningTicket(false);
    }
  };

  const mm = Math.floor(secsLeft / 60);
  const ss = String(secsLeft % 60).padStart(2, "0");
  const expired = session !== null && session.expires_at_ms <= Date.now();

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div
        className="card"
        style={{
          width: "min(520px, 94vw)",
          maxHeight: "90vh",
          overflowY: "auto",
          gap: 14,
          padding: 20,
        }}
        onClick={(e) => e.stopPropagation()}
      >
        <div className="between">
          <div className="row">
            <Icon name="qr_code" size={20} className="accent" />
            <div>
              <h2 style={{ margin: 0 }}>Pair a device</h2>
              <span className="sub">Connect a phone, laptop, or another PC</span>
            </div>
          </div>
          <Btn icon="close" look="sm" onClick={onClose}>
            Close
          </Btn>
        </div>

        {requests}

        <div className="chips">
          <button
            type="button"
            className={`chip ${mode === "invite" ? "active" : ""}`}
            onClick={() => setMode("invite")}
          >
            Show QR & 6-digit code
          </button>
          <button
            type="button"
            className={`chip ${mode === "join" ? "active" : ""}`}
            onClick={() => setMode("join")}
          >
            Connect to a device
          </button>
        </div>

        {mode === "invite" ? (
          <div className="stack" style={{ gap: 14, alignItems: "center", textAlign: "center" }}>
            {qrUrl && !expired ? (
              <div
                style={{
                  background: "#FFFFFF",
                  padding: 12,
                  borderRadius: 14,
                  display: "inline-flex",
                  boxShadow: "0 6px 24px rgba(0,0,0,0.28)",
                }}
              >
                <img src={qrUrl} alt="Koyuki pairing QR code" width={200} height={200} style={{ display: "block" }} />
              </div>
            ) : (
              <div className="tile" style={{ width: 224, height: 224, justifyContent: "center", alignItems: "center" }}>
                <span className="sub">
                  {creating ? "Generating QR..." : expired ? "This code has expired. Press New code." : "Unavailable"}
                </span>
              </div>
            )}

            <div className="stack" style={{ gap: 4, alignItems: "center" }}>
              <span className="sub">Scan this with Koyuki Lynk on your phone, or enter the code on another PC on the same Wi-Fi</span>
              {session && !expired && (
                <div
                  className="mono accent"
                  style={{
                    fontSize: 30,
                    fontWeight: 700,
                    letterSpacing: "0.14em",
                    padding: "8px 18px",
                    borderRadius: 10,
                    background: "var(--surface-2, rgba(173,198,255,0.08))",
                  }}
                >
                  {fmt6(session.short_code)}
                </div>
              )}
              <div className="row tight" style={{ marginTop: 4 }}>
                <span className={`badge ${secsLeft === 0 ? "t-err" : "soft"}`}>
                  {secsLeft > 0 ? `Expires in ${mm}:${ss}` : "Expired"}
                </span>
                <Btn icon="refresh" look="sm" disabled={creating} onClick={() => void createSession()}>
                  New code
                </Btn>
                <Btn icon="content_copy" look="sm" disabled={!session || expired} onClick={copyTicket}>
                  Copy ticket
                </Btn>
              </div>
            </div>

            {session && !expired && (
              <div style={{ width: "100%", textAlign: "left" }}>
                <button
                  type="button"
                  className="btn sm link"
                  onClick={() => setShowTicket((v) => !v)}
                >
                  {showTicket ? "Hide koyuki1:... ticket" : "Pairing over a different network? Show koyuki1:... ticket"}
                </button>
                {showTicket && (
                  <pre className="clip mono" style={{ marginTop: 6, fontSize: 11 }}>
                    {session.ticket}
                  </pre>
                )}
              </div>
            )}
          </div>
        ) : (
          <div className="stack" style={{ gap: 14 }}>
            {outgoing && (
              <div className="tile" style={{ borderColor: "var(--accent)", gap: 6, padding: 14 }}>
                <div className="between">
                  <strong>
                    {outgoing.offer
                      ? `${outgoing.name} accepted. Is the code the same there?`
                      : `Waiting for ${outgoing.name} to accept...`}
                  </strong>
                  {!outgoing.offer && <span className="badge soft">Confirm on other device</span>}
                </div>
                <span className="sub">Continue only if both screens show this code:</span>
                <div className="mono accent" style={{ fontSize: 26, fontWeight: 700, letterSpacing: "0.14em" }}>
                  {outgoing.pin ? fmt6(outgoing.pin) : "..."}
                </div>
                {outgoing.offer && (
                  <div className="row tight">
                    <Btn icon="check_circle" look="primary" onClick={() => void confirmOffer(outgoing.offer!)}>
                      Same code, pair
                    </Btn>
                    <Btn icon="close" look="danger" onClick={() => setOutgoing(null)}>
                      Different, cancel
                    </Btn>
                  </div>
                )}
              </div>
            )}

            <div className="stack" style={{ gap: 8 }}>
              <div className="between">
                <h3>Nearby on Wi-Fi</h3>
                <Btn icon="refresh" look="sm" disabled={scanning} onClick={() => void scanNearby()}>
                  {scanning ? "Scanning..." : "Scan"}
                </Btn>
              </div>
              {nearby.length === 0 ? (
                <div className="tile">
                  <span className="sub">
                    {scanning
                      ? "Looking for Koyuki devices on your Wi-Fi..."
                      : "No nearby Koyuki devices found yet. Make sure Koyuki Lynk is open on the other device on the same Wi-Fi."}
                  </span>
                </div>
              ) : (
                nearby.map((d) => {
                  const already = pairedNodeIds.has(d.node_id);
                  const kind = d.device_kind === "phone" || d.device_kind === "laptop" ? d.device_kind : "desktop";
                  return (
                    <div
                      key={d.node_id}
                      className="tile"
                      style={{ flexDirection: "row", alignItems: "center", justifyContent: "space-between", gap: 10 }}
                    >
                      <div className="row nowrap truncate" style={{ gap: 10 }}>
                        <Icon name={deviceIcon(kind)} size={18} className="accent" />
                        <div className="stack truncate" style={{ gap: 1 }}>
                          <strong className="truncate">{d.name}</strong>
                          <span className="sub mono" style={{ fontSize: 11 }}>{`${d.os} · ${d.addr}`}</span>
                        </div>
                      </div>
                      {already ? (
                        <span className="badge t-ok">Paired</span>
                      ) : (
                        <Btn
                          look="sm primary"
                          disabled={outgoing !== null}
                          onClick={() => void pairNearby(d)}
                        >
                          Pair
                        </Btn>
                      )}
                    </div>
                  );
                })
              )}
            </div>

            <div className="stack" style={{ gap: 6 }}>
              <h3>Enter 6-digit code</h3>
              <span className="sub">Type the 6-digit code shown on another PC, laptop, or phone on this Wi-Fi.</span>
              <form className="row nowrap" onSubmit={submitCode}>
                <input
                  className="field mono"
                  style={{ letterSpacing: "0.14em", fontSize: 16 }}
                  inputMode="numeric"
                  maxLength={7}
                  placeholder="482 915"
                  value={codeInput}
                  onChange={(e) => setCodeInput(e.target.value)}
                />
                <Btn
                  type="submit"
                  look="primary"
                  disabled={joiningCode || codeInput.replace(/\D/g, "").length !== 6}
                >
                  {joiningCode ? "Connecting..." : "Connect"}
                </Btn>
              </form>
            </div>

            <div className="stack" style={{ gap: 6 }}>
              <button
                type="button"
                className="btn sm link"
                style={{ alignSelf: "flex-start" }}
                onClick={() => setShowManualTicket((v) => !v)}
              >
                {showManualTicket ? "Hide koyuki1:... ticket box" : "Different network? Paste a koyuki1:... ticket"}
              </button>
              {showManualTicket && (
                <form className="row nowrap" onSubmit={submitTicket}>
                  <input
                    className="field mono"
                    placeholder="koyuki1:..."
                    value={ticketInput}
                    onChange={(e) => setTicketInput(e.target.value)}
                  />
                  <Btn type="submit" look="primary" disabled={joiningTicket || !ticketInput.trim()}>
                    {joiningTicket ? "Joining..." : "Join"}
                  </Btn>
                </form>
              )}
            </div>
          </div>
        )}
      </div>
    </div>
  );
}
