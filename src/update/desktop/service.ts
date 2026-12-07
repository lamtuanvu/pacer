import {createAdoptionRuntime,type AdoptionNative} from "./adoption-service";
import {readAdoption,listAdoptions} from "./adoption-store";
import {adoptionPending} from "./adoption-state";
import { randomUUID } from "node:crypto";
import { join, resolve } from "node:path";
import { readdirSync, statSync } from "node:fs";
import { CoreError } from "../../core/errors";
import type { Ctx } from "../../types";
import { publish } from "../../link/publish";
import { compareVersions } from "../version";
import { storedBlockers } from "./blockers";
import { bundleStrays, clearStopping, markStopping, defaultPauseDeps, defaultTerminalDeps, pauseTerminals, resumeTerminals, type TerminalPauseDeps, hasPaused, ignorableBlocker, pauseForUpdate, resumePaused, waitLevel, type PauseDeps } from "./pause";
import { updateChannel } from "../channel";
import * as admission from "./admission";
import { ownProcessIdentity, sameProcess, type ProcessIdentity, signalSameProcess } from "./process-identity";
import { AdapterError, runAdapterCommand, type AdapterFailure, type AdapterRequest, type PreparedFrame, type VerifiedPipeFactory } from "./adapter";
import { cancelRestart, checkDue, checksEnabled, reconcileStaleCandidate, rememberRequest, replayRequest, requestRestart, updateStatus } from "./policy";
import { readUpdate, writeUpdate } from "./store";
import { assertIdentifier, type Installation, type UpdateRecord, type UpdateRequest, type RestartRequest, type UpdateStatus, type UpdateAction, type Blocker } from "./types";

/** Internal proof from local signature/process/service verification. Never construct from public client registration or environment paths. */
export interface VerifiedNativeSession {
  readonly installation: Installation;
  readonly desktopClientId: string;
  readonly sessionId: string;
  readonly bootId: string;
  readonly desktop: ProcessIdentity;
  readonly service: ProcessIdentity;
  alive(): boolean;
  readonly closed: Promise<void>;
}
export interface NativeAuthorityProvider extends AdoptionNative {
  sessions(): readonly VerifiedNativeSession[];
  subscribe(changed: () => void): () => void;
  /** Recheck static Installation plus signed native processes, service ownership/admission and attached compatibility. */
  reverify(session: VerifiedNativeSession): Promise<void>;
  /** Confirm durable journal and reservation, and persist authorization, before allowing the continuation. */
  authorizeInstall?(session: VerifiedNativeSession, prepared: PreparedFrame): Promise<boolean>;
  /** Positive authenticated readiness/rollback proof; a helper's outcome alone is insufficient. */
  verifyOutcome?(session: VerifiedNativeSession, record: UpdateRecord, outcome: "committed" | "restored" | "recovery-failed"): Promise<{ installation: Installation; attempted: boolean }>;
  /** Push an event to all subscribed desktop connections over native frames. */
  broadcastEvent(eventType: string, data: unknown): Promise<void>;
}
export interface DesktopUpdateDeps {
  native?: NativeAuthorityProvider;
  adapter?: VerifiedPipeFactory;
  clock?: { nowS(): number; monotonicMs(): number; bootId(): string };
  random?: () => number;
  schedule?: (callback: () => void, delayMs: number) => () => void;
  admission?: Pick<typeof admission, "reserveIdle" | "releaseReservation" | "reconcileAdmission">;
  publish?: (status: UpdateStatus) => Promise<void>;
  /** The native commit signal: ask older runners to hand over once (ADR 2026-11-25 point 4). */
  handover?: (ctx: Ctx) => Promise<{ summary: string }>;
  /** Pause/resume of work that cannot survive an update (never wait forever). */
  pause?: PauseDeps;
  terminals?: TerminalPauseDeps;
  /** Ask every stray program of the bundle to exit; returns how many were still running. */
  stopStrays?: (ctx: Ctx, appPath: string, keep: ProcessIdentity[], signal: "SIGTERM" | "SIGKILL") => Promise<number>;
}
export interface DesktopUpdateRuntime {
  status(installationId: string): UpdateStatus;
  listStatuses(): UpdateStatus[];
  boundClientId(installationId: string): string;
  check(request: UpdateRequest): Promise<UpdateStatus>;
  download(request: UpdateRequest): Promise<UpdateStatus>;
  restart(request: RestartRequest): Promise<UpdateStatus>;
  cancel(request: UpdateRequest): Promise<UpdateStatus>;
  adopt(request: UpdateRequest): Promise<UpdateStatus>;
  adoptCancel(request: UpdateRequest): Promise<UpdateStatus>;
  configure(request: UpdateRequest & { autoDownload: boolean }): UpdateStatus;
  start(): Promise<void>;
  stop(): void;
  tick(): Promise<void>;
  /** Internal lifecycle/testing drain, never a public operation. */
  settled(): Promise<void>;
}
/** Shown when a nightly check reaches a desktop helper that predates update channels. */
export const NIGHTLY_HELPER_TOO_OLD = "This desktop app is too old for the nightly channel. Update the app or switch to Stable.";
/** Persisted codes for a check that could not complete. They are diagnostics, never user-facing copy. */
export const CHECK_UNAVAILABLE = "check_unavailable";
export const CHECK_INTERRUPTED = "check_interrupted";
/** A failed download is a real failure, never an interrupted check. The copy is user-facing plain text. */
export const DOWNLOAD_FAILED = "download_failed";
/** A helper that fails local verification is a real failure with an actionable, plain-language remedy. */
export const HELPER_INTEGRITY_DETAIL = "pacer couldn't verify its update helper. Reinstall pacer from the website, then check again.";
/** A staging refusal caused by the pacer data folder itself, not by the signed app: reinstalling cannot fix it. */
export const HELPER_DATA_FOLDER_DETAIL = "pacer's data folder has unexpected permissions. Check its owner and permissions, then check again.";
/** A local storage failure while preparing the helper: plain, red copy, never a neutral check. */
export const STORAGE_FAILURE_DETAIL = "pacer couldn't prepare the update because there isn't enough free disk space or its data folder isn't writable. Free some space, then check again.";
const TRANSIENT_CHECK_DETAIL = "Couldn't check for updates. Check your connection, then try again.";
const DOWNLOAD_FAILED_DETAIL = "The update couldn't be downloaded. Check your connection, then choose Download update to try again.";
const DOWNLOAD_INTERRUPTED_DETAIL = "The download was interrupted. Choose Download update to try again.";
const GENERIC_DOWNLOAD_DETAIL = "The update couldn't be downloaded. Try again later.";
/** Mirrors the view model's retired-channel step: retrying a check can never recover a retired channel. */
const RETIRED_CHANNEL_DETAIL = "Updates stopped working until pacer's service restarts. Restart pacer, then check again.";
const CHECK_RETRY_DELAYS = [60_000, 300_000, 900_000] as const;
const TRANSIENT_CHECK_REASONS: ReadonlySet<AdapterFailure> = new Set(["unavailable", "closed", "cancelled", "timeout"]);
const NON_TRANSIENT_DOWNLOAD_REASONS: ReadonlySet<AdapterFailure> = new Set(["protocol", "remote", "helper-denied"]);
const transientCheckFailure = (command: string, error: unknown) =>
  command === "check" && error instanceof AdapterError && TRANSIENT_CHECK_REASONS.has(error.reason);
