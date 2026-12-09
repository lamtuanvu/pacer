import type { Ctx } from "../types";
import type { RepoRef } from "../api/read-model/types";
import { realpathSafe } from "../core/git";
import type { Progress } from "../supervisor/progress";
import type { WorktreeMode } from "../config/execution";
import type { ResultCheck } from "../classify/hooks";
import type { ProcessIdentity } from "../update/desktop/process-identity";
import type { CallerReach } from "../messaging/caller-reach";

export type InteractionMode = "delegated" | "conversation";
export type ConversationActivity = "starting" | "working" | "waiting" | "idle" | "ended";
export interface ConversationState {
  activity: ConversationActivity;
  agentSessionId?: string;
  endReason?: "user" | "agent_exit" | "failure";
}

/** no_slot: a hard parallel-task cap is full. machine_*: a local machine guard holds new starts. */
export const QUEUE_REASONS = ["no_slot", "paused", "host_down", "waiting_retry", "machine_memory_pressure", "machine_load"] as const;
export type QueueReason = (typeof QUEUE_REASONS)[number];
/** What the machine guard observed at the last scheduling check. */
export interface MachineWait { memoryPressure?: "normal" | "warning" | "critical"; memoryPressureLimit?: "warning" | "critical"; loadPerCore?: number; loadLimit?: number }

export type TaskState = "queued" | "running" | "done" | "partial" | "failed" | "limit" | "stopped" | "needs_input";
export const TERMINAL_STATES: readonly TaskState[] = ["done", "partial", "failed", "limit", "stopped", "needs_input"];

/** What the planner hands over. `repo` is an absolute path; `acceptance` is a shell command run in it. */
export interface Brief {
  goal: string;
  repo: string;
  scope?: string;
  acceptance?: string;
  /** Acceptance deadline in minutes (integer 1–120); omitted means 10. */
  acceptanceTimeoutMin?: number;
  constraints?: string;
  context?: string;
  feedback?: string;
  qa?: { q: string; a: string }[];
  base?: string;
  worktreeBase?: "default" | "head";
  /** Set only by the workflow engine for a code step: the executor must commit. */
  commitWork?: boolean;
  /** Set only by the workflow engine: the run's evidence directory, which `step.artifact` accepts files from. */
  evidenceDir?: string;
  /** Run the acceptance command with `set -o pipefail`. Off by default: the command runs exactly as written. */
  pipefail?: boolean;
}

export interface RoutingNote {
  eligibility?: import("../evidence/types").EligibilityDecision;
  fallback?: "uncertain";
  policy?: { source: "project"; repoKey: string; rev: number; executors: string[] };
  kind: string | null;
  kindSource: "brief" | "classifier";
  rule: string;
  chosen: string;
  why: string;
  skipped: { executor: string; reason: string }[];
}

export interface AttemptUsage {
  account: string;
  usedPct: number | null;
  window: string | null;
  at: number;
  poolId?: string | null;
  resetEpoch?: number | null;
  capturedAt?: number | null;
  observationId?: string | null;
  stale?: boolean;
}

export type TokenCoverage = "measured" | "partial" | "unknown";

/**
 * Token usage of one attempt. `null` means "not reported", never zero. `total` is the provider's own
 * total, or input + output when the provider splits them; cache reads and writes stay out of it.
 */
export interface AttemptTokens {
  coverage: TokenCoverage;
  /** Fresh input tokens, excluding cached reads. */
  input: number | null;
  cacheRead: number | null;
  cacheWrite: number | null;
  /** Including reasoning tokens. */
  output: number | null;
  /** Subset of `output`, where reported. */
  reasoning: number | null;
  total: number | null;
  /** Model requests made during the attempt, where reported. */
  turns: number | null;
  source: "executor-json" | "executor-text" | "endpoint-response" | "adapter";
  /** True when stdout that repository code could also write was the source. */
  selfReported: boolean;
  /** Extractor id and version, e.g. "claude-stream-json@1". */
  extractor: string;
  capturedAt: number;
  /** Why coverage is partial or unknown. */
  note?: string;
}

