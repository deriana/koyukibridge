// Phone notifications mirrored to this desktop, with inline quick-reply and synced dismiss.
import { useEffect, useState } from "react";
import type { FormEvent } from "react";
import { invoke } from "@tauri-apps/api/core";
import { confirm } from "@tauri-apps/plugin-dialog";
import type { Ctx, MirroredNotif } from "../types";
import { Btn, PageHead, Status, formatTime, useLoad } from "../ui";

function NotifCard({
  ctx,
  item,
  peerOnline,
  onChanged,
}: {
  ctx: Ctx;
  item: MirroredNotif;
  peerOnline: boolean;
  onChanged: () => Promise<void>;
}) {
  const [reply, setReply] = useState("");
  const [busy, setBusy] = useState(false);

  const sendReply = async (e: FormEvent) => {
    e.preventDefault();
    const text = reply.trim();
    if (!text || busy) return;
    setBusy(true);
    try {
      const ok = await ctx.run(
        "reply_notif",
        { peer: item.from_node_id, key: item.key, text },
        `Replied to ${item.app}`,
      );
      if (ok) setReply("");
    } finally {
      setBusy(false);
    }
  };

  const dismiss = async () => {
    if (busy) return;
    setBusy(true);
    try {
      if (peerOnline) {
        await ctx.run(
          "dismiss_notif",
          { peer: item.from_node_id, key: item.key },
          `Dismissed ${item.app} notification`,
        );
      } else {
        await ctx.run(
          "remove_local_notif",
          { fromNodeId: item.from_node_id, key: item.key },
          `Removed ${item.app} notification`,
        );
      }
      await onChanged();
    } finally {
      setBusy(false);
    }
  };

  return (
    <article className="card">
      <div className="between" style={{ flexWrap: "wrap" }}>
        <div className="row">
          <span className="badge soft">{item.app}</span>
          <span className="sub">{`${item.from_name} · ${formatTime(item.ts_ms)}`}</span>
        </div>
        <Btn look="md danger" disabled={busy} onClick={dismiss}>
          Dismiss
        </Btn>
      </div>
      {item.title && <h3>{item.title}</h3>}
      {item.body && <p style={{ whiteSpace: "pre-wrap", overflowWrap: "anywhere" }}>{item.body}</p>}
      {item.can_reply && (
        <form className="row nowrap" onSubmit={sendReply}>
          <input
            className="field"
            aria-label={`Reply to ${item.app}`}
            placeholder={peerOnline ? `Reply via ${item.app}...` : `${item.from_name} is offline`}
            disabled={!peerOnline || busy}
            value={reply}
            onChange={(e) => setReply(e.target.value)}
          />
          <Btn type="submit" look="primary" disabled={!peerOnline || busy || !reply.trim()}>
            Reply
          </Btn>
        </form>
      )}
    </article>
  );
}

export function Notifications({ ctx }: { ctx: Ctx }) {
  const list = useLoad(true, () => invoke<MirroredNotif[]>("list_notifs", { limit: 50 }), []);

  useEffect(() => {
    const timer = window.setInterval(() => void list.reload(), 3000);
    return () => window.clearInterval(timer);
  }, [list.reload]);

  const clearAll = async () => {
    const ok = await confirm("Clear every mirrored notification from this PC?", {
      title: "Clear notifications",
      kind: "warning",
      okLabel: "Clear all",
    });
    if (ok && (await ctx.run("clear_notifs", {}, "Cleared mirrored notifications"))) {
      await list.reload();
    }
  };

  const onlineIds = new Set(
    ctx.peers.filter((p) => p.presence.state === "online").map((p) => p.record.node_id),
  );

  return (
    <>
      <PageHead
        title="Notifications"
        sub="Mirrored from paired phones (last 50 in bridge-notifs.json) · reply or dismiss directly"
      >
        <Btn icon="refresh" onClick={list.reload}>
          Refresh
        </Btn>
        <Btn icon="delete_sweep" look="danger" disabled={!list.data?.length} onClick={clearAll}>
          Clear all
        </Btn>
      </PageHead>

      {!list.data?.length && (
        <section className="card">
          <Status
            load={list}
            what="notifications"
            empty="No notifications yet. Enable Mirror Notif in the Koyuki Mobile More tab and choose which apps to forward."
          />
        </section>
      )}

      {list.data?.map((item) => (
        <NotifCard
          // Without the time: a newer message in the same chat must keep the reply being typed.
          key={`${item.from_node_id}:${item.key}`}
          ctx={ctx}
          item={item}
          peerOnline={onlineIds.has(item.from_node_id)}
          onChanged={list.reload}
        />
      ))}
    </>
  );
}
