import {createAdoptionRuntime,type AdoptionNative} from "./adoption-service";
import {readAdoption,listAdoptions} from "./adoption-store";
import {adoptionPending} from "./adoption-state";
import { readdirSync, statSync } from "node:fs";
import { join, resolve } from "node:path";
import { CoreError } from "../../core/errors";
import type { Ctx } from "../../types";
import { publish } from "../../link/publish";
import { compareVersions, currentVersion, isVersion } from "../version";
import * as admission from "./admission";
import { ownProcessIdentity, sameProcess, type ProcessIdentity } from "./process-identity";
import { AdapterError, runAdapterCommand, type PreparedFrame, type VerifiedPipeFactory } from "./adapter";
import { cancelRestart, reconcileStaleCandidate, updateStatus } from "./policy";
import { readUpdate, writeUpdate } from "./store";
import { assertIdentifier, type Installation, type UpdateRecord, type UpdateRequest, type RestartRequest, type UpdateStatus } from "./types";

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
  admission?: Pick<typeof admission, "reserveIdle" | "releaseReservation" | "reconcileAdmission" | "currentReservation">;
  publish?: (status: UpdateStatus) => Promise<void>;
  /** The native commit signal: ask older runners to hand over once (ADR 2026-11-25 point 4). */
  handover?: (ctx: Ctx) => Promise<{ summary: string }>;
  /** This service's version; defaults to the running build's. */
  serviceVersion?: string;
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
  /** The error every retired initiating operation fails with for this installation. */
  refusal(installationId: string): CoreError;
  start(): Promise<void>;
  stop(): void;
  tick(): Promise<void>;
  /** Internal lifecycle/testing drain, never a public operation. */
  settled(): Promise<void>;
}
/**
 * The desktop app updates itself (ADR 0034). This service never starts a desktop update: the
 * initiating operations refuse with this error. Its runtime only lets an older version's updater
 * finish installing this release, and releases what that updater left stuck.
 */
export const appManagesUpdates = () => new CoreError("not_allowed", "The desktop app manages its own updates",
  "Open pacer and use Settings > Updates.");
/** Where a person gets the latest desktop app by hand. */
export const LATEST_RELEASE_URL = "https://github.com/lamtuanvu/pacer/releases/latest";
/**
 * Status error code for a desktop app older than this service. An app released before the app
 * updated itself (0.22.x and earlier) drives its update only from this service's status, which no
 * longer offers one, so it is told how to get the latest app instead. The code is deliberately not
 * a check code (`check_unavailable`, `check_interrupted`): the old client hides those as
 * self-retrying checks. Its message and hint render as-is in that client's Settings and tray.
 */
export const APP_OLDER_THAN_SERVICE = "app_older_than_service";
export const APP_OLDER_THAN_SERVICE_MESSAGE = "This pacer app is older than its service and can't update itself. Download the latest pacer app to update.";
export const APP_OLDER_THAN_SERVICE_HINT = `Get the latest pacer app at ${LATEST_RELEASE_URL}`;
export const appOlderThanService = () => new CoreError("not_allowed", APP_OLDER_THAN_SERVICE_MESSAGE, APP_OLDER_THAN_SERVICE_HINT);
/**
 * True only when both versions are valid and the app's is lower by semver precedence (a nightly
 * `X.Y.Z-nightly.N` is older than `X.Y.Z`). Anything unknown or unparseable is treated as not older.
 */
