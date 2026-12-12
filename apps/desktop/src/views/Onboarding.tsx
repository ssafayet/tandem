import { useEffect, useState } from "react";
import { Camera, Check, FolderOpen, Mic, MonitorUp, RotateCw, ShieldCheck } from "lucide-react";
import { open } from "@tauri-apps/plugin-dialog";
import logo from "../assets/logo.svg";
import { api, errorMessage } from "../lib/api";
import { useApp } from "../lib/store";
import { isMac } from "../lib/format";
import { usable } from "../lib/permissions";
import type { PermissionKind } from "../bindings/PermissionKind";
import type { PermissionStatus } from "../bindings/PermissionStatus";

type Step = "welcome" | "permissions" | "folder";

const PERMS: { kind: PermissionKind; title: string; why: string; required: boolean; icon: typeof MonitorUp }[] = [
  { kind: "screen", title: "Screen Recording", why: "Lets Tandem see the display or window you choose. Also covers computer audio.", required: true, icon: MonitorUp },
  { kind: "camera", title: "Camera", why: "Shows your face in the bubble or beside your screen.", required: false, icon: Camera },
  { kind: "microphone", title: "Microphone", why: "Records your voice with the video.", required: false, icon: Mic },
];

function statusLabel(s: PermissionStatus | undefined) {
  switch (s) {
    case "granted":
    case "notRequired":
      return <span className="badge ok"><Check size={12} /> Allowed</span>;
    case "denied":
      return <span className="badge bad">Not allowed</span>;
    case "restricted":
      return <span className="badge bad">Blocked by policy</span>;
    default:
      return <span className="badge">Not asked yet</span>;
  }
}

