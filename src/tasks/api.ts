import { managedDispatchConfigured } from "../dispatch/configured";
type Difficulty = WorkOptions["difficulty"];
import { route } from "../core/routing";
import { visibleTaskState, type TaskResult } from "./types";
import { heldSettlement, userStopped } from "./held-report";
import { prepareCreationAdmission } from "./creation-admission";
import { createHash } from "node:crypto";
import { withLock } from "../core/lock";
import { readTask as currentTask } from "./store";
import { buildModelInventory } from "../dispatch/inventory";
import { meetsRequirements } from "../dispatch/candidates";
import { MissingStrategyError } from "../config/strategy";
import { authorizeWorkGrant, getWork, pendingDependencies, registerWork, revokeWorkGrants, setWorkDependencies, syncDependencyWait, workOptionsSchema, type WorkOptions } from "../dispatch/work";
import { workspaceBusy } from '../session/agents-state';
import { withLockSync } from '../core/lock';
import { agentChecksPending, superviseAgentSessionChecks, stopAgentSessionChecks } from "../session/agents-checks";
import { activeAgentSessions } from "../session/agents-state";
import { dispatchDatabase } from "../dispatch/store";
import { revokeEnforcementTokens } from "../dispatch/enforcement-token";
import { beginWorkSync, describeWorkSync, finishWorkSync, validatePendingWorkSync, markLaunchStartedSync, finishUnlaunchedWorkSync } from "../update/desktop/admission";
import { requirePolicyIdentity } from "../core/project-policy";
import { readProjectStrategies } from "../config/project-strategies";
import { resolveProjectSelection, type ProjectSelection } from "../engine/project-routing";
import { executorsFor } from "../engine/rank";
import { realpathSafe } from "../core/git";
import { strictReadiness } from "../dispatch/enforcement";
import { requireProjectExecutor } from "../core/project-policy";
import { registeredRepo } from "../core/repos";
import { CoreError } from "../core/errors";
import { goalTitle } from "../core/goal-title";
import { taskTitle } from "../core/short-title";
import type { RepoRef } from "../api/read-model/types";
import { readPause } from "../core/pause";
import { clip, LIMITS } from "../link/envelope";
import { resolveRunner } from "../config/runner-id";
import { z } from "zod";
import { appendLabel } from "./labels";
import { executorExclusion } from "../executors/availability";
import { spawnSync } from "node:child_process";
import { spawn } from "node:child_process";
import { closeSync, existsSync, mkdirSync, openSync, statSync } from "node:fs";
import { isAbsolute, join } from "node:path";
import { KINDS, type Strategy, loadStrategy } from "../config/strategy";
import { validateExecution } from "../config/execution";
import { machineGuard } from "../engine/machine";
import { killTree } from "../exec/process";
import { RemoteRunIO } from "../remote/run-io";
import { readRunLiveness } from "../supervisor/run";
import { MAX_RESUMES, RESUME_NOTE, deliberatelyPaused, releaseForeignHold, resumePlan } from "./pause";
import { appendActivity } from "../activity/log";
import type { Ctx } from "../types";
import { taskDatabase, createTask, listTasksWhere, readTask, updateTask, withTaskLock } from "./store";
import { isRecordedStopPending } from "./recorded-stop-pending";
import { type Brief, type ManagedSkipReason, TERMINAL_STATES, type TaskRecord, type WorktreeRequest } from "./types";
import { messagingOverrideSchema, userStartedGrants } from "../messaging/types";
import { callerParticipant } from "../messaging/participants";
import { isWorkflowExecutorTask } from "../workflow/step-task";

export const EXECUTOR_DELEGATE_ERROR = "PACER_ROLE=executor: pacer executors cannot delegate onward; complete the assigned task directly.";
export function validBase(base: string): boolean {
  if (/^[0-9a-f]{7,40}$/i.test(base)) return true;
  // Reject branch shorthand so validation cannot expand caller-local state.
  if (!base || base.includes("\0") || base.startsWith("-") || base.includes("@{")) return false;
  return spawnSync("git", ["check-ref-format", "--branch", base], { stdio: "ignore" }).status === 0;
}
export const delegateSchema = {
  difficulty: z.enum(["simple", "standard", "complex"]).optional(),
  model: z.string().min(1).max(256).optional(),
  dispatch: z.unknown().optional(),
  title: z.string().trim().min(1).max(60).describe("Short task title (trimmed, 1–60 characters), stored separately from the full goal. Omitted titles are derived from the first goal clause with paths, URLs and backticked code removed and word-boundary truncation with an ellipsis. Snapshot tasks, task events, task.get, task.list, attention titles and activity text expose this title; older tasks derive it on read.").optional(),
  request_id: z.string().min(1).max(128).optional(),
  base: z.string().min(1).max(4096).refine(validBase, "base must be a branch name or a 7–40 hex SHA").optional(),
  source: z.enum(["planner", "ui", "cli"]).optional(),
  goal: z.string().min(1), repo: z.string().min(1),
  scope: z.string().optional(), acceptance: z.string().optional(), acceptance_pipefail: z.boolean().optional(), acceptance_timeout_min: z.number().int().min(1).max(120).optional(), constraints: z.string().optional(), context: z.string().optional(),
  kind: z.enum(KINDS).optional(), executor: z.string().optional(),
  worktree_base: z.enum(["default", "head"]).optional(),
  worktree: z.enum(["current", "new", "auto"]).optional(), worktree_reason: z.string().max(200).optional(),
  timeout_min: z.number().min(1).max(240).optional(),
  interactive: z.boolean().optional(),
  group: z.string().regex(/^[A-Za-z0-9][A-Za-z0-9_-]{0,39}$/, "group must be 1–40 characters, starting alphanumeric, of letters, digits, - and _").optional(),
  messaging: messagingOverrideSchema.optional(),
  grant: z.boolean().optional(),
};
export function parseDelegateBrief(raw: unknown, defaultRepo: string): DelegateInput {
  const parsed=z.object(delegateSchema).safeParse({repo:defaultRepo,...(raw as object)});
  if(!parsed.success)throw new DelegateError(parsed.error.issues.map(i=>i.path[0]==="worktree"?"worktree must be one of current, new, auto":i.path[0]==="worktree_reason"?"worktree_reason must be a string of at most 200 characters":`${i.path.join(".")}: ${i.message}`).join("; "));
  const a=parsed.data;
  const dispatch = a.dispatch ? workOptionsSchema.parse(a.dispatch) : undefined;
  const alias = (a.dispatch as {difficulty?: Difficulty} | undefined)?.difficulty;
  if (a.difficulty !== undefined && alias !== undefined && a.difficulty !== alias)
    throw new CoreError("invalid_input", "Give difficulty once: top-level difficulty and dispatch.difficulty differ");
  if (a.model !== undefined && dispatch?.model !== undefined && a.model !== dispatch.model)
    throw new CoreError("invalid_input", "Give model once: top-level model and dispatch.model differ");
  const difficulty = a.difficulty ?? alias;
  return { difficulty, model: a.model ?? dispatch?.model, difficultySource: difficulty === undefined ? "unspecified" : "brief", brief: { goal:a.goal, repo:a.repo, scope:a.scope, acceptance:a.acceptance, acceptanceTimeoutMin:a.acceptance_timeout_min, pipefail:a.acceptance_pipefail, constraints:a.constraints, context:a.context, base:a.base, worktreeBase:a.worktree_base },
    dispatch:dispatch ? {...dispatch, difficulty: difficulty ?? "standard", model: a.model ?? dispatch.model} : undefined, title:a.title, requestId:a.request_id, source:a.source,
    kind:a.kind, executor:a.executor, timeoutMin:a.timeout_min, worktree:a.worktree, worktree_reason:a.worktree_reason,
    interactive:a.interactive, group:a.group, messaging:a.messaging, ...(a.grant!==undefined?{grant:a.grant}:{}) };
}
export function summarizeTask(t: TaskRecord): Record<string, unknown> {
  return { ...(t.difficultySource ? {difficulty:t.difficulty, difficultySource:t.difficultySource, ...(t.model ? {model:t.model} : {})} : {}), ...(t.archived ? {archived:true, archive_path:t.archivePath} : {}), task_id:t.id, title:taskTitle(t), goal:clip(t.brief.goal, LIMITS.goal), state:visibleTaskState(t), kind:t.kind, requested_executor:t.requestedExecutor, ...(t.executorFallback ? {executor_fallback:t.executorFallback} : {}), placement:t.placement??null, queue:t.queue??null,
    ...(t.stopPending ? {stop_pending:t.stopPending} : {}),
    attempts:t.attempts.map(a=>({executor:a.executor,model:a.model??null,account:a.usageAtStart?.account??null,exit_code:a.exitCode,limit_hit:a.limitHit,timed_out:a.timedOut,log:a.log})),
    ...(t.pendingAttempt ? {current_attempt:{executor:t.executor??null,account:t.pendingAttempt.usageAtStart?.account??null,model:t.pendingAttempt.model??null,started_at:t.attemptStartedAt??null}} : {}),
    ...(t.question ? {question:t.question} : {}),
    ...(t.reviewRequest ? {reviewRequest:t.reviewRequest} : {}),
    result:t.result??null, review:t.review??null, resolved:t.resolved??null };
}

