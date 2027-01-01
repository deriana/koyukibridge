import { useEffect, useState, useCallback, FormEvent } from "react";
import { invoke } from "@tauri-apps/api/core";
import { open, save } from "@tauri-apps/plugin-dialog";
import type {
  BridgeCaps,
  BridgeSettings,
  ClipHistoryEntry,
  FsEntry,
  PeerView,
  PhotoEntry,
  SysStats,
  TabId,
} from "./types";

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(1)} GB`;
}

function formatTime(unixMs: number): string {
  if (!unixMs) return "unknown";
  return new Date(unixMs).toLocaleString();
}

const NAV_ITEMS: { id: TabId; label: string }[] = [
  { id: "control", label: "Devices & Control" },
  { id: "files", label: "Files & Drop" },
  { id: "clipboard", label: "Clipboard & OTP" },
  { id: "screen", label: "Screen & Photos" },
  { id: "settings", label: "Settings" },
];

const MEDIA_BUTTONS: { action: string; label: string }[] = [
  { action: "prev", label: "Prev" },
  { action: "play_pause", label: "Play / Pause" },
  { action: "stop", label: "Stop" },
  { action: "next", label: "Next" },
  { action: "vol_down", label: "Vol -" },
  { action: "mute", label: "Mute" },
  { action: "vol_up", label: "Vol +" },
];

export default function App() {
  const [tab, setTab] = useState<TabId>("control");
  const [peers, setPeers] = useState<PeerView[]>([]);
  const [peersLoading, setPeersLoading] = useState(true);
  const [selectedPeer, setSelectedPeer] = useState<string>("");
  const [banner, setBanner] = useState<{ kind: "ok" | "err"; text: string } | null>(null);

  const [stats, setStats] = useState<SysStats | null>(null);
  const [caps, setCaps] = useState<BridgeCaps | null>(null);
  const [apps, setApps] = useState<string[]>([]);
  const [controlBusy, setControlBusy] = useState(false);
  const [urlInput, setUrlInput] = useState("");
  const [notifTitle, setNotifTitle] = useState("");
  const [notifBody, setNotifBody] = useState("");

  const [fsPath, setFsPath] = useState("");
  const [fsEntries, setFsEntries] = useState<FsEntry[]>([]);
  const [fsLoading, setFsLoading] = useState(false);
  const [mkdirName, setMkdirName] = useState("");

  const [clipItems, setClipItems] = useState<ClipHistoryEntry[]>([]);
  const [clipLoading, setClipLoading] = useState(false);

  const [shotUrl, setShotUrl] = useState<string | null>(null);
  const [shotLoading, setShotLoading] = useState(false);
  const [photos, setPhotos] = useState<PhotoEntry[]>([]);
  const [photosLoading, setPhotosLoading] = useState(false);

  const [settings, setSettings] = useState<BridgeSettings | null>(null);
  const [settingsLoading, setSettingsLoading] = useState(false);

  const notify = (kind: "ok" | "err", text: string) => setBanner({ kind, text });

  const loadPeers = useCallback(async () => {
    setPeersLoading(true);
    try {
      const list = await invoke<PeerView[]>("list_peers");
      setPeers(list);
      setSelectedPeer((curr) => {
        if (curr && list.some((p) => p.record.name === curr)) return curr;
        const firstOnline = list.find((p) => p.presence.state === "online");
        return (firstOnline ?? list[0])?.record.name ?? "";
      });
    } catch (err) {
      notify("err", `Cannot reach koyukid: ${String(err)}`);
    } finally {
      setPeersLoading(false);
    }
  }, []);

  useEffect(() => {
    loadPeers();
    const id = window.setInterval(loadPeers, 15000);
    return () => window.clearInterval(id);
  }, [loadPeers]);

  const activePeer = peers.find((p) => p.record.name === selectedPeer) ?? null;
  const isOnline = activePeer?.presence.state === "online";

  const refreshControl = useCallback(async () => {
    if (!selectedPeer || !isOnline) {
      setStats(null);
      setCaps(null);
      setApps([]);
      return;
    }
    setControlBusy(true);
    setBanner(null);
    const [sRes, cRes, aRes] = await Promise.allSettled([
      invoke<SysStats>("get_sys_stats", { peer: selectedPeer }),
      invoke<BridgeCaps>("get_caps", { peer: selectedPeer }),
      invoke<string[]>("list_apps", { peer: selectedPeer }),
    ]);
    if (sRes.status === "fulfilled") setStats(sRes.value);
    else setStats(null);
    if (cRes.status === "fulfilled") setCaps(cRes.value);
    else setCaps(null);
    if (aRes.status === "fulfilled") setApps(aRes.value);
    else setApps([]);
    if (sRes.status === "rejected") notify("err", `Stats failed: ${String(sRes.reason)}`);
    setControlBusy(false);
  }, [selectedPeer, isOnline]);

  const refreshFiles = useCallback(
    async (targetPath: string) => {
      if (!selectedPeer || !isOnline) {
        setFsEntries([]);
        return;
      }
      setFsLoading(true);
      try {
        const list = await invoke<FsEntry[]>("list_fs", {
          peer: selectedPeer,
          path: targetPath.trim() || null,
        });
        setFsEntries(list);
        setFsPath(targetPath);
      } catch (err) {
        notify("err", `List failed: ${String(err)}`);
      } finally {
        setFsLoading(false);
      }
    },
    [selectedPeer, isOnline],
  );

  const refreshClipboard = useCallback(async () => {
    setClipLoading(true);
    try {
      const items = await invoke<ClipHistoryEntry[]>("get_clip_history", { limit: 50 });
      setClipItems(items);
    } catch (err) {
      notify("err", `Failed to load history: ${String(err)}`);
    } finally {
      setClipLoading(false);
    }
  }, []);

  const refreshPhotos = useCallback(async () => {
    if (!selectedPeer || !isOnline) {
      setPhotos([]);
      return;
    }
    setPhotosLoading(true);
    try {
      const list = await invoke<PhotoEntry[]>("list_photos", { peer: selectedPeer, limit: 50 });
      setPhotos(list);
    } catch (err) {
      notify("err", `Photo list failed: ${String(err)}`);
    } finally {
      setPhotosLoading(false);
    }
  }, [selectedPeer, isOnline]);

  const refreshSettings = useCallback(async () => {
    setSettingsLoading(true);
    try {
      const s = await invoke<BridgeSettings>("get_settings");
      setSettings(s);
    } catch (err) {
      notify("err", `Failed to load settings: ${String(err)}`);
    } finally {
      setSettingsLoading(false);
    }
  }, []);

  useEffect(() => {
    if (tab === "control") refreshControl();
    if (tab === "files") refreshFiles(fsPath);
    if (tab === "clipboard") refreshClipboard();
    if (tab === "screen") refreshPhotos();
    if (tab === "settings") refreshSettings();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [tab, selectedPeer, isOnline]);

  const handleDropPick = async () => {
    if (!selectedPeer) return;
    const picked = await open({ multiple: false, directory: false });
    if (typeof picked !== "string") return;
    try {
      const [count, bytes] = await invoke<[number, number]>("drop_file", {
        peer: selectedPeer,
        filePath: picked,
      });
      notify("ok", `Sent ${count} file(s) (${formatBytes(bytes)}) to ${selectedPeer}.`);
      if (tab === "files") refreshFiles(fsPath);
    } catch (err) {
      notify("err", `Drop failed: ${String(err)}`);
    }
  };

  const handlePull = async (entry: FsEntry) => {
    if (!selectedPeer) return;
    const out = await save({ defaultPath: entry.name });
    if (!out) return;
    const remotePath = fsPath ? `${fsPath}/${entry.name}` : entry.name;
    try {
      const bytes = await invoke<number>("pull_fs", {
        peer: selectedPeer,
        remotePath,
        outPath: out,
      });
      notify("ok", `Pulled ${entry.name} (${formatBytes(bytes)}).`);
    } catch (err) {
      notify("err", `Pull failed: ${String(err)}`);
    }
  };

  const handleMkdir = async (e: FormEvent) => {
    e.preventDefault();
    if (!selectedPeer || !mkdirName.trim()) return;
    const full = fsPath ? `${fsPath}/${mkdirName.trim()}` : mkdirName.trim();
    try {
      await invoke("fs_mkdir", { peer: selectedPeer, path: full });
      setMkdirName("");
      notify("ok", `Created folder ${full}.`);
      refreshFiles(fsPath);
    } catch (err) {
      notify("err", `Mkdir failed: ${String(err)}`);
    }
  };

  const handleRm = async (entry: FsEntry) => {
    if (!selectedPeer) return;
    const full = fsPath ? `${fsPath}/${entry.name}` : entry.name;
    try {
      await invoke("fs_rm", { peer: selectedPeer, path: full });
      notify("ok", `Deleted ${entry.name}.`);
      refreshFiles(fsPath);
    } catch (err) {
      notify("err", `Delete failed: ${String(err)}`);
    }
  };

  const handleScreenshot = async () => {
    if (!selectedPeer) return;
    setShotLoading(true);
    try {
      const dataUrl = await invoke<string>("take_screenshot", { peer: selectedPeer });
      setShotUrl(dataUrl);
      notify("ok", `Captured screenshot from ${selectedPeer}.`);
    } catch (err) {
      notify("err", `Screenshot failed: ${String(err)}`);
    } finally {
      setShotLoading(false);
    }
  };

  const handleOpenUrl = async (e: FormEvent) => {
    e.preventDefault();
    if (!selectedPeer || !urlInput.trim()) return;
    try {
      await invoke("open_url", { peer: selectedPeer, url: urlInput.trim() });
      notify("ok", `Opened URL on ${selectedPeer}.`);
      setUrlInput("");
    } catch (err) {
      notify("err", `URL handoff failed: ${String(err)}`);
    }
  };

  const handleSendNotify = async (e: FormEvent) => {
    e.preventDefault();
    if (!selectedPeer || !notifTitle.trim()) return;
    try {
      await invoke("send_notify", {
        peer: selectedPeer,
        title: notifTitle.trim(),
        body: notifBody.trim(),
      });
      notify("ok", `Notification sent to ${selectedPeer}.`);
      setNotifTitle("");
      setNotifBody("");
    } catch (err) {
      notify("err", `Notify failed: ${String(err)}`);
    }
  };

  const handleToggleSetting = async (key: string, value: string) => {
    try {
      const updated = await invoke<BridgeSettings>("set_setting", { key, value });
      setSettings(updated);
      notify("ok", `Saved ${key}.`);
    } catch (err) {
      notify("err", `Setting update failed: ${String(err)}`);
    }
  };

  const parentPath = () => {
    const parts = fsPath.split("/").filter(Boolean);
    parts.pop();
    return parts.join("/");
  };

  return (
    <div className="shell">
      <aside className="rail" aria-label="Primary navigation">
        <div className="brand">
          <img src="/koyuki-mark.svg" alt="" width={26} height={26} />
          <div>
            <div className="brand-name">Koyuki Bridge</div>
            <div className="brand-sub">v0.4.0 local IPC</div>
          </div>
        </div>

        <div className="rail-section">
          <div className="rail-label">Peers</div>
          {peersLoading && peers.length === 0 ? (
            <div className="empty">Loading peers from koyukid...</div>
          ) : peers.length === 0 ? (
            <div className="empty">No trusted peers found. Pair a device with koyuki CLI first.</div>
          ) : (
            peers.map((p) => {
              const online = p.presence.state === "online";
              return (
                <button
                  key={p.record.node_id}
                  type="button"
                  className={`peer-btn ${selectedPeer === p.record.name ? "active" : ""}`}
                  onClick={() => setSelectedPeer(p.record.name)}
                >
                  <span className="peer-meta">
                    <span className={`dot ${online ? "online" : ""}`} aria-hidden="true" />
                    <span className="peer-name">{p.record.name}</span>
                  </span>
                  <span className="peer-rtt">
                    {online && p.presence.rtt_ms !== null
                      ? `${p.presence.rtt_ms.toFixed(0)}ms`
                      : online
                        ? p.presence.path
                        : "off"}
                  </span>
                </button>
              );
            })
          )}
        </div>

        <nav className="rail-section" aria-label="Sections">
          <div className="rail-label">Workspace</div>
          {NAV_ITEMS.map((item) => (
            <button
              key={item.id}
              type="button"
              className={`nav-btn ${tab === item.id ? "active" : ""}`}
              aria-current={tab === item.id ? "page" : undefined}
              onClick={() => {
                setBanner(null);
                setTab(item.id);
              }}
            >
              {item.label}
            </button>
          ))}
        </nav>

        <div className="rail-foot">
          <button type="button" className="btn sm" style={{ width: "100%" }} onClick={loadPeers}>
            Refresh peers
          </button>
        </div>
      </aside>

      <main className="main">
        {banner && (
          <div className={`notice ${banner.kind}`} role="status">
            {banner.text}
          </div>
        )}

        {tab === "control" && (
          <>
            <header className="page-head">
              <div>
                <h1>{activePeer ? activePeer.record.name : "Select a peer"}</h1>
                <p>
                  {activePeer
                    ? `${activePeer.record.os} · ${activePeer.presence.state} · ${activePeer.presence.path}`
                    : "Choose a device in the sidebar to inspect live stats and send actions."}
                </p>
              </div>
              <div className="row">
                <button
                  type="button"
                  className="btn"
                  disabled={!isOnline || controlBusy}
                  onClick={refreshControl}
                >
                  {controlBusy ? "Refreshing..." : "Refresh stats"}
                </button>
                <button
                  type="button"
                  className="btn primary"
                  disabled={!isOnline}
                  onClick={handleDropPick}
                >
                  Drop file
                </button>
              </div>
            </header>

            {!isOnline ? (
              <section className="panel">
                <h2>Peer unavailable</h2>
                <p className="empty">
                  {activePeer
                    ? `${activePeer.record.name} is offline. Start koyukid on that device to send live commands.`
                    : "No peer selected."}
                </p>
              </section>
            ) : (
              <>
                <section className="panel">
                  <div className="panel-head">
                    <h2>System snapshot</h2>
                    {caps && (
                      <span className="toggle-desc">
                        Bridge v{caps.version} · {caps.os}
                      </span>
                    )}
                  </div>
                  {controlBusy && !stats ? (
                    <div className="empty">Reading CPU, RAM, disk, and GPU...</div>
                  ) : stats ? (
                    <div className="stats-row">
                      <div className="stat">
                        <div className="stat-k">Host</div>
                        <div className="stat-v">{stats.hostname}</div>
                      </div>
                      <div className="stat">
                        <div className="stat-k">CPU</div>
                        <div className="stat-v">{stats.cpu_info}</div>
                      </div>
                      <div className="stat">
                        <div className="stat-k">RAM</div>
                        <div className="stat-v">
                          {Math.round(stats.ram_used_mb / 1024)} / {Math.round(stats.ram_total_mb / 1024)} GB
                        </div>
                      </div>
                      <div className="stat">
                        <div className="stat-k">Disk free</div>
                        <div className="stat-v">
                          {stats.disk_free_gb} / {stats.disk_total_gb} GB
                        </div>
                      </div>
                      {stats.battery_percent !== null && (
                        <div className="stat">
                          <div className="stat-k">Battery</div>
                          <div className="stat-v">{stats.battery_percent}%</div>
                        </div>
                      )}
                      {stats.gpu && (
                        <div className="stat">
                          <div className="stat-k">GPU</div>
                          <div className="stat-v">{stats.gpu}</div>
                        </div>
                      )}
                    </div>
                  ) : (
                    <div className="empty">No stats loaded yet. Click Refresh stats to retry.</div>
                  )}
                </section>

                <div className="split">
                  <section className="panel">
                    <h2>Quick actions & media</h2>
                    <div className="row">
                      <button
                        type="button"
                        className="btn"
                        onClick={() =>
                          invoke("send_power", { peer: selectedPeer, action: "lock" })
                            .then(() => notify("ok", `Locked ${selectedPeer}.`))
                            .catch((e) => notify("err", String(e)))
                        }
                      >
                        Lock screen
                      </button>
                      {caps?.can_unlock && (
                        <button
                          type="button"
                          className="btn"
                          onClick={() =>
                            invoke("send_power", { peer: selectedPeer, action: "unlock" })
                              .then(() => notify("ok", `Unlocked ${selectedPeer}.`))
                              .catch((e) => notify("err", String(e)))
                          }
                        >
                          Unlock screen
                        </button>
                      )}
                      <button
                        type="button"
                        className="btn"
                        onClick={() =>
                          invoke("ring_peer", { peer: selectedPeer, seconds: 3 })
                            .then(() => notify("ok", `Ringing ${selectedPeer} (3s).`))
                            .catch((e) => notify("err", String(e)))
                        }
                      >
                        Ring device
                      </button>
                    </div>
                    <div className="row">
                      {MEDIA_BUTTONS.map((m) => (
                        <button
                          key={m.action}
                          type="button"
                          className="btn sm"
                          onClick={() =>
                            invoke("send_media", { peer: selectedPeer, action: m.action })
                              .then(() => notify("ok", `Sent ${m.label} to ${selectedPeer}.`))
                              .catch((e) => notify("err", String(e)))
                          }
                        >
                          {m.label}
                        </button>
                      ))}
                    </div>
                    {apps.length > 0 && (
                      <>
                        <div className="rail-label" style={{ padding: 0 }}>
                          Allowlisted apps
                        </div>
                        <div className="row">
                          {apps.map((alias) => (
                            <button
                              key={alias}
                              type="button"
                              className="btn sm"
                              onClick={() =>
                                invoke("launch_app", { peer: selectedPeer, alias })
                                  .then(() => notify("ok", `Launched ${alias} on ${selectedPeer}.`))
                                  .catch((e) => notify("err", String(e)))
                              }
                            >
                              {alias}
                            </button>
                          ))}
                        </div>
                      </>
                    )}
                  </section>

                  <section className="panel">
                    <h2>Handoff & notify</h2>
                    <form className="row" onSubmit={handleOpenUrl}>
                      <label htmlFor="handoff-url" className="rail-label" style={{ padding: 0, width: "100%" }}>
                        Open URL on peer
                      </label>
                      <input
                        id="handoff-url"
                        className="input"
                        type="url"
                        placeholder="https://example.com"
                        value={urlInput}
                        onChange={(e) => setUrlInput(e.target.value)}
                      />
                      <button type="submit" className="btn">
                        Open
                      </button>
                    </form>
                    <form
                      style={{ display: "flex", flexDirection: "column", gap: 8 }}
                      onSubmit={handleSendNotify}
                    >
                      <label htmlFor="notif-title" className="rail-label" style={{ padding: 0 }}>
                        Send notification
                      </label>
                      <input
                        id="notif-title"
                        className="input"
                        placeholder="Title"
                        value={notifTitle}
                        onChange={(e) => setNotifTitle(e.target.value)}
                      />
                      <div className="row">
                        <input
                          aria-label="Notification body"
                          className="input"
                          placeholder="Message body"
                          value={notifBody}
                          onChange={(e) => setNotifBody(e.target.value)}
                        />
                        <button type="submit" className="btn">
                          Send
                        </button>
                      </div>
                    </form>
                  </section>
                </div>
              </>
            )}
          </>
        )}

        {tab === "files" && (
          <>
            <header className="page-head">
              <div>
                <h1>Files & Drop</h1>
                <p>
                  {selectedPeer
                    ? `Home directory on ${selectedPeer}: ~/${fsPath}`
                    : "Select an online peer to browse files."}
                </p>
              </div>
              <div className="row">
                <button
                  type="button"
                  className="btn"
                  disabled={!fsPath || !isOnline}
                  onClick={() => refreshFiles(parentPath())}
                >
                  Up
                </button>
                <button
                  type="button"
                  className="btn"
                  disabled={!isOnline || fsLoading}
                  onClick={() => refreshFiles(fsPath)}
                >
                  Refresh
                </button>
                <button
                  type="button"
                  className="btn primary"
                  disabled={!isOnline}
                  onClick={handleDropPick}
                >
                  Drop file
                </button>
              </div>
            </header>

            <section className="panel">
              <form className="row" onSubmit={handleMkdir}>
                <label htmlFor="mkdir-name" className="rail-label" style={{ padding: 0 }}>
                  New folder
                </label>
                <input
                  id="mkdir-name"
                  className="input"
                  placeholder="Folder name"
                  value={mkdirName}
                  onChange={(e) => setMkdirName(e.target.value)}
                  disabled={!isOnline}
                />
                <button type="submit" className="btn" disabled={!isOnline || !mkdirName.trim()}>
                  Create
                </button>
              </form>

              {!isOnline ? (
                <div className="empty">Peer is offline. Bring it online to browse files.</div>
              ) : fsLoading ? (
                <div className="empty">Loading directory entries...</div>
              ) : fsEntries.length === 0 ? (
                <div className="empty">This folder is empty. Drop a file or create a subfolder.</div>
              ) : (
                <table className="table">
                  <thead>
                    <tr>
                      <th>Name</th>
                      <th className="num">Size</th>
                      <th className="num">Actions</th>
                    </tr>
                  </thead>
                  <tbody>
                    {fsEntries.map((entry) => (
                      <tr key={entry.name}>
                        <td>
                          {entry.is_dir ? (
                            <button
                              type="button"
                              className="btn sm"
                              onClick={() =>
                                refreshFiles(fsPath ? `${fsPath}/${entry.name}` : entry.name)
                              }
                            >
                              {entry.name}/
                            </button>
                          ) : (
                            entry.name
                          )}
                        </td>
                        <td className="num">{entry.is_dir ? "dir" : formatBytes(entry.size)}</td>
                        <td className="num">
                          <div className="row" style={{ justifyContent: "flex-end" }}>
                            {!entry.is_dir && (
                              <button
                                type="button"
                                className="btn sm"
                                onClick={() => handlePull(entry)}
                              >
                                Pull
                              </button>
                            )}
                            <button
                              type="button"
                              className="btn sm danger"
                              onClick={() => handleRm(entry)}
                            >
                              Delete
                            </button>
                          </div>
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              )}
            </section>
          </>
        )}

        {tab === "clipboard" && (
          <>
            <header className="page-head">
              <div>
                <h1>Clipboard & OTP</h1>
                <p>Recent local clipboard entries stored in history.json (pinned items stay on top).</p>
              </div>
              <div className="row">
                <button type="button" className="btn" onClick={refreshClipboard}>
                  Refresh
                </button>
                <button
                  type="button"
                  className="btn danger"
                  onClick={() =>
                    invoke<number>("clear_clip", { all: false })
                      .then((n) => {
                        notify("ok", `Cleared ${n} unpinned item(s).`);
                        refreshClipboard();
                      })
                      .catch((e) => notify("err", String(e)))
                  }
                >
                  Clear unpinned
                </button>
              </div>
            </header>

            <section className="panel">
              {clipLoading ? (
                <div className="empty">Loading clipboard history...</div>
              ) : clipItems.length === 0 ? (
                <div className="empty">
                  No clipboard history yet. Copy text or receive an OTP from a peer to populate this list.
                </div>
              ) : (
                clipItems.map((item, idx) => (
                  <article className="clip-item" key={`${item.ts_ms}-${idx}`}>
                    <pre className="clip-text">{item.text}</pre>
                    <div className="clip-meta">
                      <span>
                        {item.source} · {formatTime(item.ts_ms)}
                        {item.is_otp && <span className="tag-otp"> · OTP</span>}
                        {item.pinned && <span> · Pinned</span>}
                      </span>
                      <div className="row">
                        <button
                          type="button"
                          className="btn sm"
                          onClick={() =>
                            navigator.clipboard
                              .writeText(item.text)
                              .then(() => notify("ok", "Copied to clipboard."))
                          }
                        >
                          Copy
                        </button>
                        <button
                          type="button"
                          className="btn sm"
                          onClick={() =>
                            invoke("pin_clip", { index: idx, pinned: !item.pinned })
                              .then(refreshClipboard)
                              .catch((e) => notify("err", String(e)))
                          }
                        >
                          {item.pinned ? "Unpin" : "Pin"}
                        </button>
                        <button
                          type="button"
                          className="btn sm danger"
                          onClick={() =>
                            invoke("rm_clip", { index: idx })
                              .then(refreshClipboard)
                              .catch((e) => notify("err", String(e)))
                          }
                        >
                          Delete
                        </button>
                      </div>
                    </div>
                  </article>
                ))
              )}
            </section>
          </>
        )}

        {tab === "screen" && (
          <>
            <header className="page-head">
              <div>
                <h1>Screen & Photos</h1>
                <p>Capture a live PNG screenshot or list backed-up photos from {selectedPeer || "peer"}.</p>
              </div>
              <div className="row">
                <button
                  type="button"
                  className="btn"
                  disabled={!isOnline || photosLoading}
                  onClick={refreshPhotos}
                >
                  Refresh photos
                </button>
                <button
                  type="button"
                  className="btn primary"
                  disabled={!isOnline || shotLoading}
                  onClick={handleScreenshot}
                >
                  {shotLoading ? "Capturing..." : "Capture screenshot"}
                </button>
              </div>
            </header>

            <section className="panel">
              <h2>Remote screen</h2>
              <div className="shot-frame">
                {shotUrl ? (
                  <img
                    src={shotUrl}
                    alt={`Screenshot captured from ${selectedPeer}`}
                    width={1280}
                    height={720}
                  />
                ) : (
                  <div className="empty">
                    {isOnline
                      ? "Click Capture screenshot to grab the current screen."
                      : "Select an online peer first."}
                  </div>
                )}
              </div>
            </section>

            <section className="panel">
              <h2>Photos & backups</h2>
              {photosLoading ? (
                <div className="empty">Loading photo list...</div>
              ) : photos.length === 0 ? (
                <div className="empty">
                  No photos found in Pictures or KoyukiBackup on this peer.
                </div>
              ) : (
                <table className="table">
                  <thead>
                    <tr>
                      <th>File</th>
                      <th className="num">Size</th>
                    </tr>
                  </thead>
                  <tbody>
                    {photos.map((ph) => (
                      <tr key={`${ph.name}-${ph.modified_unix}`}>
                        <td>{ph.name}</td>
                        <td className="num">{formatBytes(ph.size)}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              )}
            </section>
          </>
        )}

        {tab === "settings" && (
          <>
            <header className="page-head">
              <div>
                <h1>Settings</h1>
                <p>Saved directly to bridge.toml. Runtime toggles take effect on the next sync tick.</p>
              </div>
              <button type="button" className="btn" onClick={refreshSettings}>
                Reload
              </button>
            </header>

            <section className="panel">
              {settingsLoading || !settings ? (
                <div className="empty">Loading bridge.toml...</div>
              ) : (
                <>
                  {(
                    [
                      ["enable_clipboard", "Clipboard sync", "Sync text changes with online peers."],
                      ["enable_clipboard_images", "Clipboard images", "Automatically broadcast PNG images copied to clipboard."],
                      ["auto_otp", "Auto-OTP extraction", "Copy bare 4-8 digit codes from short OTP messages only."],
                      ["enable_notify", "Desktop notifications", "Show native alerts for OTP, Drop, and remote messages."],
                      ["auto_backup_lan", "LAN photo auto-backup", "Upload new images in Pictures when target peer is on LAN."],
                      ["theme_sync", "Theme sync", "Accept theme.json palette updates from koyukishell."],
                    ] as const
                  ).map(([key, label, desc]) => (
                    <div className="toggle-row" key={key}>
                      <div>
                        <label htmlFor={`toggle-${key}`} style={{ fontWeight: 500 }}>
                          {label}
                        </label>
                        <div className="toggle-desc">{desc}</div>
                      </div>
                      <input
                        id={`toggle-${key}`}
                        type="checkbox"
                        checked={settings[key]}
                        onChange={(e) => handleToggleSetting(key, String(e.target.checked))}
                      />
                    </div>
                  ))}
                  <div className="toggle-row">
                    <div>
                      <div style={{ fontWeight: 500 }}>Drop folder</div>
                      <div className="toggle-desc">{settings.drop_dir}</div>
                    </div>
                  </div>
                  <div className="toggle-row">
                    <div>
                      <div style={{ fontWeight: 500 }}>Photo backup folder</div>
                      <div className="toggle-desc">{settings.backup_dir}</div>
                    </div>
                  </div>
                </>
              )}
            </section>
          </>
        )}
      </main>
    </div>
  );
}
