import { useCallback, useEffect, useRef, useState, type ButtonHTMLAttributes, type PointerEvent, type ReactNode } from "react";

/**
 * Motion for the recording toolbar. Everything here is decoration: it runs in the toolbar
 * window, which is excluded from capture, and it never delays an action. Kept deliberately
 * quiet. Cursor tracking writes CSS variables straight to the element, never re-rendering.
 */

const reducedMotion = () => window.matchMedia("(prefers-reduced-motion: reduce)").matches;

/** Keeps a conditionally shown element mounted for `ms` after `show` turns false, so it can animate out. */
export function usePresence(show: boolean, ms = 260): { mounted: boolean; leaving: boolean } {
  const [mounted, setMounted] = useState(show);
  useEffect(() => {
    if (show) {
      setMounted(true);
      return;
    }
    const t = setTimeout(() => setMounted(false), reducedMotion() ? 0 : ms);
    return () => clearTimeout(t);
  }, [show, ms]);
  return { mounted: show || mounted, leaving: !show && mounted };
}

/** True when `value` has changed at least once since mount: lets first renders skip action animations. */
function useChanged(value: unknown): boolean {
  const prev = useRef(value);
  const changed = useRef(false);
  if (prev.current !== value) {
    prev.current = value;
    changed.current = true;
  }
  return changed.current;
}

type Ripple = { id: number; x: number; y: number };
let rippleId = 0;

type TbProps = ButtonHTMLAttributes<HTMLButtonElement> & {
  /** Identifies the button's visual state; when it changes the icon cross-fades. */
  fx?: string;
  leaving?: boolean;
  children: ReactNode;
};

/** Toolbar button: a faint ripple where pressed, a short cross-fade when its icon changes. */
export function Tb({ fx, leaving, className = "", children, onPointerDown, ...rest }: TbProps) {
  const [ripples, setRipples] = useState<Ripple[]>([]);
  const animate = useChanged(fx);

  const down = (e: PointerEvent<HTMLButtonElement>) => {
    onPointerDown?.(e);
    if (reducedMotion()) return;
    const r = e.currentTarget.getBoundingClientRect();
    const ripple = { id: ++rippleId, x: e.clientX - r.left, y: e.clientY - r.top };
    setRipples((rs) => [...rs.slice(-3), ripple]);
  };

  return (
    <button {...rest} className={`tb ${leaving ? "leaving" : ""} ${className}`} onPointerDown={down}>
      <span className={`ic ${animate ? "a-swap" : ""}`} key={fx}>
        {children}
      </span>
      <span className="ripples" aria-hidden>
        {ripples.map((r) => (
          <span
            key={r.id}
            className="ripple"
            style={{ left: r.x, top: r.y }}
            onAnimationEnd={() => setRipples((rs) => rs.filter((x) => x.id !== r.id))}
          />
        ))}
      </span>
    </button>
  );
}

/** Cursor spotlight for the toolbar pill: a soft light and a brighter rim that follow the pointer. A callback ref, so it attaches whenever the pill mounts. */
export function useSpotlight<T extends HTMLElement>() {
  return useCallback((el: T | null) => {
    if (!el) return;
    const move = (e: globalThis.PointerEvent) => {
      const r = el.getBoundingClientRect();
      el.style.setProperty("--mx", `${e.clientX - r.left}px`);
      el.style.setProperty("--my", `${e.clientY - r.top}px`);
      el.classList.add("lit");
    };
    const leave = () => el.classList.remove("lit");
    el.addEventListener("pointermove", move);
    el.addEventListener("pointerleave", leave);
    return () => {
      el.removeEventListener("pointermove", move);
      el.removeEventListener("pointerleave", leave);
    };
  }, []);
}

/** Recording time whose digits roll up as they change. */
export function RollingTime({ text }: { text: string }) {
  return (
    <span className="roll">
      <span className="sr-only">{text}</span>
      {[...text].map((ch, i) =>
        /\d/.test(ch) ? (
          <span className="digit" key={`${i}-${ch}`} aria-hidden>
            {ch}
          </span>
        ) : (
          <span className="colon" key={`${i}-sep`} aria-hidden>
            {ch}
          </span>
        ),
      )}
    </span>
  );
}

/**
 * Drives the microphone button from live input levels: a ring that swells with your voice,
 * and a red ring when you speak while muted. Writes to the element directly, never re-rendering.
 */
export function useMicLevel(subscribe: ((cb: (l: { peakDb: number }) => void) => Promise<() => void>) | null, muted: boolean) {
  const ref = useRef<HTMLDivElement>(null);
  const mutedRef = useRef(muted);
  mutedRef.current = muted;
  useEffect(() => {
    const el = ref.current;
    if (!subscribe || !el) return;
    let talkingUntil = 0;
    const un = subscribe(({ peakDb }) => {
      const lvl = Math.min(1, Math.max(0, (peakDb + 55) / 50));
      el.style.setProperty("--lvl", lvl.toFixed(3));
      const now = performance.now();
      if (peakDb > -32) talkingUntil = now + 900;
      el.classList.toggle("talking-muted", mutedRef.current && now < talkingUntil);
    });
    return () => {
      void un.then((f) => f());
      el.style.setProperty("--lvl", "0");
      el.classList.remove("talking-muted");
    };
  }, [subscribe]);
  return ref;
}