/** executor · account · model of the in-flight attempt, else the settled result or the latest attempt. */
export function attemptLine(t: TaskRecord): {executor: string; account: string | null; model: string | null} {
  if (t.pendingAttempt) return {executor: t.executor ?? "-", account: t.pendingAttempt.usageAtStart?.account ?? null, model: t.pendingAttempt.model ?? null};
  const last = t.attempts.at(-1);
  if (t.result) return {executor: t.result.executor ?? t.executor ?? last?.executor ?? "-", account: last?.usageAtStart?.account ?? null, model: t.result.model ?? last?.model ?? null};
  return {executor: last?.executor ?? "-", account: last?.usageAtStart?.account ?? null, model: last?.model ?? null};
}
export function taskReview(ctx: Ctx, id: string, accepted: boolean, kind?: string, note?: string): {recorded:true} {
  const t=taskStatus(ctx,id); if(!t)throw new Error(`unknown task ${id}`);
  if(agentChecksPending(ctx,id)||activeAgentSessions(ctx).some(s=>s.task_id===id))throw new CoreError("conflict","End this task’s agent sessions and wait for its checks before reviewing its result");
  if(kind && !(KINDS as readonly string[]).includes(kind))throw new Error(`unknown kind "${kind}"`);
  appendLabel(ctx,{type:"task_review",task_id:id,accepted,kind:kind??t.kind,note:note??null,executor:t.result?.executor??null});
  updateTask(ctx,id,x=>{x.review={accepted,kind:kind??t.kind,note:note??null,at:ctx.now};x.resolved="reviewed";});
  return {recorded:true};
}
export function taskDismiss(ctx: Ctx, id: string): TaskRecord | null {
  return readTask(ctx,id) ? updateTask(ctx,id,t=>{t.dismissed=true;}) : null;
}

export const DEFAULT_TIMEOUT_MIN = 30;

export class DelegateError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "DelegateError";
  }
}

export const difficultyWarning = () => ({code: "difficulty_missing", field: "difficulty", values: ["simple", "standard", "complex"]});

export interface DelegateInput { difficulty?: Difficulty; difficultySource?: "brief" | "unspecified"; model?: string; /** Trusted operation lifetime, never parsed from client/plugin input. */ admissionSignal?:AbortSignal; admissionDeadline?:number; admissionTaskLock?:string; admissionPaths?:readonly string[]; admissionPrepare?:()=>Promise<void>; admissionValidate?:(candidate:Readonly<DelegateInput>)=>void; /** Trusted commit discipline; never parsed from client/plugin input. */ commitWith?: (commit:()=>TaskRecord)=>TaskRecord; admissionContext?:()=>string; dispatch?: WorkOptions; workParent?: string; workGrant?: string; /** Same-root dependency task ids, applied before launch so the runner can be held. */ dependencies?: string[]; workRequest?: {scope:string;key:string;fingerprint:string}; /** Internal pre-admitted launch, never parsed from API input. */ admissionLease?: string; title?: string; requestId?: string; source?: TaskRecord["source"]; repoRef?: RepoRef; client?: string; repoValidated?: boolean; reuseWorktree?: string; baseBranch?: string; baseSha?: string; brief: Brief; kind?: string | null; executor?: string | null; timeoutMin?: number; retryOf?: string; force?: boolean; worktree?: WorktreeRequest; worktree_reason?: string; /** `pacer delegate --interactive`: routed and reviewed like any delegated task, but a `conversation` task with a live terminal. */ interactive?: boolean; /** Host-only step tool route (D9); never parsed from API input. */ toolRoute?: import("./types").TaskRecord["toolRoute"]; /** A workflow executor task (a step, a branch, their children and retries); set by the host only, never parsed from API input. */ workflowStep?: boolean; /** `pacer delegate --group <name>`: lanes sharing a named Orca parent worktree. */ group?: string; origin?: string; callerReach?: import("../messaging/caller-reach").CallerReach; messaging?: import("../messaging/types").MessagingOverride; grant?: boolean }
export type SpawnRunner = (ctx: Ctx, taskId: string) => number | undefined;

/** How to re-invoke this pacer: `bun src/cli.ts` in development, the compiled binary otherwise. */
export function selfCommand(argv: string[] = process.argv, execPath: string = process.execPath): string[] {
  const script = argv[1] ?? "";
  // In a compiled binary a worker's argv[1] is its embedded entrypoint (/$bunfs/root/... or B:\~BUN\root\...),
  // which the binary would read as an unknown command.
  const embedded = script.startsWith("/$bunfs/") || /^[A-Za-z]:\\~BUN\\/.test(script);
  return /\.(ts|js|mjs)$/.test(script) && !embedded ? [execPath, script] : [execPath];
}

/** Where detached runners write their output, so a runner that dies says why. */
export const runnerLogPath = (ctx: Pick<Ctx, "pacerHome">) => join(ctx.pacerHome, "logs", "runner.log");

function openRunnerLog(ctx: Ctx): number | "ignore" {
  try {
    mkdirSync(join(ctx.pacerHome, "logs"), { recursive: true, mode: 0o700 });
    return openSync(runnerLogPath(ctx), "a", 0o600);
  } catch { return "ignore"; } // A missing log never blocks a launch.
}

/** Spawn detached `_run` processes with an explicit self command. A worker must use
 * its parent's command: its own argv[1] is the worker module, not pacer's entry.
 * A runner owns its plugin children: the door's native owner socket ends with the
 * connection or service, before the attempt does (ADR 0027). */
export const runnerProcess = (command: readonly string[]): SpawnRunner => (ctx, taskId) => {
  const [cmd, ...pre] = command;
  if (!cmd) throw new Error("runner self command is empty");
  const { PACER_HOST_SOCKET: _owner, ...env } = ctx.env;
  // Always scrub: `_run` issues its own grant into the agent env (N6/M3). Keeping a
  // grant here makes `_run` hit the orchestrator allow-list again on relaunch.
  delete env.PACER_RUN_GRANT;
  if (env.PACER_ROLE === "orchestrator") delete env.PACER_ROLE;
  const log = openRunnerLog(ctx);
  try {
    const child = spawn(cmd, [...pre, "_run", taskId], {
      detached: true,
      stdio: ["ignore", log, log],
      env: { ...env, HOME: ctx.home, PACER_HOME: ctx.pacerHome },
    });
    child.unref();
    return child.pid;
  } finally { if (log !== "ignore") closeSync(log); }
};

/** Persist admission before invoking even an injected launcher. Never clear an
 * uncertain launch just because its parent returned or spawn threw. */
export function launchTaskRunner(ctx: Ctx, taskId: string, spawn: SpawnRunner, admitted?: string): number | undefined {
  const inherited = ctx.env.PACER_ADMISSION_TASK === taskId ? ctx.env.PACER_ADMISSION_LEASE : undefined;
  const lease = admitted ?? inherited ?? beginWorkSync(ctx, { kind: "task", id: taskId, label: `Task ${taskId}` });
  validatePendingWorkSync(ctx, lease);
  describeWorkSync(ctx, lease, { kind: "task", id: taskId, label: `Task ${taskId}` });
  markLaunchStartedSync(ctx, lease);
  const {operation:_requestLifetime,...launchCtx}=ctx;
  const env: Record<string, string | undefined> = {
    ...ctx.env, PACER_ADMISSION_LEASE: lease, PACER_ADMISSION_TASK: taskId,
  };
  // Always scrub (M3): the runner re-issues the grant into the agent env only.
  delete env.PACER_RUN_GRANT;
  if (env.PACER_ROLE === "orchestrator") delete env.PACER_ROLE;
  return spawn({ ...launchCtx, env }, taskId);
}
const spawnRunnerProcess: SpawnRunner = (ctx, taskId) => runnerProcess(selfCommand())(ctx, taskId);
export const spawnRunner: SpawnRunner = (ctx, taskId) => launchTaskRunner(ctx, taskId, spawnRunnerProcess);
/** The supervision worker's launcher, bound to the service's own self command. */
export const spawnRunnerWith = (command: readonly string[]): SpawnRunner => (ctx, taskId) => launchTaskRunner(ctx, taskId, runnerProcess(command));

