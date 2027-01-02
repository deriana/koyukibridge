import { useCallback, useEffect, useRef, useState } from "react";
import type { ButtonHTMLAttributes, CSSProperties, ReactNode } from "react";
import { ICONS } from "./icons";
import type { IconName } from "./icons";
import type { Ctx, PeerRecord, PeerView } from "./types";

export function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 ** 2) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 ** 3) return `${(bytes / 1024 ** 2).toFixed(1)} MB`;
  return `${(bytes / 1024 ** 3).toFixed(1)} GB`;
}

export function formatTime(unixMs: number): string {
  if (!unixMs) return "unknown";
  return new Date(unixMs).toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" });
}

export function formatLastSeen(unixSec?: number): string {
  if (!unixSec) return "Never seen";
  const diffSec = Math.max(0, Math.floor(Date.now() / 1000) - unixSec);
  if (diffSec < 60) return "Last seen just now";
  if (diffSec < 3600) return `Last seen ${Math.floor(diffSec / 60)}m ago`;
  if (diffSec < 86400) return `Last seen ${Math.floor(diffSec / 3600)}h ago`;
  return `Last seen ${new Date(unixSec * 1000).toLocaleDateString(undefined, { month: "short", day: "numeric" })}`;
}

export function formatDuration(ms: number): string {
  if (!ms || ms < 0) return "0:00";
  const totalSec = Math.floor(ms / 1000);
  const m = Math.floor(totalSec / 60);
  const s = totalSec % 60;
  return `${m}:${s.toString().padStart(2, "0")}`;
}

export const percent = (part: number, total: number) => (total > 0 ? Math.round((part / total) * 100) : 0);

export const osName = (os: PeerRecord["os"]) => (typeof os === "string" ? os : os.other);

export function inferDeviceKind(p: PeerView | null, overrideKind?: string): "phone" | "laptop" | "desktop" {
  if (overrideKind === "phone" || overrideKind === "laptop" || overrideKind === "desktop") return overrideKind;
  if (!p) return "desktop";
  const os = osName(p.record.os).toLowerCase();
  const nm = p.record.name.toLowerCase();
  if (os === "android" || os === "ios" || p.record.capabilities.includes("mobile")) return "phone";
  if (nm.includes("laptop") || nm.includes("book") || nm.includes("thinkpad")) return "laptop";
  return "desktop";
}

export function deviceIcon(kind: "phone" | "laptop" | "desktop"): IconName {
  if (kind === "phone") return "smartphone";
  if (kind === "laptop") return "laptop";
  return "desktop_windows";
}

const PATHS: Record<string, string> = { lan: "same Wi-Fi", direct: "direct", relay: "through a relay" };

/** How a device is reached, in words. */
export const pathLabel = (path: string) => PATHS[path] ?? path;

export const peerLine = (ctx: Ctx) =>
  ctx.peer ? `${ctx.name} · ${ctx.online ? `online, ${pathLabel(ctx.peer.presence.path)}` : "offline"}` : "no device selected";

export function Icon({ name, size = 18, className }: { name: IconName; size?: number; className?: string }) {
  return (
    <svg className={className} width={size} height={size} viewBox="0 -960 960 960" fill="currentColor" aria-hidden="true">
      <path d={ICONS[name]} />
    </svg>
  );
}

type BtnProps = ButtonHTMLAttributes<HTMLButtonElement> & { icon?: IconName; look?: string };

/** `look` takes the style classes of .btn: primary, soft, link, danger, sm, md, block. */
export function Btn({ icon, look = "", children, ...rest }: BtnProps) {
  return (
    <button type="button" {...rest} className={`btn ${look}`}>
      {icon && <Icon name={icon} size={16} />}
      {children}
    </button>
  );
}

export function Toggle({ on, label, onChange }: { on: boolean; label: string; onChange: (on: boolean) => void }) {
  return (
    <button type="button" role="switch" className="toggle" aria-checked={on} aria-label={label} onClick={() => onChange(!on)} />
  );
}

export function Meter({ value, tone = "" }: { value: number; tone?: string }) {
  return (
    <div className="meter">
      <div className={tone} style={{ width: `${Math.min(100, Math.max(0, value))}%` }} />
    </div>
  );
}

/** Follows the pointer by itself and calls `onCommit` once it rests, so a drag doesn't send every step. */
export function Slider({ value, label, onCommit }: { value: number; label: string; onCommit: (value: number) => Promise<unknown> }) {
  const [draft, setDraft] = useState<number | null>(null);
  const commit = useRef(onCommit);
  commit.current = onCommit;
  useEffect(() => {
    if (draft === null) return;
    const timer = window.setTimeout(async () => {
      await commit.current(draft);
      setDraft((current) => (current === draft ? null : current));
    }, 140);
    return () => window.clearTimeout(timer);
  }, [draft]);
  const shown = draft ?? value;
  return (
    <label className="stack" style={{ gap: 6 }}>
      <span className="between">
        <span className="sub">{label}</span>
        <span className="mono sub">{`${shown}%`}</span>
      </span>
      <input
        type="range"
        className="slider"
        min={0}
        max={100}
        value={shown}
        style={{ "--fill": `${shown}%` } as CSSProperties}
        onChange={(e) => setDraft(Number(e.target.value))}
      />
    </label>
  );
}

