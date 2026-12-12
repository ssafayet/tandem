import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { api, fileUrl } from "../lib/api";
import { drawLayers, type Drawable } from "../lib/render";
import type { Composition } from "../bindings/Composition";
import type { LayoutPreview } from "../bindings/LayoutPreview";
import type { ThumbnailResult } from "../bindings/ThumbnailResult";
import type { ScreenSource } from "../bindings/ScreenSource";

const BACKGROUND = "#0f0d17";
/** Pause between camera stills. The helper keeps the camera open while they are asked for,
 * so each takes a few milliseconds and this sets the preview to about 15 frames a second. */
const CAMERA_REFRESH_MS = 66;

function loadImage(url: string): Promise<Drawable> {
  return new Promise((resolve, reject) => {
    const img = new Image();
    img.onload = () => resolve({ image: img, width: img.naturalWidth, height: img.naturalHeight });
    img.onerror = reject;
    img.src = url;
  });
}

/**
 * The final frame as it will be exported: layout from the Rust layout rules, the selected
 * screen as a still (refreshed when `screenRefreshMs` is set), and the camera as a throttled
 * live snapshot (~5 fps). Tandem's own windows, this preview included, are excluded from both
 * the screen stills and the recording.
 */
export function CompositionPreview(props: {
  composition: Composition;
  screenSource: ScreenSource | null;
  showScreen: boolean;
  showCamera: boolean;
  cameraId: string | null;
  /** Override the camera mirroring (setup shows a mirror); omit to show the export's. */
  mirrorPreview?: boolean;
  /** Refresh the screen still this often while shown. */
  screenRefreshMs?: number;
  /** Cap on the drawn height in CSS pixels; the frame narrows to keep the aspect. */
  maxHeight?: number;
  tag?: string;
}) {
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const [layout, setLayout] = useState<LayoutPreview | null>(null);
  const [screen, setScreen] = useState<Drawable | null>(null);
  const [camera, setCamera] = useState<Drawable | null>(null);
  const cameraAspect = camera ? camera.width / camera.height : null;

  // Layout from the shared rules.
  useEffect(() => {
    let live = true;
    invoke<LayoutPreview>("layout_preview", { composition: props.composition, cameraAspect })
      .then((l) => live && setLayout(l))
      .catch(() => {});
    return () => {
      live = false;
    };
  }, [props.composition, props.screenSource?.kind, props.screenSource?.id, props.showScreen, props.showCamera, cameraAspect]);

  // Screen still, optionally refreshed.
  useEffect(() => {
    const source = props.screenSource;
    if (!props.showScreen || !source) return setScreen(null);
    let live = true;
    let timer = 0;
    const tick = async () => {
      if (!live) return;
      if (!document.hidden) {
        try {
          const p = await api.sourceThumbnail(source);
          const d = await loadImage(`${fileUrl(p)}?v=${Date.now()}`);
          if (live) setScreen(d);
        } catch {
          /* source gone or not allowed: keep the last still */
        }
      }
      if (live && props.screenRefreshMs) timer = window.setTimeout(tick, props.screenRefreshMs);
    };
    void tick();
    return () => {
      live = false;
      window.clearTimeout(timer);
    };
  }, [props.showScreen, props.screenSource?.kind, props.screenSource?.id, props.screenRefreshMs]);

  // Live-ish camera, only while visible.
  useEffect(() => {
    if (!props.showCamera || !props.cameraId) return setCamera(null);
    let live = true;
    let timer = 0;
    const tick = async () => {
      if (!live) return;
      if (!document.hidden) {
        try {
          const r = await invoke<ThumbnailResult>("camera_snapshot");
          const d = await loadImage(`${fileUrl(r.path)}?v=${Date.now()}`);
          if (live) setCamera(d);
        } catch {
          /* camera busy or not allowed: keep placeholder */
        }
      }
      if (live) timer = window.setTimeout(tick, CAMERA_REFRESH_MS);
    };
    void tick();
    return () => {
      live = false;
      window.clearTimeout(timer);
    };
  }, [props.showCamera, props.cameraId]);

  // Draw.
  useEffect(() => {
    const canvas = canvasRef.current;
    const ctx = canvas?.getContext("2d");
    if (!canvas || !ctx || !layout) return;
    const dpr = window.devicePixelRatio || 1;
    const aspect = layout.canvas.width / layout.canvas.height;
    const fullW = canvas.parentElement?.parentElement?.clientWidth || 380;
    const cssW = props.maxHeight ? Math.min(fullW, props.maxHeight * aspect) : fullW;
    canvas.style.width = `${cssW}px`;
    canvas.width = Math.round(cssW * dpr);
    canvas.height = Math.round((cssW * dpr) / aspect);
    // The setup preview may mirror the camera like the bubble; otherwise show the export's.
    const mirror = props.mirrorPreview;
    const layers = mirror === undefined ? layout.layers : layout.layers.map((l) => (l.source === "camera" ? { ...l, mirror } : l));
    drawLayers(ctx, BACKGROUND, layers, { screen, camera });
  }, [layout, screen, camera, props.mirrorPreview, props.maxHeight]);

  return (
    <div className="preview-row">
      <div className="preview-frame">
        <canvas ref={canvasRef} aria-label="Preview of the final video layout" role="img" />
        <span className="preview-tag">{props.tag ?? "Preview"}</span>
      </div>
    </div>
  );
}