export function validateInput(s: Strategy, input: DelegateInput): string[] {
  const p: string[] = [];
  const b = input.brief;
  if (input.title !== undefined && (typeof input.title !== "string" || !input.title.trim() || input.title.trim().length > 60)) p.push("title must be 1–60 characters after trimming");
  if (!b.goal?.trim()) p.push("goal is required");
  if (!b.repo || !isAbsolute(b.repo)) p.push("repo must be an absolute path");
  // Serve validates the folder with a bounded async stat first; never stat a repo on its main thread.
  else if (!input.repoValidated && (!existsSync(b.repo) || !statSync(b.repo).isDirectory())) p.push(`repo does not exist: ${b.repo}`);
  if (b.acceptanceTimeoutMin !== undefined && (!Number.isInteger(b.acceptanceTimeoutMin) || b.acceptanceTimeoutMin < 1 || b.acceptanceTimeoutMin > 120)) p.push("acceptance_timeout_min must be an integer between 1 and 120");
  if (b.base !== undefined && !validBase(b.base)) p.push("base must be a branch name or a 7–40 hex SHA");
  if (input.requestId !== undefined && (!input.requestId.length || input.requestId.length > 128)) p.push("request_id must be 1–128 characters");
  if (input.source !== undefined && !["planner", "ui", "cli", "onboarding"].includes(input.source)) p.push("invalid source");
  if (input.kind && !(KINDS as readonly string[]).includes(input.kind)) {
    p.push(`unknown kind "${input.kind}" (allowed: ${KINDS.join(", ")})`);
  }
  const runner = input.executor ? resolveRunner(s, input.executor) : null;
  if (input.executor && !runner) {
    p.push(`unknown executor "${input.executor}" (configured: ${Object.keys(s.providers).join(", ")})`);
  } else if (input.executor && runner?.agent === s.planner.agent && runner.account === s.planner.account && !input.dispatch?.allowDelegation) {
    p.push(`"${input.executor}" is the planner; pick an executor`);
  }
  if (input.timeoutMin !== undefined && !(input.timeoutMin >= 1 && input.timeoutMin <= 240)) {
    p.push("timeout_min must be between 1 and 240");
  }
  if(b.worktreeBase !== undefined && !["default", "head"].includes(b.worktreeBase))p.push("worktree_base must be default or head");
  if(input.worktree!==undefined && !["current","new","auto"].includes(input.worktree))p.push("worktree must be one of current, new, auto");
  if(input.worktree_reason!==undefined && (typeof input.worktree_reason!=="string" || input.worktree_reason.length>200))p.push("worktree_reason must be a string of at most 200 characters");
  if(input.group!==undefined && !/^[A-Za-z0-9][A-Za-z0-9_-]{0,39}$/.test(input.group))p.push("group must be 1–40 characters, starting alphanumeric, of letters, digits, - and _");
  return p;
}

const admissionClocks = new WeakMap<Ctx,number>();
/** Preserve the request clock while accounting for time spent awaiting admission. */
export function admissionCtx(ctx:Ctx):Ctx {
  let started=admissionClocks.get(ctx);
  if(started===undefined) {started=performance.now();admissionClocks.set(ctx,started);}
  return {...ctx,now:ctx.now+(performance.now()-started)/1000};
}

/** Authorize before entering a caller's final synchronous task transaction. */
export async function prepareDelegate(
  ctx: Ctx, original: DelegateInput, spawnFn: SpawnRunner = spawnRunner, supplied?: Strategy,
  contextFingerprint: () => string = () => "",
  validateAmend: (candidate: Readonly<DelegateInput>) => boolean = () => true,
) {
  const fresh=()=>admissionCtx(ctx);
  const {commitWith,admissionContext,admissionSignal,admissionDeadline,admissionTaskLock,admissionPaths,admissionPrepare,admissionValidate,...cloneable}=original;
  const input=structuredClone(cloneable);
  const strategy=()=>{
    try {return loadStrategy(fresh());}
    catch(error){if(supplied&&error instanceof MissingStrategyError)return supplied;throw error;}
  };
  const initial=supplied??strategy();
  const basicProblems=validateInput(initial,{...input,repoValidated:true});
  if(basicProblems.length)throw new DelegateError(basicProblems.join("; "));
  input.repoValidated=true;
  if(input.executor)input.executor=resolveRunner(initial,input.executor)?.id??input.executor;
  const routedExecutor = input.model && !input.executor
    ? (await route(fresh(), input.kind ?? null, initial, {repo: input.brief.repo, goal: input.brief.goal})).ranked[0]?.id
    : input.executor;
  const repo=input.repoRef??registeredRepo(ctx,input.brief.repo);
  const validate=(candidate:DelegateInput,current:Strategy)=>{
    const problems=validateInput(current,candidate);
    const pinnedRunner = resolveRunner(current, candidate.executor ?? routedExecutor ?? "");
    if (candidate.model && pinnedRunner?.models && !pinnedRunner.models.some(model => model.id === candidate.model))
      throw new CoreError("invalid_input", `Model "${candidate.model}" is not declared by executor "${pinnedRunner.id}"`);
    if(candidate.executor){
      const runner=resolveRunner(current,candidate.executor);
      if(runner?.enabled===false)problems.push(`${candidate.executor}: disabled`);
      if(candidate.dispatch&&!buildModelInventory(current,[],fresh().now).some(model=>model.runner===candidate.executor&&meetsRequirements(model,candidate.dispatch!.requirements)&&(!candidate.dispatch!.model||model.binding.kind==="exact"&&model.binding.id===candidate.dispatch!.model)))problems.push(`${candidate.executor}: incompatible managed model policy`);
      const reason=executorExclusion(fresh(),current,candidate.executor);if(reason)problems.push(`${candidate.executor}: ${reason}`);
    }
    if(problems.length)throw new DelegateError(problems.join("; "));
    const projects=readProjectStrategies(fresh());
    if(!repo&&Object.values(projects.projects).some(p=>p.executors))throw new CoreError("invalid_input","Resolve the repository before delegating with project policies");
    if(repo)requirePolicyIdentity(fresh(),repo);
    requireProjectExecutor(repo?resolveProjectSelection(current,repo.key,projects.projects):undefined,candidate.executor);
    if(candidate.workGrant)authorizeWorkGrant(fresh(),candidate.workGrant);
    if(candidate.admissionLease)validatePendingWorkSync(fresh(),candidate.admissionLease);
    admissionValidate?.(candidate);
  };
  const policyKind=input.dispatch?.kind??input.kind??null;
  const map=(next:{kind:string|null;requestedExecutor:string|null;placement:WorktreeRequest}):DelegateInput=>{
    const changed=next.kind!==policyKind;
    return {...input,kind:changed?next.kind:input.kind,executor:next.requestedExecutor,worktree:next.placement,
      ...(input.dispatch&&changed?{dispatch:{...input.dispatch,kind:next.kind??undefined}}:{})};
  };
  const capture=()=>{
    const current=strategy();
    return JSON.stringify({strategy:current,projects:readProjectStrategies(fresh()),repo,registered:registeredRepo(fresh(),input.brief.repo),
      parent:input.workParent?currentTask(fresh(),input.workParent):null,work:input.workParent?getWork(fresh(),input.workParent):null,
      root:input.workParent?getWork(fresh(),getWork(fresh(),input.workParent)!.rootId):null,
      active:input.workParent?listTasksWhere(fresh(),{states:["running"]}).map(t=>[t.id,t.rev]):null,
      candidates:Object.keys(current.runners).map(id=>[id,executorExclusion(fresh(),current,id)]),context:[contextFingerprint(),admissionContext?.()]});
  };
  const admission=await prepareCreationAdmission(fresh(),{goal:input.brief.goal,repo:input.brief.repo,kind:policyKind,requestedExecutor:input.executor??null,placement:input.worktree??"auto"},{
    contextFingerprint:capture,taskLock:admissionTaskLock,validateArtifacts:admissionPrepare,signal:admissionSignal,deadline:admissionDeadline,
    additionalDirectories:[...(input.reuseWorktree?[input.reuseWorktree]:[]),...(admissionPaths??[])],
    eligibleRunnerIds:Object.keys(initial.runners),allowedPlacements:input.workParent||input.reuseWorktree?[input.worktree??"auto"]:["auto","current","new"],
    validateCurrent:next=>validate(map(next),strategy()),
    validateAmend:next=>{try{const candidate=map(next);validate(candidate,strategy());return validateAmend(candidate);}catch{return false;}},
  });
  const candidate=map(admission.input);
  const synchronous=(effect:Function)=>{
    if(effect.constructor.name==="AsyncFunction"||commitWith?.constructor.name==="AsyncFunction")throw new CoreError("invalid_input","Admission effect must be synchronous");
  };
  return {
    input:structuredClone(candidate),policies:admission.policies,
    consume<T>(effect:(permit:{input:Readonly<DelegateInput>;revalidate:()=>void})=>T):Promise<T>{
      synchronous(effect);return admission.consume(({input,revalidate})=>effect({input:structuredClone(map(input)),revalidate}));
    },
    commit:()=>{
      synchronous(()=>{});
      return admission.consume(({revalidate})=>{
        let committed=false;
        const commit=()=>{if(committed)throw new CoreError("conflict","Delegation commit was already consumed");revalidate();committed=true;return commitDelegate(fresh(),candidate,spawnFn,strategy());};
        return commitWith?commitWith(commit):commit();
      });
    },
  };
}

