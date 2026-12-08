import type { RunAttentionPriority } from "../attention/types";
export type SnapshotWaitsOn = "you" | "planner" | "executors" | "nothing";

export interface SnapshotRunSteps {
  running: number;
  waiting: number;
  done: number;
  failed: number;
}

export interface SnapshotRun {
  id: string;
  letter: string;
  title: string;
  workflow: string;
  /** Notification owner: `human`, `external:<kind>[:<session>]`, or absent. */
  origin?: string;
  status: "running" | "waiting";
  priority: RunAttentionPriority;
  paused_reason?: string;
  waits_on: SnapshotWaitsOn;
  steps: SnapshotRunSteps;
  orchestrator: { state: string; planner?: string; reason?: string; next_wake_at?: number; session_id?: string };
}
