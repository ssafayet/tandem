import { useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { api } from "../lib/api";
import { useApp } from "../lib/store";
import { prettyShortcut } from "../lib/format";
import { Modal, Segmented, Switch } from "../components/controls";
import type { Shortcuts } from "../bindings/Shortcuts";
import type { DrawMode } from "../bindings/DrawMode";

const QUALITY = [
  { value: "720", label: "720p", long: 1280, short: 720 },
  { value: "1080", label: "1080p", long: 1920, short: 1080 },
  { value: "1440", label: "1440p", long: 2560, short: 1440 },
] as const;

/** Capture a key combination as an accelerator string, e.g. "Alt+Shift+R". */
function ShortcutInput({ value, onChange, label }: { value: string; onChange: (v: string) => void; label: string }) {
  const [listening, setListening] = useState(false);
  return (
    <button
      className="btn"
      style={{ minWidth: 110, fontFamily: "var(--mono)" }}
      aria-label={`${label} shortcut: ${value}. Press to change.`}
      onClick={() => setListening(true)}
      onBlur={() => setListening(false)}
      onKeyDown={(e) => {
        if (!listening) return;
        e.preventDefault();
        if (e.key === "Escape") return setListening(false);
        if (["Shift", "Alt", "Meta", "Control"].includes(e.key)) return;
        const mods = [e.metaKey && "Super", e.ctrlKey && "Control", e.altKey && "Alt", e.shiftKey && "Shift"].filter(Boolean);
        if (!mods.length) return; // global shortcuts need a modifier
        const key = e.code.startsWith("Key") ? e.code.slice(3) : e.code.startsWith("Digit") ? e.code.slice(5) : e.key.length === 1 ? e.key.toUpperCase() : e.code;
        onChange([...mods, key].join("+"));
        setListening(false);
      }}
    >
      {listening ? "Press keys…" : prettyShortcut(value)}
    </button>
  );
}

export function SettingsPanel({ onClose }: { onClose: () => void }) {
  const { settings, saveSettings, info } = useApp();
  const [conflicts, setConflicts] = useState<string[]>(info?.shortcutConflicts ?? []);
  if (!settings) return null;
  const quality = QUALITY.find((q) => q.short === settings.maxShortEdge)?.value ?? "1080";

  async function setShortcut(k: keyof Shortcuts, v: string) {
    const failed = await saveSettings({ shortcuts: { ...settings!.shortcuts, [k]: v } });
    setConflicts(failed);
  }

  async function chooseFolder() {
    const dir = await open({ directory: true, multiple: false, defaultPath: info?.recordingsDir });
    if (typeof dir === "string") {
      await saveSettings({ recordingsDir: dir });
      useApp.setState({ info: await api.appInfo() });
    }
  }

  return (
    <Modal title="Settings" onClose={onClose}>
      <div className="section">
        <h3>Recording</h3>
        <div className="card">
          <div className="row">
            <span className="grow">Quality</span>
            <div style={{ width: 200 }}>
              <Segmented
                label="Quality"
                value={quality}
                onChange={(v) => {
                  const q = QUALITY.find((x) => x.value === v)!;
                  void saveSettings({ maxLongEdge: q.long, maxShortEdge: q.short });
                }}
                options={QUALITY.map((q) => ({ value: q.value, label: q.label }))}
              />
            </div>
          </div>
          <div className="row">
            <span className="grow">Frame rate</span>
            <div style={{ width: 120 }}>
              <Segmented label="Frame rate" value={String(settings.fps)} onChange={(v) => saveSettings({ fps: Number(v) })} options={[{ value: "30", label: "30" }, { value: "60", label: "60" }]} />
            </div>
          </div>
          <div className="row">
            <span className="grow">Countdown</span>
            <div style={{ width: 160 }}>
              <Segmented label="Countdown" value={String(settings.countdownSeconds)} onChange={(v) => saveSettings({ countdownSeconds: Number(v) })} options={[{ value: "0", label: "Off" }, { value: "3", label: "3 s" }, { value: "5", label: "5 s" }]} />
            </div>
          </div>
          <div className="row"><span className="grow">Show mouse pointer</span><Switch label="Show mouse pointer" checked={settings.showCursor} onChange={(v) => saveSettings({ showCursor: v })} /></div>
          <div className="row"><span className="grow">Mirror my camera preview</span><Switch label="Mirror camera preview" checked={settings.mirrorPreview} onChange={(v) => saveSettings({ mirrorPreview: v })} /></div>
          <div className="row">
            <div className="stack grow" style={{ gap: 0 }}>
              <span>Drawing</span>
              <span className="row-sub">
                {settings.drawMode === "hold"
                  ? "Draw while holding the shortcut. Drawings fade."
                  : settings.drawMode === "lock"
                    ? "Drawings stay until you clear them."
                    : "The shortcut turns drawing on and off. Drawings fade."}
              </span>
            </div>
            <div style={{ width: 190 }}>
              <Segmented<DrawMode>
                label="Drawing mode"
                value={settings.drawMode}
                onChange={(v) => saveSettings({ drawMode: v })}
                options={[{ value: "toggle", label: "Draw" }, { value: "hold", label: "Hold" }, { value: "lock", label: "Lock" }]}
              />
            </div>
          </div>
        </div>
      </div>

      <div className="section">
        <h3>Save recordings to</h3>
        <div className="card row" style={{ padding: 10 }}>
          <span className="grow mono" style={{ fontSize: 12, overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }} title={info?.recordingsDir}>{info?.recordingsDir}</span>
          <button className="btn" onClick={chooseFolder}>Change…</button>
        </div>
      </div>

      <div className="section">
        <h3>Keyboard shortcuts</h3>
        <div className="card">
          {([
            ["record", "Start / stop recording"],
            ["pause", "Pause / resume"],
            ["mute", "Mute microphone"],
            ["camera", "Show / hide camera"],
            ["draw", "Draw on screen"],
            ["prompterNext", "Script: next line"],
            ["prompterPrevious", "Script: previous line"],
          ] as [keyof Shortcuts, string][]).map(([k, label]) => (
            <div className="row" key={k}>
              <span className="grow">{label}</span>
              {conflicts.includes(settings.shortcuts[k]) && <span className="badge bad">In use by another app</span>}
              <ShortcutInput label={label} value={settings.shortcuts[k]} onChange={(v) => setShortcut(k, v)} />
            </div>
          ))}
        </div>
      </div>
      <p className="faint" style={{ fontSize: 12 }}>
        Tandem {info?.version} · Free and open source (MIT) · Works offline, sends nothing anywhere.
      </p>
    </Modal>
  );
}
