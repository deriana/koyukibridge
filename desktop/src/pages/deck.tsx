// Control Deck editor on PC (NectarLink-inspired layout in Koyuki Twilight) synced live to connected phones.
import { useEffect, useState } from "react";
import type { FormEvent } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { IconName } from "../icons";
import type { Ctx, DeckPage, DeckTile, NowPlaying } from "../types";
import { Btn, Icon, PageHead, SkeletonRows } from "../ui";

const TILE_ICON_MAP: Record<string, IconName> = {
  play_pause: "play_pause",
  skip_previous: "skip_previous",
  skip_next: "skip_next",
  volume_down: "volume_down",
  volume_up: "volume_up",
  volume_off: "volume_off",
  screenshot_monitor: "screenshot_monitor",
  apps: "apps",
  photo_camera: "photo_camera",
  lock: "lock",
  bolt: "bolt",
  public: "public",
  terminal: "terminal",
};

function iconForTile(tile: DeckTile): IconName {
  if (tile.icon && TILE_ICON_MAP[tile.icon]) return TILE_ICON_MAP[tile.icon];
  if (tile.kind === "media") return "play_pause";
  if (tile.kind === "lock") return "lock";
  if (tile.kind === "url") return "public";
  if (tile.kind === "app") return "apps";
  return "bolt";
}

