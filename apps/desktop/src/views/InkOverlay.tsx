import { useCallback, useEffect, useRef, useState } from "react";
import { Check, Eraser, Highlighter, Pen } from "lucide-react";
import { api, events } from "../lib/api";
import { useApp } from "../lib/store";
import { prettyShortcut } from "../lib/format";
import { fadeStart, INK_COLORS, INK_FADE_NANOS, INK_HOLD_NANOS, INK_WIDTH_PT, toolAlpha, tracePath } from "../lib/ink";
import type { InkLayout } from "../bindings/InkLayout";
import type { InkTool } from "../bindings/InkTool";
import type { DrawMode } from "../bindings/DrawMode";

type LocalStroke = {
  tool: InkTool;
  color: string;
  widthPt: number;
  pts: { x: number; y: number; ms: number }[];
  /** performance.now() when the pen lifted; null while drawing. */
  endMs: number | null;
  /** Lock mode: stays until cleared. */
  persistent: boolean;
  clearMs: number | null;
};

const MODES: { value: DrawMode; label: string; hint: string }[] = [
  { value: "toggle", label: "Draw", hint: "Drawings fade after a few seconds." },
  { value: "hold", label: "Hold", hint: "Draw while holding the shortcut; drawings fade." },
  { value: "lock", label: "Lock", hint: "Drawings stay until you clear them." },
];

/** When a local stroke starts fading (ms), or null if it is locked on screen. */
const localFadeStart = (s: LocalStroke) => (s.endMs === null && s.clearMs === null ? null : fadeStart(s.endMs ?? Infinity, s.persistent, s.clearMs, HOLD_MS));

const HOLD_MS = INK_HOLD_NANOS / 1e6;
const FADE_MS = INK_FADE_NANOS / 1e6;
const MIN_STEP_PT = 1.5;

/**
 * Transparent layer over the recorded display. It only takes the mouse while drawing is on;
 * otherwise clicks pass through to the apps below. The window is excluded from capture, so
 * what you see here is a live preview: the strokes reach the video through the project's
 * ink track, which can be edited after recording.
 */
