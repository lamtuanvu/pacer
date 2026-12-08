export type InteractionMode = "delegated" | "conversation";

export type ConversationActivity = "starting" | "working" | "waiting" | "idle" | "ended";

export interface ConversationState {
  activity: ConversationActivity;
  agentSessionId?: string;
  endReason?: "user" | "agent_exit" | "failure";
}

export interface TaskQuestion { text: string; at: number; answer?: string; answeredAt?: number }
export interface TaskStopPending { attempt: number; requestedAt: number; cleanupStartedAt?: number; providerId: string; graceMs: number; reason?: "user" | "deadline" }
export type TaskSource = "planner" | "ui" | "cli" | "onboarding";
export interface TaskPromptWait { text: string; at: number }
export interface TaskDiagnosticRecheck { at: number; passed: boolean; level: "ok" | "warn" | "fail" | "info" | null; detail: string }
/** no_slot: a hard parallel-task cap is full. machine_*: a local machine guard holds new starts. */
export const QUEUE_REASONS = ["no_slot", "paused", "host_down", "waiting_retry", "machine_memory_pressure", "machine_load"] as const;
export type QueueReason = (typeof QUEUE_REASONS)[number];
/** What the machine guard observed at the last scheduling check. */
export interface MachineWait { memoryPressure?: "normal" | "warning" | "critical"; memoryPressureLimit?: "warning" | "critical"; loadPerCore?: number; loadLimit?: number }
export interface TaskQueue { nextAt?: number; reason: QueueReason; detail?: string; since: number; position: number; limit?: "executor" | "machine" | "host"; capacity?: {used: number; max: number}; machine?: MachineWait }
