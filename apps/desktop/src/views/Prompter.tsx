import { useEffect, useLayoutEffect, useRef, useState, type PointerEvent as ReactPointerEvent } from "react";
import { ChevronDown, ChevronUp, EyeOff } from "lucide-react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { api } from "../lib/api";
import { liveActiveNanos, useApp } from "../lib/store";
import { prompterMinSize, prompterView } from "../lib/prompter";
import { prettyShortcut } from "../lib/format";
import type { Script } from "../bindings/Script";

/** Smallest the current line shrinks to, as a fraction of the chosen size, to fit its box. */
const MIN_FIT = 0.6;

type Edge = "n" | "s" | "e" | "w" | "ne" | "nw" | "se" | "sw";
const EDGES: Edge[] = ["n", "s", "e", "w", "ne", "nw", "se", "sw"];
type Frame = { x: number; y: number; w: number; h: number };

/**
 * Handles on the prompter's edges and corners. The system cannot resize a borderless window
 * on macOS, so each drag moves and resizes the window itself, measured in screen points so
 * the window moving under the pointer does not feed back into the drag.
 */
function ResizeHandles({ font }: { font: number }) {
  const drag = useRef<{ edge: Edge; sx: number; sy: number; start: Frame | null; last: Frame | null; raf: number } | null>(null);

  const apply = () => {
    const d = drag.current;
    if (!d) return;
    d.raf = 0;
    if (d.last) void api.setPrompterFrame(d.last.x, d.last.y, d.last.w, d.last.h).catch(() => {});
  };

  const onDown = (e: ReactPointerEvent<HTMLDivElement>, edge: Edge) => {
    if (e.button !== 0) return;
    e.preventDefault();
    e.stopPropagation();
    e.currentTarget.setPointerCapture(e.pointerId);
    const d = { edge, sx: e.screenX, sy: e.screenY, start: null as Frame | null, last: null as Frame | null, raf: 0 };
    drag.current = d;
    const win = getCurrentWindow();
    void Promise.all([win.scaleFactor(), win.outerPosition(), win.innerSize()]).then(([scale, pos, size]) => {
      const p = pos.toLogical(scale);
      const sz = size.toLogical(scale);
      d.start = { x: p.x, y: p.y, w: sz.width, h: sz.height };
    });
  };

  const onMove = (e: ReactPointerEvent<HTMLDivElement>) => {
    const d = drag.current;
    if (!d?.start) return;
    const min = prompterMinSize(font);
    const { start: s, edge } = d;
    const dx = e.screenX - d.sx;
    const dy = e.screenY - d.sy;
    const f = { ...s };
    if (edge.includes("e")) f.w = Math.max(min.w, s.w + dx);
    if (edge.includes("w")) {
      f.w = Math.max(min.w, s.w - dx);
      f.x = s.x + s.w - f.w;
    }
    if (edge.includes("s")) f.h = Math.max(min.h, s.h + dy);
    if (edge.includes("n")) {
      f.h = Math.max(min.h, s.h - dy);
      f.y = s.y + s.h - f.h;
    }
    d.last = f;
    if (!d.raf) d.raf = requestAnimationFrame(apply);
  };

  const onUp = () => {
    const d = drag.current;
    if (d?.raf) {
      cancelAnimationFrame(d.raf);
      apply();
    }
    drag.current = null;
  };

  return (
    <>
      {EDGES.map((edge) => (
        <div
          key={edge}
          className={`pr-resize ${edge}`}
          aria-hidden
          onPointerDown={(e) => onDown(e, edge)}
          onPointerMove={onMove}
          onPointerUp={onUp}
          onPointerCancel={onUp}
          onLostPointerCapture={onUp}
        />
      ))}
    </>
  );
}

function seconds(nanos: number): string {
  return `${Math.max(0, Math.ceil(nanos / 1e9))} s`;
}

/**
 * The teleprompter: the current line large, the next one dimmed, and a bar for the time left
 * on the line. Timed on recorded time plus the session's offset, so pausing holds it and the
 * next/previous shortcuts move it. A Tandem window, so it is never in the recording.
 */
