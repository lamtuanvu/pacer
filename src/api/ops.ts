import { OP_SCHEMAS } from "@pacer/protocol-schema/client/ops";
import { delegateParams } from "@pacer/protocol-schema/client/params/tasks-api";
import { validBase } from "../tasks/api";
import { id, interactive } from "@pacer/protocol-schema/client/op-schemas/core";
export { draft } from "@pacer/protocol-schema/client/op-schemas/core";
import { isUpgradeOperation, UPGRADE_REFUSAL } from "./caller-policy";
import { assertPersonReview } from "../workflow/person-review";
import { sharedHandover, triggerHandover } from "../tasks/handover-service";
import { runningWork, workCounts } from "../service/running-work";
import { restartAfterUpdate } from "../service";
import { sshSuggestions } from "../remote/ssh-config";
import { authorizeWorkOperation, submitWork, delegateChild, scopedWorkTree, scopedWorkEvents, reviewWork, retryWork, answerWork, stopWork, waitWork } from "../core/work";
import { listWork, setWorkDependencies, waiveWorkDependency } from "../dispatch/work";
import { listDispatchModels, refreshObservations } from "../dispatch/refresh";
import { insightsSummary } from "../insights/summary";
import { dispatchAnalytics, resetLearning, recordWorkReview } from "../dispatch/learning";
import { getWork } from "../dispatch/work";
import { loadRunStepIndex, ordinaryVisibilityOfRecord } from "../workflow/ordinary-list";
import { pageVisibleTasks } from "../workflow/task-page";
import { dispatchConfigSchema } from "../dispatch/types";
import { explainDispatch } from "../core/dispatch-explain";
import { searchFiles } from "../core/files-search";
import { importIssue, searchIssues, type IssueDeps } from "../core/issue-import";
import { enforcementDiagnostics, probeNativeControl } from "../dispatch/enforcement";
import { recordConsent } from "../dispatch/certification-schedule";
import { authorizeEnforcementToken } from "../dispatch/enforcement-token";
import { appendWorkEvent, dispatchDatabase, updateWorkDecision } from "../dispatch/store";
import { enforcementExclusion } from "../dispatch/enforcement";
import { isWorkflowExecutorTask } from "../workflow/step-task";
import { clientControlOps } from "./ops-client-control";
import pkg from "../../package.json";
import { PROTOCOL_VERSION } from "./protocol";
import { desktopUpdateOps } from "./ops-desktop-update";
import { desktopReconciliationOps } from "./ops-desktop-reconciliation";
import { captureBroker } from "../desktop/capture-broker";
import { desktopOps } from "./ops-desktop";
import { resolvePolicyRepoInput } from "../core/project-policy";
import * as projectStrategies from "../core/project-strategies";
import { pruneTasks, restoreTask } from "../tasks/retention";
import { pacerArgv } from "../install/self";
import * as plugins from "../core/plugins";
import * as apps from "../apps";
import * as attention from "../core/attention";
import { taskDetail, retryOptions } from "../core/task-detail";
import { requireRepoDirectory, listReposWithBranches, addRepo, removeRepo } from "../core/repos";
import { apiTask, apiTaskPage } from "./read-model/tasks";
import { appendActivity, readActivity } from "../activity/log";
import * as delegationPause from "../core/pause";
import * as modeHold from "../core/mode-hold";
import { checkAccountUsage, type AccountUsageCheckDeps } from "../core/account-usage-check";
import { checkRunner, type RunnerCheckDeps } from "../core/runner-check";
import { sessionOps } from "./ops-session";
import { msgOps } from "./ops-msg";
import { workflowOps } from "./ops-workflow";
import { canvasOps } from "./ops-canvas";
import { pluginToolOps } from "./ops-plugin-tools";
import { canvasCommentOps } from "./ops-canvas-comments";
import { terminalOps } from "./ops-terminal";
import { assistantOps } from "./ops-assistant";
import { z } from "zod";
import type { TerminalDeps } from "../terminal/open";
import { openInTerminal } from "../terminal/open";
import { detectAvailableAgents } from "../install/detection";
import { getJob, listJobs, cancelJob, startJob } from "../jobs/registry";
import { build as buildStrategy } from "../strategy/launcher";
import * as core from "../core";
import { callerIdentity, send as sendMessage } from "../session/send";
import * as accounts from "../core/accounts";
import * as endpoints from "../core/endpoints";
import * as opencodeSetup from "../core/opencode-setup";
import { availableModels } from "../models/available";
import { redactEndpointMessage } from "../endpoints/state";
import { deleteKey } from "../endpoints/keys";
import * as executorSettings from "../core/executor-settings";
import * as runnerModels from "../core/runner-models";
import * as tierTargets from "../core/tier-targets";
import * as runnersConfig from "../core/runners-config";
import * as routingConfig from "../core/routing-config";
import * as config from "../core/config";
import * as setup from "../core/setup";
import * as notify from "../core/notify";
import * as clients from "../clients/registry";
import * as notificationHealth from "../core/notification-health";
import { notificationsCheck } from "../install/notifications-check";
import { publishConfigChange } from "../core/events";
import { refreshAccountUsage, refreshAllUsage } from "../usage/refresh";
import { loadStrategy } from "../config/strategy";
import { CoreError, toCoreError } from "../core/errors";
import { isExecutorSession } from "../install/role";
import * as strategy from "../strategy/service";
import { publish } from "../link/publish";
import { checkForUpdate, updateAvailable } from "../update/check";
import { defaultUpdateDeps, installManager, runUpdate, type UpdateDeps, type UpdateManager } from "../update/update";
import { MANAGED_BY_DESKTOP_MESSAGE, ownerRefusal } from "../install/owner";
import { currentVersion } from "../update/version";
import { EXECUTOR_DELEGATE_ERROR, type SpawnRunner, parseDelegateBrief, spawnRunner, summarizeTask, difficultyWarning } from "../tasks/api";
import { readTask, updateTask, withTaskLock } from "../tasks/store";
import type { Ctx } from "../types";
import { callerParticipant } from "../messaging/participants";
import { delegateDiagnosticFix, recheckDiagnostic, type RunDoctor } from "../core/doctor-fix";

export const LEGACY_TASK_LIST = Symbol("legacy task summaries");

export interface OpDeps {
  appAuthenticated?: boolean;
  /**
   * In-process callers (CLI, MCP): the messaging participant when no planner session is detected. Never taken from
   * request fields; the HTTP service sets `human` only for a bearer request that also presents a valid app session.
   */
  participant?: string;
  /** Set only by the running service for a request it answers. It holds the one plugin host that plugin tools run on. */
  inService?: true;
  usageRefreshDone?: () => Promise<void>;
  onboardingRoute?: import("../onboarding/try").TryDeps["route"];
  snapshotProbe?: boolean;
  terminalPresetsOnly?: boolean;
  client?: string;
  /** The calling client instance, which identifies a `task.send` driving-lease holder. */
  clientInstance?: import("../session/send").ClientInstance;
  delegate?: typeof core.tasks.delegate;
  runnerCheck?: RunnerCheckDeps;
  accountUsageCheck?: AccountUsageCheckDeps;
  terminal?: Partial<TerminalDeps>;
  openInTerminal?: typeof openInTerminal;
  spawnRunner?: SpawnRunner;
  endpoint?: endpoints.EndpointDeps;
  openTerminal?: typeof openInTerminal;
  runUpdate?: typeof runUpdate;
  update?: Partial<Pick<UpdateDeps, "standalone" | "execPath">>;
  /** The login-service backend `service.install` drives (tests inject one). */
  service?: Parameters<typeof setup.serviceInstall>[2];
  gh?: IssueDeps["gh"];
  /** Runs the doctor for `doctor.fix.delegate` and the recheck after an accepted fix. */
  doctor?: RunDoctor;
  /** Receives the background recheck that follows accepting a diagnostics fix task. */
  diagnosticRecheck?: (pending: Promise<void>) => void;
}
export interface OpDef<P extends z.ZodTypeAny = z.ZodTypeAny> { description: string; params: P; handler: (ctx: Ctx, p: z.infer<P>, deps: OpDeps) => unknown }

