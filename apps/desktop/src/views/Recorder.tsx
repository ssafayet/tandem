import { useEffect, useMemo, useState } from "react";
import { AlertTriangle, AppWindow, Camera, ChevronRight, Mic, Monitor, Volume2 } from "lucide-react";
import { api, errorMessage, events } from "../lib/api";
import { useApp } from "../lib/store";
import { prettyShortcut } from "../lib/format";
import { usable } from "../lib/permissions";
import { applyChoice, choiceOf, LayoutPicker, Meter, Segmented, Switch } from "../components/controls";
import { SourcePicker, Thumb } from "./SourcePicker";
import { CompositionPreview } from "../components/CompositionPreview";
import { ScriptSetup } from "../components/ScriptSetup";
import type { RecordingMode } from "../bindings/RecordingMode";
import type { Composition } from "../bindings/Composition";

export function Recorder() {
  const { settings, sources, permissions, session, saveSettings, refreshSources } = useApp();
  const [picking, setPicking] = useState(false);
  const [level, setLevel] = useState(-90);
  const [error, setError] = useState<string | null>(null);
  const [starting, setStarting] = useState(false);

  useEffect(() => {
    void refreshSources();
    const onFocus = () => void refreshSources();
    window.addEventListener("focus", onFocus);
    return () => window.removeEventListener("focus", onFocus);
  }, [refreshSources]);

  const mode = settings?.mode ?? "screenAndCamera";
  const useCamera = mode !== "screenOnly";
  const useScreen = mode !== "cameraOnly";
  const camOk = usable(permissions?.camera);
  const micOk = usable(permissions?.microphone);
  const screenOk = usable(permissions?.screen);
  const comp = settings?.composition;

  // Live camera bubble while setting up (bubble layout only), so placement is WYSIWYG.
  const showBubble = !!(useCamera && camOk && settings?.cameraId && comp?.layout === "bubble" && mode === "screenAndCamera");
  useEffect(() => {
    api.setCameraPreview(showBubble).catch(() => {});
  }, [showBubble, settings?.cameraId, comp?.bubble.shape, settings?.mirrorPreview]);
  useEffect(() => () => void api.setCameraPreview(false).catch(() => {}), []);

  // Microphone meter.
  const micId = settings?.microphoneEnabled && micOk ? settings.microphoneId : null;
  useEffect(() => {
    if (!micId) return;
    const un = events.micLevel((l) => setLevel(l.peakDb));
    api.setMicMeter(micId).catch(() => {});
    return () => {
      void un.then((f) => f());
      void api.setMicMeter(null).catch(() => {});
      setLevel(-90);
    };
  }, [micId]);

  const selected = useMemo(() => {
    const s = settings?.screenSource;
    if (!s || !sources) return null;
    if (s.kind === "display") {
      const d = sources.displays.find((x) => x.id === s.id);
      return d ? { title: d.name, sub: `${d.pixelWidth} × ${d.pixelHeight}`, icon: "display" as const } : null;
    }
    const w = sources.windows.find((x) => x.id === s.id);
    return w ? { title: w.title, sub: w.appName, icon: "window" as const } : null;
  }, [settings?.screenSource, sources]);

  if (!settings || !comp) return null;

  const setComp = async (patch: Partial<Composition>) => {
    const next = { ...comp, ...patch };
    useApp.setState({ settings: { ...settings, composition: next } });
    await api.setComposition(next).catch((e) => setError(errorMessage(e)));
  };

  const blocker = (() => {
    if (useScreen && !screenOk) return "Screen Recording permission is needed.";
    if (useScreen && !selected) return "Choose a screen or window.";
    if (useCamera && !camOk) return "Camera permission is needed, or switch to Screen.";
    if (useCamera && !settings.cameraId) return "No camera found.";
    if (settings.microphoneEnabled && micOk && !settings.microphoneId) return "No microphone found.";
    return null;
  })();

  async function record() {
    setError(null);
    setStarting(true);
    try {
      if (settings!.microphoneEnabled && !micOk) await saveSettings({ microphoneEnabled: false });
      await api.startRecording();
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setStarting(false);
    }
  }

  const sessionError = session?.phase === "idle" || session?.phase === "failed" ? session?.error?.message : null;

  return (
    <div className="content">
      <Segmented<RecordingMode>
        label="Recording mode"
        value={mode}
        onChange={(m) => saveSettings({ mode: m })}
        options={[
          { value: "screenAndCamera", label: "Screen + Camera" },
          { value: "screenOnly", label: "Screen" },
          { value: "cameraOnly", label: "Camera" },
        ]}
      />

      <CompositionPreview
        composition={comp}
        screenSource={settings.screenSource}
        showScreen={useScreen && screenOk}
        showCamera={useCamera && camOk}
        cameraId={settings.cameraId}
        mirrorPreview={settings.mirrorPreview}
      />

      {useScreen && (
        <button className="source-card" onClick={() => setPicking(true)} aria-label="Choose screen or window">
          {settings.screenSource ? <Thumb source={settings.screenSource} icon={selected?.icon} /> : <div className="thumb"><Monitor size={20} /></div>}
          <div className="grow stack" style={{ gap: 2 }}>
            <span className="row-sub hstack" style={{ gap: 4 }}>
              {selected?.icon === "window" ? <AppWindow size={12} /> : <Monitor size={12} />}
              {selected?.icon === "window" ? "Window" : "Display"}
            </span>
            <span className="row-title" style={{ overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>
              {selected?.title ?? "Choose what to record"}
            </span>
            <span className="row-sub">{selected?.sub ?? ""}</span>
          </div>
          <ChevronRight size={16} color="var(--text-3)" />
        </button>
      )}

      <div className="card">
        {useCamera && (
          <div className="row">
            <div className="label"><Camera size={16} /><span className="row-title">Camera</span></div>
            {camOk ? (
              <select className="select" aria-label="Camera" value={settings.cameraId ?? ""} onChange={(e) => saveSettings({ cameraId: e.target.value })}>
                {sources?.cameras.length === 0 && <option value="">No camera found</option>}
                {sources?.cameras.map((c) => <option key={c.id} value={c.id}>{c.name}</option>)}
              </select>
            ) : (
              <button className="btn" onClick={() => api.requestPermission("camera").then(() => useApp.getState().refreshPermissions())}>Allow camera</button>
            )}
          </div>
        )}
        <div className="row">
          <div className="label"><Mic size={16} /><span className="row-title">Microphone</span></div>
          {micOk ? (
            <>
              {settings.microphoneEnabled && <Meter db={level} />}
              <select className="select" aria-label="Microphone" disabled={!settings.microphoneEnabled} value={settings.microphoneId ?? ""} onChange={(e) => saveSettings({ microphoneId: e.target.value })} style={{ maxWidth: 150 }}>
                {sources?.microphones.map((m) => <option key={m.id} value={m.id}>{m.name}</option>)}
              </select>
              <Switch label="Record microphone" checked={settings.microphoneEnabled} onChange={(v) => saveSettings({ microphoneEnabled: v })} />
            </>
          ) : (
            <button className="btn" onClick={() => api.requestPermission("microphone").then(() => useApp.getState().refreshPermissions())}>Allow microphone</button>
          )}
        </div>
        {useScreen && (
          <div className="row">
            <div className="label">
              <Volume2 size={16} />
              <div className="stack" style={{ gap: 0 }}>
                <span className="row-title">Computer audio</span>
                <span className="row-sub">Use headphones to avoid echo</span>
              </div>
            </div>
            <Switch label="Record computer audio" checked={settings.systemAudio} onChange={(v) => saveSettings({ systemAudio: v })} />
          </div>
        )}
      </div>

      {mode === "screenAndCamera" && (
        <div className="section">
          <h3>Layout</h3>
          <LayoutPicker
            value={choiceOf(comp.layout, comp.split.cameraSide)}
            shape={comp.bubble.shape}
            onChange={(c) => {
              const { layout, side } = applyChoice(c);
              void setComp({ layout, split: side ? { ...comp.split, cameraSide: side } : comp.split });
            }}
          />
          {comp.layout === "bubble" && (
            <div className="card pad stack" style={{ gap: 10 }}>
              <div className="hstack">
                <span className="grow muted">Shape</span>
                <div style={{ width: 170 }}>
                  <Segmented
                    label="Bubble shape"
                    value={comp.bubble.shape}
                    onChange={(shape) => setComp({ bubble: { ...comp.bubble, shape } })}
                    options={[{ value: "circle", label: "Circle" }, { value: "roundedSquare", label: "Rounded" }]}
                  />
                </div>
              </div>
              <div className="hstack">
                <span className="muted" style={{ width: 60 }}>Size</span>
                <input type="range" min={0.12} max={0.35} step={0.01} aria-label="Bubble size" value={comp.bubble.size} onChange={(e) => setComp({ bubble: { ...comp.bubble, size: Number(e.target.value) } })} />
              </div>
              <span className="row-sub">Drag the bubble anywhere on screen — it snaps to corners. You can move it while recording, and again afterwards.</span>
            </div>
          )}
          {comp.layout === "split" && (
            <div className="card pad hstack">
              <span className="muted" style={{ width: 90 }}>Camera width</span>
              <input type="range" min={0.25} max={0.4} step={0.01} aria-label="Camera width" value={comp.split.cameraFraction} onChange={(e) => setComp({ split: { ...comp.split, cameraFraction: Number(e.target.value) } })} />
            </div>
          )}
        </div>
      )}

      <ScriptSetup />

      <div className="spacer" />
      {(error || sessionError) && (
        <div className="notice error" role="alert"><AlertTriangle size={16} /><span>{error ?? sessionError}</span></div>
      )}
      {blocker && !error && <div className="notice"><AlertTriangle size={16} /><span>{blocker}</span></div>}
      <button className="record-btn" onClick={record} disabled={!!blocker || starting || (session?.phase !== "idle" && session?.phase !== "completed" && session?.phase !== "failed")}>
        <span className="dot" />
        {starting ? "Getting ready…" : "Start recording"}
        <kbd>{prettyShortcut(settings.shortcuts.record)}</kbd>
      </button>
      {picking && <SourcePicker onClose={() => setPicking(false)} />}
    </div>
  );
}
