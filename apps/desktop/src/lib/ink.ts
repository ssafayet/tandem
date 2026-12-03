// Ink drawing shared by the live overlay and the review player. The rules mirror `InkStroke`
// in crates/tandem-protocol/src/render.rs and the native exporter: midpoint quadratic curves,
// round caps and joins, progressive drawing, hold then fade.
import type { InkStroke } from "../bindings/InkStroke";
import type { InkTool } from "../bindings/InkTool";
import type { Layer } from "../bindings/Layer";

export const INK_HOLD_NANOS = 3_000_000_000;
export const INK_FADE_NANOS = 600_000_000;
export const INK_HIGHLIGHTER_ALPHA = 0.4;

export const INK_COLORS = ["#ff2d55", "#ffd60a", "#30d158", "#0a84ff", "#a78bfa", "#ffffff"] as const;

/** Line widths in points on the recorded area, per tool. */
export const INK_WIDTH_PT: Record<InkTool, number> = { pen: 4, highlighter: 20 };

export const toolAlpha = (tool: InkTool) => (tool === "pen" ? 1 : INK_HIGHLIGHTER_ALPHA);

type Pt = { x: number; y: number };

/** Quadratic curves through the midpoints of consecutive points; a single point is a dot. */
export function tracePath(ctx: CanvasRenderingContext2D, pts: Pt[]) {
  ctx.beginPath();
  if (pts.length === 0) return;
  ctx.moveTo(pts[0].x, pts[0].y);
  if (pts.length === 1) {
    ctx.lineTo(pts[0].x, pts[0].y);
    return;
  }
  if (pts.length === 2) {
    ctx.lineTo(pts[1].x, pts[1].y);
    return;
  }
  for (let i = 1; i < pts.length - 1; i++) {
    const mx = (pts[i].x + pts[i + 1].x) / 2;
    const my = (pts[i].y + pts[i + 1].y) / 2;
    ctx.quadraticCurveTo(pts[i].x, pts[i].y, mx, my);
  }
  const last = pts[pts.length - 1];
  ctx.lineTo(last.x, last.y);
}

/**
 * When the fade-out begins: 3 s after the last point, or at a clear if sooner. Locked
 * (persistent) strokes only fade when cleared; null means never.
 */
export function fadeStart(lastPoint: number, persistent: boolean, cleared: number | null, hold = INK_HOLD_NANOS): number | null {
  const natural = persistent ? null : lastPoint + hold;
  if (natural !== null && cleared !== null) return Math.min(natural, cleared);
  return natural ?? cleared;
}

/** Opacity before the tool's alpha: 0 before the stroke starts and after it has faded. */
export function inkOpacityAt(stroke: InkStroke, t: number): number {
  const pts = stroke.points;
  if (pts.length === 0 || t < pts[0].tNanos) return 0;
  const f = fadeStart(pts[pts.length - 1].tNanos, stroke.persistent, stroke.clearedNanos);
  if (f === null || t <= f) return 1;
  return Math.min(1, Math.max(0, 1 - (t - f) / INK_FADE_NANOS));
}

export function visiblePoints(stroke: InkStroke, t: number): number {
  let n = 0;
  while (n < stroke.points.length && stroke.points[n].tNanos <= t) n++;
  return n;
}

/** Strokes from a render plan at output time `t`, through the screen layer, on a W×H canvas. */
export function drawInk(ctx: CanvasRenderingContext2D, strokes: InkStroke[], screen: Layer, t: number) {
  const W = ctx.canvas.width;
  const H = ctx.canvas.height;
  const dx = screen.dst.x * W;
  const dy = screen.dst.y * H;
  const dw = screen.dst.w * W;
  const dh = screen.dst.h * H;
  const visible = strokes.filter((s) => inkOpacityAt(s, t) > 0.001);
  if (visible.length === 0) return;
  ctx.save();
  ctx.beginPath();
  ctx.roundRect(dx, dy, dw, dh, Math.max(0, Math.min(screen.cornerRadius * Math.min(dw, dh), Math.min(dw, dh) / 2)));
  ctx.clip();
  ctx.lineCap = "round";
  ctx.lineJoin = "round";
  for (const s of visible) {
    const n = visiblePoints(s, t);
    if (n === 0) continue;
    const pts = s.points.slice(0, n).map((p) => ({
      x: dx + ((p.x - screen.src.x) / screen.src.w) * dw,
      y: dy + ((p.y - screen.src.y) / screen.src.h) * dh,
    }));
    ctx.globalAlpha = toolAlpha(s.tool) * inkOpacityAt(s, t) * screen.opacity;
    ctx.strokeStyle = s.color;
    ctx.lineWidth = Math.max(1, (s.width * dh) / screen.src.h);
    tracePath(ctx, pts);
    ctx.stroke();
  }
  ctx.restore();
}
