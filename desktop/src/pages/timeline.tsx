// Unified cross-device Activity Timeline / History.
import { useEffect, useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { confirm } from "@tauri-apps/plugin-dialog";
import type { IconName } from "../icons";
import type { Ctx, TimelineEntry } from "../types";
import { Btn, Icon, PageHead, Skeleton, formatTime, useLoad } from "../ui";

type FilterKind = "all" | "files" | "photo" | "chat" | "url" | "clipboard" | "actions";

const FILTERS: { id: FilterKind; label: string }[] = [
  { id: "all", label: "All" },
  { id: "files", label: "Files & Folders" },
  { id: "photo", label: "Photos" },
  { id: "chat", label: "Chat" },
  { id: "url", label: "Links" },
  { id: "clipboard", label: "Clipboard" },
  { id: "actions", label: "Actions" },
];

export function timelineIcon(kind: string): IconName {
  switch (kind) {
    case "folder":
      return "folder_open";
    case "file":
      return "description";
    case "photo":
      return "photo_library";
    case "chat":
      return "chat";
    case "url":
      return "public";
    case "clipboard":
      return "content_paste";
    case "ring":
      return "notifications_active";
    case "power":
      return "bolt";
    case "app":
      return "apps";
    default:
      return "history";
  }
}

function matchesFilter(entry: TimelineEntry, filter: FilterKind): boolean {
  switch (filter) {
    case "all":
      return true;
    case "files":
      return entry.kind === "file" || entry.kind === "folder";
    case "photo":
      return entry.kind === "photo";
    case "chat":
      return entry.kind === "chat";
    case "url":
      return entry.kind === "url";
    case "clipboard":
      return entry.kind === "clipboard";
    case "actions":
      return entry.kind === "power" || entry.kind === "ring" || entry.kind === "app";
  }
}

function dayLabel(tsMs: number): string {
  if (!tsMs) return "Earlier";
  const d = new Date(tsMs);
  const now = new Date();
  const startToday = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime();
  const startDay = new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
  const diffDays = Math.round((startToday - startDay) / 86_400_000);
  if (diffDays === 0) return "Today";
  if (diffDays === 1) return "Yesterday";
  return d.toLocaleDateString(undefined, { weekday: "short", month: "short", day: "numeric", year: "numeric" });
}

export function Timeline({ ctx }: { ctx: Ctx }) {
  const history = useLoad(true, () => invoke<TimelineEntry[]>("list_timeline", { limit: 300 }), []);
  const [filter, setFilter] = useState<FilterKind>("all");
  const [query, setQuery] = useState("");
  const [peerOnly, setPeerOnly] = useState(false);

  useEffect(() => {
    const t = window.setInterval(() => void history.reload(), 5000);
    return () => window.clearInterval(t);
  }, [history.reload]);

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    return (history.data ?? []).filter((e) => {
      if (!matchesFilter(e, filter)) return false;
      if (peerOnly && ctx.peer) {
        if (e.peer_name !== ctx.name && e.peer_node_id !== ctx.peer.record.node_id) return false;
      }
      if (!q) return true;
      return (
        e.title.toLowerCase().includes(q) ||
        e.detail.toLowerCase().includes(q) ||
        e.peer_name.toLowerCase().includes(q) ||
        e.kind.toLowerCase().includes(q)
      );
    });
  }, [history.data, filter, query, peerOnly, ctx.peer, ctx.name]);

  const grouped = useMemo(() => {
    const groups: { label: string; items: TimelineEntry[] }[] = [];
    for (const item of filtered) {
      const label = dayLabel(item.ts_ms);
      const last = groups[groups.length - 1];
      if (last && last.label === label) {
        last.items.push(item);
      } else {
        groups.push({ label, items: [item] });
      }
    }
    return groups;
  }, [filtered]);

  const clearAll = async () => {
    const ok = await confirm("Clear all saved timeline history on this PC?", {
      title: "Clear timeline",
      kind: "warning",
      okLabel: "Clear",
    });
    if (!ok) return;
    if (await ctx.run("clear_timeline", {}, "Timeline cleared")) {
      void history.reload();
    }
  };

  const clearEverything = async () => {
    const ok = await confirm(
      "Clear EVERYTHING on this PC (Timeline, Device Chat, Clipboard history including pinned, and Mirrored Notifications)? Paired devices and settings are kept.",
      {
        title: "Clear everything",
        kind: "warning",
        okLabel: "Clear everything",
      },
    );
    if (!ok) return;
    if (await ctx.run("clear_everything", {}, "Cleared all history, chat, clipboard & notifications")) {
      void history.reload();
    }
  };

  const reveal = async (path: string) => {
    try {
      await invoke("reveal_path", { path });
    } catch (err) {
      ctx.notify("err", String(err));
    }
  };

  return (
    <>
      <PageHead
        title="Timeline"
        sub={`${filtered.length} ${filtered.length === 1 ? "event" : "events"} · files, photos, chat, links & actions`}
      >
        <Btn icon="refresh" disabled={history.loading} onClick={() => void history.reload()}>
          Refresh
        </Btn>
        <Btn
          icon="delete_sweep"
          look="danger"
          disabled={!history.data?.length}
          onClick={() => void clearAll()}
        >
          Clear history
        </Btn>
        <Btn
          icon="delete_sweep"
          look="danger"
          onClick={() => void clearEverything()}
        >
          Clear everything
        </Btn>
      </PageHead>

      <section className="card" style={{ gap: 12 }}>
        <div className="row" style={{ gap: 8 }}>
          <input
            className="field"
            style={{ flex: 1, minWidth: 200 }}
            placeholder="Search files, photos, messages, links, or device..."
            value={query}
            onChange={(e) => setQuery(e.target.value)}
          />
          {ctx.peer && (
            <Btn
              look={peerOnly ? "sm primary" : "sm"}
              onClick={() => setPeerOnly((v) => !v)}
            >
              {peerOnly ? `Only ${ctx.name}` : "All devices"}
            </Btn>
          )}
        </div>

        <div className="chips">
          {FILTERS.map((f) => (
            <button
              key={f.id}
              type="button"
              className={`chip ${filter === f.id ? "active" : ""}`}
              onClick={() => setFilter(f.id)}
            >
              {f.label}
            </button>
          ))}
        </div>
      </section>

      {history.loading && !history.data ? (
        <section className="card">
          <div className="stack" style={{ gap: 10 }}>
            {Array.from({ length: 6 }).map((_, i) => (
              <div key={i} className="between">
                <Skeleton width="55%" height={18} />
                <Skeleton width="18%" height={14} />
              </div>
            ))}
          </div>
        </section>
      ) : grouped.length === 0 ? (
        <section className="card">
          <div className="empty">
            No timeline history yet. File drops, folder sends, photo backups, chat messages, shared links, and device actions will show up here automatically.
          </div>
        </section>
      ) : (
        <div className="stack" style={{ gap: 14 }}>
          {grouped.map((g) => (
            <section key={g.label} className="card" style={{ gap: 10 }}>
              <div className="between">
                <h3>{g.label}</h3>
                <span className="sub">{`${g.items.length} ${g.items.length === 1 ? "item" : "items"}`}</span>
              </div>
              <div className="stack" style={{ gap: 6 }}>
                {g.items.map((item) => (
                  <div
                    key={item.id}
                    className="tile"
                    style={{
                      flexDirection: "row",
                      alignItems: "center",
                      justifyContent: "space-between",
                      gap: 12,
                      padding: "10px 12px",
                    }}
                  >
                    <div className="row nowrap truncate" style={{ flex: 1, gap: 10 }}>
                      <div
                        style={{
                          width: 34,
                          height: 34,
                          borderRadius: 9,
                          background: "var(--surface-2, rgba(173,198,255,0.08))",
                          display: "grid",
                          placeItems: "center",
                          flex: "none",
                        }}
                      >
                        <Icon name={timelineIcon(item.kind)} size={18} className="accent" />
                      </div>
                      <div className="stack truncate" style={{ flex: 1, gap: 2 }}>
                        <div className="row tight nowrap truncate">
                          <Icon
                            name={item.direction === "out" ? "arrow_upward" : "arrow_downward"}
                            size={13}
                            className={item.direction === "out" ? "accent" : "t-ok"}
                          />
                          <strong className="truncate" title={item.title}>
                            {item.title}
                          </strong>
                        </div>
                        <span className="sub truncate" title={item.detail}>
                          {item.detail}
                        </span>
                      </div>
                    </div>
                    <div className="row tight nowrap">
                      <span className="sub mono" style={{ fontSize: 11 }}>
                        {formatTime(item.ts_ms)}
                      </span>
                      {item.path && (
                        <Btn
                          icon="folder_open"
                          look="sm"
                          onClick={() => void reveal(item.path!)}
                        >
                          Open
                        </Btn>
                      )}
                    </div>
                  </div>
                ))}
              </div>
            </section>
          ))}
        </div>
      )}
    </>
  );
}
