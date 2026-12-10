// Typed wrappers over Tauri commands. Types come from Rust via ts-rs (src/bindings).
import { invoke, convertFileSrc } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type { AppInfo } from "../bindings/AppInfo";
import type { AppError } from "../bindings/AppError";
import type { Settings } from "../bindings/Settings";
import type { Permissions } from "../bindings/Permissions";
import type { PermissionKind } from "../bindings/PermissionKind";
import type { PermissionRequestResult } from "../bindings/PermissionRequestResult";
import type { Sources } from "../bindings/Sources";
import type { ScreenSource } from "../bindings/ScreenSource";
import type { SessionSnapshot } from "../bindings/SessionSnapshot";
import type { Composition } from "../bindings/Composition";
import type { ProjectSummary } from "../bindings/ProjectSummary";
import type { ProjectDetail } from "../bindings/ProjectDetail";
import type { Edits } from "../bindings/Edits";
import type { RenderPlan } from "../bindings/RenderPlan";
import type { ExportUpdate } from "../bindings/ExportUpdate";
import type { InkStrokeInput } from "../bindings/InkStrokeInput";
import type { InkLayout } from "../bindings/InkLayout";
import type { Script } from "../bindings/Script";

export function isAppError(e: unknown): e is AppError {
  return typeof e === "object" && e !== null && "code" in e && "message" in e;
}

export function errorMessage(e: unknown): string {
  if (isAppError(e)) return e.message;
  if (e instanceof Error) return e.message;
  return String(e);
}

export const api = {
  appInfo: () => invoke<AppInfo>("app_info"),
  updateSettings: (settings: Settings) => invoke<string[]>("update_settings", { settings }),
  checkPermissions: () => invoke<Permissions>("check_permissions"),
  requestPermission: (kind: PermissionKind) => invoke<PermissionRequestResult>("request_permission", { kind }),
  openPermissionSettings: (kind: PermissionKind) => invoke<void>("open_permission_settings", { kind }),
  relaunch: () => invoke<void>("relaunch"),
  listSources: () => invoke<Sources>("list_sources"),
  sourceThumbnail: (source: ScreenSource) => invoke<string>("source_thumbnail", { source }),
  setCameraPreview: (visible: boolean) => invoke<void>("set_camera_preview", { visible }),
  setMicMeter: (deviceId: string | null) => invoke<void>("set_mic_meter", { deviceId }),
  sessionSnapshot: () => invoke<SessionSnapshot>("session_snapshot"),
  startRecording: () => invoke<void>("start_recording"),
  cancelCountdown: () => invoke<void>("cancel_countdown"),
  pauseRecording: () => invoke<void>("pause_recording"),
  resumeRecording: () => invoke<void>("resume_recording"),
  stopRecording: () => invoke<string>("stop_recording"),
  setMicMuted: (muted: boolean) => invoke<void>("set_mic_muted", { muted }),
  setComposition: (composition: Composition) => invoke<void>("set_composition", { composition }),
  setDrawing: (on: boolean) => invoke<void>("set_drawing", { on }),
  addInkStroke: (stroke: InkStrokeInput) => invoke<void>("add_ink_stroke", { stroke }),
  clearInk: () => invoke<void>("clear_ink"),
  inkLayout: () => invoke<InkLayout>("ink_layout"),
  readScriptFile: (path: string) => invoke<string>("read_script_file", { path }),
  parseScript: (text: string, wpm: number) => invoke<Script>("parse_script", { text, wpm }),
  prompterScript: () => invoke<Script>("prompter_script"),
  prompterStep: (step: 1 | -1) => invoke<void>("prompter_step", { step }),
  setPrompterVisible: (visible: boolean) => invoke<void>("set_prompter_visible", { visible }),
  setPrompterFrame: (x: number, y: number, w: number, h: number) => invoke<void>("set_prompter_frame", { x, y, w, h }),
  dismissSession: () => invoke<void>("dismiss_session"),
  listProjects: () => invoke<ProjectSummary[]>("list_projects"),
  getProject: (dir: string) => invoke<ProjectDetail>("get_project", { dir }),
  saveEdits: (dir: string, edits: Edits) => invoke<ProjectDetail>("save_edits", { dir, edits }),
  previewPlan: (dir: string, edits: Edits) => invoke<RenderPlan>("preview_plan", { dir, edits }),
  renameProject: (dir: string, title: string) => invoke<void>("rename_project", { dir, title }),
  recoverProject: (dir: string) => invoke<void>("recover_project", { dir }),
  trashProject: (dir: string) => invoke<void>("trash_project", { dir }),
  exportProject: (dir: string, destination?: string) => invoke<string>("export_project", { dir, destination: destination ?? null }),
  cancelExport: (jobId: string) => invoke<void>("cancel_export", { jobId }),
  revealPath: (path: string) => invoke<void>("reveal_path", { path }),
  showMainWindow: () => invoke<void>("show_main_window"),
};

// Media is served by the app's loopback server (see src-tauri/src/media.rs); the asset
// protocol is only a fallback before app info has loaded.
let mediaBase: string | null = null;
export const setMediaBase = (base: string | null) => {
  mediaBase = base;
};
export const fileUrl = (path: string) => (mediaBase ? `${mediaBase}/${encodeURIComponent(path)}` : convertFileSrc(path));

export type Navigate = { route: "review" | "library" | "recorder"; dir?: string | null };

export const events = {
  session: (cb: (s: SessionSnapshot) => void): Promise<UnlistenFn> => listen<SessionSnapshot>("session", (e) => cb(e.payload)),
  settings: (cb: (s: Settings) => void): Promise<UnlistenFn> => listen<Settings>("settings", (e) => cb(e.payload)),
  micLevel: (cb: (l: { peakDb: number; rmsDb: number }) => void): Promise<UnlistenFn> =>
    listen<{ peakDb: number; rmsDb: number }>("mic-level", (e) => cb(e.payload)),
  navigate: (cb: (n: Navigate) => void): Promise<UnlistenFn> => listen<Navigate>("navigate", (e) => cb(e.payload)),
  exportUpdate: (cb: (u: ExportUpdate) => void): Promise<UnlistenFn> => listen<ExportUpdate>("export", (e) => cb(e.payload)),
  helperExited: (cb: () => void): Promise<UnlistenFn> => listen("helper-exited", () => cb()),
  inkCleared: (cb: () => void): Promise<UnlistenFn> => listen("ink-cleared", () => cb()),
};
