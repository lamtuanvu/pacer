import { isUpgradeOperation, UPGRADE_REFUSAL } from "./caller-policy";
import { assertPersonReview } from "../workflow/person-review";
import { sharedHandover, triggerHandover } from "../tasks/handover-service";
import { runningWork, workCounts } from "../service/running-work";
import { restartAfterUpdate } from "../service";
import { existsSync } from "node:fs";
import { join } from "node:path";
import { sshSuggestions } from "../remote/ssh-config";
import { authorizeWorkOperation, submitWork, delegateChild, scopedWorkTree, scopedWorkEvents, reviewWork, retryWork, answerWork, stopWork, waitWork } from "../core/work";
import { listWork, setWorkDependencies, waiveWorkDependency, workOptionsSchema } from "../dispatch/work";
import { listDispatchModels, refreshObservations } from "../dispatch/refresh";
import { insightsInputSchema, insightsSummary } from "../insights/summary";
import { dispatchAnalytics, resetLearning, recordWorkReview } from "../dispatch/learning";
import { getWork } from "../dispatch/work";
import { loadRunStepIndex, ordinaryVisibilityOfRecord } from "../workflow/ordinary-list";
import { pageVisibleTasks } from "../workflow/task-page";
import { dispatchConfigSchema, modelDeclarationSchema, previewInputSchema, tierTargetsSchema } from "../dispatch/types";
import { explainDispatch } from "../core/dispatch-explain";
import { explainInputSchema } from "../dispatch/explain-input";
import { filesSearchInputSchema, searchFiles } from "../core/files-search";
import { importIssue, issueImportParams, issueSearchParams, searchIssues, type IssueDeps } from "../core/issue-import";
import { enforcementDiagnostics, probeNativeControl } from "../dispatch/enforcement";
import { recordConsent } from "../dispatch/certification-schedule";
import { authorizeEnforcementToken } from "../dispatch/enforcement-token";
import { appendWorkEvent, dispatchDatabase, updateWorkDecision } from "../dispatch/store";
import { enforcementExclusion } from "../dispatch/enforcement";
import { isWorkflowExecutorTask } from "../workflow/step-task";
import { clientControlOps } from "./ops-client-control";
import pkg from "../../package.json";
import { PROTOCOL_VERSION } from "./protocol";
import { taskIdText } from "../plugins/ui-schema";
import { desktopUpdateOps } from "./ops-desktop-update";
import { desktopReconciliationOps } from "./ops-desktop-reconciliation";
import { captureBroker } from "../desktop/capture-broker";
import { desktopOps } from "./ops-desktop";
import type { DesktopUpdateRuntime } from "../update/desktop/service";
import { resolvePolicyRepoInput } from "../core/project-policy";
import * as projectStrategies from "../core/project-strategies";
import { pruneTasks, restoreTask } from "../tasks/retention";
import { parseRunnerId } from "../config/runner-id";
import { pacerArgv } from "../install/self";
import * as plugins from "../core/plugins";
import * as apps from "../apps";
import * as attention from "../core/attention";
import { taskDetail, retryOptions } from "../core/task-detail";
import { isAbsolute } from "node:path";
import { requireRepoDirectory, resolveRepo, resolveRepoInput, listReposWithBranches, addRepo, removeRepo } from "../core/repos";
import { apiTask, apiTaskPage } from "./read-model/tasks";
import { appendActivity, readActivity } from "../activity/log";
import { ACTIVITY_KINDS } from "../activity/types";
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
import { discoveryOps } from "./ops-discovery";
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
import * as executorSettings from "../core/executor-settings";
import * as runnerModels from "../core/runner-models";
import * as tierTargets from "../core/tier-targets";
import * as runnersConfig from "../core/runners-config";
import * as routingConfig from "../core/routing-config";
import { AGENTS } from "../config/accounts";
import * as config from "../core/config";
import * as setup from "../core/setup";
import * as notify from "../core/notify";
import * as clients from "../clients/registry";
import * as notificationHealth from "../core/notification-health";
import { notificationsCheck } from "../install/notifications-check";
import { publishConfigChange } from "../core/events";
import { refreshAccountUsage, refreshAllUsage } from "../usage/refresh";
import { KINDS, loadStrategy } from "../config/strategy";
import { CoreError, toCoreError } from "../core/errors";
import { isExecutorSession } from "../install/role";
import * as strategy from "../strategy/service";
import { publish } from "../link/publish";
import { checkForUpdate, updateAvailable } from "../update/check";
import { defaultUpdateDeps, installManager, runUpdate, type UpdateDeps, type UpdateManager } from "../update/update";
import { MANAGED_BY_DESKTOP_MESSAGE, ownerRefusal } from "../install/owner";
import { currentVersion } from "../update/version";
import { EXECUTOR_DELEGATE_ERROR, type SpawnRunner, delegateSchema, parseDelegateBrief, spawnRunner, summarizeTask, difficultyWarning } from "../tasks/api";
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
  desktopUpdates?: DesktopUpdateRuntime;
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

const expect_rev = z.number().int().positive().optional();
const pluginId = z.string().regex(/^[a-z0-9][a-z0-9-]{1,63}$/);
const id = z.string().min(1).max(128);
const uiId = z.string().regex(/^[a-z0-9][a-z0-9-]{0,31}$/);
const uiSurface = z.enum(["activity", "panelTab", "status"]);
const uiContext = z.object({ route: z.enum(["start", "overview", "review", "sessions", "terminal", "settings", "hosts", "add-executor", "setup"]), taskId: taskIdText.optional(), theme: z.enum(["light", "dark"]) });
const op = <P extends z.ZodTypeAny>(d: OpDef<P>) => d as unknown as OpDef;