/** First-run guide. Also shown later whenever the screen permission goes missing. */
export function Onboarding({ onDone }: { onDone: () => void }) {
  const { permissions, refreshPermissions, settings, saveSettings, info } = useApp();
  const [step, setStep] = useState<Step>(settings?.onboardingComplete ? "permissions" : "welcome");
  const [needsRelaunch, setNeedsRelaunch] = useState(false);
  const [busy, setBusy] = useState<PermissionKind | null>(null);
  const [error, setError] = useState<string | null>(null);

  // Re-check whenever the person comes back from System Settings, and gently while visible.
  useEffect(() => {
    if (step !== "permissions") return;
    const check = () => void refreshPermissions();
    window.addEventListener("focus", check);
    const t = window.setInterval(check, 1500);
    return () => {
      window.removeEventListener("focus", check);
      window.clearInterval(t);
    };
  }, [step, refreshPermissions]);

  const status = (k: PermissionKind) => permissions?.[k];
  const allowed = (k: PermissionKind) => usable(status(k));
  const screenOk = allowed("screen");

  async function allow(kind: PermissionKind) {
    setBusy(kind);
    setError(null);
    try {
      const st = status(kind);
      if (st === "denied" || st === "restricted") {
        await api.openPermissionSettings(kind);
      } else {
        const r = await api.requestPermission(kind);
        if (kind === "screen" && r.relaunchRequired && info?.capabilities?.screenPermissionNeedsRelaunch) setNeedsRelaunch(true);
      }
      await refreshPermissions();
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusy(null);
    }
  }

  async function chooseFolder() {
    const dir = await open({ directory: true, multiple: false, defaultPath: info?.recordingsDir, title: "Where should recordings be saved?" });
    if (typeof dir === "string") {
      await saveSettings({ recordingsDir: dir });
      const fresh = await api.appInfo();
      useApp.setState({ info: fresh });
    }
  }

  async function finish() {
    await saveSettings({ onboardingComplete: true });
    onDone();
  }

  async function cameraOnly() {
    await saveSettings({ onboardingComplete: true, mode: "cameraOnly" });
    onDone();
  }

  const stepIndex = step === "welcome" ? 0 : step === "permissions" ? 1 : 2;

  return (
    <div className="onboarding">
      <div className="steps" aria-hidden>
        {[0, 1, 2].map((i) => <i key={i} className={i === stepIndex ? "on" : ""} />)}
      </div>

      {step === "welcome" && (
        <>
          <div className="hero">
            <img src={logo} alt="" />
            <h1>Welcome to Tandem</h1>
            <p className="muted" style={{ maxWidth: 300 }}>
              Record your screen and camera together, arrange them however you like, and export one video.
            </p>
          </div>
          <div className="card pad stack" style={{ gap: 10 }}>
            <div className="hstack"><ShieldCheck size={16} color="var(--accent)" /><span>Everything stays on this computer. No account, no uploads.</span></div>
            <div className="hstack"><MonitorUp size={16} color="var(--accent)" /><span>Camera as a bubble or side by side — change it any time.</span></div>
          </div>
          <div className="spacer" />
          <button className="btn primary lg block" onClick={() => setStep("permissions")} autoFocus>
            Get started
          </button>
        </>
      )}

      {step === "permissions" && (
        <>
          <div className="stack" style={{ textAlign: "center", padding: "8px 0 0" }}>
            <h1>Allow access</h1>
            <p className="muted">
              {isMac
                ? "Your Mac asks once for each. You can change these later in System Settings."
                : "Windows allows these unless they are turned off in Settings → Privacy & security."}
            </p>
          </div>
          <div className="card">
            {PERMS.map(({ kind, title, why, required, icon: Icon }) => {
              const ok = allowed(kind);
              const st = status(kind);
              return (
                <div className="perm" key={kind}>
                  <div className={`perm-icon ${ok ? "ok" : ""}`}><Icon size={18} /></div>
                  <div className="grow stack" style={{ gap: 2 }}>
                    <div className="hstack">
                      <span className="row-title">{title}</span>
                      {required ? <span className="faint" style={{ fontSize: 11 }}>Required</span> : <span className="faint" style={{ fontSize: 11 }}>Optional</span>}
                    </div>
                    <span className="row-sub">{why}</span>
                  </div>
                  {ok ? (
                    statusLabel(st)
                  ) : (
                    <button className="btn primary" disabled={busy !== null || st === "restricted"} onClick={() => allow(kind)}>
                      {st === "denied" ? "Open Settings" : "Allow"}
                    </button>
                  )}
                </div>
              );
            })}
          </div>

          {!screenOk && (needsRelaunch || status("screen") === "denied") && (
            <div className="notice">
              <RotateCw size={16} />
              <div className="grow stack" style={{ gap: 6 }}>
                <span>
                  In <b>System Settings → Privacy &amp; Security → Screen &amp; System Audio Recording</b>, turn on <b>Tandem</b>.
                  macOS applies this after Tandem reopens.
                </span>
                <div className="hstack">
                  <button className="btn" onClick={() => api.openPermissionSettings("screen")}>Open Settings</button>
                  <button className="btn primary" onClick={() => api.relaunch()}>Quit &amp; Reopen</button>
                </div>
              </div>
            </div>
          )}
          {error && <div className="notice error">{error}</div>}

          <div className="spacer" />
          <button className="btn primary lg block" disabled={!screenOk} onClick={() => (settings?.onboardingComplete ? finish() : setStep("folder"))}>
            {screenOk ? "Continue" : "Screen Recording is needed to continue"}
          </button>
          {!screenOk && (
            <button className="btn ghost block" onClick={cameraOnly} title="Use Camera only mode without screen access">
              Skip — I'll only record my camera
            </button>
          )}
        </>
      )}

      {step === "folder" && (
        <>
          <div className="stack" style={{ textAlign: "center", padding: "8px 0 0" }}>
            <h1>Where to save</h1>
            <p className="muted">Recordings are saved here as you record, so nothing is lost if something goes wrong.</p>
          </div>
          <div className="card row" style={{ padding: 12 }}>
            <FolderOpen size={18} color="var(--accent)" />
            <span className="grow mono" style={{ fontSize: 12, overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }} title={info?.recordingsDir}>
              {info?.recordingsDir}
            </span>
            <button className="btn" onClick={chooseFolder}>Change…</button>
          </div>
          <div className="spacer" />
          <button className="btn primary lg block" onClick={finish} autoFocus>
            Start using Tandem
          </button>
        </>
      )}
    </div>
  );
}
