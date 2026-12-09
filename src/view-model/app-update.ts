import type { Status } from "./words";
import type { UpdateStatus } from "../update/desktop-status";
import { desktopUpdateIndicator } from "./updates";

/** The desktop app's own update state (ADR 0034), as its `app_update_state` command returns it. */
export type AppUpdatePhase = "unsupported" | "idle" | "checking" | "upToDate" | "available" | "downloading" | "installing" | "failed";
export type AppUpdateFailureKind = "network" | "signature" | "permission" | "other";
/** Why an updatable app cannot replace itself where it runs: opened from Downloads (translocated) or a read-only volume. */
export type AppUpdateLocation = "translocated" | "readOnly";
export interface AppUpdateState {
  phase: AppUpdatePhase;
  current: string;
  version: string | null;
  notes: string | null;
  received: number;
  total: number | null;
  failure: { kind: AppUpdateFailureKind; message: string } | null;
  checkedAt: number | null;
  channel: "stable" | "nightly";
  auto: boolean;
  downloadPage: string;
  /** Set with phase "unsupported" when the app runs from a place it cannot replace. Older shells omit it. */
  location?: AppUpdateLocation | null;
}
export type AppUpdateAction = "check" | "install";
export interface AppUpdateView extends Status {
  detail: string;
  /** The one primary button, or null while a step runs or when this build cannot update. */
  action: AppUpdateAction | null;
  primary: string | null;
  /** Offer "Download the latest version": the way out when the app cannot replace itself. */
  download: boolean;
  busy: boolean;
}

const PHASES = ["unsupported", "idle", "checking", "upToDate", "available", "downloading", "installing", "failed"];
const KINDS = ["network", "signature", "permission", "other"];

/** Reads the shell's reply. A newer shell may add fields or failure kinds; unknown kinds become "other". */
export function parseAppUpdate(value: unknown): AppUpdateState | null {
  if (!value || typeof value !== "object") return null;
  const v = value as Record<string, unknown>;
  if (typeof v.phase !== "string" || !PHASES.includes(v.phase) || typeof v.current !== "string" || typeof v.downloadPage !== "string") return null;
  const text = (x: unknown) => typeof x === "string" && x ? x : null;
  const count = (x: unknown) => typeof x === "number" && Number.isFinite(x) && x >= 0 ? x : null;
  const failure = v.failure && typeof v.failure === "object" ? v.failure as Record<string, unknown> : null;
  return {
    phase: v.phase as AppUpdatePhase, current: v.current, version: text(v.version), notes: text(v.notes),
    received: count(v.received) ?? 0, total: count(v.total),
    failure: failure ? { kind: KINDS.includes(failure.kind as string) ? failure.kind as AppUpdateFailureKind : "other", message: text(failure.message) ?? "" } : null,
    checkedAt: count(v.checkedAt), channel: v.channel === "nightly" ? "nightly" : "stable", auto: v.auto !== false,
    downloadPage: v.downloadPage,
    ...(v.location === "translocated" || v.location === "readOnly" ? { location: v.location } : {}),
  };
}

const failures: Record<AppUpdateFailureKind, string> = {
  network: "pacer couldn't reach the update server. Check your connection, then try again.",
  signature: "The download didn't pass its signature check, so it was not installed. Try again, or download the latest version.",
  permission: "pacer can't replace itself in the folder it is installed in. Download the latest version and install it by hand.",
  other: "The update couldn't finish. Try again, or download the latest version.",
};

function percent(state: AppUpdateState): string {
  if (!state.total || state.total <= 0) return "Downloading.";
  return `${Math.min(100, Math.max(0, Math.floor(state.received / state.total * 100)))}% downloaded.`;
}

/** `running` is the number of tasks and sessions that will pause and resume around the install. */
export function appUpdateView(state: AppUpdateState, running = 0): AppUpdateView {
  const view = (label: string, tone: Status["tone"], glyph: string, detail: string, action: AppUpdateAction | null, primary: string | null, extra: Partial<AppUpdateView> = {}): AppUpdateView =>
    ({ label, tone, glyph, detail, action, primary, download: false, busy: false, ...extra });
  const pauses = running > 0 ? ` ${running} running task${running === 1 ? " pauses and resumes" : "s pause and resume"} after the update.` : "";
  switch (state.phase) {
    case "unsupported": return state.location
      ? view("Move pacer to Applications", "warn", "!", state.location === "translocated"
        ? "pacer is running from the folder it was downloaded to, where macOS doesn't let it update itself. Quit pacer, move it to your Applications folder and open it again, or download the latest version and install it."
        : "pacer is running from a read-only disk, so it can't update itself. Move it to your Applications folder, or download the latest version and install it.", null, null, { download: true })
      : view("Updates unavailable", "neutral", "?", "This build can't update itself. Download the latest version to update.", null, null, { download: true });
    case "idle": return view("Not checked yet", "neutral", "…", "pacer checks for updates in the background.", "check", "Check for updates");
    case "checking": return view("Checking for updates", "info", "…", "Looking for a new version.", null, null, { busy: true });
    case "upToDate": return view("Up to date", "good", "✓", `pacer ${state.current} is the latest version.`, "check", "Check for updates");
    case "available": return view("Update available", "info", "↓", `pacer ${state.version ?? "update"} is ready to install. The app restarts to finish.${pauses}`, "install", state.version ? `Install ${state.version}` : "Install update");
    // The download stays reachable while a step runs: a step that never ends must not trap the user.
    case "downloading": return view("Downloading update", "info", "↓", `${percent(state)} You can keep working.`, null, null, { busy: true, download: true });
    case "installing": return view("Installing update", "info", "…", "pacer restarts in a moment.", null, null, { busy: true, download: true });

    case "failed": {
      const kind = state.failure?.kind ?? "other";
      // A folder the app cannot write to will not become writable by trying again.
      return view("Update didn't finish", "bad", "!", failures[kind], kind === "permission" ? null : "install", kind === "permission" ? null : "Try again", { download: true });
    }
  }
}

/** What a surface knows of the shell's updater: `null` when this shell has none (a browser, or a shell from
 * before ADR 0034); `"loading"` before the shell answered, so nothing is claimed. */
export type ShellAppUpdate = AppUpdateState | "loading" | null;

/** A service adoption is the service's own flow: read it without the record's update fields. */
function adoptionIndicator(updates: UpdateStatus[] | undefined) {
  return desktopUpdateIndicator(updates?.filter(item => item.adoption).map(item => ({ ...item, phase: "idle" as const, target: null, error: null })));
}

/**
 * The update indicator for the tray and Settings. With the app's own updater (ADR 0034) the update comes from
 * the app and only a service adoption from the service, so the service's guidance for older apps is never
 * shown to an app that updates itself; an older shell keeps the service's status.
 */
export function updateIndicator(updates: UpdateStatus[] | undefined, app: ShellAppUpdate = null) {
  if (!app) return desktopUpdateIndicator(updates);
  const adoption = adoptionIndicator(updates);
  if (app === "loading" || !appUpdateAttention(app)) return adoption;
  const { label, tone, glyph } = appUpdateView(app);
  return adoption && (adoption.tone === "bad" || tone !== "bad") ? adoption : { label, tone, glyph, route: "/settings/updates" };
}

/** The shell's notice and the tray show an update only when one is on offer or needs attention. */

export function appUpdateAttention(state: AppUpdateState | null): "available" | "failed" | null {
  if (!state) return null;
  if (state.phase === "available") return "available";
  return state.phase === "failed" && state.version ? "failed" : null;
}
