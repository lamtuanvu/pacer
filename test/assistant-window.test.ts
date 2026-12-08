/**
 * What happens between an agent CLI's final result and the end of its process, while the host asks for a context
 * figure (Claude) or a model list (Codex). The outcome is frozen at the result: nothing later may change it.
 */
import { afterEach, describe, expect, test } from "bun:test";
import { chmodSync, copyFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { runClaudeControlTurn, type ClaudeControlPlan } from "../src/assistant/claude-control-turn";
import { runCodexTurn, type CodexPlan } from "../src/assistant/codex-turn";
import { createCallAuthority, type CallAuthority } from "../src/plugins/authority";
import { answerSpawn, CODEX_LIVE_ARGV, prepareSpawnAuthority, endRunText } from "../src/plugins/capability-spawn";
import { setAssistantDeltaSink } from "../src/assistant/delta";
import { replayClaude, replayCodex } from "./assistant-replay";
import { fakeCtx } from "./helpers";

const TOOL = "mcp__pacer__snapshot";
const claudePlan = (over: Partial<ClaudeControlPlan> = {}): ClaudeControlPlan => ({ v: 1, prompt: "q", allowedTools: [], tools: false, permissionMode: "dontAsk", cwd: "/tmp/ask", expectVersion: "2.1.332", ...over });
const ANSWER = "Hello there, nice meeting you!";

describe("a finished Claude turn", () => {
  const lates: [string, unknown][] = [
    ["a line that is not JSON", "not-json"],
    ["a line that is not an object", "null"],
    ["a hook event", { type: "system", subtype: "hook_started", hook_event_name: "Stop" }],
    ["more assistant text", { type: "assistant", message: { content: [{ type: "text", text: " AND MORE" }, { type: "tool_use", id: "x", name: "Bash" }] } }],
    ["a second, failing result", { type: "result", is_error: true, result: "boom", usage: { input_tokens: 999, output_tokens: 999 } }],
    ["a bad init", { type: "system", subtype: "init", tools: ["Bash"], mcp_servers: [], plugins: [], slash_commands: [], session_id: "other" }],
    ["a tool error", { type: "user", message: { content: [{ type: "tool_result", tool_use_id: "x", is_error: true }] } }],
    ["an unmatched response", { type: "control_response", response: { subtype: "error", request_id: "nope", error: "x" } }],
  ];
  const drive = async (o: Parameters<typeof replayClaude>[0], plan = claudePlan()) => {
    const deltas: string[] = [], figures: number[][] = [];
    const { child } = replayClaude(o);
    const result = await runClaudeControlTurn(child, plan, { onDelta: t => deltas.push(t), onContext: (u, m) => figures.push([u, m]) });
    return { result, deltas, figures };
  };
  test.each(lates)("is not changed by %s in the window", async (_name, frame) => {
    const clean = await drive({});
    const late = await drive({ late: [frame] });
    expect(late).toEqual(clean);
    expect(late.result.text).toBe(ANSWER);
    expect(late.figures).toEqual([[568, 1_000_000]]);
  });

  test("denies every tool and permission request in the window, even the pacer tool it would have allowed before", async () => {
    const replies: any[] = [];
    const ask = (id: string, request: unknown) => ({ type: "control_request", request_id: id, request });
    const late = [
      ask("pacer", { subtype: "can_use_tool", tool_name: TOOL, tool_use_id: "tu1", input: {} }),
      ask("bash", { subtype: "can_use_tool", tool_name: "Bash", tool_use_id: "tu2", input: {} }),
      ask("hook", { subtype: "hook_callback" }),
    ];
    const plan = claudePlan({ tools: true, allowedTools: [TOOL] });
    const clean = await drive({ tool: TOOL }, plan);
    expect(clean.result.error).toBeUndefined();
    expect(clean.result).toMatchObject({ toolsHealthy: true, text: ANSWER });
    const { result } = await drive({ tool: TOOL, late, replies }, plan);
    expect(replies.map(r => [r.request_id, r.response.behavior])).toEqual([["pacer", "deny"], ["bash", "deny"], ["hook", "deny"]]);
    expect(replies[0].response.toolUseID).toBe("tu1");
    expect(result).toEqual(clean.result);
  });

  test.each(["exit", "abort"] as const)("keeps its answer on %s in the window, without waiting it out", async how => {
    const ac = new AbortController(), started = Date.now();
    const { child } = replayClaude({ context: how === "exit" ? "exit" : "silent", onContextRequest: () => { if (how === "abort") ac.abort(); } });
    const result = await runClaudeControlTurn(child, claudePlan(), { signal: ac.signal, contextTimeoutMs: 4000, onContext: () => {} });
    expect(result.error).toBeUndefined();
    expect(result.text).toBe(ANSWER);
    expect(Date.now() - started).toBeLessThan(3000);
  });

  test("a tool request right after a stop in the window does not throw out of the reader", async () => {
    const ac = new AbortController();
    const replay = replayClaude({ context: "silent", onContextRequest: () => {
      ac.abort();
      replay.stdout.write(`${JSON.stringify({ type: "control_request", request_id: "r", request: { subtype: "can_use_tool", tool_name: TOOL, input: {} } })}\n`);
    } });
    const result = await runClaudeControlTurn(replay.child, claudePlan(), { signal: ac.signal, onContext: () => {} });
    expect(result.text).toBe(ANSWER);
    await Bun.sleep(20);
  });

  test("says once, at the result, that it is settled; with no time left it asks nothing more", async () => {
    const requests: string[] = [], settled: boolean[] = [];
    const { child } = replayClaude({ requests });
    const result = await runClaudeControlTurn(child, claudePlan(), { onContext: () => {}, onSettled: answered => { settled.push(answered); return 0; } });
    expect(result.text).toBe(ANSWER);
    expect(settled).toEqual([true]);
    expect(requests).toEqual(["initialize"]);
  });
});

describe("a finished Codex turn", () => {
  const plan: CodexPlan = { v: 1, prompt: "q", system: "s", mcpName: "pacer", mcpCommand: "pacer", mcpArgs: ["mcp"], mcpEnvKeys: [], tools: true };
  const drive = async (o: Parameters<typeof replayCodex>[0], hooks: Parameters<typeof runCodexTurn>[3] = {}) => {
    const deltas: string[] = [];
    const { child } = replayCodex(o);
    const result = await runCodexTurn(child, plan, { PWD: "/tmp" }, { wantModels: true, onDelta: t => deltas.push(t), ...hooks });
    return { result, deltas };
  };
  test("is not changed by late frames, and declines every late request", async () => {
    const replies: any[] = [];
    const clean = await drive({});
    expect(clean.result.text).toBe("the answer");
    expect(clean.result.models!.length).toBeGreaterThan(0);
    const late = [
      "not-json", "null",
      { method: "item/agentMessage/delta", params: { delta: " AND MORE" } },
      { method: "item/completed", params: { item: { type: "commandExecution", status: "completed" } } },
      { method: "turn/completed", params: { turn: { id: "turn_1", status: "failed", tokenUsage: { inputTokens: 999, outputTokens: 999 } } } },
      { id: "shell", method: "item/commandExecution/requestApproval", params: {} },
      { id: "file", method: "item/fileChange/requestApproval", params: {} },
      { id: "pacer", method: "mcpServer/elicitation/request", params: { serverName: "pacer", mode: "form", requestedSchema: { type: "object", properties: {} }, _meta: { codex_approval_kind: "mcp_tool_call" } } },
    ];
    expect(await drive({ late, replies })).toEqual(clean);
    expect(replies.map(r => [r.id, r.result.decision ?? r.result.action])).toEqual([["shell", "decline"], ["file", "decline"], ["pacer", "decline"]]);
  });

  test.each(["exit", "abort"] as const)("keeps its answer on %s in the window, without waiting it out", async how => {
    const ac = new AbortController(), started = Date.now();
    const { result } = await drive({ models: how === "exit" ? "exit" : "silent", onModelsRequest: () => { if (how === "abort") ac.abort(); } }, { signal: ac.signal, modelsTimeoutMs: 4000 });
    expect(result.error).toBeUndefined();
    expect(result.text).toBe("the answer");
    expect(Date.now() - started).toBeLessThan(3000);
  });

  test("asks for models only when told to and only with time left", async () => {
    for (const hooks of [{ wantModels: false }, { onSettled: () => 0 }]) {
      const requests: string[] = [];
      expect((await drive({ requests }, hooks)).result.text).toBe("the answer");
      expect(requests).not.toContain("model/list");
    }
  });
});

describe("a turn that finishes just before its command's time limit", () => {
  const owners: CallAuthority[] = [];
  afterEach(async () => { await Promise.all(owners.splice(0).map(o => o.revoke())); });
  const TIMEOUT = 6000;

  async function spawned(cli: "claude" | "codex") {
    const ctx = fakeCtx(), cwd = join(ctx.home, "work"), bin = join(ctx.home, cli);
    mkdirSync(cwd);
    if (cli === "claude") copyFileSync(join(import.meta.dir, "fixtures/assistant-executor/claude"), bin);
    else writeFileSync(bin, `#!${process.execPath}\nawait import(${JSON.stringify(join(import.meta.dir, "fixtures/codex-app-server.mjs"))});\n`);
    chmodSync(bin, 0o755);
    writeFileSync(join(ctx.home, "mode"), cli === "claude" ? "window-silent" : "silent-models");
    ctx.which = name => name === cli ? bin : null;
    const argv = cli === "codex" ? [...CODEX_LIVE_ARGV] : [
      "claude", "-p", "--input-format=stream-json", "--output-format=stream-json", "--verbose", "--include-hook-events", "--tools=", "--disallowedTools=Bash",
      "--strict-mcp-config", '--mcp-config={"mcpServers":{}}', "--setting-sources=", '--settings={"disableAllHooks":true}', "--disable-slash-commands",
      "--permission-mode=dontAsk", "--permission-prompts=host", "--permission-prompt-tool=stdio", "--system-prompt-file=/tmp/system.txt",
    ];
    const plan = cli === "claude" ? claudePlan({ cwd, expectVersion: undefined })
      : { v: 1, prompt: "q", system: "s", mcpName: "pacer", mcpCommand: "pacer", mcpArgs: [], mcpEnvKeys: [], tools: false, listModels: true };
    const env = { PATH: process.env.PATH!, PWD: cwd, FAKE_DIR: ctx.home, FAKE_LOG: join(ctx.home, "calls.jsonl"), FAKE_ANSWER_AT: String(Date.now() + TIMEOUT - 1000) };
    const stdin = JSON.stringify(plan), command = { argv, timeoutMs: TIMEOUT, cwd, env, stdin, mode: cli === "claude" ? "claude-control" as const : "codex-ask" as const };
    const authority = createCallAuthority(ctx, { reads: [], commands: [command], stores: [] }, { deadlineMs: Date.now() + 30_000, grants: ["process.spawn"] });
    owners.push(authority); prepareSpawnAuthority(authority);
    const started = Date.now();
    const out = await answerSpawn(authority, [cli], { argv, timeoutMs: TIMEOUT, cwd, env, stdin }) as { timedOut: boolean; code: number; stdout: string };
    return { out, ms: Date.now() - started, home: ctx.home };
  }
  test.each(["claude", "codex"] as const)("%s: is an answer, never a timeout", async cli => {
    const { out, ms, home } = await spawned(cli);
    expect(out.timedOut).toBe(false);
    expect(out.code).not.toBe(124);
    expect(JSON.parse(out.stdout).text).toContain("answer to: q");
    expect(JSON.parse(out.stdout).error).toBeUndefined();
    expect(ms).toBeLessThan(TIMEOUT + 2000);
    if (existsSync(join(home, "in-window"))) expect(() => process.kill(Number(readFileSync(join(home, "in-window"), "utf8")), 0)).toThrow();
  }, 30_000);
});

describe("a run that ends without an answer", () => {
  // The process's own delta sink, as this file found it: a stub put in for one test must not outlive it.
  const atLoad = setAssistantDeltaSink(null);
  setAssistantDeltaSink(atLoad);

  test("tells the turn to drop the text it streamed, so a retried run does not follow a fragment", () => {
    const seen: [string, string][] = [];
    const previous = setAssistantDeltaSink((turnId, kind) => seen.push([turnId, kind]));
    try {
      endRunText("turn-1", { error: "resume failed", text: "" });
      endRunText("turn-1", undefined);
      endRunText("turn-1", { error: null, text: "An answer." });
      // A run that answers with an error beside it (Claude Code's digest-only turn) keeps what it streamed.
      endRunText("turn-1", { error: "pacer MCP tools were not confirmed via mcp_status; answering from the digest only", text: "An answer." });
      endRunText(undefined, { error: "x", text: "" });
      expect(seen).toEqual([["turn-1", "reset"], ["turn-1", "reset"]]);
    } finally { setAssistantDeltaSink(previous); }
  });

  test("leaves the process's delta sink as it found it", () => {
    expect(setAssistantDeltaSink(atLoad)).toBe(atLoad);
  });
});
