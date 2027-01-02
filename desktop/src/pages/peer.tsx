// Pages about the selected peer itself: control, live stats and its apps.
import { useEffect, useRef, useState } from "react";
import type { FormEvent, ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { confirm } from "@tauri-apps/plugin-dialog";
import type { IconName } from "../icons";
import type { BridgeCaps, ChatMessage, Ctx, MirrorView, MirroredNotif, NowPlaying, PhoneAppEntry, PhoneControlStatus, SysStats, TimelineEntry } from "../types";
import { timelineIcon } from "./timeline";
import {
  Btn,
  DeviceFrame,
  Icon,
  Meter,
  Offline,
  PageHead,
  Skeleton,
  Slider,
  Status,
  formatDuration,
  formatLastSeen,
  formatTime,
  pathLabel,
  inferDeviceKind,
  osName,
  peerLine,
  percent,
  useLoad,
} from "../ui";

const MEDIA: { action: string; label: string; icon: IconName }[] = [
  { action: "prev", label: "Prev", icon: "skip_previous" },
  { action: "play_pause", label: "Play / Pause", icon: "play_pause" },
  { action: "stop", label: "Stop", icon: "stop" },
  { action: "next", label: "Next", icon: "skip_next" },
  { action: "vol_down", label: "Vol -", icon: "volume_down" },
  { action: "mute", label: "Mute", icon: "volume_off" },
  { action: "vol_up", label: "Vol +", icon: "volume_up" },
];

const APP_ICONS: Record<string, IconName> = {
  browser: "public",
  files: "folder",
  explorer: "folder",
  terminal: "terminal",
  notepad: "description",
};
const appIcon = (alias: string): IconName => APP_ICONS[alias] ?? "code";

const useStats = (ctx: Ctx) =>
  useLoad(ctx.online, () => invoke<SysStats>("get_sys_stats", { peer: ctx.name }), [ctx.name]);
const useCaps = (ctx: Ctx) => useLoad(ctx.online, () => invoke<BridgeCaps>("get_caps", { peer: ctx.name }), [ctx.name]);
const useApps = (ctx: Ctx) =>
  useLoad(ctx.online, async () => (await invoke<string[]>("list_apps", { peer: ctx.name })).sort(), [ctx.name]);

/** The numbers behind the stat tiles. Windows reports CPU as "12%", Linux as "load 3.61", which has no maximum. */
function readStats(s: SysStats) {
  const gb = (mb: number) => Math.round(mb / 1024);
  const cpu = /^(\d+)%$/.exec(s.cpu_info);
  const diskUsed = percent(s.disk_total_gb - s.disk_free_gb, s.disk_total_gb);
  // nvidia-smi: "name, temperature, utilization %"
  const [gpuName, gpuTemp, gpuUse] = s.gpu?.split(",").map((part) => part.trim()) ?? [];
  return {
    cpuPercent: cpu ? Number(cpu[1]) : null,
    ram: `${gb(s.ram_used_mb)} / ${gb(s.ram_total_mb)} GB`,
    ramFree: gb(s.ram_total_mb - s.ram_used_mb),
    ramUsed: percent(s.ram_used_mb, s.ram_total_mb),
    disk: `${s.disk_free_gb} / ${s.disk_total_gb} GB`,
    diskUsed,
    diskTone: diskUsed >= 95 ? "err" : diskUsed >= 80 ? "warn" : "",
    batteryTone: (s.battery_percent ?? 100) <= 20 ? "err" : "ok",
    gpu: gpuName ? { name: gpuName.replace(/^NVIDIA (GeForce )?/, ""), temp: gpuTemp, use: parseInt(gpuUse, 10) || 0 } : null,
  };
}

function Tile({ label, value, tone, children }: { label: string; value: string; tone?: string; children?: ReactNode }) {
  return (
    <div className="tile">
      <span className="sub">{label}</span>
      <span className={`mono truncate ${tone ? `t-${tone}` : ""}`} title={value}>
        {value}
      </span>
      {children}
    </div>
  );
}

export function Control({ ctx }: { ctx: Ctx }) {
  const stats = useStats(ctx);
  const caps = useCaps(ctx);
  const apps = useApps(ctx);
  const wallpaper = useLoad(
    ctx.online,
    () => invoke<string>("get_wallpaper", { peer: ctx.name, maxDim: 480 }).catch(() => ""),
    [ctx.name],
  );
  const peerMedia = useLoad(
    ctx.online,
    () => invoke<NowPlaying>("get_now_playing", { peer: ctx.name }).catch(() => null),
    [ctx.name],
  );
  const localMedia = useLoad(true, () => invoke<NowPlaying>("get_local_now_playing").catch(() => null), []);
  const phoneControls = useLoad(
    ctx.online && ctx.isPhone,
    () => invoke<PhoneControlStatus>("get_phone_controls", { peer: ctx.name }).catch(() => null),
    [ctx.name, ctx.isPhone],
  );
  const recentNotifs = useLoad(
    ctx.isPhone,
    () => invoke<MirroredNotif[]>("list_notifs", { limit: 4 }).catch(() => [] as MirroredNotif[]),
    [ctx.name, ctx.isPhone],
  );
  const chatList = useLoad(
    true,
    () => invoke<ChatMessage[]>("list_chat_messages", { limit: 40 }).catch(() => [] as ChatMessage[]),
    [ctx.name],
  );
  const timelineList = useLoad(
    true,
    () => invoke<TimelineEntry[]>("list_timeline", { limit: 8 }).catch(() => [] as TimelineEntry[]),
    [ctx.name],
  );

  const [url, setUrl] = useState("");
  const [title, setTitle] = useState("");
  const [body, setBody] = useState("");
  const [phoneText, setPhoneText] = useState("");
  const [chatText, setChatText] = useState("");
  const [editingName, setEditingName] = useState(false);
  const [nameDraft, setNameDraft] = useState("");
  const [ringSound, setRingSound] = useState("default");
  const [ringing, setRinging] = useState(false);
  const ringTimer = useRef<number | null>(null);
  const { name: peer, online, isPhone, run } = ctx;

  useEffect(() => {
    let tick = 0;
    const t = window.setInterval(() => {
      // Nobody is looking, and each question wakes the peer: that empties a phone's battery.
      if (document.hidden || !document.hasFocus()) return;
      tick += 1;
      if (online && (!isPhone || tick % 4 === 0)) void peerMedia.reload();
      void localMedia.reload();
      if (isPhone) void recentNotifs.reload();
      void chatList.reload();
      void timelineList.reload();
    }, 5000);
    return () => window.clearInterval(t);
  }, [online, isPhone, peerMedia.reload, localMedia.reload, recentNotifs.reload, chatList.reload, timelineList.reload]);

  useEffect(() => {
    return () => {
      if (ringTimer.current !== null) window.clearTimeout(ringTimer.current);
    };
  }, []);

  const openUrl = async (e: FormEvent) => {
    e.preventDefault();
    if (url.trim() && (await run("open_url", { peer, url: url.trim() }, `Sent link to ${peer}`))) setUrl("");
  };
  const sendNotification = async (e: FormEvent) => {
    e.preventDefault();
    if (!title.trim()) return;
    if (await run("send_notify", { peer, title: title.trim(), body: body.trim() }, `Notification sent to ${peer}`)) {
      setTitle("");
      setBody("");
    }
  };
  const sendTypePhone = async (e: FormEvent) => {
    e.preventDefault();
    if (!phoneText.trim()) return;
    if (await run("type_on_phone", { peer, text: phoneText }, `Sent text to ${peer}`)) {
      setPhoneText("");
    }
  };
  const sendChat = async (e: FormEvent) => {
    e.preventDefault();
    const clean = chatText.trim();
    if (!clean || !peer) return;
    if (await run("send_chat_note", { peer, text: clean }, `Sent note to ${peer}`)) {
      setChatText("");
      void chatList.reload();
    }
  };
  const confirmPower = async (action: "sleep" | "hibernate" | "reboot" | "shutdown", label: string) => {
    const ok = await confirm(`${label} ${peer} now?`, {
      title: `${label} PC`,
      kind: action === "sleep" || action === "hibernate" ? "info" : "warning",
      okLabel: label,
    });
    if (ok) await run("send_power", { peer, action }, `Sent ${label} to ${peer}`);
  };
  const wakeOfflinePeer = async () => {
    if (!ctx.peer) return;
    try {
      const msg = await invoke<string>("wake_peer", {
        nodeId: ctx.peer.record.node_id,
        peerName: heroDeviceTitle,
      });
      ctx.notify("ok", msg);
      void timelineList.reload();
    } catch (err) {
      ctx.notify("err", String(err));
    }
  };
  const savedWolMacs = ctx.peer ? ctx.settings?.peer_wol_macs?.[ctx.peer.record.node_id] ?? [] : [];
  const hasWol = savedWolMacs.length > 0;
  const peerChats = (chatList.data ?? []).filter(
    (m) => m.peer_name === peer || m.peer_node_id === ctx.peer?.record.node_id,
  );
  const customPeerAlias = ctx.peer ? ctx.settings?.peer_aliases?.[ctx.peer.record.node_id]?.trim() : "";
  const heroDeviceTitle = customPeerAlias || stats.data?.hostname || peer;

  useEffect(() => {
    setEditingName(false);
  }, [ctx.peer?.record.node_id]);

  useEffect(() => {
    if (caps.data && ctx.peer && savedWolMacs.length === 0) {
      ctx.reloadSettings();
    }
  }, [caps.data, ctx.peer?.record.node_id]);

  const startRename = () => {
    setNameDraft(customPeerAlias || stats.data?.hostname || peer);
    setEditingName(true);
  };

  const submitRename = async (e: FormEvent) => {
    e.preventDefault();
    if (!ctx.peer) return;
    await ctx.renamePeer(ctx.peer.record.node_id, nameDraft.trim());
    setEditingName(false);
  };
  const refresh = () => {
    void stats.reload();
    void caps.reload();
    void apps.reload();
    void wallpaper.reload();
    void peerMedia.reload();
    if (isPhone) void phoneControls.reload();
  };

  const presence = ctx.peer?.presence;
  const s = stats.data && readStats(stats.data);
  const deviceKind = inferDeviceKind(ctx.peer, stats.data?.device_kind ?? caps.data?.device_kind);
  const features = caps.data?.features ?? null;
  const hasFeature = (feature: string) => features?.includes(feature) ?? false;
  const showLock = hasFeature("power_lock");
  const canStopRing = hasFeature("ring_stop");
  const ringSeconds = isPhone ? 60 : 5;

  const startRing = async () => {
    const sound = ringSound === "default" ? null : ringSound;
    if (await run("ring_peer", { peer, seconds: ringSeconds, sound }, `Ringing ${peer} for ${ringSeconds}s`)) {
      if (canStopRing || isPhone) {
        setRinging(true);
        if (ringTimer.current !== null) window.clearTimeout(ringTimer.current);
        ringTimer.current = window.setTimeout(() => setRinging(false), ringSeconds * 1000);
      }
    }
  };
  const stopRing = async () => {
    if (await run("ring_stop", { peer }, `Stopped ringing ${peer}`)) {
      setRinging(false);
      if (ringTimer.current !== null) {
        window.clearTimeout(ringTimer.current);
        ringTimer.current = null;
      }
    }
  };

  const activeMedia = peerMedia.data?.active ? peerMedia.data : localMedia.data?.active ? localMedia.data : null;
  const mediaTargetIsPeer = Boolean(peerMedia.data?.active);
  const sendMediaCtrl = async (action: string) => {
    if (mediaTargetIsPeer && online) {
      await run("send_media", { peer, action }, `Media ${action} on ${peer}`);
      void peerMedia.reload();
    } else if (online && !isPhone) {
      await run("send_media", { peer, action }, `Media ${action} on ${peer}`);
    }
  };

  const setPhoneCtrl = async (action: string, value: number, msg: string) => {
    if (await run("set_phone_control", { peer, action, value }, msg)) {
      void phoneControls.reload();
    }
  };

  const setPhoneVolume = async (value: number) => {
    try {
      await invoke("set_phone_control", { peer, action: "media_volume", value });
      await phoneControls.reload();
    } catch (err) {
      ctx.notify("err", String(err));
    }
  };

  const pc = phoneControls.data;

  return (
    <>
      <PageHead
        title="Home"
        sub={
          ctx.peer
            ? [peer, osName(ctx.peer.record.os), online ? `${presence?.path ? pathLabel(presence.path) : "online"}${presence?.rtt_ms !== undefined ? ` · ${presence.rtt_ms.toFixed(0)}ms` : ""}` : formatLastSeen(presence?.last_seen_unix)]
                .filter(Boolean)
                .join(" · ")
            : "Select a paired device in the sidebar."
        }
      >
        <Btn icon="refresh" disabled={!online || stats.loading} onClick={refresh}>
          {stats.loading ? "Refreshing..." : "Refresh"}
        </Btn>
        <Btn icon="folder_open" disabled={!online} onClick={ctx.pickAndSendFolder}>
          Send folder
        </Btn>
        <Btn icon="upload_file" look="primary" disabled={!online} onClick={ctx.pickAndSend}>
          Send file
        </Btn>
      </PageHead>

      {!ctx.peer ? (
        <Offline ctx={ctx} />
      ) : (
        <>
          {/* Hero Device Card: Hardware mockup with real wallpaper + Now Playing */}
          <section className="hero-card">
            <div className="hero-device">
              <DeviceFrame kind={deviceKind} wallpaper={wallpaper.data || undefined} loading={online && wallpaper.loading} />
              <div className="hero-meta">
                {editingName ? (
                  <form className="row tight nowrap" onSubmit={submitRename}>
                    <input
                      className="field sm"
                      style={{ width: 170 }}
                      autoFocus
                      maxLength={64}
                      placeholder={peer}
                      value={nameDraft}
                      onChange={(e) => setNameDraft(e.target.value)}
                    />
                    <Btn type="submit" look="sm primary">
                      Save
                    </Btn>
                    <Btn look="sm" onClick={() => setEditingName(false)}>
                      Cancel
                    </Btn>
                  </form>
                ) : (
                  <div className="row tight nowrap">
                    <h2 style={{ fontSize: 20, lineHeight: "26px" }}>{heroDeviceTitle}</h2>
                    <button
                      type="button"
                      className="btn sm"
                      title="Rename device"
                      aria-label="Rename device"
                      style={{ padding: "4px 6px" }}
                      onClick={startRename}
                    >
                      <Icon name="edit" size={14} />
                    </button>
                  </div>
                )}
                <span className="sub">
                  {stats.data ? `${stats.data.cpu_info} · ${stats.data.os}` : osName(ctx.peer.record.os)}
                </span>
                <div className="row tight" style={{ marginTop: 4 }}>
                  <span className="badge pill">
                    <span className={`dot ${online ? "on" : ""}`} />
                    {online
                      ? `${presence?.path ? pathLabel(presence.path) : "online"}${presence?.rtt_ms !== undefined ? ` · ${presence.rtt_ms.toFixed(0)}ms` : ""}`
                      : formatLastSeen(presence?.last_seen_unix)}
                  </span>
                  {stats.data?.battery_percent !== null && stats.data?.battery_percent !== undefined && (
                    <span className={`badge ${s?.batteryTone === "err" ? "t-err" : "t-ok"}`}>
                      {`${stats.data.battery_percent}%`}
                    </span>
                  )}
                  {!online && !isPhone && (
                    <Btn
                      icon="bolt"
                      look={hasWol ? "sm primary" : "sm"}
                      disabled={!hasWol}
                      onClick={() => void wakeOfflinePeer()}
                    >
                      {hasWol ? "Wake it up" : "Wake it up (connect once first)"}
                    </Btn>
                  )}
                </div>
              </div>
            </div>

            <div className="hero-media">
              {activeMedia ? (
                <>
                  <div className="row tight">
                    <span className="badge soft">{mediaTargetIsPeer ? peer : "This PC"}</span>
                    {activeMedia.app && <span className="sub">{activeMedia.app}</span>}
                  </div>
                  <div className="media-row">
                    {activeMedia.artwork_b64 ? (
                      <img
                        src={`data:image/jpeg;base64,${activeMedia.artwork_b64}`}
                        alt=""
                        className="media-art"
                      />
                    ) : (
                      <div className="media-art">
                        <Icon name="music_note" size={22} className="accent" />
                      </div>
                    )}
                    <div className="stack truncate" style={{ flex: 1, gap: 2 }}>
                      <strong className="truncate">{activeMedia.title || "Now playing"}</strong>
                      <span className="sub truncate">{activeMedia.artist || activeMedia.album || "Media session"}</span>
                    </div>
                    <div className="row tight">
                      <Btn icon="skip_previous" look="sm" disabled={!online} onClick={() => void sendMediaCtrl("prev")} />
                      <Btn icon="play_pause" look="sm primary" disabled={!online} onClick={() => void sendMediaCtrl("play_pause")} />
                      <Btn icon="skip_next" look="sm" disabled={!online} onClick={() => void sendMediaCtrl("next")} />
                    </div>
                  </div>
                  {activeMedia.duration_ms > 0 && (
                    <div className="stack" style={{ gap: 4 }}>
                      <Meter value={percent(activeMedia.position_ms, activeMedia.duration_ms)} />
                      <div className="between">
                        <span className="mono sub">{formatDuration(activeMedia.position_ms)}</span>
                        <span className="mono sub">{formatDuration(activeMedia.duration_ms)}</span>
                      </div>
                    </div>
                  )}
                </>
              ) : (
                <div className="row" style={{ gap: 12 }}>
                  <div className="media-art">
                    <Icon name="music_note" size={22} className="sub" />
                  </div>
                  <div className="stack" style={{ gap: 2 }}>
                    <span style={{ fontWeight: 600 }}>Nothing playing</span>
                    <span className="sub">Play music or video on your PC or phone to control it here.</span>
                  </div>
                </div>
              )}
            </div>
          </section>

          <div className="home-grid">
            {/* Left column: Quick Actions + System Snapshot / Notifications preview */}
            <div className="stack" style={{ gap: 16 }}>
              <section className="card">
                <div className="between">
                  <h2>Quick actions</h2>
                  {isPhone && (
                    <select
                      className="field sm"
                      aria-label="Ringtone sound"
                      style={{ width: "auto", flex: "none" }}
                      value={ringSound}
                      onChange={(e) => setRingSound(e.target.value)}
                    >
                      <option value="default">Ringtone: Phone default</option>
                      <option value="alarm">Ringtone: Alarm</option>
                      <option value="ringtone">Ringtone: Call ring</option>
                      <option value="notification">Ringtone: Chime</option>
                      <option value="custom">Ringtone: Custom file</option>
                    </select>
                  )}
                </div>

                {isPhone ? (
                  <div className="qa-grid">
                    <button type="button" className="qa-tile" disabled={!online} onClick={ctx.openPhoneMirror}>
                      <Icon name="smartphone" size={20} className="accent" />
                      <span className="qa-label">Mirror screen</span>
                    </button>
                    <button type="button" className="qa-tile" disabled={!online} onClick={ctx.pickAndSend}>
                      <Icon name="upload_file" size={20} className="accent" />
                      <span className="qa-label">Send files</span>
                    </button>
                    <button type="button" className="qa-tile" disabled={!online} onClick={ctx.pickAndSendFolder}>
                      <Icon name="folder_open" size={20} className="accent" />
                      <span className="qa-label">Send folder</span>
                    </button>
                    <button
                      type="button"
                      className={`qa-tile ${ringing ? "active" : ""}`}
                      disabled={!online}
                      onClick={ringing ? stopRing : startRing}
                    >
                      <Icon name={ringing ? "stop" : "notifications_active"} size={20} className={ringing ? "t-err" : "accent"} />
                      <span className="qa-label">{ringing ? "Stop ringing" : "Find phone"}</span>
                    </button>
                    <button type="button" className="qa-tile" onClick={() => ctx.go("photos")}>
                      <Icon name="photo_library" size={20} className="accent" />
                      <span className="qa-label">Photos</span>
                    </button>
                    <button type="button" className="qa-tile" onClick={() => ctx.go("messages")}>
                      <Icon name="chat" size={20} className="accent" />
                      <span className="qa-label">Messages</span>
                    </button>
                    <button type="button" className="qa-tile" onClick={() => ctx.go("deck")}>
                      <Icon name="grid_view" size={20} className="accent" />
                      <span className="qa-label">Control Deck</span>
                    </button>
                  </div>
                ) : (
                  <div className="qa-grid">
                    <button type="button" className="qa-tile" disabled={!online} onClick={() => ctx.go("screen")}>
                      <Icon name="screenshot_monitor" size={20} className="accent" />
                      <span className="qa-label">View screen</span>
                    </button>
                    <button type="button" className="qa-tile" disabled={!online} onClick={ctx.pickAndSend}>
                      <Icon name="upload_file" size={20} className="accent" />
                      <span className="qa-label">Send files</span>
                    </button>
                    <button type="button" className="qa-tile" disabled={!online} onClick={ctx.pickAndSendFolder}>
                      <Icon name="folder_open" size={20} className="accent" />
                      <span className="qa-label">Send folder</span>
                    </button>
                    {showLock && (
                      <button
                        type="button"
                        className="qa-tile"
                        disabled={!online}
                        onClick={() => run("send_power", { peer, action: "lock" }, `Locked ${peer}`)}
                      >
                        <Icon name="lock" size={20} className="accent" />
                        <span className="qa-label">Lock screen</span>
                      </button>
                    )}
                    {caps.data?.can_unlock && (
                      <button
                        type="button"
                        className="qa-tile"
                        disabled={!online}
                        onClick={() => run("send_power", { peer, action: "unlock" }, `Unlocked ${peer}`)}
                      >
                        <Icon name="lock_open" size={20} className="accent" />
                        <span className="qa-label">Unlock</span>
                      </button>
                    )}
                    <button
                      type="button"
                      className="qa-tile"
                      disabled={!online}
                      onClick={() => run("send_power", { peer, action: "screen_off" }, `Turned off display on ${peer}`)}
                    >
                      <Icon name="desktop_windows" size={20} className="accent" />
                      <span className="qa-label">Screen off</span>
                    </button>
                    <button
                      type="button"
                      className="qa-tile"
                      disabled={!online}
                      onClick={() => void confirmPower("sleep", "Sleep")}
                    >
                      <Icon name="bolt" size={20} className="accent" />
                      <span className="qa-label">Sleep PC</span>
                    </button>
                    <button
                      type="button"
                      className="qa-tile"
                      disabled={!online}
                      onClick={() => void confirmPower("hibernate", "Hibernate")}
                    >
                      <Icon name="bolt" size={20} className="sub" />
                      <span className="qa-label">Hibernate</span>
                    </button>
                    <button
                      type="button"
                      className="qa-tile"
                      disabled={!online}
                      onClick={() => void confirmPower("reboot", "Restart")}
                    >
                      <Icon name="restart_alt" size={20} className="t-warn" />
                      <span className="qa-label">Restart PC</span>
                    </button>
                    <button
                      type="button"
                      className="qa-tile"
                      disabled={!online}
                      onClick={() => void confirmPower("shutdown", "Shut down")}
                    >
                      <Icon name="stop" size={20} className="t-err" />
                      <span className="qa-label">Shut down</span>
                    </button>
                    <button
                      type="button"
                      className={`qa-tile ${ringing ? "active" : ""}`}
                      disabled={!online}
                      onClick={ringing ? stopRing : startRing}
                    >
                      <Icon name={ringing ? "stop" : "notifications_active"} size={20} className={ringing ? "t-err" : "accent"} />
                      <span className="qa-label">{ringing ? "Stop ringing" : "Ring PC"}</span>
                    </button>
                    <button type="button" className="qa-tile" onClick={() => ctx.go("terminal")}>
                      <Icon name="terminal" size={20} className="accent" />
                      <span className="qa-label">Terminal</span>
                    </button>
                  </div>
                )}
              </section>

              {isPhone ? (
                <section className="card">
                  <div className="between">
                    <h2>Notifications</h2>
                    <Btn look="sm link" onClick={() => ctx.go("notifications")}>
                      View all
                    </Btn>
                  </div>
                  {recentNotifs.data?.length ? (
                    <div className="stack" style={{ gap: 8 }}>
                      {recentNotifs.data.map((n) => (
                        <div key={`${n.from_node_id}:${n.key}`} className="tile">
                          <div className="between">
                            <span className="badge soft">{n.app}</span>
                            <span className="sub">{formatTime(n.ts_ms)}</span>
                          </div>
                          <strong className="truncate">{n.title || n.app}</strong>
                          {n.body && <span className="sub truncate">{n.body}</span>}
                        </div>
                      ))}
                    </div>
                  ) : (
                    <span className="sub">No notifications yet.</span>
                  )}
                </section>
              ) : (
                online && (
                  <section className="card">
                    <div className="between">
                      <h2>System snapshot</h2>
                      {caps.data && <span className="mono sub">{`v${caps.data.version} · ${caps.data.os}`}</span>}
                    </div>
                    {stats.loading && !stats.data ? (
                      <div className="tiles">
                        {Array.from({ length: 4 }).map((_, i) => (
                          <div key={i} className="tile">
                            <Skeleton width="45%" height={11} />
                            <Skeleton width="75%" height={16} />
                          </div>
                        ))}
                      </div>
                    ) : (
                      stats.data &&
                      s && (
                        <div className="tiles">
                          <Tile label="CPU" value={stats.data.cpu_info}>
                            {s.cpuPercent !== null && <Meter value={s.cpuPercent} />}
                          </Tile>
                          <Tile label="RAM" value={s.ram}>
                            <Meter value={s.ramUsed} />
                          </Tile>
                          <Tile label="Disk free" value={s.disk}>
                            <Meter value={s.diskUsed} tone={s.diskTone} />
                          </Tile>
                          {s.gpu && (
                            <Tile label="GPU" value={s.gpu.name}>
                              <span className="sub">{`${s.gpu.temp}°C · ${s.gpu.use}%`}</span>
                            </Tile>
                          )}
                        </div>
                      )
                    )}
                  </section>
                )
              )}
            </div>

            {/* Right column: Phone Controls + Type on Phone (or Handoff) + Timeline */}
            <div className="stack" style={{ gap: 16 }}>
              {isPhone && (
                <>
                  <section className="card">
                    <div className="between">
                      <h2>Phone controls</h2>
                      {!online && <span className="sub">When connected</span>}
                    </div>
                    {online && pc ? (
                      <>
                        <div className="segmented" role="group" aria-label="Sound mode">
                          <Btn
                            look={pc.ring_mode === "normal" ? "sm primary" : "sm"}
                            onClick={() => void setPhoneCtrl("ring_mode", 2, "Phone set to Normal")}
                          >
                            Sound
                          </Btn>
                          <Btn
                            look={pc.ring_mode === "vibrate" ? "sm primary" : "sm"}
                            onClick={() => void setPhoneCtrl("ring_mode", 1, "Phone set to Vibrate")}
                          >
                            Vibrate
                          </Btn>
                          <Btn
                            look={pc.ring_mode === "silent" ? "sm primary" : "sm"}
                            onClick={() => void setPhoneCtrl("ring_mode", 0, "Phone set to Silent")}
                          >
                            Silent
                          </Btn>
                        </div>
                        <div className="row">
                          <Btn
                            icon="do_not_disturb"
                            look={pc.dnd ? "sm primary" : "sm"}
                            onClick={() => void setPhoneCtrl("dnd", pc.dnd ? 0 : 1, pc.dnd ? "Do not disturb is off" : "Do not disturb is on")}
                          >
                            Do not disturb
                          </Btn>
                          {pc.can_control_flashlight && (
                            <Btn
                              icon="flashlight_on"
                              look={pc.flashlight ? "sm primary" : "sm"}
                              onClick={() =>
                                void setPhoneCtrl("flashlight", pc.flashlight ? 0 : 1, pc.flashlight ? "Flashlight off" : "Flashlight on")
                              }
                            >
                              Flashlight
                            </Btn>
                          )}
                        </div>
                        <Slider label="Media volume" value={pc.media_volume} onCommit={setPhoneVolume} />
                      </>
                    ) : online ? (
                      <Skeleton width="100%" height={36} />
                    ) : (
                      <span className="sub">Sound, flashlight and volume appear here when the phone is connected.</span>
                    )}
                  </section>

                  <section className="card">
                    <div className="between">
                      <h2>Type on phone</h2>
                      <Icon name="keyboard" size={16} className="sub" />
                    </div>
                    <form className="row nowrap" onSubmit={sendTypePhone}>
                      <input
                        className="field"
                        disabled={!online}
                        placeholder={online ? `Type onto ${peer}...` : "When connected"}
                        value={phoneText}
                        onChange={(e) => setPhoneText(e.target.value)}
                      />
                      <Btn type="submit" look="primary" disabled={!online || !phoneText.trim()}>
                        Send
                      </Btn>
                    </form>
                  </section>
                </>
              )}

              <section className="card">
                <div className="between">
                  <h2>Chat</h2>
                  {isPhone && (
                    <Btn look="sm link" onClick={() => ctx.go("messages")}>
                      Open
                    </Btn>
                  )}
                </div>
                {peerChats.length > 0 ? (
                  <div className="stack" style={{ gap: 6, maxHeight: 160, overflowY: "auto" }}>
                    {peerChats.slice(-4).map((m) => (
                      <div key={m.id} className="tile" style={{ padding: "8px 10px" }}>
                        <div className="between">
                          <span className={`sub ${m.outgoing ? "accent" : ""}`}>
                            {m.outgoing ? "You" : m.peer_name}
                          </span>
                          <span className="sub" style={{ fontSize: 11 }}>
                            {formatTime(m.ts_ms)}
                          </span>
                        </div>
                        <span style={{ whiteSpace: "pre-wrap", overflowWrap: "anywhere" }}>{m.text}</span>
                      </div>
                    ))}
                  </div>
                ) : (
                  <span className="sub">{`Notes and links between this PC and ${peer}.`}</span>
                )}
                <form className="row nowrap" onSubmit={sendChat}>
                  <input
                    className="field"
                    disabled={!online}
                    placeholder={online ? `Message ${peer}...` : "When connected"}
                    value={chatText}
                    onChange={(e) => setChatText(e.target.value)}
                  />
                  <Btn type="submit" look="primary" disabled={!online || !chatText.trim()}>
                    Send
                  </Btn>
                </form>
              </section>

              <section className="card">
                <h2>{`Send to ${peer}`}</h2>
                <form className="row nowrap" onSubmit={openUrl}>
                  <input
                    className="field"
                    type="url"
                    disabled={!online}
                    placeholder="Paste a link to open there"
                    value={url}
                    onChange={(e) => setUrl(e.target.value)}
                  />
                  <Btn type="submit" disabled={!online || !url.trim()}>
                    Open
                  </Btn>
                </form>
                <form className="stack" style={{ gap: 6 }} onSubmit={sendNotification}>
                  <input
                    className="field"
                    disabled={!online}
                    placeholder="Notification title"
                    value={title}
                    onChange={(e) => setTitle(e.target.value)}
                  />
                  <div className="row nowrap">
                    <input
                      className="field"
                      disabled={!online}
                      placeholder="Message body"
                      value={body}
                      onChange={(e) => setBody(e.target.value)}
                    />
                    <Btn type="submit" disabled={!online || !title.trim()}>
                      Send
                    </Btn>
                  </div>
                </form>
              </section>

              <section className="card">
                <div className="between">
                  <h2>Timeline</h2>
                  <Btn look="sm link" onClick={() => ctx.go("timeline")}>
                    View all
                  </Btn>
                </div>
                {ctx.transfers.some((t) => t.state === "active") && (
                  <div className="stack" style={{ gap: 6 }}>
                    {ctx.transfers
                      .filter((t) => t.state === "active")
                      .slice(0, 3)
                      .map((t) => (
                        <div key={`active-${t.id}`} className="between">
                          <div className="file truncate">
                            <Icon
                              name={t.direction === "up" ? "arrow_upward" : "arrow_downward"}
                              size={15}
                              className="accent"
                            />
                            <span className="mono truncate">{t.name}</span>
                          </div>
                          <span className="sub nowrap">transferring...</span>
                        </div>
                      ))}
                  </div>
                )}
                {!(timelineList.data?.length) ? (
                  <span className="sub">Recent files, photos, chat, links & actions will appear here.</span>
                ) : (
                  <div className="stack" style={{ gap: 8 }}>
                    {timelineList.data.slice(0, 5).map((item) => (
                      <div key={item.id} className="row nowrap" style={{ gap: 10, alignItems: "flex-start" }}>
                        <Icon
                          name={timelineIcon(item.kind)}
                          size={16}
                          className={item.direction === "out" ? "accent" : "t-ok"}
                        />
                        <div className="stack truncate" style={{ flex: 1, gap: 1 }}>
                          <div className="between" style={{ gap: 8 }}>
                            <span className="truncate" style={{ fontWeight: 500 }} title={item.title}>
                              {item.title}
                            </span>
                            <span className="sub" style={{ fontSize: 11, flex: "none" }}>
                              {formatTime(item.ts_ms)}
                            </span>
                          </div>
                          <span className="sub truncate" style={{ fontSize: 12 }} title={item.detail}>
                            {item.detail}
                          </span>
                        </div>
                      </div>
                    ))}
                  </div>
                )}
              </section>
            </div>
          </div>
        </>
      )}
    </>
  );
}

function Gauge({ title, value, tone = "", meter, children }: { title: string; value: string; tone?: string; meter?: number; children: ReactNode }) {
  return (
    <section className="card">
      <div className="between">
        <h3>{title}</h3>
        <span className={`mono truncate ${tone ? `t-${tone}` : ""}`}>{value}</span>
      </div>
      {meter !== undefined && <Meter value={meter} tone={tone} />}
      <span className="sub">{children}</span>
    </section>
  );
}

export function Monitor({ ctx }: { ctx: Ctx }) {
  const stats = useStats(ctx);
  const caps = useCaps(ctx);
  const s = stats.data && readStats(stats.data);
  return (
    <>
      <PageHead title="System" sub={peerLine(ctx)}>
        <Btn
          icon="refresh"
          disabled={!ctx.online || stats.loading}
          onClick={() => {
            void stats.reload();
            void caps.reload();
          }}
        >
          {stats.loading ? "Refreshing..." : "Refresh"}
        </Btn>
      </PageHead>

      {!ctx.online ? (
        <Offline ctx={ctx} />
      ) : (
        <>
          {!stats.data && (
            <section className="card">
              <Status load={stats} what="system stats" empty={false} />
            </section>
          )}
          {stats.data && s && (
            <div className="cols cards">
              <section className="card">
                <div className="between">
                  <h3>Device</h3>
                  <Icon name="dns" className="accent" />
                </div>
                <div className="stack" style={{ gap: 4 }}>
                  {[
                    ["Name", stats.data.hostname],
                    ["Operating system", stats.data.os],
                    ["Koyuki version", caps.data ? `v${caps.data.version}` : "..."],
                  ].map(([label, value]) => (
                    <div className="between" key={label}>
                      <span className="sub">{label}</span>
                      <span className="mono truncate">{value}</span>
                    </div>
                  ))}
                </div>
              </section>
              <Gauge title="CPU" value={stats.data.cpu_info} meter={s.cpuPercent ?? undefined}>
                {s.cpuPercent === null
                  ? stats.data.cpu_info.startsWith("load ")
                    ? "Load average over the last minute"
                    : "Device runtime"
                  : "Average over all cores"}
              </Gauge>
              <Gauge title="Memory" value={s.ram} meter={s.ramUsed}>
                {`${s.ramUsed}% in use · ${s.ramFree} GB available`}
              </Gauge>
              <Gauge title="Disk" value={`${s.disk} free`} tone={s.diskTone} meter={s.diskUsed}>
                {`${s.diskUsed}% used on the system drive`}
              </Gauge>
              {stats.data.battery_percent !== null && (
                <Gauge title="Battery" value={`${stats.data.battery_percent}%`} tone={s.batteryTone} meter={stats.data.battery_percent}>
                  Charge level
                </Gauge>
              )}
              {s.gpu && (
                <Gauge title="Graphics" value={`${s.gpu.use}%`} tone="info" meter={s.gpu.use}>
                  {`${s.gpu.name} · ${s.gpu.temp}°C`}
                </Gauge>
              )}
            </div>
          )}

          <section className="card">
            <details>
              <summary>{`What ${ctx.name} supports`}</summary>
              <Status load={caps} what="its features" empty={false} />
              <div className="row">
                {caps.data?.features.map((feature) => (
                  <span className="badge" key={feature}>
                    {feature.replace(/_/g, " ")}
                  </span>
                ))}
              </div>
            </details>
          </section>
        </>
      )}
    </>
  );
}

export function Applications({ ctx }: { ctx: Ctx }) {
  const caps = useCaps(ctx);
  const features = caps.data?.features ?? null;
  const hasPhoneApps = features?.includes("phone_apps") ?? false;
  const hasAdbTunnel = features?.includes("adb_tunnel") ?? false;
  const apps = useLoad(
    ctx.online && !hasPhoneApps,
    async () => (await invoke<string[]>("list_apps", { peer: ctx.name })).sort(),
    [ctx.name, hasPhoneApps],
  );
  const phoneApps = useLoad(
    ctx.online && hasPhoneApps,
    () => invoke<PhoneAppEntry[]>("list_phone_apps", { peer: ctx.name }),
    [ctx.name, hasPhoneApps],
  );
  const mirrors = useLoad(true, () => invoke<MirrorView[]>("list_mirrors"), [ctx.name]);
  const [query, setQuery] = useState("");
  const [lowQuality, setLowQuality] = useState(false);
  const [starting, setStarting] = useState<string | null>(null);
  const [mirrorError, setMirrorError] = useState<string | null>(null);
  const { name: peer, run } = ctx;

  useEffect(() => {
    const timer = window.setInterval(() => void mirrors.reload(), 3000);
    return () => window.clearInterval(timer);
  }, [mirrors.reload]);

  // scrcpy can still fail after its window was asked for.
  useEffect(() => {
    const off = listen<{ peer: string; error: string }>("mirror-failed", ({ payload }) => {
      if (payload.peer === peer) setMirrorError(payload.error);
      void mirrors.reload();
    });
    return () => void off.then((stop) => stop());
  }, [peer, mirrors.reload]);

  const openMirror = async (app: PhoneAppEntry | null) => {
    const key = app?.package ?? "__screen__";
    setStarting(key);
    setMirrorError(null);
    try {
      await invoke<MirrorView>("start_mirror", {
        peer,
        app: app?.package ?? null,
        label: app?.label ?? null,
        low: lowQuality,
      });
      ctx.notify("ok", app ? `Opening ${app.label} from ${peer}` : `Opening ${peer} screen`);
      await mirrors.reload();
    } catch (err) {
      const msg = String(err);
      setMirrorError(msg);
      ctx.notify("err", msg);
    } finally {
      setStarting(null);
    }
  };

  const stopMirror = async (m: MirrorView) => {
    if (await run("stop_mirror", { id: m.id }, `Stopped ${m.label}`)) {
      await mirrors.reload();
    }
  };

  const peerMirrors = (mirrors.data ?? []).filter((m) => m.peer === peer);
  const filteredPhoneApps = (phoneApps.data ?? []).filter((a) => {
    const q = query.trim().toLowerCase();
    return !q || a.label.toLowerCase().includes(q) || a.package.toLowerCase().includes(q);
  });

  if (hasPhoneApps || hasAdbTunnel) {
    return (
      <>
        <PageHead
          title="Apps and screen"
          sub={peerLine(ctx)}
        >
          <Btn icon="refresh" disabled={!ctx.online || phoneApps.loading} onClick={phoneApps.reload}>
            Refresh
          </Btn>
          <Btn icon="smartphone" look="primary" disabled={!ctx.online} onClick={ctx.openPhoneMirror}>
            Show phone screen
          </Btn>
        </PageHead>

        {!ctx.online ? (
          <Offline ctx={ctx} />
        ) : (
          <>
            {mirrorError && (
              <div className="notice" role="alert">
                <Icon name="error" />
                <span>{mirrorError}</span>
              </div>
            )}

            {hasAdbTunnel && (
              <section className="card">
                <div className="between" style={{ flexWrap: "wrap" }}>
                  <div>
                    <h2>Separate app windows</h2>
                    <p className="sub">Click an app below to open it in its own window. This needs USB debugging; Show phone screen does not.</p>
                  </div>
                  <div className="row">
                    <select
                      className="field sm"
                      aria-label="Picture quality"
                      style={{ width: "auto", flex: "none" }}
                      value={lowQuality ? "low" : "auto"}
                      onChange={(e) => setLowQuality(e.target.value === "low")}
                    >
                      <option value="auto">Normal quality</option>
                      <option value="low">Slow connection</option>
                    </select>
                    <Btn
                      icon="screenshot_monitor"
                      disabled={starting !== null}
                      onClick={() => void openMirror(null)}
                    >
                      {starting === "__screen__" ? "Connecting..." : "Whole screen"}
                    </Btn>
                  </div>
                </div>
                <details open={mirrorError !== null}>
                  <summary>How to set it up (again after every phone restart)</summary>
                  <ol className="steps">
                    <li>On the phone, turn on USB debugging in Developer options.</li>
                    <li>In Koyuki Lynk on the phone, open More and turn on Apps in their own window.</li>
                    <li>
                      Connect the phone with a USB cable once and run <code className="mono accent">adb tcpip 5555</code> on this PC.
                    </li>
                    <li>Unplug the cable and click an app.</li>
                  </ol>
                </details>
              </section>
            )}

            {peerMirrors.length > 0 && (
              <section className="card">
                <div className="between">
                  <h2>Open windows</h2>
                  <span className="sub">{`${peerMirrors.length} running`}</span>
                </div>
                <div className="list">
                  {peerMirrors.map((m) => (
                    <div className="between" key={m.id}>
                      <div className="truncate">
                        <div className="row">
                          <h3>{m.label}</h3>
                          {m.low && <span className="badge soft">Slow connection</span>}
                        </div>
                        <span className="sub truncate">{m.app ?? "Whole screen"}</span>
                      </div>
                      <Btn icon="stop" look="md danger" onClick={() => void stopMirror(m)}>
                        Stop
                      </Btn>
                    </div>
                  ))}
                </div>
              </section>
            )}

            {hasPhoneApps && (
              <section className="card">
                <div className="between" style={{ flexWrap: "wrap" }}>
                  <h2>Phone apps</h2>
                  <input
                    className="field sm"
                    style={{ maxWidth: 280 }}
                    aria-label="Search phone apps"
                    placeholder="Search apps..."
                    value={query}
                    onChange={(e) => setQuery(e.target.value)}
                  />
                </div>
                {filteredPhoneApps.length ? (
                  <div className="cols cards">
                    {filteredPhoneApps.map((app) => (
                      <button
                        key={app.package}
                        type="button"
                        className="tile"
                        style={{ textAlign: "left", cursor: "pointer" }}
                        disabled={starting !== null}
                        onClick={() => void openMirror(app)}
                      >
                        <div className="row nowrap" style={{ gap: 12 }}>
                          {app.icon ? (
                            <img
                              src={`data:image/png;base64,${app.icon}`}
                              alt=""
                              width={36}
                              height={36}
                              style={{ borderRadius: 8, flexShrink: 0 }}
                            />
                          ) : (
                            <span className="icon-box">
                              <Icon name="apps" size={20} />
                            </span>
                          )}
                          <div className="truncate">
                            <div style={{ fontWeight: 600 }} className="truncate">
                              {starting === app.package ? `Opening ${app.label}...` : app.label}
                            </div>
                            <div className="mono sub truncate">{app.package}</div>
                          </div>
                        </div>
                      </button>
                    ))}
                  </div>
                ) : (
                  <Status
                    load={phoneApps}
                    what="phone apps"
                    empty={query ? `No apps matching "${query}".` : `No launcher apps reported by ${peer}.`}
                  />
                )}
              </section>
            )}
          </>
        )}
      </>
    );
  }

  return (
    <>
      <PageHead title="Apps" sub={peerLine(ctx)}>
        <Btn icon="refresh" disabled={!ctx.online || apps.loading} onClick={apps.reload}>
          Refresh
        </Btn>
      </PageHead>
      {!ctx.online ? (
        <Offline ctx={ctx} />
      ) : apps.data?.length ? (
        <div className="cols cards">
          {apps.data.map((alias) => (
            <section className="card" key={alias}>
              <div className="row nowrap" style={{ gap: 12 }}>
                <span className="icon-box">
                  <Icon name={appIcon(alias)} size={20} />
                </span>
                <div className="truncate">
                  <h3 className="truncate">{alias[0].toUpperCase() + alias.slice(1)}</h3>
                  <div className="sub truncate">{`On ${peer}`}</div>
                </div>
              </div>
              <Btn look="primary block" onClick={() => run("launch_app", { peer, alias }, `Launched ${alias} on ${peer}`)}>
                Launch
              </Btn>
            </section>
          ))}
        </div>
      ) : (
        <section className="card">
          <Status load={apps} what="apps" empty={`No apps are allowed on ${peer}. Add aliases to its bridge-apps.json.`} />
        </section>
      )}
    </>
  );
}
