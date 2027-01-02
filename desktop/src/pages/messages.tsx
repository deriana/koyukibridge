// Unified Messages inbox grouping chat notifications (WhatsApp, Telegram, Facebook, Discord, etc.)
// by sender and app, with filter pills and inline quick reply.
import { useEffect, useMemo, useState } from "react";
import type { FormEvent } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { ChatMessage, Ctx, MirroredNotif } from "../types";
import { Btn, Icon, PageHead, SkeletonRows, formatTime, useLoad } from "../ui";

interface Conversation {
  id: string;
  sender: string;
  app: string;
  fromNodeId: string;
  fromName: string;
  latestKey: string;
  latestTs: number;
  latestBody: string;
  canReply: boolean;
  messages: MirroredNotif[];
}

export function Messages({ ctx }: { ctx: Ctx }) {
  const list = useLoad(true, () => invoke<MirroredNotif[]>("list_notifs", { limit: 100 }), []);
  const deviceChats = useLoad(true, () => invoke<ChatMessage[]>("list_chat_messages", { limit: 100 }), []);
  const [appFilter, setAppFilter] = useState("All");
  const [search, setSearch] = useState("");
  const [selectedId, setSelectedId] = useState<string>("");
  const [reply, setReply] = useState("");
  const [sending, setSending] = useState(false);

  useEffect(() => {
    const timer = window.setInterval(() => {
      void list.reload();
      void deviceChats.reload();
    }, 3000);
    return () => window.clearInterval(timer);
  }, [list.reload, deviceChats.reload]);

  const apps = useMemo(() => {
    const set = new Set<string>(["Device Chat"]);
    for (const n of list.data ?? []) {
      if (n.app) set.add(n.app);
    }
    return ["All", ...Array.from(set).sort((a, b) => (a === "Device Chat" ? -1 : b === "Device Chat" ? 1 : a.localeCompare(b)))];
  }, [list.data]);

  const conversations = useMemo<Conversation[]>(() => {
    const byId = new Map<string, Conversation>();
    // Include Device Chat threads (PC <-> Phone/Laptop direct chat)
    const chatByPeer = new Map<string, ChatMessage[]>();
    for (const cm of deviceChats.data ?? []) {
      const key = cm.peer_node_id || cm.peer_name;
      const arr = chatByPeer.get(key) ?? [];
      arr.push(cm);
      chatByPeer.set(key, arr);
    }
    if (ctx.peer) {
      const key = ctx.peer.record.node_id;
      if (!chatByPeer.has(key)) chatByPeer.set(key, []);
    }
    for (const [peerKey, msgs] of chatByPeer.entries()) {
      const peerMatch = ctx.peers.find((p) => p.record.node_id === peerKey || p.record.name === peerKey);
      const peerName = peerMatch?.record.name ?? msgs[0]?.peer_name ?? peerKey;
      const peerNodeId = peerMatch?.record.node_id ?? msgs[0]?.peer_node_id ?? peerKey;
      const sorted = [...msgs].sort((a, b) => a.ts_ms - b.ts_ms);
      const last = sorted[sorted.length - 1];
      byId.set(`chat:${peerNodeId}`, {
        id: `chat:${peerNodeId}`,
        sender: `${peerName}`,
        app: "Device Chat",
        fromNodeId: peerNodeId,
        fromName: peerName,
        latestKey: "__device_chat__",
        latestTs: last?.ts_ms ?? Date.now(),
        latestBody: last ? `${last.outgoing ? "You: " : ""}${last.text}` : "Send a quick note to your device",
        canReply: true,
        messages: sorted.map((m) => ({
          key: m.id,
          app: "Device Chat",
          package: "koyuki.chat",
          title: m.outgoing ? "You" : m.peer_name,
          body: m.text,
          category: "chat",
          can_reply: true,
          ts_ms: m.ts_ms,
          from_node_id: m.peer_node_id,
          from_name: m.outgoing ? "You" : m.peer_name,
        })),
      });
    }
    for (const n of list.data ?? []) {
      const sender = n.title?.trim() || n.app;
      const id = `${n.from_node_id}:${n.app}:${sender}`;
      const existing = byId.get(id);
      if (!existing) {
        byId.set(id, {
          id,
          sender,
          app: n.app,
          fromNodeId: n.from_node_id,
          fromName: n.from_name,
          latestKey: n.key,
          latestTs: n.ts_ms,
          latestBody: n.body || n.title,
          canReply: n.can_reply,
          messages: [n],
        });
      } else {
        existing.messages.push(n);
        if (n.ts_ms >= existing.latestTs) {
          existing.latestTs = n.ts_ms;
          existing.latestKey = n.key;
          existing.latestBody = n.body || n.title;
          existing.canReply = existing.canReply || n.can_reply;
        }
      }
    }
    const q = search.trim().toLowerCase();
    return Array.from(byId.values())
      .map((c) => ({ ...c, messages: [...c.messages].sort((a, b) => a.ts_ms - b.ts_ms) }))
      .filter((c) => (appFilter === "All" || c.app === appFilter))
      .filter(
        (c) =>
          !q ||
          c.sender.toLowerCase().includes(q) ||
          c.app.toLowerCase().includes(q) ||
          c.latestBody.toLowerCase().includes(q),
      )
      .sort((a, b) => b.latestTs - a.latestTs);
  }, [list.data, appFilter, search]);

  const active = conversations.find((c) => c.id === selectedId) ?? conversations[0] ?? null;
  const onlineIds = new Set(
    ctx.peers.filter((p) => p.presence.state === "online").map((p) => p.record.node_id),
  );
  const activeOnline = active ? onlineIds.has(active.fromNodeId) : false;

  const sendReply = async (e: FormEvent) => {
    e.preventDefault();
    if (!active || !reply.trim() || sending) return;
    setSending(true);
    try {
      const ok =
        active.app === "Device Chat"
          ? await ctx.run("send_chat_note", { peer: active.fromName, text: reply.trim() }, `Sent to ${active.fromName}`)
          : await ctx.run(
              "reply_notif",
              { peer: active.fromNodeId, key: active.latestKey, text: reply.trim() },
              `Replied to ${active.sender} via ${active.app}`,
            );
      if (ok) {
        setReply("");
        await list.reload();
        await deviceChats.reload();
      }
    } finally {
      setSending(false);
    }
  };

  return (
    <>
      <PageHead
        title="Messages"
        sub="Grouped chat conversations from phone notifications (WhatsApp, Telegram, Facebook, Discord, etc.)"
      >
        <Btn icon="refresh" onClick={list.reload}>
          Refresh
        </Btn>
      </PageHead>

      <div className="msg-layout">
        <aside className="msg-list">
          <div className="between">
            <h3>Conversations</h3>
            <span className="mono sub">{conversations.length}</span>
          </div>
          <input
            className="field"
            placeholder="Search conversations..."
            value={search}
            onChange={(e) => setSearch(e.target.value)}
          />
          <div className="chips">
            {apps.map((app) => (
              <button
                key={app}
                type="button"
                className={`chip ${appFilter === app ? "active" : ""}`}
                onClick={() => setAppFilter(app)}
              >
                {app}
              </button>
            ))}
          </div>

          {list.loading && list.data === null ? (
            <SkeletonRows count={4} />
          ) : conversations.length === 0 ? (
            <div className="empty">
              No chat messages yet. Enable WhatsApp or other chat apps in Koyuki Mobile → More → Notification Mirror.
            </div>
          ) : (
            <div className="stack" style={{ gap: 4, overflowY: "auto" }}>
              {conversations.map((c) => (
                <button
                  key={c.id}
                  type="button"
                  className={`msg-thread-item ${active?.id === c.id ? "active" : ""}`}
                  onClick={() => setSelectedId(c.id)}
                >
                  <div className="msg-avatar">{c.sender.slice(0, 1).toUpperCase()}</div>
                  <div className="stack truncate" style={{ flex: 1, gap: 2 }}>
                    <div className="between">
                      <span className="truncate" style={{ fontWeight: 600 }}>
                        {c.sender}
                      </span>
                      <span className="sub" style={{ fontSize: 11 }}>
                        {new Date(c.latestTs).toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" })}
                      </span>
                    </div>
                    <div className="row tight">
                      <span className="badge soft" style={{ fontSize: 10, padding: "1px 6px" }}>
                        {c.app}
                      </span>
                      <span className="sub truncate">{c.latestBody}</span>
                    </div>
                  </div>
                </button>
              ))}
            </div>
          )}
        </aside>

        <section className="msg-pane">
          {!active ? (
            <div className="empty" style={{ margin: "auto" }}>
              <Icon name="chat" size={32} className="accent" />
              <p style={{ marginTop: 8 }}>Select a conversation to read and reply.</p>
            </div>
          ) : (
            <>
              <div className="between" style={{ paddingBottom: 10, borderBottom: "1px solid var(--line)" }}>
                <div className="row">
                  <div className="msg-avatar">{active.sender.slice(0, 1).toUpperCase()}</div>
                  <div>
                    <h3>{active.sender}</h3>
                    <span className="sub">{`${active.app} · ${active.fromName}`}</span>
                  </div>
                </div>
                <span className={`badge ${activeOnline ? "t-ok" : "sub"}`}>
                  {activeOnline ? "Phone online" : "Phone offline"}
                </span>
              </div>

              <div className="msg-bubbles">
                {active.messages.length === 0 ? (
                  <div className="empty">No messages yet. Type below to send a note directly to this device.</div>
                ) : (
                  active.messages.map((m) => (
                    <div
                      key={`${m.key}-${m.ts_ms}`}
                      className="msg-bubble"
                      style={
                        m.from_name === "You"
                          ? { alignSelf: "flex-end", background: "var(--secondary-box)", borderColor: "var(--primary)" }
                          : undefined
                      }
                    >
                      <div>{m.body || m.title}</div>
                      <div className="sub" style={{ fontSize: 11, marginTop: 4 }}>
                        {`${m.from_name === "You" ? "You · " : ""}${formatTime(m.ts_ms)}`}
                      </div>
                    </div>
                  ))
                )}
              </div>

              <form className="row nowrap" onSubmit={sendReply} style={{ paddingTop: 8, borderTop: "1px solid var(--line)" }}>
                <input
                  className="field"
                  placeholder={
                    !active.canReply
                      ? `${active.app} notification does not expose inline reply`
                      : activeOnline
                        ? `Reply to ${active.sender} via ${active.app}...`
                        : `${active.fromName} is offline`
                  }
                  disabled={!active.canReply || !activeOnline || sending}
                  value={reply}
                  onChange={(e) => setReply(e.target.value)}
                />
                <Btn
                  type="submit"
                  look="primary"
                  disabled={!active.canReply || !activeOnline || sending || !reply.trim()}
                >
                  Send
                </Btn>
              </form>
            </>
          )}
        </section>
      </div>
    </>
  );
}
