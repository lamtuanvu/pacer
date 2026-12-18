/**
 * The `desktop.update.*` status shape (protocol 3), kept for older clients until the next
 * protocol major. The desktop app manages its own updates (ADR 0034); this service always
 * reports an idle, app-managed status.
 */
import { z } from "zod";
import { CoreError } from "../core/errors";

export type Ownership = "managed" | "attached";
export type UpdatePhase = "idle" | "checking" | "downloading" | "ready" | "waiting" |
  "reserved" | "installing" | "verifying" | "complete" | "rolling-back" |
  "restored" | "error" | "recovery-failed";
/** Work that blocks a desktop update or pause, as recorded in admission leases. */
export type Blocker = { kind: "task" | "session" | "launch" | "operation"; id: string; label: string };
export type AdoptionStatus = { phase: "available" | "waiting" | "reserved" | "installing" | "verifying" | "committed" | "restored" | "recovery-failed" | "cancelled"; revision: number; previousInstallationId: string; resultingInstallationId: string | null; currentServiceExecutable: string; replacementServiceExecutable: string; serviceLabel: string; port: number; blockers: Blocker[]; error: {code:string;message:string} | null };
export type UpdateStatus = {
  installationId: string; revision: number; phase: UpdatePhase; transactionId: string | null;
  autoDownload: boolean; checkedAt: number | null; blockers: Blocker[];
  downloadedBytes: number; totalBytes: number | null;
  error: { code: string; message: string; hint?: string } | null;
  current: string; target: string | null; releaseNotes: string | null;
  adoption?: AdoptionStatus; ownership: Ownership; actions: ("check" | "download" | "restart" | "cancel" | "retry" | "adopt" | "adoptCancel" | "configure")[];
};

/** Where a person gets the latest desktop app by hand. */
export const LATEST_RELEASE_URL = "https://github.com/lamtuanvu/pacer/releases/latest";
export const APP_MANAGED = "app_managed";

/** The only status this service reports: idle, no actions, and where updates are now. */
export function appManagedStatus(installationId: string, current: string): UpdateStatus {
  return {
    installationId, revision: 0, phase: "idle", transactionId: null, autoDownload: false, checkedAt: null,
    blockers: [], downloadedBytes: 0, totalBytes: null, current, target: null, releaseNotes: null,
    ownership: "managed", actions: [],
    error: { code: APP_MANAGED, message: "The desktop app manages its own updates",
      hint: `Open pacer and use Settings > Updates. An app from 0.22.x or earlier can't update itself: get the latest pacer app at ${LATEST_RELEASE_URL}` },
  };
}

const identifier = z.string().regex(/^[A-Za-z0-9][A-Za-z0-9_-]{0,127}$/);
export function assertIdentifier(value: unknown): asserts value is string {
  if (!identifier.safeParse(value).success) throw new CoreError("invalid_input", "Invalid desktop update identifier");
}
