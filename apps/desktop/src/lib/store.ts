import { create } from "zustand";
import { api, errorMessage, events, setMediaBase } from "./api";
import type { AppInfo } from "../bindings/AppInfo";
import type { Settings } from "../bindings/Settings";
import type { Permissions } from "../bindings/Permissions";
import type { Sources } from "../bindings/Sources";
import type { SessionSnapshot } from "../bindings/SessionSnapshot";

type State = {
  info: AppInfo | null;
  settings: Settings | null;
  permissions: Permissions | null;
  sources: Sources | null;
  session: SessionSnapshot | null;
  /** performance.now() when `session` arrived, to tick the timer locally. */
  sessionAt: number;
  bootError: string | null;
  init: () => Promise<void>;
  refreshPermissions: () => Promise<Permissions | null>;
  refreshSources: () => Promise<void>;
  saveSettings: (patch: Partial<Settings>) => Promise<string[]>;
};

let listening = false;

export const useApp = create<State>((set, get) => ({
  info: null,
  settings: null,
  permissions: null,
  sources: null,
  session: null,
  sessionAt: 0,
  bootError: null,

  init: async () => {
    if (!listening) {
      listening = true;
      void events.session((s) => set({ session: s, sessionAt: performance.now() }));
      void events.settings((s) => set({ settings: s }));
    }
    try {
      const info = await api.appInfo();
      setMediaBase(info.mediaBase);
      set({ info, settings: info.settings, bootError: info.helperError?.message ?? null });
      const session = await api.sessionSnapshot();
      set({ session, sessionAt: performance.now() });
      if (!info.helperError) await get().refreshPermissions();
    } catch (e) {
      set({ bootError: errorMessage(e) });
    }
  },

  refreshPermissions: async () => {
    try {
      const permissions = await api.checkPermissions();
      set({ permissions });
      return permissions;
    } catch (e) {
      set({ bootError: errorMessage(e) });
      return null;
    }
  },

  refreshSources: async () => {
    try {
      const sources = await api.listSources();
      set({ sources });
      // Fill sensible defaults for anything not chosen yet (or no longer present).
      const s = get().settings;
      if (!s) return;
      const patch: Partial<Settings> = {};
      const src = s.screenSource;
      const srcValid =
        src &&
        (src.kind === "display"
          ? sources.displays.some((d) => d.id === src.id)
          : sources.windows.some((w) => w.id === src.id));
      if (!srcValid) {
        const main = sources.displays.find((d) => d.isMain) ?? sources.displays[0];
        if (main) patch.screenSource = { kind: "display", id: main.id };
      }
      if (!s.cameraId || !sources.cameras.some((c) => c.id === s.cameraId)) {
        const cam = sources.cameras.find((c) => c.isDefault) ?? sources.cameras[0];
        patch.cameraId = cam?.id ?? null;
      }
      if (!s.microphoneId || !sources.microphones.some((m) => m.id === s.microphoneId)) {
        const mic = sources.microphones.find((m) => m.isDefault) ?? sources.microphones[0];
        patch.microphoneId = mic?.id ?? null;
      }
      if (Object.keys(patch).length) await get().saveSettings(patch);
    } catch (e) {
      set({ bootError: errorMessage(e) });
    }
  },

  saveSettings: async (patch) => {
    const cur = get().settings;
    if (!cur) return [];
    const next = { ...cur, ...patch };
    set({ settings: next });
    return api.updateSettings(next);
  },
}));

/** Live recorded time, ticking locally between snapshots. */
export function liveActiveNanos(session: SessionSnapshot | null, sessionAt: number, now: number): number {
  if (!session) return 0;
  if (session.phase !== "recording") return session.activeNanos;
  return session.activeNanos + (now - sessionAt) * 1e6;
}