const agent = z.enum(["claude-code", "codex", "cursor", "opencode"]);
const level = z.enum(["off", "important", "all"]);
const sound = z.enum(notify.NOTIFICATION_SOUNDS);
export const draft = z.object({from: id, set: z.record(z.string(), z.json()).optional(), unset: z.array(z.string()).optional(), description: z.string().optional()});
const endpointModel = z.object({id: z.string().min(1), name: z.string().optional(), context: z.number().int().positive(), output: z.number().int().positive(), tools: z.boolean()});
const endpointFields = {
  base_url: z.url().refine(value => /^https?:\/\//.test(value), "base URL must be HTTP(S)"),
  key_source: z.enum(["keychain", "file", "env", "none"]),
  key: z.string().optional(), env_var: z.string().regex(/^[A-Za-z_][A-Za-z0-9_]*$/).optional(),
  models: z.array(endpointModel).min(1), usage: z.enum(["quota", "metered", "unmetered"]),
  weekly_tokens: z.number().int().positive().optional(), quota_source: z.string().min(1).optional(), test: z.boolean().optional(),
};
const endpointEdit = z.object({name: id, ...endpointFields}).partial().required({name: true});
const setupGroup = z.enum(["signed_in", "local", "catalog"]);
const opencodeProvider = z.string().regex(/^[a-z0-9][a-z0-9._-]*$/);
/** An executor that refers to a provider OpenCode is already signed in to; pacer never stores its key. */
const opencodeAccount = z.object({kind: z.literal("endpoint"), source: z.literal("opencode"), provider: opencodeProvider, model: z.string().min(1),
  name: id.regex(/^[a-z0-9][a-z0-9-]*$/).optional(), cap_usd: z.number().positive().optional(), usage: z.enum(["quota", "metered", "unmetered"]).optional(), test: z.boolean().optional()});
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

const interactive = z.object({
  interactive: z.enum(["account-add", "account-add-orca", "runner-add", "init"]),
  worktree: z.string().min(1).max(4096).optional(),
  request_id: z.uuid().optional(),
});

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
  "snapshot.get": op({ description: "Read the complete current v3 snapshot, counts, attention and activity, with its event sequence.", params: z.object({}), handler: async ctx => (await import("./events")).liveSnapshot(ctx) }),
  "api.list": op({
    description: "Discover operations by optional name prefix and case-insensitive name/description search; parameter schemas are omitted.",
    params: z.object({ prefix: z.string().max(128).optional(), search: z.string().max(256).optional() }),
    handler: (_ctx, p) => ({ protocol: PROTOCOL_VERSION, pacer: pkg.version, ...p,
      ops: opNames().filter(name => (!p.prefix || name.startsWith(p.prefix)) && (!p.search || `${name} ${OPS[name].description}`.toLowerCase().includes(p.search.toLowerCase())))
        .map(name => ({ name, description: OPS[name].description })),
    }),
  }),
  "api.describe": op({
    description: "Describe one operation and its JSON parameter schema; semantic validation also runs when called.",
    params: z.object({ name: z.string().min(1).max(128) }),
    handler: (_ctx, p) => {
      if (!Object.hasOwn(OPS, p.name)) throw new CoreError("unknown_op", "Unknown operation", "Use api.list to discover supported operation names.");
      return { protocol: PROTOCOL_VERSION, pacer: pkg.version, name: p.name,
        description: OPS[p.name].description, params: z.toJSONSchema(OPS[p.name].params) };
    },
  }),
 ...sessionOps, ...msgOps, ...workflowOps, ...canvasOps, ...canvasCommentOps, ...pluginToolOps, ...terminalOps, ...desktopOps, ...assistantOps, ...discoveryOps,
  ...desktopUpdateOps, ...desktopReconciliationOps,
  "project.strategy.list": op({
    description: "List repository executor overrides, including policies for absent checkouts.", params: z.object({}),
    handler: ctx => projectStrategies.list(ctx),
  }),
  "project.strategy.get": op({
    description: "Read a repository executor override and revision; null executors inherit global routing.", params: z.object({ repo: z.string().min(1).max(4096) }),
    handler: (ctx, p) => projectStrategies.get(ctx, p.repo),
  }),
  "project.strategy.set": op({
    description: "Set an ordered repository executor allowlist. Requires the current revision (0 for a new policy).",
    params: z.object({ repo: z.string().min(1).max(4096), executors: z.array(id).min(1), expect_rev: z.number().int().nonnegative().safe() }),
    handler: (ctx, p) => mutation(ctx, "project-strategies", () => projectStrategies.set(ctx, p.repo, p.executors, p.expect_rev)),
  }),
  "project.strategy.remove": op({
    description: "Remove a repository override and restore global routing, preserving its revision.",
    params: z.object({ repo: z.string().min(1).max(4096), expect_rev: z.number().int().nonnegative().safe() }),
    handler: (ctx, p) => mutation(ctx, "project-strategies", () => projectStrategies.remove(ctx, p.repo, p.expect_rev)),
  }),
  "activity.list": op({
    description: "Activity log, newest first, with optional repo, kind and task filters.",
    params: z.object({ before: z.string().min(1).optional(), limit: z.number().int().min(1).max(500).optional(), repo: z.string().min(1).optional(), kinds: z.array(z.enum(ACTIVITY_KINDS)).optional(), taskId: id.optional() }),
    handler: (ctx, p) => readActivity(ctx, p),
  }),
  "delegation.pause": op({description: "Pause new delegation for up to seven days.", params: z.object({for: z.string(), reason: z.string().optional()}), handler: (ctx, p) => mutation(ctx, "delegation", async () => {const result=delegationPause.pause(ctx,p);await publish(ctx,[{type:"pause",data:result}]);appendActivity(ctx,{kind:"config",level:"info",text:`Delegation paused for ${p.for}`});return result;})}),
  "delegation.resume": op({description: "Resume delegation.", params: z.object({}), handler: ctx => mutation(ctx, "delegation", async () => {const result=delegationPause.resume(ctx);await publish(ctx,[{type:"pause",data:{removed:true}}]);appendActivity(ctx,{kind:"config",level:"info",text:"Delegation resumed"});return result;})}),
  "mode.hold": op({description: "Hold a mode until a timestamp or the planner window resets.", params: z.object({mode: z.enum(["strict", "normal", "relaxed", "emergency"]), until: z.number().optional()}), handler: (ctx, p) => mutation(ctx, "mode", () => modeHold.holdMode(ctx, p))}),
  "mode.release": op({description: "Release the held mode and return to pace-derived mode.", params: z.object({}), handler: ctx => mutation(ctx, "mode", () => modeHold.releaseMode(ctx))}),
  "agent.detect": op({ description: "Detect installed agent CLIs and their versions.", params: z.object({host: id.optional()}), handler: (ctx, p) => detectAvailableAgents(ctx, p) }),
  "job.get": op({ description: "Read a shared job.", params: z.object({id}), handler: (ctx, p) => getJob(ctx, p.id) }),
  "job.list": op({ description: "List retained shared jobs, optionally for a target.", params: z.object({target: id.optional()}), handler: (ctx, p) => listJobs(ctx, p) }),
  "job.cancel": op({ description: "Cancel a job that supports cancellation.", params: z.object({id}), handler: (ctx, p) => cancelJob(ctx, p.id) }),
  "task.ask": op({ description: "Record one question from the current executor, then stop.", params: z.object({id, text:z.string().min(1).max(1000)}), handler: (ctx,p) => {
    core.tasks.requireAskingExecutor(ctx,p.id);
    return core.tasks.ask(ctx,p.id,p.text);
  }}),
  "client.register": op({
    description: "Register a client with an optional notifier lease; heartbeat every 30 seconds. Desktop clients may opt into capture to receive an ephemeral instance credential.",
    params: z.object({
      kind: z.enum(clients.CLIENT_KINDS), version: z.string().min(1),
      notifier: z.boolean().optional(), capture: z.boolean().optional(),
      notification_permission: z.enum(clients.NOTIFICATION_PERMISSIONS).optional(),
      notification_alerts: z.enum(clients.NOTIFICATION_ALERTS).optional(),
    }).refine(p => !p.capture || p.kind === "desktop", { path: ["capture"], message: "Only desktop clients can enroll a capture worker" }),
    handler: (ctx, { capture, ...options }) => {
      const registration = clients.register(ctx, options);
      return capture
        ? { ...registration, capture_worker: captureBroker(ctx.pacerHome).register(registration.client_id) }
        : registration;
    },
  }),
  "client.heartbeat": op({ description: "Renew a client lease, which lapses after 45 seconds without a heartbeat. A boolean `notifier` replaces the client's notifier flag, so a client that can no longer present notifications stops receiving them.", params: z.object({client_id: id, notifier: z.boolean().optional(), notification_permission: z.enum(clients.NOTIFICATION_PERMISSIONS).optional(), notification_alerts: z.enum(clients.NOTIFICATION_ALERTS).optional()}), handler: (ctx, p) => clients.heartbeat(ctx, p.client_id, p) }),
  "client.list": op({ description: "Registered clients with live leases.", params: z.object({}), handler: ctx => clients.list(ctx) }),
  "account.list": op({ description: "Accounts, usage and sign-in commands without account emails. Rows carry the account's usage record (usageState, on the snapshot rows too) and diagnostics.readings with the raw provider readings; diagnostics.owner says whether the reading is filed under a login, a folder or an account and whether another account shares it; usageReading is deprecated and removed in protocol 4.0, and reports no windows for reactive and unmetered accounts.", params: z.object({}), handler: ctx => accounts.list(ctx) }),
  "account.signin": op({ description: "Open the account login in an available terminal, or return its command.", params: z.union([z.object({name: id, target: z.enum(["auto", "orca", "terminal", "tmux"]).optional(),request_id:z.uuid().optional()}),interactive.omit({interactive:true}).extend({interactive:z.enum(["account-add","account-add-orca","init"])})]), handler: (ctx, p, deps) => "interactive" in p ? interactiveTerminal(ctx,p,deps) : accounts.signin(ctx, p.name, {...p,target:deps.appAuthenticated?"builtin":p.target,requestId:p.request_id}, deps.terminal) }),
  "account.add": op({
    description: "Create a Claude or Codex account home, configure and test a model endpoint, or add an executor for a provider OpenCode is signed in to (source: opencode).",
    // `source: opencode` is tried first so it is not read as a pacer-managed endpoint.
    params: z.union([opencodeAccount, z.discriminatedUnion("kind", [
      z.object({kind: z.literal("claude"), name: id, home: z.string().min(1).optional()}),
      z.object({kind: z.literal("codex"), name: id, home: z.string().min(1).optional()}),
      z.object({kind: z.literal("endpoint"), name: id, ...endpointFields}),
    ])]),
    handler: (ctx, p, deps) => mutation(ctx, "accounts", async () => {
      if ("source" in p) return opencodeSetup.addOpencodeAccount(ctx, p, deps.endpoint);
      if (p.kind === "endpoint") return endpointAction(p.key, () => endpoints.addEndpoint(ctx, p, deps.endpoint));
      const {migrated} = await accounts.add(ctx, p);
      return {...(migrated ? {migrated} : {}), account: (await accounts.list(ctx)).find(a => a.name === p.name)!};
    }),
  }),
  "executor.setup.candidates": op({ description: "OpenCode providers, local model servers and catalog providers that can become executors; no secrets.", params: z.object({}), handler: (ctx, _p, deps) => opencodeSetup.setupCandidates(ctx, deps.endpoint) }),
  "executor.setup.models": op({ description: "Usable models for one setup candidate, with a recommended pick and usage type.", params: z.object({provider: z.string().min(1), group: setupGroup, base_url: endpointFields.base_url.optional()}), handler: (ctx, p, deps) => opencodeSetup.setupModels(ctx, p, deps.endpoint) }),
  "executor.setup.connect": op({ description: "Connect a catalog provider through OpenCode, which stores the key (never pacer). This release runs nothing and returns the opencode auth login command to run in a terminal; an optional key is accepted for later releases and never used or stored.", params: z.object({provider: opencodeProvider, key: z.string().min(1).optional()}), handler: (ctx, p) => endpointAction(p.key, () => opencodeSetup.connectWithKey(ctx, p.provider)) }),
  "executor.models.available": op({ description: "Models an executor can use, from its provider's live listing (OpenCode, an endpoint connection, Codex's saved model list, cursor-agent or agy); models is null when the listing is unknown.", params: z.object({runner: id, refresh: z.boolean().optional()}), handler: (ctx, p, deps) => {
    if (!loadStrategy(ctx).runners[p.runner]) throw new CoreError("invalid_input", `unknown runner ${p.runner}`);
    return availableModels(ctx, p.runner, {refresh: p.refresh, deps: deps.endpoint, agents: true});
  } }),
  "account.models": op({ description: "Discover endpoint models using a supplied or stored key.", params: z.object({name: id.optional(), base_url: endpointFields.base_url.optional(), key: z.string().optional()}), handler: (ctx, p, deps) => endpointAction(p.key, () => endpoints.listModels(ctx, p, deps.endpoint)) }),
  "account.edit": op({ description: "Edit a managed endpoint and regenerate its OpenCode provider.", params: endpointEdit, handler: (ctx, p, deps) => mutation(ctx, "accounts", () => endpointAction(p.key, () => endpoints.editEndpoint(ctx, p, deps.endpoint))) }),
  "account.test": op({ description: "Run an endpoint test task in an isolated temporary git repository.", params: z.object({name: id}), handler: (ctx, p, deps) => mutation(ctx, "accounts", () => endpointAction(undefined, () => endpoints.testEndpoint(ctx, p.name, deps.endpoint))) }),
  "account.adopt": op({ description: "Adopt an external OpenCode provider's URL and model ids, supplying a new key source.", params: z.object({name: id, key_source: endpointFields.key_source, key: endpointFields.key, env_var: endpointFields.env_var}), handler: (ctx, p, deps) => mutation(ctx, "accounts", () => endpointAction(p.key, () => endpoints.adoptEndpoint(ctx, p, deps.endpoint))) }),
  "account.remove": op({ description: "Remove an unused account, optionally deleting its protected-path-checked home.", params: z.object({name: id.regex(/^[a-z0-9][a-z0-9-]*$/, "invalid account name"), delete_home: z.boolean().optional()}), handler: (ctx, p) => mutation(ctx, "accounts", async () => { const {migrated} = await accounts.remove(ctx, p.name, {deleteHome: p.delete_home}); return {removed: true, ...(migrated ? {migrated} : {})}; }) }),
  "runner.add": op({ description: "Add an agent/account runner to the default routing rule.", params: z.union([interactive.omit({interactive:true}).extend({interactive:z.literal("runner-add")}),z.object({agent: z.enum(AGENTS), account: id.optional(), host: id.optional(), model: z.string().min(1).optional(), rank: z.number().int().nonnegative().optional(), kinds: z.array(z.enum(KINDS)).min(1).optional(), max_tasks: z.number().int().positive().optional(), test: z.boolean().optional()})]), handler: (ctx, p, deps) => "interactive" in p ? interactiveTerminal(ctx,p,deps) : mutation(ctx, "runners", async () => {
    const {id, migrated} = await runnersConfig.add(ctx, p);
    return {id, ...(migrated ? {migrated} : {}), ...(p.test !== false ? {job: await checkRunner(ctx, id, deps.runnerCheck)} : {})};
  }) }),
  "runner.check": op({description: "Check executor CLI, sign-in, usage and a scratch test task.", params: z.object({id}), handler: (ctx, p, deps) => checkRunner(ctx, p.id, deps.runnerCheck)}),
  "runner.settings.get": op({description:"Read editable executor settings and an opaque revision.",params:z.object({}),handler:ctx=>executorSettings.readExecutorSettings(ctx)}),
  "runner.settings.save": op({description:"Atomically save executor order, enabled states and parallel limits against the expected revision.",params:z.object({expectedRevision:z.string().min(1),order:z.array(id),runners:z.array(z.object({id,enabled:z.boolean(),maxTasks:z.number().int().min(1).max(16)}))}),handler:(ctx,p)=>mutation(ctx,"runners",()=>executorSettings.saveExecutorSettings(ctx,p))}),
  "runner.models.get": op({description:"Read an executor's default and allowed models with tiers, against the strategy revision.",params:z.object({id}),handler:(ctx,p)=>runnerModels.readRunnerModels(ctx,p.id)}),
  "runner.models.set": op({description:"Atomically save an executor's default and allowed tiered models against the expected revision; every id is checked against the live listing when one is known.",params:z.object({id,expectedRevision:z.string().min(1),default:z.string().min(1),models:modelDeclarationSchema.array().max(256)}),handler:(ctx,p)=>mutation(ctx,"runners",()=>runnerModels.saveRunnerModels(ctx,p))}),
  "runner.models.set_many": op({description:"Validate every executor like runner.models.set, then commit all defaults and tiered models in one revision-checked edit; a failed runner writes nothing.",params:z.object({expectedRevision:z.string().min(1),runners:z.array(z.object({id,default:z.string().min(1),models:modelDeclarationSchema.array().max(256)})).min(1).max(64)}),handler:(ctx,p)=>mutation(ctx,"runners",()=>runnerModels.saveRunnerModelsMany(ctx,p))}),
  "runner.set": op({description:"Edit an executor's settings and rank.",params:z.object({id,enabled:z.boolean().optional(),model:z.string().min(1).nullable().optional(),max_tasks:z.number().int().positive().optional(),rank:z.number().int().nonnegative().optional()}),handler:(ctx,p)=>mutation(ctx,"runners",()=>runnersConfig.set(ctx,p.id,p))}),
  "runner.reorder": op({description:"Replace executor priority order.",params:z.object({ids:z.array(id)}),handler:(ctx,p)=>mutation(ctx,"runners",()=>runnersConfig.reorder(ctx,p.ids))}),
  "runner.remove": op({ description: "Remove a runner and its routing and pacing order references.", params: z.object({id:id.refine(value=>!!parseRunnerId(value),"invalid runner id")}), handler: (ctx, p) => mutation(ctx, "runners", async () => { const {migrated} = await runnersConfig.remove(ctx, p.id); return {removed: true, ...(migrated ? {migrated} : {})}; }) }),
  "routing.get": op({ description: "Routing rules and available executor ids.", params: z.object({}), handler: ctx => routingConfig.get(ctx) }),
  "routing.set": op({ description: "Validate and replace routing rules, keeping the default last and preserving comments.", params: z.object({rules: z.array(z.object({kinds: z.array(z.string()).optional(), executors: z.array(id)}))}), handler: (ctx, p) => mutation(ctx, "routing", () => routingConfig.set(ctx, p.rules)) }),
  "host.add": op({ description: "Add an SSH host alias without connecting to it.", params: z.object({alias: id, ssh: z.string().min(1)}), handler: (ctx, p) => mutation(ctx, "hosts", () => core.hosts.add(ctx, p)) }),
  "host.suggest": op({ description: "SSH aliases not already configured as hosts.", params: z.object({ details: z.boolean().optional() }), handler: (ctx, p) => { const names = core.hosts.suggest(ctx); return p.details ? sshSuggestions(ctx.home).filter(alias => names.includes(alias.name)) : names; } }),
  "host.get": op({ description: "Host facts, checks, capacity and recent work.", params: z.object({alias: id}), handler: (ctx, p) => core.hosts.detail(ctx, p.alias) }),
  "host.set": op({ description: "Set host capacity, pause new work, or choose recording-only or full live sessions.", params: z.object({alias: id, max_tasks: z.number().int().min(1).max(16).optional(), paused: z.boolean().optional(), session: z.enum(["recording", "full"]).optional()}), handler: (ctx, p) => mutation(ctx, "hosts", () => core.hosts.set(ctx, p.alias, p)) }),
  "host.repo.map": op({ description: "Map a canonical repo key to a host checkout.", params: z.object({alias: id, key: id, path: z.string().trim().min(1)}), handler: (ctx, p) => mutation(ctx, "hosts", () => core.hosts.mapRepo(ctx, p.alias, p.key, p.path)) }),
  "host.repo.setup": op({ description: "Clone and set repo identity with explicit consent, as a job.", params: z.object({alias: id, key: id, clone: z.boolean().optional(), identity: z.boolean().optional(), consent: z.literal(true)}), handler: async (ctx, p) => ({job: await core.hosts.setupJob(ctx, p.alias, p.key, p)}) }),
  "host.account.add": op({ description: "Map a host account folder and return its login command.", params: z.object({alias: id, account: id, home: z.string().trim().min(1)}), handler: (ctx, p) => mutation(ctx, "hosts", () => core.hosts.addAccount(ctx, p.alias, p.account, p.home)) }),
  "host.clean": op({ description: "Preview host branch fates or clean worktrees as a job.", params: z.object({alias: id, dry_run: z.boolean().optional()}), handler: async (ctx, p) => p.dry_run ? core.hosts.clean(ctx, p.alias, {dryRun: true}) : {job: await core.hosts.cleanJob(ctx, p.alias)} }),
  "host.terminal": op({ description: "Open an SSH terminal for a host.", params: z.object({alias: id,request_id:z.uuid().optional()}), handler: (ctx, p, deps) => core.hosts.terminal(ctx, p.alias, appTerminal(deps,p.request_id),{builtin:!!deps.appAuthenticated}) }),
  "host.remove": op({ description: "Remove an SSH host unless a runner uses it; local is reserved.", params: z.object({alias: id}), handler: (ctx, p) => mutation(ctx, "hosts", () => core.hosts.remove(ctx, p.alias)) }),
  "config.get": op({ description: "Allow-listed settings with their sources and compatible planner candidates.", params: z.object({}), handler: async ctx => {
    const base = config.get(ctx);
    const { configHostParts } = await import("./config-host-bridge");
    return { ...base, ...configHostParts(ctx) };
  } }),
  "config.set": op({ description: "Change a setting with validation, rollback and an undo command; planner requires an integration choice.", params: z.object({ key: z.enum(config.CONFIG_KEYS), value: z.union([z.string(), z.number(), z.boolean(), z.array(z.string())]), integrations: z.enum(["install", "skip"]).optional() }), handler: async (ctx, p, deps) => { const {notes, ...result} = await config.set(ctx, p.key, p.value, {...p, terminalPresetsOnly: deps.terminalPresetsOnly, backendReady: async (...a) => (await import("../exec/backend")).backendAvailable(...a)}); return result; } }),
  "notifications.get": op({ description: "Current notification level and sound.", params: z.object({}), handler: ctx => notify.getLevel(ctx) }),
  "notifications.set": op({ description: "Set notification level (off, important, all) and/or sound (pacer, default, off or a built-in macOS sound); only present fields are written.", params: z.object({level: level.optional(), sound: sound.optional()}).refine(p => p.level !== undefined || p.sound !== undefined, "provide level or sound"), handler: (ctx, p) => mutation(ctx, "config", () => notify.setNotifications(ctx, {level: p.level, sound: p.sound})) }),
  "notifications.test": op({ description: "Send a test notification to the OS presenter.", params: z.object({}), handler: (ctx, _p, _deps) => notificationHealth.testNotification(ctx) }),
  "notifications.ack": op({ description: "Acknowledge a notification delivery outcome (desktop clients only).", params: z.object({ client_id: id, key: z.string().min(1).max(512), delivered: z.boolean(), error: z.string().max(512).nullable().optional() }), handler: async (ctx, p, _deps) => {
    const entry = clients.list(ctx).find(c => c.client_id === p.client_id);
    if (!entry || entry.kind !== "desktop") throw new CoreError("not_allowed", "notifications.ack requires a live desktop client");
    return notificationHealth.ackNotification(ctx, p.client_id, p.key, p.delivered, p.error);
  } }),
  "notifications.request": op({ description: "Request notification permission from the live desktop and wait up to wait_s seconds (default 20, max 25) for the macOS answer.", params: z.object({ wait_s: z.number().int().min(0).max(25).optional() }), handler: (ctx, p, _deps) => notificationHealth.requestAuthorization(ctx, { wait_s: p.wait_s }) }),
  "notifications.health": op({ description: "Cheap read of the notification check without running the full doctor.", params: z.object({}), handler: (ctx, _p, _deps) => notificationsCheck(ctx) }),
  "setup.skip": op({ description: "Skip an optional setup step.", params: z.object({ step: z.literal("notifications") }), handler: (ctx, _p, _deps) => mutation(ctx, "config", () => setup.skipNotificationSetup(ctx)) }),
  "machine.get": op({ description: "This machine's identity: id, name, revision and whether the home looks copied. After a rotation it adds rotatedFrom (the previous id) and rotationSignature (the old key's signed rotation statement, base64).", params: z.object({}),
    handler: async ctx => { const m = await import("../identity"); return m.machineView(await m.ensureIdentity(ctx), await m.cloneSuspected(ctx)); } }),
  "machine.set": op({ description: "Rename this machine against the expected revision. Names are display-only.", params: z.object({ name: z.string().min(1).max(256), expect_rev: z.number().int().positive().safe() }),
    handler: (ctx, p) => mutation(ctx, "machine", async () => { const m = await import("../identity"); await m.setMachineName(ctx, p.name, p.expect_rev); return m.machineView(await m.ensureIdentity(ctx), await m.cloneSuspected(ctx)); }) }),
  "machine.rotate": op({ description: "Replace this machine's key and id. Paired machines must be told or pair again. An unavailable error with data.rotationPending true (and data.oldId, data.newId) means the new key is already in place but finishing the rotation failed; it completes the next time pacer loads the machine identity.", params: z.object({}),
    handler: ctx => mutation(ctx, "machine", async () => { const { rotateIdentity } = await import("../identity"); const r = await rotateIdentity(ctx); return { oldId: r.oldId, newId: r.newId }; }) }),
  "doctor.run": op({ description: "Run setup, service, account and integration diagnostics with fixed isolated Claude handler probes. Configuration and tested handlers do not prove host invocation. No repairs are performed. Each warning or failure carries one remedy { kind: auto|review|user|agent|internal, label, op?, params?, consent?, url?, secondary? } naming a registered operation; params never include consent. consent: true marks an op that requires it: show what will change and send consent: true only after the user's click.", params: z.object({}), handler: (ctx) => setup.doctor(ctx) }),
  "doctor.fix.delegate": op({
    description: "Start a pacer task to fix (scope fix) or investigate (scope investigate, changes nothing) one failing diagnostics check. The brief is built from the service's latest doctor result for that check, never from client text, and goes through task.delegate routing, pacing and review. The task records diagnosticCheck; accepting it reruns the check and records diagnosticRecheck. Task reads (task.get, task.list, snapshot tasks) expose both.",
    params: z.object({ check: z.string().min(1).max(256), scope: z.enum(["fix", "investigate"]) }),
    handler: (ctx, p, deps) => {
      if (isExecutorSession(ctx)) throw new CoreError("not_allowed", EXECUTOR_DELEGATE_ERROR);
      return delegateDiagnosticFix(ctx, p, { doctor: deps.doctor ?? setup.doctor, delegate: params => callOp(ctx, "task.delegate", params, deps) });
    },
  }),
  "setup.health": op({
    description: "Run the startup Checking setup gate: bounded doctor and setup checks as fixed steps, persist a last-pass fingerprint, and say whether the full-window stage can skip. Removable-volume probes stay out of the gate. trigger update forces the stage after an update.",
    params: z.object({ trigger: z.enum(["startup", "update", "manual"]).optional() }),
    handler: (ctx, p, deps) => setup.health(ctx, { trigger: p.trigger }, { snapshotProbe: deps.snapshotProbe }),
  }),
  "setup.check": op({ description: "Read the setup checklist and outstanding steps.", params: z.object({}), handler: (ctx, _p, deps) => setup.check(ctx, {snapshotProbe:deps.snapshotProbe}) }),
  "setup.init": op({ description: "Create a missing strategy and select a planner without connecting agents.", params: z.object({planner: id}), handler: (ctx, p) => mutation(ctx, "setup", () => setup.init(ctx, p.planner)) }),
  "service.install": op({ description: "Run pacer in the background at login to keep budgets fresh and run delegated tasks, after explicit consent.", params: z.object({consent: z.literal(true)}), handler: (ctx, p, deps) => mutation(ctx, "setup", () => setup.serviceInstall(ctx, p.consent, deps.service)) }),
  "onboarding.try": op({ description: "Start a tiny docs delegation in a scratch git repository; returns task_id, executor and repo.", params: z.object({}), handler: (ctx, _p, deps) => mutation(ctx, "setup", () => setup.onboardingTry(ctx, {route: deps.onboardingRoute, delegate: deps.delegate, spawnRunner: deps.spawnRunner})) }),
  "onboarding.skip": op({ description: "Skip the first delegation and record the onboarding choice.", params: z.object({}), handler: ctx => mutation(ctx, "setup", () => setup.onboardingSkip(ctx)) }),
  "service.status": op({ description: "Whether the login service is installed and running, with its process id when known.", params: z.object({}), handler: ctx => setup.serviceStatus(ctx) }),
  "work.pause": op({ description: "Before pacer updates or restarts, pause running work: mark each local running task whose agent is alive as paused and stop that agent, without recording a stop or an attempt. Waits up to wait_s seconds (default 10, maximum 30) for the agents and their runners to exit; a task is listed in paused only then. This service does not resume paused work while it keeps running, until work.resume or for at most 5 minutes; the next service resumes each paused task in the same agent session, worktree and attempt. Idempotent. Owner-only; refused for delegated callers.", params: z.object({wait_s: z.number().min(0).max(30).optional()}), handler: async (ctx, p) => {
    const { pauseRunningWork, PAUSE_WAIT_DEFAULT_S } = await import("../tasks/pause");
    return pauseRunningWork(ctx, p.wait_s ?? PAUSE_WAIT_DEFAULT_S);
  } }),
  "work.resume": op({ description: "End a pause from work.pause in this service and resume the paused work now, for example when an update could not be installed. Returns whether a pause was held. Owner-only; refused for delegated callers.", params: z.object({}), handler: async (ctx, _p, deps) => {
    const [{ clearPauseHold }, { resumeStalledWork }] = await Promise.all([import("../tasks/pause"), import("../tasks/api")]);
    const held = clearPauseHold(ctx);
    await resumeStalledWork(ctx, deps.spawnRunner ?? spawnRunner);
    return { held };
  } }),
  "service.handover": op({ description: "After an upgrade, ask older runners to hand their live attempts to this service's version. Waits up to wait_s seconds (default and maximum 60) and returns counts. Owner-only; refused for delegated callers.", params: z.object({wait_s: z.number().int().min(0).max(60).optional()}), handler: async (ctx, p) => {
    // While a desktop update can still roll back, or any reservation still refuses new work, signal
    // nothing: the update's commit (after release) or the caller's next try hands over (ADR 2026-11-25).
    if ((await import("../update/desktop/store")).desktopTransactionOpen(ctx) || (await import("../update/desktop/admission")).admissionReserved(ctx)) {
      const w = await runningWork(ctx), c = workCounts(w);
      return {pacer: w.pacer, tasks: c.tasks, sessions: c.sessions, handed_over: 0, kept_on_previous_runner: 0, deferred: true,
        summary: "A desktop update is still finishing; running work hands over when it commits."};
    }
    const fixture = (await import("../update/desktop/native-fixture")).compiledNativeFixture();
    const r = await (await import("../service/upgrade")).recoverFixtureHandover(ctx.pacerHome, fixture,
      () => sharedHandover(() => triggerHandover(ctx, {waitMs: (p.wait_s ?? 60) * 1000})));
    return {pacer: r.pacer, tasks: r.tasks, sessions: r.sessions, handed_over: r.handedOver, kept_on_previous_runner: r.keptOnPreviousRunner, summary: r.summary};
  } }),
  "service.work": op({ description: "Running tasks and live sessions with their runner and host versions, and the sessions that need Reopen to update. Versions and counts only, never paths.", params: z.object({}), handler: async ctx => {
    const w = await runningWork(ctx), c = workCounts(w);
    return {pacer: w.pacer, tasks: w.tasks.map(t => ({task_id: t.taskId, runner_pacer: t.runnerPacer, older: t.older})),
      sessions: w.sessions.map(s => ({kind: s.kind, id: s.id, pacer: s.pacer, older: s.older, reopen_to_update: s.reopenToUpdate})),
      counts: {tasks: c.tasks, sessions: c.sessions, older_runners: c.olderRunners, older_sessions: c.olderSessions, reopen_to_update: c.reopenToUpdate}};
  } }),
  "plugin.install": op({ description: "Retired: pacer no longer ships an Orca plugin. Always fails with not_allowed; removed in the next protocol major.", params: z.object({}), handler: () => setup.pluginInstall() }),
  "agent.preview": op({ description: "Preview agent integration files, the undo command and each file's change (create, update, restore, unchanged or kept) before consenting.", params: z.object({agent}), handler: (ctx, p) => setup.agentPreview(ctx, p.agent) }),
  "agent.connect": op({ description: "Connect an agent after explicit consent to write its integration files. Returns installed plus an additive 'undo' flag reporting whether this connect left something undoable (with its revision) or, when it did not, a short reason.", params: z.object({agent, consent: z.boolean().optional(), preview_revision: z.string().optional()}), handler: (ctx, p) => mutation(ctx, "setup", () => setup.agentConnect(ctx, p.agent, p)) }),
  "agent.undo": op({ description: "Undo exactly the files changed by the most recent connect, from its recorded snapshot, after explicit consent bound to that connect's preview revision, within 7 days. Reports restored, removed, reverted and kept files.", params: z.object({agent, consent: z.boolean().optional(), preview_revision: z.string().optional()}), handler: (ctx, p) => mutation(ctx, "setup", () => setup.agentUndo(ctx, p.agent, p)) }),
  "agent.disconnect": op({ description: "Remove an agent integration using its recorded undo actions.", params: z.object({agent}), handler: (ctx, p) => mutation(ctx, "setup", () => setup.agentDisconnect(ctx, p.agent)) }),
  "version.get": op({ description: "Pacer and protocol version metadata.", params: z.object({}), handler: ctx => setup.version(ctx) }),
  "host.list": op({ description: "Configured SSH hosts and running task counts.", params: z.object({}), handler: ctx => core.hosts.list(ctx) }),
  "host.check": op({ description: "Check SSH host prerequisites, checkouts and identity.", params: z.object({ alias: id, repo: z.string().min(1).optional() }), handler: async (ctx, p) => ({ job: await core.hosts.checkJob(ctx, p.alias, { repo: p.repo }) }) }),
  "task.get": op({ description: "One task's state and result.", params: z.object({ id }), handler: (ctx, p) => taskDetail(ctx, p.id) }),
  "task.retry_options": op({ description: "Executors available for retry in routing order.", params: z.object({ id }), handler: (ctx, p) => retryOptions(ctx, p.id) }),
  "repo.list": op({ description: "Registered repos with local branches, current first.", params: z.object({}), handler: ctx => listReposWithBranches(ctx) }),
  "repo.add": op({ description: "Register a git repository.", params: z.object({path:z.string().min(1).max(4096)}), handler: (ctx,p) => addRepo(ctx,p.path) }),
  "repo.remove": op({ description: "Remove a repository from the registry.", params: z.object({key:z.string().min(1)}), handler: (ctx,p) => removeRepo(ctx,p.key) }),
  "files.search": op({ description: "Search file paths, read-only, in registered repositories for the command menu: tracked files only, bounded, with matched ranges and the running tasks that changed each file. Writes nothing.", params: filesSearchInputSchema, handler: (ctx, p) => searchFiles(ctx, p) }),
  "task.prune": op({ description: "Archive old reviewed or dismissed settled tasks; dry_run reports files and bytes without moving them.", params: z.object({ dry_run: z.boolean().optional() }), handler: (ctx, p) => pruneTasks(ctx, { dryRun: p.dry_run }) }),
  "task.restore": op({ description: "Restore an archived task and its artifacts; conflicting files are never overwritten.", params: z.object({ id }), handler: async (ctx, p) => summarizeTask(await restoreTask(ctx, p.id)) }),
  "task.list": op({ description: "Recent tasks, newest first, always returned as a cursor page. Run step tasks (a workflow step, its retry, or work it delegated) are omitted unless include_run_steps is true. Orchestrate and workflow-root tasks stay omitted.", params: z.object({
    all:z.boolean().optional(), limit:z.number().int().min(1).max(200).optional(), before:id.optional(), repo:z.string().min(1).optional(),
    states:z.array(z.enum(["queued","running","done","partial","failed","limit","stopped","needs_input"])).optional(), executor:id.optional(), since:z.number().nonnegative().optional(),
    q:z.string().min(1).max(200).optional(), include_run_steps:z.boolean().optional(),
  }), handler: (ctx,p) => {
    const limit=p.limit??20, {q,include_run_steps:includeRunSteps,...rest}=p;
    const selected=pageVisibleTasks(ctx,{...rest,query:q,limit,includeRunSteps:includeRunSteps===true});
    const index=includeRunSteps?loadRunStepIndex(ctx):null;
    const tasks=apiTaskPage(ctx,selected.tasks).map(t=>index&&ordinaryVisibilityOfRecord({id:t.id,kind:t.kind},index)==="run-step"?{...t,runStep:true as const}:t);
    const page={tasks,next:selected.next};
    if([p.before,p.repo,p.states,p.executor,p.since,p.q].every(v=>v===undefined))Object.defineProperty(page,LEGACY_TASK_LIST,{value:selected.tasks.map(summarizeTask)});
    return page;
  } }),
  "task.delegate": op({
    description: "Hand a brief to an executor chosen by budget and priority (or `executor`).",
    params: z.object({ ...delegateSchema, repo: z.string().min(1) }),
    handler: async (ctx, p, deps) => {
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
    },
  }),
  "task.wait": op({ description: "Block until the task settles or timeout_s passes.", params: z.object({ id, timeout_s: z.number().int().min(1).max(3000).optional() }), handler: async (ctx, p) => summarizeTask(await core.tasks.wait(ctx, p.id, p.timeout_s ?? 600)) }),
  "task.stop": op({ description: "Stop a task and its executor.", params: z.object({ id, expect_rev }), handler: (ctx, p) => taskMutation(ctx, p.id, p.expect_rev, () => summarizeTask(getWork(ctx,p.id)?stopWork(ctx,p.id,p.expect_rev):core.tasks.stop(ctx, p.id))) }),
  "task.answer": op({
    description: "Answer an executor question. A local task with a resumable session continues in that session after project policy admission; otherwise, or when policy holds it, a retry on the same executor. Conflicts unless awaiting input.",
    params: z.object({ id, text: z.string().min(1).max(2000), expect_rev }),
    handler: (ctx,p,deps) => {
      const work=getWork(ctx,p.id)?readTask(ctx,p.id):null;
      if(work&&!core.tasks.canContinue(ctx,work))throw new CoreError("not_allowed","Use dispatch.answer with a requestId and revision for managed work");
      return core.tasks.answer(ctx,p.id,p.text,{expectRev:p.expect_rev},{delegate:(c,input)=>core.tasks.delegate(c,input,deps.spawnRunner ?? spawnRunner),spawnRunner:deps.spawnRunner,appAuthenticated:deps.appAuthenticated,participant:deps.participant});
    },
  }),
  "task.send": op({
    description: "Deliver one message into an interactive lane's live worker, through any backend that keeps one. Does not create a new attempt. A lane waiting on its question: conflict (answer it instead). Without a live worker whose terminal reports the lane's agent: unavailable; while another client holds the 60-second driving lease: conflict unless force.",
    params: z.object({ id, text: z.string().min(1).max(4000), force: z.boolean().optional(), expect_rev }),
    handler: (ctx, p, deps) => sendMessage(ctx, p.id, p.text, { force: p.force, expectRev: p.expect_rev, by: callerIdentity(ctx, deps.client, deps.clientInstance) }),
  }),
  "task.retry": op({
    description: "Re-delegate a task's stored brief (one active retry per task).",
    params: z.object({ id, expect_rev, executor: z.string().min(1).max(128).optional(), from_panel: z.boolean().optional() }),
    handler: async (ctx, p, deps) => {
      if (isExecutorSession(ctx)) throw new CoreError("not_allowed", EXECUTOR_DELEGATE_ERROR);
      if(getWork(ctx,p.id)){
        const managed=userStartedRetry(ctx,p.id,p.expect_rev,p.executor,deps);
        if(!managed)throw new CoreError("not_allowed","Use dispatch.retry with a requestId and revision for managed work");
        const r=await managed;return { retry: r, of: r };
      }
      const r = await core.tasks.retry(ctx, p.id, { executor: p.executor, fromPanel: p.from_panel, expectRev: p.expect_rev }, { delegate: (c, input) => core.tasks.delegate(c, input, deps.spawnRunner ?? spawnRunner) });
      return { retry: summarizeTask(r.retry), of: summarizeTask(r.of) };
    },
  }),
  "task.retry_all": op({
    description: "Retry stored briefs, reporting skipped tasks individually.",
    params: z.object({ ids: z.array(id).min(1).max(100), executor: id.optional(), from_panel: z.boolean().optional() }),
    handler: async (ctx, p, deps) => {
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
    },
  }),
  "task.request_review": op({
    description: "Request a human decision on a completed result without accepting it.",
    params: z.object({ id, note: z.string().trim().min(1).max(2000), expect_rev }),
    handler: (ctx, p) => ({ task: apiTask(ctx, core.tasks.requestReview(ctx, p.id, p)) }),
  }),
  "task.review": op({
    description: "Record the planner's verdict on a task.",
    params: z.object({
      id, expect_rev,
      verdict: z.enum(["accept", "reject", "send_back", "retry"]), executor: z.string().optional(), kind: z.string().optional(),
      note: z.string().max(2000).optional(),
      expect_state: z.enum(["queued", "running", "done", "partial", "failed", "limit", "stopped"]).optional(),
    })
      .refine(p => p.verdict !== "send_back" || !!p.note?.trim(), "send_back requires a note")
      .refine(p => p.verdict !== "retry" || !!p.executor?.trim(), "retry requires an executor"),
    handler: async (ctx, p, deps) => {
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
    },
  }),
  "attention.dismiss": op({ description: "Dismiss a raised attention item.", params: z.object({id:z.string().min(1).max(256)}), handler: (ctx,p) => attention.dismiss(ctx,p.id) }),
  "attention.snooze": op({ description: "Snooze a raised attention item.", params: z.object({id:z.string().min(1).max(256),for:z.enum(["1h","4h","1d"])}), handler: (ctx,p) => attention.snooze(ctx,p.id,p.for) }),
  "task.dismiss": op({ description: "Hide settled tasks; unknown ids are reported.", params: z.object({ ids: z.array(id).min(1).max(100), expect_rev }), handler: async (ctx, p) => {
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
  "task.log": op({ description: "Read up to 256 KiB per output stream from byte offsets. Returns an opaque source identity; reset offsets when it changes.", params: z.object({ id, stdout: z.number().int().nonnegative().optional(), stderr: z.number().int().nonnegative().optional() }), handler: (ctx, p) => core.tasks.log(ctx, p.id, p) }),
  "task.diff": op({ description: "Tracked changes against the task's base, plus untracked filenames.", params: z.object({ id, path: z.string().min(1).max(4096).refine(path => !path.includes("\0"), "path must not contain NUL").optional() }), handler: async (ctx, p) => { const {diff:_,...result}=await core.tasks.diff(ctx,p.id,{path:p.path});return result; } }),
  "runner.list": op({ description: "Configured executors and their availability.", params: z.object({}), handler: (ctx) => core.runners.list(ctx) }),
  "runner.block": op({ description: "Block an executor for a duration, with an optional reason.", params: z.object({ id, for: z.string().optional(), reason: z.string().optional() }), handler: (ctx, p) => { core.runners.block(ctx, p.id, p); return { ok: true }; } }),
  "runner.unblock": op({ description: "Remove an executor's manual block.", params: z.object({ id }), handler: (ctx, p) => { core.runners.unblock(ctx, p.id); return { ok: true }; } }),
  "limits.check": op({ description: "Provider limits, freshness and usage sources.", params: z.object({}), handler: (ctx) => core.limits.check(ctx) }),
  "account.usage.check": op({description: "Check usage for an account independently of its planner or executor role. Claude requires explicit consent for a quota-consuming small task; poll job.get for progress and observation outcome.", params: z.object({account: id, consent: z.boolean().optional()}), handler: (ctx, p, deps) => checkAccountUsage(ctx, p.account, p.consent, {...deps.accountUsageCheck, onDone: deps.usageRefreshDone})}),
  "limits.refresh": op({ description: "Refresh configured account usage from each provider's available source without starting an agent turn.", params: z.object({ account: id.optional() }), handler: async (ctx, p, deps) => {
    const accounts = p.account ? [await refreshAccountUsage(ctx, p.account)] : await refreshAllUsage(ctx);
    await deps.usageRefreshDone?.();
    return { accounts };
  } }),
  "limits.report": op({ description: "Mark a provider's account exhausted until unix seconds or its cooldown.", params: z.object({ provider: id, until: z.number().optional() }), handler: (ctx, p) => core.limits.report(ctx, p.provider, p.until) }),
  "routing.status": op({ description: "Current budget and routing status.", params: z.object({}), handler: (ctx) => core.routing.status(ctx) }),
  "dispatch.config.get": op({description:"Read the active planner and effective dispatcher configuration, including built-in defaults.",params:z.object({}),handler:ctx=>{const current=loadStrategy(ctx);return {strategy:current.name,planner:current.planner.agent,plannerAccount:current.planner.account,source:current.dispatch?"strategy":"built-in",config:current.dispatch??dispatchConfigSchema.parse({})};}}),
  "dispatch.tierTargets.get": op({description:"Read the active tier targets against the strategy revision; built-in defaults when the setup saves none.",params:z.object({}),handler:ctx=>tierTargets.readTierTargets(ctx)}),
  "dispatch.tierTargets.set": op({description:"Save tier targets in the active setup against the expected revision; refuses a decreasing mapping.",params:z.object({expectedRevision:z.string().min(1),targets:tierTargetsSchema}),handler:(ctx,p)=>mutation(ctx,"strategy",()=>tierTargets.saveTierTargets(ctx,p))}),
  "dispatch.enforcement": op({description:"Read native subagent control certification and exclusion reasons for a repository.",params:z.object({repo:z.string().min(1).max(4096)}),handler:async(ctx,p)=>{const repo=await resolvePolicyRepoInput(ctx,p.repo);return enforcementDiagnostics(ctx,loadStrategy(ctx),repo.path);}}),
  "dispatch.enforcement.probe": op({description:"Start a quota-using native subagent control canary for one local executor and repository.",params:z.object({repo:z.string().min(1).max(4096),runner:id}),handler:async(ctx,p)=>{const repo=await resolvePolicyRepoInput(ctx,p.repo);const chosen=loadStrategy(ctx);const job=await startJob(ctx,"enforcement.probe",`${p.runner}:${repo.path}`,["Probe native child control"],async step=>{step.start("Probe native child control");const result=await probeNativeControl({...ctx,now:Date.now()/1000},chosen,p.runner,repo.path);if(result.state!=="certified")throw new CoreError("not_allowed",result.reason??"Native child blocking was not observed");step.pass("Probe native child control","Native child blocking verified");});return{job};}}),
  "dispatch.enforcement.consent": op({description:"Grant or decline consent for scheduled certification probes on an account. Probes spend the account's own quota to certify its enforcement guard.",params:z.object({account:id,granted:z.boolean()}),handler:async(ctx,p)=>({account:p.account,consent:await recordConsent(ctx,p.account,p.granted)})}),
  "dispatch.enforcement.denied": op({description:"Record a native child denial for the authenticated strict attempt.",params:z.object({agent:z.enum(["claude-code","codex","cursor"])}),handler:async(ctx,p)=>{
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
  }}),
  "dispatch.preview": op({ description: "Preview account/model dispatch using cached observations and the replaceable decision engine. Does not reserve capacity or launch work.", params: previewInputSchema, handler: (ctx, p) => core.dispatch.previewDispatch(ctx, p) }),
  "dispatch.explain": op({ description: "Explain, read-only, which executor a request would go to: task.delegate ranking (via: delegate, the default) or dispatch.submit/child ladder (via: dispatch), the reasons, the fallbacks and the planner's cost. Starts, reserves and writes nothing.", params: explainInputSchema, handler: (ctx, p) => explainDispatch(ctx, p) }),
  "issue.import": op({ description: "Read one GitHub issue (title, body, labels, URL, state) of a registered repository through the user's gh login, as capped plain text for a new task. The GitHub repository comes from the checkout's origin remote. Writes nothing.", params: issueImportParams, handler: (ctx, p, deps) => importIssue(ctx, p, { gh: deps.gh }) }),
  "issue.search": op({ description: "Search a registered repository's GitHub issues for a picker (number, title, labels, URL, state) through the user's gh login. Writes nothing.", params: issueSearchParams, handler: (ctx, p, deps) => searchIssues(ctx, p, { gh: deps.gh }) }),
  "dispatch.submit": op({ description: "Submit a root work item to the dispatcher.", params: z.object({goal:z.string().min(1).max(20000),repo:z.string().min(1).max(4096),title:z.string().max(500).optional(),kind:id.optional(),acceptance:z.string().max(20000).optional(),acceptance_timeout_min:z.number().int().min(1).max(120).optional(),context:z.string().max(20000).optional(),constraints:z.string().max(20000).optional(),executor:id.optional(),requestId:id.optional(),options:workOptionsSchema.partial().optional()}),handler:async(ctx,p,deps)=>{const {acceptance_timeout_min,...input}=p;return summarizeTask(await submitWork(ctx,{...input,acceptanceTimeoutMin:acceptance_timeout_min},deps.spawnRunner??spawnRunner));} }),
  "dispatch.child": op({ description: "Delegate a scoped child work item using the current attempt's grant and an idempotency key.", params: z.object({goal:z.string().min(1).max(20000),title:z.string().max(500).optional(),kind:id.optional(),acceptance:z.string().max(20000).optional(),acceptance_timeout_min:z.number().int().min(1).max(120).optional(),context:z.string().max(20000).optional(),constraints:z.string().max(20000).optional(),executor:id.optional(),difficulty:delegateSchema.difficulty,model:delegateSchema.model,requestId:id,options:workOptionsSchema.partial().optional()}),handler:async(ctx,p,deps)=>{const {acceptance_timeout_min,...input}=p;return summarizeTask(await delegateChild(ctx,{...input,acceptanceTimeoutMin:acceptance_timeout_min},deps.spawnRunner??spawnRunner));} }),
  "dispatch.tree": op({ description: "Scoped nested work tree, selected decisions, dependencies and aggregate execution time.", params:z.object({id}),handler:(ctx,p)=>scopedWorkTree(ctx,p.id) }),
  "dispatch.list": op({ description: "Page through work roots or children, optionally filtered by repository and state. Each row carries the executor, its account and the attempt's model (`account`, `model`) beside `executor`. A run step row carries runStep: true. An orchestrate or workflow-root row carries engineOwned: true. exclude_run_steps omits run steps and those engine-owned rows before the page limit, for the ordinary Tasks screen and the Dispatch ledger. An unfiltered list and dispatch by id still return them.", params:z.object({relation:z.enum(["roots","children","all"]).optional(),state:z.enum(["queued","running","done","partial","failed","limit","stopped","needs_input"]).optional(),repo:z.string().min(1).optional(),before:id.optional(),limit:z.number().int().min(1).max(100).optional(),exclude_run_steps:z.boolean().optional()}),handler:(ctx,p)=>listWork(ctx,{...p,excludeRunSteps:p.exclude_run_steps}) }),
  "dispatch.events": op({ description: "Scoped work timeline after a monotonic cursor.", params:z.object({id,after:z.number().int().nonnegative().optional()}),handler:(ctx,p)=>scopedWorkEvents(ctx,p.id,p.after??0) }),
  "dispatch.wait": op({ description: "Wait for a work item to settle.", params:z.object({id,timeout_s:z.number().int().min(1).max(3000).optional()}),handler:async(ctx,p)=>summarizeTask(await waitWork(ctx,p.id,p.timeout_s??600)) }),
  "dispatch.review": op({ description: "Review a child work item after its required children are accepted.", params:z.object({id,accepted:z.boolean(),note:z.string().max(2000).optional(),expect_rev:z.number().int().positive()}),handler:(ctx,p,deps)=>{assertPersonReview(ctx,p.id,deps);return reviewWork(ctx,p.id,p.accepted,p.note,p.expect_rev);} }),
  "dispatch.retry": op({ description: "Retry a settled managed work item in the same lineage and worktree with a new attempt.", params:z.object({id,expect_rev:z.number().int().positive(),requestId:id,feedback:z.string().max(2000).optional()}),handler:async(ctx,p,deps)=>summarizeTask(await retryWork(ctx,p.id,{expectRev:p.expect_rev,requestId:p.requestId,feedback:p.feedback},deps.spawnRunner??spawnRunner)) }),
  "dispatch.answer": op({ description: "Answer a managed executor question and resume the same work item.", params:z.object({id,expect_rev:z.number().int().positive(),requestId:id,text:z.string().min(1).max(2000)}),handler:async(ctx,p,deps)=>summarizeTask(await answerWork(ctx,p.id,{expectRev:p.expect_rev,requestId:p.requestId,text:p.text},deps.spawnRunner??spawnRunner)) }),
  "dispatch.stop": op({ description: "Stop a work subtree at the expected revision.", params:z.object({id,expect_rev}),handler:(ctx,p)=>summarizeTask(stopWork(ctx,p.id,p.expect_rev)) }),
  "dispatch.dependencies": op({ description: "Set same-root dependencies with a revision check.", params:z.object({id,dependencies:z.array(id).max(100),expect_rev:z.number().int().positive()}),handler:(ctx,p)=>{setWorkDependencies(ctx,p.id,p.dependencies,p.expect_rev);return scopedWorkTree(ctx,p.id);} }),
  "dispatch.dependencies.waive": op({ description: "Waive a dependency with an audit reason and revision check.", params:z.object({id,dependency:id,reason:z.string().trim().min(1).max(2000),expect_rev:z.number().int().positive()}),handler:(ctx,p)=>{waiveWorkDependency(ctx,p.id,p.dependency,p.reason,p.expect_rev);return scopedWorkTree(ctx,p.id);} }),
  "dispatch.models": op({description:"Declared model inventory and observed suggestions with authorization status.",params:z.object({}),handler:ctx=>listDispatchModels(ctx)}),
  "dispatch.refresh": op({description:"Refresh scoped model/capability/usage/health observations with backoff.",params:z.object({runner:id.optional(),force:z.boolean().optional()}),handler:(ctx,p)=>refreshObservations(ctx,p)}),
  "dispatch.analytics": op({description:"Comparable reviewed outcomes, sample sizes and uncertainty; missing usage stays unknown.",params:z.object({repo:z.string().optional(),kind:id.optional()}),handler:(ctx,p)=>dispatchAnalytics(ctx,p)}),
  "insights.summary": op({description:"Where the work and tokens went in a period: distinct root tasks and child tasks reached by attempts ended in the period (the union across agent rows, not their sum), token totals with coverage, the spread per agent, a series per bucket, task kinds by agent, ladder rules and skip reasons, plus the previous period for comparison. Acceptance and retry counts retain the first-settle cohort.",params:insightsInputSchema,handler:(ctx,p)=>insightsSummary(ctx,p)}),
  "dispatch.learning.reset": op({description:"Reset derived learning for a repository without deleting work history, and optionally exclude it.",params:z.object({repo:z.string().min(1),excluded:z.boolean().default(false),expect_rev:z.number().nonnegative()}),handler:(ctx,p)=>{const revision=resetLearning(ctx,p.repo,p.excluded,p.expect_rev);return{reset:true,excluded:p.excluded,revision};}}),
  "routing.route": op({ description: "Rank confirmed eligible executors before labelled uncertain fallbacks for an optional task kind.", params: z.object({ kind: z.enum(KINDS).optional(), goal:z.string().min(1).optional(), repo:z.string().min(1).optional(), difficulty: z.enum(["simple","standard","complex"]).optional() }), handler: (ctx, p) => core.routing.route(ctx, p.kind ?? null, undefined, {goal:p.goal,repo:p.repo,difficulty:p.difficulty}) }),
  "strategy.build": op({description:"Open a strategy planning session.",params:z.object({agent:agent.optional(),from:id.optional(),brief:z.string().max(2000).optional(),worktree:z.string().min(1).max(4096).optional(),request_id:z.uuid().optional()}),handler:(ctx,p,deps)=>strategyAction(async()=>{const result=await buildStrategy(ctx,p,{open:appTerminal(deps,p.request_id)});await publish(ctx,[{type:"alert",data:{key:"strategy-build",level:result.opened?"info":"error",title:result.opened?"Strategy session opened":"Strategy session failed",body:result.opened?"":result.message,at:ctx.now}}]);return {opened:result.opened,target:result.target,command:result.command,...(result.terminalId?{terminalId:result.terminalId}:{})};})}),
  "strategy.list": op({ description: "Available strategies and the active strategy.", params: z.object({}), handler: (ctx) => { try { return strategy.list(ctx); } catch (e) { throw toCoreError(e); } } }),
  "strategy.use": op({ description: "Activate a named strategy.", params: z.object({ name: z.string().min(1) }), handler: (ctx, p) => mutation(ctx, "strategy", () => strategyAction(async () => ({name: p.name, path: await strategy.use(ctx, p.name)}))) }),
  "strategy.show": op({ description: "Show a strategy's YAML, summary and active status.", params: z.object({name: id}), handler: (ctx, p) => strategyAction(() => strategy.show(ctx, p.name)) }),
  "strategy.preview": op({ description: "Validate a strategy draft without writing and compare its ranking and routing.", params: z.object({draft}), handler: (ctx, p) => strategyAction(() => strategy.preview(ctx, p.draft)) }),
  "strategy.save": op({ description: "Save a validated named strategy with a reason, optionally replacing an inactive strategy.", params: z.object({name: id, draft, reason: z.string().min(1), overwrite: z.boolean().optional()}), handler: (ctx, p) => mutation(ctx, "strategy", () => strategyAction(() => { const {name, path} = strategy.save(ctx, p.name, p.draft, p.reason, {overwrite: p.overwrite}); return {name, path}; })) }),
  "strategy.remove": op({ description: "Remove a named strategy; default and the active strategy are protected.", params: z.object({name: id}), handler: (ctx, p) => mutation(ctx, "strategy", () => strategyAction(() => {
    if (p.name === "default" || loadStrategy(ctx).name === p.name) throw new CoreError("not_allowed", `cannot delete ${p.name === "default" ? "the default" : "the active"} strategy`, "Switch to another strategy first; default cannot be removed.");
    strategy.remove(ctx, p.name);
    return {removed: true};
  })) }),
  "apps.list": op({ description: "Host apps pacer can add itself to (today: Orca), with detect/status for each card.", params: z.object({}), handler: ctx => apps.listApps(ctx) }),
  "apps.add": op({ description: "Add pacer to a host app. Without approve, returns approval_required with fingerprint and grants; with approve, finishes only for that exact fingerprint. Concurrent adds are arbitrated by Orca's approval fingerprint; pacer keeps no state of its own for them.", params: z.object({ id: z.string().min(1).max(64), approve: z.string().min(1).max(128).optional() }), handler: (ctx, p) => apps.addApp(ctx, p.id, p.approve) }),
  "apps.open": op({ description: "Show pacer's panel in a host app (Orca: plugin open --panel pacer).", params: z.object({ id: z.string().min(1).max(64) }), handler: (ctx, p) => apps.openApp(ctx, p.id) }),
  "apps.update": op({ description: "Update pacer's integration in a host app. May return approval_required like apps.add. Concurrent updates are arbitrated by Orca's approval fingerprint; pacer keeps no state of its own for them.", params: z.object({ id: z.string().min(1).max(64), approve: z.string().min(1).max(128).optional() }), handler: (ctx, p) => apps.updateApp(ctx, p.id, p.approve) }),
  "apps.remove": op({ description: "Remove pacer's own integration from a host app. Never touches other plugins. Concurrent removes are arbitrated by Orca; pacer keeps no state of its own for them.", params: z.object({ id: z.string().min(1).max(64) }), handler: (ctx, p) => apps.removeApp(ctx, p.id) }),

  "plugin.list": op({ description: "Discovered plugins with state, capabilities, grants and pid; starts nothing.", params: z.object({}), handler: ctx => plugins.list(ctx) }),
  "plugin.enable": op({ description: "Enable a plugin. An installed plugin without a matching grant returns needs_grant with its capability set (and any UI surfaces or contributed workflow, tool, command and skill names) until called with grant: true.", params: z.object({ id: pluginId, grant: z.boolean().optional() }), handler: (ctx, p) => mutation(ctx, "plugins", () => plugins.enable(ctx, p.id, p.grant ?? false)) }),
  "plugin.disable": op({ description: "Stop a plugin and record it as disabled.", params: z.object({ id: pluginId }), handler: (ctx, p) => mutation(ctx, "plugins", () => plugins.disable(ctx, p.id)) }),
  "plugin.remove": op({ description: "Disable an installed plugin, delete its folder and forget its grant. Bundled plugins return not_allowed.", params: z.object({ id: pluginId }), handler: (ctx, p) => mutation(ctx, "plugins", () => plugins.remove(ctx, p.id)) }),
  "plugin.doctor": op({ description: "Start enabled plugins if idle and ping each with a 5 s deadline; report protocol versions, served extension points, restarts and errors.", params: z.object({ id: pluginId.optional() }), handler: (ctx, p) => plugins.doctor(ctx, p.id) }),

  "plugin.ui.list": op({ description: "Every UI surface of every enabled, granted plugin: activity items, panel tabs, settings pages and status items, with visibility. Starts nothing.", params: z.object({}), handler: ctx => plugins.uiList(ctx) }),
  "plugin.ui.render": op({ description: "Render one plugin surface to a validated view document. Starts the plugin if idle, except for status items, which render only while the plugin is ready.", params: z.object({ plugin: pluginId, surface: uiSurface, id: uiId, context: uiContext }), handler: (ctx, p) => plugins.uiRender(ctx, p) }),
  "plugin.ui.action": op({ description: "Send a user action on a plugin surface to the plugin. requestId makes a repeat safe.", params: z.object({ plugin: pluginId, surface: uiSurface, id: uiId, action: z.string().regex(/^[A-Za-z0-9._-]{1,64}$/), context: uiContext, requestId: z.string().min(1).max(128), values: z.record(z.string().max(64), z.union([z.string().max(2000), z.number(), z.boolean(), z.null()])).refine(v => Object.keys(v).length <= 20, "at most 20 values").optional() }), handler: (ctx, p) => plugins.uiAction(ctx, p) }),
  "plugin.ui.visibility": op({ description: "Show or hide one plugin surface. Service state, so every client agrees. A stale expect_rev returns conflict.", params: z.object({ plugin: pluginId, surface: z.enum(["activity", "panelTab", "settings", "status"]), id: uiId, visible: z.boolean(), expect_rev: z.number().int().nonnegative() }), handler: (ctx, p) => mutation(ctx, "plugins", () => plugins.uiVisibility(ctx, p)) }),
  "plugin.settings.get": op({ description: "A plugin's settings schema (from its manifest), saved values and revision.", params: z.object({ plugin: pluginId }), handler: (ctx, p) => plugins.settingsGet(ctx, p) }),
  "plugin.settings.set": op({ description: "Validate and save a plugin's settings against its manifest schema. A stale expect_rev returns conflict; invalid values return invalid_input with field errors in data.", params: z.object({ plugin: pluginId, values: z.record(z.string(), z.json()), expect_rev: z.number().int().nonnegative() }), handler: (ctx, p) => mutation(ctx, "plugins", () => plugins.settingsSet(ctx, p)) }),
  "update.check": op({ description: "Check the release version, optionally bypassing the cached update check. `plugin` is always null since the Orca plugin was removed.", params: z.object({force: z.boolean().optional()}), handler: (ctx, p) => mutation(ctx, "update", async () => {
    const check = await checkForUpdate(ctx, {force: p.force});
    const manager = updateManager(ctx, defaultUpdateDeps(ctx));
    return {current: currentVersion(), latest: check?.latest ?? null, available: updateAvailable(check), plugin: null, ...(check?.error ? {error: check.error} : {}), ...(!check ? {disabled: true} : {}),
      ...(manager ? {managedBy: manager.by, managedHint: manager.message} : {})};
  }) }),
  "update.apply": op({ description: "Apply pacer update as a shared job; package-manager and source installs are refused.", params: z.object({}), handler: (ctx, _p, deps) => applyUpdate(ctx, deps) }),
};

export const opNames = (): string[] => Object.keys(OPS).sort();

export function opJsonSchemas(): Record<string, { description: string; params: unknown }> {
  return Object.fromEntries(opNames().map((name) => {
    const def = OPS[name];
    return [name, { description: def.description, params: JSON.parse(JSON.stringify(z.toJSONSchema(def.params))) }];
  }));
}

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
