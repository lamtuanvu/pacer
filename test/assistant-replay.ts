import { EventEmitter } from "node:events";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { PassThrough } from "node:stream";
import type { ChildProcessWithoutNullStreams } from "node:child_process";

/** A CLI transcript recorded in a sandbox and scrubbed (test/fixtures/assistant-context/). */
export const recorded = (name: "claude-code" | "claude-code-partial" | "codex") =>
  JSON.parse(readFileSync(join(import.meta.dir, "fixtures", "assistant-context", `${name}.json`), "utf8"));

/** How the replayed CLI answers `get_context_usage`: as recorded, with an error, with other values, or not at all. */
export type ContextAnswer = "recorded" | "error" | "silent" | "exit" | { override: Record<string, unknown> };

/** A child that replays the recorded Claude Code control transcript, answering each request the way the CLI did. */
export function replayClaude(o: {
  context?: ContextAnswer; models?: unknown; requests?: string[];
  /** Frames (or raw lines) the CLI sends between its result and the answer to `get_context_usage`. */
  late?: unknown[];
  /** Report a connected pacer server with this one tool, as a turn with live tools does. */
  tool?: string;
  /** Every `control_response` the host wrote. */
  replies?: any[];
  onContextRequest?: () => void;
  /** Replay the turn recorded with `--include-partial-messages` (token-level `stream_event` deltas) instead. */
  partial?: boolean;
  /** Frames the CLI sends for the turn in place of a recording (after the recorded init). */
  turn?: unknown[];
} = {}) {
  const base = recorded("claude-code");
  const fx = { ...base, ...(o.partial ? { turn: recorded("claude-code-partial").turn } : o.turn ? { turn: [base.turn[0], ...o.turn] } : {}) };
  const pacer = o.tool ? { tools: [o.tool], mcp_servers: [{ name: "pacer", status: "connected" }] } : {};
  const stdin = new PassThrough(), stdout = new PassThrough(), stderr = new PassThrough();
  const child = new EventEmitter() as unknown as ChildProcessWithoutNullStreams & EventEmitter;
  Object.assign(child, { stdin, stdout, stderr, pid: 4242, kill: () => { (child as EventEmitter).emit("close", 0); return true; } });
  const reply = (request_id: string, response: unknown) => stdout.write(`${JSON.stringify({ type: "control_response", response: { subtype: "success", request_id, response } })}\n`);
  let buf = "";
  stdin.on("data", (chunk: Buffer) => {
    buf += chunk.toString("utf8");
    for (let i = buf.indexOf("\n"); i >= 0; i = buf.indexOf("\n")) {
      const line = buf.slice(0, i); buf = buf.slice(i + 1);
      const msg = JSON.parse(line) as { type: string; request_id?: string; request?: { subtype: string } };
      if (msg.type === "user") { for (const frame of fx.turn) stdout.write(`${JSON.stringify(frame.subtype === "init" ? { ...frame, ...pacer } : frame)}\n`); continue; }
      if (msg.type === "control_response") o.replies?.push((msg as any).response);
      if (msg.type !== "control_request") continue;
      const subtype = msg.request!.subtype, id = msg.request_id!;
      o.requests?.push(subtype);
      if (subtype === "initialize") reply(id, { ...fx.initialize, ...(o.models !== undefined ? { models: o.models } : {}) });
      else if (subtype === "mcp_status") reply(id, { mcpServers: [{ name: "pacer", status: "connected" }], tools: [o.tool] });
      else if (subtype === "get_context_usage") {
        for (const frame of o.late ?? []) stdout.write(`${typeof frame === "string" ? frame : JSON.stringify(frame)}\n`);
        o.onContextRequest?.();
        const c = o.context ?? "recorded";
        if (c === "silent") continue;
        if (c === "exit") { (child as EventEmitter).emit("close", 1); continue; }
        if (c === "error") stdout.write(`${JSON.stringify({ type: "control_response", response: { subtype: "error", request_id: id, error: "not available" } })}\n`);
        else reply(id, c === "recorded" ? fx.context : { ...fx.context, ...c.override });
      }
    }
  });
  return { child, stdin, stdout };
}

/** A child that answers like `codex app-server` for one turn and then for `model/list`, with what it may do in between. */
export function replayCodex(o: { late?: unknown[]; models?: "recorded" | "silent" | "exit"; requests?: string[]; replies?: any[]; onModelsRequest?: () => void } = {}) {
  const fx = recorded("codex");
  const stdin = new PassThrough(), stdout = new PassThrough(), stderr = new PassThrough();
  const child = new EventEmitter() as unknown as ChildProcessWithoutNullStreams & EventEmitter;
  Object.assign(child, { stdin, stdout, stderr, pid: 4243, kill: () => { (child as EventEmitter).emit("close", 0); return true; } });
  const send = (frame: unknown) => stdout.write(`${typeof frame === "string" ? frame : JSON.stringify(frame)}\n`);
  const thread = { thread: { id: "th_1" }, approvalPolicy: "on-request", sandbox: { type: "readOnly" } };
  let buf = "";
  stdin.on("data", (chunk: Buffer) => {
    buf += chunk.toString("utf8");
    for (let i = buf.indexOf("\n"); i >= 0; i = buf.indexOf("\n")) {
      const line = buf.slice(0, i); buf = buf.slice(i + 1);
      const msg = JSON.parse(line) as { id?: unknown; method?: string };
      if (!msg.method) { o.replies?.push(msg); continue; }
      o.requests?.push(msg.method);
      const reply = (result: unknown) => send({ id: msg.id, result });
      if (msg.method === "initialize") reply({});
      else if (msg.method === "config/read") reply({ config: { mcp_servers: {} }, origins: {} });
      else if (msg.method === "thread/start") reply(thread);
      else if (msg.method === "mcpServerStatus/list") reply({ data: [{ name: "pacer", runtimeStatus: "connected", tools: { snapshot: {} } }] });
      else if (msg.method === "turn/start") {
        reply({ turn: { id: "turn_1" } });
        send({ method: "item/agentMessage/delta", params: { delta: "the answer" } });
        send({ method: "turn/completed", params: { turn: { id: "turn_1", status: "completed", tokenUsage: { inputTokens: 10, outputTokens: 2 } } } });
      } else if (msg.method === "model/list") {
        for (const frame of o.late ?? []) send(frame);
        o.onModelsRequest?.();
        if (o.models === "exit") (child as EventEmitter).emit("close", 1);
        else if (o.models !== "silent") reply(fx.modelList);
      }
    }
  });
  return { child, stdin, stdout };
}
