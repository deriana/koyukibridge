import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { ComponentType } from "react";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import type { IconName } from "./icons";
import { PhoneMirrorModal } from "./components/PhoneMirrorModal";
import { Deck } from "./pages/deck";
import { Messages } from "./pages/messages";
import { Notifications } from "./pages/notifications";
import { Applications, Control, Monitor } from "./pages/peer";
import { Photos } from "./pages/photos";
import { Settings, Terminal } from "./pages/system";
import { Timeline } from "./pages/timeline";
import { Clipboard, Files, Screen } from "./pages/workspace";
import type { ActiveCall, BridgeSettings, Ctx, PeerView, Shot, TabId, Transfer } from "./types";
import { Btn, Icon, Skeleton, deviceIcon, formatBytes, inferDeviceKind } from "./ui";

const PHONE_NAV: { group: string; items: { id: TabId; label: string; icon: IconName }[] }[] = [
  {
    group: "PHONE",
    items: [
      { id: "control", label: "Home", icon: "home" },
      { id: "timeline", label: "Timeline", icon: "history" },
      { id: "notifications", label: "Notifications", icon: "notifications" },
      { id: "messages", label: "Messages", icon: "chat" },
      { id: "photos", label: "Photos", icon: "photo_library" },
      { id: "files", label: "Files & Drop", icon: "folder_open" },
      { id: "clipboard", label: "Clipboard & OTP", icon: "content_paste" },
      { id: "apps", label: "Apps & Mirror", icon: "apps" },
      { id: "deck", label: "Control Deck", icon: "grid_view" },
    ],
  },
  { group: "PREFERENCES", items: [{ id: "settings", label: "Settings", icon: "settings" }] },
];

const PC_NAV: { group: string; items: { id: TabId; label: string; icon: IconName }[] }[] = [
  {
    group: "DEVICE",
    items: [
      { id: "control", label: "Home", icon: "home" },
      { id: "timeline", label: "Timeline", icon: "history" },
      { id: "files", label: "Files & Drop", icon: "folder_open" },
      { id: "clipboard", label: "Clipboard & OTP", icon: "content_paste" },
      { id: "screen", label: "Remote Screen", icon: "screenshot_monitor" },
      { id: "photos", label: "Photos", icon: "photo_library" },
    ],
  },
  {
    group: "SYSTEM",
    items: [
      { id: "monitor", label: "System Monitor", icon: "monitoring" },
      { id: "apps", label: "Applications", icon: "apps" },
      { id: "terminal", label: "Terminal & SSH", icon: "terminal" },
      { id: "deck", label: "Control Deck", icon: "grid_view" },
    ],
  },
  { group: "PREFERENCES", items: [{ id: "settings", label: "Settings", icon: "settings" }] },
];

const PAGES: Record<TabId, ComponentType<{ ctx: Ctx }>> = {
  control: Control,
  timeline: Timeline,
  notifications: Notifications,
  messages: Messages,
  photos: Photos,
  files: Files,
  clipboard: Clipboard,
  screen: Screen,
  monitor: Monitor,
  apps: Applications,
  deck: Deck,
  terminal: Terminal,
  settings: Settings,
};

const baseName = (path: string) => path.split(/[\\/]/).filter(Boolean).pop() ?? path;

