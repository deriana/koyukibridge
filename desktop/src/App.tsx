import { useCallback, useEffect, useRef, useState } from "react";
import type { ComponentType } from "react";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import type { IconName } from "./icons";
import { Applications, Control, Monitor } from "./pages/peer";
import { Notifications } from "./pages/notifications";
import { Clipboard, Files, Screen } from "./pages/workspace";
import { Automation, Settings, Terminal } from "./pages/system";
import type { ActiveCall, BridgeSettings, Ctx, PeerView, Shot, TabId, Transfer } from "./types";
import { Btn, Icon, formatBytes } from "./ui";

const NAV: { group: string; items: { id: TabId; label: string; icon: IconName }[] }[] = [
  { group: "DEVICES", items: [{ id: "control", label: "Devices & Control", icon: "devices" }] },
  {
    group: "WORKSPACE",
    items: [
      { id: "files", label: "Files & Drop", icon: "folder_open" },
      { id: "clipboard", label: "Clipboard & OTP", icon: "content_paste" },
      { id: "notifications", label: "Notifications", icon: "notifications" },
      { id: "screen", label: "Screen & Photos", icon: "screenshot_monitor" },
    ],
  },
  {
    group: "SYSTEM",
    items: [
      { id: "monitor", label: "System Monitor", icon: "monitoring" },
      { id: "apps", label: "Applications", icon: "apps" },
      { id: "terminal", label: "Terminal & SSH", icon: "terminal" },
      { id: "automation", label: "Automation", icon: "bolt" },
    ],
  },
  { group: "PREFERENCES", items: [{ id: "settings", label: "Settings", icon: "settings" }] },
];

const PAGES: Record<TabId, ComponentType<{ ctx: Ctx }>> = {
  control: Control,
  files: Files,
  clipboard: Clipboard,
  notifications: Notifications,
  screen: Screen,
  monitor: Monitor,
  apps: Applications,
  terminal: Terminal,
  automation: Automation,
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
    setTransfers((all) => [{ id, name: file, direction, state: "active" as const, detail: "" }, ...all].slice(0, 8));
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
    // One at a time: the peer accepts a single drop stream at once.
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

  const peer = peers.find((p) => p.record.name === name) ?? null;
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
    ipcError,
    settings,
    saveSetting,
    reloadSettings,
    notify,
    run,
    transfers,
    track,
    sendFiles,
    pickAndSend,
    shot,
    setShot,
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
            <div className="rail-label">Peers</div>
            {peers.length === 0 && (
              <div className="sub" style={{ padding: "4px" }}>
                {!peersLoaded ? "Loading peers..." : ipcError ? "koyukid is not reachable." : "No paired devices yet. Pair one with the koyuki CLI."}
              </div>
            )}
            {peers.map((p) => {
              const online = p.presence.state === "online";
              return (
                <button
                  key={p.record.node_id}
                  type="button"
                  className={`peer ${p.record.name === name ? "active" : ""}`}
                  aria-pressed={p.record.name === name}
                  onClick={() => setName(p.record.name)}
                >
                  <span className={`dot ${online ? "on" : ""}`} aria-hidden="true" />
                  <span className="truncate">{p.record.name}</span>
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
            {NAV.map(({ group, items }) => (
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
            {`Cannot reach koyukid: ${ipcError}`}
          </div>
        )}
        {activeCalls.map((call) => (
          <section className="card marked" role="alert" key={`${call.from_node_id}:${call.key}`}>
            <div className="between" style={{ flexWrap: "wrap" }}>
              <div className="row" style={{ gap: 12 }}>
                <span className="icon-box">
                  <Icon name="call" size={20} />
                </span>
                <div>
                  <div className="row">
                    <h3>{call.caller}</h3>
                    <span className="badge soft">{call.app}</span>
                  </div>
                  <span className="sub">{`Incoming call on ${call.from_name}`}</span>
                </div>
              </div>
              <div className="row">
                <Btn icon="volume_off" onClick={() => handleCallAction(call, "silence")}>
                  Senyapkan
                </Btn>
                {call.can_decline && (
                  <Btn icon="call_end" look="danger" onClick={() => handleCallAction(call, "decline")}>
                    Tolak
                  </Btn>
                )}
              </div>
            </div>
          </section>
        ))}
        {/* A new key per peer drops the old peer's data and any answer still on its way. */}
        <Page key={`${tab}:${name}`} ctx={ctx} />
      </main>

      {toast && (
        <div className="toast" role="status" key={toast.id}>
          <Icon
            name={toast.kind === "err" ? "error" : toast.kind === "info" ? "info" : "check_circle"}
            className={`t-${toast.kind}`}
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