/** Public lower API is an admitted async gateway; the raw constructor is private. */
export async function delegate(
  ctx: Ctx, input: DelegateInput, spawnFn: SpawnRunner = spawnRunner, s?: Strategy,
): Promise<TaskRecord> {
  admissionCtx(ctx);
  const lease=input.admissionLease??beginWorkSync(ctx,{kind:"launch",id:"delegate",label:"Delegating task"});
  const run=async()=>{
    const currentNow=admissionCtx(ctx).now;
    if(input.requestId) {
      const prior=listTasksWhere(ctx,{updatedSince:currentNow-600}).find(t=>t.requestId===input.requestId&&currentNow-t.createdAt>=0&&currentNow-t.createdAt<=600);
      if(prior&&(prior.brief.goal!==input.brief.goal||prior.brief.repo!==input.brief.repo)) throw new CoreError("conflict","request_id was already used for a different brief");
      if(prior) return prior;
    }
    const admission=await prepareDelegate(ctx,{...input,admissionLease:lease},spawnFn,s);
    return admission.commit();
  };
  try {return await (input.requestId?withLock(ctx,`delegate-request-${createHash("sha256").update(input.requestId).digest("hex")}`,run):run());}
  finally {finishUnlaunchedWorkSync(ctx,lease);}
}

/** A human-started root may coordinate children when its route supports strict managed execution. */
export function userStartedWork(ctx: Ctx, s: Strategy, input: DelegateInput, created: TaskRecord, origin: string | undefined): boolean {
  if (input.workParent || input.dispatch || origin !== "human" || created.interactionMode === "conversation") return false;
  if (!userStartedGrants(s.messaging)) return false;
  return (input.grant ?? (input.retryOf ? !!getWork(ctx, input.retryOf) : true)) !== false;
}

const skipOrder: ManagedSkipReason[] = ["unverified", "interactive", "unsupported", "unavailable"];
export function strictCandidateSkip(ctx: Ctx, s: Strategy, input: DelegateInput, selection: ProjectSelection | undefined, repo: string): TaskRecord["managedSkip"] | null {
  const ids = input.executor ? [input.executor] : selection?.executors
    ?? (input.kind || !s.routing.length ? executorsFor(input.kind ?? null, s) : s.routing.flatMap(rule => rule.executors.map(id => resolveRunner(s, id)?.id ?? id)));
  const misses: {code: ManagedSkipReason; detail: string}[] = [];
  // A workflow step task, and a retry of one, launches headless whatever the runner's configuration says.
  const headless = !!input.workflowStep || !!input.retryOf && isWorkflowExecutorTask(ctx, input.retryOf);
  for (const id of new Set(ids)) {
    if (!input.executor && executorExclusion(ctx, s, id)) continue;
    const ready = strictReadiness(ctx, s, id, repo, {headless});
    if (ready.ready) return null;
    misses.push({code: ready.code, detail: `${id}: ${ready.detail}`});
  }
  misses.sort((a, b) => skipOrder.indexOf(a.code) - skipOrder.indexOf(b.code));
  const first = misses[0];
  return {reason: first?.code ?? "unavailable", detail: first ? misses.map(m => m.detail).join("; ") : "No executor is available", at: ctx.now};
}

function commitDelegate(
  ctx: Ctx, input: DelegateInput, spawnFn: SpawnRunner = spawnRunner, s: Strategy = loadStrategy(ctx),
): TaskRecord {
  const lease = input.admissionLease ?? beginWorkSync(ctx, { kind: "launch", id: "delegate", label: "Delegating task" });
  let handed = false;
  try {
  const paused = readPause(ctx);
  if (input.executor) input = {...input, executor: resolveRunner(s, input.executor)?.id ?? input.executor};
  const problems = validateInput(s, input);
  if (input.executor) {
    const reason = executorExclusion(ctx, s, input.executor);
    if (reason) problems.push(`${input.executor}: ${reason}`);
  }
  if (problems.length) throw new DelegateError(problems.join("; "));
  const policies = readProjectStrategies(ctx);
  const repo = input.repoRef ?? registeredRepo(ctx, input.brief.repo);
  if (!repo && Object.values(policies.projects).some(p => p.executors)) throw new CoreError("invalid_input", "Resolve the repository before delegating with project policies");
  if (repo) requirePolicyIdentity(ctx, repo);
  const selection = repo ? resolveProjectSelection(s, repo.key, policies.projects) : undefined;
  requireProjectExecutor(selection, input.executor);
  const origin = input.workParent ? undefined : input.origin ?? callerParticipant(ctx).id;
  let managedSkip: TaskRecord["managedSkip"] | null = null;
  return withLockSync(ctx,'session-create',()=>{
  if(input.reuseWorktree&&workspaceBusy(ctx,input.reuseWorktree))throw new CoreError('conflict','Another task owns the retained checkout');
  const task = createTask(ctx, {
    title: input.title?.trim() || goalTitle(input.brief.goal),
    brief: input.brief,
    kind: input.kind ?? null,
    requestedExecutor: input.executor ?? null,
    timeoutS: Math.round((input.timeoutMin ?? DEFAULT_TIMEOUT_MIN) * 60),
    ...(input.interactive === false ? {interactive: false} : {}),
    ...(input.workflowStep ? {workflowStep: true} : {}),
    ...(input.interactive ? {interactionMode: "conversation" as const, conversation: {activity: "starting" as const}, interactive: true} : {}),
    ...(input.group ? {group: input.group} : {}),
  }, created => {
    // workParent alone must register under the parent before launch (workflow step tasks).
    if (input.workParent || input.dispatch || managedDispatchConfigured(s)) {
      registerWork(ctx, created.id, {
        ...input.dispatch,
        ...(input.difficulty ? { difficulty: input.difficulty } : {}),
        ...(input.model ? { model: input.model } : {}),
      }, input.workParent, input.workGrant);
    } else if (userStartedWork(ctx, s, input, created, origin)) {
      managedSkip = strictCandidateSkip(ctx, s, input, selection, repo?.path ?? realpathSafe(input.brief.repo));
      if (!managedSkip) {
        registerWork(ctx, created.id, {
          allowDelegation: true,
          delegationEnforcement: "strict",
          difficulty: input.difficulty ?? "standard",
          model: input.model,
        });
      }
    }
    if (input.workRequest) {
      const db = taskDatabase(ctx);
      db.query("INSERT INTO work_requests(scope,key,fingerprint,task_id) VALUES(?,?,?,?)")
        .run(input.workRequest.scope, input.workRequest.key, input.workRequest.fingerprint, created.id);
    }
  });
  updateTask(ctx,task.id,t=>{t.difficulty=input.difficulty??input.dispatch?.difficulty??"standard"; t.difficultySource=input.difficultySource??(input.difficulty||input.dispatch?.difficulty?"brief":"unspecified"); if(input.model)t.model=input.model; t.source=input.source ?? "planner"; if(input.requestId)t.requestId=input.requestId; t.placement={requested:input.worktree??"auto",...(input.worktree_reason!==undefined?{reason:input.worktree_reason}:{})};
    if(origin)t.origin=origin;
    // A reach is accepted only for the caller's own participant, like the origin it travels with.
    if(origin&&input.callerReach?.participant===origin)t.callerReach=input.callerReach;
    if(input.messaging)t.messaging=input.messaging;
    if(input.toolRoute)t.toolRoute=input.toolRoute;
    if(managedSkip)t.managedSkip=managedSkip;});
  if(input.repoRef || input.client)updateTask(ctx,task.id,t=>{if(input.repoRef)t.repo=input.repoRef;if(input.client)t.client=input.client;});
  if(input.force)updateTask(ctx,task.id,t=>{t.force=true;});
  if (input.retryOf) updateTask(ctx, task.id, t => { t.retryOf = input.retryOf; });
  if (input.reuseWorktree) updateTask(ctx, task.id, t => {
    t.worktree = input.reuseWorktree; t.baseBranch = input.baseBranch; t.baseSha = input.baseSha;
  });
  if (input.dependencies?.length && getWork(ctx, task.id)) {
    setWorkDependencies(ctx, task.id, input.dependencies, readTask(ctx, task.id)!.rev);
  }
  const heldForDeps = !!getWork(ctx, task.id) && pendingDependencies(ctx, task.id).length > 0;
  if (paused) updateTask(ctx, task.id, t => {
    t.queue = {reason: "paused", since: ctx.now, position: 1 + listTasksWhere(ctx, { states: ["queued"] }).filter(x => x.id !== t.id && x.queue).length};
  });
  else if (heldForDeps) {
    updateTask(ctx, task.id, t => {
      t.state = "queued";
      t.queue = {
        reason: "waiting_retry",
        detail: "Waiting for dispatch capacity or dependencies",
        since: ctx.now,
        position: 1 + listTasksWhere(ctx, { states: ["queued"] }).filter(x => x.id !== t.id && x.queue).length,
      };
    });
    syncDependencyWait(ctx, task.id);
  }
  else { handed = true; launchTaskRunner(ctx, task.id, spawnFn, lease); }
  return readTask(ctx,task.id)!;
  },{timeoutMs:0,staleMs:600000,conflict:true});
  } finally { if (!handed) finishWorkSync(ctx, lease); }
}