export function Prompter() {
  const { session, sessionAt, settings } = useApp();
  const [script, setScript] = useState<Script | null>(null);
  const [now, setNow] = useState(performance.now());
  const currentRef = useRef<HTMLDivElement>(null);
  const textRef = useRef<HTMLSpanElement>(null);

  // The script is fixed when the session starts; ask again if this window opened first.
  const hasPrompter = !!session?.hasPrompter;
  useEffect(() => {
    if (!hasPrompter || script) return;
    api.prompterScript().then(setScript).catch(() => {});
  }, [hasPrompter, script]);

  useEffect(() => {
    let raf = 0;
    const loop = () => {
      setNow(performance.now());
      raf = requestAnimationFrame(loop);
    };
    raf = requestAnimationFrame(loop);
    return () => cancelAnimationFrame(raf);
  }, []);

  const font = settings?.prompter.fontSize ?? 30;
  const cues = script?.cues ?? [];
  const t = Math.max(0, liveActiveNanos(session, sessionAt, now) + (session?.prompterOffsetNanos ?? 0));
  const view = prompterView(cues, t);
  const index = view.kind === "done" ? cues.length : view.index;
  const line = cues[index];
  const next = view.kind === "done" ? undefined : cues[index + 1];

  // Long lines shrink to fit their box rather than being cut off mid-sentence. The text is
  // measured, not the box: a centred box hides overflow above it from scrollHeight.
  useLayoutEffect(() => {
    const box = currentRef.current;
    const text = textRef.current;
    if (!box || !text) return;
    const fit = () => {
      let size = font;
      box.style.fontSize = `${size}px`;
      while (text.offsetHeight > box.clientHeight + 1 && size > font * MIN_FIT) {
        size -= 1;
        box.style.fontSize = `${size}px`;
      }
    };
    fit();
    // Refit when the window changes size (another display, or the system moving it).
    let lastHeight = box.clientHeight;
    let lastWidth = box.clientWidth;
    const ro = new ResizeObserver(() => {
      if (box.clientHeight === lastHeight && box.clientWidth === lastWidth) return;
      lastHeight = box.clientHeight;
      lastWidth = box.clientWidth;
      fit();
    });
    ro.observe(box);
    return () => ro.disconnect();
  }, [index, font, line?.text, view.kind === "done"]);

  if (!session) return null;
  const paused = session.phase === "paused";
  const counting = session.phase === "countdown" || session.phase === "preparing";
  const sc = settings?.shortcuts;

  const status = counting
    ? session.countdown
      ? `Starts in ${session.countdown}`
      : "Get ready"
    : paused
      ? "Paused"
      : view.kind === "line"
        ? seconds(view.leftNanos)
        : view.kind === "waiting"
          ? `Next in ${seconds(view.inNanos)}`
          : "End of script";

  return (
    <div className="prompter-wrap" data-tauri-drag-region>
      <div
        className={`prompter ${paused ? "paused" : ""}`}
        data-tauri-drag-region
        style={{ ["--pr-font" as string]: `${font}px` }}
        role="region"
        aria-label="Teleprompter"
      >
        <div className="pr-head" data-tauri-drag-region>
          <span className="pr-count mono" data-tauri-drag-region>
            {cues.length ? `${Math.min(index + 1, cues.length)} / ${cues.length}` : ""}
          </span>
          <span className={`pr-status mono ${paused ? "warn" : ""}`} data-tauri-drag-region aria-live="polite">{status}</span>
          <span className="spacer" data-tauri-drag-region />
          <button className="pr-btn" title={`Previous line (${sc ? prettyShortcut(sc.prompterPrevious) : ""})`} aria-label="Previous line" onClick={() => api.prompterStep(-1)}>
            <ChevronUp size={15} />
          </button>
          <button className="pr-btn" title={`Next line (${sc ? prettyShortcut(sc.prompterNext) : ""})`} aria-label="Next line" onClick={() => api.prompterStep(1)}>
            <ChevronDown size={15} />
          </button>
          <button className="pr-btn" title="Hide the script (show it again from the toolbar)" aria-label="Hide script" onClick={() => api.setPrompterVisible(false)}>
            <EyeOff size={14} />
          </button>
        </div>
        <div
          ref={currentRef}
          key={index}
          className={`pr-current ${view.kind === "line" ? "" : "pending"}`}
          data-tauri-drag-region
        >
          <span ref={textRef} className={view.kind === "done" ? "pr-end" : undefined} data-tauri-drag-region>
            {view.kind === "done" ? "That's the whole script." : line?.text}
          </span>
        </div>
        <div className="pr-next" data-tauri-drag-region>{next?.text ?? ""}</div>
        <div className="pr-bar" aria-hidden>
          <i style={{ transform: `scaleX(${view.kind === "line" ? Math.min(1, view.progress) : 0})` }} />
        </div>
        <span className="pr-grip" aria-hidden />
      </div>
      <ResizeHandles font={font} />
    </div>
  );
}