const op = <P extends z.ZodTypeAny>(d: OpDef<P>) => d as unknown as OpDef;

async function endpointAction<T>(key: string | undefined, action: () => T | Promise<T>): Promise<T> {
  try { return await action(); }
  catch (error) {
    const safe = toCoreError(error);
    throw new CoreError(safe.code, redactEndpointMessage(safe.message, [key ?? ""]));
  }
}
async function strategyAction<T>(action: () => T | Promise<T>): Promise<T> {
  try { return await action(); } catch (e) {
    const error = toCoreError(e);
    throw new CoreError(error.code, error.message, error.hint ?? "Use strategy.list to choose a strategy and strategy.preview to validate a draft.");
  }
}
/** Who updates this installation when it is not `pacer update`: the desktop owner (ADR 0021) or the install method. */
function updateManager(ctx: Ctx, update: Pick<UpdateDeps, "env" | "execPath">): UpdateManager | undefined {
  return ownerRefusal(ctx, "update") ? {by: "desktop", message: MANAGED_BY_DESKTOP_MESSAGE} : installManager(update);
}
const MANAGED_UPDATE_HINT = "This installation is updated by its own installer, not by this service.";

async function applyUpdate(ctx: Ctx, deps: OpDeps) {
  const update = {...defaultUpdateDeps(ctx), restartService: async (path: string) => ({restarted: await restartAfterUpdate(ctx, path)}), ...deps.update};
  const manager = updateManager(ctx, update);
  if (manager) throw new CoreError("not_allowed", manager.message, MANAGED_UPDATE_HINT);
  // Reuse the CLI's install-method checks without letting it replace the daemon
  // binary in-process. With standalone:false it always stops before fetching.
  const preflight = await runUpdate({check: false}, {...update, standalone: false});
  if (!update.standalone || !preflight.err.startsWith("pacer update: this pacer runs from source")) {
    const message = preflight.err.replace(/^pacer update: /, "");
    throw new CoreError("not_allowed", message, update.standalone ? undefined : "Install a release build to update from this screen.");
  }
  const job=await startJob(ctx,"update.apply","pacer",["Download","Verify","Replace","Refresh integrations","Restart"],async step=>{
    const result=await (deps.runUpdate ?? runUpdate)({check:false},{...update,progress:(name,state,detail)=>{
      if(state==='running') step.start(name,detail);
      else if(state==='passed') step.pass(name,detail);
      else step.skip(name,detail);
    }});
    if(result.code!==0) throw new Error(result.err);
  },{awaitRestart:true});
  return {job};
}

async function mutation<T>(ctx: Ctx, area: string, action: () => T | Promise<T>): Promise<T> {
  const result = await action();
  await publishConfigChange(ctx, area);
  return result;
}

/** Check before any liveness refresh, label write, process signal or spawn. */
/**
 * task.retry on a work root a person started restarts it as managed work, keeping its lineage, worktree and delegation
 * policy. The request id is stable per revision, so a repeated click retries once. Other managed work returns null.
 */
function userStartedRetry(ctx: Ctx, id: string, expectRev: number | undefined, executor: string | undefined, deps: OpDeps) {
  const task = readTask(ctx, id);
  if (!task || !core.tasks.userStartedRoot(ctx, task)) return null;
  const rev = expectRev ?? task.rev;
  return retryWork(ctx, id, { expectRev: rev, requestId: `retry-${id}-${rev}`, ...(executor ? { executor } : {}) }, deps.spawnRunner ?? spawnRunner).then(summarizeTask);
}
/** Accepting a diagnostics fix task reruns its check in the background; clients refresh on the config event. */
function recheckAfterAccept(ctx: Ctx, id: string, deps: OpDeps): void {
  if (!readTask(ctx, id)?.diagnosticCheck) return;
  const pending = recheckDiagnostic(ctx, id, deps.doctor ?? setup.doctor).then(() => {}, error => {
    appendActivity(ctx, {kind: "config", level: "warn", text: `Diagnostics recheck failed: ${toCoreError(error).message}`, taskId: id});
  });
  deps.diagnosticRecheck?.(pending);
}
function taskMutation<T>(ctx: Ctx, id: string, expect: number | undefined, action: () => T): T {
  return withTaskLock(ctx, id, () => {
    const task = readTask(ctx, id);
    if (!task) throw new CoreError("unknown_task", `unknown task ${id}`);
    core.tasks.checkRev(ctx, task, expect);
    return action();
  });
}

function appTerminal(deps: OpDeps, requestId?: string) {
  return (ctx: Ctx, options: import("../terminal/open").TerminalOptions, terminalDeps?: Partial<TerminalDeps>) =>
    (deps.openTerminal ?? deps.openInTerminal ?? openInTerminal)(ctx,
      deps.appAuthenticated ? {...options,target:"builtin",requestId} : options,terminalDeps);
}

async function interactiveTerminal(ctx: Ctx, p: z.infer<typeof interactive>, deps: OpDeps) {
  const commands = {
    "account-add": ["account", "add"], "account-add-orca": ["account", "add", "--orca"],
    "runner-add": ["runner", "add"], init: ["init"],
  };
  return appTerminal(deps,p.request_id)(ctx, {
    argv: [...pacerArgv(ctx.env), ...commands[p.interactive]], title: "pacer settings", worktree: p.worktree,
  }, deps.terminal);
}

