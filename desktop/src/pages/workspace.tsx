// Pages for working with a peer's content: files, clipboard, screen and photos.
import { useEffect, useRef, useState } from "react";
import type { FormEvent } from "react";
import { invoke } from "@tauri-apps/api/core";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { confirm, save } from "@tauri-apps/plugin-dialog";
import type { ClipHistoryEntry, Ctx, FsEntry, PhotoEntry } from "../types";
import { Btn, Icon, Offline, PageHead, Status, Toggle, formatBytes, formatTime, osName, peerLine, useLoad } from "../ui";

/** mkdir, rename and delete are sent without an answer, so give the peer a moment before listing again. */
const settle = () => new Promise((resolve) => setTimeout(resolve, 400));

export function Files({ ctx }: { ctx: Ctx }) {
  const { name: peer, online, run } = ctx;
  const [path, setPath] = useState("");
  const [folder, setFolder] = useState("");
  const [renaming, setRenaming] = useState<{ from: string; to: string } | null>(null);
  const [over, setOver] = useState(false);
  const list = useLoad(online, () => invoke<FsEntry[]>("list_fs", { peer, path: path || null }), [peer, path]);
  const parts = path.split("/").filter(Boolean);
  const inside = (file: string) => [...parts, file].join("/");

  const sendFiles = useRef(ctx.sendFiles);
  sendFiles.current = ctx.sendFiles;
  useEffect(() => {
    if (!online) return;
    const stop = getCurrentWebview().onDragDropEvent(({ payload }) => {
      setOver(payload.type === "enter" || payload.type === "over");
      if (payload.type === "drop") void sendFiles.current(payload.paths);
    });
    return () => void stop.then((off) => off());
  }, [online]);

  const change = async (command: string, args: Record<string, unknown>, done: string) => {
    if (await run(command, { peer, ...args }, done)) {
      await settle();
      await list.reload();
    }
  };
  const createFolder = (e: FormEvent) => {
    e.preventDefault();
    const name = folder.trim();
    if (!name) return;
    setFolder("");
    void change("fs_mkdir", { path: inside(name) }, `Creating ${name} on ${peer}`);
  };
  const rename = (e: FormEvent) => {
    e.preventDefault();
    if (!renaming) return;
    const { from, to } = { ...renaming, to: renaming.to.trim() };
    setRenaming(null);
    if (!to || to === from) return;
    if (/[\\/]/.test(to)) return ctx.notify("err", "A name cannot contain slashes");
    if (list.data?.some((entry) => entry.name === to)) return ctx.notify("err", `${to} already exists in this folder`);
    void change("fs_rename", { from: inside(from), to: inside(to) }, `Renaming ${from} to ${to}`);
  };
  const remove = async (entry: FsEntry) => {
    const what = entry.is_dir ? `the folder "${entry.name}" and everything in it` : `"${entry.name}"`;
    const ok = await confirm(`Delete ${what} from ${peer}? This cannot be undone.`, { title: "Delete from peer", kind: "warning", okLabel: "Delete" });
    if (ok) await change("fs_rm", { path: inside(entry.name) }, `Deleting ${entry.name} on ${peer}`);
  };
  const pull = async (entry: FsEntry) => {
    const outPath = await save({ defaultPath: entry.name });
    if (!outPath) return;
    const job = () => invoke<number>("pull_fs", { peer, remotePath: inside(entry.name), outPath });
    if (await ctx.track(entry.name, "down", job)) ctx.notify("ok", `Pulled ${entry.name}`);
  };

  return (
    <>
      <PageHead title="Files & Drop" sub={`Home directory only · ${peerLine(ctx)}`}>
        <Btn icon="arrow_upward" disabled={!online || !parts.length} onClick={() => setPath(parts.slice(0, -1).join("/"))}>
          Up
        </Btn>
        <Btn icon="refresh" disabled={!online || list.loading} onClick={list.reload}>
          Refresh
        </Btn>
        <Btn icon="upload_file" look="primary" disabled={!online} onClick={ctx.pickAndSend}>
          Drop file
        </Btn>
      </PageHead>

      {!online ? (
        <Offline ctx={ctx} />
      ) : (
        <>
          <section className="card" style={{ padding: 12 }}>
            <div className="between" style={{ flexWrap: "wrap" }}>
              <nav aria-label="Folder path" className="row tight">
                {["~", ...parts].map((part, i) => (
                  <span className="row tight" key={i}>
                    {i > 0 && <span className="sub">/</span>}
                    <button
                      type="button"
                      className={`crumb mono ${i === parts.length ? "here" : ""}`}
                      aria-current={i === parts.length ? "location" : undefined}
                      onClick={() => setPath(parts.slice(0, i).join("/"))}
                    >
                      {part}
                    </button>
                  </span>
                ))}
              </nav>
              <form className="row nowrap" onSubmit={createFolder}>
                <input
                  className="field sm"
                  aria-label="New folder name"
                  placeholder="New folder name"
                  value={folder}
                  onChange={(e) => setFolder(e.target.value)}
                />
                <Btn type="submit" look="md" disabled={!folder.trim()}>
                  Create
                </Btn>
              </form>
            </div>
          </section>

          <div className="cols side">
            <section className="card flush">
              {list.data?.length ? (
                <table className="table">
                  <thead>
                    <tr>
                      <th>Name</th>
                      <th>Size</th>
                      <th className="when">Modified</th>
                      <th className="end">Actions</th>
                    </tr>
                  </thead>
                  <tbody>
                    {list.data.map((entry) => (
                      <tr key={entry.name}>
                        <td className="name">
                          {renaming?.from === entry.name ? (
                            <form onSubmit={rename}>
                              <input
                                className="field sm mono"
                                aria-label={`New name for ${entry.name}`}
                                autoFocus
                                value={renaming.to}
                                onChange={(e) => setRenaming({ from: entry.name, to: e.target.value })}
                                onKeyDown={(e) => e.key === "Escape" && setRenaming(null)}
                                onBlur={() => setRenaming(null)}
                              />
                            </form>
                          ) : entry.is_dir ? (
                            <button type="button" className="file" title={entry.name} onClick={() => setPath(inside(entry.name))}>
                              <Icon name="folder" className="accent" />
                              <span className="mono truncate">{entry.name}/</span>
                            </button>
                          ) : (
                            <div className="file" title={entry.name}>
                              <Icon name="description" className="sub" />
                              <span className="mono truncate">{entry.name}</span>
                            </div>
                          )}
                        </td>
                        <td className="mono sub nowrap">{entry.is_dir ? "dir" : formatBytes(entry.size)}</td>
                        <td className="when sub nowrap">{formatTime(entry.modified_unix * 1000)}</td>
                        <td className="end">
                          <div className="row tight nowrap">
                            {!entry.is_dir && (
                              <Btn look="sm link" onClick={() => pull(entry)}>
                                Pull
                              </Btn>
                            )}
                            <Btn look="sm" onClick={() => setRenaming({ from: entry.name, to: entry.name })}>
                              Rename
                            </Btn>
                            <Btn look="sm danger" onClick={() => remove(entry)}>
                              Delete
                            </Btn>
                          </div>
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              ) : (
                <Status load={list} what="this folder" empty="This folder is empty." />
              )}
            </section>

            <section className="card">
              <h2>Koyuki Drop</h2>
              <button type="button" className={`dropzone ${over ? "over" : ""}`} onClick={ctx.pickAndSend}>
                <Icon name="cloud_upload" size={24} className="accent" />
                <span>{over ? `Drop to send to ${peer}` : "Drop files or folders here"}</span>
                <span className="sub">Saved in the peer's drop folder. Interrupted files resume when sent again.</span>
              </button>
              <span className="sub">Transfers in this session</span>
              {ctx.transfers.length === 0 && <div className="empty">Nothing sent or pulled yet.</div>}
              {ctx.transfers.map((t) => (
                <div className="tile" key={t.id}>
                  <div className="between">
                    <div className="file">
                      <Icon
                        name={t.state === "failed" ? "error" : t.direction === "up" ? "arrow_upward" : "arrow_downward"}
                        size={16}
                        className={t.state === "failed" ? "t-err" : t.state === "done" ? "t-ok" : "t-info"}
                      />
                      <span className="mono truncate" title={t.name}>
                        {t.name}
                      </span>
                    </div>
                    <span className={`sub nowrap ${t.state === "failed" ? "t-err" : t.state === "done" ? "t-ok" : "t-info"}`}>
                      {t.state === "failed" ? "Failed" : t.state === "done" ? "Completed" : t.direction === "up" ? "Sending..." : "Pulling..."}
                    </span>
                  </div>
                  {t.detail && <span className="sub">{t.detail}</span>}
                </div>
              ))}
            </section>
          </div>
        </>
      )}
    </>
  );
}

export function Clipboard({ ctx }: { ctx: Ctx }) {
  const { settings, saveSetting, run } = ctx;
  const history = useLoad(true, () => invoke<ClipHistoryEntry[]>("get_clip_history", { limit: 50 }), []);

  const copy = (text: string) =>
    navigator.clipboard.writeText(text).then(
      () => ctx.notify("ok", "Copied to clipboard"),
      (err) => ctx.notify("err", `Copy failed: ${err}`),
    );
  const change = async (command: string, args: Record<string, unknown>, done: string) => {
    if (await run(command, args, done)) await history.reload();
  };
  const clear = async () => {
    const ok = await confirm("Delete every clipboard entry that is not pinned?", { title: "Clear clipboard history", kind: "warning", okLabel: "Clear" });
    if (ok) await change("clear_clip", { all: false }, "Cleared unpinned entries");
  };

  return (
    <>
      <PageHead title="Clipboard & OTP" sub="Recent entries in history.json on this device · 50 at most, pinned ones stay on top">
        <Btn icon="refresh" onClick={history.reload}>
          Refresh
        </Btn>
        <Btn icon="delete_sweep" look="danger" disabled={!history.data?.some((e) => !e.pinned)} onClick={clear}>
          Clear unpinned
        </Btn>
      </PageHead>

      {settings && (
        <section className="card switches">
          {(
            [
              ["enable_clipboard", "Clipboard sync", "Text across online peers"],
              ["enable_clipboard_images", "Clipboard images", "PNG up to 2 MiB"],
              ["auto_otp", "Auto-OTP", "Copies 4-8 digit codes"],
            ] as const
          ).map(([key, label, text]) => (
            <div className="between" key={key}>
              <div>
                <h3>{label}</h3>
                <p className="sub">{text}</p>
              </div>
              <Toggle on={settings[key]} label={label} onChange={(on) => saveSetting(key, String(on))} />
            </div>
          ))}
        </section>
      )}

      {!history.data?.length && (
        <section className="card">
          <Status load={history} what="clipboard history" empty="Nothing here yet. Copy some text, or receive a code from a peer." />
        </section>
      )}
      {history.data?.map((entry) => {
        const id = { tsMs: entry.ts_ms, text: entry.text };
        return (
          <article className={`card ${entry.is_otp ? "marked" : ""}`} key={`${entry.ts_ms}-${entry.text.slice(0, 40)}`}>
            <div className="between" style={{ flexWrap: "wrap" }}>
              <div className="row">
                {entry.is_otp && <span className="badge outline">OTP DETECTED</span>}
                {entry.pinned && <span className="badge soft">PINNED</span>}
                <span className="sub">{`${entry.source} · ${formatTime(entry.ts_ms)}`}</span>
              </div>
              <div className="row tight">
                <Btn look={entry.is_otp ? "md primary" : "md"} onClick={() => copy(entry.text)}>
                  Copy
                </Btn>
                <Btn
                  look={entry.pinned ? "md link" : "md"}
                  onClick={() => change("pin_clip", { ...id, pinned: !entry.pinned }, entry.pinned ? "Unpinned" : "Pinned")}
                >
                  {entry.pinned ? "Unpin" : "Pin"}
                </Btn>
                <Btn look="md danger" onClick={() => change("rm_clip", id, "Deleted entry")}>
                  Delete
                </Btn>
              </div>
            </div>
            {/* A code from a peer is stored bare, a message copied here keeps its full text. */}
            {entry.is_otp && entry.text.length <= 12 ? <div className="clip otp">{entry.text}</div> : <pre className="clip mono">{entry.text}</pre>}
          </article>
        );
      })}
    </>
  );
}

const PHOTO_PAGE = 60;
const photoKey = (p: PhotoEntry) => `${p.id ?? ""}/${p.name}/${p.modified_unix}`;

// A phone makes previews one by one, so ask for a few at a time.
let freeSlots = 4;
const waiting: (() => void)[] = [];
async function withSlot<T>(job: () => Promise<T>): Promise<T> {
  if (freeSlots > 0) freeSlots--;
  else await new Promise<void>((resolve) => waiting.push(resolve));
  try {
    return await job();
  } finally {
    const next = waiting.shift();
    if (next) next();
    else freeSlots++;
  }
}

/** One photo in the gallery. Its preview loads once it is scrolled into view. */
function PhotoTile({ peer, photo, onPull }: { peer: string; photo: PhotoEntry; onPull: () => void }) {
  const tile = useRef<HTMLButtonElement>(null);
  const [src, setSrc] = useState("");
  const [failed, setFailed] = useState(false);
  const { name, id } = photo;
  useEffect(() => {
    let alive = true;
    const observer = new IntersectionObserver(([entry]) => {
      if (!entry.isIntersecting) return;
      observer.disconnect();
      void withSlot(async () => {
        if (alive) setSrc(await invoke<string>("photo_thumb", { peer, name, id }));
      }).catch(() => setFailed(true));
    });
    observer.observe(tile.current!);
    return () => {
      alive = false;
      observer.disconnect();
    };
  }, [peer, name, id]);

  return (
    <button ref={tile} type="button" className="photo" title={`Save ${name} to this device`} onClick={onPull}>
      <span className="photo-box">
        {src ? <img src={src} alt="" /> : failed ? <span className="sub">No preview</span> : null}
      </span>
      <span className="mono truncate">{name}</span>
      <span className="sub truncate">{`${formatTime(photo.modified_unix * 1000)} · ${formatBytes(photo.size)}`}</span>
    </button>
  );
}

export function Screen({ ctx }: { ctx: Ctx }) {
  const { name: peer, online, settings } = ctx;
  const [capturing, setCapturing] = useState(false);
  const [size, setSize] = useState("");
  const [older, setOlder] = useState<PhotoEntry[]>([]);
  const [atEnd, setAtEnd] = useState(false);
  const [loadingOlder, setLoadingOlder] = useState(false);
  const photos = useLoad(
    online,
    async () => {
      const page = await invoke<PhotoEntry[]>("list_photos", { peer, limit: PHOTO_PAGE, offset: 0 });
      setOlder([]);
      setAtEnd(page.length < PHOTO_PAGE);
      return page;
    },
    [peer],
  );
  const shown = [...(photos.data ?? []), ...older];
  // The phone app has no screen capture.
  const isPhone = ctx.peer !== null && osName(ctx.peer.record.os) === "android";
  const shot = ctx.shot?.peer === peer ? ctx.shot : null;

  const capture = async () => {
    setCapturing(true);
    try {
      ctx.setShot({ peer, url: await invoke<string>("take_screenshot", { peer }), at: Date.now() });
    } catch (err) {
      ctx.notify("err", `Screenshot failed: ${err}`);
    } finally {
      setCapturing(false);
    }
  };
  const pull = async (photo: PhotoEntry) => {
    const outPath = await save({ defaultPath: photo.name });
    if (!outPath) return;
    const job = () => invoke<number>("pull_photo", { peer, name: photo.name, id: photo.id, outPath });
    if (await ctx.track(photo.name, "down", job)) ctx.notify("ok", `Pulled ${photo.name}`);
  };
  const loadOlder = async () => {
    setLoadingOlder(true);
    try {
      const page = await invoke<PhotoEntry[]>("list_photos", { peer, limit: PHOTO_PAGE, offset: shown.length });
      // A photo taken since the last page moves the others down, so some can come twice.
      const known = new Set(shown.map(photoKey));
      const fresh = page.filter((p) => !known.has(photoKey(p)));
      setOlder([...older, ...fresh]);
      setAtEnd(page.length < PHOTO_PAGE || fresh.length === 0);
    } catch (err) {
      ctx.notify("err", `Could not load older photos: ${err}`);
    } finally {
      setLoadingOlder(false);
    }
  };

  return (
    <>
      <PageHead title="Screen & Photos" sub={`${isPhone ? "Photos on the phone" : "Live screenshots and backed-up photos"} · ${peerLine(ctx)}`}>
        <Btn icon="refresh" disabled={!online || photos.loading} onClick={photos.reload}>
          Refresh photos
        </Btn>
        {!isPhone && (
          <Btn icon="photo_camera" look="primary" disabled={!online || capturing} onClick={capture}>
            {capturing ? "Capturing..." : "Capture screenshot"}
          </Btn>
        )}
      </PageHead>

      {!online ? (
        <Offline ctx={ctx} />
      ) : (
        <>
          {!isPhone && (
            <section className="card">
              <div className="between">
                <h2>Remote screen</h2>
                {shot && <span className="sub">{[`Captured ${formatTime(shot.at)}`, size].filter(Boolean).join(" · ")}</span>}
              </div>
              <div className="shot">
                {shot ? (
                  <img
                    src={shot.url}
                    alt={`Screen of ${peer}`}
                    onLoad={(e) => setSize(`${e.currentTarget.naturalWidth}x${e.currentTarget.naturalHeight}`)}
                  />
                ) : (
                  <span className="sub">Capture a screenshot to see the peer's screen.</span>
                )}
              </div>
            </section>
          )}

          <div className="cols side">
            <section className="card flush">
              <div className="between">
                <h2>Photos & backups</h2>
                <span className="sub">{isPhone ? "All photos on the phone" : "Pictures and the backup folder"}</span>
              </div>
              {shown.length ? (
                <div className="photos">
                  {shown.map((photo) => (
                    <PhotoTile key={photoKey(photo)} peer={peer} photo={photo} onPull={() => pull(photo)} />
                  ))}
                  {!atEnd && (
                    <Btn look="block" disabled={loadingOlder} onClick={loadOlder}>
                      {loadingOlder ? "Loading..." : "Load older photos"}
                    </Btn>
                  )}
                </div>
              ) : (
                <Status load={photos} what="photos" empty={isPhone ? `No photos on ${peer}.` : `No photos in Pictures or the backup folder on ${peer}.`} />
              )}
            </section>

            {settings && (
              <section className="card">
                <div className="between">
                  <h2>LAN auto-backup</h2>
                  <span className={`badge ${settings.auto_backup_lan ? "t-ok" : "sub"}`}>{settings.auto_backup_lan ? "ENABLED" : "DISABLED"}</span>
                </div>
                <div className="between">
                  <span className="sub">Target peer</span>
                  <span className="mono truncate">{settings.auto_backup_peer ?? "not set"}</span>
                </div>
                <p className="sub">Sends new images from this device's Pictures folder while the target peer is on the same LAN.</p>
                <Btn icon="settings" onClick={() => ctx.go("settings")}>
                  Backup settings
                </Btn>
              </section>
            )}
          </div>
        </>
      )}
    </>
  );
}
