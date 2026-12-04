import React, { useEffect, useState } from "react";
import ReactDOM from "react-dom/client";
import { getCurrentWindow, LogicalSize } from "@tauri-apps/api/window";
import { AlertTriangle, ChevronLeft, Film, Settings as Gear } from "lucide-react";
import mark from "./assets/mark.svg";
import "./styles.css";
import { api, events } from "./lib/api";
import { useApp } from "./lib/store";
import { isMac } from "./lib/format";
import { usable } from "./lib/permissions";
import { Onboarding } from "./views/Onboarding";
import { Recorder } from "./views/Recorder";
import { Review } from "./views/Review";
import { Library } from "./views/Library";
import { SettingsPanel } from "./views/SettingsPanel";
import { Countdown, Toolbar } from "./views/Overlays";
import { InkOverlay } from "./views/InkOverlay";

// macOS windows draw their content under the title bar; elsewhere the system frame stays.
document.documentElement.dataset.platform = isMac ? "mac" : "other";

type Route = { name: "onboarding" } | { name: "recorder" } | { name: "library" } | { name: "review"; dir: string };

const COMPACT = { w: 440, h: 820 };
const WIDE = { w: 1120, h: 760 };

function resizeFor(route: Route) {
  const size = route.name === "review" || route.name === "library" ? WIDE : COMPACT;
  const win = getCurrentWindow();
  void win.setSize(new LogicalSize(size.w, size.h));
}

function MainApp() {
  const { info, settings, permissions, bootError, init } = useApp();
  const [route, setRoute] = useState<Route | null>(null);
  const [showSettings, setShowSettings] = useState(false);

  useEffect(() => {
    void init();
    const un = events.navigate((n) => {
      if (n.route === "review" && n.dir) setRoute({ name: "review", dir: n.dir });
      else if (n.route === "library") setRoute({ name: "library" });
      else setRoute({ name: "recorder" });
    });
    const unExit = events.helperExited(() => void init());
    return () => {
      void un.then((f) => f());
      void unExit.then((f) => f());
    };
  }, [init]);

  // First route once settings and permissions are known.
  useEffect(() => {
    if (route || !settings || (!permissions && !bootError)) return;
    const screenMissing = settings.mode !== "cameraOnly" && !usable(permissions?.screen);
    setRoute(!settings.onboardingComplete || screenMissing ? { name: "onboarding" } : { name: "recorder" });
  }, [route, settings, permissions, bootError]);

  useEffect(() => {
    if (route) resizeFor(route);
    if (route?.name !== "recorder") void api.setCameraPreview(false).catch(() => {});
  }, [route?.name]);

  if (bootError && !info?.capabilities) {
    return (
      <div className="app">
        <div className="titlebar" data-tauri-drag-region />
        <div className="empty">
          <AlertTriangle size={28} color="var(--rec)" />
          <h2>Tandem couldn't start its recorder</h2>
          <p>{bootError}</p>
          <button className="btn primary" onClick={() => init()}>Try again</button>
        </div>
      </div>
    );
  }
  if (!route) return <div className="app"><div className="titlebar" data-tauri-drag-region /></div>;

  const back = route.name === "review" || route.name === "library";
  return (
    <div className="app">
      <div className="titlebar" data-tauri-drag-region>
        {back ? (
          <button className="btn ghost" onClick={() => setRoute(route.name === "review" ? { name: "library" } : { name: "recorder" })}>
            <ChevronLeft size={16} /> {route.name === "review" ? "Recordings" : "Record"}
          </button>
        ) : (
          <span className="title" data-tauri-drag-region><img src={mark} width={18} height={18} alt="" /> Tandem</span>
        )}
        <span className="spacer" data-tauri-drag-region />
        {route.name !== "onboarding" && (
          <>
            {route.name !== "library" && (
              <button className="btn ghost icon" title="Recordings" aria-label="Recordings" onClick={() => setRoute({ name: "library" })}>
                <Film size={16} />
              </button>
            )}
            <button className="btn ghost icon" title="Settings" aria-label="Settings" onClick={() => setShowSettings(true)}>
              <Gear size={16} />
            </button>
          </>
        )}
      </div>
      {route.name === "onboarding" && <Onboarding onDone={() => setRoute({ name: "recorder" })} />}
      {route.name === "recorder" && <Recorder />}
      {route.name === "library" && <Library recordingsDir={info?.recordingsDir} onOpen={(dir) => setRoute({ name: "review", dir })} />}
      {route.name === "review" && <Review key={route.dir} dir={route.dir} />}
      {showSettings && <SettingsPanel onClose={() => setShowSettings(false)} />}
    </div>
  );
}

function OverlayApp({ kind }: { kind: "toolbar" | "countdown" | "ink" }) {
  const init = useApp((s) => s.init);
  useEffect(() => {
    document.body.classList.add("transparent");
    void init();
  }, [init]);
  if (kind === "ink") return <InkOverlay />;
  return kind === "toolbar" ? <Toolbar /> : <Countdown />;
}

const hash = window.location.hash.replace(/^#\/?/, "");
const root = ReactDOM.createRoot(document.getElementById("root")!);
root.render(
  <React.StrictMode>
    {hash === "toolbar" || hash === "countdown" || hash === "ink" ? <OverlayApp kind={hash} /> : <MainApp />}
  </React.StrictMode>,
);
