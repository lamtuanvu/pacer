import { sha256 } from "../install/fsx";
import { runDoctor } from "../install/doctor";
import { saveDoctorReport } from "./doctor-fix";
import { existsSync, mkdirSync, readFileSync, writeFileSync, renameSync, rmSync } from "node:fs";
import { join } from "node:path";
import { PLANNERS, validateStrategy } from "../config/strategy";
import { formatRunnerId, runnerDefaults, parseRunnerId } from "../config/runner-id";
import { migrateStrategy } from "../config/migrate";
import { detect, starterStrategy } from "../install/init";
import { AGENT_BINS, type AgentId } from "../install/detection";
import { installPlanner } from "../install";
import { readManifest } from "../install/manifest";
import { uninstallPlanner } from "../install/uninstall";
import { pacerArgv } from "../install/self";
import { serviceBackend, type ServiceBackend } from "../service";
import { checkSetup } from "../setup/check";
import { withLock, withLockSync } from "./lock";
import { readJson, writeJsonAtomic } from "../fsutil";
import { loadStrategy } from "../config/strategy";
import { accountFolder } from "../install/role";
import { plannerPreview } from "../plugins/planner-preview";
import { restorePlannerInstall, UNDO_CAP_NOTE, UNDO_SWAP_NOTE } from "../plugins/planner-install";
import { currentVersion } from "../update/version";
import { PROTOCOL_VERSION } from "../api/protocol";
import type { Ctx } from "../types";
import { CoreError, toCoreError } from "./errors";
import * as config from "./config";
export { tryDelegation as onboardingTry } from "../onboarding/try";

export async function check(ctx: Ctx, options: {snapshotProbe?:boolean} = {}) {
  try { return await checkSetup(ctx,options); } catch (e) { throw toCoreError(e); }
}

/** Initialize configuration only; connecting agents requires separate consent. */
export async function init(ctx: Ctx, planner: string) {
  try {
    const id = parseRunnerId(planner);
    if (!id || id.host || !(PLANNERS as readonly string[]).includes(id.agent)) throw new CoreError("invalid_input", "unknown planner", `choose ${PLANNERS.join(', ')}`);
    const path = join(ctx.pacerHome, "strategy.yaml");
    if (existsSync(path)) await config.set(ctx, "planner", planner, {integrations: "skip"});
    else {
      const text = starterStrategy(await detect(ctx), planner);
      validateStrategy(Bun.YAML.parse(text), path);
      mkdirSync(ctx.pacerHome, {recursive: true});
      writeFileSync(path, text);
      migrateStrategy(path);
    }
    return {strategy: path};
  } catch (e) { throw toCoreError(e); }
}

export async function serviceStatus(ctx: Ctx) {
  try {
    const s = await serviceBackend(ctx).status(2000);
    return {installed: s.installed, running: s.running, ...(s.pid === null ? {} : {pid: s.pid})};
  } catch (e) { throw toCoreError(e); }
}

/** Kept so protocol 3 clients get a clear refusal; remove with the next protocol major (API-2). */
export function pluginInstall(): never {
  throw new CoreError("not_allowed", "pacer no longer ships an Orca plugin", "Use the pacer desktop app or pacer open. Remove an earlier install with: pacer uninstall --all, then remove pacer from Orca Settings > Plugins");
}

function plannerTarget(ctx:Ctx,agent:AgentId) {
  try {const s=loadStrategy(ctx);return s.planner.agent===agent?s.planner:agent;}catch{return agent;}
}
/** A plain-language note for each change; shown in the review sheet (board 17b). */
const CHANGE_NOTE = {
  create: "Pacer adds this file.",
  update: "Pacer updates its entries and keeps your edits.",
  restore: "Changed outside pacer; restored to the installed version",
  unchanged: "Matches the installed version",
  kept: "Yours. Pacer never edits it",
} as const;
export interface PreviewFile { path: string; change: keyof typeof CHANGE_NOTE; note: string }
/** Additive result field on agent.connect: whether the just-applied connect left an undoable snapshot. */
export interface AgentConnectUndo { available: boolean; revision?: string; reason?: string }
/** Short plain-language reason shown when a connect left nothing undoable (UI-12). */
const UNDO_REASON_TOO_LARGE = "too large to keep a copy";
const UNDO_REASON_SWAP = "a saved copy could not be kept";
const UNDO_REASON_NONE = "no pacer file changes to undo";
function undoAfterConnect(r: {record?: { undoConnect?: { revision?: string } }; notes: string[]}): AgentConnectUndo {
  const snap = r.record?.undoConnect;
  if (snap) return { available: true, revision: snap.revision };
  if (r.notes.includes(UNDO_CAP_NOTE)) return { available: false, reason: UNDO_REASON_TOO_LARGE };
  if (r.notes.includes(UNDO_SWAP_NOTE)) return { available: false, reason: UNDO_REASON_SWAP };
  return { available: false, reason: UNDO_REASON_NONE };
}
export async function agentPreview(ctx: Ctx, agent: AgentId) {
  // Preview remains available even when a CLI has not been installed yet.
  if (!Object.hasOwn(AGENT_BINS,agent)) throw new CoreError("invalid_input", `unknown agent: ${agent}`, `choose ${PLANNERS.join(', ')}`);
  const target=plannerTarget(ctx,agent);
  const account=typeof target==="object"?loadStrategy(ctx).accounts[target.account]:undefined;
  const folder=account?accountFolder(ctx,account):null;
  const root=join(ctx.home,agent==="claude-code"?".claude":`.${agent}`);

  const desired=await plannerPreview(ctx,agent,folder??(agent==="opencode"?join(ctx.env.XDG_CONFIG_HOME??join(ctx.home,".config"),"opencode"):root),folder&&typeof target==="object"?`${agent}#${target.account}`:agent,agent==="codex"?folder??ctx.env.CODEX_HOME:undefined);
  const changes=(desired.changes ?? desired.files.map(path => ({ path, change: "update" as const })))
    .map(file => ({ path: file.path, change: file.change, note: CHANGE_NOTE[file.change] ?? CHANGE_NOTE.update }));
  const preview={agent,...desired,files: desired.files, changes};
  const undoSnapshot = readManifest(ctx).planners[plannerKey(ctx, agent)]?.undoConnect;
  return {
    ...preview,
    revision: sha256(JSON.stringify({target, folder, ...preview})),
    ...(undoSnapshot ? {
      undoSnapshot: {
        revision: undoSnapshot.revision,
        at: undoSnapshot.at,
        files: undoSnapshot.files.map((file) => ({
          path: file.path,
          change: file.beforeHash ? ("restore" as const) : ("remove" as const),
        })),
      },
    } : {}),
  };
}