export interface Attempt {
  tier?: {
    requestedDifficulty: import("../dispatch/tier-select").Difficulty | "unspecified";
    difficultySource: "explicit" | "unspecified" | "work" | "legacy";
    effectiveDifficulty: import("../dispatch/tier-select").Difficulty;
    targetTier: import("../dispatch/types").TierTargets["standard"];
    selectedTier: import("../dispatch/types").ModelRecord["tier"] | null;
    reason: import("../dispatch/tier-select").TierReason;
  };
  tokens?: AttemptTokens;
  routing?: RoutingNote;
  usageAtStart?: AttemptUsage;
  usageAtEnd?: AttemptUsage;
  executor: string;
  model: string | null;
  actualModel?: string | null;
  dispatchSettingsHash?: string;
  startedAt: number;
  endedAt: number;
  exitCode: number;
  timedOut: boolean;
  limitHit: boolean;
  log: string;
  brokenReason?: string;
  /** The attempt was stopped after its pings for progress went unanswered; the task moves to another executor. */
  unresponsive?: { pings: number };
}

export interface Verification {
  files: string;
  /** `exitCode` and `shell` are always set by `verifyRepo`; optional so hand-built results (tests, other callers) need not supply them. */
  acceptance?: {
    cmd: string; passed: boolean; tail: string; durationS?: number; summary?: string; machine?: string | null;
    exitCode?: number; shell?: string; hint?: string; timedOut?: boolean;
  };
}

export interface TaskResult extends Verification {
  status: Exclude<TaskState, "queued" | "running">;
  executor: string | null;
  model: string | null;
  report: string;
  /**
   * The runner set this from the attempt's own stdout and stderr when a native resume
   * was refused. Settlement must not infer that from `report`, which can drop stderr.
   */
  resumeRejected?: boolean;
  /** Set when one caller has claimed the same-turn handover for this refusal. */
  resumeClaim?: string;
  backend: string;
  worktree?: string;
  brokenExecutor?: string;
  brokenReason?: string;
  check?: ResultCheck;
}

export type WorktreeRequest = "current" | "new" | "auto";
export interface ResolvedPlacement { mode: "current" | "new"; why: string }
export interface TaskPlacement extends Partial<ResolvedPlacement> { requested: WorktreeRequest; reason?: string }

/** Pure placement choice; callers veto explicit current when the worktree is busy. The uncommitted-work hint only counts when the worktree is actually dirty. */
export function resolvePlacement(task: Pick<TaskRecord,"kind"|"brief"|"placement">, strategy: WorktreeMode, busy: boolean, dirty = false): ResolvedPlacement {
  const requested=task.placement?.requested;
  if(requested==="current"||requested==="new")return {mode:requested,why:`agent: ${task.placement?.reason?.trim() || "no reason given"}`};
  if(busy)return {mode:"new",why:"another task is writing there"};
  if(task.kind==="research")return {mode:"current",why:"read-only kind"};
  if(dirty&&/uncommitted|in[ -]progress|working[ -]tree|unstaged/i.test([task.brief.goal,task.brief.context,task.brief.scope].join("\n")))return {mode:"current",why:"builds on uncommitted work"};
  return {mode:strategy==="current"?"current":"new",why:"strategy default"};
}

/** Retried attempt reusing a prior checkout: in-place when that path is the brief repo itself, else isolated. */
export function reuseWorktreePlacement(worktree: string, briefRepo: string): ResolvedPlacement {
  return {
    mode: realpathSafe(worktree) === realpathSafe(briefRepo) ? "current" : "new",
    why: "reuse task worktree",
  };
}

/** Commit a running task's changes are counted from: the new worktree's base, or the in-place start commit. */
export function progressBase(t: Pick<TaskRecord, "run" | "placement" | "baseSha" | "baseBranch" | "startSha">): string | null {
  // Orca owns its terminal and has no direct RunRef. Its resolved placement
  // carries the same baseline semantics as a direct attempt.
  const mode = t.run?.mode ?? t.placement?.mode;
  return mode === "new" ? t.baseSha ?? t.baseBranch ?? null : mode === "current" ? t.startSha ?? null : null;
}

