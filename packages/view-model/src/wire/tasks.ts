import type { EligibilityDecision } from "@pacer/protocol-schema/shared/evidence-types";

export type TaskState = "queued" | "running" | "done" | "partial" | "failed" | "limit" | "stopped" | "needs_input";

export interface Brief {
  goal: string;
  repo: string;
  scope?: string;
  acceptance?: string;
  acceptanceTimeoutMin?: number;
  constraints?: string;
  context?: string;
  feedback?: string;
  qa?: { q: string; a: string }[];
  base?: string;
  worktreeBase?: "default" | "head";
  commitWork?: boolean;
  evidenceDir?: string;
  pipefail?: boolean;
}

export interface RoutingNote {
  eligibility?: EligibilityDecision;
  fallback?: "uncertain";
  policy?: { source: "project"; repoKey: string; rev: number; executors: string[] };
  kind: string | null;
  kindSource: "brief" | "classifier";
  rule: string;
  chosen: string;
  why: string;
  skipped: { executor: string; reason: string }[];
}

export type TokenCoverage = "measured" | "partial" | "unknown";

export interface AttemptTokens {
  coverage: TokenCoverage;
  input: number | null;
  cacheRead: number | null;
  cacheWrite: number | null;
  output: number | null;
  reasoning: number | null;
  total: number | null;
  turns: number | null;
  source: "executor-json" | "executor-text" | "endpoint-response" | "adapter";
  selfReported: boolean;
  extractor: string;
  capturedAt: number;
  note?: string;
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

export interface Attempt {
  tier?: {
    requestedDifficulty: "simple" | "standard" | "complex" | "unspecified";
    difficultySource: "explicit" | "unspecified" | "work" | "legacy";
    effectiveDifficulty: "simple" | "standard" | "complex";
    targetTier: "small" | "medium" | "frontier";
    selectedTier: "small" | "medium" | "frontier" | "unknown" | null;
    reason: string;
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
  unresponsive?: { pings: number };
}

export interface ResultCheck { pass: boolean; confidence: number; adapter: string }

export interface TaskResult {
  files: string;
  acceptance?: {
    cmd: string;
    passed: boolean;
    tail: string;
    durationS?: number;
    summary?: string;
    machine?: string | null;
    exitCode?: number;
    shell?: string;
    hint?: string;
    timedOut?: boolean;
  };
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