export async function agentConnect(ctx: Ctx, agent: AgentId, options: {consent?: boolean; preview_revision?: string} = {}) {
  if (options.consent !== true) throw new CoreError("not_allowed", "connecting an agent requires consent", "Review agent.preview, then pass consent: true");
  const preview = await agentPreview(ctx, agent);
  if (options.preview_revision !== undefined && options.preview_revision !== preview.revision)
    throw new CoreError("conflict", "The integration target changed after preview", "Review a fresh repair preview before applying changes.");
  const target = plannerTarget(ctx, agent);
  try {
    const r = await installPlanner({ctx, pacerArgv: pacerArgv(ctx.env), mcp: false, undoRevision: preview.revision}, target);
    // L4: tell the caller up front whether this connect left something undoable, instead
    // of discovering it only after the Undo button is clicked. Undo availability comes
    // from the host-built snapshot record, never from the client's guess.
    const undo = undoAfterConnect(r);
    return {installed: r.touched, undo};
  } catch (e) { throw toCoreError(e); }
}

/** The manifest key for an agent, mirroring installPlanner's plannerKey selection. */
function plannerKey(ctx: Ctx, agent: AgentId): string {
  const target = plannerTarget(ctx, agent);
  if (typeof target === "string") return target;
  const account = loadStrategy(ctx).accounts[target.account];
  return !account || account.source === "default" ? agent : `${agent}#${target.account}`;
}

/** Undo exactly the last file-changing connect, consent-gated to its snapshot, within 7 days. */
export async function agentUndo(ctx: Ctx, agent: AgentId, options: {consent?: boolean; preview_revision?: string} = {}) {
  if (options.consent !== true) throw new CoreError("not_allowed", "undoing a repair requires consent", "Review that pacer will restore the previous copies, then pass consent: true");
  // N4: undo is bound to the snapshot's revision; a missing or stale revision is refused.
  if (!options.preview_revision) throw new CoreError("conflict", "The undo target changed after preview", "Review a fresh repair preview before undoing.");
  const key = plannerKey(ctx, agent);
  try {
    const { restored, removed, reverted, kept } = await restorePlannerInstall(ctx, agent, key, options.preview_revision);
    return { restored, removed, reverted, kept };
  } catch (e) { throw toCoreError(e); }
}

export async function agentDisconnect(ctx: Ctx, agent: AgentId) {
  await agentPreview(ctx, agent);
  try {
    const r = await uninstallPlanner(ctx, agent);
    return {removed: r ? [...r.removed, ...r.restored, ...r.reverted] : []};
  } catch (e) { throw toCoreError(e); }
}

export function version(_ctx: Ctx) {
  return {pacer: currentVersion(), protocol: PROTOCOL_VERSION};
}

export async function serviceInstall(ctx:Ctx, consent:boolean, backend:Pick<ServiceBackend,"install"|"status">=serviceBackend(ctx)) {
  if(consent!==true)throw new CoreError("not_allowed","installing the login service requires consent","Pass consent: true to run pacer in the background at login");
  try {
    return await withLock(ctx,"setup-install",async()=>{const notes=await backend.install();if(notes.reloadPending)return {installed:true,running:true,restarting:true};const s=await backend.status(2000);return {installed:s.installed,running:s.running};},{timeoutMs:0});
  }catch(e){if(e instanceof Error&&e.message.startsWith("timed out waiting for"))throw new CoreError("conflict","setup installation is already running");throw toCoreError(e);}
}

