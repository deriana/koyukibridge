import { useEffect, useRef, useState } from "react";
import type { FormEvent, MouseEvent, WheelEvent } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { Btn, Icon } from "../ui";

interface MetaPayload {
  id: string;
  width: number;
  height: number;
}

interface FramePayload {
  id: string;
  key: boolean;
  seq: number;
  data: string;
}

interface EndedPayload {
  id: string;
  error: string | null;
}

function decodeBase64(b64: string): Uint8Array {
  const bin = atob(b64);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}

export function PhoneMirrorModal({
  peer,
  onClose,
}: {
  peer: string;
  onClose: () => void;
}) {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const decoderRef = useRef<VideoDecoder | null>(null);
  const sessionIdRef = useRef<string | null>(null);
  const dragStartRef = useRef<{ x: number; y: number; at: number } | null>(null);
  const gotKeyRef = useRef(false);

  const [quality, setQuality] = useState<"native" | "1080p" | "720p" | "540p" | "480p">("720p");
  const [status, setStatus] = useState("Waiting for screen share approval on phone...");
  const [error, setError] = useState<string | null>(null);
  const [inputError, setInputError] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);
  const [dims, setDims] = useState({ w: 720, h: 1280 });
  const [typeText, setTypeText] = useState("");
  const [copiedHint, setCopiedHint] = useState(false);

  useEffect(() => {
    let alive = true;
    let restartedAt = 0;
    gotKeyRef.current = false;
    setError(null);
    setStatus("Unlock your phone and approve the screen share. If nothing pops up, open the notification.");

    const initDecoder = (w: number, h: number) => {
      try {
        decoderRef.current?.close();
      } catch {
        // ignore
      }
      if (typeof VideoDecoder === "undefined") {
        setError("WebCodecs VideoDecoder is unavailable in this WebView.");
        return;
      }
      const dec = new VideoDecoder({
        output: (frame) => {
          const canvas = canvasRef.current;
          if (canvas) {
            if (canvas.width !== frame.displayWidth || canvas.height !== frame.displayHeight) {
              // It changes when the phone is turned around.
              canvas.width = frame.displayWidth;
              canvas.height = frame.displayHeight;
              setDims({ w: frame.displayWidth, h: frame.displayHeight });
            }
            const ctx = canvas.getContext("2d");
            ctx?.drawImage(frame, 0, 0);
          }
          frame.close();
        },
        error: (err) => {
          // A broken frame ends this decoder; the next key frame comes within a second.
          if (!alive) return;
          if (Date.now() - restartedAt < 3000) return setError(`Video decode error: ${err.message}`);
          restartedAt = Date.now();
          gotKeyRef.current = false;
          initDecoder(w, h);
        },
      });
      dec.configure({
        codec: "avc1.42E033",
        codedWidth: w,
        codedHeight: h,
        optimizeForLatency: true,
        // Annex B stream from Android MediaCodec
        // @ts-expect-error avc format option supported in Chromium WebCodecs
        avc: { format: "annexb" },
      });
      decoderRef.current = dec;
    };

    let unMeta: (() => void) | null = null;
    let unFrame: (() => void) | null = null;
    let unEnd: (() => void) | null = null;

    void (async () => {
      unMeta = await listen<MetaPayload>("phone-mirror-meta", (e) => {
        if (!alive || e.payload.id !== sessionIdRef.current) return;
        setDims({ w: e.payload.width, h: e.payload.height });
        setStatus("");
        initDecoder(e.payload.width, e.payload.height);
      });
      unFrame = await listen<FramePayload>("phone-mirror-frame", (e) => {
        if (!alive || e.payload.id !== sessionIdRef.current) return;
        const dec = decoderRef.current;
        if (!dec || dec.state !== "configured") return;
        if (!gotKeyRef.current) {
          if (!e.payload.key) return;
          gotKeyRef.current = true;
        }
        try {
          const chunk = new EncodedVideoChunk({
            type: e.payload.key ? "key" : "delta",
            timestamp: e.payload.seq * 33_333,
            data: decodeBase64(e.payload.data),
          });
          dec.decode(chunk);
        } catch {
          gotKeyRef.current = false;
        }
      });
      unEnd = await listen<EndedPayload>("phone-mirror-ended", (e) => {
        if (!alive || e.payload.id !== sessionIdRef.current) return;
        if (e.payload.error) setError(e.payload.error);
        else setStatus("Phone screen sharing ended.");
      });

      try {
        const id = await invoke<string>("start_standard_phone_mirror", { peer, quality });
        if (!alive) {
          await invoke("stop_standard_phone_mirror", { id });
          return;
        }
        sessionIdRef.current = id;
      } catch (err) {
        if (alive) setError(String(err));
      }
    })();

    return () => {
      alive = false;
      unMeta?.();
      unFrame?.();
      unEnd?.();
      if (sessionIdRef.current) {
        void invoke("stop_standard_phone_mirror", { id: sessionIdRef.current });
        sessionIdRef.current = null;
      }
      try {
        decoderRef.current?.close();
      } catch {
        // ignore
      }
      decoderRef.current = null;
    };
  }, [peer, quality, attempt]);

  const toNorm = (e: MouseEvent<HTMLCanvasElement>) => {
    const rect = e.currentTarget.getBoundingClientRect();
    const nx = Math.round(((e.clientX - rect.left) / rect.width) * 10000);
    const ny = Math.round(((e.clientY - rect.top) / rect.height) * 10000);
    return {
      x: Math.max(0, Math.min(10000, nx)),
      y: Math.max(0, Math.min(10000, ny)),
    };
  };

  const sendInput = (payload: Record<string, unknown>) => {
    invoke("send_phone_input", { peer, ...payload }).then(
      () => setInputError(null),
      (err) => setInputError(String(err)),
    );
  };

  const onMouseDown = (e: MouseEvent<HTMLCanvasElement>) => {
    const p = toNorm(e);
    dragStartRef.current = { x: p.x, y: p.y, at: Date.now() };
  };

  const onMouseUp = (e: MouseEvent<HTMLCanvasElement>) => {
    const start = dragStartRef.current;
    dragStartRef.current = null;
    if (!start) return;
    const end = toNorm(e);
    const dist = Math.hypot(end.x - start.x, end.y - start.y);
    if (dist < 220) {
      sendInput({ action: "tap", x: end.x, y: end.y });
    } else {
      const dur = Math.max(120, Math.min(700, Date.now() - start.at));
      sendInput({ action: "swipe", x: start.x, y: start.y, x2: end.x, y2: end.y, durationMs: dur });
    }
  };

  const onWheel = (e: WheelEvent<HTMLCanvasElement>) => {
    const dir = e.deltaY > 0 ? -1 : 1;
    sendInput({
      action: "swipe",
      x: 5000,
      y: 5000 - dir * 1600,
      x2: 5000,
      y2: 5000 + dir * 1600,
      durationMs: 180,
    });
  };

  const sendTyped = (e: FormEvent) => {
    e.preventDefault();
    if (!typeText.trim()) return;
    sendInput({ action: "type", text: typeText });
    setTypeText("");
  };

  const copyFrame = async () => {
    const canvas = canvasRef.current;
    if (!canvas || canvas.width === 0 || canvas.height === 0) return;
    try {
      const dataUrl = canvas.toDataURL("image/png");
      await invoke("copy_image_to_clipboard", { dataUrl });
      setCopiedHint(true);
      window.setTimeout(() => setCopiedHint(false), 1800);
    } catch (err) {
      setError(`Copy screenshot failed: ${err}`);
    }
  };

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div className="mirror-modal" onClick={(e) => e.stopPropagation()}>
        <div className="between">
          <div className="row">
            <Icon name="smartphone" className="accent" />
            <div>
              <h3>{`Screen of ${peer}`}</h3>
              <span className="sub">{`${dims.w}×${dims.h} · Click to tap, drag to swipe, wheel to scroll`}</span>
            </div>
          </div>
          <div className="row tight">
            <Btn icon="content_copy" look="sm" onClick={() => void copyFrame()}>
              {copiedHint ? "Copied!" : "Copy shot"}
            </Btn>
            <select
              className="field sm"
              aria-label="Mirror resolution"
              style={{ width: "auto", flex: "none" }}
              value={quality}
              onChange={(e) => setQuality(e.target.value as "native" | "1080p" | "720p" | "540p" | "480p")}
            >
              <option value="native">Native</option>
              <option value="1080p">1080p</option>
              <option value="720p">720p</option>
              <option value="540p">540p</option>
              <option value="480p">480p</option>
            </select>
            <Btn icon="close" look="sm danger" onClick={onClose}>
              Close
            </Btn>
          </div>
        </div>

        <div className="mirror-stage">
          <canvas
            ref={canvasRef}
            className="mirror-canvas"
            style={{ aspectRatio: `${dims.w} / ${dims.h}` }}
            onMouseDown={onMouseDown}
            onMouseUp={onMouseUp}
            onWheel={onWheel}
          />
          {(status || error) && (
            <div className="mirror-overlay">
              <div className="stack" style={{ alignItems: "center", gap: 12 }}>
                <p className={error ? "t-err" : "sub"}>{error ?? status}</p>
                {(error || status.includes("ended")) && (
                  <Btn icon="refresh" look="primary" onClick={() => setAttempt((n) => n + 1)}>
                    Try again
                  </Btn>
                )}
              </div>
            </div>
          )}
        </div>

        <div className="mirror-controls">
          {inputError && (
            <p className="sub t-warn" role="alert">
              {inputError}
            </p>
          )}
          <div className="row tight">
            <Btn icon="arrow_back" look="sm" onClick={() => sendInput({ action: "back" })}>
              Back
            </Btn>
            <Btn icon="home" look="sm" onClick={() => sendInput({ action: "home" })}>
              Home
            </Btn>
            <Btn icon="layers" look="sm" onClick={() => sendInput({ action: "recents" })}>
              Recents
            </Btn>
            <Btn icon="notifications" look="sm" onClick={() => sendInput({ action: "notifications" })}>
              Shade
            </Btn>
            <Btn icon="lock" look="sm" onClick={() => sendInput({ action: "lock_screen" })}>
              Lock
            </Btn>
          </div>
          <form className="row nowrap" onSubmit={sendTyped}>
            <input
              className="field"
              placeholder="Type text onto phone..."
              value={typeText}
              onChange={(e) => setTypeText(e.target.value)}
            />
            <Btn type="submit" look="primary sm" disabled={!typeText.trim()}>
              Type
            </Btn>
          </form>
        </div>
      </div>
    </div>
  );
}
