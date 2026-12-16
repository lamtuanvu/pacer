import type { ApiTask, ExecutorRow } from "../read-model/types";
import type { TokenRollup } from "./token-rollup";
import type { Attempt, Brief, RoutingNote } from "./tasks";
import type { EligibilityDecision } from "@pacer/protocol-schema/shared/evidence-types";
import type { WorkOptions } from "@pacer/protocol-schema/client/params/dispatch-work";

export type { WorkOptions };

export interface FileMatch {
  repo: string;
  repoLabel: string;
  path: string;
  size?: number;
  ranges: [number, number][];
  changedBy?: { task: string; title?: string }[];
}

export type RepoScanState = "ok" | "skipped" | "timeout" | "too_large" | "error";

export interface FilesSearchResult {
  query: string;
  results: FileMatch[];
  truncated: boolean;
  repos: { key: string; state: RepoScanState }[];
}

export interface ProjectStrategyView {
  repo: { key: string; label: string; path?: string };
  rev: number;
  executors: string[] | null;
  available: { id: string; reference: string; label: string }[];
}

export interface ModelDeclaration {
  id: string;
  tier: "small" | "medium" | "frontier" | "unknown";
  strengths?: string[];
  tools?: boolean;
  context?: number;
}

export interface RunnerModels {
  revision: string;
  runner: string;
  default: string | null;
  models: ModelDeclaration[];
}

export interface RunnerRow {
  eligibility?: EligibilityDecision;
  id: string;
  state: "ok" | "blocked" | "broken" | "exhausted";
  until: number | null;
  reason: string | null;
}

export interface DiffFile {
  path: string;
  status: "added" | "modified" | "deleted" | "renamed";
  added: number;
  removed: number;
  binary: boolean;
}

export interface Cost {
  executor: { account: string; deltaPct: number | null; window: string | null; reason?: "shared" | "no_reading" } | null;
  planner: null;
}

export interface RetryOption {
  id: string;
  state: ExecutorRow["state"];
  reason: string;
}

export interface TaskDetail extends ApiTask {
  work?: { rootId: string; parentId: string | null; depth: number; allowDelegation?: boolean; userStarted?: boolean };
  managedSkip?: { reason: string };
  brief: Brief;
  attempts: (Attempt & { log: string; recording?: boolean })[];
  tokens?: TokenRollup;
  routing: RoutingNote | null;
  cost: Cost;
  acceptance: {
    cmd: string | null;
    state: "pending" | "running" | "passed" | "failed" | "none";
    tail: string;
    durationS?: number;
    summary?: string;
    machine: string | null;
  };
  summary: string | null;
  branch: string | null;
  base: string | null;
  machine: string | null;
  startedAt: number | null;
  endedAt: number | null;
  files: DiffFile[];
  retryOptions: RetryOption[];
  policyError?: string;
  timeline: { at: number; text: string }[];
  derived?: { files: "ready" | "unavailable"; branch: "ready" | "unavailable"; retryOptions: "cached" | "unavailable"; tokens?: "ready" | "unavailable"; timeline: "ready" | "partial" };
}

export interface WorkNode {
  taskId: string;
  parentId: string | null;
  rootId: string;
  depth: number;
  options: WorkOptions;
  dependencies: string[];
}

export interface WorkTreeDecision {
  attempt: number;
  engine?: string;
  proposal: { state: string; choices?: { id: string; reason: string }[]; step?: string; reason?: string } | null;
  validation?: unknown;
  recommendedAction?: unknown;
  uncertainty?: unknown;
  selectedCandidateId?: string;
  inputHash?: string;
  outputHash?: string;
  fallback?: unknown;
  enforcement?: unknown;
}

export interface WorkTreeNode extends WorkNode {
  waivedChildren: string[];
  title: string;
  state: string;
  rev: number;
  review: { accepted: boolean; note?: string | null; kind?: string | null; at?: number } | null;
  question: { text: string; at: number; answer?: string; answeredAt?: number } | null;
  retryEligibility: { allowed: boolean; reason?: string };
  executor: string | null;
  model: string | null;
  actualModel: string | null;
  decisions: WorkTreeDecision[];
  attempts: {
    tokens?: Attempt["tokens"];
    executor: string;
    model?: string | null;
    actualModel?: string | null;
    startedAt: number;
    endedAt: number;
    exitCode?: number;
    timedOut?: boolean;
    limitHit?: boolean;
    usageAtStart?: Attempt["usageAtStart"] | null;
    usageAtEnd?: Attempt["usageAtEnd"] | null;
  }[];
  createdAt: number | null;
  settledAt: number | null;
}

export interface WorkTreeTotals {
  tasks: number;
  running: number;
  queued: number;
  executionSeconds: number;
  queueWaitSeconds: number;
  dependencyWaitSeconds: number | null;
  childWaitSeconds: number | null;
  capacityWaitSeconds: number | null;
  provisionalWaits: number;
  waitAsOf: number | null;
  tokens: TokenRollup;
  usagePools: { poolId: string | null; account: string; unknownAttempts: number; [key: string]: unknown }[];
  usageMeasuredAttempts: number;
  usageUnknownAttempts: number;
}

export interface ScopedWorkTree {
  rootId: string;
  nodes: WorkTreeNode[];
  totals: WorkTreeTotals;
}