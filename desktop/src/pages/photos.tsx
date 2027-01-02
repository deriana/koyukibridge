// Dedicated Photos page with folder/album tabs and an in-app Lightbox viewer (preview, save, next/prev).
import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { save } from "@tauri-apps/plugin-dialog";
import type { Ctx, PhotoAlbum, PhotoEntry } from "../types";
import { Btn, Icon, Offline, PageHead, Skeleton, Status, formatBytes, formatTime, peerLine, useLoad } from "../ui";

const PHOTO_PAGE = 60;
const photoKey = (p: PhotoEntry) => `${p.id ?? ""}/${p.name}/${p.modified_unix}`;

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

function PhotoTile({
  peer,
  photo,
  onOpen,
}: {
  peer: string;
  photo: PhotoEntry;
  onOpen: (thumbUrl: string) => void;
}) {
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
      }).catch(() => {
        if (alive) setFailed(true);
      });
    });
    observer.observe(tile.current!);
    return () => {
      alive = false;
      observer.disconnect();
    };
  }, [peer, name, id]);

  return (
    <button ref={tile} type="button" className="photo" title={`Preview ${name}`} onClick={() => onOpen(src)}>
      <span className="photo-box">
        {src ? (
          <img src={src} alt="" />
        ) : failed ? (
          <span className="sub">No preview</span>
        ) : (
          <Skeleton width="100%" height="100%" radius={0} />
        )}
      </span>
      <span className="mono truncate">{name}</span>
      <span className="sub truncate">{`${formatTime(photo.modified_unix * 1000)} · ${formatBytes(photo.size)}`}</span>
    </button>
  );
}

function PhotoLightbox({
  ctx,
  photos,
  index,
  initialThumb,
  onIndexChange,
  onClose,
}: {
  ctx: Ctx;
  photos: PhotoEntry[];
  index: number;
  initialThumb: string;
  onIndexChange: (next: number) => void;
  onClose: () => void;
}) {
  const photo = photos[index];
  const [fullSrc, setFullSrc] = useState("");
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const peer = ctx.name;

  useEffect(() => {
    let alive = true;
    setFullSrc("");
    setLoading(true);
    invoke<string>("photo_preview", { peer, name: photo.name, id: photo.id })
      .then((url) => {
        if (alive) setFullSrc(url);
      })
      .catch(() => {})
      .finally(() => {
        if (alive) setLoading(false);
      });
    return () => {
      alive = false;
    };
  }, [peer, photo.name, photo.id]);

  const prev = useCallback(() => {
    if (index > 0) onIndexChange(index - 1);
  }, [index, onIndexChange]);

  const next = useCallback(() => {
    if (index < photos.length - 1) onIndexChange(index + 1);
  }, [index, photos.length, onIndexChange]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
      else if (e.key === "ArrowLeft") prev();
      else if (e.key === "ArrowRight") next();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose, prev, next]);

  const savePhoto = async () => {
    const outPath = await save({ defaultPath: photo.name });
    if (!outPath) return;
    setSaving(true);
    try {
      const job = () => invoke<number>("pull_photo", { peer, name: photo.name, id: photo.id, outPath });
      if (await ctx.track(photo.name, "down", job)) ctx.notify("ok", `Saved ${photo.name}`);
    } finally {
      setSaving(false);
    }
  };

  const displaySrc = fullSrc || (index === index ? initialThumb : "");
  const copyPhoto = async () => {
    if (!displaySrc) return;
    await ctx.run("copy_image_to_clipboard", { dataUrl: displaySrc }, `Copied ${photo.name} to clipboard`);
  };

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div className="lightbox" onClick={(e) => e.stopPropagation()}>
        <div className="between">
          <div className="stack truncate" style={{ gap: 2 }}>
            <h3 className="truncate">{photo.name}</h3>
            <span className="sub">
              {[
                photo.album && `Folder: ${photo.album}`,
                formatTime(photo.modified_unix * 1000),
                formatBytes(photo.size),
                `${index + 1} / ${photos.length}`,
              ]
                .filter(Boolean)
                .join(" · ")}
            </span>
          </div>
          <div className="row tight">
            <Btn icon="content_copy" look="sm" disabled={!displaySrc} onClick={() => void copyPhoto()}>
              Copy
            </Btn>
            <Btn icon="download" look="primary sm" disabled={saving} onClick={savePhoto}>
              {saving ? "Saving..." : "Save"}
            </Btn>
            <Btn icon="close" look="sm" onClick={onClose}>
              Close
            </Btn>
          </div>
        </div>

        <div className="lightbox-stage">
          {index > 0 && (
            <button type="button" className="lightbox-nav prev" aria-label="Previous photo" onClick={prev}>
              <Icon name="chevron_left" size={22} />
            </button>
          )}
          {displaySrc ? (
            <img src={displaySrc} alt={photo.name} />
          ) : (
            <Skeleton width="60%" height="60%" radius={8} />
          )}
          {loading && (
            <span className="badge soft" style={{ position: "absolute", bottom: 12, right: 12 }}>
              Loading full resolution...
            </span>
          )}
          {index < photos.length - 1 && (
            <button type="button" className="lightbox-nav next" aria-label="Next photo" onClick={next}>
              <Icon name="chevron_right" size={22} />
            </button>
          )}
        </div>
      </div>
    </div>
  );
}