export const OPS: Record<string, OpDef> = {
  ...clientControlOps,
  "snapshot.get": op({ ...OP_SCHEMAS["snapshot.get"], handler: async ctx => (await import("./events")).liveSnapshot(ctx) }),
  "api.list": op({ ...OP_SCHEMAS["api.list"], handler: (_ctx, p) => ({ protocol: PROTOCOL_VERSION, pacer: pkg.version, ...p,
      ops: opNames().filter(name => (!p.prefix || name.startsWith(p.prefix)) && (!p.search || `${name} ${OPS[name].description}`.toLowerCase().includes(p.search.toLowerCase())))
        .map(name => ({ name, description: OPS[name].description })),
    }) }),
  "api.describe": op({ ...OP_SCHEMAS["api.describe"], handler: (_ctx, p) => {
      if (!Object.hasOwn(OPS, p.name)) throw new CoreError("unknown_op", "Unknown operation", "Use api.list to discover supported operation names.");
      return { protocol: PROTOCOL_VERSION, pacer: pkg.version, name: p.name,
        description: OPS[p.name].description, params: z.toJSONSchema(OPS[p.name].params) };
    } }),
 ...sessionOps, ...msgOps, ...workflowOps, ...canvasOps, ...canvasCommentOps, ...pluginToolOps, ...terminalOps, ...desktopOps, ...assistantOps,
  ...desktopUpdateOps, ...desktopReconciliationOps,
  "project.strategy.list": op({ ...OP_SCHEMAS["project.strategy.list"], handler: ctx => projectStrategies.list(ctx) }),
  "project.strategy.get": op({ ...OP_SCHEMAS["project.strategy.get"], handler: (ctx, p) => projectStrategies.get(ctx, p.repo) }),
  "project.strategy.set": op({ ...OP_SCHEMAS["project.strategy.set"], handler: (ctx, p) => mutation(ctx, "project-strategies", () => projectStrategies.set(ctx, p.repo, p.executors, p.expect_rev)) }),
  "project.strategy.remove": op({ ...OP_SCHEMAS["project.strategy.remove"], handler: (ctx, p) => mutation(ctx, "project-strategies", () => projectStrategies.remove(ctx, p.repo, p.expect_rev)) }),
  "activity.list": op({ ...OP_SCHEMAS["activity.list"], handler: (ctx, p) => readActivity(ctx, p) }),
  "delegation.pause": op({ ...OP_SCHEMAS["delegation.pause"], handler: (ctx, p) => mutation(ctx, "delegation", async () => {const result=delegationPause.pause(ctx,p);await publish(ctx,[{type:"pause",data:result}]);appendActivity(ctx,{kind:"config",level:"info",text:`Delegation paused for ${p.for}`});return result;}) }),
  "delegation.resume": op({ ...OP_SCHEMAS["delegation.resume"], handler: ctx => mutation(ctx, "delegation", async () => {const result=delegationPause.resume(ctx);await publish(ctx,[{type:"pause",data:{removed:true}}]);appendActivity(ctx,{kind:"config",level:"info",text:"Delegation resumed"});return result;}) }),
  "mode.hold": op({ ...OP_SCHEMAS["mode.hold"], handler: (ctx, p) => mutation(ctx, "mode", () => modeHold.holdMode(ctx, p)) }),
  "mode.release": op({ ...OP_SCHEMAS["mode.release"], handler: ctx => mutation(ctx, "mode", () => modeHold.releaseMode(ctx)) }),
  "agent.detect": op({ ...OP_SCHEMAS["agent.detect"], handler: (ctx, p) => detectAvailableAgents(ctx, p) }),
  "job.get": op({ ...OP_SCHEMAS["job.get"], handler: (ctx, p) => getJob(ctx, p.id) }),
  "job.list": op({ ...OP_SCHEMAS["job.list"], handler: (ctx, p) => listJobs(ctx, p) }),
  "job.cancel": op({ ...OP_SCHEMAS["job.cancel"], handler: (ctx, p) => cancelJob(ctx, p.id) }),
  "task.ask": op({ ...OP_SCHEMAS["task.ask"], handler: (ctx,p) => {
    core.tasks.requireAskingExecutor(ctx,p.id);
    return core.tasks.ask(ctx,p.id,p.text);
  } }),
  "client.register": op({ ...OP_SCHEMAS["client.register"], handler: (ctx, { capture, ...options }) => {
      const registration = clients.register(ctx, options);
      return capture
        ? { ...registration, capture_worker: captureBroker(ctx.pacerHome).register(registration.client_id) }
        : registration;
    } }),
  "client.heartbeat": op({ ...OP_SCHEMAS["client.heartbeat"], handler: (ctx, p) => clients.heartbeat(ctx, p.client_id, p) }),
  "client.list": op({ ...OP_SCHEMAS["client.list"], handler: ctx => clients.list(ctx) }),
  "account.list": op({ ...OP_SCHEMAS["account.list"], handler: ctx => accounts.list(ctx) }),
  "account.signin": op({ ...OP_SCHEMAS["account.signin"], handler: (ctx, p, deps) => "interactive" in p ? interactiveTerminal(ctx,p,deps) : accounts.signin(ctx, p.name, {...p,target:deps.appAuthenticated?"builtin":p.target,requestId:p.request_id}, deps.terminal) }),
  "account.add": op({ ...OP_SCHEMAS["account.add"], handler: (ctx, p, deps) => mutation(ctx, "accounts", async () => {
      if ("source" in p) return opencodeSetup.addOpencodeAccount(ctx, p, deps.endpoint);
      if (p.kind === "endpoint") return endpointAction(p.key, () => endpoints.addEndpoint(ctx, p, deps.endpoint));
      const {migrated} = await accounts.add(ctx, p);
      return {...(migrated ? {migrated} : {}), account: (await accounts.list(ctx)).find(a => a.name === p.name)!};
    }) }),
  "executor.setup.candidates": op({ ...OP_SCHEMAS["executor.setup.candidates"], handler: (ctx, _p, deps) => opencodeSetup.setupCandidates(ctx, deps.endpoint) }),
  "executor.setup.models": op({ ...OP_SCHEMAS["executor.setup.models"], handler: (ctx, p, deps) => opencodeSetup.setupModels(ctx, p, deps.endpoint) }),
  "executor.setup.connect": op({ ...OP_SCHEMAS["executor.setup.connect"], handler: (ctx, p) => endpointAction(p.key, () => opencodeSetup.connectWithKey(ctx, p.provider)) }),
  "executor.models.available": op({ ...OP_SCHEMAS["executor.models.available"], handler: (ctx, p, deps) => {
    if (!loadStrategy(ctx).runners[p.runner]) throw new CoreError("invalid_input", `unknown runner ${p.runner}`);
    return availableModels(ctx, p.runner, {refresh: p.refresh, deps: deps.endpoint, agents: true});
  } }),
  "account.models": op({ ...OP_SCHEMAS["account.models"], handler: (ctx, p, deps) => endpointAction(p.key, () => endpoints.listModels(ctx, p, deps.endpoint)) }),
  "account.edit": op({ ...OP_SCHEMAS["account.edit"], handler: (ctx, p, deps) => mutation(ctx, "accounts", () => endpointAction(p.key, () => endpoints.editEndpoint(ctx, p, deps.endpoint))) }),
  "account.test": op({ ...OP_SCHEMAS["account.test"], handler: (ctx, p, deps) => mutation(ctx, "accounts", () => endpointAction(undefined, () => endpoints.testEndpoint(ctx, p.name, deps.endpoint))) }),
  "account.adopt": op({ ...OP_SCHEMAS["account.adopt"], handler: (ctx, p, deps) => mutation(ctx, "accounts", () => endpointAction(p.key, () => endpoints.adoptEndpoint(ctx, p, deps.endpoint))) }),
  "account.remove": op({ ...OP_SCHEMAS["account.remove"], handler: (ctx, p) => mutation(ctx, "accounts", async () => { const stored = loadStrategy(ctx).accounts[p.name]?.connection?.key; const {migrated} = await accounts.remove(ctx, p.name, {deleteHome: p.delete_home}); if (p.delete_key && stored && (stored === "file" || stored === "keychain")) await deleteKey(ctx, p.name, stored); return {removed: true, ...(migrated ? {migrated} : {})}; }) }),
  "account.set": op({ ...OP_SCHEMAS["account.set"], handler: (ctx, p) => mutation(ctx, "accounts", () => accounts.setAllowPaid(ctx, p.name, p.allow_paid)) }),
  "runner.add": op({ ...OP_SCHEMAS["runner.add"], handler: (ctx, p, deps) => "interactive" in p ? interactiveTerminal(ctx,p,deps) : mutation(ctx, "runners", async () => {
    const {id, migrated} = await runnersConfig.add(ctx, p);
    return {id, ...(migrated ? {migrated} : {}), ...(p.test !== false ? {job: await checkRunner(ctx, id, deps.runnerCheck)} : {})};
  }) }),
  "runner.check": op({ ...OP_SCHEMAS["runner.check"], handler: (ctx, p, deps) => checkRunner(ctx, p.id, deps.runnerCheck) }),
  "runner.settings.get": op({ ...OP_SCHEMAS["runner.settings.get"], handler:ctx=>executorSettings.readExecutorSettings(ctx) }),
  "runner.settings.save": op({ ...OP_SCHEMAS["runner.settings.save"], handler:(ctx,p)=>mutation(ctx,"runners",()=>executorSettings.saveExecutorSettings(ctx,p)) }),
  "runner.models.get": op({ ...OP_SCHEMAS["runner.models.get"], handler:(ctx,p)=>runnerModels.readRunnerModels(ctx,p.id) }),
  "runner.models.set": op({ ...OP_SCHEMAS["runner.models.set"], handler:(ctx,p)=>mutation(ctx,"runners",()=>runnerModels.saveRunnerModels(ctx,p)) }),
  "runner.models.set_many": op({ ...OP_SCHEMAS["runner.models.set_many"], handler:(ctx,p)=>mutation(ctx,"runners",()=>runnerModels.saveRunnerModelsMany(ctx,p)) }),
  "runner.set": op({ ...OP_SCHEMAS["runner.set"], handler:(ctx,p)=>mutation(ctx,"runners",()=>runnersConfig.set(ctx,p.id,p)) }),
  "runner.reorder": op({ ...OP_SCHEMAS["runner.reorder"], handler:(ctx,p)=>mutation(ctx,"runners",()=>runnersConfig.reorder(ctx,p.ids)) }),
  "runner.remove": op({ ...OP_SCHEMAS["runner.remove"], handler: (ctx, p) => mutation(ctx, "runners", async () => { const {migrated} = await runnersConfig.remove(ctx, p.id); return {removed: true, ...(migrated ? {migrated} : {})}; }) }),
  "routing.get": op({ ...OP_SCHEMAS["routing.get"], handler: ctx => routingConfig.get(ctx) }),
  "routing.set": op({ ...OP_SCHEMAS["routing.set"], handler: (ctx, p) => mutation(ctx, "routing", () => routingConfig.set(ctx, p.rules)) }),
  "host.add": op({ ...OP_SCHEMAS["host.add"], handler: (ctx, p) => mutation(ctx, "hosts", () => core.hosts.add(ctx, p)) }),
  "host.suggest": op({ ...OP_SCHEMAS["host.suggest"], handler: (ctx, p) => { const names = core.hosts.suggest(ctx); return p.details ? sshSuggestions(ctx.home).filter(alias => names.includes(alias.name)) : names; } }),
  "host.get": op({ ...OP_SCHEMAS["host.get"], handler: (ctx, p) => core.hosts.detail(ctx, p.alias) }),
  "host.set": op({ ...OP_SCHEMAS["host.set"], handler: (ctx, p) => mutation(ctx, "hosts", () => core.hosts.set(ctx, p.alias, p)) }),
  "host.repo.map": op({ ...OP_SCHEMAS["host.repo.map"], handler: (ctx, p) => mutation(ctx, "hosts", () => core.hosts.mapRepo(ctx, p.alias, p.key, p.path)) }),
  "host.repo.setup": op({ ...OP_SCHEMAS["host.repo.setup"], handler: async (ctx, p) => ({job: await core.hosts.setupJob(ctx, p.alias, p.key, p)}) }),
  "host.account.add": op({ ...OP_SCHEMAS["host.account.add"], handler: (ctx, p) => mutation(ctx, "hosts", () => core.hosts.addAccount(ctx, p.alias, p.account, p.home)) }),
  "host.clean": op({ ...OP_SCHEMAS["host.clean"], handler: async (ctx, p) => p.dry_run ? core.hosts.clean(ctx, p.alias, {dryRun: true}) : {job: await core.hosts.cleanJob(ctx, p.alias)} }),
  "host.terminal": op({ ...OP_SCHEMAS["host.terminal"], handler: (ctx, p, deps) => core.hosts.terminal(ctx, p.alias, appTerminal(deps,p.request_id),{builtin:!!deps.appAuthenticated}) }),
  "host.remove": op({ ...OP_SCHEMAS["host.remove"], handler: (ctx, p) => mutation(ctx, "hosts", () => core.hosts.remove(ctx, p.alias)) }),
  "config.get": op({ ...OP_SCHEMAS["config.get"], handler: async ctx => {
    const base = config.get(ctx);
    const { configHostParts } = await import("./config-host-bridge");
    return { ...base, ...configHostParts(ctx) };
  } }),
  "config.set": op({ ...OP_SCHEMAS["config.set"], handler: async (ctx, p, deps) => { const {notes, ...result} = await config.set(ctx, p.key, p.value, {...p, terminalPresetsOnly: deps.terminalPresetsOnly, backendReady: async (...a) => (await import("../exec/backend")).backendAvailable(...a)}); return result; } }),
  "notifications.get": op({ ...OP_SCHEMAS["notifications.get"], handler: ctx => notify.getLevel(ctx) }),
  "notifications.set": op({ ...OP_SCHEMAS["notifications.set"], handler: (ctx, p) => mutation(ctx, "config", () => notify.setNotifications(ctx, {level: p.level, sound: p.sound})) }),
  "notifications.test": op({ ...OP_SCHEMAS["notifications.test"], handler: (ctx, _p, _deps) => notificationHealth.testNotification(ctx) }),
  "notifications.ack": op({ ...OP_SCHEMAS["notifications.ack"], handler: async (ctx, p, _deps) => {
    const entry = clients.list(ctx).find(c => c.client_id === p.client_id);
    if (!entry || entry.kind !== "desktop") throw new CoreError("not_allowed", "notifications.ack requires a live desktop client");
    return notificationHealth.ackNotification(ctx, p.client_id, p.key, p.delivered, p.error);
  } }),
  "notifications.request": op({ ...OP_SCHEMAS["notifications.request"], handler: (ctx, p, _deps) => notificationHealth.requestAuthorization(ctx, { wait_s: p.wait_s }) }),
  "notifications.health": op({ ...OP_SCHEMAS["notifications.health"], handler: (ctx, _p, _deps) => notificationsCheck(ctx) }),
  "setup.skip": op({ ...OP_SCHEMAS["setup.skip"], handler: (ctx, _p, _deps) => mutation(ctx, "config", () => setup.skipNotificationSetup(ctx)) }),
  "machine.get": op({ ...OP_SCHEMAS["machine.get"], handler: async ctx => { const m = await import("../identity"); return m.machineView(await m.ensureIdentity(ctx), await m.cloneSuspected(ctx)); } }),
  "machine.set": op({ ...OP_SCHEMAS["machine.set"], handler: (ctx, p) => mutation(ctx, "machine", async () => { const m = await import("../identity"); await m.setMachineName(ctx, p.name, p.expect_rev); return m.machineView(await m.ensureIdentity(ctx), await m.cloneSuspected(ctx)); }) }),
  "machine.rotate": op({ ...OP_SCHEMAS["machine.rotate"], handler: ctx => mutation(ctx, "machine", async () => { const { rotateIdentity } = await import("../identity"); const r = await rotateIdentity(ctx); return { oldId: r.oldId, newId: r.newId }; }) }),
  "doctor.run": op({ ...OP_SCHEMAS["doctor.run"], handler: (ctx) => setup.doctor(ctx) }),
  "doctor.fix.delegate": op({ ...OP_SCHEMAS["doctor.fix.delegate"], handler: (ctx, p, deps) => {
      if (isExecutorSession(ctx)) throw new CoreError("not_allowed", EXECUTOR_DELEGATE_ERROR);
      return delegateDiagnosticFix(ctx, p, { doctor: deps.doctor ?? setup.doctor, delegate: params => callOp(ctx, "task.delegate", params, deps) });
    } }),
  "setup.health": op({ ...OP_SCHEMAS["setup.health"], handler: (ctx, p, deps) => setup.health(ctx, { trigger: p.trigger }, { snapshotProbe: deps.snapshotProbe }) }),
  "setup.check": op({ ...OP_SCHEMAS["setup.check"], handler: (ctx, _p, deps) => setup.check(ctx, {snapshotProbe:deps.snapshotProbe}) }),
  "setup.init": op({ ...OP_SCHEMAS["setup.init"], handler: (ctx, p) => mutation(ctx, "setup", () => setup.init(ctx, p.planner)) }),
  "service.install": op({ ...OP_SCHEMAS["service.install"], handler: (ctx, p, deps) => mutation(ctx, "setup", () => setup.serviceInstall(ctx, p.consent, deps.service)) }),
  "onboarding.try": op({ ...OP_SCHEMAS["onboarding.try"], handler: (ctx, _p, deps) => mutation(ctx, "setup", () => setup.onboardingTry(ctx, {route: deps.onboardingRoute, delegate: deps.delegate, spawnRunner: deps.spawnRunner})) }),
  "onboarding.skip": op({ ...OP_SCHEMAS["onboarding.skip"], handler: ctx => mutation(ctx, "setup", () => setup.onboardingSkip(ctx)) }),
  "service.status": op({ ...OP_SCHEMAS["service.status"], handler: ctx => setup.serviceStatus(ctx) }),
  "work.pause": op({ ...OP_SCHEMAS["work.pause"], handler: async (ctx, p) => {
    const { pauseRunningWork, PAUSE_WAIT_DEFAULT_S } = await import("../tasks/pause");
    return pauseRunningWork(ctx, p.wait_s ?? PAUSE_WAIT_DEFAULT_S);
  } }),
  "work.resume": op({ ...OP_SCHEMAS["work.resume"], handler: async (ctx, _p, deps) => {
    const [{ clearPauseHold }, { resumeStalledWork }] = await Promise.all([import("../tasks/pause"), import("../tasks/api")]);
    const held = clearPauseHold(ctx);
    await resumeStalledWork(ctx, deps.spawnRunner ?? spawnRunner);
    return { held };
  } }),
  "service.handover": op({ ...OP_SCHEMAS["service.handover"], handler: async (ctx, p) => {
    // While a reservation still refuses new work, signal nothing: the caller's next try hands over.
    if ((await import("../tasks/admission")).admissionReserved(ctx)) {
      const w = await runningWork(ctx), c = workCounts(w);
      return {pacer: w.pacer, tasks: c.tasks, sessions: c.sessions, handed_over: 0, kept_on_previous_runner: 0, deferred: true,
        summary: "A desktop update is still finishing; running work hands over when it commits."};
    }
    const fixture = (await import("../service/native-fixture")).compiledNativeFixture();
    const r = await (await import("../service/upgrade")).recoverFixtureHandover(ctx.pacerHome, fixture,
      () => sharedHandover(() => triggerHandover(ctx, {waitMs: (p.wait_s ?? 60) * 1000})));
    return {pacer: r.pacer, tasks: r.tasks, sessions: r.sessions, handed_over: r.handedOver, kept_on_previous_runner: r.keptOnPreviousRunner, summary: r.summary};
  } }),
  "service.work": op({ ...OP_SCHEMAS["service.work"], handler: async ctx => {
    const w = await runningWork(ctx), c = workCounts(w);
    return {pacer: w.pacer, tasks: w.tasks.map(t => ({task_id: t.taskId, runner_pacer: t.runnerPacer, older: t.older})),
      sessions: w.sessions.map(s => ({kind: s.kind, id: s.id, pacer: s.pacer, older: s.older, reopen_to_update: s.reopenToUpdate})),
      counts: {tasks: c.tasks, sessions: c.sessions, older_runners: c.olderRunners, older_sessions: c.olderSessions, reopen_to_update: c.reopenToUpdate}};
  } }),
  "plugin.install": op({ ...OP_SCHEMAS["plugin.install"], handler: () => setup.pluginInstall() }),
  "agent.preview": op({ ...OP_SCHEMAS["agent.preview"], handler: (ctx, p) => setup.agentPreview(ctx, p.agent) }),
  "agent.connect": op({ ...OP_SCHEMAS["agent.connect"], handler: (ctx, p) => mutation(ctx, "setup", () => setup.agentConnect(ctx, p.agent, p)) }),
  "agent.undo": op({ ...OP_SCHEMAS["agent.undo"], handler: (ctx, p) => mutation(ctx, "setup", () => setup.agentUndo(ctx, p.agent, p)) }),
  "agent.disconnect": op({ ...OP_SCHEMAS["agent.disconnect"], handler: (ctx, p) => mutation(ctx, "setup", () => setup.agentDisconnect(ctx, p.agent)) }),
  "version.get": op({ ...OP_SCHEMAS["version.get"], handler: ctx => setup.version(ctx) }),
  "host.list": op({ ...OP_SCHEMAS["host.list"], handler: ctx => core.hosts.list(ctx) }),
  "host.check": op({ ...OP_SCHEMAS["host.check"], handler: async (ctx, p) => ({ job: await core.hosts.checkJob(ctx, p.alias, { repo: p.repo }) }) }),
  "task.get": op({ ...OP_SCHEMAS["task.get"], handler: (ctx, p) => taskDetail(ctx, p.id) }),
  "task.retry_options": op({ ...OP_SCHEMAS["task.retry_options"], handler: (ctx, p) => retryOptions(ctx, p.id) }),
  "repo.list": op({ ...OP_SCHEMAS["repo.list"], handler: ctx => listReposWithBranches(ctx) }),
  "repo.add": op({ ...OP_SCHEMAS["repo.add"], handler: (ctx,p) => addRepo(ctx,p.path) }),
  "repo.remove": op({ ...OP_SCHEMAS["repo.remove"], handler: (ctx,p) => removeRepo(ctx,p.key) }),
  "files.search": op({ ...OP_SCHEMAS["files.search"], handler: (ctx, p) => searchFiles(ctx, p) }),
  "task.prune": op({ ...OP_SCHEMAS["task.prune"], handler: (ctx, p) => pruneTasks(ctx, { dryRun: p.dry_run }) }),
  "task.restore": op({ ...OP_SCHEMAS["task.restore"], handler: async (ctx, p) => summarizeTask(await restoreTask(ctx, p.id)) }),
  "task.clean": op({ ...OP_SCHEMAS["task.clean"], handler: (ctx, p) => core.tasks.clean(ctx, { dryRun: p.dry_run, force: p.force }) }),
  "task.list": op({ ...OP_SCHEMAS["task.list"], handler: (ctx,p) => {
    const limit=p.limit??20, {q,include_run_steps:includeRunSteps,...rest}=p;
    const selected=pageVisibleTasks(ctx,{...rest,query:q,limit,includeRunSteps:includeRunSteps===true});
    const index=includeRunSteps?loadRunStepIndex(ctx):null;
    const tasks=apiTaskPage(ctx,selected.tasks).map(t=>index&&ordinaryVisibilityOfRecord({id:t.id,kind:t.kind},index)==="run-step"?{...t,runStep:true as const}:t);
    const page={tasks,next:selected.next};
    if([p.before,p.repo,p.states,p.executor,p.since,p.q].every(v=>v===undefined))Object.defineProperty(page,LEGACY_TASK_LIST,{value:selected.tasks.map(summarizeTask)});
    return page;
  } }),
  "task.delegate": op({ ...OP_SCHEMAS["task.delegate"], handler: async (ctx, p, deps) => {
      if (isExecutorSession(ctx)) throw new CoreError("not_allowed", EXECUTOR_DELEGATE_ERROR);
      const repoRef=await resolvePolicyRepoInput(ctx,p.repo);
      const input=parseDelegateBrief({...p,repo:repoRef.path},repoRef.path);
      await requireRepoDirectory(input.brief.repo);
      const participant=callerParticipant(ctx, deps).id;
      // A person in the app or TUI is "human" even when the request names no client.
      const source=input.source ?? (participant === "human" || /^(app|desktop|orca|tui|tray)/i.test(deps.client??"") ? "ui" : "planner");
      // This handler runs in the service over HTTP, so ctx.env is not the caller's: record no reach.
      const task = await (deps.delegate ?? core.tasks.delegate)(ctx, {...input, repoRef, repoValidated:true, client: deps.client, source, origin: participant}, deps.spawnRunner ?? spawnRunner);
      // The v1 notifier still uses this marker for short tasks started in a UI.
      const result = source === "ui" && readTask(ctx, task.id)
        ? updateTask(ctx, task.id, task => { task.fromPanel = true; }) : task;
      return {...summarizeTask(result), ...(result.difficultySource === "unspecified" ? {warnings: [difficultyWarning()]} : {})};
    }, params: delegateParams(validBase) }),
  "task.wait": op({ ...OP_SCHEMAS["task.wait"], handler: async (ctx, p) => summarizeTask(await core.tasks.wait(ctx, p.id, p.timeout_s ?? 600)) }),
  "task.stop": op({ ...OP_SCHEMAS["task.stop"], handler: (ctx, p) => taskMutation(ctx, p.id, p.expect_rev, () => summarizeTask(getWork(ctx,p.id)?stopWork(ctx,p.id,p.expect_rev):core.tasks.stop(ctx, p.id))) }),
  "task.answer": op({ ...OP_SCHEMAS["task.answer"], handler: (ctx,p,deps) => {
      const work=getWork(ctx,p.id)?readTask(ctx,p.id):null;
      if(work&&!core.tasks.canContinue(ctx,work))throw new CoreError("not_allowed","Use dispatch.answer with a requestId and revision for managed work");
      return core.tasks.answer(ctx,p.id,p.text,{expectRev:p.expect_rev},{delegate:(c,input)=>core.tasks.delegate(c,input,deps.spawnRunner ?? spawnRunner),spawnRunner:deps.spawnRunner,appAuthenticated:deps.appAuthenticated,participant:deps.participant});
    } }),
  "task.send": op({ ...OP_SCHEMAS["task.send"], handler: (ctx, p, deps) => sendMessage(ctx, p.id, p.text, { force: p.force, expectRev: p.expect_rev, by: callerIdentity(ctx, deps.client, deps.clientInstance) }) }),
  "task.retry": op({ ...OP_SCHEMAS["task.retry"], handler: async (ctx, p, deps) => {
      if (isExecutorSession(ctx)) throw new CoreError("not_allowed", EXECUTOR_DELEGATE_ERROR);
      if(getWork(ctx,p.id)){
        const managed=userStartedRetry(ctx,p.id,p.expect_rev,p.executor,deps);
        if(!managed)throw new CoreError("not_allowed","Use dispatch.retry with a requestId and revision for managed work");
        const r=await managed;return { retry: r, of: r };
      }
      const r = await core.tasks.retry(ctx, p.id, { executor: p.executor, fromPanel: p.from_panel, expectRev: p.expect_rev }, { delegate: (c, input) => core.tasks.delegate(c, input, deps.spawnRunner ?? spawnRunner) });
      return { retry: summarizeTask(r.retry), of: summarizeTask(r.of) };
    } }),
  "task.retry_all": op({ ...OP_SCHEMAS["task.retry_all"], handler: async (ctx, p, deps) => {
      if (isExecutorSession(ctx)) throw new CoreError("not_allowed", EXECUTOR_DELEGATE_ERROR);
      const retried: { of: ReturnType<typeof summarizeTask>; retry: ReturnType<typeof summarizeTask> }[] = [];
      const skipped: { id: string; reason: string }[] = [];
      for (const id of [...new Set<string>(p.ids)]) {
        try {
          if(getWork(ctx,id)){
            const managed=userStartedRetry(ctx,id,undefined,p.executor,deps);
            if(!managed)throw new CoreError("not_allowed","Use dispatch.submit for a new work root; task.retry does not preserve delegation policy");
            const r=await managed;retried.push({ of: r, retry: r });continue;
          }
          const r = await core.tasks.retry(ctx, id, { executor: p.executor, fromPanel: p.from_panel }, {
            delegate: (c, input) => core.tasks.delegate(c, input, deps.spawnRunner ?? spawnRunner),
          });
          retried.push({ of: summarizeTask(r.of), retry: summarizeTask(r.retry) });
        } catch (error) {
          if (!(error instanceof CoreError)) throw error;
          skipped.push({ id, reason: error.code === "conflict" ? "retry already running" : error.message });
        }
      }
      return { retried, skipped };
    } }),
  "task.request_review": op({ ...OP_SCHEMAS["task.request_review"], handler: (ctx, p) => ({ task: apiTask(ctx, core.tasks.requestReview(ctx, p.id, p)) }) }),
  "task.review": op({ ...OP_SCHEMAS["task.review"], handler: async (ctx, p, deps) => {
      if ((p.verdict === "send_back" || p.verdict === "retry") && isExecutorSession(ctx)) throw new CoreError("not_allowed", EXECUTOR_DELEGATE_ERROR);
      assertPersonReview(ctx, p.id, deps);
      const work=getWork(ctx,p.id)?readTask(ctx,p.id):null;
      let result: unknown;
      if(work&&!(p.verdict==="send_back"&&core.tasks.canContinue(ctx,work))){
        if(p.verdict!=="accept"&&p.verdict!=="reject")throw new CoreError("not_allowed","Use dispatch.review for work results");
        result = await taskMutation(ctx,p.id,p.expect_rev,()=>reviewWork(ctx,p.id,p.verdict==="accept",p.note,p.expect_rev));
      } else {
        result = await taskMutation(ctx, p.id, p.expect_rev, async () => {
          const reviewed = await core.tasks.review(ctx, p.id, p, {
            delegate: (c, input) => core.tasks.delegate(c, input, deps.spawnRunner ?? spawnRunner),
            spawnRunner: deps.spawnRunner,
            appAuthenticated: deps.appAuthenticated,
            participant: deps.participant,
          });
          // R3-I4: conflict returns with no verdict — do not record a work review.
          const conflicted = reviewed && typeof reviewed === "object"
            && (reviewed as { accepted?: boolean; merge?: string }).accepted === false
            && (reviewed as { merge?: string }).merge === "conflict";
          if (getWork(ctx, p.id) && p.verdict !== "send_back" && !conflicted) recordWorkReview(ctx, p.id, "human");
          return reviewed;
        });
      }
      // R3-I4: skip diagnostic recheck when accept hit a merge conflict (no verdict recorded).
      const conflictResult = result && typeof result === "object"
        && (result as { accepted?: boolean; merge?: string }).accepted === false
        && (result as { merge?: string }).merge === "conflict";
      if (p.verdict === "accept" && !conflictResult) recheckAfterAccept(ctx, p.id, deps);
      return result;
    } }),
  "attention.dismiss": op({ ...OP_SCHEMAS["attention.dismiss"], handler: (ctx,p) => attention.dismiss(ctx,p.id) }),
  "attention.snooze": op({ ...OP_SCHEMAS["attention.snooze"], handler: (ctx,p) => attention.snooze(ctx,p.id,p.for) }),
  "task.dismiss": op({ ...OP_SCHEMAS["task.dismiss"], handler: async (ctx, p) => {
    const dismissed: string[] = [], unknown: string[] = [];
    let pending: ReturnType<typeof core.tasks.dismiss> | undefined;
    // Lock in a stable order and check every revision before dismissing any task.
    const ids = [...new Set<string>(p.ids)].sort();
    const locked = (index: number): void => {
      if (index < ids.length) { withTaskLock(ctx, ids[index]!, () => locked(index + 1)); return; }
      for (const id of p.ids) { const t = readTask(ctx, id); if (t) core.tasks.checkRev(ctx, t, p.expect_rev); }
      pending = core.tasks.dismiss(ctx, p.ids);
    };
    locked(0);
    const r = await pending!;
    dismissed.push(...r.dismissed.map(t => t.id)); unknown.push(...r.unknown);
    return { dismissed, unknown };
  } }),
  "task.log": op({ ...OP_SCHEMAS["task.log"], handler: (ctx, p) => core.tasks.log(ctx, p.id, p) }),
  "task.diff": op({ ...OP_SCHEMAS["task.diff"], handler: async (ctx, p) => { const {diff:_,...result}=await core.tasks.diff(ctx,p.id,{path:p.path});return result; } }),
  "runner.list": op({ ...OP_SCHEMAS["runner.list"], handler: (ctx) => core.runners.list(ctx) }),
  "runner.block": op({ ...OP_SCHEMAS["runner.block"], handler: (ctx, p) => { core.runners.block(ctx, p.id, p); return { ok: true }; } }),
  "runner.unblock": op({ ...OP_SCHEMAS["runner.unblock"], handler: (ctx, p) => { core.runners.unblock(ctx, p.id); return { ok: true }; } }),
  "limits.check": op({ ...OP_SCHEMAS["limits.check"], handler: (ctx) => core.limits.check(ctx) }),
  "account.usage.check": op({ ...OP_SCHEMAS["account.usage.check"], handler: (ctx, p, deps) => checkAccountUsage(ctx, p.account, p.consent, {...deps.accountUsageCheck, onDone: deps.usageRefreshDone}) }),
  "limits.refresh": op({ ...OP_SCHEMAS["limits.refresh"], handler: async (ctx, p, deps) => {
    const accounts = p.account ? [await refreshAccountUsage(ctx, p.account)] : await refreshAllUsage(ctx);
    await deps.usageRefreshDone?.();
    return { accounts };
  } }),
  "limits.report": op({ ...OP_SCHEMAS["limits.report"], handler: (ctx, p) => core.limits.report(ctx, p.provider, p.until) }),
  "routing.status": op({ ...OP_SCHEMAS["routing.status"], handler: (ctx) => core.routing.status(ctx) }),
  "dispatch.config.get": op({ ...OP_SCHEMAS["dispatch.config.get"], handler:ctx=>{const current=loadStrategy(ctx);return {strategy:current.name,planner:current.planner.agent,plannerAccount:current.planner.account,source:current.dispatch?"strategy":"built-in",config:current.dispatch??dispatchConfigSchema.parse({})};} }),
  "dispatch.tierTargets.get": op({ ...OP_SCHEMAS["dispatch.tierTargets.get"], handler:ctx=>tierTargets.readTierTargets(ctx) }),
  "dispatch.tierTargets.set": op({ ...OP_SCHEMAS["dispatch.tierTargets.set"], handler:(ctx,p)=>mutation(ctx,"strategy",()=>tierTargets.saveTierTargets(ctx,p)) }),
  "dispatch.enforcement": op({ ...OP_SCHEMAS["dispatch.enforcement"], handler:async(ctx,p)=>{const repo=await resolvePolicyRepoInput(ctx,p.repo);return enforcementDiagnostics(ctx,loadStrategy(ctx),repo.path);} }),
  "dispatch.enforcement.probe": op({ ...OP_SCHEMAS["dispatch.enforcement.probe"], handler:async(ctx,p)=>{const repo=await resolvePolicyRepoInput(ctx,p.repo);const chosen=loadStrategy(ctx);const job=await startJob(ctx,"enforcement.probe",`${p.runner}:${repo.path}`,["Probe native child control"],async step=>{step.start("Probe native child control");const result=await probeNativeControl({...ctx,now:Date.now()/1000},chosen,p.runner,repo.path);if(result.state!=="certified")throw new CoreError("not_allowed",result.reason??"Native child blocking was not observed");step.pass("Probe native child control","Native child blocking verified");});return{job};} }),
  "dispatch.enforcement.consent": op({ ...OP_SCHEMAS["dispatch.enforcement.consent"], handler:async(ctx,p)=>({account:p.account,consent:await recordConsent(ctx,p.account,p.granted)}) }),
  "dispatch.enforcement.denied": op({ ...OP_SCHEMAS["dispatch.enforcement.denied"], handler:async(ctx,p)=>{
    const attempt=authorizeEnforcementToken(ctx,ctx.env.PACER_ENFORCEMENT_TOKEN??"");
    appendWorkEvent(ctx,attempt.taskId,"native-child.denied",{agent:p.agent,attempt:attempt.attempt});
    const task=readTask(ctx,attempt.taskId);
    if(task?.executor){
      const reason=await enforcementExclusion(ctx,loadStrategy(ctx),task.executor,task.repo?.path??task.brief.repo,false,{headless:isWorkflowExecutorTask(ctx,task.id)});
      if(reason){
        const row=dispatchDatabase(ctx).query<{data:string},[string,number]>("SELECT data FROM work_decisions WHERE task_id=? AND attempt=?").get(attempt.taskId,attempt.attempt);
        const existing=row?(JSON.parse(row.data) as {enforcement?:Record<string,unknown>}).enforcement:undefined;
        updateWorkDecision(ctx,attempt.taskId,attempt.attempt,{enforcement:{...existing,loss:{at:ctx.now,reason}}});
        appendWorkEvent(ctx,attempt.taskId,"enforcement.lost",{attempt:attempt.attempt,runner:task.executor,reason});
      }
    }
    return{recorded:true};
  } }),
  "dispatch.preview": op({ ...OP_SCHEMAS["dispatch.preview"], handler: (ctx, p) => core.dispatch.previewDispatch(ctx, p) }),
  "dispatch.explain": op({ ...OP_SCHEMAS["dispatch.explain"], handler: (ctx, p) => explainDispatch(ctx, p) }),
  "issue.import": op({ ...OP_SCHEMAS["issue.import"], handler: (ctx, p, deps) => importIssue(ctx, p, { gh: deps.gh }) }),
  "issue.search": op({ ...OP_SCHEMAS["issue.search"], handler: (ctx, p, deps) => searchIssues(ctx, p, { gh: deps.gh }) }),
  "dispatch.submit": op({ ...OP_SCHEMAS["dispatch.submit"], handler:async(ctx,p,deps)=>{const {acceptance_timeout_min,...input}=p;return summarizeTask(await submitWork(ctx,{...input,acceptanceTimeoutMin:acceptance_timeout_min},deps.spawnRunner??spawnRunner));} }),
  "dispatch.child": op({ ...OP_SCHEMAS["dispatch.child"], handler:async(ctx,p,deps)=>{const {acceptance_timeout_min,...input}=p;return summarizeTask(await delegateChild(ctx,{...input,acceptanceTimeoutMin:acceptance_timeout_min},deps.spawnRunner??spawnRunner));} }),
  "dispatch.tree": op({ ...OP_SCHEMAS["dispatch.tree"], handler:(ctx,p)=>scopedWorkTree(ctx,p.id) }),
  "dispatch.list": op({ ...OP_SCHEMAS["dispatch.list"], handler:(ctx,p)=>listWork(ctx,{...p,excludeRunSteps:p.exclude_run_steps}) }),
  "dispatch.events": op({ ...OP_SCHEMAS["dispatch.events"], handler:(ctx,p)=>scopedWorkEvents(ctx,p.id,p.after??0) }),
  "dispatch.wait": op({ ...OP_SCHEMAS["dispatch.wait"], handler:async(ctx,p)=>summarizeTask(await waitWork(ctx,p.id,p.timeout_s??600)) }),
  "dispatch.review": op({ ...OP_SCHEMAS["dispatch.review"], handler:(ctx,p,deps)=>{assertPersonReview(ctx,p.id,deps);return reviewWork(ctx,p.id,p.accepted,p.note,p.expect_rev);} }),
  "dispatch.retry": op({ ...OP_SCHEMAS["dispatch.retry"], handler:async(ctx,p,deps)=>summarizeTask(await retryWork(ctx,p.id,{expectRev:p.expect_rev,requestId:p.requestId,feedback:p.feedback},deps.spawnRunner??spawnRunner)) }),
  "dispatch.answer": op({ ...OP_SCHEMAS["dispatch.answer"], handler:async(ctx,p,deps)=>summarizeTask(await answerWork(ctx,p.id,{expectRev:p.expect_rev,requestId:p.requestId,text:p.text},deps.spawnRunner??spawnRunner)) }),
  "dispatch.stop": op({ ...OP_SCHEMAS["dispatch.stop"], handler:(ctx,p)=>summarizeTask(stopWork(ctx,p.id,p.expect_rev)) }),
  "dispatch.dependencies": op({ ...OP_SCHEMAS["dispatch.dependencies"], handler:(ctx,p)=>{setWorkDependencies(ctx,p.id,p.dependencies,p.expect_rev);return scopedWorkTree(ctx,p.id);} }),
  "dispatch.dependencies.waive": op({ ...OP_SCHEMAS["dispatch.dependencies.waive"], handler:(ctx,p)=>{waiveWorkDependency(ctx,p.id,p.dependency,p.reason,p.expect_rev);return scopedWorkTree(ctx,p.id);} }),
  "dispatch.models": op({ ...OP_SCHEMAS["dispatch.models"], handler:ctx=>listDispatchModels(ctx) }),
  "dispatch.refresh": op({ ...OP_SCHEMAS["dispatch.refresh"], handler:(ctx,p)=>refreshObservations(ctx,p) }),
  "dispatch.analytics": op({ ...OP_SCHEMAS["dispatch.analytics"], handler:(ctx,p)=>dispatchAnalytics(ctx,p) }),
  "insights.summary": op({ ...OP_SCHEMAS["insights.summary"], handler:(ctx,p)=>insightsSummary(ctx,p) }),
  "dispatch.learning.reset": op({ ...OP_SCHEMAS["dispatch.learning.reset"], handler:(ctx,p)=>{const revision=resetLearning(ctx,p.repo,p.excluded,p.expect_rev);return{reset:true,excluded:p.excluded,revision};} }),
  "routing.route": op({ ...OP_SCHEMAS["routing.route"], handler: (ctx, p) => core.routing.route(ctx, p.kind ?? null, undefined, {goal:p.goal,repo:p.repo,difficulty:p.difficulty}) }),
  "strategy.build": op({ ...OP_SCHEMAS["strategy.build"], handler:(ctx,p,deps)=>strategyAction(async()=>{const result=await buildStrategy(ctx,p,{open:appTerminal(deps,p.request_id)});await publish(ctx,[{type:"alert",data:{key:"strategy-build",level:result.opened?"info":"error",title:result.opened?"Strategy session opened":"Strategy session failed",body:result.opened?"":result.message,at:ctx.now}}]);return {opened:result.opened,target:result.target,command:result.command,...(result.terminalId?{terminalId:result.terminalId}:{})};}) }),
  "strategy.list": op({ ...OP_SCHEMAS["strategy.list"], handler: (ctx) => { try { return strategy.list(ctx); } catch (e) { throw toCoreError(e); } } }),
  "strategy.use": op({ ...OP_SCHEMAS["strategy.use"], handler: (ctx, p) => mutation(ctx, "strategy", () => strategyAction(async () => ({name: p.name, path: await strategy.use(ctx, p.name)}))) }),
  "strategy.show": op({ ...OP_SCHEMAS["strategy.show"], handler: (ctx, p) => strategyAction(() => strategy.show(ctx, p.name)) }),
  "strategy.preview": op({ ...OP_SCHEMAS["strategy.preview"], handler: (ctx, p) => strategyAction(() => strategy.preview(ctx, p.draft)) }),
  "strategy.save": op({ ...OP_SCHEMAS["strategy.save"], handler: (ctx, p) => mutation(ctx, "strategy", () => strategyAction(() => { const {name, path} = strategy.save(ctx, p.name, p.draft, p.reason, {overwrite: p.overwrite}); return {name, path}; })) }),
  "strategy.remove": op({ ...OP_SCHEMAS["strategy.remove"], handler: (ctx, p) => mutation(ctx, "strategy", () => strategyAction(() => {
    if (p.name === "default" || loadStrategy(ctx).name === p.name) throw new CoreError("not_allowed", `cannot delete ${p.name === "default" ? "the default" : "the active"} strategy`, "Switch to another strategy first; default cannot be removed.");
    strategy.remove(ctx, p.name);
    return {removed: true};
  })) }),
  "apps.list": op({ ...OP_SCHEMAS["apps.list"], handler: ctx => apps.listApps(ctx) }),
  "apps.add": op({ ...OP_SCHEMAS["apps.add"], handler: (ctx, p) => apps.addApp(ctx, p.id, p.approve) }),
  "apps.open": op({ ...OP_SCHEMAS["apps.open"], handler: (ctx, p) => apps.openApp(ctx, p.id) }),
  "apps.update": op({ ...OP_SCHEMAS["apps.update"], handler: (ctx, p) => apps.updateApp(ctx, p.id, p.approve) }),
  "apps.remove": op({ ...OP_SCHEMAS["apps.remove"], handler: (ctx, p) => apps.removeApp(ctx, p.id) }),

  "plugin.list": op({ ...OP_SCHEMAS["plugin.list"], handler: ctx => plugins.list(ctx) }),
  "plugin.enable": op({ ...OP_SCHEMAS["plugin.enable"], handler: (ctx, p) => mutation(ctx, "plugins", () => plugins.enable(ctx, p.id, p.grant ?? false)) }),
  "plugin.disable": op({ ...OP_SCHEMAS["plugin.disable"], handler: (ctx, p) => mutation(ctx, "plugins", () => plugins.disable(ctx, p.id)) }),
  "plugin.remove": op({ ...OP_SCHEMAS["plugin.remove"], handler: (ctx, p) => mutation(ctx, "plugins", () => plugins.remove(ctx, p.id)) }),
  "plugin.doctor": op({ ...OP_SCHEMAS["plugin.doctor"], handler: (ctx, p) => plugins.doctor(ctx, p.id) }),

  "plugin.ui.list": op({ ...OP_SCHEMAS["plugin.ui.list"], handler: ctx => plugins.uiList(ctx) }),
  "plugin.ui.render": op({ ...OP_SCHEMAS["plugin.ui.render"], handler: (ctx, p) => plugins.uiRender(ctx, p) }),
  "plugin.ui.action": op({ ...OP_SCHEMAS["plugin.ui.action"], handler: (ctx, p) => plugins.uiAction(ctx, p) }),
  "plugin.ui.visibility": op({ ...OP_SCHEMAS["plugin.ui.visibility"], handler: (ctx, p) => mutation(ctx, "plugins", () => plugins.uiVisibility(ctx, p)) }),
  "plugin.settings.get": op({ ...OP_SCHEMAS["plugin.settings.get"], handler: (ctx, p) => plugins.settingsGet(ctx, p) }),
  "plugin.settings.set": op({ ...OP_SCHEMAS["plugin.settings.set"], handler: (ctx, p) => mutation(ctx, "plugins", () => plugins.settingsSet(ctx, p)) }),
  "update.check": op({ ...OP_SCHEMAS["update.check"], handler: (ctx, p) => mutation(ctx, "update", async () => {
    const check = await checkForUpdate(ctx, {force: p.force});
    const manager = updateManager(ctx, defaultUpdateDeps(ctx));
    return {current: currentVersion(), latest: check?.latest ?? null, available: updateAvailable(check), plugin: null, ...(check?.error ? {error: check.error} : {}), ...(!check ? {disabled: true} : {}),
      ...(manager ? {managedBy: manager.by, managedHint: manager.message} : {})};
  }) }),
  "update.apply": op({ ...OP_SCHEMAS["update.apply"], handler: (ctx, _p, deps) => applyUpdate(ctx, deps) }),
};

