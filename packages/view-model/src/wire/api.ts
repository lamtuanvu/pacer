import type { LinkSnapshot } from "../link/envelope";
import type { Hello as ProtocolHello } from "./protocol.generated";

export type ApiErrorCode =
  | "not_found" | "unknown_op" | "unknown_task" | "invalid_input" | "unknown_executor" | "conflict" | "not_allowed"
  | "too_large" | "internal" | "unavailable" | "rate_limited" | "plugin_timeout" | "plugin_unavailable"
  | "plugin_refused" | "capability_denied" | "unknown_plugin";

/** The generated protocol `Hello` (protocol, previous) with the fields every service reply carries. */
export type Hello = ProtocolHello & { pacer: string; ops: string[]; events: string[]; desktopBuildDiagnostic?: unknown; desktopServiceOrigin?: unknown };

export interface ApiClient {
  kind: "inprocess" | "http" | "stdio";
  hello(): Promise<Hello>;
  snapshot(): Promise<{ protocol: string; seq: number; snapshot: LinkSnapshot }>;
  call<T = unknown>(op: string, params?: unknown): Promise<T>;
  subscribe(since: number, onEvent: (e: ApiEvent) => void): () => void;
  close(): void;
}

export interface ApiEvent {
  seq: number;
  at: number;
  type:
    | "desktop.update" | "plugin" | "pause" | "planner" | "executor" | "account" | "host" | "repo" | "counts"
    | "attention" | "activity" | "job" | "notify" | "message" | "liveness" | "machine" | "run" | "decision"
    | "question" | "budget" | "task" | "mode" | "alert" | "config" | "reset" | "assistant" | "discovery.found"
    | "control" | "terminal" | "canvas_project" | "canvas_board" | "canvas_comment" | "canvas_attachment" | "canvas_finding";
  data: unknown;
}

export type ApiEventV2 = Omit<ApiEvent, "type"> & {
  type: Exclude<ApiEvent["type"], "planner" | "desktop.update" | "assistant" | "machine" | "message" | "discovery.found" | "run" | "decision" | "question" | "control" | "terminal" | "canvas_project" | "canvas_board" | "canvas_comment" | "canvas_attachment" | "canvas_finding">;
};

export type ApiEventV3 = Omit<ApiEvent, "type"> & { type: Exclude<ApiEvent["type"], "budget" | "alert"> };