export interface RunnerHandover {
  protocol: number;
  pacer: string;
  identity: ProcessIdentity;
  state?: "handed-over";
  committedAt?: number;
  signalledAt?: number;
  declinedAt?: number;
  replacementAt?: number;
}

export interface NativeAgentSession {
  id: string;
  source: "header" | "assigned" | "lookup";
  /** Cursor aliases can switch products between turns. Older records use the executor's original product. */
  product?: "cursor" | "grok";
}
export interface RunRef {
  interactionMode?: InteractionMode;
  session?: "interactive";
  takeover?: boolean;
  agentSession?: NativeAgentSession;
  turnResume?: "replayed";
  host?: string;
  remoteDir?: string;
  remoteWorktree?: string;
  remoteBranch?: string;
  transferredHead?: string;
  baseSha?: string;
  dir: string;
  attempt: number;
  executor: string;
  startedAt: number;
  mode: "current" | "new";
  workdir: string;
  logFile: string;
  lastMessageFile?: string;
  waitKey?: string;
  idleAlertedAt?: number;
  /**
   * When the agent's screen first showed a transient provider retry banner without progress since; `fingerprint` is the
   * worktree's git state then, `ended` the verdict the plugin path's run monitor stopped the run on (an idle stop too).
   */
  retryBanner?: { since: number; reason: string; fingerprint?: string; ended?: "limit" | "provider" | "idle" };
}

export interface ReviewRequest { note: string; at: number }

/**
 * A worker an interactive lane's backend owns and can reach live: `task.send` delivers into it, an answer reattaches to it,
 * and it holds its executor's slot while the task waits in `needs_input`. `task.stop`, expiry and settlement release it.
 */
export interface LiveWorker {
  /** The backend that owns the worker; only it can send into or release it. */
  backend: string;
  worker: string;
  terminal: string;
  executor: string;
  /** The agent the backend expects in the terminal's foreground; input is refused when anything else is there. */
  agent: string;
  incarnation?: string;
  /** When the worker last became idle-owned (started, escalated or reattached), for the idle expiry. */
  since: number;
}

