export { httpStatus, toApiError, rpcError, type ApiErrorCode, type ApiErrorBody } from "./errors";
import pkg from "../../package.json";
import { opNames } from "./ops";
import { coreBuildDescriptor } from "../update/desktop/build-identity";
import { V2_REMOVAL_RELEASE } from "./deprecation";

export const PROTOCOL_VERSION = "3.0.0";

export const PREVIOUS = "2.8.0";
export function helloBody() {
  return { coreBuild: coreBuildDescriptor(), protocol: PROTOCOL_VERSION, previous: PREVIOUS, previousRemovedIn: V2_REMOVAL_RELEASE, pacer: pkg.version, ops: opNames(), events: ["desktop.update", "plugin", "pause", "task", "mode", "config", "reset", "planner", "executor", "account", "host", "repo", "counts", "attention", "activity", "job", "notify", "message", "liveness", "machine", "run", "decision", "question", "assistant", "discovery.found", "control", "terminal", "canvas_project", "canvas_board", "canvas_comment", "canvas_attachment"] };
}

export interface ApiEvent { seq: number; at: number; type: "desktop.update" | "plugin" | "pause" | "planner" | "executor" | "account" | "host" | "repo" | "counts" | "attention" | "activity" | "job" | "notify" | "message" | "liveness" | "machine" | "run" | "decision" | "question" | "budget" | "task" | "mode" | "alert" | "config" | "reset" | "assistant" | "discovery.found" | "control" | "terminal" | "canvas_project" | "canvas_board" | "canvas_comment" | "canvas_attachment"; data: unknown }

export type ApiEventV2 = Omit<ApiEvent, "type"> & { type: Exclude<ApiEvent["type"], "planner" | "desktop.update" | "assistant" | "machine" | "message" | "discovery.found" | "run" | "decision" | "question" | "control" | "terminal" | "canvas_project" | "canvas_board" | "canvas_comment" | "canvas_attachment"> };
export type ApiEventV3 = Omit<ApiEvent, "type"> & { type: Exclude<ApiEvent["type"], "budget" | "alert"> };