export function Skeleton({ width = "100%", height = 14, radius = 6, style }: { width?: number | string; height?: number | string; radius?: number; style?: CSSProperties }) {
  return <span className="skeleton" style={{ width, height, borderRadius: radius, ...style }} aria-hidden="true" />;
}

export function SkeletonRows({ count = 3 }: { count?: number }) {
  return (
    <div className="stack" style={{ gap: 10, padding: "8px 0" }}>
      {Array.from({ length: count }).map((_, i) => (
        <div key={i} className="stack" style={{ gap: 6 }}>
          <Skeleton width={`${70 - (i % 3) * 14}%`} height={13} />
          <Skeleton width={`${45 + (i % 2) * 20}%`} height={10} />
        </div>
      ))}
    </div>
  );
}

/** Realistic hardware frame (Phone, Laptop, or Desktop Monitor) showing the device's live wallpaper. */
export function DeviceFrame({
  kind,
  wallpaper,
  loading,
}: {
  kind: "phone" | "laptop" | "desktop";
  wallpaper?: string;
  loading?: boolean;
}) {
  if (kind === "phone") {
    return (
      <div className="device-frame phone">
        <div className="device-screen">
          <div className="phone-notch" />
          {wallpaper ? (
            <img src={wallpaper} alt="" className="device-wallpaper" />
          ) : loading ? (
            <div className="skeleton device-wallpaper" />
          ) : (
            <div className="device-wallpaper fallback">
              <Icon name="smartphone" size={22} className="accent" />
            </div>
          )}
          <div className="phone-pill" />
        </div>
      </div>
    );
  }
  if (kind === "laptop") {
    return (
      <div className="device-frame laptop">
        <div className="laptop-lid">
          <div className="device-screen">
            {wallpaper ? (
              <img src={wallpaper} alt="" className="device-wallpaper" />
            ) : loading ? (
              <div className="skeleton device-wallpaper" />
            ) : (
              <div className="device-wallpaper fallback">
                <Icon name="laptop" size={22} className="accent" />
              </div>
            )}
          </div>
        </div>
        <div className="laptop-base" />
      </div>
    );
  }
  return (
    <div className="device-frame desktop">
      <div className="desktop-bezel">
        <div className="device-screen">
          {wallpaper ? (
            <img src={wallpaper} alt="" className="device-wallpaper" />
          ) : loading ? (
            <div className="skeleton device-wallpaper" />
          ) : (
            <div className="device-wallpaper fallback">
              <Icon name="desktop_windows" size={22} className="accent" />
            </div>
          )}
        </div>
      </div>
      <div className="desktop-stand" />
      <div className="desktop-foot" />
    </div>
  );
}

export function PageHead({ title, sub, badge, children }: { title: string; sub: string; badge?: ReactNode; children?: ReactNode }) {
  return (
    <header className="page-head">
      <div>
        <div className="row">
          <h1>{title}</h1>
          {badge}
        </div>
        <p className="sub">{sub}</p>
      </div>
      <div className="row">{children}</div>
    </header>
  );
}

export function Offline({ ctx }: { ctx: Ctx }) {
  return (
    <section className="card">
      <span className="icon-box">
        <Icon name="devices" size={20} />
      </span>
      <h2>{ctx.peer ? `${ctx.name} is offline` : "No device selected"}</h2>
      <p className="empty">
        {ctx.peer
          ? `Open Koyuki Lynk on ${ctx.name} to use this page. ${formatLastSeen(ctx.peer.presence.last_seen_unix)}.`
          : "Click Pair device in the sidebar, then choose the device there."}
      </p>
    </section>
  );
}

/** The state of a list or panel that has nothing to show yet. Empty when there is data. */
export function Status({ load, what, empty }: { load: Load<unknown>; what: string; empty: string | false }) {
  if (load.error) return <div className="empty t-err">{`Could not load ${what}: ${load.error}`}</div>;
  if (load.data === null) return <SkeletonRows count={3} />;
  return empty ? <div className="empty">{empty}</div> : null;
}

export interface Load<T> {
  data: T | null;
  error: string | null;
  loading: boolean;
  reload: () => Promise<void>;
}

/** Runs `fetcher` now and whenever `deps` change. Late answers of an older call are dropped. */
export function useLoad<T>(enabled: boolean, fetcher: () => Promise<T>, deps: unknown[]): Load<T> {
  const [state, setState] = useState<Omit<Load<T>, "reload">>({ data: null, error: null, loading: enabled });
  const call = useRef(0);
  const reload = useCallback(async () => {
    const id = ++call.current;
    if (!enabled) return setState({ data: null, error: null, loading: false });
    setState((s) => ({ ...s, loading: true }));
    try {
      const data = await fetcher();
      if (id === call.current) setState({ data, error: null, loading: false });
    } catch (err) {
      if (id === call.current) setState({ data: null, error: String(err), loading: false });
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [enabled, ...deps]);
  useEffect(() => {
    // What was loaded belongs to something else, such as another folder or device.
    setState({ data: null, error: null, loading: enabled });
    void reload();
    return () => void call.current++;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [reload]);
  return { ...state, reload };
}
