import type { TaskQuestion, TaskDiagnosticRecheck, TaskPromptWait, TaskQueue, TaskSource } from "../wire/task";
import type { AttentionItem } from "../attention/types";
import type { UsageState } from "@pacer/protocol-schema/shared/usage-types";
export type { AttentionItem, Action } from "../attention/types";
export type { ActivityEntry } from "../wire/activity";
import type { LinkSnapshot, TaskData } from "../link/envelope";

export interface RepoRef { key: string; label: string; path: string; unreachable?: true; identityUnverified?: true }
/** fullTitle is complete display text; title remains the compact compatibility fallback. */
export type TaskDataV2 = TaskData & { work?: {rootId:string;parentId:string|null;depth:number;allowDelegation?:boolean;userStarted?:boolean}; activeAgentSessions?:number; archived?: boolean; archivePath?: string; title: string; fullTitle?: string; question?: TaskQuestion | undefined; promptWait?: TaskPromptWait | undefined; rev: number; queue: TaskQueue | undefined | null; repo: RepoRef; kind: string | null; host: string | null; /** Account and model the in-flight attempt uses while running, otherwise the latest attempt's; null when unknown. */ account: string | null; model: string | null; source?: TaskSource | undefined; /** Participant that started this root: "human" or "external:<agent>[:<session>]". */ origin?: string; diagnosticCheck?: string; diagnosticRecheck?: TaskDiagnosticRecheck | undefined; messages?: { unreadForHuman: number; question?: { id: string; text: string; at: number } }; liveness?: { stalled: boolean; reason: string; waitingOn?: string; since: number; escalatedAt?: number } };
export type ApiTask = TaskDataV2;
export interface ExecutorRow {
 stale?: boolean;
 eligibility?: import("@pacer/protocol-schema/shared/evidence-types").EligibilityDecision;
 id: string; agent: string; account: string; host: string | null; model: string | null;
 rank: number | "planner"; enabled: boolean;
 state: "ready" | "busy" | "full" | "failing" | "down" | "blocked" | "exhausted" | "disabled" | "checking";
 /** Ready to route, but a managed endpoint whose test task has not run yet. Shown as "Not tested". */
 untested?: true;
 tone: "good" | "info" | "warn" | "bad" | "muted";
 sub: string; reason?: string; usedPct: number | null; pacePct: number | null; paceReason?: string;
 limitedBy?: "machine" | "host";
 slots: { used: number; max: number }; lastCheck: { at: number; passed: boolean; detail?: string } | null;
 recentFailures: number; next: boolean;
 /** Additive: the runner's one usage record (ADR 0030); the row's quoted fields derive from it. Named `usageState` because `usage` is already this row's UsageKind. */
 usageState?: UsageState;
}
export interface AccountSummary {
 stale?: boolean; capturedAt?: number | null;
 eligibility?: import("@pacer/protocol-schema/shared/evidence-types").EligibilityDecision;
 name: string; agent: string; source: string; usedPct: number | null; pacePct: number | null;
 window: string | null; resetsAt: number | null; verdict: string; signedIn: boolean | null; executors: string[];
 spendUsdWeek: number | null; capUsdWeek: number | null;
 /** Additive: the account's one usage record (ADR 0030); the row's quoted fields derive from it. Named `usageState` because `usage` is already this row's UsageKind. */
 usageState?: UsageState;
}
export interface PlannerMeter {
 eligibility?: import("@pacer/protocol-schema/shared/evidence-types").EligibilityDecision;
 runner: string; agent: string; usedPct: number | null; pacePct: number | null; deltaPts: number | null;
 verdict: "behind" | "on_pace" | "ahead" | "out" | "unknown";
 activeHoursLeft: number | null; resetsAt: number | null; window: string | null; stale: boolean;
 advice: string; mode: string; modeHeldUntil?: number;
 /** Additive: the planner runner's one usage record (ADR 0030). Named `usageState` because `usage` is already this row's UsageKind. */
 usageState?: UsageState;
}
export interface Counts {
 attention: number; problems: number; review: number; running: number; queued: number; ready: number; executors: number; setupOpen: number; hostsWithProblems: number;
 byRepo: Record<string, { review: number; running: number; attention: number }>;
}
export interface Today { since: number; done: number; accepted: number; rejected: number; failed: number; byRepo: Record<string, number> }
export interface HostSummary { alias: string; ssh: string; state: "unknown" | "paused" | "down" | "checking" | "needs_setup" | "ready"; running: number; maxTasks: number; executors: string[]; repos: number }
export interface SetupSummary { policy?: import("../words").PolicySummary; complete: boolean; onboarded?: boolean; ready?: boolean; open: number; items: import("../wire/setup-checklist").SetupItem[] }
export type PresenterRef = { client_id: string; kind: (typeof import("@pacer/protocol-schema/client/params/clients-registry").CLIENT_KINDS)[number] };
export type ServiceNotifiers = { os: PresenterRef | null; terminal: PresenterRef | null; browser: PresenterRef | null };
export interface ServiceInfo { projectStrategyError?: string; version: string; protocol: string; pid: number; startedAt: number; starting?: true; waiting?: import("../wire/waiting").Waiting; /** Additive; absent on older snapshots and fixtures. Production always sets it. */ notifiers?: ServiceNotifiers; notifier: PresenterRef | null }
export interface ReadModelFields {
 policy: import("../words").PolicySummary;
 desktopUpdates?: import("../wire/update-status").UpdateStatus[];
 pause: PauseState | null; attention: AttentionItem[]; service: ServiceInfo; planner: PlannerMeter | null; counts: Counts; today: Today;
 machine: MachineCapacity;
 executors: ExecutorRow[]; accounts: AccountSummary[]; hosts: HostSummary[]; repos: RepoRef[]; setup: SetupSummary;
 /** Additive /v3-only live run summaries (Phase 6). Absent on v2. */
 runs?: import("../wire/read-model-runs").SnapshotRun[];
}
export type ReadModel = ReadModelFields;