export function Deck({ ctx }: { ctx: Ctx }) {
  const [pages, setPages] = useState<DeckPage[] | null>(null);
  const [pageIdx, setPageIdx] = useState(0);
  const [localMedia, setLocalMedia] = useState<NowPlaying | null>(null);
  const [editing, setEditing] = useState<DeckTile | null>(null);
  const [adding, setAdding] = useState(false);

  const [label, setLabel] = useState("");
  const [sub, setSub] = useState("");
  const [kind, setKind] = useState<DeckTile["kind"]>("combo");
  const [value, setValue] = useState("");

  useEffect(() => {
    invoke<string>("get_deck_pages")
      .then((raw) => setPages(JSON.parse(raw) as DeckPage[]))
      .catch(() => setPages([]));
    const poll = () => {
      invoke<NowPlaying>("get_local_now_playing").then(setLocalMedia, () => {});
    };
    poll();
    const t = window.setInterval(poll, 4000);
    return () => window.clearInterval(t);
  }, []);

  const persist = async (next: DeckPage[], msg: string) => {
    setPages(next);
    const peerArg = ctx.isPhone && ctx.online ? ctx.name : null;
    await ctx.run("save_deck_pages", { pagesJson: JSON.stringify(next), peer: peerArg }, msg);
  };

  const resetDefaults = async () => {
    try {
      const peerArg = ctx.isPhone && ctx.online ? ctx.name : null;
      const raw = await invoke<string>("default_deck_pages");
      setPageIdx(0);
      await persist(
        JSON.parse(raw) as DeckPage[],
        peerArg ? `Reset Deck & synced to ${peerArg}` : "Reset Control Deck to defaults",
      );
    } catch (err) {
      ctx.notify("err", String(err));
    }
  };

  const addPage = async () => {
    if (!pages) return;
    const next = [...pages, { id: `p-${Date.now()}`, name: `Page ${pages.length + 1}`, tiles: [] }];
    setPageIdx(next.length - 1);
    await persist(next, "Added Deck page");
  };

  const startEdit = (tile: DeckTile) => {
    setEditing(tile);
    setAdding(false);
    setLabel(tile.label);
    setSub(tile.sub ?? "");
    setKind(tile.kind);
    setValue(tile.value);
  };

  const startAdd = () => {
    setEditing(null);
    setAdding(true);
    setLabel("");
    setSub("");
    setKind("combo");
    setValue("");
  };

  const saveTile = async (e: FormEvent) => {
    e.preventDefault();
    if (!pages || !pages[pageIdx]) return;
    const cleanLabel = label.trim() || value.trim() || kind;
    const nextTile: DeckTile = {
      id: editing?.id ?? `t-${Date.now()}`,
      label: cleanLabel,
      sub: sub.trim() || value.trim(),
      kind,
      value: value.trim(),
      icon: editing?.icon,
    };
    const nextPages = pages.map((p, idx) => {
      if (idx !== pageIdx) return p;
      const tiles = editing
        ? p.tiles.map((t) => (t.id === editing.id ? nextTile : t))
        : [...p.tiles, nextTile];
      return { ...p, tiles };
    });
    setAdding(false);
    setEditing(null);
    await persist(
      nextPages,
      ctx.isPhone && ctx.online ? `Saved tile & synced to ${ctx.name}` : "Saved Deck tile",
    );
  };

  const deleteTile = async () => {
    if (!pages || !editing) return;
    const nextPages = pages.map((p, idx) =>
      idx === pageIdx ? { ...p, tiles: p.tiles.filter((t) => t.id !== editing.id) } : p,
    );
    setEditing(null);
    await persist(nextPages, "Deleted Deck tile");
  };

  const currentPage = pages?.[pageIdx] ?? null;

  return (
    <>
      <PageHead
        title="Control Deck"
        sub={
          ctx.isPhone && ctx.online
            ? `The shortcut buttons on ${ctx.name} · changes sync automatically`
            : "The shortcut buttons in the phone's Remote tab"
        }
      >
        <Btn icon="restart_alt" onClick={resetDefaults}>
          Reset defaults
        </Btn>
        <Btn icon="add" look="primary" onClick={startAdd}>
          Add tile
        </Btn>
      </PageHead>

      <section className="card">
        <div className="row" style={{ gap: 18 }}>
          <div className="row tight">
            <Icon name="music_note" size={16} className="accent" />
            <span className="sub">
              {localMedia?.active
                ? `${localMedia.playing ? "Playing" : "Paused"}: ${localMedia.title}${localMedia.artist ? ` — ${localMedia.artist}` : ""}`
                : "Media idle"}
            </span>
          </div>
          {ctx.isPhone && (
            <span className={`badge ${ctx.online ? "t-ok" : "sub"}`}>
              {ctx.online ? `Synced with ${ctx.name}` : `${ctx.name} offline`}
            </span>
          )}
        </div>
      </section>

      {pages === null ? (
        <section className="card">
          <SkeletonRows count={3} />
        </section>
      ) : (
        <>
          <div className="row">
            <div className="chips">
              {pages.map((p, idx) => (
                <button
                  key={p.id}
                  type="button"
                  className={`chip ${idx === pageIdx ? "active" : ""}`}
                  onClick={() => setPageIdx(idx)}
                >
                  {`${p.name} (${p.tiles.length})`}
                </button>
              ))}
            </div>
            <Btn icon="add" look="sm" onClick={addPage}>
              New page
            </Btn>
          </div>

          {(adding || editing) && (
            <form className="card marked" onSubmit={saveTile}>
              <h3>{editing ? `Edit "${editing.label}"` : "Add Deck tile"}</h3>
              <div className="cols even">
                <input
                  className="field"
                  placeholder="Tile label (e.g. Mute mic)"
                  value={label}
                  onChange={(e) => setLabel(e.target.value)}
                />
                <input
                  className="field"
                  placeholder="Subtitle (e.g. Win + Shift + S)"
                  value={sub}
                  onChange={(e) => setSub(e.target.value)}
                />
              </div>
              <div className="cols even">
                <select
                  className="field"
                  value={kind}
                  onChange={(e) => {
                    setKind(e.target.value as DeckTile["kind"]);
                    setValue("");
                  }}
                >
                  <option value="combo">Press keys</option>
                  <option value="media">Music and volume</option>
                  <option value="app">Open an app</option>
                  <option value="url">Open a link</option>
                  <option value="lock">Lock the PC</option>
                </select>
                {kind === "media" && (
                  <select className="field" aria-label="Media action" value={value} onChange={(e) => setValue(e.target.value)}>
                    <option value="">Choose what it does</option>
                    <option value="play_pause">Play or pause</option>
                    <option value="next">Next</option>
                    <option value="prev">Previous</option>
                    <option value="stop">Stop</option>
                    <option value="vol_up">Volume up</option>
                    <option value="vol_down">Volume down</option>
                    <option value="mute">Mute</option>
                  </select>
                )}
                {kind !== "lock" && kind !== "media" && (
                  <input
                    className="field mono"
                    placeholder={
                      kind === "combo"
                        ? "super+shift+s"
                        : kind === "url"
                          ? "https://..."
                          : "App name, e.g. terminal"
                    }
                    value={value}
                    onChange={(e) => setValue(e.target.value)}
                  />
                )}
              </div>
              <div className="row">
                <Btn type="submit" look="primary" disabled={kind !== "lock" && !value.trim()}>
                  Save tile
                </Btn>
                {editing && (
                  <Btn look="danger" onClick={deleteTile}>
                    Delete
                  </Btn>
                )}
                <Btn
                  onClick={() => {
                    setAdding(false);
                    setEditing(null);
                  }}
                >
                  Cancel
                </Btn>
              </div>
            </form>
          )}

          <div className="deck-grid">
            {currentPage?.tiles.map((tile) => (
              <button
                key={tile.id}
                type="button"
                className="deck-tile"
                onClick={() => startEdit(tile)}
              >
                <div className="between" style={{ width: "100%" }}>
                  <Icon name={iconForTile(tile)} size={20} className="accent" />
                  <Icon name="edit" size={14} className="sub" />
                </div>
                <div className="stack" style={{ gap: 2 }}>
                  <span style={{ fontWeight: 600 }}>{tile.label}</span>
                  <span className="sub">{tile.sub || tile.value || tile.kind}</span>
                </div>
              </button>
            ))}
            <button type="button" className="deck-tile add-tile" onClick={startAdd}>
              <Icon name="add" size={24} />
              <span>Add tile</span>
            </button>
          </div>
        </>
      )}
    </>
  );
}
