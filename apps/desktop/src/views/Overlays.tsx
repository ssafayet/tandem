import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { AlertTriangle, Camera, CameraOff, Eraser, LayoutPanelLeft, Mic, MicOff, Pause, Pen, Play } from "lucide-react";
import { api } from "../lib/api";
import { liveActiveNanos, useApp } from "../lib/store";
import { formatDuration, prettyShortcut } from "../lib/format";
import { applyChoice, choiceOf, LayoutPicker } from "../components/controls";
import { CompositionPreview } from "../components/CompositionPreview";
import type { Composition } from "../bindings/Composition";

/** Transparent, capture-excluded countdown. Escape cancels; it never stops a recording. */
export function Countdown() {
  const session = useApp((s) => s.session);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") void api.cancelCountdown();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);
  const n = session?.countdown ?? (session?.phase === "preparing" ? null : 0);
  return (
    <div className="countdown" data-tauri-drag-region>
      <div className="ring" role="timer" aria-live="assertive">
        <span className="n" key={n ?? "prep"}>{n ?? "…"}</span>
        <span className="hint">Esc to cancel</span>
      </div>
    </div>
  );
}

/**
 * Layout switcher shown above the toolbar while recording: a live preview of the final frame
 * plus the layout choices. It lives in the toolbar window, which belongs to Tandem and is
 * excluded from capture, so it never appears in the recording.
 */
function LayoutPanel({ comp, onClose }: { comp: Composition; onClose: () => void }) {
  const settings = useApp((s) => s.settings);
  const ref = useRef<HTMLDivElement>(null);

  // Size the window to the panel; shrink it back when the panel closes.
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const report = () => void invoke("set_toolbar_panel", { height: el.offsetHeight + 8 }).catch(() => {});
    report();
    const ro = new ResizeObserver(report);
    ro.observe(el);
    return () => {
      ro.disconnect();
      void invoke("set_toolbar_panel", { height: 0 }).catch(() => {});
    };
  }, []);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && onClose();
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  if (!settings) return null;
  return (
    <div className="tb-panel" ref={ref} role="dialog" aria-label="Layout">
      <CompositionPreview
        composition={comp}
        screenSource={settings.screenSource}
        showScreen={settings.mode !== "cameraOnly"}
        showCamera
        cameraId={settings.cameraId}
        screenRefreshMs={1500}
        maxHeight={200}
        tag={comp.cameraVisible ? "Final video" : "Final video · camera hidden"}
      />
      <LayoutPicker
        value={choiceOf(comp.layout, comp.split.cameraSide)}
        shape={comp.bubble.shape}
        choices={["bubble", "splitRight", "splitLeft"]}
        onChange={(c) => {
          const { layout, side } = applyChoice(c);
          void api.setComposition({ ...comp, layout, cameraVisible: true, split: side ? { ...comp.split, cameraSide: side } : comp.split });
        }}
      />
      <span className="hint">Changes apply from this moment on, with a smooth transition. Only you can see this panel.</span>
    </div>
  );
}

/** Floating recording toolbar. Stop is always visible; destructive actions live elsewhere. */
export function Toolbar() {
  const { session, sessionAt, settings } = useApp();
  const [now, setNow] = useState(performance.now());
  const [panel, setPanel] = useState(false);
  useEffect(() => {
    let raf = 0;
    const loop = () => {
      setNow(performance.now());
      raf = requestAnimationFrame(loop);
    };
    raf = requestAnimationFrame(loop);
    return () => cancelAnimationFrame(raf);
  }, []);

  if (!session) return null;
  const paused = session.phase === "paused";
  const active = liveActiveNanos(session, sessionAt, now);
  const comp = session.composition;
  const sc = settings?.shortcuts;

  return (
    <div className="toolbar-wrap">
      {panel && session.hasCamera && <LayoutPanel comp={comp} onClose={() => setPanel(false)} />}
      <div className="toolbar" role="toolbar" aria-label="Recording controls">
        <div className="drag" data-tauri-drag-region title="Drag to move" />
        <div className="status" data-tauri-drag-region aria-live="polite">
          {paused ? (
            <span className="pause-mark" aria-label="Paused"><i /><i /></span>
          ) : (
            <span className="rec-dot" aria-label="Recording" />
          )}
          <span className="sr-only">{paused ? "Paused" : "Recording"}</span>
          {formatDuration(active)}
        </div>
        {session.warning && (
          <button className="tb" title={session.warning} aria-label={session.warning} onClick={() => api.showMainWindow()}>
            <AlertTriangle size={17} color="#ffc857" />
          </button>
        )}
        <button
          className="tb"
          title={`${paused ? "Resume" : "Pause"} (${sc ? prettyShortcut(sc.pause) : ""})`}
          aria-label={paused ? "Resume" : "Pause"}
          onClick={() => (paused ? api.resumeRecording() : api.pauseRecording())}
        >
          {paused ? <Play size={17} fill="currentColor" /> : <Pause size={17} fill="currentColor" />}
        </button>
        {session.hasMicrophone && (
          <button
            className={`tb ${session.micMuted ? "off" : ""}`}
            title={`${session.micMuted ? "Unmute" : "Mute"} microphone (${sc ? prettyShortcut(sc.mute) : ""})`}
            aria-label={session.micMuted ? "Unmute microphone" : "Mute microphone"}
            aria-pressed={session.micMuted}
            onClick={() => api.setMicMuted(!session.micMuted)}
          >
            {session.micMuted ? <MicOff size={17} /> : <Mic size={17} />}
          </button>
        )}
        {session.hasCamera && (
          <>
            <button
              className={`tb ${comp.cameraVisible ? "" : "off"}`}
              title={`${comp.cameraVisible ? "Hide" : "Show"} camera — it keeps recording so you can bring it back later (${sc ? prettyShortcut(sc.camera) : ""})`}
              aria-label={comp.cameraVisible ? "Hide camera" : "Show camera"}
              aria-pressed={!comp.cameraVisible}
              onClick={() => api.setComposition({ ...comp, cameraVisible: !comp.cameraVisible })}
            >
              {comp.cameraVisible ? <Camera size={17} /> : <CameraOff size={17} />}
            </button>
            <button
              className={`tb ${panel ? "on" : ""}`}
              title="Layout and preview of the final video"
              aria-label="Layout"
              aria-expanded={panel}
              onClick={() => setPanel((p) => !p)}
            >
              <LayoutPanelLeft size={17} />
            </button>
          </>
        )}
        {session.canDraw && (
          <button
            className={`tb ${session.drawing ? "on" : ""}`}
            title={`${session.drawing ? "Stop drawing" : "Draw on screen"} (${sc ? prettyShortcut(sc.draw) : ""}${settings?.drawMode === "hold" ? ", hold" : ""})`}
            aria-label={session.drawing ? "Stop drawing" : "Draw on screen"}
            aria-pressed={session.drawing}
            onClick={() => api.setDrawing(!session.drawing)}
          >
            <Pen size={17} />
          </button>
        )}
        {session.canClear && (
          <button className="tb" title="Clear drawings" aria-label="Clear drawings" onClick={() => api.clearInk()}>
            <Eraser size={17} />
          </button>
        )}
        <div className="sep" />
        <button className="stop" onClick={() => api.stopRecording()} title={`Stop and save (${sc ? prettyShortcut(sc.record) : ""})`}>
          <i /> Stop
        </button>
      </div>
    </div>
  );
}

