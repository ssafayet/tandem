export function formatDuration(nanos: number): string {
  const total = Math.max(0, Math.floor(nanos / 1e9));
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  const mm = h > 0 ? String(m).padStart(2, "0") : String(m);
  return `${h > 0 ? `${h}:` : ""}${mm}:${String(s).padStart(2, "0")}`;
}

export function formatPrecise(nanos: number): string {
  const tenths = Math.floor((Math.max(0, nanos) / 1e8) % 10);
  return `${formatDuration(nanos)}.${tenths}`;
}

export function formatDate(iso: string): string {
  const d = new Date(iso);
  return d.toLocaleString(undefined, { month: "short", day: "numeric", hour: "numeric", minute: "2-digit" });
}

export const isMac = navigator.userAgent.includes("Mac");

/** What the system file browser is called. */
export const fileManager = isMac ? "Finder" : "File Explorer";

/** "Alt+Shift+R" → "⌥⇧R" on macOS, unchanged elsewhere. */
export function prettyShortcut(accel: string): string {
  if (!isMac) return accel.replace(/\+/g, " + ");
  const map: Record<string, string> = {
    alt: "⌥", option: "⌥", shift: "⇧", cmd: "⌘", command: "⌘", super: "⌘",
    commandorcontrol: "⌘", cmdorctrl: "⌘", ctrl: "⌃", control: "⌃",
  };
  return accel.split("+").map((p) => map[p.trim().toLowerCase()] ?? p.trim().toUpperCase()).join("");
}