export function appOlderThan(appVersion: string | null | undefined, serviceVersion: string): boolean {
  if (!appVersion || !isVersion(appVersion) || !isVersion(serviceVersion)) return false;
  try { return compareVersions(appVersion, serviceVersion) < 0; } catch { return false; }
}
/** A journal unchanged this long, with no recovery running here, belongs to no live helper (its own deadlines are minutes). */
export const STUCK_JOURNAL_MS = 15 * 60_000;
/** A reservation no record or adoption names is released after this, unless found at service start. */
export const ORPHAN_RESERVATION_MS = 2 * 60_000;
const RECOVERY_ATTEMPTS = 5;
const OPEN_PHASES: ReadonlySet<UpdateRecord["phase"]> = new Set(["reserved", "installing", "verifying", "rolling-back", "recovery-failed"]);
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
const DOWNLOAD_INTERRUPTED_DETAIL = "The download was interrupted. Choose Download update to try again.";
const unavailable = () => new CoreError("not_allowed", "Verified desktop update connection is unavailable", "Open a supported desktop connected to this service. Native update registration is required.");
const conflict = () => new CoreError("conflict", "Desktop update state changed", "Read the current status and retry with a new request ID.");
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
export function createDesktopUpdateRuntime(getCtx: () => Ctx, deps: DesktopUpdateDeps = {}): DesktopUpdateRuntime {
  const native = deps.native ?? unavailableNative, gate = deps.admission ?? admission;
  const clock = deps.clock ?? { nowS: () => Date.now() / 1000, monotonicMs: () => performance.now(), bootId: () => ownProcessIdentity()?.bootId ?? "" };
  const schedule = deps.schedule ?? ((callback, delay) => { const timer = setTimeout(callback, delay); timer.unref(); return () => clearTimeout(timer); });
  const known = new Map<string, Installation>(), watched = new Map<string, string>(), active = new Map<string, Active>();
  const waitingSessions = new Map<string, string>();
  const jobs = new Set<Promise<void>>(), initialized = new Set<string>();
  const coordinationErrors = new Set<string>(), deliveryErrors = new Set<string>();
  const pendingPublications = new Map<string, UpdateStatus>();
  const recoveryAttempts = new Map<string, { transactionId: string; count: number; retryAt: number | null }>();
  /** Transactions whose commit already asked older runners to hand over in this service. */
  const handedOver = new Set<string>();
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
  const serviceVersion = deps.serviceVersion ?? currentVersion();
  /*
   * The app's version is the registered installation's `version` (`known`, which `status` reports
   * as `current`). It comes only from native registration: the service inspects the signed bundle's
   * release metadata and Info.plist (inspectInstallation) and refuses a hello whose reported version
   * differs, and refreshes it on every new native session. The public `client.register` version is
   * never used. With no registered installation, or a version that does not parse, the app is
   * treated as not older: status stays idle and refusals keep the Settings hint.
   */
  const appIsOlder = (id: string) => { let version: string | undefined; try { version = installation(id).version; } catch { return false; } return appOlderThan(version, serviceVersion); };
  const refusal = (id: string) => appIsOlder(id) ? appOlderThanService() : appManagesUpdates();
  const record = (id: string) => readUpdate(ctx(), id);
  const liveSession = (id: string): VerifiedNativeSession | undefined => native.sessions().find(s => s.installation.id === id && s.alive() && s.bootId === clock.bootId());
  const isCurrent = (session: VerifiedNativeSession) => {
    const current = liveSession(session.installation.id);
    return !!current && current.sessionId === session.sessionId && sameProcess(current.desktop, session.desktop) && sameProcess(current.service, session.service);
  };
  const installation = (id: string) => { assertIdentifier(id); const value = known.get(id)??readAdoption(ctx(),id)?.authority.target; if (!value) throw unavailable(); return value; };
  const operational = () => { if (!started || stopped || runtimeError) throw unavailable(); };
  const requireSession = (id: string) => { operational(); installation(id); if (!initialized.has(id) || coordinationErrors.has(id)) throw unavailable(); const session = liveSession(id); if (!session) throw unavailable(); return session; };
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
   * with a revision bump so Settings stops reporting a failure that was
   * already installed by another path. Settlement phases keep
   * their candidate until their own durable work finishes. */
  const refreshStaleCandidate = (id: string): UpdateRecord => {
    const session = liveSession(id);
    const installed = session?.installation ?? installation(id);
    const value = record(id);
    const reconciled = reconcileStaleCandidate(installed, value);
    if (reconciled === value) return value;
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
  const failed = (id: string) => {
    coordinationErrors.add(id);
    initialized.delete(id);
    try { emit(id); }
    catch { /* Unreadable state is reported by status; the timer retries reconciliation. */ }
  };
  const track = (id: string, promise: Promise<void>) => { const job = promise.catch(() => { failed(id); }).finally(() => jobs.delete(job)); jobs.add(job); };
  const tickSoon = () => { void runtime.tick().catch(() => { runtimeError = true; }); };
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
        void session.closed.then(() => {
          if (!stopped && watched.get(session.installation.id) === session.sessionId) {
            try { revokeWaiting(session.installation.id); } catch { failed(session.installation.id); }
          }
        }, () => { if (!stopped) failed(session.installation.id); });
      }
    }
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
        if (!stopped && count < RECOVERY_ATTEMPTS) recoveryAttempts.set(id, { transactionId, count, retryAt: clock.monotonicMs() + 1000 * 2 ** count });
      }
    } finally { if (active.get(id) === operation) active.delete(id); }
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
  /*
   * Stuck old-updater state is released, never preserved (ADR 0034). A transaction is in flight
   * only while its helper can still act: the journal folder exists, the helper has not reported
   * recovery-failed, this service has recovery retries left, and the journal changed within
   * STUCK_JOURNAL_MS. Anything else is reset to idle and its reservation released. The app deletes
   * the journal only after the helper exits, so a missing journal never means work in progress.
   */
  const stalls = new Map<string, { key: string; since: number }>();
  let orphan: { reservation: string; since: number } | null = null;
  const journalStamp = (id: string, tx: string): number | null => {
    const dir = join(ctx().pacerHome, "desktop-updates", "native", id, tx);
    for (const path of [join(dir, "journal.json"), dir]) { try { return statSync(path).mtimeMs; } catch { /* try the folder */ } }
    return null;
  };
  const recordIds = (): string[] => {
    try { return readdirSync(join(ctx().pacerHome, "desktop-updates")).filter(name => /^[A-Za-z0-9][A-Za-z0-9_-]{0,127}\.json$/.test(name)).map(name => name.slice(0, -5)); }
    catch { return []; }
  };
  const stuck = (id: string, value: UpdateRecord): boolean => {
    // This service never advances a restart request any more.
    if (value.phase === "waiting") return true;
    if (!OPEN_PHASES.has(value.phase) || active.has(id)) return false;
    const tx = value.transactionId;
    if (!tx) return true;
    const stamp = journalStamp(id, tx);
    if (stamp === null) return true;
    if (value.phase === "recovery-failed" && value.error?.code !== "handoff_uncertain") return true;
    const attempt = recoveryAttempts.get(id);
    if (value.phase === "recovery-failed" && attempt?.transactionId === tx && attempt.retryAt === null && attempt.count >= RECOVERY_ATTEMPTS) return true;
    const key = `${tx}:${stamp}`, seen = stalls.get(id), now = clock.monotonicMs();
    if (seen?.key !== key) { stalls.set(id, { key, since: now }); return false; }
    return now - seen.since >= STUCK_JOURNAL_MS;
  };
  const resetStuck = async (id: string, value: UpdateRecord) => {
    const tx = value.transactionId;
    // Release first: a failed release keeps the transaction id, so the next pass retries it.
    if (tx && gate.currentReservation(ctx()) === tx) await gate.releaseReservation(ctx(), tx);
    writeUpdate(ctx(), { ...value, phase: "idle", candidate: null, transactionId: null, requestId: null, requestedBy: null,
      requesterBootId: null, blockers: [], downloadedBytes: 0, totalBytes: null, error: null }, value.revision);
    recoveryAttempts.delete(id); stalls.delete(id);
    if (tx) waitingSessions.delete(tx);
    if (known.has(id)) emit(id);
  };
  /** Runs at start and on every tick, with or without a desktop session. Errors leave state for the next pass. */
  const releaseStuck = async (startup: boolean) => {
    let pendingAdoption = false, unreadable = false;
    const referenced = new Set<string>();
    try {
      for (const value of listAdoptions(ctx())) if (adoptionPending(value)) { pendingAdoption = true; referenced.add(value.transactionId); }
    } catch { return; }
    for (const id of recordIds()) {
      try {
        const value = record(id);
        // A pending adoption owns the coordinator; update records cannot be written until it ends.
        if (!pendingAdoption && stuck(id, value)) { await resetStuck(id, value); continue; }
        if (value.transactionId && (OPEN_PHASES.has(value.phase) || value.phase === "waiting")) referenced.add(value.transactionId);
      } catch { unreadable = true; }
    }
    for (const operation of active.values()) if (operation.transactionId) referenced.add(operation.transactionId);
    let held: string | null;
    try { held = gate.currentReservation(ctx()); } catch { return; }
    // Unreadable records may name the reservation: keep it rather than release under a helper.
    if (!held || referenced.has(held) || unreadable) { orphan = null; return; }
    const now = clock.monotonicMs();
    if (!startup && orphan?.reservation !== held) { orphan = { reservation: held, since: now }; return; }
    if (!startup && now - orphan!.since < ORPHAN_RESERVATION_MS) return;
    try { await gate.releaseReservation(ctx(), held); orphan = null; } catch { /* retried on the next pass */ }
  };
  const adoption=createAdoptionRuntime(ctx,{native,adapter:deps.adapter,admission:gate,bootId:clock.bootId,changed:value=>{if(known.has(value.installationId))emit(value.installationId);},completed:(_oldId,value)=>{known.set(value.id,structuredClone(value));}});
  const runtime: DesktopUpdateRuntime = {
    status(id) {
      const value = refreshStaleCandidate(id), recorded = updateStatus(installation(id), value);
      // Only an older updater's transaction still in flight shows its phase. Anything else is idle with
      // no update actions, so no shell is offered a stale "update available" or "ready" from here.
      const status: UpdateStatus = OPEN_PHASES.has(recorded.phase) ? recorded : { ...recorded, phase: "idle", transactionId: null,
        blockers: [], downloadedBytes: 0, totalBytes: null, error: null, target: null, releaseNotes: null,
        actions: recorded.actions.filter(action => action === "adopt") };
      const adopted=readAdoption(ctx(),id),session=liveSession(id);
      let currentAdoption: ReturnType<NonNullable<AdoptionNative["inspectAdoption"]>> | undefined;
      if ((!adopted || !adoptionPending(adopted)) && session && adoption.capable() && session.installation.ownership === "attached") {
        try { currentAdoption = native.inspectAdoption?.(session); } catch { /* Retain terminal audit data without granting a new action. */ }
      }
      const source = currentAdoption ?? adopted?.authority;
      if(source) status.adoption={phase:adopted?.phase??"available",revision:adopted?.revision??value.revision,previousInstallationId:id,resultingInstallationId:adopted?.resultingInstallationId??null,currentServiceExecutable:source.oldServiceExecutable,replacementServiceExecutable:source.newServiceExecutable,serviceLabel:source.target.serviceLabel,port:source.target.port,blockers:adopted?.blockers??[],error:adopted?.error??null};
      if(adopted&&adoptionPending(adopted))return{...status,actions:adopted.phase==="waiting"?["adoptCancel"]:[]};
      // An app older than this service has no update path here: show the way out instead of a bare
      // idle. No action is offered, not even adopt, whose view would replace this guidance.
      if (!OPEN_PHASES.has(recorded.phase) && appOlderThan(recorded.current, serviceVersion)) Object.assign(status, { phase: "error", actions: [],
        error: { code: APP_OLDER_THAN_SERVICE, message: APP_OLDER_THAN_SERVICE_MESSAGE, hint: APP_OLDER_THAN_SERVICE_HINT } });
      if (runtimeError || coordinationErrors.has(id)) return { ...status, actions: [], error: {
        code: "coordination_failed", message: "Desktop update paused. Rechecking the connection and saved update state.",
        hint: "Pacer will retry automatically. If this persists, quit and reopen Pacer; keep update recovery files in place.",
      } };
      if (deliveryErrors.has(id) && !status.error) status.error = {
        code: "notification_failed", message: "Update status notifications are delayed. Retrying automatically.",
        hint: "Update controls are still available.",
      };
      if (!initialized.has(id)) return { ...status, actions: [] };
      if (!liveSession(id)) return { ...status, actions: [] };
      return { ...status, actions: status.actions.filter(action => action !== "adopt" || !!currentAdoption) };
    },
    listStatuses: () => [...new Set([...known.keys(),...listAdoptions(ctx()).map(value=>value.installationId)])].map(id => runtime.status(id)),
    boundClientId: id => requireSession(id).desktopClientId,
    check: async request => { throw refusal(request.installationId); }, download: async request => { throw refusal(request.installationId); },
    restart: async request => { throw refusal(request.installationId); },
    cancel: async request => { throw refusal(request.installationId); },
    configure: request => { throw refusal(request.installationId); },
    refusal,
    async adopt(request){operational();installation(request.installationId);await adoption.adopt(request);return runtime.status(request.installationId);},
    async adoptCancel(request){operational();installation(request.installationId);await adoption.cancel(request);return runtime.status(request.installationId);},
    async start() {
      if (started) return; if (stopped) throw unavailable();
      started = true;
      try {
        await adoption.start();
        // Before any desktop connects: a stuck reservation must not block work until one does.
        await releaseStuck(true);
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
        await releaseStuck(false);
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
            // Recovery of an older updater's transaction is the only work; nothing is checked or started.
            await reconcile(id);
          } catch { failed(id); }
        }
        for (const id of pendingPublications.keys()) emit(id);
      } catch { runtimeError = true; }
      finally { ticking = false; if (!stopped) cancelTimer = schedule(tickSoon, 1000); }
    },
    async settled() { await adoption.settled(); while (jobs.size) await Promise.all([...jobs]); await publications; },
  };
  return runtime;
}