/**
 * Local capacity. hardCap is the fixed cap, or null with unlimited true when none is set.
 * The guard fields describe what holds new local starts; null signals are unavailable.
 */
export interface MachineCapacity { agentSessionsRevision?: string;
 os?: string; arch?: string;
 used: number;
 /**
  * @deprecated Legacy 3.0 field kept numeric for older clients' free-slot math: hardCap when
  * set, otherwise Number.MAX_SAFE_INTEGER. Read hardCap and unlimited instead; never display it.
  */
 max: number;
 hardCap: number | null; unlimited: boolean;
 memoryPressure?: "normal" | "warning" | "critical" | null; memoryPressureLimit?: "critical" | "warning" | "off";
 loadPerCore?: number | null; loadLimit?: number | null;
 open?: boolean; reason?: "machine_memory_pressure" | "machine_load"; detail?: string;
}
export interface PauseState { until: number | null; reason: string | null; by: string | null }
export type SnapshotV2 = Omit<LinkSnapshot, "tasks"> & ReadModelFields & { tasks: TaskDataV2[]; attention: AttentionItem[]; pause?: PauseState | null };
export interface Job {
 id: string; kind: "account.usage.check" | "host.check" | "runner.check" | "host.repo.setup" | "host.clean" | "update.apply";
 target: string; state: "running" | "passed" | "failed" | "cancelled";
 steps: { name: string; state: "pending" | "running" | "passed" | "failed" | "skipped"; detail?: string }[];
 startedAt: number; endedAt?: number; error?: { code: string; message: string; hint?: string };
}
export const ENTITY_EVENT_TYPES = ["desktop.update", "planner", "executor", "account", "host", "repo", "counts", "attention", "job", "activity", "notify", "message", "liveness", "control"] as const;

export type SnapshotV3 = ReadModelFields & Pick<LinkSnapshot, "seq" | "at" | "mode"> & { tasks: ApiTask[]; strategies: NonNullable<LinkSnapshot["strategies"]> };