const unavailable = () => new CoreError("not_allowed", "Verified desktop update connection is unavailable", "Open a supported desktop connected to this service. Native update registration is required.");
const conflict = () => new CoreError("conflict", "Desktop update state changed", "Read the current status and retry with a new request ID.");
const superseded = (error: unknown) => error instanceof CoreError && (error.code === "conflict" || error.code === "not_allowed");
const unavailableNative: NativeAuthorityProvider = { sessions: () => [], subscribe: () => () => {}, reverify: async () => { throw unavailable(); }, broadcastEvent: async () => {} };
const runtimes = new Map<string, DesktopUpdateRuntime>();
/** Service composition-root hook only. Public operations cannot install a runtime or native provider. */
export function bindDesktopUpdateRuntime(ctx: Ctx, runtime: DesktopUpdateRuntime): () => void {
  const key = resolve(ctx.pacerHome);
  if (runtimes.has(key)) throw new CoreError("conflict", "Desktop update service is already registered");
  runtimes.set(key, runtime);
  return () => { if (runtimes.get(key) === runtime) runtimes.delete(key); };
}
export function desktopUpdateRuntime(ctx: Ctx): DesktopUpdateRuntime { const runtime = runtimes.get(resolve(ctx.pacerHome)); if (!runtime) throw unavailable(); return runtime; }
export function desktopUpdateStatuses(ctx: Ctx): UpdateStatus[] { return runtimes.get(resolve(ctx.pacerHome))?.listStatuses() ?? []; }
export const desktopUpdateStatus = (ctx: Ctx, id: string): UpdateStatus => desktopUpdateRuntime(ctx).status(id);
export const desktopUpdateCheck = (ctx: Ctx, request: UpdateRequest): Promise<UpdateStatus> => desktopUpdateRuntime(ctx).check(request);
export const desktopUpdateDownload = (ctx: Ctx, request: UpdateRequest): Promise<UpdateStatus> => desktopUpdateRuntime(ctx).download(request);
export const desktopUpdateRestart = (ctx: Ctx, request: RestartRequest): Promise<UpdateStatus> => desktopUpdateRuntime(ctx).restart(request);
export const desktopUpdateCancel = (ctx: Ctx, request: UpdateRequest): Promise<UpdateStatus> => desktopUpdateRuntime(ctx).cancel(request);
export const desktopUpdateConfigure = (ctx: Ctx, request: UpdateRequest & { autoDownload: boolean }): UpdateStatus => desktopUpdateRuntime(ctx).configure(request);

