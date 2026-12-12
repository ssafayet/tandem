import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { save } from "@tauri-apps/plugin-dialog";
import { AlertTriangle, Check, Copy, Download, FolderOpen, Highlighter, Pause, Pen, Play, Undo2 } from "lucide-react";
import { api, errorMessage, events, fileUrl } from "../lib/api";
import { cameraRectAt, drawFrame } from "../lib/render";
import { fileManager, formatDuration, formatPrecise, isMac } from "../lib/format";
import { applyChoice, choiceOf, LayoutPicker, Segmented, Switch } from "../components/controls";
import type { ProjectDetail } from "../bindings/ProjectDetail";
import type { Edits } from "../bindings/Edits";
import type { RenderPlan } from "../bindings/RenderPlan";
import type { Composition } from "../bindings/Composition";

type ExportState = { jobId: string; fraction: number; path?: string | null; error?: string | null; done: boolean };

/** Index of the composition event in force at source time t. */
function eventIndexAt(edits: Edits, t: number): number {
  let idx = 0;
  edits.events.forEach((e, i) => {
    if (e.atNanos <= t) idx = i;
  });
  return idx;
}

export function Review({ dir }: { dir: string }) {
  const [detail, setDetail] = useState<ProjectDetail | null>(null);
  const [edits, setEdits] = useState<Edits | null>(null);
  const [plan, setPlan] = useState<RenderPlan | null>(null); // untrimmed, for preview
  const [history, setHistory] = useState<Edits[]>([]);
  const [title, setTitle] = useState("");
  const [t, setT] = useState(0);
  const [playing, setPlaying] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [exp, setExp] = useState<ExportState | null>(null);
  const [copied, setCopied] = useState(false);
  const [dragging, setDragging] = useState(false);

  const canvasRef = useRef<HTMLCanvasElement>(null);
  const screenRef = useRef<HTMLVideoElement>(null);
  const cameraRef = useRef<HTMLVideoElement>(null);
  const micRef = useRef<HTMLAudioElement>(null);
  const sysRef = useRef<HTMLAudioElement>(null);
  const clock = useRef({ t: 0, wall: 0, playing: false });
  const planRef = useRef<RenderPlan | null>(null);
  planRef.current = plan;

  const duration = detail?.manifest.durationNanos ?? 0;
  const trim = edits?.trim ?? { startNanos: 0, endNanos: duration };

  // Load.
  useEffect(() => {
    let live = true;
    api
      .getProject(dir)
      .then(async (d) => {
        if (!live) return;
        setDetail(d);
        setEdits(d.edits);
        setTitle(d.manifest.title);
        setPlan(await api.previewPlan(dir, { ...d.edits, trim: null }));
      })
      .catch((e) => setError(errorMessage(e)));
    return () => {
      live = false;
    };
  }, [dir]);

  // Export progress for this project.
  useEffect(() => {
    const un = events.exportUpdate((u) => {
      if (u.projectDir !== dir) return;
      setExp({ jobId: u.jobId, fraction: u.fraction, path: u.path, error: u.error?.message, done: u.done });
    });
    return () => void un.then((f) => f());
  }, [dir]);

  const media = useCallback(
    () => [screenRef.current, cameraRef.current, micRef.current, sysRef.current].filter(Boolean) as HTMLMediaElement[],
    [],
  );

  // Gains follow edits live.
  useEffect(() => {
    if (!edits) return;
    if (micRef.current) micRef.current.volume = Math.min(1, edits.audio.microphoneGain);
    if (sysRef.current) sysRef.current.volume = Math.min(1, edits.audio.systemAudioGain);
  }, [edits?.audio.microphoneGain, edits?.audio.systemAudioGain]);

  // Render loop: wall clock is the master; media elements are nudged back when they drift.
  useEffect(() => {
    let raf = 0;
    const loop = () => {
      const c = clock.current;
      let now = c.t;
      if (c.playing) {
        now = c.t + (performance.now() - c.wall) * 1e6;
        const end = edits?.trim?.endNanos ?? duration;
        if (now >= end) {
          now = end;
          c.playing = false;
          setPlaying(false);
          media().forEach((m) => m.pause());
        }
        for (const m of media()) {
          if (Math.abs(m.currentTime - now / 1e9) > 0.12 && m.readyState > 0) m.currentTime = now / 1e9;
        }
      }
      setT(now);
      const ctx = canvasRef.current?.getContext("2d");
      if (ctx && planRef.current) drawFrame(ctx, planRef.current, now, { screen: screenRef.current, camera: cameraRef.current });
      raf = requestAnimationFrame(loop);
    };
    raf = requestAnimationFrame(loop);
    return () => cancelAnimationFrame(raf);
  }, [duration, edits?.trim?.endNanos, media]);

  function seek(nanos: number) {
    const v = Math.max(0, Math.min(duration, nanos));
    clock.current = { ...clock.current, t: v, wall: performance.now() };
    for (const m of media()) if (m.readyState > 0) m.currentTime = v / 1e9;
    if (!clock.current.playing) setT(v);
  }

  function togglePlay() {
    const c = clock.current;
    if (c.playing) {
      clock.current = { t: c.t + (performance.now() - c.wall) * 1e6, wall: performance.now(), playing: false };
      media().forEach((m) => m.pause());
      setPlaying(false);
    } else {
      let start = c.t;
      if (start >= trim.endNanos - 1e7 || start < trim.startNanos) start = trim.startNanos;
      seek(start);
      clock.current = { t: start, wall: performance.now(), playing: true };
      media().forEach((m) => void m.play().catch(() => {}));
      setPlaying(true);
    }
  }

  // Keyboard: space plays, ⌘Z undoes.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.target as HTMLElement)?.tagName === "INPUT") return;
      if (e.code === "Space") {
        e.preventDefault();
        togglePlay();
      } else if ((e.metaKey || e.ctrlKey) && e.key === "z") {
        e.preventDefault();
        undo();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  });

  // Autosave edits (debounced) and refresh the preview plan immediately.
  const saveTimer = useRef<number | undefined>(undefined);
  const planReq = useRef(0);
  function change(next: Edits, opts: { record?: boolean } = {}) {
    if (!edits) return;
    if (opts.record !== false) setHistory((h) => [...h.slice(-49), edits]);
    setEdits(next);
    const req = ++planReq.current;
    api.previewPlan(dir, { ...next, trim: null }).then((p) => req === planReq.current && setPlan(p)).catch(() => {});
    window.clearTimeout(saveTimer.current);
    saveTimer.current = window.setTimeout(() => {
      api.saveEdits(dir, next).then((d) => setDetail(d)).catch((e) => setError(errorMessage(e)));
    }, 350);
  }

  function undo() {
    setHistory((h) => {
      const prev = h[h.length - 1];
      if (prev) change(prev, { record: false });
      return h.slice(0, -1);
    });
  }

  const idx = edits ? eventIndexAt(edits, t) : 0;
  const comp = edits?.events[idx]?.composition ?? edits?.base;
  const sectionStart = edits?.events[idx]?.atNanos ?? 0;
  const sectionEnd = edits?.events[idx + 1]?.atNanos ?? duration;
  const multiSection = (edits?.events.length ?? 0) > 1;
  const hasCamera = !!detail?.files.camera;
  const hasScreen = !!detail?.files.screen;

  function setComp(patch: Partial<Composition>, opts?: { record?: boolean }) {
    if (!edits || !comp) return;
    const nextComp = { ...comp, ...patch };
    const events = edits.events.length ? [...edits.events] : [{ atNanos: 0, composition: nextComp }];
    events[idx] = { ...events[idx], composition: nextComp };
    change({ ...edits, events, base: idx === 0 ? nextComp : edits.base }, opts);
  }

  function applyToWhole() {
    if (!edits || !comp) return;
    change({ ...edits, base: comp, events: [{ atNanos: 0, composition: comp }] });
  }

  // Drag the camera on the preview.
  const drag = useRef<{ dx: number; dy: number; start: Edits } | null>(null);
  function pointer(e: React.PointerEvent<HTMLCanvasElement>) {
    const canvas = canvasRef.current;
    if (!canvas || !plan || !comp || !edits) return;
    const r = canvas.getBoundingClientRect();
    const x = (e.clientX - r.left) / r.width;
    const y = (e.clientY - r.top) / r.height;
    if (e.type === "pointerdown") {
      const cam = cameraRectAt(plan, t);
      if (!cam || comp.layout !== "bubble" || x < cam.x || x > cam.x + cam.w || y < cam.y || y > cam.y + cam.h) return;
      canvas.setPointerCapture(e.pointerId);
      drag.current = { dx: x - comp.bubble.centerX, dy: y - comp.bubble.centerY, start: edits };
      setDragging(true);
    } else if (e.type === "pointermove" && drag.current) {
      setComp({ bubble: { ...comp.bubble, centerX: x - drag.current.dx, centerY: y - drag.current.dy } }, { record: false });
    } else if (e.type === "pointerup" && drag.current) {
      setHistory((h) => [...h.slice(-49), drag.current!.start]);
      drag.current = null;
      setDragging(false);
    }
  }

  // Trim handles.
  const timelineRef = useRef<HTMLDivElement>(null);
  const trimDrag = useRef<"start" | "end" | "seek" | null>(null);
  const trimStartEdits = useRef<Edits | null>(null);
  function timelinePointer(e: React.PointerEvent<HTMLDivElement>) {
    const el = timelineRef.current;
    if (!el || !edits || duration <= 0) return;
    const r = el.getBoundingClientRect();
    const at = Math.max(0, Math.min(1, (e.clientX - r.left) / r.width)) * duration;
    if (e.type === "pointerdown") {
      el.setPointerCapture(e.pointerId);
      const target = (e.target as HTMLElement).dataset.handle as "start" | "end" | undefined;
      trimDrag.current = target ?? "seek";
      trimStartEdits.current = edits;
      if (!target) seek(at);
    } else if (e.type === "pointermove" && trimDrag.current) {
      if (trimDrag.current === "seek") seek(at);
      else {
        const min = 500_000_000;
        const next =
          trimDrag.current === "start"
            ? { startNanos: Math.min(at, trim.endNanos - min), endNanos: trim.endNanos }
            : { startNanos: trim.startNanos, endNanos: Math.max(at, trim.startNanos + min) };
        change({ ...edits, trim: next }, { record: false });
        seek(trimDrag.current === "start" ? next.startNanos : next.endNanos);
      }
    } else if (e.type === "pointerup") {
      if (trimDrag.current && trimDrag.current !== "seek" && trimStartEdits.current) {
        const start = trimStartEdits.current;
        setHistory((h) => [...h.slice(-49), start]);
      }
      trimDrag.current = null;
    }
  }

  async function doExport(chooseDestination: boolean) {
    setError(null);
    try {
      let dest: string | undefined;
      if (chooseDestination) {
        const picked = await save({ defaultPath: `${title || "Tandem recording"}.mp4`, filters: [{ name: "MP4 video", extensions: ["mp4"] }] });
        if (!picked) return;
        dest = picked;
      }
      if (saveTimer.current) {
        window.clearTimeout(saveTimer.current);
        if (edits) await api.saveEdits(dir, edits);
      }
      const jobId = await api.exportProject(dir, dest);
      setExp({ jobId, fraction: 0, done: false });
    } catch (e) {
      setError(errorMessage(e));
    }
  }

  const pct = (n: number) => `${duration > 0 ? (n / duration) * 100 : 0}%`;
  const markers = useMemo(() => (edits?.events ?? []).filter((e) => e.atNanos > 0).map((e) => e.atNanos), [edits?.events]);

  if (error && !detail) return <div className="empty"><AlertTriangle /><p>{error}</p></div>;
  if (!detail || !edits || !comp) return <div className="empty"><p>Loading…</p></div>;

  const files = detail.files;
  const keptDuration = trim.endNanos - trim.startNanos;

  return (
    <>
      <div className="hstack" style={{ padding: "0 16px 10px" }}>
        <input
          className="title-input grow"
          aria-label="Recording name"
          value={title}
          onChange={(e) => setTitle(e.target.value)}
          onBlur={() => title.trim() && title !== detail.manifest.title && api.renameProject(dir, title).catch((e) => setError(errorMessage(e)))}
          onKeyDown={(e) => e.key === "Enter" && (e.target as HTMLInputElement).blur()}
        />
        <button className="btn ghost" onClick={() => api.revealPath(dir)} title={`Show project in ${fileManager}`}><FolderOpen size={15} /> Reveal</button>
        <button className="btn" onClick={() => doExport(true)} disabled={!!exp && !exp.done}>Export as…</button>
        <button className="btn primary" onClick={() => doExport(false)} disabled={!!exp && !exp.done}><Download size={15} /> Export MP4</button>
      </div>
      {detail.manifest.recoveryNote && (
        <div className="notice warn" style={{ margin: "0 16px 10px" }}><AlertTriangle size={16} /><span>{detail.manifest.recoveryNote}</span></div>
      )}
      <div className="review">
        <div className="stage">
          <div className="player">
            <canvas
              ref={canvasRef}
              width={plan?.width ?? 1920}
              height={plan?.height ?? 1080}
              className={comp.layout === "bubble" && hasCamera ? (dragging ? "draggable dragging" : "draggable") : ""}
              onPointerDown={pointer}
              onPointerMove={pointer}
              onPointerUp={pointer}
              aria-label="Preview. Drag the camera to move it."
            />
          </div>
          <div className="transport">
            <button className="btn icon" onClick={togglePlay} aria-label={playing ? "Pause" : "Play"} title="Play/Pause (Space)">
              {playing ? <Pause size={16} fill="currentColor" /> : <Play size={16} fill="currentColor" />}
            </button>
            <span className="mono faint" style={{ minWidth: 92 }}>{formatPrecise(t)} / {formatDuration(duration)}</span>
            <div className="timeline" ref={timelineRef} onPointerDown={timelinePointer} onPointerMove={timelinePointer} onPointerUp={timelinePointer} role="slider" aria-label="Timeline" aria-valuemin={0} aria-valuemax={duration / 1e9} aria-valuenow={t / 1e9}>
              <div className="kept" style={{ left: pct(trim.startNanos), width: pct(keptDuration) }} />
              <div className="handle" data-handle="start" style={{ left: `calc(${pct(trim.startNanos)} - 6px)` }} title="Trim start" />
              <div className="handle" data-handle="end" style={{ left: `calc(${pct(trim.endNanos)} - 6px)` }} title="Trim end" />
              {markers.map((m) => <div key={m} className="marker" style={{ left: pct(m) }} title="Layout change" />)}
              <div className="playhead" style={{ left: pct(t) }} />
            </div>
            <button className="btn icon ghost" onClick={undo} disabled={!history.length} title={isMac ? "Undo (⌘Z)" : "Undo (Ctrl+Z)"} aria-label="Undo"><Undo2 size={16} /></button>
          </div>
          {exp && (
            <div className="card pad stack" style={{ gap: 8 }}>
              {!exp.done && (
                <div className="hstack">
                  <span className="grow">Exporting… {Math.round(exp.fraction * 100)}%</span>
                  <button className="btn ghost" onClick={() => api.cancelExport(exp.jobId)}>Cancel</button>
                </div>
              )}
              {!exp.done && <div className="progress"><i style={{ width: `${exp.fraction * 100}%` }} /></div>}
              {exp.done && exp.path && (
                <div className="hstack">
                  <Check size={16} color="var(--ok)" />
                  <span className="grow mono" style={{ fontSize: 12, overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }} title={exp.path}>{exp.path}</span>
                  <button className="btn" onClick={async () => { await navigator.clipboard.writeText(exp.path!); setCopied(true); setTimeout(() => setCopied(false), 1500); }}>
                    {copied ? <Check size={14} /> : <Copy size={14} />} {copied ? "Copied" : "Copy path"}
                  </button>
                  <button className="btn primary" onClick={() => api.revealPath(exp.path!)}>Show in {fileManager}</button>
                </div>
              )}
              {exp.done && exp.error && <div className="notice error"><AlertTriangle size={16} /><span>{exp.error}</span></div>}
            </div>
          )}
          {error && <div className="notice error"><AlertTriangle size={16} /><span>{error}</span></div>}
        </div>

        <aside className="side">
          {hasCamera && hasScreen && (
            <div className="section">
              <div className="hstack">
                <h3 className="grow">Layout</h3>
                {multiSection && <span className="faint" style={{ fontSize: 11 }}>{formatDuration(sectionStart)}–{formatDuration(sectionEnd)}</span>}
              </div>
              <LayoutPicker
                value={choiceOf(comp.layout, comp.split.cameraSide)}
                shape={comp.bubble.shape}
                choices={["bubble", "splitRight", "splitLeft", "cameraOnly"]}
                onChange={(c) => {
                  const { layout, side } = applyChoice(c);
                  setComp({ layout, split: side ? { ...comp.split, cameraSide: side } : comp.split });
                }}
              />
              {multiSection && (
                <button className="btn block" onClick={applyToWhole} title="Use this layout from start to finish">
                  Apply to whole video
                </button>
              )}
            </div>
          )}
          {hasCamera && (
            <div className="card pad stack" style={{ gap: 12 }}>
              {hasScreen && (
                <div className="hstack">
                  <span className="grow">Show camera</span>
                  <Switch label="Show camera" checked={comp.cameraVisible} onChange={(v) => setComp({ cameraVisible: v })} />
                </div>
              )}
              {comp.layout === "bubble" && (
                <>
                  <Segmented
                    label="Bubble shape"
                    value={comp.bubble.shape}
                    onChange={(shape) => setComp({ bubble: { ...comp.bubble, shape } })}
                    options={[{ value: "circle", label: "Circle" }, { value: "roundedSquare", label: "Rounded" }]}
                  />
                  <div className="field">
                    <label>Size <span className="mono">{Math.round(comp.bubble.size * 100)}%</span></label>
                    <input type="range" min={0.12} max={0.35} step={0.005} value={comp.bubble.size} onChange={(e) => setComp({ bubble: { ...comp.bubble, size: Number(e.target.value) } })} aria-label="Bubble size" />
                  </div>
                </>
              )}
              {comp.layout === "split" && (
                <div className="field">
                  <label>Camera width <span className="mono">{Math.round(comp.split.cameraFraction * 100)}%</span></label>
                  <input type="range" min={0.25} max={0.4} step={0.005} value={comp.split.cameraFraction} onChange={(e) => setComp({ split: { ...comp.split, cameraFraction: Number(e.target.value) } })} aria-label="Camera width" />
                </div>
              )}
              <div className="field">
                <label>Camera zoom <span className="mono">{comp.cameraCrop.zoom.toFixed(1)}×</span></label>
                <input type="range" min={1} max={2.5} step={0.05} value={comp.cameraCrop.zoom} onChange={(e) => setComp({ cameraCrop: { ...comp.cameraCrop, zoom: Number(e.target.value) } })} aria-label="Camera zoom" />
              </div>
              <div className="hstack">
                <span className="grow">Mirror camera in export</span>
                <Switch label="Mirror camera in export" checked={comp.mirrorCamera} onChange={(v) => setComp({ mirrorCamera: v })} />
              </div>
            </div>
          )}
          {files.screen && detail.ink.length > 0 && (
            <div className="section">
              <h3>Drawings</h3>
              <div className="card pad stack" style={{ gap: 10 }}>
                <div className="hstack">
                  <span className="grow">Show drawings</span>
                  <Switch label="Show drawings" checked={!edits.ink.hidden} onChange={(v) => change({ ...edits, ink: { ...edits.ink, hidden: !v } })} />
                </div>
                {!edits.ink.hidden && (
                  <ul className="ink-list" aria-label="Drawings">
                    {detail.ink.map((k) => {
                      const removed = edits.ink.removed.includes(k.id);
                      const at = k.points[0]?.tNanos ?? 0;
                      return (
                        <li key={k.id} className={removed ? "removed" : ""}>
                          <button className="ink-row" onClick={() => seek(at)} title="Go to this drawing">
                            {k.tool === "pen" ? <Pen size={13} /> : <Highlighter size={13} />}
                            <i className="ink-dot" style={{ background: k.color }} />
                            <span className="mono">{formatDuration(at)}</span>
                          </button>
                          <button
                            className="btn ghost small"
                            onClick={() =>
                              change({
                                ...edits,
                                ink: { ...edits.ink, removed: removed ? edits.ink.removed.filter((id) => id !== k.id) : [...edits.ink.removed, k.id] },
                              })
                            }
                          >
                            {removed ? "Restore" : "Remove"}
                          </button>
                        </li>
                      );
                    })}
                  </ul>
                )}
              </div>
            </div>
          )}
          {(files.microphone || files.systemAudio) && (
            <div className="section">
              <h3>Audio</h3>
              <div className="card pad stack" style={{ gap: 12 }}>
                {files.microphone && (
                  <div className="field">
                    <label>Microphone <span className="mono">{Math.round(edits.audio.microphoneGain * 100)}%</span></label>
                    <input type="range" min={0} max={1.5} step={0.05} value={edits.audio.microphoneGain} onChange={(e) => change({ ...edits, audio: { ...edits.audio, microphoneGain: Number(e.target.value) } })} aria-label="Microphone volume" />
                  </div>
                )}
                {files.systemAudio && (
                  <div className="field">
                    <label>Computer audio <span className="mono">{Math.round(edits.audio.systemAudioGain * 100)}%</span></label>
                    <input type="range" min={0} max={1.5} step={0.05} value={edits.audio.systemAudioGain} onChange={(e) => change({ ...edits, audio: { ...edits.audio, systemAudioGain: Number(e.target.value) } })} aria-label="Computer audio volume" />
                  </div>
                )}
              </div>
            </div>
          )}
          <div className="faint" style={{ fontSize: 12, padding: "0 2px" }}>
            Kept {formatDuration(keptDuration)} of {formatDuration(duration)} · {detail.plan.width}×{detail.plan.height}. Edits save automatically; your original recording is never changed.
          </div>
        </aside>
      </div>

      {files.screen && <video ref={screenRef} src={fileUrl(files.screen)} crossOrigin="anonymous" muted playsInline preload="auto" style={{ display: "none" }} />}
      {files.camera && <video ref={cameraRef} src={fileUrl(files.camera)} crossOrigin="anonymous" muted playsInline preload="auto" style={{ display: "none" }} />}
      {files.microphone && <audio ref={micRef} src={fileUrl(files.microphone)} preload="auto" />}
      {files.systemAudio && <audio ref={sysRef} src={fileUrl(files.systemAudio)} preload="auto" />}
    </>
  );
}
