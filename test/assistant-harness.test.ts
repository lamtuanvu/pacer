import { describe, expect, test } from "bun:test";
import { EventEmitter } from "node:events";
import { PassThrough } from "node:stream";
import type { ChildProcessWithoutNullStreams } from "node:child_process";
import { harnessFor, type HarnessEvents } from "../src/assistant/harness";

const events = (): HarnessEvents & { text_: string[] } => {
  const text_: string[] = [];
  return { text_, text: d => { text_.push(d); }, note: () => {}, context: () => {} };
};

describe("harnessFor", () => {
  test("returns one harness per id", () => {
    expect(harnessFor("pacer").id).toBe("pacer");
    expect(harnessFor("claude-code").id).toBe("claude");
    expect(harnessFor("codex").id).toBe("codex");
    expect(harnessFor("opencode").id).toBe("acp");
  });

  test("declares capabilities", () => {
    expect(harnessFor("pacer").capabilities({ liveToolsProved: false })).toEqual({ liveTools: false, resume: false, contextUsage: false, models: "configured" });
    expect(harnessFor("pacer").capabilities({ liveToolsProved: true }).liveTools).toBe(true);
    expect(harnessFor("claude-code").capabilities({ liveToolsProved: true })).toEqual({ liveTools: true, resume: true, contextUsage: false, models: "reported" });
    expect(harnessFor("claude-code").capabilities({ liveToolsProved: false }).liveTools).toBe(false);
    expect(harnessFor("codex").capabilities({ liveToolsProved: true })).toEqual({ liveTools: true, resume: true, contextUsage: false, models: "reported" });
    expect(harnessFor("opencode").capabilities({ liveToolsProved: true })).toEqual({ liveTools: true, resume: true, contextUsage: false, models: "none" });
    expect(harnessFor("opencode").capabilities({ liveToolsProved: false }).liveTools).toBe(false);
  });

  test("parsePlan accepts its own plan and rejects the others", () => {
    const mcp = { mcpName: "pacer", mcpCommand: "pacer", mcpArgs: ["mcp"], mcpEnvKeys: [], tools: true };
    const plans = {
      "claude-code": JSON.stringify({ v: 1, prompt: "q", allowedTools: ["mcp__pacer__snapshot"], tools: true, permissionMode: "dontAsk", cwd: "/" }),
      codex: JSON.stringify({ v: 1, prompt: "q", system: "s", ...mcp }),
      opencode: JSON.stringify({ v: 1, prompt: "q", ...mcp }),
    } as const;
    for (const own of Object.keys(plans) as (keyof typeof plans)[]) {
      expect(harnessFor(own).parsePlan(plans[own])).not.toBeNull();
      for (const other of Object.keys(plans) as (keyof typeof plans)[]) {
        // The ACP parser predates the others and accepts a Codex plan's superset of fields; it is not loosened here.
        if (other === own || (own === "opencode" && other === "codex")) continue;
        expect(harnessFor(own).parsePlan(plans[other])).toBeNull();
      }
    }
    expect(harnessFor("pacer").parsePlan(plans.codex)).toBeNull();
  });

  test("the pacer harness has no process to run", async () => {
    await expect(harnessFor("pacer").run({} as never, {} as ChildProcessWithoutNullStreams, events(), new AbortController().signal, {})).rejects.toThrow();
  });

  test("run maps a turn result to the harness result", async () => {
    const child = new EventEmitter() as unknown as ChildProcessWithoutNullStreams & EventEmitter;
    Object.assign(child, { stdin: new PassThrough(), stdout: new PassThrough(), stderr: new PassThrough(), kill: () => true, pid: 1 });
    const ac = new AbortController();
    const plan = { v: 1 as const, prompt: "hi", allowedTools: [], tools: false, permissionMode: "dontAsk", cwd: "/" };
    const run = harnessFor("claude-code").run(plan, child, events(), ac.signal, {});
    ac.abort();
    (child.stdout as unknown as PassThrough).end();
    child.emit("close", 0);
    const r = await run;
    expect(Object.keys(r).sort()).toEqual(["error", "session", "text", "tools", "toolsHealthy", "usage"]);
    expect(r.text).toBe("");
    expect(r.session).toBeNull();
    expect(r.toolsHealthy).toBe(false);
  });
});

describe("production runs turns through the harness", () => {
  test("only the harness files import the per-CLI turn runners", async () => {
    const { Glob } = await import("bun");
    const { readFileSync } = await import("node:fs");
    const own = new Set(["src/assistant/acp-turn.ts", "src/assistant/codex-turn.ts", "src/assistant/claude-control-turn.ts"]);
    const runner = /\b(runAcpTurn|runCodexTurn|runClaudeControlTurn|parseAcpPlan|parseCodexPlan|parseClaudeControlPlan)\b/;
    const offenders: string[] = [];
    for (const f of new Glob("src/**/*.{ts,tsx}").scanSync(".")) {
      if (own.has(f) || /\.test\.tsx?$/.test(f)) continue;
      if (runner.test(readFileSync(f, "utf8"))) offenders.push(f);
    }
    expect(offenders).toEqual([]);
    expect(readFileSync("src/plugins/capability-spawn.ts", "utf8")).toContain("preparedTurn(");
  });
});
