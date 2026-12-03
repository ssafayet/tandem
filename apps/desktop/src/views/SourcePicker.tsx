import { useEffect, useState } from "react";
import { AppWindow, Monitor, RefreshCw } from "lucide-react";
import { api, fileUrl } from "../lib/api";
import { useApp } from "../lib/store";
import { Modal, Segmented } from "../components/controls";
import type { ScreenSource } from "../bindings/ScreenSource";

const key = (s: ScreenSource) => `${s.kind}:${s.id}`;
const thumbCache = new Map<string, string>();

export function Thumb({ source, icon }: { source: ScreenSource; icon?: "display" | "window" }) {
  const [url, setUrl] = useState<string | null>(thumbCache.get(key(source)) ?? null);
  useEffect(() => {
    let live = true;
    api
      .sourceThumbnail(source)
      .then((path) => {
        const u = `${fileUrl(path)}?v=${Date.now()}`;
        thumbCache.set(key(source), u);
        if (live) setUrl(u);
      })
      .catch(() => {});
    return () => {
      live = false;
    };
  }, [source.kind, source.id]);
  return (
    <div className="thumb">
      {url ? <img src={url} alt="" draggable={false} /> : icon === "window" ? <AppWindow size={20} /> : <Monitor size={20} />}
    </div>
  );
}

export function SourcePicker({ onClose }: { onClose: () => void }) {
  const { sources, settings, saveSettings, refreshSources } = useApp();
  const [tab, setTab] = useState<"display" | "window">(settings?.screenSource?.kind ?? "display");
  useEffect(() => {
    void refreshSources();
  }, [refreshSources]);
  const current = settings?.screenSource;
  const pick = async (s: ScreenSource) => {
    await saveSettings({ screenSource: s });
    onClose();
  };

  return (
    <Modal
      title="Choose what to record"
      onClose={onClose}
      actions={
        <button className="btn ghost icon" title="Refresh" aria-label="Refresh sources" onClick={() => refreshSources()}>
          <RefreshCw size={15} />
        </button>
      }
    >
      <Segmented
        label="Source type"
        value={tab}
        onChange={setTab}
        options={[
          { value: "display", label: <><Monitor size={14} /> Displays</> },
          { value: "window", label: <><AppWindow size={14} /> Windows</> },
        ]}
      />
      <div className="picker-grid" role="radiogroup" aria-label={tab === "display" ? "Displays" : "Windows"}>
        {tab === "display" &&
          sources?.displays.map((d) => {
            const s: ScreenSource = { kind: "display", id: d.id };
            return (
              <button key={d.id} className="picker-item" role="radio" aria-checked={current?.kind === "display" && current.id === d.id} onClick={() => pick(s)}>
                <Thumb source={s} />
                <span className="name">{d.name}</span>
                <span className="row-sub">{d.pixelWidth} × {d.pixelHeight}{d.isMain ? " · Main" : ""}</span>
              </button>
            );
          })}
        {tab === "window" &&
          sources?.windows.map((w) => {
            const s: ScreenSource = { kind: "window", id: w.id };
            return (
              <button key={w.id} className="picker-item" role="radio" aria-checked={current?.kind === "window" && current.id === w.id} onClick={() => pick(s)}>
                <Thumb source={s} icon="window" />
                <span className="name" title={w.title}>{w.title}</span>
                <span className="row-sub">{w.appName}</span>
              </button>
            );
          })}
      </div>
      {tab === "window" && sources && sources.windows.length === 0 && <p className="muted">No windows are open on screen.</p>}
      <p className="faint" style={{ fontSize: 12 }}>
        Tandem's own windows and camera bubble are never captured. Minimized windows can't be recorded.
      </p>
    </Modal>
  );
}