export interface TaskRecord {
  difficulty?: import("../dispatch/work").WorkOptions["difficulty"];
  difficultySource?: "brief" | "unspecified";
  model?: string;
  /** Host-authorized origin fetch is journaled before effect; unresolved outcomes cannot be retried. */
  baseFetchIntent?: { attempt: number; providerId: string; repoTop: string;
    originHash: string; base?: string; sha?: string };
  /** Exact local attempt directory claimed before creation and cleared with the durable run reference. */
  runClaim?: { attempt: number; providerId: string; executor: string; workdir: string; dir: string;
    session?: "interactive";
    host?: string; remoteDir?: string; remoteBranch?: string; baseSha?: string };
  /** A wrapper start may have reached the OS; never authorize a second start for this attempt. */
  startIntent?: { attempt: number; providerId: string; dir: string };
  /** Exact provider-owned run settlement; unverified does not certify wrapper exit or process cleanup. */
  executorExitReceipt?: { attempt: number; providerId: string; dir: string; startedAt: number; exitCode: number; unverified?: true };
  /** Exact terminal interactive report reaped by the host before logical settlement. */
  executorReportReceipt?: { attempt: number; providerId: string; dir: string; startedAt: number;
    status: "done" | "failed"; summary: string; at: number; exitCode: number };
  /** Durable exact placement claimed before an executor-owned Git worktree effect. */
  worktreeIntent?: { attempt: number; providerId: string; repoTop: string; repoMain: string;
    path: string; workdir: string; branch: string; baseSha: string };
  /** PREPARE may have reached SSH; only read-only reconciliation may follow a missing receipt. */
  remotePrepareIntent?: { attempt: number; providerId: string; executor: string; alias: string;
    hostFingerprint: string; repoTop: string; originHash: string; checkout: string; tag: string;
    baseSha: string; base: string; missingBaseReceiptAt?: number; bundleRetryIssuedAt?: number };
  /** Fix the local destination before a remote bundle can publish a branch. */
  remoteTransferIntent?: { attempt: number; providerId: string; dir: string;
    startedAt: number; branch: string; oldHead: string };
  /** Complete fixed preflight proved an exited failed remote attempt has no commits to transfer. */
  remoteTransferNoWork?: { attempt: number; providerId: string; dir: string;
    startedAt: number; exitCode: number };
  /** Persisted owner of a plugin-backed direct attempt, including before its run directory exists. */
  executorProvider?: string;
  /** A stop request is not terminal until the exact executor exit is verified. */
  stopPending?: { attempt: number; requestedAt: number; cleanupStartedAt?: number; providerId: string; graceMs: number;
    reason?: "user" | "deadline" };
  /** The broker stopped this attempt after `pings` no-progress pings went unanswered; the runner classifies the end from it. */
  unresponsive?: { attempt: number; pings: number };
  sessionDraftId?: string;
  interactionMode?: InteractionMode;
  conversation?: ConversationState;
  /** `pacer delegate --interactive`: a conversation that may run on any backend and keep its worker live. A chat from `session.create` stays on the direct backend, whose terminal `session.io` streams. */
  interactive?: boolean;
  /** Lanes sharing a named Orca parent worktree (`pacer delegate --group`); cosmetic grouping when the backend isn't Orca. */
  group?: string;
  /** Who most recently delivered live input into this task's running terminal (`pacer send`); a short lease, not a process lock. */
  driving?: { by: string; at: number };
  /** The interactive lane's worker the backend keeps owning, while running and after a `needs_input` escalation. */
  live?: LiveWorker;
  reviewRequest?: ReviewRequest;
  settledAt?: number;
  archived?: boolean;
  archivePath?: string;
  title?: string;
  source?: "planner" | "ui" | "cli" | "onboarding";
  requestId?: string;
  /** The host created this task for a workflow step, or as its child or retry: it launches headless. */
  workflowStep?: boolean;
  /**
   * Host-only tool route for a workflow step (D9). Set when the step declares `needs`.
   * `chosen` stays null until a runner that advertises every need is picked.
   */
  toolRoute?: {
    needs: import("../workflow/schema").EvidenceNeed[];
    qualified: string[];
    missing: import("../workflow/schema").EvidenceNeed[];
    chosen: string | null;
    why: string;
  };
  repo?: RepoRef;
  client?: string;
  /** Checkpoint for the in-flight attempt, retained when its runner resumes. */
  pendingAttempt?: Pick<Attempt, "routing" | "usageAtStart" | "tier"> & {model?: string | null};
  rev: number;
  question?: { text: string; at: number; answer?: string; answeredAt?: number };
  run?: RunRef;
  takeover?: {state: "starting" | "driving" | "ended"; at: number; sessionId: string; by?: string};
  progress?: Progress;
  /** Step-task terminal may be waiting on a prompt-like line (Phase 4 detector). */
  promptWait?: { text: string; at: number };
  resumeSpawnedAt?: number;
  /**
   * Paused so pacer could update or restart (ADR 0034 decision 7), or found without a live agent after a crash.
   * Not a stop: the task stays `running` with its run and agent session. `attempt` is the paused attempt;
   * `resumes` counts session resumes of that attempt; `resumedAt` is set once a resumed agent runs, and while it
   * is set the task is no longer paused.
   */
  pausedForUpdate?: { at: number; attempt: number; resumes: number; resumedAt?: number; crash?: boolean };
  review?: {accepted:boolean; kind:string|null; note:string|null; at:number};
  resolved?: string;
  resolutionCheckedAt?: number;
  baseBranch?: string;
  baseSha?: string;
  /** HEAD when the first local in-place attempt started; live progress counts from it. */
  startSha?: string;
  placement?: TaskPlacement;
  worktree?: string;
  /** Set when pacer removed this lane's unused worktree and cleared its recorded path; an answer then starts from `baseSha`. */
  worktreeReleased?: { at: number; path: string };
  /** The machine id of the pacer home that created the task, once it has an identity. */
  machineId?: string;
  id: string;
  createdAt: number;
  kind: string | null;
  requestedExecutor: string | null;
  /** Set when the requested executor could not run and another one did. */
  executorFallback?: { requested: string; reason: string; executor: string };
  timeoutS: number;
  brief: Brief;
  state: TaskState;
  queue?: { nextAt?: number; reason: QueueReason; detail?: string; since: number; position: number; limit?: "executor" | "machine" | "host"; capacity?: {used: number; max: number}; machine?: MachineWait };
  runnerPid?: number;
  handover?: RunnerHandover;
  runnerPacer?: string;
  childIdentity?: ProcessIdentity;
  executor?: string;
  backend?: string;
  attemptStartedAt?: number;
  dismissed?: boolean;
  /** Participant that started this task when it has no work parent: "human" or "external:<key>". */
  origin?: string;
  /** How to reach that caller again for a decision; recorded at delegate from its env, kept on retries. */
  callerReach?: CallerReach;
  /**
   * Set while a message turn is queued or running; cleared when the run ends. `session` is the native session captured
   * when the turn started; `replay` launches fresh with the brief and the thread after a failed resume.
   */
  pendingTurn?: { id: string; executor: string; at: number; session?: NativeAgentSession; replay?: boolean };
  /**
   * Set for an orchestrator turn. `resume` asks the planner runner's existing headless
   * resume path to continue `id`; otherwise the launch assigns `id` as a new session.
   */
  orchestratorSession?: { id: string; resume: boolean };
  /** A message turn typed into the live session; `statusAt` is the session status mtime at delivery. */
  liveTurn?: { id: string; at: number; statusAt: number };
  /** Why pending messages are not typed into the live session yet. */
  liveBlocked?: "viewer";
  /** The last live delivery that failed; its messages went back to pending. */
  liveError?: { at: number; message: string };
  /** Closed for messaging by its parent; no more turns. */
  msgClosed?: boolean;
  /**
   * Why a task a person started runs unmanaged although managed work was on: no executor it could route to can run
   * strict managed work (`refused`: the runner found that at launch and converted it). `detail` is technical.
   */
  managedSkip?: { reason: ManagedSkipReason; detail: string; at: number };
  /** Per-tree guardrail override given at delegate time; read from the tree's root task. */
  messaging?: import("../messaging/types").MessagingOverride;
  retryOf?: string;
  retriedBy?: string;
  force?: boolean;
  fromPanel?: boolean;
  /** The diagnostics check this task was started to fix (`doctor.fix.delegate`). */
  diagnosticCheck?: string;
  /** The canvas comment batch this task was started for. */
  canvas?: { projectId: string; view: string; batchId: string };
  /** The rerun of `diagnosticCheck` after the task was accepted; passed only if the check passes. */
  diagnosticRecheck?: { at: number; passed: boolean; level: "ok" | "warn" | "fail" | "info" | null; detail: string };
  childPid?: number;
  attempts: Attempt[];
  result?: TaskResult;
}

