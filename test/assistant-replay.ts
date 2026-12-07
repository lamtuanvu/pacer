import { EventEmitter } from "node:events";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { PassThrough } from "node:stream";
import type { ChildProcessWithoutNullStreams } from "node:child_process";

/** A CLI transcript recorded in a sandbox and scrubbed (test/fixtures/assistant-context/). */
export const recorded = (name: "claude-code" | "codex") =>
  JSON.parse(readFileSync(join(import.meta.dir, "fixtures", "assistant-context", `${name}.json`), "utf8"));

/** How the replayed CLI answers `get_context_usage`: as recorded, with an error, with other values, or not at all. */
export type ContextAnswer = "recorded" | "error" | "silent" | { override: Record<string, unknown> };

/** A child that replays the recorded Claude Code control transcript, answering each request the way the CLI did. */
export function replayClaude(o: { context?: ContextAnswer; models?: unknown; requests?: string[] } = {}) {
  const fx = recorded("claude-code");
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
      if (msg.type === "user") { for (const frame of fx.turn) stdout.write(`${JSON.stringify(frame)}\n`); continue; }
      if (msg.type !== "control_request") continue;
      const subtype = msg.request!.subtype, id = msg.request_id!;
      o.requests?.push(subtype);
      if (subtype === "initialize") reply(id, { ...fx.initialize, ...(o.models !== undefined ? { models: o.models } : {}) });
      else if (subtype === "get_context_usage") {
        const c = o.context ?? "recorded";
        if (c === "silent") continue;
        if (c === "error") stdout.write(`${JSON.stringify({ type: "control_response", response: { subtype: "error", request_id: id, error: "not available" } })}\n`);
        else reply(id, c === "recorded" ? fx.context : { ...fx.context, ...c.override });
      }
    }
  });
  return { child, stdin, stdout };
}