function alive(pid: number | undefined): boolean {
  if (!pid) return false;
  try {
    process.kill(pid, 0);
    return true;
  } catch (e) {
    return (e as NodeJS.ErrnoException).code === "EPERM";
  }
}

const isTerminal = (t: TaskRecord) => TERMINAL_STATES.includes(t.state);

/** Read task state without supervising or spawning runners. */
export function taskStatus(ctx: Ctx, id: string): TaskRecord | null {
  return readTask(ctx, id);
}

/** Selected records are already current; reads never supervise them. */
export function taskRecordStatus(_ctx: Ctx, t: TaskRecord): TaskRecord {
  return t;
}

/** Explicit supervision shared by the service and CLI fallback paths. */
export async function superviseTask(ctx: Ctx, id: string, spawn: SpawnRunner = spawnRunner): Promise<TaskRecord | null> {
  const t = readTask(ctx, id);
  return t ? superviseTaskRecord(ctx, t, spawn) : null;
}

/** A stop during a handover gap: record the attempt from the run's evidence and do the cleanup the old runner skipped. */
export function recordStoppedHandover(ctx: Ctx, t: TaskRecord, exit: number | null, spawn: SpawnRunner = spawnRunner): TaskRecord {
  const run = t.run!;
  const updated = updateTask(ctx, t.id, x => {
    if (x.state !== "stopped" || x.handover?.state !== "handed-over" || x.run?.dir !== run.dir || x.attempts.length >= run.attempt) return;
    x.attempts.push({ executor: run.executor, model: null, startedAt: x.attemptStartedAt ?? run.startedAt, endedAt: ctx.now, exitCode: exit ?? 143, timedOut: false, limitHit: false, log: run.logFile });
    x.result = { status: "stopped", executor: run.executor, model: null, files: "",
      report: `Stopped during a runner handover; the run ${exit === null ? "ended without an exit record" : `exited with ${exit}`}.`, backend: "direct" };
    delete x.handover; delete x.runnerPid; delete x.childPid; delete x.childIdentity; delete x.pendingAttempt;
  });
  if (getWork(ctx, t.id)) {
    dispatchDatabase(ctx).query("DELETE FROM work_reservations WHERE task_id=?").run(t.id);
    revokeWorkGrants(ctx, t.id); revokeEnforcementTokens(ctx, t.id);
  }
  // The caller's launcher: inside the supervision worker the default would use the worker's argv.
  void import("./drain").then(m => m.drainQueue(ctx, spawn)).catch(() => {});
  return updated;
}