export function Photos({ ctx }: { ctx: Ctx }) {
  const { name: peer, online } = ctx;
  const [album, setAlbum] = useState<string>("All");
  const [older, setOlder] = useState<PhotoEntry[]>([]);
  const [atEnd, setAtEnd] = useState(false);
  const [loadingOlder, setLoadingOlder] = useState(false);
  const [lightboxIdx, setLightboxIdx] = useState<number | null>(null);
  const [lightboxThumb, setLightboxThumb] = useState("");

  useEffect(() => {
    setAlbum("All");
    setLightboxIdx(null);
  }, [peer]);

  const albums = useLoad(
    online,
    () => invoke<PhotoAlbum[]>("list_photo_albums", { peer }).catch(() => [] as PhotoAlbum[]),
    [peer],
  );

  const photos = useLoad(
    online,
    async () => {
      const page = await invoke<PhotoEntry[]>("list_photos", {
        peer,
        limit: PHOTO_PAGE,
        offset: 0,
        album: album === "All" ? null : album,
      });
      setOlder([]);
      setAtEnd(page.length < PHOTO_PAGE);
      return page;
    },
    [peer, album],
  );

  const shown = [...(photos.data ?? []), ...older];

  const loadOlder = async () => {
    setLoadingOlder(true);
    try {
      const page = await invoke<PhotoEntry[]>("list_photos", {
        peer,
        limit: PHOTO_PAGE,
        offset: shown.length,
        album: album === "All" ? null : album,
      });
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
      <PageHead
        title="Photos"
        sub={`${ctx.isPhone ? "Browse phone gallery by folder" : "Pictures & backed-up photos"} · ${peerLine(ctx)}`}
      >
        <Btn
          icon="refresh"
          disabled={!online || photos.loading}
          onClick={() => {
            void albums.reload();
            void photos.reload();
          }}
        >
          Refresh
        </Btn>
      </PageHead>

      {!online ? (
        <Offline ctx={ctx} />
      ) : (
        <>
          <section className="card" style={{ gap: 10 }}>
            <div className="between">
              <span className="sub">Folders</span>
              {albums.data && albums.data.length > 0 && (
                <span className="mono sub">{`${albums.data.length} albums`}</span>
              )}
            </div>
            <div className="chips">
              <button
                type="button"
                className={`chip ${album === "All" ? "active" : ""}`}
                onClick={() => setAlbum("All")}
              >
                All
              </button>
              {albums.data?.map((a) => (
                <button
                  key={a.name}
                  type="button"
                  className={`chip ${album === a.name ? "active" : ""}`}
                  onClick={() => setAlbum(a.name)}
                >
                  {`${a.name} (${a.count})`}
                </button>
              ))}
            </div>
          </section>

          <section className="card flush">
            <div className="between">
              <h2>{album === "All" ? "All photos" : album}</h2>
              <span className="sub">Click any photo to preview, navigate, or save</span>
            </div>
            {photos.loading && shown.length === 0 ? (
              <div className="photos">
                {Array.from({ length: 12 }).map((_, i) => (
                  <div key={i} className="photo">
                    <span className="photo-box">
                      <Skeleton width="100%" height="100%" radius={0} />
                    </span>
                    <Skeleton width="80%" height={12} />
                    <Skeleton width="55%" height={10} />
                  </div>
                ))}
              </div>
            ) : shown.length > 0 ? (
              <div className="photos">
                {shown.map((photo, idx) => (
                  <PhotoTile
                    key={photoKey(photo)}
                    peer={peer}
                    photo={photo}
                    onOpen={(thumb) => {
                      setLightboxThumb(thumb);
                      setLightboxIdx(idx);
                    }}
                  />
                ))}
                {!atEnd && (
                  <Btn look="block" disabled={loadingOlder} onClick={loadOlder}>
                    {loadingOlder ? "Loading..." : "Load older photos"}
                  </Btn>
                )}
              </div>
            ) : (
              <Status
                load={photos}
                what="photos"
                empty={`No photos found in ${album === "All" ? peer : album}.`}
              />
            )}
          </section>

          {lightboxIdx !== null && shown[lightboxIdx] && (
            <PhotoLightbox
              ctx={ctx}
              photos={shown}
              index={lightboxIdx}
              initialThumb={lightboxThumb}
              onIndexChange={(next) => {
                setLightboxThumb("");
                setLightboxIdx(next);
              }}
              onClose={() => setLightboxIdx(null)}
            />
          )}
        </>
      )}
    </>
  );
}