export type ManagedSkipReason = "interactive" | "unsupported" | "unverified" | "unavailable" | "refused";

/** A live question needs an answer without surrendering the running attempt's ownership. */
export function visibleTaskState(task: Pick<TaskRecord, "state" | "question">): TaskState {
  return task.state === "running" && task.question && task.question.answer === undefined ? "needs_input" : task.state;
}

/** A stored needs_input task still needs the user only while its question is unanswered
 *  (no answer yet), it was not superseded by a retry, and it is not dismissed.
 *  This is the attention rule's predicate, factored so every selection (active set,
 *  snapshot window, live events) shares it: a task answered via the retry path or
 *  dismissed no longer holds a place as a live question. Mirrors the SQL
 *  `awaitsAnswerSql` (store.ts) and the Rust `awaits_answer` (pacer-store). */
export function awaitsAnswer(task: {
  state: string;
  question?: { answer?: string | null } | null;
  retriedBy?: string | null;
  dismissed?: boolean;
}): boolean {
  return task.state === "needs_input" && !!task.question && task.question.answer === undefined && !task.retriedBy && !task.dismissed;
}

/** Whether a follow-up message can resume this task's own session. */
export function canContinue(_ctx: Ctx, t: TaskRecord): boolean {
  return t.interactionMode !== "conversation" && !!t.run && (!!t.run.agentSession || /opencode/.test(t.run.executor));
}