async function superviseTaskRecord(ctx: Ctx, t: TaskRecord, spawn: SpawnRunner, stopped: () => boolean = () => false): Promise<TaskRecord> {
  const handedOver = t.handover?.state === "handed-over";
  if (!["queued", "running"].includes(t.state) && !(t.state === "stopped" && handedOver)) return t;
  const id = t.id;
  // Attempt already recorded (runner finished before stop reconcile): settle without
  // inspectOwnedExecutorRun, which denies when attempts.length + 1 !== attempt or run is null.
  if (t.executorProvider && isRecordedStopPending(t, alive)) {
    return withTaskLock(ctx, id, () => {
      const latest = readTask(ctx, id);
      if (!latest || latest.rev !== t.rev) return latest ?? t;
      if (!latest.executorProvider || !isRecordedStopPending(latest, alive)) return latest;
      return updateTask(ctx, id, current => {
        const deadline = current.stopPending?.reason === "deadline";
        const last = current.attempts[current.attempts.length - 1];
        const settled: TaskResult = {
          status: deadline ? "failed" : "stopped",
          executor: last?.executor ?? current.executor ?? null,
          model: last?.model ?? null,
          files: "",
          report: deadline
            ? "Executor deadline reached; recorded attempt already settled"
            : "Executor exited after stop was requested",
          backend: current.backend ?? "direct",
        };
        // A held root's last report survives a user stop, including this reconcile path.
        const preserved = heldSettlement(ctx, current, settled, userStopped(current));
        delete current.stopPending;
        delete current.pendingAttempt;
        delete current.childPid;
        delete current.runnerPid;
        current.result = preserved ?? settled;
        current.state = current.result.status;
        if (current.interactionMode === "conversation") current.conversation = {
          ...current.conversation, activity: "ended",
          endReason: preserved || current.state === "stopped" ? "user" : current.state === "done" ? "agent_exit" : "failure",
        };
      });
    });
  }
  if (t.state === "running" && t.executorProvider && t.stopPending && t.run &&
    !t.startIntent && !t.childPid &&
    !existsSync(`${t.run.dir}/pid`) && !existsSync(`${t.run.dir}/exit`)) {
    return withTaskLock(ctx, id, () => {
      const latest = readTask(ctx, id);
      if (!latest || latest.state !== "running" || !latest.stopPending ||
        latest.startIntent || !latest.run || latest.run.dir !== t.run!.dir ||
        latest.run.attempt !== t.stopPending!.attempt || latest.childPid ||
        existsSync(`${latest.run.dir}/pid`) || existsSync(`${latest.run.dir}/exit`)) return latest ?? t;
      return updateTask(ctx, id, current => {
        const deadline = current.stopPending?.reason === "deadline";
        delete current.stopPending;
        delete current.runClaim;
        delete current.run;
        delete current.runnerPid;
        current.state = deadline ? "failed" : "stopped";
        current.result = { status: deadline ? "failed" : "stopped", executor: current.executor ?? null,
          model: null, files: "", report: deadline ? "executor deadline reached before launch" :
            "stopped before an executor ran", backend: "direct" };
      });
    });
  }
  if (t.state === "running" && t.executorProvider === "pacer-exec-direct" &&
    t.stopPending && t.run?.host) {
    try {
      const { stopOwnedRemoteExecutorAttempt } = await import("../plugins/executor-stop");
      const { pluginRegistry } = await import("../plugins");
      const intent = t.stopPending, run = t.run;
      const verified = t.executorExitReceipt?.attempt === run.attempt &&
        t.executorExitReceipt.providerId === t.executorProvider &&
        t.executorExitReceipt.dir === run.dir &&
        t.executorExitReceipt.startedAt === run.startedAt;
      if (!verified)
        await stopOwnedRemoteExecutorAttempt(ctx, pluginRegistry(ctx), id, run.attempt, intent.graceMs);
      return withTaskLock(ctx, id, () => {
        const latest = readTask(ctx, id), receipt = latest?.executorExitReceipt;
        if (!latest || latest.state !== "running" || latest.executorProvider !== "pacer-exec-direct" ||
          latest.stopPending?.requestedAt !== intent.requestedAt ||
          latest.stopPending.attempt !== run.attempt || latest.run?.dir !== run.dir ||
          latest.run.startedAt !== run.startedAt || !receipt ||
          receipt.attempt !== run.attempt || receipt.providerId !== latest.executorProvider ||
          receipt.dir !== run.dir || receipt.startedAt !== run.startedAt) return latest ?? t;
        return updateTask(ctx, id, current => {
          const deadline = current.stopPending?.reason === "deadline";
          current.attempts.push({ executor: run.executor, model: null,
            startedAt: run.startedAt, endedAt: Date.now() / 1000,
            exitCode: receipt.exitCode, timedOut: !!deadline, limitHit: false, log: run.logFile });
          delete current.stopPending; delete current.pendingAttempt;
          delete current.childPid; delete current.runnerPid;
          current.state = deadline ? "failed" : "stopped";
          current.result = { status: deadline ? "failed" : "stopped", executor: run.executor,
            model: null, files: "", report: deadline ?
              "Remote executor deadline reached; exit verified" :
              "Remote executor exited after stop was requested", backend: "direct" };
        });
      });
    } catch (error) {
      // Preserve pending remote stop for another exact reconciliation.
      console.error(`pacer: task ${id} remote stop reconcile failed: ${String(error)}`);
    }
    return readTask(ctx, id) ?? t;
  }
  if (t.state === "running" && t.executorProvider && t.stopPending && t.run && !t.run.host) {
    try {
      const { inspectOwnedExecutorRun } = await import("../plugins/executor-run-state");
      const { stopOwnedExecutorAttempt } = await import("../plugins/executor-stop");
      const { pluginRegistry } = await import("../plugins");
      // Persist the first reconciliation, not the stop request: legacy intents and time
      // spent asleep before cleanup must still get an initial cleanup attempt.
      const started = withTaskLock(ctx, id, () => {
        const latest = readTask(ctx, id);
        if (!latest || latest.rev !== t.rev) return null;
        if (latest.stopPending!.cleanupStartedAt !== undefined) return latest;
        return updateTask(ctx, id, current => {
          current.stopPending!.cleanupStartedAt = ctx.now;
        });
      });
      if (!started) return readTask(ctx, id) ?? t;
      const intent = started.stopPending!, owner = t.executorProvider, run = t.run;
      const cleanupDeadline = Date.now() + Math.max(0, 600 - (ctx.now - intent.cleanupStartedAt!)) * 1000;
      const expired = () => Date.now() >= cleanupDeadline;
      let observed = inspectOwnedExecutorRun(ctx, id, run.attempt);
      if (observed.state === "running") {
        await stopOwnedExecutorAttempt(ctx, pluginRegistry(ctx), owner, id, run.attempt, intent.graceMs);
        observed = inspectOwnedExecutorRun(ctx, id, run.attempt);
      }
      if (observed.state === "exited" && observed.exitCode !== null) {
        return withTaskLock(ctx, id, () => {
          const latest = readTask(ctx, id);
          if (!latest || latest.state !== "running" || latest.executorProvider !== owner ||
            latest.stopPending?.requestedAt !== intent.requestedAt ||
            latest.stopPending.attempt !== run.attempt || latest.run?.dir !== run.dir ||
            latest.run.startedAt !== run.startedAt || latest.attempts.length + 1 !== run.attempt)
            return latest ?? t;
          const checked = inspectOwnedExecutorRun(ctx, id, run.attempt);
          if (checked.state !== "exited" || checked.exitCode !== observed.exitCode) return latest;
          return updateTask(ctx, id, current => {
            const deadline = current.stopPending?.reason === "deadline";
            current.executorExitReceipt = { attempt: run.attempt, providerId: owner,
              dir: run.dir, startedAt: run.startedAt, exitCode: checked.exitCode! };
            current.attempts.push({ executor: run.executor, model: null,
              startedAt: run.startedAt, endedAt: Date.now() / 1000,
              exitCode: checked.exitCode!, timedOut: deadline, limitHit: false, log: run.logFile });
            delete current.stopPending;
            delete current.pendingAttempt;
            delete current.childPid;
            delete current.runnerPid;
            current.state = deadline ? "failed" : "stopped";
            current.result = { status: deadline ? "failed" : "stopped", executor: run.executor, model: null,
              files: "", report: deadline ? "Executor deadline reached; wrapper exit verified" :
                "Executor exited after stop was requested", backend: "direct" };
          });
        });
      }
      // Without a matching launch intent, an ambiguous PID proves neither launch nor
      // ownership. Keep it pending even after the cleanup deadline; never reap it.
      const launched = (task: TaskRecord) => task.startIntent?.attempt === run.attempt &&
        task.startIntent.providerId === owner && task.startIntent.dir === run.dir;
      // A dead owned wrapper may leave its executor alive. An absent PID can still
      // be an in-flight launch, so only the bounded cleanup deadline can settle it.
      if (observed.state === "uncertain" && launched(started) && (observed.pid !== null || expired())) {
        const { stopOrphanedRun } = await import("../supervisor/orphan");
        const guard = () => {
          if (expired()) throw new Error("orphan cleanup deadline reached");
          const latest = readTask(ctx, id);
          const checked = inspectOwnedExecutorRun(ctx, id, run.attempt);
          if (!latest || !launched(latest) || latest.executorProvider !== owner || latest.run?.startedAt !== run.startedAt ||
            latest.stopPending?.requestedAt !== intent.requestedAt ||
            latest.stopPending.attempt !== run.attempt || checked.pid !== observed.pid ||
            checked.state !== "uncertain") throw new Error("orphan stop owner changed");
        };
        const cleanup = expired() ? "unverified" : await stopOrphanedRun(run.dir, observed.pid!, intent.graceMs, guard);
        if (!cleanup && !expired()) return readTask(ctx, id) ?? t;
        const cleanupUnconfirmed = cleanup !== true;
        return withTaskLock(ctx, id, () => {
          const latest = readTask(ctx, id);
          if (!latest || latest.state !== "running" || latest.executorProvider !== owner ||
            latest.stopPending?.requestedAt !== intent.requestedAt ||
            latest.stopPending.attempt !== run.attempt || latest.run?.dir !== run.dir ||
            latest.run.startedAt !== run.startedAt || latest.attempts.length + 1 !== run.attempt)
            return latest ?? t;
          const checked = inspectOwnedExecutorRun(ctx, id, run.attempt);
          // Between the outer observation and this lock the wrapper can still have recorded a
          // proper exit; the verified-exit settle above then owns the next tick's outcome.
          if (checked.state !== "uncertain" || !launched(latest)) return latest;
          return updateTask(ctx, id, current => {
            const deadline = current.stopPending?.reason === "deadline";
            // Preserve exact attempt ownership for retry, without claiming a verified exit.
            current.executorExitReceipt = { attempt: run.attempt, providerId: owner,
              dir: run.dir, startedAt: run.startedAt, exitCode: 143, unverified: true };
            current.attempts.push({ executor: run.executor, model: null,
              startedAt: run.startedAt, endedAt: Date.now() / 1000,
              exitCode: 143, timedOut: deadline, limitHit: false, log: run.logFile });
            delete current.stopPending;
            delete current.pendingAttempt;
            delete current.childPid;
            delete current.runnerPid;
            current.state = deadline ? "failed" : "stopped";
            current.result = { status: deadline ? "failed" : "stopped", executor: run.executor, model: null,
              files: "", report: cleanupUnconfirmed ?
                `${deadline ? "Executor deadline reached" : "Stop requested"}; cleanup was not confirmed; settled without a verified exit` : deadline ?
                "Executor deadline reached; the executor wrapper ended without a recorded exit" :
                "Executor ended without a recorded exit after stop was requested", backend: "direct" };
          });
        });
      }
    } catch (error) {
      // Preserve the pending intent for the next bounded reconciliation.
      console.error(`pacer: task ${id} stop reconcile failed: ${String(error)}`);
    }
    return readTask(ctx, id) ?? t;
  }
  const run = t.run, current = run && run.attempt > t.attempts.length;
  const deadRun = (t.state === "running" || t.state === "stopped") && current && !alive(t.runnerPid);
  const preparedOwnedRun = t.state === "running" && t.executorProvider === "pacer-exec-direct" &&
    !t.run && !t.stopPending && !alive(t.runnerPid) &&
    (!!t.worktreeIntent || !!t.runClaim || !!t.baseFetchIntent?.sha ||
      !!t.remotePrepareIntent);
  const r = deadRun && !run.host ? await readRunLiveness(run.dir) : null;
  if (stopped()) return t;
  let retryPaused = false;
  const supervised = withTaskLock(ctx, id, () => {
    // Repository IO yields; an independent runner may have settled meanwhile.
    const latest = readTask(ctx, id);
    if (!latest || latest.rev !== t.rev) return latest ?? t;
    if (latest.stopPending && latest.executorProvider && latest.state === "running" &&
      !latest.run && !latest.childPid && !alive(latest.runnerPid)) {
      return updateTask(ctx, id, current => {
        if (!current.stopPending || current.run || current.childPid) return;
        const deadline = current.stopPending.reason === "deadline";
        delete current.stopPending;
        delete current.runClaim;
        current.state = deadline ? "failed" : "stopped";
        current.result = { status: deadline ? "failed" : "stopped", executor: current.executor ?? null, model: null,
          files: "", report: deadline ? "executor deadline reached before launch" :
            "stopped before an executor ran", backend: "direct" };
      });
    }
    const runLive = !!run && (!!run.host || !!(r && (r.alive || r.exit !== null)));
    const relaunch = (launching?: (x: TaskRecord) => void): TaskRecord => {
      let lease: string;
      try { lease = beginWorkSync(ctx, { kind: "task", id, label: `Recovering task ${id}` }); }
      catch { return t; } // Keep recovery intent while maintenance or coordination is unavailable.
      updateTask(ctx, id, x => {
        launching?.(x);
        x.resumeSpawnedAt = ctx.now;
        if (x.handover?.state === "handed-over" && x.handover.replacementAt === undefined) x.handover.replacementAt = ctx.now;
      });
      try { launchTaskRunner(ctx, id, spawn, lease); } catch { /* ambiguous launch remains a blocker */ }
      return readTask(ctx, id)!;
    };
    if (t.state === "stopped") {
      // Stopped in a handover gap: a replacement records the outcome; without one within 60 s, the sweep does.
      if (!deadRun) return t;
      const replacementAt = t.handover!.replacementAt;
      if (replacementAt === undefined && runLive) return relaunch();
      if (replacementAt === undefined || ctx.now - replacementAt >= 60) return recordStoppedHandover(ctx, t, r?.exit ?? null, spawn);
      return t;
    }
    // Paused for an update, or crashed with no live agent and no exit record: continue the same attempt in the
    // same session (ADR 0034 decision 7). Any agent that may still be alive is left to relaunch() below.
    const plan = deadRun && r && t.state === "running" ? resumePlan(ctx, latest, r) : null;
    // Held by the service that paused it, or its agent outlived the wrapper: neither resumed, relaunched nor failed.
    if (plan === "hold" || plan === "wait") return latest;
    if (plan === "resume") {
      if (latest.resumeSpawnedAt && ctx.now - latest.resumeSpawnedAt < 60) return latest;
      const crash = !deliberatelyPaused(latest);
      // Counted only once a launch is attempted; a refused launch keeps the intent for the next sweep.
      const resumed = relaunch(x => {
        const m = x.pausedForUpdate?.attempt === run!.attempt ? x.pausedForUpdate : undefined;
        x.pausedForUpdate = { at: m?.at ?? ctx.now, attempt: run!.attempt, resumes: (m?.resumes ?? 0) + (crash ? 1 : 0), ...(crash ? { crash: true } : {}) };
      });
      if (resumed.resumeSpawnedAt === ctx.now)
        appendActivity(ctx, { kind: "update", level: "info", text: `Resuming task ${id} in its agent session`, taskId: id });
      return resumed;
    }
    if (plan === "exhausted" || plan === "retry") {
      if (plan === "retry") retryPaused = true;
      return updateTask(ctx, id, x => {
        if (TERMINAL_STATES.includes(x.state)) return;
        const m = x.pausedForUpdate;
        x.attempts.push({ executor: run!.executor, model: x.pendingAttempt?.model ?? null, startedAt: x.attemptStartedAt ?? run!.startedAt,
          endedAt: ctx.now, exitCode: r!.exit ?? 143, timedOut: false, limitHit: false, log: run!.logFile });
        delete x.pausedForUpdate; delete x.pendingAttempt; delete x.runnerPid; delete x.childPid; delete x.childIdentity;
        x.state = "failed";
        x.result = { status: "failed", executor: run!.executor, model: null, files: "", backend: "direct",
          report: plan === "retry"
            ? `Paused so pacer could update. ${run!.executor} cannot resume its agent session, so pacer retried the task once with the note "${RESUME_NOTE}".`
            : `The agent kept stopping unexpectedly: pacer resumed its session ${m?.resumes ?? MAX_RESUMES} times for this attempt and it stopped again each time. Retry the task to start it again.` };
      });
    }
    if ((preparedOwnedRun || deadRun) && (runLive || preparedOwnedRun)) {
      // A committed handover gets one immediate replacement; a failed one falls back to the 60 s throttle.
      const firstReplacement = handedOver && t.handover!.replacementAt === undefined;
      if (firstReplacement || !t.resumeSpawnedAt || ctx.now - t.resumeSpawnedAt >= 60) return relaunch();
      return readTask(ctx, id)!;
    }
    if (latest.stopPending && latest.executorProvider && deadRun) return latest;
    // Engine-owned workflow-root stays running without a process for the run's life.
    if (t.kind === "workflow-root") return t;
    const neverStarted = !t.queue && ["queued", "running"].includes(t.state) && !t.attemptStartedAt && !t.attempts.length && !alive(t.runnerPid) && ctx.now - t.createdAt > 600;
    if (neverStarted || (t.state === "running" && (t.attempts.length > 0 || t.attemptStartedAt !== undefined || ctx.now - t.createdAt > 600) && !alive(t.runnerPid))) {
      return updateTask(ctx, id, (x) => {
        if (TERMINAL_STATES.includes(x.state)) return;
        x.state = "failed";
        x.result = {
          status: "failed", executor: x.attempts.at(-1)?.executor ?? null, model: null, files: "",
          report: neverStarted ? "the pacer runner never started" : "the pacer runner exited unexpectedly", backend: "direct",
        };
      });
    }
    return t;
  });
  if (retryPaused) await retryPausedTask(ctx, id, spawn);
  return readTask(ctx, id) ?? supervised;
}

