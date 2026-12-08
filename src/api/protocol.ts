export { httpStatus, toApiError, rpcError, type ApiErrorCode, type ApiErrorBody } from "./errors";
import pkg from "../../package.json";
import { opNames } from "./ops";
import { PROTOCOL_VERSION, PREVIOUS } from "@pacer/protocol-schema/client/protocol";
import { coreBuildDescriptor } from "../update/desktop/build-identity";

export { PROTOCOL_VERSION, PREVIOUS } from "@pacer/protocol-schema/client/protocol";
export function helloBody() {
  return { coreBuild: coreBuildDescriptor(), protocol: PROTOCOL_VERSION, previous: PREVIOUS, pacer: pkg.version, ops: opNames(), events: ["desktop.update", "plugin", "pause", "task", "mode", "config", "reset", "planner", "executor", "account", "host", "repo", "counts", "attention", "activity", "job", "notify", "message", "liveness", "machine", "run", "decision", "question", "assistant", "discovery.found", "control", "terminal", "canvas_project", "canvas_board", "canvas_comment", "canvas_attachment", "canvas_finding"] };
}

export interface ApiEvent { seq: number; at: number; type: "desktop.update" | "plugin" | "pause" | "planner" | "executor" | "account" | "host" | "repo" | "counts" | "attention" | "activity" | "job" | "notify" | "message" | "liveness" | "machine" | "run" | "decision" | "question" | "budget" | "task" | "mode" | "alert" | "config" | "reset" | "assistant" | "discovery.found" | "control" | "terminal" | "canvas_project" | "canvas_board" | "canvas_comment" | "canvas_attachment" | "canvas_finding"; data: unknown }

export type ApiEventV2 = Omit<ApiEvent, "type"> & { type: Exclude<ApiEvent["type"], "planner" | "desktop.update" | "assistant" | "machine" | "message" | "discovery.found" | "run" | "decision" | "question" | "control" | "terminal" | "canvas_project" | "canvas_board" | "canvas_comment" | "canvas_attachment" | "canvas_finding"> };
export type ApiEventV3 = Omit<ApiEvent, "type"> & { type: Exclude<ApiEvent["type"], "budget" | "alert"> };