export default function App() {
  const [tab, setTab] = useState<TabId>("control");
  const [peers, setPeers] = useState<PeerView[]>([]);
  const [peersLoaded, setPeersLoaded] = useState(false);
  const [ipcError, setIpcError] = useState<string | null>(null);
  const [name, setName] = useState("");
  const [settings, setSettings] = useState<BridgeSettings | null>(null);
  const [transfers, setTransfers] = useState<Transfer[]>([]);
  const [shot, setShot] = useState<Shot | null>(null);
  const [calls, setCalls] = useState<ActiveCall[]>([]);
  const [mirrorPeer, setMirrorPeer] = useState<string | null>(null);
  const [toast, setToast] = useState<{ id: number; kind: "ok" | "err" | "info"; text: string } | null>(null);
  const nextId = useRef(1);

  const notify: Ctx["notify"] = useCallback((kind, text) => setToast({ id: nextId.current++, kind, text }), []);

  useEffect(() => {
    if (!toast) return;
    const timer = window.setTimeout(() => setToast(null), toast.kind === "err" ? 8000 : 3000);
    return () => window.clearTimeout(timer);
  }, [toast]);

  const loadPeers = useCallback(async () => {
    try {
      const list = await invoke<PeerView[]>("list_peers");
      setPeers(list);
      setIpcError(null);
      setName((current) => {
        if (list.some((p) => p.record.name === current)) return current;
        return (list.find((p) => p.presence.state === "online") ?? list[0])?.record.name ?? "";
      });
    } catch (err) {
      setIpcError(String(err));
    } finally {
      setPeersLoaded(true);
    }
  }, []);

  useEffect(() => {
    void loadPeers();
    const timer = window.setInterval(loadPeers, 15000);
    return () => window.clearInterval(timer);
  }, [loadPeers]);

  const reloadSettings = useCallback(() => {
    invoke<BridgeSettings>("get_settings").then(setSettings, (err) => notify("err", `Could not load settings: ${err}`));
  }, [notify]);

  useEffect(reloadSettings, [reloadSettings]);

  const loadCalls = useCallback(() => {
    invoke<ActiveCall[]>("list_active_calls").then(setCalls, () => {});
  }, []);

  useEffect(() => {
    loadCalls();
    const timer = window.setInterval(loadCalls, 1500);
    return () => window.clearInterval(timer);
  }, [loadCalls]);

  const saveSetting: Ctx["saveSetting"] = (key, value) => {
    invoke<BridgeSettings>("set_setting", { key, value }).then(
      (saved) => {
        setSettings(saved);
        notify("ok", `Saved ${key}`);
      },
      (err) => notify("err", `Could not save ${key}: ${err}`),
    );
  };

  const renamePeer: Ctx["renamePeer"] = async (nodeId, alias) => {
    try {
      const saved = await invoke<BridgeSettings>("set_peer_alias", { nodeId, alias });
      setSettings(saved);
      notify("ok", alias.trim() ? `Renamed device to ${alias.trim()}` : "Reset device name");
    } catch (err) {
      notify("err", `Could not rename device: ${err}`);
    }
  };

  const peerDisplayName: Ctx["peerDisplayName"] = (p) =>
    settings?.peer_aliases?.[p.record.node_id]?.trim() || p.record.name;

  const run: Ctx["run"] = async (command, args, done) => {
    try {
      await invoke(command, args);
      notify("ok", done);
      return true;
    } catch (err) {
      notify("err", String(err));
      return false;
    }
  };

  const track: Ctx["track"] = async (file, direction, job) => {
    const id = nextId.current++;
    const update = (change: Partial<Transfer>) =>
      setTransfers((all) => all.map((t) => (t.id === id ? { ...t, ...change } : t)));
    setTransfers((all) => [{ id, name: file, direction, state: "active" as const, detail: "" }, ...all].slice(0, 12));
    try {
      update({ state: "done", detail: formatBytes(await job()) });
      return true;
    } catch (err) {
      update({ state: "failed", detail: String(err) });
      notify("err", `${file}: ${err}`);
      return false;
    }
  };

  const sendFiles: Ctx["sendFiles"] = async (paths) => {
    if (!name) return;
    let sent = 0;
    for (const filePath of paths) {
      const ok = await track(baseName(filePath), "up", async () => {
        const [, bytes] = await invoke<[number, number]>("drop_file", { peer: name, filePath });
        return bytes;
      });
      if (ok) sent++;
    }
    if (sent) notify("ok", `Sent ${sent === 1 ? baseName(paths[0]) : `${sent} items`} to ${name}`);
  };

  const pickAndSend = async () => {
    const picked = await open({ multiple: true, directory: false });
    if (picked) await sendFiles(Array.isArray(picked) ? picked : [picked]);
  };

  const pickAndSendFolder = async () => {
    const picked = await open({ multiple: false, directory: true });
    if (typeof picked === "string") await sendFiles([picked]);
  };

  const peer = peers.find((p) => p.record.name === name) ?? null;
  const peerDeviceKind = inferDeviceKind(peer);
  const isPhone = peerDeviceKind === "phone";
  const nav = useMemo(() => (isPhone ? PHONE_NAV : PC_NAV), [isPhone]);

  // Keep selected tab valid when switching between Phone and PC peers.
  useEffect(() => {
    const valid = nav.some((g) => g.items.some((it) => it.id === tab));
    if (!valid) setTab("control");
  }, [nav, tab]);

  const onlineIds = new Set(peers.filter((p) => p.presence.state === "online").map((p) => p.record.node_id));
  const activeCalls = calls.filter((c) => onlineIds.has(c.from_node_id));
  const handleCallAction = async (call: ActiveCall, action: "decline" | "silence") => {
    const label = action === "decline" ? `Declined call from ${call.caller}` : `Silenced ringer on ${call.from_name}`;
    if (await run("send_call_action", { peer: call.from_node_id, key: call.key, action }, label)) {
      loadCalls();
    }
  };

  const ctx: Ctx = {
    peers,
    peer,
    name,
    online: peer?.presence.state === "online",
    isPhone,
    peerDeviceKind,
    ipcError,
    settings,
    saveSetting,
    renamePeer,
    peerDisplayName,
    reloadSettings,
    notify,
    run,
    transfers,
    track,
    sendFiles,
    pickAndSend,
    pickAndSendFolder,
    shot,
    setShot,
    openPhoneMirror: () => {
      if (name && isPhone) setMirrorPeer(name);
    },
    go: setTab,
  };
  const Page = PAGES[tab];

  return (
    <div className="shell">
      <aside className="rail">
        <div className="brand">
          <img src="/koyukibridge.svg" alt="" width={36} height={36} />
          <div>
            <h3>Koyuki Bridge</h3>
            <div className="mono sub">v0.4.0 local IPC</div>
          </div>
        </div>

        <div className="rail-scroll">
          <div className="rail-group">
            <div className="rail-label">Devices</div>
            {!peersLoaded && (
              <div className="stack" style={{ gap: 6, padding: "4px" }}>
                <Skeleton width="100%" height={32} radius={8} />
                <Skeleton width="100%" height={32} radius={8} />
              </div>
            )}
            {peersLoaded && peers.length === 0 && (
              <div className="sub" style={{ padding: "4px" }}>
                {ipcError ? "koyukid is not reachable." : "No paired devices yet. Pair one with the koyuki CLI."}
              </div>
            )}
            {peers.map((p) => {
              const online = p.presence.state === "online";
              const kind = inferDeviceKind(p);
              return (
                <button
                  key={p.record.node_id}
                  type="button"
                  className={`peer ${p.record.name === name ? "active" : ""}`}
                  aria-pressed={p.record.name === name}
                  onClick={() => setName(p.record.name)}
                >
                  <Icon name={deviceIcon(kind)} size={16} />
                  <span className={`dot ${online ? "on" : ""}`} aria-hidden="true" />
                  <span className="truncate">{peerDisplayName(p)}</span>
                  <span className="mono">
                    {!online
                      ? "offline"
                      : p.presence.rtt_ms !== undefined
                        ? `${p.presence.rtt_ms.toFixed(0)}ms`
                        : p.presence.path}
                  </span>
                </button>
              );
            })}
          </div>

          <nav aria-label="Main navigation" className="rail-scroll" style={{ flex: "none", overflow: "visible", margin: 0, padding: 0 }}>
            {nav.map(({ group, items }) => (
              <div className="rail-group" key={group}>
                <div className="rail-label">{group}</div>
                {items.map((item) => (
                  <button
                    key={item.id}
                    type="button"
                    className={`nav ${tab === item.id ? "active" : ""}`}
                    aria-current={tab === item.id ? "page" : undefined}
                    onClick={() => setTab(item.id)}
                  >
                    <Icon name={item.icon} />
                    {item.label}
                  </button>
                ))}
              </div>
            ))}
          </nav>
        </div>

        <div className="rail-foot">
          <Btn icon="refresh" look="block" onClick={loadPeers}>
            Refresh peers
          </Btn>
        </div>
      </aside>

      <main className="main">
        {ipcError && (
          <div className="notice" role="alert">
            <Icon name="error" />
            <span>{`Cannot reach koyukid: ${ipcError}`}</span>
          </div>
        )}
        {activeCalls.map((call) => (
          <section className="card marked" key={`${call.from_node_id}:${call.key}`} role="alert">
            <div className="between" style={{ flexWrap: "wrap", gap: 12 }}>
              <div className="row">
                <Icon name="call" className="accent" />
                <div>
                  <h3>{`${call.caller} is calling`}</h3>
                  <div className="sub">{`${call.app} · ${call.from_name}`}</div>
                </div>
              </div>
              <div className="row tight">
                <Btn icon="volume_off" onClick={() => void handleCallAction(call, "silence")}>
                  Silence
                </Btn>
                {call.can_decline && (
                  <Btn icon="call_end" look="danger" onClick={() => void handleCallAction(call, "decline")}>
                    Decline
                  </Btn>
                )}
              </div>
            </div>
          </section>
        ))}
        <Page ctx={ctx} />
      </main>

      {mirrorPeer && <PhoneMirrorModal peer={mirrorPeer} onClose={() => setMirrorPeer(null)} />}

      {toast && (
        <div className="toast" role="status" aria-live="polite" key={toast.id}>
          <Icon
            name={toast.kind === "ok" ? "check_circle" : toast.kind === "err" ? "error" : "info"}
            className={toast.kind === "ok" ? "t-ok" : toast.kind === "err" ? "t-err" : "t-info"}
          />
          <span>{toast.text}</span>
          <button type="button" aria-label="Dismiss" onClick={() => setToast(null)}>
            <Icon name="close" size={16} />
          </button>
        </div>
      )}
    </div>
  );
}
