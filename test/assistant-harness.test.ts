import { describe, expect, test } from "bun:test";
import { EventEmitter } from "node:events";
import { PassThrough } from "node:stream";
import type { ChildProcessWithoutNullStreams } from "node:child_process";
import { spawn } from "node:child_process";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { harnessFor, type HarnessCli, type HarnessEvents } from "../src/assistant/harness";
import { replayClaude } from "./assistant-replay";

const events = (): HarnessEvents & { text_: string[] } => {
  const text_: string[] = [];
  return { text_, text: d => { text_.push(d); }, note: () => {}, context: () => {}, settled: () => Infinity };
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
    expect(harnessFor("claude-code").capabilities({ liveToolsProved: true })).toEqual({ liveTools: true, resume: true, contextUsage: true, models: "reported" });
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
    expect(Object.keys(r).sort()).toEqual(["error", "models", "session", "text", "tools", "toolsHealthy", "usage"]);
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

/**
 * Capabilities are evidence, not intent: a harness declares `contextUsage` only when running it against its
 * recorded CLI output calls `events.context`, and `models: "reported"` only when that run returns models.
 */
describe("declared capabilities are backed by recorded fixtures", () => {
  const clis = ["claude-code", "codex", "opencode"] as const;
  const codexPlan = { v: 1 as const, prompt: "q", system: "s", mcpName: "pacer", mcpCommand: "pacer", mcpArgs: ["mcp"], mcpEnvKeys: [], tools: false, listModels: true };
  const claudePlan = { v: 1 as const, prompt: "q", allowedTools: [], tools: false, permissionMode: "dontAsk", cwd: "/tmp/ask", expectVersion: "2.1.332" };

  /** Run the harness for `cli` against its recorded output (Claude Code, Codex's model list) or its protocol stand-in (OpenCode). */
  async function runRecorded(cli: Exclude<HarnessCli, "pacer">, codexMode = "deny") {
    const figures: [number, number][] = [];
    const ev: HarnessEvents = { text: () => {}, note: () => {}, context: (used, max) => { figures.push([used, max]); }, settled: () => Infinity };
    const ac = new AbortController();
    if (cli === "claude-code") {
      const { child } = replayClaude();
      return { figures, result: await harnessFor(cli).run(claudePlan, child, ev, ac.signal, {}) };
    }
    const dir = mkdtempSync(join(tmpdir(), `pacer-harness-${cli}-`));
    writeFileSync(join(dir, "mode"), codexMode);
    const child = spawn(process.execPath, [join(import.meta.dir, "fixtures", cli === "codex" ? "codex-app-server.mjs" : "opencode-acp.mjs")], { env: { ...process.env, FAKE_DIR: dir, FAKE_LOG: join(dir, "calls.jsonl") }, stdio: ["pipe", "pipe", "pipe"], cwd: dir });
    try {
      const result = cli === "codex"
        ? await harnessFor(cli).run(codexPlan, child, ev, ac.signal, { PWD: dir })
        : await harnessFor(cli).run({ v: 1, prompt: "q", mcpName: "pacer", mcpCommand: "pacer", mcpArgs: ["mcp"], mcpEnvKeys: [], tools: false }, child, ev, ac.signal, { PWD: dir });
      return { figures, result };
    } finally { child.kill("SIGTERM"); }
  }

  test("pacer: runs in the native plugin, so it declares nothing a CLI would report", () => {
    expect(harnessFor("pacer").capabilities({ liveToolsProved: true })).toMatchObject({ contextUsage: false, models: "configured" });
  });

  for (const cli of clis) {
    test(`${cli}: contextUsage and models match what its recording shows`, async () => {
      const caps = harnessFor(cli).capabilities({ liveToolsProved: true });
      const run = await runRecorded(cli);
      // The run really answered; a harness that did nothing would prove nothing.
      expect(run.result.error).toBeNull();
      expect(run.result.text).not.toBe("");
      expect(run.figures.length).toBe(caps.contextUsage ? 1 : 0);
      if (caps.models === "reported") expect(run.result.models?.length).toBeGreaterThan(0);
      else expect(run.result.models).toBeNull();
    }, 30_000);
  }

  test("Codex reports its model list and no context figure (no turn was recorded)", async () => {
    const run = await runRecorded("codex");
    expect(run!.figures).toEqual([]);
    expect(run!.result.models).toContainEqual({ id: "gpt-6.2-sol", name: "GPT-6.2-Sol" });
    expect(harnessFor("codex").capabilities({ liveToolsProved: true }).contextUsage).toBe(false);
  }, 30_000);

  test("a refused or hostile Codex model list never fails the turn or reaches the app unclean", async () => {
    const refused = await runRecorded("codex", "no-models");
    expect(refused!.result.error).toBeNull();
    expect(refused!.result.text).not.toBe("");
    expect(refused!.result.models).toBeNull();
    const hostile = await runRecorded("codex", "hostile-models");
    expect(hostile!.result.models!.map(m => m.id)).toEqual(["ok", "gpt-6.2-sol"]);
    expect(hostile!.result.models![0]!.name).toHaveLength(80);
    expect(hostile!.result.models![0]!.name).not.toContain("\n");
  }, 30_000);
});
