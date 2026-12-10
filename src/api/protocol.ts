export { httpStatus, toApiError, rpcError, type ApiErrorCode, type ApiErrorBody } from "./errors";
import pkg from "../../package.json";
import { opNames } from "./ops";
import { coreBuildDescriptor } from "../update/desktop/build-identity";

export { PROTOCOL_VERSION } from "@pacer/protocol-schema/client/protocol";
import { PROTOCOL_VERSION } from "@pacer/protocol-schema/client/protocol";

/** Protocol 2 was removed (S8.2). These messages name v3 so a client written for the old default learns what to send. */
export const REMOVED_PROTOCOL_2 = 'protocol 2 (v2) was removed; use protocol 3 (v3): send hello with {"protocol":3}';
export const NEEDS_PROTOCOL_3 = "protocol must be 3 (v3)";
export const NEEDS_HELLO = "send hello with protocol 3 (v3) first; protocol 2 (v2) was removed";

export function helloBody() {
  return { coreBuild: coreBuildDescriptor(), protocol: PROTOCOL_VERSION, pacer: pkg.version, ops: opNames(), events: ["desktop.update", "plugin", "pause", "task", "mode", "config", "reset", "planner", "executor", "account", "host", "repo", "counts", "attention", "activity", "job", "notify", "message", "liveness", "machine", "run", "decision", "question", "assistant", "discovery.found", "control", "terminal", "canvas_project", "canvas_board", "canvas_comment", "canvas_attachment", "canvas_finding"] };
}

export type { ApiEvent, ApiEventV2, ApiEventV3 } from "@pacer/view-model/wire/api";
