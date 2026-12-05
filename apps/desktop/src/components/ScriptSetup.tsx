import { useEffect, useRef, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { FileText, ScrollText, X } from "lucide-react";
import { api, errorMessage } from "../lib/api";
import { useApp } from "../lib/store";
import { formatDuration, prettyShortcut } from "../lib/format";
import { Switch } from "./controls";
import type { PrompterSettings } from "../bindings/PrompterSettings";
import type { Script } from "../bindings/Script";

/** Wait this long after typing stops before saving the script and re-reading it. */
const SAVE_DELAY_MS = 400;

/**
 * The teleprompter's script: switch it on, paste text or open a .txt / .srt, and see how it
 * reads (line count and length) before recording. Plain text is timed at the chosen speaking
 * rate; an SRT keeps its own timings.
 */
export function ScriptSetup() {
  const { settings, saveSettings } = useApp();
  const p = settings?.prompter;
  const [draft, setDraft] = useState(p?.script ?? "");
  const [parsed, setParsed] = useState<{ script: Script | null; error: string | null }>({ script: null, error: null });
  const [fileError, setFileError] = useState<string | null>(null);
  const saveTimer = useRef<number | undefined>(undefined);

  // Read the script as the prompter will, whenever the text or the rate settles.
  const wpm = p?.wpm ?? 150;
  useEffect(() => {
    if (!draft.trim()) return setParsed({ script: null, error: null });
    const id = window.setTimeout(() => {
      api
        .parseScript(draft, wpm)
        .then((script) => setParsed({ script, error: null }))
        .catch((e) => setParsed({ script: null, error: errorMessage(e) }));
    }, SAVE_DELAY_MS);
    return () => window.clearTimeout(id);
  }, [draft, wpm]);

  useEffect(() => () => window.clearTimeout(saveTimer.current), []);

  if (!settings || !p) return null;
  const update = (patch: Partial<PrompterSettings>) => saveSettings({ prompter: { ...useApp.getState().settings!.prompter, ...patch } });

  function edit(text: string) {
    setDraft(text);
    window.clearTimeout(saveTimer.current);
    saveTimer.current = window.setTimeout(() => void update({ script: text }), SAVE_DELAY_MS);
  }

  function flush() {
    window.clearTimeout(saveTimer.current);
    if (draft !== useApp.getState().settings?.prompter.script) void update({ script: draft });
  }

  async function openFile() {
    setFileError(null);
    const path = await open({ multiple: false, filters: [{ name: "Script", extensions: ["srt", "txt", "md"] }] });
    if (typeof path !== "string") return;
    try {
      const text = await api.readScriptFile(path);
      window.clearTimeout(saveTimer.current);
      setDraft(text);
      await update({ script: text, fileName: path.split(/[\\/]/).pop() ?? null });
    } catch (e) {
      setFileError(errorMessage(e));
    }
  }

  function clear() {
    window.clearTimeout(saveTimer.current);
    setDraft("");
    void update({ script: "", fileName: null });
  }

  const script = parsed.script;
  const isText = script?.format === "text" || (!script && !!draft.trim() && !draft.includes("-->"));
  const error = fileError ?? parsed.error;

  return (
    <div className="section">
      <h3>Script</h3>
      <div className="card pad stack" style={{ gap: 10 }}>
        <div className="hstack">
          <ScrollText size={16} color="var(--text-2)" />
          <div className="stack grow" style={{ gap: 0 }}>
            <span className="row-title">Teleprompter</span>
            <span className="row-sub">Your script at the top of the screen. Only you see it.</span>
          </div>
          <Switch label="Show teleprompter while recording" checked={p.enabled} onChange={(v) => update({ enabled: v })} />
        </div>

        {p.enabled && (
          <>
            <div className="hstack">
              <button className="btn small" onClick={openFile}>
                <FileText size={13} /> Open .txt or .srt…
              </button>
              <span className="grow row-sub" style={{ overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }} title={p.fileName ?? undefined}>
                {p.fileName && draft === p.script ? p.fileName : ""}
              </span>
              {draft && (
                <button className="btn ghost icon small" title="Clear the script" aria-label="Clear the script" onClick={clear}>
                  <X size={14} />
                </button>
              )}
            </div>
            <textarea
              className="script-input"
              aria-label="Script"
              placeholder={"Paste your script here. Each sentence becomes a line, timed at your speaking rate.\n\nOr open an .srt to use its exact timings."}
              value={draft}
              onChange={(e) => edit(e.target.value)}
              onBlur={flush}
              spellCheck
            />
            {error ? (
              <span className="script-summary bad" role="alert">{error}</span>
            ) : script ? (
              <span className="script-summary">
                {script.format === "srt" ? "Subtitles (SRT) · " : ""}
                {script.cues.length} {script.cues.length === 1 ? "line" : "lines"} · {script.format === "text" ? "about " : ""}
                {formatDuration(script.cues[script.cues.length - 1]?.endNanos ?? 0)}
              </span>
            ) : null}

            {isText && (
              <div className="hstack">
                <span className="muted" style={{ width: 104, flex: "none", whiteSpace: "nowrap" }}>Speaking rate</span>
                <input
                  type="range"
                  min={90}
                  max={220}
                  step={5}
                  aria-label="Speaking rate in words per minute"
                  value={p.wpm}
                  onChange={(e) => update({ wpm: Number(e.target.value) })}
                />
                <span className="mono row-sub" style={{ width: 58, textAlign: "right" }}>{p.wpm} wpm</span>
              </div>
            )}
            <div className="hstack">
              <span className="muted" style={{ width: 104, flex: "none", whiteSpace: "nowrap" }}>Text size</span>
              <input type="range" min={18} max={56} step={2} aria-label="Script text size" value={p.fontSize} onChange={(e) => update({ fontSize: Number(e.target.value) })} />
              <span className="mono row-sub" style={{ width: 58, textAlign: "right" }}>{p.fontSize} pt</span>
            </div>
            <span className="row-sub">
              Pausing the recording holds the script. Off pace? {prettyShortcut(settings.shortcuts.prompterNext)} skips to the next line,{" "}
              {prettyShortcut(settings.shortcuts.prompterPrevious)} goes back.
            </span>
          </>
        )}
      </div>
    </div>
  );
}
