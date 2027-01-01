import { useCallback, useEffect, useRef, useState } from "react";
import type { ButtonHTMLAttributes, ReactNode } from "react";
import { ICONS } from "./icons";
import type { IconName } from "./icons";
import type { Ctx, PeerRecord } from "./types";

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

export const percent = (part: number, total: number) => (total > 0 ? Math.round((part / total) * 100) : 0);

export const osName = (os: PeerRecord["os"]) => (typeof os === "string" ? os : os.other);

export const peerLine = (ctx: Ctx) =>
  ctx.peer ? `${ctx.name} · ${ctx.peer.presence.state}${ctx.online ? ` · ${ctx.peer.presence.path}` : ""}` : "no peer selected";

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
      <h2>{ctx.peer ? "Peer offline" : "No peer selected"}</h2>
      <p className="empty">
        {ctx.peer
          ? `Start koyukid on ${ctx.name} to use this page.`
          : "Pair a device with the koyuki CLI, then pick it in the sidebar."}
      </p>
    </section>
  );
}

/** The state of a list or panel that has nothing to show yet. Empty when there is data. */
export function Status({ load, what, empty }: { load: Load<unknown>; what: string; empty: string | false }) {
  if (load.error) return <div className="empty t-err">{`Could not load ${what}: ${load.error}`}</div>;
  if (load.data === null) return <div className="empty">{`Loading ${what}...`}</div>;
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
    void reload();
    return () => void call.current++;
  }, [reload]);
  return { ...state, reload };
}
