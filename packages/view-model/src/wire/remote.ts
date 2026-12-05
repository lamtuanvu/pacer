import type { ExecutorRow } from "../read-model/types";

export interface HostFacts {
  os: string | null;
  arch: string | null;
  glibc?: string | null;
  git: string | null;
  setsid: string | null;
  tools: { codex?: string; claude?: string };
}

export interface HostSummary {
  session: "recording" | "full";
  alias: string;
  ssh: string;
  maxTasks: number;
  paused: boolean;
  state: "paused" | "down" | "checking" | "needs_setup" | "ready";
  repos: string[];
  runners: string[];
  running: number;
  slots: { used: number; max: number };
}

export interface HostDetail extends Omit<HostSummary, "repos"> {
  checkedAt: number | null;
  reachableAt: number | null;
  facts: HostFacts | null;
  checks: { name: string; ok: boolean; detail: string }[];
  executors: ExecutorRow[];
  doneThisWeek: { done: number; accepted: number };
  repos: { key: string; path: string; origin: "matches" | "differs" | "no_checkout" | "unknown"; identity: "matches" | "differs" | "unknown" }[];
  accounts: { name: string; home: string; signedIn: boolean | null }[];
  worktrees: { branch: string; state: string; fate: "will remove" | "in use" | "kept" }[];
}