export const opNames = (): string[] => Object.keys(OPS).sort();

export { opJsonSchemas } from "@pacer/protocol-schema/client/ops";

export function parseOpParams(ctx: Ctx, name: string, params: unknown): unknown {
  if (isUpgradeOperation(name) && isExecutorSession(ctx)) throw new CoreError("not_allowed", UPGRADE_REFUSAL);
  if ((name === "agent.undo" || name === "agent.connect" || name === "agent.disconnect") && isExecutorSession(ctx))
    throw new CoreError("not_allowed", "PACER_ROLE=executor: connecting, disconnecting or undoing agent integrations rewrites real agent folders; it is for the operator, not executor sessions.");
  authorizeWorkOperation(ctx,name,params);
  // Executors cannot spend the assistant's budget or read its history through pacer's own clients.
  if (name.startsWith("assistant.") && isExecutorSession(ctx)) throw new CoreError("not_allowed", "PACER_ROLE=executor: executors cannot use the assistant or read its history.");
  if (!Object.hasOwn(OPS, name)) throw new CoreError("unknown_op", `unknown operation "${name}"`, `operations: ${opNames().join(", ")}`);
  if(name==="task.review"&&params&&typeof params==="object"&&Object.hasOwn(params,"accepted"))throw new CoreError("invalid_input","task.review requires verdict; accepted was removed in protocol 3");
  const def = OPS[name];
  const parsed = def.params.safeParse(params ?? {});
  if (!parsed.success) throw new CoreError("invalid_input", parsed.error.issues.map((i) => `${i.path.join(".") || "params"}: ${i.message}`).join("; "));
  return parsed.data;
}

export async function callOp(ctx: Ctx, name: string, params: unknown, deps: OpDeps = {}): Promise<unknown> {
  const parsed = parseOpParams(ctx, name, params);
  return await OPS[name].handler(ctx, parsed, deps);
}
