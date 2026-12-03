// Draws a RenderPlan onto a 2D canvas. Mirrors `RenderPlan::layers_at` in
// crates/tandem-protocol/src/render.rs and the native exporter: no layout logic here.
import type { RenderPlan } from "../bindings/RenderPlan";
import type { Layer } from "../bindings/Layer";
import type { NRect } from "../bindings/NRect";
import type { InkStroke } from "../bindings/InkStroke";
import { drawInk } from "./ink";

const easeInOut = (t: number) => (t < 0.5 ? 4 * t * t * t : 1 - Math.pow(-2 * t + 2, 3) / 2);

const lerpRect = (a: NRect, b: NRect, t: number): NRect => ({
  x: a.x + (b.x - a.x) * t,
  y: a.y + (b.y - a.y) * t,
  w: a.w + (b.w - a.w) * t,
  h: a.h + (b.h - a.h) * t,
});

export function layersAt(plan: RenderPlan, tNanos: number): Layer[] {
  const kfs = plan.keyframes;
  let idx = -1;
  for (let i = kfs.length - 1; i >= 0; i--) {
    if (kfs[i].atNanos - kfs[i].transitionNanos <= tNanos) {
      idx = i;
      break;
    }
  }
  if (idx < 0) return kfs[0]?.layers ?? [];
  const cur = kfs[idx];
  if (idx === 0 || cur.transitionNanos <= 0 || tNanos >= cur.atNanos) return cur.layers;
  const prev = kfs[idx - 1];
  const p = easeInOut(Math.min(1, Math.max(0, 1 - (cur.atNanos - tNanos) / cur.transitionNanos)));
  const out: Layer[] = cur.layers.map((layer) => {
    const from = prev.layers.find((l) => l.source === layer.source);
    if (!from) return { ...layer, opacity: layer.opacity * p };
    return {
      ...layer,
      src: lerpRect(from.src, layer.src, p),
      dst: lerpRect(from.dst, layer.dst, p),
      cornerRadius: from.cornerRadius + (layer.cornerRadius - from.cornerRadius) * p,
      opacity: from.opacity + (layer.opacity - from.opacity) * p,
    };
  });
  for (const from of prev.layers) {
    if (!cur.layers.some((l) => l.source === from.source)) out.unshift({ ...from, opacity: from.opacity * (1 - p) });
  }
  return out;
}

export type FrameSources = {
  screen?: HTMLVideoElement | null;
  camera?: HTMLVideoElement | null;
};

/** Anything drawable with known pixel size. */
export type Drawable = { image: CanvasImageSource; width: number; height: number };

const fromVideo = (v?: HTMLVideoElement | null): Drawable | null =>
  v && v.readyState >= 2 && v.videoWidth > 0 ? { image: v, width: v.videoWidth, height: v.videoHeight } : null;

export function drawFrame(ctx: CanvasRenderingContext2D, plan: RenderPlan, tNanos: number, src: FrameSources) {
  drawLayers(ctx, plan.background, layersAt(plan, tNanos), { screen: fromVideo(src.screen), camera: fromVideo(src.camera) }, {
    strokes: plan.ink,
    t: tNanos,
  });
}

export function drawLayers(
  ctx: CanvasRenderingContext2D,
  background: string,
  layers: Layer[],
  src: { screen?: Drawable | null; camera?: Drawable | null },
  ink?: { strokes: InkStroke[]; t: number },
) {
  const W = ctx.canvas.width;
  const H = ctx.canvas.height;
  ctx.save();
  ctx.globalAlpha = 1;
  ctx.fillStyle = background;
  ctx.fillRect(0, 0, W, H);
  for (const layer of layers) {
    if (layer.opacity <= 0.001) continue;
    const dx = layer.dst.x * W;
    const dy = layer.dst.y * H;
    const dw = layer.dst.w * W;
    const dh = layer.dst.h * H;
    const r = layer.cornerRadius * Math.min(dw, dh);
    const source = layer.source === "screen" ? src.screen : src.camera;
    ctx.save();
    ctx.globalAlpha = layer.opacity;
    ctx.beginPath();
    ctx.roundRect(dx, dy, dw, dh, Math.max(0, r));
    ctx.clip();
    if (!source) {
      // Placeholder until the image arrives.
      ctx.fillStyle = layer.source === "camera" ? "#3a2f66" : "#2a2633";
      ctx.fillRect(dx, dy, dw, dh);
    } else {
      if (layer.mirror) {
        ctx.translate(dx + dw, dy);
        ctx.scale(-1, 1);
        ctx.translate(-dx, -dy);
      }
      const { width: sw, height: sh } = source;
      ctx.drawImage(source.image, layer.src.x * sw, layer.src.y * sh, layer.src.w * sw, layer.src.h * sh, dx, dy, dw, dh);
    }
    ctx.restore();
  }
  // Ink sits on the screen and follows it through layout transitions.
  const screen = layers.find((l) => l.source === "screen" && l.opacity > 0.001);
  if (ink && ink.strokes.length > 0 && screen) drawInk(ctx, ink.strokes, screen, ink.t);
  ctx.restore();
}

/** Canvas-normalized rectangle of the camera at time t, for hit-testing drags. */
export function cameraRectAt(plan: RenderPlan, tNanos: number): NRect | null {
  return layersAt(plan, tNanos).find((l) => l.source === "camera")?.dst ?? null;
}