export function InkOverlay() {
  const session = useApp((s) => s.session);
  const settings = useApp((s) => s.settings);
  const saveSettings = useApp((s) => s.saveSettings);
  const drawing = !!session?.drawing;
  const mode: DrawMode = settings?.drawMode ?? "toggle";
  const [layout, setLayout] = useState<InkLayout | null>(null);
  const [tool, setTool] = useState<InkTool>(() => (localStorage.getItem("ink.tool") === "highlighter" ? "highlighter" : "pen"));
  const [color, setColor] = useState<string>(() => localStorage.getItem("ink.color") ?? INK_COLORS[0]);
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const strokes = useRef<LocalStroke[]>([]);
  const current = useRef<LocalStroke | null>(null);
  const layoutRef = useRef<InkLayout | null>(null);
  const raf = useRef(0);

  useEffect(() => localStorage.setItem("ink.tool", tool), [tool]);
  useEffect(() => localStorage.setItem("ink.color", color), [color]);

  // Where the recorded area is; asked again whenever drawing starts.
  useEffect(() => {
    let live = true;
    const load = (tries: number) =>
      api
        .inkLayout()
        .then((l) => {
          if (!live) return;
          layoutRef.current = l;
          setLayout(l);
        })
        .catch(() => tries > 0 && live && window.setTimeout(() => load(tries - 1), 300));
    load(10);
    return () => {
      live = false;
    };
  }, [drawing]);

  const render = useCallback(() => {
    raf.current = 0;
    const canvas = canvasRef.current;
    const ctx = canvas?.getContext("2d");
    if (!canvas || !ctx) return;
    const dpr = window.devicePixelRatio || 1;
    const now = performance.now();
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, canvas.width, canvas.height);
    strokes.current = strokes.current.filter((s) => {
      const f = localFadeStart(s);
      return f === null || now < f + FADE_MS;
    });
    const t = layoutRef.current?.target;
    ctx.save();
    if (t) {
      // Only the recorded area is kept, so only show ink there.
      ctx.beginPath();
      ctx.rect(t.x, t.y, t.w, t.h);
      ctx.clip();
    }
    ctx.lineCap = "round";
    ctx.lineJoin = "round";
    let animating = false;
    for (const s of strokes.current) {
      const f = localFadeStart(s);
      if (f !== null) animating = true;
      const fade = f === null || now <= f ? 1 : 1 - (now - f) / FADE_MS;
      ctx.globalAlpha = toolAlpha(s.tool) * Math.max(0, fade);
      ctx.strokeStyle = s.color;
      ctx.lineWidth = s.widthPt;
      tracePath(ctx, s.pts);
      ctx.stroke();
    }
    ctx.restore();
    // Locked strokes need no animation; redraw only while something can still change.
    if (animating || current.current) raf.current = requestAnimationFrame(render);
  }, []);

  const kick = useCallback(() => {
    if (!raf.current) raf.current = requestAnimationFrame(render);
  }, [render]);

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const resize = () => {
      const dpr = window.devicePixelRatio || 1;
      canvas.width = Math.round(window.innerWidth * dpr);
      canvas.height = Math.round(window.innerHeight * dpr);
      kick();
    };
    resize();
    window.addEventListener("resize", resize);
    return () => {
      window.removeEventListener("resize", resize);
      cancelAnimationFrame(raf.current);
      raf.current = 0;
    };
  }, [kick]);

  const finish = useCallback(() => {
    const s = current.current;
    current.current = null;
    if (!s) return;
    s.endMs = performance.now();
    kick();
    const t = layoutRef.current?.target;
    if (!t || t.w <= 0 || t.h <= 0) return;
    void api
      .addInkStroke({
        tool: s.tool,
        color: s.color,
        width: s.widthPt / t.h,
        points: s.pts.map((p) => ({ x: (p.x - t.x) / t.w, y: (p.y - t.y) / t.h, ms: p.ms })),
      })
      .catch(() => {});
  }, [kick]);

  // Clears can come from the palette, the toolbar or a shortcut.
  useEffect(() => {
    const un = events.inkCleared(() => {
      const now = performance.now();
      for (const s of strokes.current) if (s.clearMs === null) s.clearMs = now;
      kick();
    });
    return () => void un.then((f) => f());
  }, [kick]);

  // Drawing turned off mid-stroke (shortcut or toolbar): keep what was drawn.
  useEffect(() => {
    if (!drawing) finish();
  }, [drawing, finish]);

  useEffect(() => {
    if (!drawing) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") void api.setDrawing(false);
      if (e.key === "Backspace" || e.key === "Delete") void api.clearInk();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [drawing]);

  const onPointerDown = (e: React.PointerEvent<HTMLCanvasElement>) => {
    if (!drawing || e.button !== 0) return;
    e.currentTarget.setPointerCapture(e.pointerId);
    const s: LocalStroke = {
      tool,
      color,
      widthPt: INK_WIDTH_PT[tool],
      pts: [{ x: e.clientX, y: e.clientY, ms: performance.now() }],
      endMs: null,
      persistent: mode === "lock",
      clearMs: null,
    };
    current.current = s;
    strokes.current.push(s);
    kick();
  };

  const onPointerMove = (e: React.PointerEvent<HTMLCanvasElement>) => {
    const s = current.current;
    if (!s) return;
    const events = e.nativeEvent.getCoalescedEvents?.() ?? [e.nativeEvent];
    for (const ev of events.length ? events : [e.nativeEvent]) {
      const last = s.pts[s.pts.length - 1];
      if (Math.hypot(ev.clientX - last.x, ev.clientY - last.y) < MIN_STEP_PT) continue;
      s.pts.push({ x: ev.clientX, y: ev.clientY, ms: performance.now() });
    }
    kick();
  };

  const t = layout?.target;
  const drawKey = settings?.shortcuts.draw ? prettyShortcut(settings.shortcuts.draw) : "";
  return (
    <div className={`ink-overlay ${drawing ? "drawing" : ""}`}>
      <canvas
        ref={canvasRef}
        onPointerDown={onPointerDown}
        onPointerMove={onPointerMove}
        onPointerUp={finish}
        onPointerCancel={finish}
        aria-label="Drawing layer"
      />
      {drawing && t && (
        <>
          <div className={`ink-frame ${layout?.window ? "window" : ""}`} style={{ left: t.x, top: t.y, width: t.w, height: t.h }} />
          <div className="ink-palette" role="toolbar" aria-label="Drawing tools" style={{ left: t.x + t.w / 2, top: Math.max(t.y + 14, 40) }}>
            <button className={`ink-tool ${tool === "pen" ? "on" : ""}`} aria-pressed={tool === "pen"} title="Pen" onClick={() => setTool("pen")}>
              <Pen size={16} />
            </button>
            <button
              className={`ink-tool ${tool === "highlighter" ? "on" : ""}`}
              aria-pressed={tool === "highlighter"}
              title="Highlighter"
              onClick={() => setTool("highlighter")}
            >
              <Highlighter size={16} />
            </button>
            <span className="ink-sep" />
            {INK_COLORS.map((c) => (
              <button
                key={c}
                className={`ink-swatch ${color === c ? "on" : ""}`}
                style={{ background: c }}
                aria-label={`Colour ${c}`}
                aria-pressed={color === c}
                onClick={() => setColor(c)}
              />
            ))}
            <span className="ink-sep" />
            <div className="ink-modes" role="radiogroup" aria-label="Drawing mode">
              {MODES.map((m) => (
                <button
                  key={m.value}
                  role="radio"
                  aria-checked={mode === m.value}
                  className={mode === m.value ? "on" : ""}
                  title={m.hint}
                  onClick={() => void saveSettings({ drawMode: m.value })}
                >
                  {m.label}
                </button>
              ))}
            </div>
            <button className="ink-tool" title="Clear drawings (Delete)" aria-label="Clear drawings" onClick={() => api.clearInk()}>
              <Eraser size={16} />
            </button>
            <span className="ink-sep" />
            <button className="ink-done" onClick={() => api.setDrawing(false)} title={`Stop drawing (Esc${drawKey ? ` or ${drawKey}` : ""})`}>
              <Check size={15} /> Done
            </button>
          </div>
          <div className="ink-hint" style={{ left: t.x + t.w / 2, top: Math.max(t.y + 14, 40) + 50 }}>
            {MODES.find((m) => m.value === mode)?.hint} You can hide or remove them after recording.
          </div>
        </>
      )}
    </div>
  );
}
