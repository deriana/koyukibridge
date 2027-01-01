// Pages about the selected peer itself: control, live stats and its apps.
import { useEffect, useRef, useState } from "react";
import type { FormEvent, ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { IconName } from "../icons";
import type { BridgeCaps, Ctx, MirrorView, PhoneAppEntry, SysStats } from "../types";
import { Btn, Icon, Meter, Offline, PageHead, Status, osName, peerLine, percent, useLoad } from "../ui";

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
  const [url, setUrl] = useState("");
  const [title, setTitle] = useState("");
  const [body, setBody] = useState("");
  const [ringing, setRinging] = useState(false);
  const ringTimer = useRef<number | null>(null);
  const { name: peer, online, run } = ctx;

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
  const refresh = () => {
    void stats.reload();
    void caps.reload();
    void apps.reload();
  };

  const presence = ctx.peer?.presence;
  const s = stats.data && readStats(stats.data);
  const features = caps.data?.features ?? null;
  const hasFeature = (feature: string) => features?.includes(feature) ?? false;
  const showLock = hasFeature("power_lock");
  const showRing = features === null || hasFeature("app_ring");
  const canStopRing = hasFeature("ring_stop");
  const ringSeconds = showLock ? 5 : 60;
  const showMedia = hasFeature("remote_media");
  const showApps = hasFeature("app_launch");

  const startRing = async () => {
    if (await run("ring_peer", { peer, seconds: ringSeconds }, `Ringing ${peer} for ${ringSeconds} seconds`)) {
      if (canStopRing) {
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
  return (
    <>
      <PageHead
        title={peer || "Select a peer"}
        sub={
          ctx.peer
            ? [osName(ctx.peer.record.os), online && presence?.path, online && presence?.rtt_ms !== undefined && `${presence.rtt_ms.toFixed(0)}ms latency`]
                .filter(Boolean)
                .join(" · ")
            : "Choose a device in the sidebar to see live stats and send actions."
        }
        badge={
          ctx.peer && (
            <span className="badge pill">
              <span className={`dot ${online ? "on" : ""}`} />
              {ctx.peer.presence.state}
            </span>
          )
        }
      >
        <Btn icon="refresh" disabled={!online || stats.loading} onClick={refresh}>
          {stats.loading ? "Refreshing..." : "Refresh stats"}
        </Btn>
        <Btn icon="upload_file" look="primary" disabled={!online} onClick={ctx.pickAndSend}>
          Drop file
        </Btn>
      </PageHead>

      {!online ? (
        <Offline ctx={ctx} />
      ) : (
        <>
          <section className="card">
            <div className="between">
              <h2>System snapshot</h2>
              {caps.data && (
                <span className="mono sub">{`Bridge v${caps.data.version} · ${caps.data.os} · can_unlock: ${caps.data.can_unlock}`}</span>
              )}
            </div>
            <Status load={stats} what="system stats" empty={false} />
            {stats.data && s && (
              <div className="tiles">
                <Tile label="Host" value={stats.data.hostname}>
                  <span className="sub">{stats.data.os}</span>
                </Tile>
                <Tile label="CPU load" value={stats.data.cpu_info}>
                  {s.cpuPercent === null ? (
                    <span className="sub">{stats.data.cpu_info.startsWith("load ") ? "1 min average" : "Device"}</span>
                  ) : (
                    <Meter value={s.cpuPercent} />
                  )}
                </Tile>
                <Tile label="RAM usage" value={s.ram}>
                  <Meter value={s.ramUsed} />
                </Tile>
                <Tile label="Disk free" value={s.disk}>
                  <Meter value={s.diskUsed} tone={s.diskTone} />
                </Tile>
                {stats.data.battery_percent !== null && (
                  <Tile label="Battery" value={`${stats.data.battery_percent}%`} tone={s.batteryTone}>
                    <Meter value={stats.data.battery_percent} tone={s.batteryTone} />
                  </Tile>
                )}
                {s.gpu && (
                  <Tile label="GPU" value={s.gpu.name}>
                    <span className="sub">{`${s.gpu.temp}°C · ${s.gpu.use}%`}</span>
                  </Tile>
                )}
              </div>
            )}
          </section>

          <div className="cols wide-left">
            <section className="card">
              <h2>Quick actions</h2>
              <div className="row">
                {showLock && (
                  <Btn icon="lock" onClick={() => run("send_power", { peer, action: "lock" }, `Locked ${peer}`)}>
                    Lock screen
                  </Btn>
                )}
                {caps.data?.can_unlock && (
                  <Btn icon="lock_open" onClick={() => run("send_power", { peer, action: "unlock" }, `Unlocked ${peer}`)}>
                    Unlock screen
                  </Btn>
                )}
                {showRing &&
                  (ringing ? (
                    <Btn icon="stop" look="danger" onClick={stopRing}>
                      Stop ringing
                    </Btn>
                  ) : (
                    <Btn icon="notifications_active" onClick={startRing}>
                      Ring device
                    </Btn>
                  ))}
              </div>
              {showMedia && (
                <div className="section">
                  <h3>Media controls</h3>
                  <div className="row">
                    {MEDIA.map((m) => (
                      <Btn
                        key={m.action}
                        icon={m.icon}
                        look={m.action === "play_pause" ? "soft" : ""}
                        onClick={() => run("send_media", { peer, action: m.action }, `Sent ${m.label} to ${peer}`)}
                      >
                        {m.label}
                      </Btn>
                    ))}
                  </div>
                </div>
              )}
              {showApps && (
                <div className="section">
                  <div className="between">
                    <h3>Allowlisted apps</h3>
                    <span className="mono sub">bridge-apps.json</span>
                  </div>
                  <Status load={apps} what="apps" empty={apps.data?.length === 0 && `No apps are allowed on ${peer}.`} />
                  <div className="row">
                    {apps.data?.map((alias) => (
                      <button
                        key={alias}
                        type="button"
                        className="btn mono"
                        onClick={() => run("launch_app", { peer, alias }, `Launched ${alias} on ${peer}`)}
                      >
                        <Icon name={appIcon(alias)} size={16} className="accent" />
                        {alias}
                      </button>
                    ))}
                  </div>
                </div>
              )}
            </section>

            <section className="card">
              <h2>Handoff & notify</h2>
              <form className="stack" onSubmit={openUrl}>
                <label className="sub" htmlFor="handoff-url">
                  Open URL on peer
                </label>
                <div className="row nowrap">
                  <input
                    id="handoff-url"
                    className="field"
                    type="url"
                    placeholder="https://wiki.archlinux.org"
                    value={url}
                    onChange={(e) => setUrl(e.target.value)}
                  />
                  <Btn type="submit">Open</Btn>
                </div>
                <span className="sub">Only http:// and https:// links are allowed.</span>
              </form>
              <form className="section" onSubmit={sendNotification}>
                <label className="sub" htmlFor="notify-title">
                  Send desktop notification
                </label>
                <input
                  id="notify-title"
                  className="field"
                  style={{ flex: "none" }}
                  placeholder="Title"
                  value={title}
                  onChange={(e) => setTitle(e.target.value)}
                />
                <div className="row nowrap">
                  <input
                    className="field"
                    aria-label="Message body"
                    placeholder="Message body"
                    value={body}
                    onChange={(e) => setBody(e.target.value)}
                  />
                  <Btn type="submit" disabled={!title.trim()}>
                    Send
                  </Btn>
                </div>
              </form>
            </section>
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
      <PageHead title="System Monitor" sub={`Live stats and engine capabilities · ${peerLine(ctx)}`}>
        <Btn
          icon="refresh"
          disabled={!ctx.online || stats.loading}
          onClick={() => {
            void stats.reload();
            void caps.reload();
          }}
        >
          {stats.loading ? "Refreshing..." : "Refresh metrics"}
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
                  <h3>Host & engine</h3>
                  <Icon name="dns" className="accent" />
                </div>
                <div className="stack" style={{ gap: 4 }}>
                  {[
                    ["Hostname", stats.data.hostname],
                    ["Operating system", stats.data.os],
                    ["Engine version", caps.data ? `v${caps.data.version}` : "..."],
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
              <Gauge title="RAM usage" value={s.ram} meter={s.ramUsed}>
                {`${s.ramUsed}% in use · ${s.ramFree} GB available`}
              </Gauge>
              <Gauge title="Disk capacity" value={`${s.disk} free`} tone={s.diskTone} meter={s.diskUsed}>
                {`${s.diskUsed}% used on the system drive`}
              </Gauge>
              {stats.data.battery_percent !== null && (
                <Gauge title="Battery" value={`${stats.data.battery_percent}%`} tone={s.batteryTone} meter={stats.data.battery_percent}>
                  Charge level
                </Gauge>
              )}
              {s.gpu && (
                <Gauge title="GPU (nvidia-smi)" value={`${s.gpu.use}%`} tone="info" meter={s.gpu.use}>
                  {`${s.gpu.name} · ${s.gpu.temp}°C`}
                </Gauge>
              )}
            </div>
          )}

          <section className="card">
            <div className="between">
              <h2>Engine capabilities</h2>
              {caps.data && <span className={`mono ${caps.data.can_unlock ? "t-ok" : "sub"}`}>{`can_unlock: ${caps.data.can_unlock}`}</span>}
            </div>
            <Status load={caps} what="capabilities" empty={false} />
            <div className="row">
              {caps.data?.features.map((feature) => (
                <span className="badge mono" key={feature}>
                  {feature}
                </span>
              ))}
            </div>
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
          title="Applications & Phone Screen"
          sub={`Mirror phone screen or open individual phone apps via scrcpy · ${peerLine(ctx)}`}
        >
          <select
            className="field sm"
            aria-label="Mirror quality"
            style={{ width: "auto", flex: "none" }}
            value={lowQuality ? "low" : "auto"}
            onChange={(e) => setLowQuality(e.target.value === "low")}
          >
            <option value="auto">Auto quality</option>
            <option value="low">Low bandwidth (no audio)</option>
          </select>
          <Btn icon="refresh" disabled={!ctx.online || phoneApps.loading} onClick={phoneApps.reload}>
            Refresh
          </Btn>
          <Btn
            icon="screenshot_monitor"
            look="primary"
            disabled={!ctx.online || starting !== null}
            onClick={() => void openMirror(null)}
          >
            {starting === "__screen__" ? "Connecting..." : "Open phone screen"}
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

            {peerMirrors.length > 0 && (
              <section className="card">
                <div className="between">
                  <h2>Active mirror windows</h2>
                  <span className="sub">{`${peerMirrors.length} running`}</span>
                </div>
                <div className="list">
                  {peerMirrors.map((m) => (
                    <div className="between" key={m.id}>
                      <div className="truncate">
                        <div className="row">
                          <h3>{m.label}</h3>
                          {m.low && <span className="badge soft">low</span>}
                        </div>
                        <span className="mono sub">{`127.0.0.1:${m.port}${m.app ? ` · ${m.app}` : ""}`}</span>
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
      <PageHead title="Applications" sub={`Only aliases from bridge-apps.json on the peer can be started · ${peerLine(ctx)}`}>
        <Btn icon="refresh" disabled={!ctx.online || apps.loading} onClick={apps.reload}>
          Refresh apps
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
                  <div className="mono sub truncate">{`alias: ${alias}`}</div>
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
