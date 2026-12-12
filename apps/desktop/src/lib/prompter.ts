import type { Cue } from "../bindings/Cue";

/** What the prompter shows at script time `t`. Mirrors `tandem_core::prompter::current`. */
export type PrompterView =
  /** A line is showing: `progress` runs 0 → 1 across it. */
  | { kind: "line"; index: number; progress: number; leftNanos: number }
  /** Between lines (or before the first): the upcoming line, and how long until it. */
  | { kind: "waiting"; index: number; inNanos: number }
  | { kind: "done" };

/** Index of the first cue starting after `t`. */
function after(cues: Cue[], t: number): number {
  let lo = 0;
  let hi = cues.length;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (cues[mid].startNanos <= t) lo = mid + 1;
    else hi = mid;
  }
  return lo;
}

export function prompterView(cues: Cue[], t: number): PrompterView {
  const k = after(cues, t);
  const prev = cues[k - 1];
  if (prev && t < prev.endNanos) {
    const span = Math.max(1, prev.endNanos - prev.startNanos);
    return { kind: "line", index: k - 1, progress: (t - prev.startNanos) / span, leftNanos: prev.endNanos - t };
  }
  if (k < cues.length) return { kind: "waiting", index: k, inNanos: cues[k].startNanos - t };
  return { kind: "done" };
}

/**
 * Smallest the prompter window can be resized to, in points, gutter included: one line of the
 * current cue at `font`, and the header. Mirrors `prompter_min_h` in windows.rs.
 */
export function prompterMinSize(font: number): { w: number; h: number } {
  const current = Math.ceil(font * 1.25);
  const next = Math.ceil(font * 0.55 * 1.35);
  return { w: 320, h: Math.ceil(current + next + 20 + 10 + 2 * 14 + 2 * 12 + 6) };
}