/**
 * A paused task whose agent cannot resume its session (no native resume, or none recorded) runs again once through
 * the existing retry path with the resume note. A workflow step is left failed for its workflow to retry.
 */
async function retryPausedTask(ctx: Ctx, id: string, spawn: SpawnRunner): Promise<void> {
  try {
    const [{ isWorkflowExecutorTask }, { retryWork }, core] = await Promise.all([
      import("../workflow/step-task"), import("../core/work"), import("../core")]);
    const task = readTask(ctx, id);
    if (!task || task.state !== "failed" || task.retriedBy || isWorkflowExecutorTask(ctx, id)) return;
    if (getWork(ctx, id)) await retryWork(ctx, id, { expectRev: task.rev, requestId: `resume-after-update-${id}-${task.rev}`, feedback: RESUME_NOTE }, spawn);
    else await core.tasks.retry(ctx, id, { expectRev: task.rev, feedback: RESUME_NOTE }, { delegate: (c, input) => core.tasks.delegate(c, input, spawn) });
  } catch (error) {
    console.error(`pacer: could not retry paused task ${id}: ${error instanceof Error ? error.message : String(error)}`);
  }
}

/**
 * Resume paused work and work a crash left without a live agent now, without waiting for the next sweep
 * (ADR 0034 decision 7). The same decision as the sweep; an agent that survived is left to its relaunch.
 */