type Active = { controller: AbortController; previous: UpdateRecord; phase: "checking" | "downloading" | "reserved" | "recovering"; transactionId: string | null };
/** When the bundle's executables last changed (latest ctime, epoch seconds); undefined when unreadable. */
export function bundleInstalledSince(appPath: string): number | undefined {
  let latest: number | undefined;
  for (const path of ["Contents/MacOS/pacer", "Contents/Resources/pacer", "Contents/Resources/pacer-core"]) {
    try { const ctime = statSync(join(appPath, path)).ctimeMs / 1000; latest = latest === undefined ? ctime : Math.max(latest, ctime); }
    catch { /* A missing executable does not date the install. */ }
  }
  return latest === undefined ? undefined : Math.floor(latest);
}
export function createDesktopUpdateRuntime(getCtx: () => Ctx, deps: DesktopUpdateDeps = {}): DesktopUpdateRuntime {
  const native = deps.native ?? unavailableNative, gate = deps.admission ?? admission;
  const clock = deps.clock ?? { nowS: () => Date.now() / 1000, monotonicMs: () => performance.now(), bootId: () => ownProcessIdentity()?.bootId ?? "" };
  const schedule = deps.schedule ?? ((callback, delay) => { const timer = setTimeout(callback, delay); timer.unref(); return () => clearTimeout(timer); });
  const jitter = () => Math.max(0, Math.min(1, (deps.random ?? Math.random)())) * 3_600_000;
  const known = new Map<string, Installation>(), watched = new Map<string, string>(), active = new Map<string, Active>();
  const waitingSessions = new Map<string, string>(), nextCheck = new Map<string, number>(), failures = new Map<string, number>();
  const jobs = new Set<Promise<void>>(), initialized = new Set<string>();
  const coordinationErrors = new Set<string>(), deliveryErrors = new Set<string>();
  const pendingPublications = new Map<string, UpdateStatus>();
  const recoveryAttempts = new Map<string, { transactionId: string; count: number; retryAt: number | null }>();
  /** Bounded automatic retries of interrupted/transient CHECKs, with up to an hour of jitter. Installs keep their own recovery loop. */
  const checkRetries = new Map<string, { count: number; retryAt: number }>();
  /** Transactions whose commit already asked older runners to hand over in this service. */
  const handedOver = new Set<string>();
  /** When each waiting transaction was first seen, on monotonic time; drives the never-wait-forever levels. */
  const waitStarted = new Map<string, number>();
  const pauseDeps = deps.pause ?? defaultPauseDeps, terminalDeps = deps.terminals ?? defaultTerminalDeps;
  let resuming = false, nextResume = 0;
  const stopStrays = deps.stopStrays ?? (async (c: Ctx, appPath: string, keep: ProcessIdentity[], signal: "SIGTERM" | "SIGKILL") => {
    if (process.platform !== "darwin" || !deps.native) return 0;
    const { enumerateNativeProcesses } = await import("./native-os");
    const strays = bundleStrays(enumerateNativeProcesses(), appPath, keep, admission.enrolledWorkProcesses(c), process.pid);
    for (const stray of strays) signalSameProcess(stray, signal);
    return strays.length;
  });
  const handover = deps.handover ?? (async (c: Ctx) => {
    const { sharedHandover, triggerHandover } = await import("../../tasks/handover-service");
    return sharedHandover(() => triggerHandover(c), "commit");
  });
  /**
   * Native commit signal (ADR 2026-11-25 point 4): the committed outcome is recorded by the new
   * service after the helper's rollback window, so survivors are never signalled before it. Plain
   * start-up and a restored update signal nothing. Fire-and-forget; the report goes to the log.
   */
  const signalCommitted = (transactionId: string) => {
    if (handedOver.has(transactionId)) return;
    handedOver.add(transactionId);
    // The run logs its own line ("pacer: handover (commit): …"); only an unexpected rejection is noted here.
    void handover(ctx()).catch(() => {});
  };
  let publications = Promise.resolve(), started = false, stopped = false, ticking = false;
  let unsubscribe: (() => void) | undefined, cancelTimer: (() => void) | undefined;
  let runtimeError = false;
  const ctx = () => ({ ...getCtx(), now: clock.nowS() });
  const record = (id: string) => readUpdate(ctx(), id);
  const liveSession = (id: string): VerifiedNativeSession | undefined => native.sessions().find(s => s.installation.id === id && s.alive() && s.bootId === clock.bootId());
  const isCurrent = (session: VerifiedNativeSession) => {
    const current = liveSession(session.installation.id);
    return !!current && current.sessionId === session.sessionId && sameProcess(current.desktop, session.desktop) && sameProcess(current.service, session.service);
  };
  const installation = (id: string) => { assertIdentifier(id); const value = known.get(id)??readAdoption(ctx(),id)?.authority.target; if (!value) throw unavailable(); return value; };
  const operational = () => { if (!started || stopped || runtimeError) throw unavailable(); };
  const requireSession = (id: string) => { operational(); installation(id); if (!initialized.has(id) || coordinationErrors.has(id)) throw unavailable(); const session = liveSession(id); if (!session) throw unavailable(); return session; };
  const verified = async (id: string) => { const session = requireSession(id); try { await native.reverify(session); } catch { throw unavailable(); } if (stopped || !isCurrent(session)) throw unavailable(); return session; };
  const emit = (id: string) => {
    const status = runtime.status(id);
    // Delivery is independent of transaction safety. Retry the latest snapshot,
    // without publishing an obsolete delivery warning after the outbox recovers.
    if (status.error?.code === "notification_failed") status.error = null;
    pendingPublications.set(id, status);
    publications = publications.then(async () => {
      if (pendingPublications.get(id) !== status) return;
      if (deps.publish) await deps.publish(status);
      else { const report = await publish(ctx(), [{ type: "entity", data: { kind: "desktop.update", id, value: status } }]); if (report.errors.length) throw new Error("publication unavailable"); }
      deliveryErrors.delete(id);
      if (pendingPublications.get(id) === status) pendingPublications.delete(id);
    }).catch(() => { deliveryErrors.add(id); });
  };
  const persist = (next: UpdateRecord) => { const saved = writeUpdate(ctx(), next, next.revision); emit(saved.installationId); return saved; };
  /** A hand-installed release can move the registered installation up to the
   * stored candidate's version. Clear the now-stale candidate/error, persist it
   * with a revision bump and arm a fresh check so Settings stops reporting a
   * failure that was already installed by another path. Settlement phases keep
   * their candidate until their own durable work finishes. */
  const refreshStaleCandidate = (id: string): UpdateRecord => {
    const session = liveSession(id);
    const installed = session?.installation ?? installation(id);
    const value = record(id);
    const reconciled = reconcileStaleCandidate(installed, value);
    if (reconciled === value) return value;
    // Arm the fresh check before writing: even a failed write must not leave a
    // hand-installed target waiting for the normal daily check cadence.
    nextCheck.set(id, clock.monotonicMs());
    try {
      return persist(reconciled);
    } catch (error) {
      let fallback = reconciled;
      if (error instanceof CoreError && error.code === "conflict") {
        // Another writer advanced the record. Retry once against its revision so
        // a concurrent action cannot resurrect the stale candidate.
        try {
          const fresh = record(id);
          const again = reconcileStaleCandidate(installed, fresh);
          fallback = again;
          return again === fresh ? fresh : persist(again);
        } catch { /* Fall back to the masked view below. */ }
      }
      // Status stays readable even when a best-effort reconciliation cannot be
      // persisted; updateStatus masks the stale candidate in the meantime.
      return fallback;
    }
  };
  /** Back off after a failed/interrupted check, with a hard attempt budget. Never arms installs. */
  const armCheckRetry = (id: string, immediate = false) => {
    const prior = checkRetries.get(id);
    // Each base delay (1, 5 and 15 minutes) carries up to 60 minutes of jitter, so
    // the real waits are 1–61, 5–65 and 15–75 minutes. All three are reachable;
    // only the next failure spends the budget and falls back to the daily cadence,
    // which has no jitter.
    const count = Math.min((prior?.count ?? 0) + 1, CHECK_RETRY_DELAYS.length + 1);
    const daily = count > CHECK_RETRY_DELAYS.length;
    const retryAt = clock.monotonicMs() + (daily ? 86_400_000 : immediate ? 0 : CHECK_RETRY_DELAYS[count - 1]! + jitter());
    checkRetries.set(id, { count, retryAt });
    nextCheck.set(id, retryAt);
  };
  const clearCheckRetry = (id: string) => { checkRetries.delete(id); };
  /** A newly connected desktop is a fresh chance to finish a check that was interrupted by closure. */
  const retryCheckOnReconnect = (id: string) => {
    const prior = checkRetries.get(id);
    if (!prior || prior.count >= CHECK_RETRY_DELAYS.length) return;
    checkRetries.set(id, { count: prior.count + 1, retryAt: clock.monotonicMs() });
    nextCheck.set(id, clock.monotonicMs());
  };
  const failed = (id: string) => {
    coordinationErrors.add(id);
    initialized.delete(id);
    try { emit(id); }
    catch { /* Unreadable state is reported by status; the timer retries reconciliation. */ }
  };
  const track = (id: string, promise: Promise<void>) => { const job = promise.catch(() => { failed(id); }).finally(() => jobs.delete(job)); jobs.add(job); };
  const tickSoon = () => { void runtime.tick().catch(() => { runtimeError = true; }); };
  const replay = (current: UpdateRecord, request: UpdateRequest, action: UpdateAction, params: Record<string,string|boolean> = {}) => {
    const receipt = replayRequest(current, request, action, params);
    if (receipt && receipt.transactionId !== current.transactionId) throw conflict();
    return receipt;
  };
  const commitRequest = (request: UpdateRequest, action: UpdateAction, change: (value: UpdateRecord) => UpdateRecord, params: Record<string,string|boolean> = {}) => {
    const current = record(request.installationId);
    if (replay(current, request, action, params)) return { saved: current, repeated: true };
    try { return { saved: persist(rememberRequest(change(current), request, action, params)), repeated: false }; }
    catch (error) {
      if (error instanceof CoreError && error.code === "conflict") {
        const fresh = record(request.installationId);
        if (replay(fresh, request, action, params)) return { saved: fresh, repeated: true };
      }
      throw error;
    }
  };
  const pendingPhase = (value: UpdateRecord) => ["waiting", "reserved", "installing", "verifying", "rolling-back", "recovery-failed"].includes(value.phase);
  const release = async (id: string, tx: string | null) => { if (tx && installation(id).ownership === "managed") await gate.releaseReservation(ctx(), tx); };
  /** Revoke a desktop restart and any operation that still needs the desktop session.
   *  A check/download helper is copied, spawned and parented by the service when its
   *  pipe opens (see createNativePipeFactory); after that its pipe and result do not
   *  depend on the desktop session. Closing the desktop must not cancel that work.
   *  Reserved installs and waiting restarts still need the desktop and stay revocable. */
  const revokeWaiting = (id: string, shutdown = false) => {
    const value = record(id);
    if (value.phase === "waiting") { persist(cancelRestart(value)); if (value.transactionId) waitingSessions.delete(value.transactionId); }
    // Once native authorization is durable, the helper owns shutdown/recovery.
    // Its planned desktop exit must not cancel that transaction's observation.
    const operation = active.get(id);
    const needsDesktop = value.phase === "reserved";
    const closingService = shutdown && (value.phase === "checking" || value.phase === "downloading");
    if (operation?.phase !== "recovering" && (needsDesktop || closingService)) operation?.controller.abort();
  };
  const observe = () => {
    for (const session of native.sessions()) {
      assertIdentifier(session.installation.id); assertIdentifier(session.desktopClientId); assertIdentifier(session.sessionId);
      if (resolve(session.installation.pacerHome) !== resolve(ctx().pacerHome)) throw unavailable();
      if (!known.has(session.installation.id)) known.set(session.installation.id, structuredClone(session.installation));
      if (watched.get(session.installation.id) !== session.sessionId) {
        // A re-registered desktop can report a different installed version when
        // a release was installed by hand. Refresh before reconciling the record.
        known.set(session.installation.id, structuredClone(session.installation));
        watched.set(session.installation.id, session.sessionId);
        // A corrupt or inaccessible record must poison only this installation,
        // not abort the whole observation pass and pause every other desktop.
        try { refreshStaleCandidate(session.installation.id); }
        catch { failed(session.installation.id); }
        retryCheckOnReconnect(session.installation.id);
        void session.closed.then(() => {
          if (!stopped && watched.get(session.installation.id) === session.sessionId) {
            try { revokeWaiting(session.installation.id); } catch { failed(session.installation.id); }
          }
        }, () => { if (!stopped) failed(session.installation.id); });
      }
    }
  };
  const resetAfterNetwork = (value: UpdateRecord, previous: UpdateRecord): UpdateRecord => ({ ...value,
    phase: previous.phase === "ready" ? "ready" : "idle", candidate: previous.candidate,
    downloadedBytes: previous.phase === "ready" ? previous.downloadedBytes : 0,
    totalBytes: previous.phase === "ready" ? previous.totalBytes : null, error: null,
  });
  const network = async (id: string, operation: Active, request: AdapterRequest) => {
    try {
      const result = await runAdapterCommand(deps.adapter, request, { signal: operation.controller.signal, onProgress: progress => {
        if (active.get(id) !== operation || stopped) throw conflict();
        const value = record(id); if (value.phase !== "downloading") throw conflict();
        persist({ ...value, downloadedBytes: progress.downloadedBytes, totalBytes: progress.totalBytes });
      } });
      if (active.get(id) !== operation || stopped) return;
      const value = record(id), installed = installation(id);
      if (value.phase !== operation.phase) throw conflict();
      if (result.kind === "checked") {
        const offered = result.candidate;
        if (offered && (offered.arch !== installed.arch || !offered.protocolMajors.includes(3) || !offered.rollbackCompatible)) throw new CoreError("not_allowed", "Desktop release is incompatible");
        const candidate = offered && compareVersions(offered.version, installed.version) > 0 ? offered : null;
        const previousReady = operation.previous.phase === "ready" && JSON.stringify(operation.previous.candidate) === JSON.stringify(candidate);
        persist({ ...value, candidate, phase: previousReady ? "ready" : "idle", checkedAt: clock.nowS(), error: null,
          downloadedBytes: previousReady ? operation.previous.downloadedBytes : 0, totalBytes: previousReady ? operation.previous.totalBytes : null });
        failures.delete(id); clearCheckRetry(id); nextCheck.set(id, clock.monotonicMs() + 86_400_000 + jitter());
      } else if (result.kind === "downloaded") persist({ ...value, phase: "ready", candidate: result.candidate, downloadedBytes: result.downloadedBytes, totalBytes: result.totalBytes, error: null });
      else throw conflict();
    } catch (error) {
      if (active.get(id) === operation && !stopped) {
        const value = record(id);
        if (value.phase === operation.phase) {
          const restored = resetAfterNetwork(value, operation.previous);
          const adapterError = error instanceof AdapterError ? error : undefined;
          const reason = adapterError?.reason;
          const integrity = reason === "integrity";
          const storage = reason === "storage";
          const dataFolder = integrity && adapterError?.integrityDetail === "data-folder";
          const retired = reason === "channel-retired";
          // A helper that predates channels closes on the nightly `channel` key without sending a frame.
          const tooOld = request.command === "check" && request.channel === "nightly" && reason === "closed" && !!adapterError?.beforeFrames;
          const transient = !tooOld && !integrity && !storage && !retired && transientCheckFailure(request.command, error);
          const download = request.command === "download";
          const diagnostic = tooOld ? NIGHTLY_HELPER_TOO_OLD : adapterError?.message ?? "Desktop update could not be verified";
          // Adapter wording is a diagnostic, never user-facing copy. Integrity, a data
          // folder refusal, storage exhaustion and a retired channel each keep their
          // one working recovery step.
          const detail = storage ? STORAGE_FAILURE_DETAIL
            : dataFolder ? HELPER_DATA_FOLDER_DETAIL
            : integrity ? HELPER_INTEGRITY_DETAIL
            : retired ? RETIRED_CHANNEL_DETAIL
            : transient ? TRANSIENT_CHECK_DETAIL
            : download ? (reason && NON_TRANSIENT_DOWNLOAD_REASONS.has(reason) ? GENERIC_DOWNLOAD_DETAIL : DOWNLOAD_FAILED_DETAIL)
            : diagnostic;
          persist({ ...restored, phase: restored.phase === "ready" ? "ready" : "error", error: {
            // A failed download keeps its own code so it stays a ranked, red failure.
            // An adapter close/timeout is only a transient CHECK; an integrity or
            // storage refusal is a real update_failed and must stay red and ranked.
            code: transient ? CHECK_UNAVAILABLE : download ? DOWNLOAD_FAILED : "update_failed",
            message: detail,
          } });
          if (request.command === "check") armCheckRetry(id);
          else {
            const count = (failures.get(id) ?? 0) + 1; failures.set(id, count);
            nextCheck.set(id, clock.monotonicMs() + [60_000, 300_000, 900_000, 3_600_000, 21_600_000][Math.min(count - 1, 4)]! + jitter());
          }
        }
      }
    } finally { if (active.get(id) === operation) active.delete(id); }
    if (!stopped && request.command === "check") {
      const value = record(id);
      if (value.phase === "idle" && value.candidate && value.autoDownload && value.failedVersion !== value.candidate.version && liveSession(id)) {
        try { await startNetwork({ installationId: id, requestId: randomUUID(), expectRevision: value.revision }, "download", true); }
        catch (error) { if (!superseded(error)) throw error; }
      }
    }
  };
  const startNetwork = async (request: UpdateRequest, command: "check" | "download", automatic = false) => {
    await verified(request.installationId);
    if (automatic && !record(request.installationId).autoDownload) return runtime.status(request.installationId);
    if (command === "check" && !checksEnabled(ctx())) throw new CoreError("not_allowed", "Update checking is disabled");
    if (!deps.adapter?.capabilities.has(command)) throw unavailable();
    let previous!: UpdateRecord;
    const committed = commitRequest(request, command, current => {
      if (pendingPhase(current) || ["checking", "downloading"].includes(current.phase)) throw conflict();
      if (command === "download" && !current.candidate) throw conflict();
      previous = current;
      return { ...current, phase: command === "check" ? "checking" : "downloading", error: null,
        ...(command === "download" ? { downloadedBytes: 0, totalBytes: null } : {}) };
    });
    if (!committed.repeated) {
      const value = committed.saved;
      const operation: Active = { controller: new AbortController(), previous, phase: command === "check" ? "checking" : "downloading", transactionId: null };
      active.set(request.installationId, operation);
      const input: AdapterRequest = command === "check"
        // Read on every check, so a channel change in Settings applies to the next check without a restart.
        // Stable omits `channel`: a helper that predates channels rejects the key, and only nightly needs it.
        ? { command, installationId: request.installationId, revision: value.revision, transactionId: null, ...(updateChannel(ctx()) === "nightly" ? { channel: "nightly" as const } : {}) }
        : { command, installationId: request.installationId, revision: value.revision, transactionId: null, candidate: value.candidate! };
      track(request.installationId, network(request.installationId, operation, input));
    }
    return runtime.status(request.installationId);
  };
  const install = async (id: string, session: VerifiedNativeSession, recovery = false) => {
    const previous = record(id), transactionId = previous.transactionId;
    if (!transactionId || active.has(id)) return;
    if (recovery) {
      const previousAttempt = recoveryAttempts.get(id);
      recoveryAttempts.set(id, { transactionId, count: (previousAttempt?.transactionId === transactionId ? previousAttempt.count : 0) + 1, retryAt: null });
    }
    const operation: Active = { controller: new AbortController(), previous, phase: recovery ? "recovering" : "reserved", transactionId };
    active.set(id, operation);
    try {
      const result = await runAdapterCommand(deps.adapter, recovery
        ? { command: "recover", installationId: id, revision: previous.revision, transactionId }
        : { command: "install", installationId: id, revision: previous.revision, transactionId, candidate: previous.candidate!, target: installation(id) }, {
        signal: operation.controller.signal,
        authorizeInstall: async prepared => {
          if (stopped || !isCurrent(session)) return false;
          await native.reverify(session);
          if (stopped || !isCurrent(session) || record(id).phase !== "reserved" || record(id).transactionId !== transactionId) return false;
          const allowed = await native.authorizeInstall!(session, prepared);
          return allowed && !stopped && isCurrent(session) && record(id).phase === "reserved" && record(id).transactionId === transactionId;
        },
        onAuthorized: () => {
          const value = record(id); if (value.phase !== "reserved" || value.transactionId !== transactionId) throw conflict();
          persist({ ...value, phase: "installing" });
        },
      });
      if (result.kind !== "outcome") throw conflict();
      const value = record(id);
      if (value.transactionId !== transactionId) throw conflict();
      if (result.outcome === "recovery-failed") { recoveryAttempts.delete(id); persist({ ...value, phase: "recovery-failed", error: { code: "recovery_failed", message: "Desktop recovery requires repair" } }); return; }
      const outcomeProof = await native.verifyOutcome!(session, value, result.outcome);
      if (typeof outcomeProof.attempted !== "boolean" || (result.outcome === "committed" && !outcomeProof.attempted)) throw conflict();
      const confirmed = outcomeProof.installation;
      const expected = { ...installation(id), version: result.outcome === "committed" ? value.candidate?.version : installation(id).version };
      if ((Object.keys(expected) as (keyof Installation)[]).some(key => confirmed[key] !== expected[key])) throw conflict();
      known.set(id, structuredClone(confirmed));
      const completed = result.outcome === "committed";
      persist({ ...record(id), phase: completed ? "complete" : "restored", error: null,
        failedVersion: result.outcome === "restored" && outcomeProof.attempted ? value.candidate?.version ?? null : value.failedVersion,
        requestId: null, requestedBy: null, requesterBootId: null });
      if (completed) {
        try {
          const { markSetupHealthRequired } = await import("../../install/setup-health-store");
          markSetupHealthRequired(ctx());
        } catch { /* Health stamp is best-effort after a committed desktop update. */ }
      }
      // Hand over only after the reservation is released, so replacement runners can start. If the
      // release fails, nothing is signalled: runners keep running on old code (fail-safe), and
      // `service.handover` keeps answering deferred while the reservation is held; the desktop calls
      // again on its next connect, after reconciliation releases it.
      await release(id, transactionId);
      if (completed) signalCommitted(transactionId);
      recoveryAttempts.delete(id);
    } catch (error) {
      const value = record(id);
      if (value.transactionId !== transactionId) throw error;
      // A verified terminal outcome stays terminal if reservation cleanup fails.
      // Reconciliation retries release; it must not reinstall or undo the proof.
      if (value.phase === "complete" || value.phase === "restored") throw error;
      // Only a fresh install can prove no authorization was sent. A failed
      // recovery connection says nothing about the original durable handoff.
      if (!recovery && error instanceof AdapterError && error.handoff === "none") {
        // Keep the same plain, actionable copy on install as on check. The raw
        // adapter message is internal and would render as generic "couldn't finish".
        const detail = error.reason === "storage" ? STORAGE_FAILURE_DETAIL
          : error.reason === "integrity"
          ? error.integrityDetail === "data-folder" ? HELPER_DATA_FOLDER_DETAIL : HELPER_INTEGRITY_DETAIL
          : error.message;
        persist({ ...value, phase: "error", requestId: null, requestedBy: null, requesterBootId: null,
          error: { code: "pre_handoff", message: detail } });
        await release(id, transactionId);
      } else {
        persist({ ...value, phase: "recovery-failed", error: { code: "handoff_uncertain", message: "Desktop update requires transaction recovery" } });
        // An independent recovery helper can finish after this connection fails.
        // Retry only recovery, with fresh native authority and the same durable
        // transaction. Never release admission or repeat candidate installation.
        const previousAttempt = recoveryAttempts.get(id);
        const count = previousAttempt?.transactionId === transactionId ? previousAttempt.count : 0;
        if (!stopped && count < 5) recoveryAttempts.set(id, { transactionId, count, retryAt: clock.monotonicMs() + 1000 * 2 ** count });
      }
    } finally { if (active.get(id) === operation) active.delete(id); }
  };
  const storedInstallationIds = (c: Ctx): string[] => {
    let names: string[] = [];
    try { names = readdirSync(join(c.pacerHome, "desktop-updates")); } catch { return []; }
    return names.filter(name => name.endsWith(".json")).map(name => name.slice(0, -5))
      .filter(id => { try { readUpdate(c, id); return true; } catch { return false; } });
  };
  /** Resume tasks paused for an update once no installation has one in flight (committed, rolled back or cancelled). */
  const resumeWhenSettled = async () => {
    // `complete` is saved before the reservation is released, and a held reservation refuses every launch.
    if (resuming || clock.monotonicMs() < nextResume || !hasPaused(ctx()) || admission.admissionReserved(ctx())) return;
    // Stored records count too: a service restarted without its desktop still resumes.
    for (const id of new Set([...known.keys(), ...storedInstallationIds(ctx())])) {
      if (active.has(id) || pendingPhase(record(id))) return;
      const adopted = readAdoption(ctx(), id);
      if (adopted && adoptionPending(adopted)) return;
    }
    clearStopping(ctx());
    resuming = true; nextResume = clock.monotonicMs() + 5000;
    try { await resumeTerminals(ctx(), terminalDeps); await resumePaused(ctx(), pauseDeps); } finally { resuming = false; }
  };
  const advanceWaiting = async (id: string) => {
    let value = record(id);
    if (value.phase !== "waiting" || !value.transactionId) return;
    const tx = value.transactionId, session = liveSession(id);
    // The target is already installed (by hand or another path): nothing is left to wait for.
    const installed = session?.installation ?? installation(id);
    if (value.candidate && compareVersions(value.candidate.version, installed.version) <= 0) {
      persist(cancelRestart(value)); waitingSessions.delete(tx);
      await release(id, tx);
      const released = record(id);
      if (released.transactionId === tx && released.phase === "ready") persist({ ...released, transactionId: null });
      refreshStaleCandidate(id);
      return;
    }
    if (!session || value.requesterBootId !== clock.bootId() || value.requestedBy !== session.desktopClientId || waitingSessions.get(tx) !== session.sessionId) { revokeWaiting(id); return; }
    await native.reverify(session);
    if (!isCurrent(session) || stopped) { revokeWaiting(id); return; }
    // Nothing runs through the swap. The installer deletes the replaced bundle, after which macOS can no
    // longer identify a process started from it, and the helper's later checks of that process fail.
    const survivors = false;
    if (!waitStarted.has(tx)) waitStarted.set(tx, clock.monotonicMs());
    const level = waitLevel(clock.monotonicMs() - waitStarted.get(tx)!);
    // Work that cannot survive the swap is paused after the grace period and resumed afterwards.
    if (level >= 1 && installation(id).ownership !== "attached") {
      markStopping(ctx());
      await pauseForUpdate(ctx(), [...value.blockers, ...storedBlockers(ctx())], pauseDeps);
      await pauseTerminals(ctx(), terminalDeps);
    }
    const force = level >= 1 ? { level: level as 1 | 2, ignorable: (blocker: Blocker) => ignorableBlocker(ctx(), blocker, level, pauseDeps) } : undefined;
    const installedSince = bundleInstalledSince(installation(id).appPath);
    const reservation = installation(id).ownership === "attached" ? { reserved: true, blockers: [] } : await gate.reserveIdle(ctx(), tx, { survivors, target: value.candidate?.version, ...(force ? { force } : {}), ...(installedSince !== undefined ? { installedSince } : {}) });
    value = record(id);
    if (value.phase !== "waiting" || value.transactionId !== tx || !isCurrent(session) || stopped) {
      if (reservation.reserved) await release(id, tx);
      if (value.phase === "waiting") revokeWaiting(id);
      return;
    }
    if (!reservation.reserved) {
      if (JSON.stringify(value.blockers) !== JSON.stringify(reservation.blockers)) persist({ ...value, blockers: reservation.blockers });
      return;
    }
    if (installation(id).ownership !== "attached") {
      // Nothing can start under the reservation. Record what the last level no longer waited for, then
      // end what still runs from the bundle: briefly and at most once, so this can never hold the update.
      await pauseForUpdate(ctx(), storedBlockers(ctx()), pauseDeps);
      const keep = [session.desktop, session.service], { appPath } = installation(id);
      if (await stopStrays(ctx(), appPath, keep, "SIGTERM") > 0) { await Bun.sleep(2000); await stopStrays(ctx(), appPath, keep, "SIGKILL"); }
      value = record(id);
      if (value.phase !== "waiting" || value.transactionId !== tx || !isCurrent(session) || stopped) {
        await release(id, tx);
        if (value.phase === "waiting") revokeWaiting(id);
        return;
      }
    }
    try { persist({ ...value, phase: "reserved", blockers: [] }); }
    catch (error) { await release(id, tx); throw error; }
    track(id, install(id, session));
  };
  // Discovery may happen after launchd starts the service. Reconcile each recorded
  // installation once before it becomes eligible for public mutation or scheduling.
  const reconcile = async (id: string) => {
    if (initialized.has(id)) return false;
    const session = liveSession(id);
    if (!session) return true;
    // Discovery can overlap the desktop's short-lived sign-in CLI or a native
    // reconnect. Keep this installation unavailable and retry with fresh proof;
    // an observation failure must not permanently poison the service runtime.
    try { await native.reverify(session); } catch { return true; }
    if (stopped || !isCurrent(session)) return true;
    const value = record(id);
    if (value.phase === "waiting") {
      persist(cancelRestart(value));
      await release(id, value.transactionId);
    } else if (["checking", "downloading"].includes(value.phase) && !active.has(id)) {
      // An active helper is service-parented and keeps running across a desktop
      // close/reconnect; treating it as stale here would discard a finished result.
      const interruptedCheck = value.phase === "checking";
      persist({ ...value, phase: "error", error: {
        code: interruptedCheck ? CHECK_INTERRUPTED : "interrupted",
        message: interruptedCheck ? TRANSIENT_CHECK_DETAIL : DOWNLOAD_INTERRUPTED_DETAIL,
      } });
      // A check interrupted by service/desktop reconciliation gets a bounded automatic retry;
      // an interrupted download/install never does (its durable transaction stays with recovery).
      if (interruptedCheck) armCheckRetry(id, true);
    } else if (["reserved", "installing", "verifying", "rolling-back", "recovery-failed"].includes(value.phase)) {
      if (!deps.adapter?.capabilities.has("recover") || !native.verifyOutcome) throw unavailable();
      track(id, install(id, session, true));
    } else if (value.transactionId && (value.phase === "ready" && !value.requestId || value.phase === "error" && value.error?.code === "pre_handoff" || value.phase === "complete" || value.phase === "restored")) {
      await release(id, value.transactionId);
      // A ready or never-started transaction whose target is already installed (by hand) is
      // stale: forget it so the candidate and its error clear instead of showing as a failure.
      const released = record(id), installed = session.installation;
      if (released.transactionId === value.transactionId && released.candidate && compareVersions(released.candidate.version, installed.version) <= 0
        && (released.phase === "ready" && !released.requestId || released.phase === "error" && released.error?.code === "pre_handoff")) {
        persist({ ...released, transactionId: null });
        refreshStaleCandidate(id);
      }
    }
    initialized.add(id);
    coordinationErrors.delete(id);
    emit(id);
    return true;
  };
  const adoption=createAdoptionRuntime(ctx,{native,adapter:deps.adapter,admission:gate,bootId:clock.bootId,changed:value=>{if(known.has(value.installationId))emit(value.installationId);},completed:(_oldId,value)=>{known.set(value.id,structuredClone(value));}});
  const runtime: DesktopUpdateRuntime = {
    status(id) {
      const value = refreshStaleCandidate(id), status = updateStatus(installation(id), value);
      const adopted=readAdoption(ctx(),id),session=liveSession(id);
      let currentAdoption: ReturnType<NonNullable<AdoptionNative["inspectAdoption"]>> | undefined;
      if ((!adopted || !adoptionPending(adopted)) && session && adoption.capable() && session.installation.ownership === "attached") {
        try { currentAdoption = native.inspectAdoption?.(session); } catch { /* Retain terminal audit data without granting a new action. */ }
      }
      const source = currentAdoption ?? adopted?.authority;
      if(source) status.adoption={phase:adopted?.phase??"available",revision:adopted?.revision??value.revision,previousInstallationId:id,resultingInstallationId:adopted?.resultingInstallationId??null,currentServiceExecutable:source.oldServiceExecutable,replacementServiceExecutable:source.newServiceExecutable,serviceLabel:source.target.serviceLabel,port:source.target.port,blockers:adopted?.blockers??[],error:adopted?.error??null};
      if(adopted&&adoptionPending(adopted))return{...status,actions:adopted.phase==="waiting"?["adoptCancel"]:[]};
      if (runtimeError || coordinationErrors.has(id)) return { ...status, actions: [], error: {
        code: "coordination_failed", message: "Desktop update paused. Rechecking the connection and saved update state.",
        hint: "Pacer will retry automatically. If this persists, quit and reopen Pacer; keep update recovery files in place.",
      } };
      if (deliveryErrors.has(id) && !status.error) status.error = {
        code: "notification_failed", message: "Update status notifications are delayed. Retrying automatically.",
        hint: "Update controls are still available.",
      };
      if (!initialized.has(id)) return { ...status, actions: [] };
      if (!liveSession(id)) return { ...status, actions: value.phase === "waiting" ? ["cancel"] : [] };
      return { ...status, actions: status.actions.filter(action => (action !== "adopt" || !!currentAdoption) && (action !== "check" || !!deps.adapter?.capabilities.has("check")) && (action !== "download" || !!deps.adapter?.capabilities.has("download")) && (action !== "restart" || !!native.authorizeInstall && !!native.verifyOutcome && !!deps.adapter?.capabilities.has("install"))) };
    },
    listStatuses: () => [...new Set([...known.keys(),...listAdoptions(ctx()).map(value=>value.installationId)])].map(id => runtime.status(id)),
    boundClientId: id => requireSession(id).desktopClientId,
    check: request => startNetwork(request, "check"), download: request => startNetwork(request, "download"),
    async restart(request) {
      const session = await verified(request.installationId);
      if (request.clientId !== session.desktopClientId || !native.authorizeInstall || !native.verifyOutcome || !deps.adapter?.capabilities.has("install")) throw unavailable();
      const current = record(request.installationId), next = requestRestart(current, request, clock.bootId());
      if (next !== current) {
        let saved: UpdateRecord;
        try { saved = persist(next); }
        catch (error) {
          if (!(error instanceof CoreError) || error.code !== "conflict") throw error;
          const fresh = record(request.installationId);
          if (requestRestart(fresh, request, clock.bootId()) !== fresh) throw error;
          saved = fresh;
        }
        waitingSessions.set(saved.transactionId!, session.sessionId);
      } else if (waitingSessions.get(next.transactionId!) !== session.sessionId) throw conflict();
      return runtime.status(request.installationId);
    },
    async adopt(request){operational();installation(request.installationId);await adoption.adopt(request);return runtime.status(request.installationId);},
    async adoptCancel(request){operational();installation(request.installationId);await adoption.cancel(request);return runtime.status(request.installationId);},
    async cancel(request) {
      operational(); installation(request.installationId);
      const current = record(request.installationId);
      if (replay(current, request, "cancel")) return runtime.status(request.installationId);
      if (current.phase === "waiting") persist(rememberRequest(cancelRestart(current), request, "cancel"));
      else if (["checking", "downloading"].includes(current.phase)) {
        const operation = active.get(request.installationId); if (!operation) throw conflict();
        persist(rememberRequest(resetAfterNetwork(current, operation.previous), request, "cancel"));
        active.delete(request.installationId); operation.controller.abort();
      } else throw conflict();
      return runtime.status(request.installationId);
    },
    configure(request) {
      requireSession(request.installationId);
      commitRequest(request, "configure", current => {
        if (["reserved", "installing", "verifying", "rolling-back", "recovery-failed"].includes(current.phase)) throw conflict();
        return { ...current, autoDownload: request.autoDownload };
      }, { autoDownload: request.autoDownload });
      return runtime.status(request.installationId);
    },
    async start() {
      if (started) return; if (stopped) throw unavailable();
      started = true;
      try {
        await adoption.start();
        observe();
        for (const id of known.keys()) await reconcile(id);
        unsubscribe = native.subscribe(tickSoon);
      } catch { runtimeError = true; throw unavailable(); }
      finally { if (!stopped) cancelTimer = schedule(tickSoon, 0); }
    },
    stop() {
      if (stopped) return;
      for (const id of known.keys()) { try { revokeWaiting(id, true); } catch { runtimeError = true; } }
      stopped = true; adoption.stop(); cancelTimer?.(); unsubscribe?.();
    },
    async tick() {
      if (!started || stopped || ticking) return;
      ticking = true; cancelTimer?.();
      try {
        // A prior coordinator failure invalidates cached initialization, not the
        // recovery loop. Invalidate active jobs too, but defer their reconciliation
        // until they finish so their durable phase cannot be reset underneath them.
        if (runtimeError) for (const id of known.keys()) {
          initialized.delete(id);
          coordinationErrors.add(id);
        }
        observe();
        if (!unsubscribe) unsubscribe = native.subscribe(tickSoon);
        await adoption.start();
        await adoption.tick();
        runtimeError = false;
        for (const id of known.keys()) {
          if (active.has(id)) continue;
          try {
            const adopted = readAdoption(ctx(), id);
            if (adopted && adoptionPending(adopted)) continue;
            const retry = recoveryAttempts.get(id), pending = record(id);
            if (retry?.retryAt != null && clock.monotonicMs() >= retry.retryAt && retry.transactionId === pending.transactionId && pending.phase === "recovery-failed" && pending.error?.code === "handoff_uncertain") {
              initialized.delete(id);
              retry.retryAt = null;
            }
            if (await reconcile(id)) continue;
            const value = record(id);
            if (value.phase === "waiting") { await advanceWaiting(id); continue; }
            if (active.has(id) || pendingPhase(value) || !liveSession(id) || !checksEnabled(ctx())) continue;
            if (!nextCheck.has(id)) nextCheck.set(id, checkDue(value.checkedAt, clock.nowS()) ? clock.monotonicMs() : clock.monotonicMs() + Math.max(0, 86400 - (clock.nowS() - value.checkedAt!)) * 1000 + jitter());
            if (clock.monotonicMs() >= nextCheck.get(id)!) {
              try { await runtime.check({ installationId: id, requestId: randomUUID(), expectRevision: value.revision }); }
              catch (error) { if (!superseded(error)) throw error; }
            }
          } catch { failed(id); }
        }
        for (const id of pendingPublications.keys()) emit(id);
        await resumeWhenSettled();
      } catch { runtimeError = true; }
      finally { ticking = false; if (!stopped) cancelTimer = schedule(tickSoon, 1000); }
    },
    async settled() { await adoption.settled(); while (jobs.size) await Promise.all([...jobs]); await publications; },
  };
  return runtime;
}
