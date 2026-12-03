import type { ReactNode } from "react";
import type { LayoutKind } from "../bindings/LayoutKind";
import type { Side } from "../bindings/Side";
import type { BubbleShape } from "../bindings/BubbleShape";

export function Switch(props: { checked: boolean; onChange: (v: boolean) => void; label: string; disabled?: boolean }) {
  return (
    <label className="switch">
      <input
        type="checkbox"
        role="switch"
        aria-label={props.label}
        checked={props.checked}
        disabled={props.disabled}
        onChange={(e) => props.onChange(e.target.checked)}
      />
      <span />
    </label>
  );
}

export function Segmented<T extends string>(props: {
  value: T;
  options: { value: T; label: ReactNode; title?: string }[];
  onChange: (v: T) => void;
  label: string;
}) {
  return (
    <div className="segmented" role="radiogroup" aria-label={props.label}>
      {props.options.map((o) => (
        <button
          key={o.value}
          role="radio"
          aria-checked={props.value === o.value}
          title={o.title}
          onClick={() => props.onChange(o.value)}
        >
          {o.label}
        </button>
      ))}
    </div>
  );
}

export function Meter({ db }: { db: number }) {
  // -60 dB .. 0 dB → 0..100 %
  const pct = Math.max(0, Math.min(100, ((db + 60) / 60) * 100));
  return (
    <div className="meter" role="meter" aria-label="Microphone level" aria-valuemin={-60} aria-valuemax={0} aria-valuenow={Math.round(db)}>
      <i style={{ width: `${pct}%` }} />
    </div>
  );
}

/** A choice of composition: layout plus, for split view, which side the camera sits on. */
export type LayoutChoice = "bubble" | "splitRight" | "splitLeft" | "screenOnly" | "cameraOnly";

export function choiceOf(layout: LayoutKind, side: Side): LayoutChoice {
  if (layout === "split") return side === "left" ? "splitLeft" : "splitRight";
  return layout;
}

export function applyChoice(choice: LayoutChoice): { layout: LayoutKind; side?: Side } {
  switch (choice) {
    case "splitRight":
      return { layout: "split", side: "right" };
    case "splitLeft":
      return { layout: "split", side: "left" };
    default:
      return { layout: choice };
  }
}

const S = "var(--text-3)";
const A = "var(--accent)";

function LayoutGlyph({ choice, shape }: { choice: LayoutChoice; shape: BubbleShape }) {
  const r = shape === "circle" ? 7 : 3.5;
  return (
    <svg viewBox="0 0 64 40" aria-hidden>
      <rect x="1" y="1" width="62" height="38" rx="5" fill="var(--surface-2)" stroke="var(--border-strong)" />
      {choice === "bubble" && (
        <>
          <rect x="6" y="6" width="52" height="28" rx="2.5" fill={S} opacity="0.35" />
          <rect x="7" y="21" width="14" height="14" rx={r} fill={A} />
        </>
      )}
      {choice === "splitRight" && (
        <>
          <rect x="5" y="9" width="36" height="22" rx="2" fill={S} opacity="0.35" />
          <rect x="44" y="5" width="15" height="30" rx="2" fill={A} />
        </>
      )}
      {choice === "splitLeft" && (
        <>
          <rect x="5" y="5" width="15" height="30" rx="2" fill={A} />
          <rect x="23" y="9" width="36" height="22" rx="2" fill={S} opacity="0.35" />
        </>
      )}
      {choice === "screenOnly" && <rect x="6" y="6" width="52" height="28" rx="2.5" fill={S} opacity="0.35" />}
      {choice === "cameraOnly" && <rect x="6" y="6" width="52" height="28" rx="2.5" fill={A} />}
    </svg>
  );
}

const LABELS: Record<LayoutChoice, string> = {
  bubble: "Bubble",
  splitRight: "Side by side",
  splitLeft: "Camera left",
  screenOnly: "Screen",
  cameraOnly: "Camera",
};

export function LayoutPicker(props: {
  value: LayoutChoice;
  shape: BubbleShape;
  onChange: (c: LayoutChoice) => void;
  choices?: LayoutChoice[];
}) {
  const choices = props.choices ?? ["bubble", "splitRight", "splitLeft", "screenOnly"];
  return (
    <div className="layouts" role="radiogroup" aria-label="Layout" style={{ gridTemplateColumns: `repeat(${choices.length}, 1fr)` }}>
      {choices.map((c) => (
        <button key={c} className="layout-tile" role="radio" aria-checked={props.value === c} onClick={() => props.onChange(c)} title={LABELS[c]}>
          <LayoutGlyph choice={c} shape={props.shape} />
          {LABELS[c]}
        </button>
      ))}
    </div>
  );
}

export function Modal(props: { title: string; onClose: () => void; children: ReactNode; actions?: ReactNode }) {
  return (
    <div className="scrim" onMouseDown={(e) => e.target === e.currentTarget && props.onClose()} onKeyDown={(e) => e.key === "Escape" && props.onClose()}>
      <div className="modal" role="dialog" aria-modal="true" aria-label={props.title}>
        <header>
          <h2 className="grow">{props.title}</h2>
          {props.actions}
          <button className="btn ghost" onClick={props.onClose} autoFocus>
            Done
          </button>
        </header>
        <div className="body">{props.children}</div>
      </div>
    </div>
  );
}