export async function resumeStalledWork(ctx: Ctx, spawn: SpawnRunner = spawnRunner): Promise<void> {
  await Bun.sleep(0);
  for (const t of listTasksWhere(ctx, { states: ["running"] })) {
    if (!t.run || t.run.host || alive(t.runnerPid) || t.run.attempt <= t.attempts.length) continue;
    if (!t.pausedForUpdate && !t.run.agentSession) continue;
    try { await superviseTaskRecord({ ...ctx, now: Date.now() / 1000 }, t, spawn); }
    catch (error) { console.error(`pacer: could not resume task ${t.id}: ${String(error)}`); }
    await Bun.sleep(0);
  }
}

/** At service start: a pause held by the service before this one (an update) ends here, then paused work resumes. */
export async function resumeAtStart(ctx: Ctx, spawn: SpawnRunner = spawnRunner): Promise<void> {
  try { releaseForeignHold(ctx); } catch (error) { console.error(`pacer: could not release the update pause: ${String(error)}`); }
  await resumeStalledWork(ctx, spawn);
}

/** Query only active tasks, plus tasks stopped during a handover gap, and yield between records so HTTP can keep serving. */
export async function superviseTasks(ctx: Ctx, spawn: SpawnRunner = spawnRunner, stopped: () => boolean = () => false): Promise<void> {
  const active = listTasksWhere(ctx, { states: ["queued", "running"] });
  const gaps = listTasksWhere(ctx, { states: ["stopped"], updatedSince: ctx.now - 86400 }).filter(t => t.handover?.state === "handed-over");
  const needsSupervision = [...active, ...gaps].filter(t => {
    if (t.kind === "workflow-root") return false;     // engine-owned synthetic root
    if (t.run?.host) return false;                    // remote
    // A healthy local runner still needs supervision when stop is pending: owned
    // attempts block inside executor.run and only settle after executor.stop
    // (via this pass) kills the wrapper. Skipping them left hang stubs forever.
    if (t.runnerPid && alive(t.runnerPid) && !t.stopPending) return false;
    if (t.state === 'queued' && !t.worktreeIntent && !t.runClaim && !t.baseFetchIntent?.sha && !t.remotePrepareIntent) return false;
    return true;
  });
  for (const task of needsSupervision) {
    await Bun.sleep(0);
    if (stopped()) return;
    await superviseTaskRecord(ctx, task, spawn, stopped);
  }
  if (!stopped() && !ctx.readOnly) await (await import("../exec/live")).reapLiveWorkers(ctx);
  if (!stopped()) await drainMachineWaits(ctx, spawn);
  if (!stopped() && !ctx.readOnly) superviseAgentSessionChecks(ctx);
}

/**
 * Machine pressure and load can ease without any task finishing, so tasks held
 * by a machine guard are re-checked on the supervision tick, not only on completion.
 */
export async function drainMachineWaits(ctx: Ctx, spawn: SpawnRunner = spawnRunner, deps?: import("./drain").DrainDeps): Promise<string[]> {
  const held = listTasksWhere(ctx, { states: ["queued"] }).filter(t => t.queue?.reason === "machine_memory_pressure" || t.queue?.reason === "machine_load");
  if (!held.length) return [];
  // A full drain reads usage and routing for every queued task. Skip it while the guard
  // still holds them for the same reason; the pump's regular drain refreshes the details.
  let guard: ReturnType<typeof machineGuard> = null;
  try { guard = machineGuard(validateExecution((deps?.loadStrategy ?? loadStrategy)(ctx).execution)); } catch { guard = null; }
  if (guard && held.every(t => t.queue?.reason === guard!.reason)) return [];
  return (await import("./drain")).drainQueue(ctx, spawn, deps);
}

export async function taskWait(ctx: Ctx, id: string, timeoutS: number, pollMs = 1000): Promise<TaskRecord | null> {
  const started = Date.now(), deadline = started + timeoutS * 1000;
  for (;;) {
    const currentCtx = {...ctx, now: ctx.now + (Date.now() - started) / 1000};
    await (await import("./drain")).drainQueue(currentCtx);
    const t = await superviseTask(currentCtx, id);
    if (!t || (isTerminal(t)&&!agentChecksPending(currentCtx,id)&&!activeAgentSessions(currentCtx).some(s=>s.task_id===id)) || Date.now() >= deadline) return t;
    superviseAgentSessionChecks(currentCtx);
    await Bun.sleep(pollMs);
  }
}

/** Live-worker releases `taskStop` started and that have not finished. */
const liveReleases = new Set<Promise<void>>();

/**
 * Wait for the live-worker releases this process started. A short-lived caller (the CLI) awaits this before it exits,
 * so `pacer stop` stops the worker itself instead of leaving it to the service's next supervision pass.
 */
export async function settleLiveReleases(): Promise<void> {
  while (liveReleases.size) await Promise.all([...liveReleases]);
}

/** Mark a task stopped and kill its executor; a live runner then finalizes it as stopped. During a handover gap
 * the replacement runner, or the sweep after 60 s, records the outcome. `signal: false` leaves processes to the runner. */
export function taskStop(ctx: Ctx, id: string, options: { signal?: boolean } = {}): TaskRecord | null {
  const t = readTask(ctx, id);
  if (!t) return null;
  if(agentChecksPending(ctx,id)||activeAgentSessions(ctx).some(s=>s.task_id===id)){
    if(isTerminal(t))updateTask(ctx,id,x=>{x.state="stopped";if(x.result)x.result.status="stopped";});
    const agentRelease = import("../session/agents").then(async m => {await m.stopTaskAgentSessions(ctx,id);await stopAgentSessionChecks(ctx,id);});
    const trackedRelease:Promise<void> = agentRelease.catch(error=>{console.error("Could not stop task agent sessions:",error instanceof Error?error.message:"stop failed");}).finally(()=>liveReleases.delete(trackedRelease));
    liveReleases.add(trackedRelease);
  }
  if (t.stopPending) return t;
  if (t.executorProvider && t.state === "running") return withTaskLock(ctx, id, () => {
    const current = readTask(ctx, id);
    if (!current || current.stopPending || current.state !== "running" || !current.executorProvider) return current;
    if (current.executorProvider === "pacer-exec-direct" && current.run?.host &&
      current.remoteTransferIntent?.attempt === current.run.attempt &&
      current.remoteTransferIntent.dir === current.run.dir &&
      current.remoteTransferIntent.startedAt === current.run.startedAt && !current.run.transferredHead)
      throw new CoreError("conflict", "remote transfer is in progress; retry stop after it settles");
    return updateTask(ctx, id, row => {
      row.stopPending = {attempt: row.run?.attempt ?? row.attempts.length + 1,
        requestedAt: Date.now() / 1000, providerId: row.executorProvider!, graceMs: 5000, reason: "user"};
    });
  });
  if (t.state === "needs_input") {
    const stopped = updateTask(ctx, id, x => {
      x.state = "stopped";
      if (x.result) x.result.status = "stopped";
    });
    // A kept-alive interactive lane's worker is stopped and its terminal closed; the supervision pass retries failures.
    if (stopped.live) {
      const release: Promise<void> = import("../exec/live").then(m => m.releaseLiveWorker(ctx, stopped, "the task was stopped"))
        .catch(() => {}).finally(() => { liveReleases.delete(release); });
      liveReleases.add(release);
    }
    return stopped;
  }
  if (isTerminal(t)) return readTask(ctx,id)!;
  const runnerAlive = t.state === "running" && alive(t.runnerPid);
  const updated = updateTask(ctx, id, (x) => {
    if (TERMINAL_STATES.includes(x.state)) return;
    x.state = "stopped";
    if (!runnerAlive && x.handover?.state !== "handed-over") {
      x.result = { status: "stopped", executor: null, model: null, files: "", report: "stopped before an executor ran", backend: "direct" };
    }
  });
  if (options.signal === false) return updated;
  if (t.run?.host) {
    try {
      const host = loadStrategy(ctx).hosts[t.run.host];
      if (host && t.run.remoteDir) void new RemoteRunIO(ctx, host, t.run.remoteDir, t.run.dir)
        .stop({ graceMs: 5000, sleep: ms => Bun.sleep(ms) }).catch(() => { /* a live supervisor retries the stop */ });
    } catch { /* retain the stop flag for the supervisor when config is unavailable */ }
  } else if (updated.childPid) killTree(updated.childPid, "SIGTERM");
  return updated;
}