export function skipNotificationSetup(ctx: Ctx) {
  try {
    // The config lock serialises concurrent setup.skip calls. Other settings.json
    // writers (notifications.set and level reads) do not take it yet.
    return withLockSync(ctx, "config", () => {
      const file = join(ctx.pacerHome, "settings.json");
      const settings = readJson<Record<string, unknown>>(file) ?? {};
      const setup = (settings.setup && typeof settings.setup === "object") ? { ...(settings.setup as Record<string, unknown>) } : {};
      setup.notifications_skipped = true;
      writeJsonAtomic(file, { ...settings, setup });
      return { skipped: true };
    });
  } catch (e) { throw toCoreError(e); }
}

export function onboardingSkip(ctx:Ctx) {
  const dir=join(ctx.pacerHome,"onboarding"),path=join(dir,"skipped"),tmp=join(dir,`.skipped-${crypto.randomUUID()}`);
  try {
    mkdirSync(dir,{recursive:true,mode:0o700});
    writeFileSync(tmp,"",{flag:"wx",mode:0o600});renameSync(tmp,path);
    return {skipped:true};
  }catch(e){throw toCoreError(e);}finally{rmSync(tmp,{force:true});}
}

/** The diagnostics and repair target of a doctor report; the caller stamps and stores the report. */
export async function doctorParts(ctx: Ctx) {
  try {
    const checks = await runDoctor(ctx);
    let planner: string | undefined;
    let repairAvailable = false;
    try {
      const strategy = loadStrategy(ctx);
      planner = formatRunnerId({...strategy.planner, host: null}, runnerDefaults(strategy.accounts));
      const account = strategy.accounts[strategy.planner.account];
      repairAvailable = !!account && (account.source === "default" || !!accountFolder(ctx, account));
    } catch { /* The strategy diagnostic reports missing or invalid configuration. */ }
    return { checks, ...(planner ? {planner, repairAvailable} : {}) };
  }
  catch (e) { throw toCoreError(e); }
}

/** Read diagnostics and run fixed isolated handler fixtures; also prune expired undo files without repairing installations. */
export async function doctor(ctx: Ctx) {
  try {
    const { checks, ...target } = await doctorParts(ctx);
    const report = { checkedAt: ctx.now, checks, ...target };
    saveDoctorReport(ctx, report);
    return report;
  }
  catch (e) { throw toCoreError(e); }
}

/** The planner integrations' record hashes, which the setup gate's fingerprint compares between runs. */
export function integrationHashes(ctx: Ctx): Record<string, string> {
  const hashes: Record<string, string> = {};
  for (const [key, record] of Object.entries(readManifest(ctx).planners)) hashes[key] = sha256(JSON.stringify(record));
  return hashes;
}

/** Startup/update gate: bounded doctor view, fingerprint, and whether the full-window stage can skip. */
export async function health(
  ctx: Ctx,
  params: { trigger?: "startup" | "update" | "manual" } = {},
  options: { snapshotProbe?: boolean } = {},
) {
  try {
    const { aggregateSetupHealth, fingerprintFromReport, shouldSkipFullWindow } = await import("../view-model/setup-health");
    const {
      readSetupHealthPass,
      writeSetupHealthPass,
      setupHealthRequired,
      clearSetupHealthRequired,
    } = await import("../install/setup-health-store");
    const started = Date.now();
    const previous = readSetupHealthPass(ctx);
    const forced = params.trigger === "update" || setupHealthRequired(ctx);
    const trigger =
      params.trigger === "update" || (forced && params.trigger !== "manual")
        ? "update"
        : (params.trigger ?? "startup");

    const reportDoctor = await doctor(ctx);
    // Removable-volume probes are Diagnostics-only; keep the gate bounded.
    const checks = reportDoctor.checks.filter(c => !c.name.startsWith("Removable volume "));
    const checklist = await check(ctx, options);
    const checkedAt = ctx.now;
    const settings = readJson<Record<string, unknown>>(join(ctx.pacerHome, "settings.json")) ?? {};
    const setupSettings = (settings.setup && typeof settings.setup === "object") ? settings.setup as Record<string, unknown> : {};
    const notificationsSkipped = setupSettings.notifications_skipped === true;
    const report = aggregateSetupHealth({
      checks,
      checklist,
      trigger,
      checkedAt,
      durationSeconds: (Date.now() - started) / 1000,
      notificationsSkipped,
    });
    const version = currentVersion();
    const versions = { appVersion: version, serviceVersion: version, integrationHashes: integrationHashes(ctx) };
    const fingerprint = fingerprintFromReport(report, versions);
    writeSetupHealthPass(ctx, {
      fingerprint,
      trigger,
      outcome: report.outcome,
      durationSeconds: report.durationSeconds,
    });
    clearSetupHealthRequired(ctx);
    const skipFullWindow =
      !forced &&
      shouldSkipFullWindow(previous?.fingerprint ?? null, versions) &&
      report.attentionCount === 0;
    return {
      ...report,
      fingerprint,
      skipFullWindow,
      planner: reportDoctor.planner,
      repairAvailable: reportDoctor.repairAvailable,
    };
  } catch (e) {
    throw toCoreError(e);
  }
}
