import type { Reason, ReasonCode } from "@pacer/protocol-schema/dispatch/reasons";
export interface Choice { executor: string; account: string; runner: string; model: { kind: "exact"; id: string } | { kind: "executor-default" }; host: string | null }

export interface Fallback { executor: string; runner: string; account: string; state: "eligible" | "excluded"; step?: string; reason?: Reason }

export type PlannerCost =
  | { state: "unknown"; reason: ReasonCode }
  | { state: "estimate"; tokens: { median: number; p80: number }; samples: number; basis: "kind" | "kind+repo"; window: PlannerWindow | null };

export interface PlannerWindow { account: string; usedPct: number; pacePct: number | null; mode: string }

export interface RouteExplanation {
  schemaVersion: 1; revision: string; at: number; observedAt: number | null;
  mode: "ranked" | "ladder";
  outcome: "select" | "queue" | "fail" | "override";
  kind: { value: string | null; source: "given" | "detected" | "unknown" };
  strategy: { name: string; draft: boolean; source: "project" | "strategy" | "built-in" };
  engine: { id: string; version: string; fallback?: { from: string; reason: "invalid" | "timeout" | "engine_not_running" } };
  chosen: Choice | null;
  step: { id: string; index: number; skipped: { id: string; reason: ReasonCode }[] } | null;
  reasons: Reason[]; fallbacks: Fallback[];
  planner: PlannerCost & { window?: PlannerWindow | null };
  uncertainty: Reason[];
}
