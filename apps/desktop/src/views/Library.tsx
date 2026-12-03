import { useEffect, useState } from "react";
import { ask } from "@tauri-apps/plugin-dialog";
import { AlertTriangle, FolderOpen, LifeBuoy, Trash2, Video } from "lucide-react";
import { api, errorMessage, fileUrl } from "../lib/api";
import { formatDate, formatDuration } from "../lib/format";
import type { ProjectSummary } from "../bindings/ProjectSummary";

function Poster({ p }: { p: ProjectSummary }) {
  const screen = p.manifest.tracks.find((t) => t.kind === "screen" && t.file) ?? p.manifest.tracks.find((t) => t.kind === "camera" && t.file);
  const src = screen?.file ? `${fileUrl(`${p.dir}/${screen.file}`)}#t=0.5` : null;
  return (
    <div className="poster">
      {src ? <video src={src} muted preload="metadata" playsInline /> : <div className="empty" style={{ padding: 0, height: "100%" }}><Video size={22} /></div>}
      <span className="dur">{formatDuration(p.manifest.durationNanos)}</span>
    </div>
  );
}

export function Library({ onOpen, recordingsDir }: { onOpen: (dir: string) => void; recordingsDir?: string }) {
  const [items, setItems] = useState<ProjectSummary[] | null>(null);
  const [error, setError] = useState<string | null>(null);

  const load = () => api.listProjects().then(setItems).catch((e) => setError(errorMessage(e)));
  useEffect(() => {
    void load();
    window.addEventListener("focus", load);
    return () => window.removeEventListener("focus", load);
  }, []);

  async function remove(p: ProjectSummary) {
    const ok = await ask(`Move “${p.manifest.title}” to the Trash? Videos you already exported elsewhere are not affected.`, {
      title: "Move to Trash",
      kind: "warning",
      okLabel: "Move to Trash",
    });
    if (!ok) return;
    try {
      await api.trashProject(p.dir);
      await load();
    } catch (e) {
      setError(errorMessage(e));
    }
  }

  async function recover(p: ProjectSummary) {
    try {
      await api.recoverProject(p.dir);
      onOpen(p.dir);
    } catch (e) {
      setError(errorMessage(e));
    }
  }

  if (!items) return <div className="empty"><p>Loading…</p></div>;

  return (
    <div className="content">
      <div className="hstack">
        <h1 className="grow">Recordings</h1>
        {recordingsDir && (
          <button className="btn ghost" onClick={() => api.revealPath(recordingsDir)}><FolderOpen size={15} /> Open folder</button>
        )}
      </div>
      {error && <div className="notice error"><AlertTriangle size={16} /><span>{error}</span></div>}
      {items.length === 0 ? (
        <div className="empty">
          <Video size={28} />
          <h2>No recordings yet</h2>
          <p>Your recordings will appear here, saved in {recordingsDir}.</p>
        </div>
      ) : (
        <div className="library-grid">
          {items.map((p) => (
            <div key={p.dir} className="card rec-card" role="button" tabIndex={0} onClick={() => (p.interrupted ? recover(p) : onOpen(p.dir))} onKeyDown={(e) => e.key === "Enter" && onOpen(p.dir)}>
              <Poster p={p} />
              <div className="meta">
                <div className="hstack">
                  <span className="row-title grow" style={{ overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>{p.manifest.title}</span>
                  <button className="btn ghost icon" aria-label="Move to Trash" title="Move to Trash" onClick={(e) => { e.stopPropagation(); void remove(p); }}>
                    <Trash2 size={14} />
                  </button>
                </div>
                <div className="hstack">
                  <span className="row-sub grow">{formatDate(p.manifest.createdAt)}</span>
                  {p.interrupted && <span className="badge bad"><LifeBuoy size={11} /> Recover</span>}
                  {p.manifest.state === "recovered" && <span className="badge">Recovered</span>}
                  {p.manifest.exports.length > 0 && <span className="badge accent">Exported</span>}
                </div>
              </div>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
