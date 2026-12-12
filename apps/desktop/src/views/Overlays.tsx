import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { AlertTriangle, Camera, CameraOff, Eraser, LayoutPanelLeft, Mic, MicOff, Pause, Pen, Play, ScrollText } from "lucide-react";
import { api, events } from "../lib/api";
import { liveActiveNanos, useApp } from "../lib/store";
import { formatDuration, prettyShortcut } from "../lib/format";
import { applyChoice, choiceOf, LayoutPicker } from "../components/controls";
import { CompositionPreview } from "../components/CompositionPreview";
import { RollingTime, Tb, useMicLevel, usePresence, useSpotlight } from "../components/toolbarFx";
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
  const [entering, setEntering] = useState(true);
  const [stopping, setStopping] = useState(false);
    const pill = useSpotlight<HTMLDivElement>();
  const mic = useMicLevel(session?.hasMicrophone ? events.micLevel : null, !!session?.micMuted);
  useEffect(() => {
    let raf = 0;
    const loop = () => {
      setNow(performance.now());
      raf = requestAnimationFrame(loop);
    };
    raf = requestAnimationFrame(loop);
    return () => cancelAnimationFrame(raf);
  }, []);
  // The entrance plays once, from when the toolbar first has a session to show.
  const hasSession = !!session;
  useEffect(() => {
    if (!hasSession) return;
    const t = setTimeout(() => setEntering(false), 400);
    return () => clearTimeout(t);
  }, [hasSession]);

  // Buttons that come and go animate out instead of vanishing.
  const warning = usePresence(!!session?.warning);
  const clear = usePresence(!!session?.canClear);
  const lastWarning = useRef<string | null>(null);
  if (session?.warning) lastWarning.current = session.warning;

  if (!session) return null;
  const paused = session.phase === "paused";
  const active = liveActiveNanos(session, sessionAt, now);
  const comp = session.composition;
  const sc = settings?.shortcuts;
  const warningText = session.warning ?? lastWarning.current ?? "";

  return (
    <div className="toolbar-wrap">
      {panel && session.hasCamera && <LayoutPanel comp={comp} onClose={() => setPanel(false)} />}
      <div
        ref={pill}
        className={`toolbar ${entering ? "entering" : ""} ${paused ? "paused" : ""} ${stopping ? "stopping" : ""}`}
        role="toolbar"
        aria-label="Recording controls"
      >
        <div className="drag" data-tauri-drag-region title="Drag to move" />
        <div className="status" data-tauri-drag-region aria-live="polite">
          <span className="mark" key={paused ? "p" : "r"}>
            {paused ? (
              <span className="pause-mark" aria-label="Paused"><i /><i /></span>
            ) : (
              <span className="rec-dot" aria-label="Recording" />
            )}
          </span>
          <span className="sr-only">{paused ? "Paused" : "Recording"}</span>
          <RollingTime text={formatDuration(active)} />
        </div>
        {warning.mounted && (
          <Tb className="warn" leaving={warning.leaving} title={warningText} aria-label={warningText} onClick={() => api.showMainWindow()}>
            <AlertTriangle size={17} color="#ffc857" />
          </Tb>
        )}
        <Tb
          fx={paused ? "paused" : "running"}
          title={`${paused ? "Resume" : "Pause"} (${sc ? prettyShortcut(sc.pause) : ""})`}
          aria-label={paused ? "Resume" : "Pause"}
          onClick={() => (paused ? api.resumeRecording() : api.pauseRecording())}
        >
          {paused ? <Play size={17} fill="currentColor" /> : <Pause size={17} fill="currentColor" />}
        </Tb>
        {session.hasMicrophone && (
          <div className={`mic ${session.micMuted ? "muted" : ""}`} ref={mic}>
            <span className="mic-ring" aria-hidden />
            <Tb
              className={session.micMuted ? "off" : ""}
              fx={session.micMuted ? "muted" : "live"}
              title={`${session.micMuted ? "Unmute" : "Mute"} microphone (${sc ? prettyShortcut(sc.mute) : ""})`}
              aria-label={session.micMuted ? "Unmute microphone" : "Mute microphone"}
              aria-pressed={session.micMuted}
              onClick={() => api.setMicMuted(!session.micMuted)}
            >
              {session.micMuted ? <MicOff size={17} /> : <Mic size={17} />}
            </Tb>
          </div>
        )}
        {session.hasCamera && (
          <>
            <Tb
              className={comp.cameraVisible ? "" : "off"}
              fx={comp.cameraVisible ? "shown" : "hidden"}
              title={`${comp.cameraVisible ? "Hide" : "Show"} camera — it keeps recording so you can bring it back later (${sc ? prettyShortcut(sc.camera) : ""})`}
              aria-label={comp.cameraVisible ? "Hide camera" : "Show camera"}
              aria-pressed={!comp.cameraVisible}
              onClick={() => api.setComposition({ ...comp, cameraVisible: !comp.cameraVisible })}
            >
              {comp.cameraVisible ? <Camera size={17} /> : <CameraOff size={17} />}
            </Tb>
            <Tb
              className={panel ? "on" : ""}
              fx={`${panel}`}
              title="Layout and preview of the final video"
              aria-label="Layout"
              aria-expanded={panel}
              onClick={() => setPanel((p) => !p)}
            >
              <LayoutPanelLeft size={17} />
            </Tb>
          </>
        )}
        {session.canDraw && (
          <Tb
            className={session.drawing ? "on" : ""}
            fx={`${session.drawing}`}
            title={`${session.drawing ? "Stop drawing" : "Draw on screen"} (${sc ? prettyShortcut(sc.draw) : ""}${settings?.drawMode === "hold" ? ", hold" : ""})`}
            aria-label={session.drawing ? "Stop drawing" : "Draw on screen"}
            aria-pressed={session.drawing}
            onClick={() => api.setDrawing(!session.drawing)}
          >
            <Pen size={17} />
          </Tb>
        )}
        {clear.mounted && (
          <Tb
            className="clear"
            leaving={clear.leaving}
            title="Clear drawings"
            aria-label="Clear drawings"
            onClick={() => api.clearInk()}
          >
            <Eraser size={17} />
          </Tb>
        )}
        {session.hasPrompter && (
          <Tb
            className={session.prompterVisible ? "on" : ""}
            fx={`${session.prompterVisible}`}
            title={session.prompterVisible ? "Hide the script" : "Show the script"}
            aria-label={session.prompterVisible ? "Hide script" : "Show script"}
            aria-pressed={session.prompterVisible}
            onClick={() => api.setPrompterVisible(!session.prompterVisible)}
          >
            <ScrollText size={17} />
          </Tb>
        )}
        <div className="sep" />
        <button
          className="stop"
          onClick={() => {
            setStopping(true);
            setTimeout(() => setStopping(false), 1500);
            void api.stopRecording();
          }}
          title={`Stop and save (${sc ? prettyShortcut(sc.record) : ""})`}
        >
          <i /> Stop
        </button>
      </div>
    </div>
  );
}
