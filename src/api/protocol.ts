export { httpStatus, toApiError, rpcError, type ApiErrorCode, type ApiErrorBody } from "./errors";
import pkg from "../../package.json";
import { opNames } from "./ops";
import { PROTOCOL_VERSION, PREVIOUS } from "@pacer/protocol-schema/client/protocol";
import { coreBuildDescriptor } from "../update/desktop/build-identity";
import { V2_REMOVAL_RELEASE } from "./deprecation";

export { PROTOCOL_VERSION, PREVIOUS } from "@pacer/protocol-schema/client/protocol";
export function helloBody() {
  return { coreBuild: coreBuildDescriptor(), protocol: PROTOCOL_VERSION, previous: PREVIOUS, previousRemovedIn: V2_REMOVAL_RELEASE, pacer: pkg.version, ops: opNames(), events: ["desktop.update", "plugin", "pause", "task", "mode", "config", "reset", "planner", "executor", "account", "host", "repo", "counts", "attention", "activity", "job", "notify", "message", "liveness", "machine", "run", "decision", "question", "assistant", "discovery.found", "control", "terminal", "canvas_project", "canvas_board", "canvas_comment", "canvas_attachment", "canvas_finding"] };
}

export type { ApiEvent, ApiEventV2, ApiEventV3 } from "@pacer/view-model/wire/api";
