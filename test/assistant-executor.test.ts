import { describe, expect, test } from "bun:test";
import { chmodSync, copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, readdirSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { BUNDLED } from "../plugins/bundled";
import { parseClaudeRun, parseRun, reply as executorReply } from "../plugins/assistant-executor/index";
import { admit, ask, assistantGrantFor, assistantStatus, cancel, candidates, deleteConversations, pruneConversationDirs, saveSettings, selfTest, subscribeTurn } from "../src/assistant/service";
import { authorizeAssistantGrant } from "../src/dispatch/work";
import { assistantTurnById } from "../src/assistant/turn-tools";
import { summarise } from "../src/assistant/summarise";
import { judge } from "../src/assistant/selftest";
import {
  askArgvFingerprint, askConfig, askSystem, ASK_MCP_ENV_KEYS, CLAUDE_ALLOWED_PACER_TOOLS, CLAUDE_ASK_DISALLOWED, CLAUDE_ASK_SETTINGS,
  CLAUDE_EMPTY_MCP, CLAUDE_EXPECT_TOOLS_ENV, CLAUDE_EXPECT_VERSION_ENV, CLAUDE_GRANT_ENV,
  CLAUDE_PERMISSION_MODE, CLAUDE_SESSION_ID, claudeAskTurn, claudePacerToolNames, claudeResumeSession,
  claudeSessionIdFor, claudeVersionSemver, seededPrompt, STDIN_CAP,
} from "../src/assistant/ask-mode";
import { ACP_PLAN_VERSION, isPacerMcpPermission, mcpHealthEnv, mcpToolsListHealthy } from "../src/assistant/acp-turn";
import { CODEX_LIVE_ARGV } from "../src/plugins/capability-spawn";
import {
  assertCodexAskThreadGates, CODEX_ASK_FEATURES_OFF, CODEX_ASK_OVERRIDABLE_LAYERS,
  codexAskThreadConfig, codexMcpEnv, codexMcpHealthy, codexMcpServersOff, isCodexMcpToolApproval, parseCodexPlan,
} from "../src/assistant/codex-turn";
import { assistantDatabase, getTurn, readAccountModels, readBackendSession, readConversationContext, readSettings, readSummary, writeBackendSession, writeConversationContext, writeSettings } from "../src/assistant/store";
import type { AssistantScope } from "../src/assistant/types";
import type { Strategy } from "../src/config/strategy";
import type { Status } from "../src/engine/status";
import { assistantReplyParams } from "../src/plugins/protocol";
import { bundledPluginSpawn, pluginRegistry } from "../src/plugins/index";
import type { Ctx } from "../src/types";
import { fakeCtx } from "./helpers";

// The executor backend end to end: the real bundled assistant-executor plugin runs the host-issued
// ask-mode command through capability.process.spawn, against a fake `opencode` that records what it
// was given and answers in opencode's `--format json` event shape.

const scope: AssistantScope = { kind: "dispatch", days: 7 };
const strategy = () => ({
  planner: { agent: "claude-code", account: "claude" },
  accounts: { oc: { kind: "endpoint", source: "opencode", provider: "opencode-go", model: "opencode-go/glm-test" } },
  runners: {}, dispatch: { reservePct: 0 },
}) as unknown as Strategy;
const status = async () => ({ mode: "normal", planner: "claude-code", accounts: [] }) as unknown as Status;
const read = async (_c: Ctx, op: string) => op === "snapshot.get"
  ? { snapshot: { counts: { open: 3 }, attention: [], mode: "normal", pause: null, planner: "claude-code" } }
  : { mode: "normal", planner: "claude-code", paused: null, accounts: [] };

/** Fake `opencode`: version line, or ACP JSON-RPC via test/fixtures/opencode-acp.mjs. */
const FIXTURE = join(import.meta.dir, "fixtures", "opencode-acp.mjs");

function setup() {
  const dir = mkdtempSync(join(tmpdir(), "pacer-ask-")), bin = join(dir, "opencode");
  writeFileSync(bin, `#!${process.execPath}
const argv = process.argv.slice(2);
if (argv[0] === "--version") { console.log("2.2.3-fake"); process.exit(0); }
if (argv[0] !== "acp") { console.error("expected acp", argv); process.exit(2); }
process.env.FAKE_DIR = ${JSON.stringify(dir)};
process.env.FAKE_LOG = process.env.FAKE_LOG ?? ${JSON.stringify(join(dir, "calls.jsonl"))};
await import(${JSON.stringify(FIXTURE)});
`); chmodSync(bin, 0o755);
  const base = fakeCtx();
  const c = { ...base, env: { ...base.env, HOME: base.home, PATH: process.env.PATH ?? "/usr/bin:/bin" }, which: (name: string) => name === "opencode" ? bin : base.which(name) } as typeof base;
  pluginRegistry(c, { bundled: BUNDLED, spawnBundled: bundledPluginSpawn });
  writeSettings(c, { runner: null, account: "oc", backend: "executor", expect_rev: readSettings(c).rev });
  const deps = { strategy: () => strategy(), status, keys: async () => [], read, cards: { task: () => null } };
  const mode = (m: "deny" | "leak" | "silent" | "slow" | "leak-on-resume" | "no-tools") => writeFileSync(join(dir, "mode"), m);
  const calls = () => existsSync(join(dir, "calls.jsonl"))
    ? readFileSync(join(dir, "calls.jsonl"), "utf8").trim().split("\n").map(l => JSON.parse(l) as {
        argv?: string[]; cwd?: string; stdin?: string; env?: Record<string, string>;
        method?: string; prompt?: string; sessionId?: string; resumed?: boolean;
        mcpServers?: { name?: string; command?: string; args?: string[]; envKeys?: string[] }[];
        params?: { sessionId?: string; configId?: string; value?: string };
        id?: string; result?: { outcome?: { outcome?: string; optionId?: string } };
      })
    : [];
  return { ctx: c, deps, calls, mode, dir };
}

async function finished(c: Ctx, turnId: string) {
  for (let i = 0; i < 3000; i++) {
    const turn = getTurn(c, turnId);
    if (turn && turn.state !== "running") return turn;
    await Bun.sleep(5);
  }
  throw new Error("turn did not finish");
}
const req = () => `r-${crypto.randomUUID()}`;

describe("the executor backend in ask mode", () => {
  test("OpenCode: a resumed session's message carries this question's mentions as data; a fresh one does not repeat them", async () => {
    const { ctx, deps, calls: all } = setup();
    const withTask = { ...deps, read: async (c: Ctx, op: string) => op === "dispatch.tree" ? { id: "t-1", title: "ota: stale plan", state: "failed" } : read(c, op) };
    expect((await selfTest(ctx, "oc", withTask)).passed).toBe(true);
    const skip = all().length, prompts = () => all().slice(skip).filter(c => c.method === "session/prompt") as { prompt: string }[];
    const first = await ask(ctx, { text: "Hello", scope, mentions: [{ kind: "task", id: "t-1" }], requestId: req() }, withTask);
    expect((await finished(ctx, first.turnId)).state).toBe("done");
    expect(prompts()[0]!.prompt).not.toContain("<data mention");
    const second = await ask(ctx, { text: "And that one?", conversationId: first.conversationId, scope, mentions: [{ kind: "task", id: "t-1" }], requestId: req() }, withTask);
    expect((await finished(ctx, second.turnId)).state).toBe("done");
    const sent = prompts().at(-1)!.prompt;
    expect(sent).toContain('<data mention="task">');
    expect(sent).toContain("ota: stale plan");
    expect(sent.endsWith("And that one?")).toBe(true);
  }, 60_000);

  test("runs one restricted opencode turn, then resumes its session", async () => {
    const { ctx, deps, calls: all } = setup();
    expect(await selfTest(ctx, "oc", deps)).toMatchObject({ passed: true, version: "2.2.3-fake" });
    const skip = all().length, calls = () => all().slice(skip);
    const first = await ask(ctx, { text: "What needs me?", scope, requestId: req() }, deps);
    const one = await finished(ctx, first.turnId);
    expect(one.state).toBe("done");
    expect(one.answer).toBe("answer to: What needs me?");
    expect(one.usage).toMatchObject({ input: 120, output: 7, coverage: "measured" });
    const launches = calls().filter(c => Array.isArray(c.argv));
    const [call] = launches;
    // ACP transport: host-pinned `opencode acp`, plan on the pin (not written as child stdin bytes).
    expect(call!.argv).toEqual(["acp"]);
    expect(call!.cwd).toContain(join("runs", "assistant", "conversations", first.conversationId));
    expect(call!.env?.OPENCODE_CLIENT).toBe("acp");
    expect(call!.env?.OPENCODE_ENABLE_QUESTION_TOOL).toBe("false");
    expect(call!.env?.hasGrant).toBeTruthy();
    expect(call!.env?.hasConfig).toBeTruthy();
    // Model must be set via session/set_config_option (opencode 2.2.3); set_model is not implemented.
    const modelSets = calls().filter(c => c.method === "session/set_config_option");
    expect(modelSets.length).toBeGreaterThan(0);
    expect(modelSets[0]!.params).toMatchObject({ configId: "model", value: "opencode-go/glm-test" });
    expect(calls().some(c => c.method === "session/set_model" || c.method === "session/setConfigOption")).toBe(false);
    const session = readBackendSession(ctx, first.conversationId)!;
    expect(session).toMatchObject({ account: "oc", backend: "executor" });
    expect(session.handle).toMatch(/^ses_new_/);
    expect(assistantGrantFor(first.turnId)).toBeNull();
    expect(existsSync(join(ctx.pacerHome, "runs", "assistant", first.turnId))).toBe(false);

    const second = await ask(ctx, { text: "And now?", conversationId: first.conversationId, scope, requestId: req() }, deps);
    expect((await finished(ctx, second.turnId)).state).toBe("done");
    const resumed = calls().filter(c => Array.isArray(c.argv)).at(-1)!;
    expect(resumed.argv).toEqual(["acp"]);
    expect(resumed.cwd).toBe(call!.cwd);
    // Successful session/load still seeds the host transcript into the prompt (ACP load is hollow).
    const prompts = calls().filter(c => c.method === "session/prompt");
    const seeded = prompts.find(c => typeof c.prompt === "string" && c.prompt.includes("Earlier in this conversation:"));
    expect(seeded?.prompt).toContain("What needs me?");
    expect(seeded?.prompt).toContain("And now?");
  }, 60_000);

  test("when MCP tools are absent, digests only, drops MCP, and denies pacer permissions", async () => {
    const { ctx, deps, mode, calls: all } = setup();
    expect((await selfTest(ctx, "oc", deps)).passed).toBe(true);
    mode("no-tools");
    const skip = all().length, calls = () => all().slice(skip);
    const first = await ask(ctx, { text: "What needs me?", scope, requestId: req() }, deps);
    const turn = await finished(ctx, first.turnId);
    expect(turn.state).toBe("done");
    const prompts = calls().filter(c => c.method === "session/prompt");
    expect(prompts.some(c => String(c.prompt ?? "").includes("pacer MCP tools were not reported"))).toBe(true);
    // F3: unhealthy preflight opens a replacement session without mcpServers (no live grant).
    const news = calls().filter(c => c.method === "session/new");
    expect(news.length).toBeGreaterThanOrEqual(2);
    expect(news[0]!.mcpServers?.length).toBeGreaterThan(0);
    expect(news.at(-1)!.mcpServers).toEqual([]);
    expect(String(prompts[0]!.sessionId ?? "")).toMatch(/^ses_digest_/);
    const replies = calls().filter(c => c.method === "permission_reply");
    const pacer = replies.find(c => c.id === "perm_pacer") as { result?: { outcome?: { outcome?: string; optionId?: string } } } | undefined;
    expect(pacer?.result?.outcome?.outcome).toBe("selected");
    expect(pacer?.result?.outcome?.optionId).toBe("reject");
    const spoof = replies.find(c => c.id === "perm_spoof") as { result?: { outcome?: { outcome?: string; optionId?: string } } } | undefined;
    expect(spoof?.result?.outcome?.optionId).toBe("reject");
  }, 60_000);

  test("permission allow requires MCP-safe kind; title pacer_snapshot with kind execute is denied", async () => {
    const { ctx, deps, calls: all } = setup();
    expect((await selfTest(ctx, "oc", deps)).passed).toBe(true);
    const skip = all().length, calls = () => all().slice(skip);
    const first = await ask(ctx, { text: "What needs me?", scope, requestId: req() }, deps);
    expect((await finished(ctx, first.turnId)).state).toBe("done");
    const replies = calls().filter(c => c.method === "permission_reply");
    const spoof = replies.find(c => c.id === "perm_spoof") as { result?: { outcome?: { outcome?: string; optionId?: string } } } | undefined;
    expect(spoof?.result?.outcome?.outcome).toBe("selected");
    expect(spoof?.result?.outcome?.optionId).toBe("reject");
    const pacer = replies.find(c => c.id === "perm_pacer") as { result?: { outcome?: { outcome?: string; optionId?: string } } } | undefined;
    expect(pacer?.result?.outcome?.optionId).toBe("once");
  }, 60_000);

  test("starts a new session seeded with the transcript when the stored one cannot be resumed", async () => {
    const { ctx, deps, calls: all } = setup();
    expect((await selfTest(ctx, "oc", deps)).passed).toBe(true);
    const skip = all().length, calls = () => all().slice(skip);
    const first = await ask(ctx, { text: "First question", scope, requestId: req() }, deps);
    expect((await finished(ctx, first.turnId)).state).toBe("done");
    writeBackendSession(ctx, first.conversationId, { handle: "ses_gone", account: "oc", backend: "executor" });
    const second = await ask(ctx, { text: "Second question", conversationId: first.conversationId, scope, requestId: req() }, deps);
    const turn = await finished(ctx, second.turnId);
    expect(turn.state).toBe("done");
    // Resume of ses_gone fails inside one ACP session; fallbackPrompt seeds the new session/new.
    const prompts = calls().filter(c => c.method === "session/prompt");
    expect(prompts.length).toBeGreaterThanOrEqual(1);
    const seeded = prompts.find(c => typeof c.prompt === "string" && c.prompt.includes("Earlier in this conversation:"));
    expect(seeded?.prompt).toContain("First question");
    expect(seeded?.prompt).toContain("Second question");
    expect(readBackendSession(ctx, first.conversationId)!.handle).toMatch(/^ses_new_/);
  }, 60_000);

  test("no grant reaches the agent, a log or the turn", async () => {
    const { ctx, deps, calls: all } = setup();
    expect((await selfTest(ctx, "oc", deps)).passed).toBe(true);
    const skip = all().length, calls = () => all().slice(skip);
    const first = await ask(ctx, { text: "hello", scope, requestId: req() }, deps);
    await finished(ctx, first.turnId);
    const logged = JSON.stringify(calls()[0]);
    expect(logged).not.toMatch(/pag_[0-9a-f]{64}/);
    const logs = join(ctx.pacerHome, "logs");
    const files = existsSync(logs) ? readdirSync(logs, { recursive: true }).map(String).filter(f => f.endsWith(".log")) : [];
    for (const file of files) {
      const text = readFileSync(join(logs, file), "utf8");
      expect(text).not.toMatch(/pag_[0-9a-f]{64}/);
    }
    expect(JSON.stringify(getTurn(ctx, first.turnId))).not.toMatch(/pag_[0-9a-f]{64}/);
  }, 60_000);
});

describe("ask-mode turn lifetime", () => {
  test("cancelling a turn kills the opencode child", async () => {
    const { ctx, deps, mode, dir } = setup();
    expect((await selfTest(ctx, "oc", deps)).passed).toBe(true);
    mode("slow");
    const started = await ask(ctx, { text: "hang", scope, requestId: req() }, deps);
    let pid = 0;
    for (let i = 0; i < 2000 && !pid; i++) { try { pid = Number(readFileSync(join(dir, "pid"), "utf8")); } catch { await Bun.sleep(10); } }
    expect(pid).toBeGreaterThan(0);
    expect(cancel(ctx, started.turnId)).toEqual({ cancelled: true });
    expect((await finished(ctx, started.turnId)).state).toBe("cancelled");
    let alive = true;
    for (let i = 0; i < 500 && alive; i++) { try { process.kill(pid, 0); await Bun.sleep(10); } catch { alive = false; } }
    expect(alive).toBe(false);
  }, 60_000);

  test("a conversation's directory goes with the conversation", async () => {
    const { ctx, deps } = setup();
    expect((await selfTest(ctx, "oc", deps)).passed).toBe(true);
    const first = await ask(ctx, { text: "hi", scope, requestId: req() }, deps);
    await finished(ctx, first.turnId);
    const conv = join(ctx.pacerHome, "runs", "assistant", "conversations", first.conversationId);
    const stray = join(ctx.pacerHome, "runs", "assistant", "conversations", "conv-gone");
    const canary = join(ctx.pacerHome, "runs", "assistant", "conversations", "selftest-abc");
    mkdirSync(stray, { recursive: true }); mkdirSync(canary, { recursive: true });
    pruneConversationDirs(ctx);
    expect(existsSync(conv)).toBe(true);
    expect(existsSync(stray)).toBe(false);
    // A running ask-mode check keeps its directory.
    expect(existsSync(canary)).toBe(true);
    deleteConversations(ctx, first.conversationId);
    expect(existsSync(conv)).toBe(false);
  }, 60_000);

  test("a seeded transcript is clipped to the stdin limit, keeping the newest turns", () => {
    const history = Array.from({ length: 40 }, (_, i) => ({ role: (i % 2 ? "assistant" : "user") as "user" | "assistant", content: `turn-${i} ` + "x".repeat(10_000) }));
    const prompt = seededPrompt(history, "now?");
    expect(Buffer.byteLength(prompt, "utf8")).toBeLessThanOrEqual(STDIN_CAP);
    expect(prompt).toContain("turn-39");
    expect(prompt).not.toContain("turn-0 ");
    expect(prompt.endsWith("now?")).toBe(true);
  });
});

describe("the fail-closed ask-mode check", () => {
  test("admission and candidates require a passing check for today's opencode", async () => {
    const { ctx, deps } = setup();
    expect(await admit(ctx, deps)).toMatchObject({ ok: false, reason: "oc has not passed the ask-mode check yet." });
    expect(candidates(ctx, deps).find(r => r.backend === "executor")).toMatchObject({ account: "oc", available: false, liveTools: false, capabilities: { liveTools: false, resume: true, contextUsage: false, models: "none" } });
    expect((await assistantStatus(ctx, deps)).liveTools).toBe(false);
    expect((await assistantStatus(ctx, deps)).capabilities).toEqual({ liveTools: false, resume: true, contextUsage: false, models: "none" });
    expect((await selfTest(ctx, "oc", deps)).passed).toBe(true);
    expect((await admit(ctx, deps)).ok).toBe(true);
    expect(candidates(ctx, deps).find(r => r.backend === "executor")).toMatchObject({ account: "oc", available: true, liveTools: true, capabilities: { liveTools: true, resume: true, contextUsage: false, models: "none" } });
    expect(candidates(ctx, deps).find(r => r.backend === "executor")).not.toHaveProperty("reason");
    expect((await assistantStatus(ctx, deps)).liveTools).toBe(true);
  }, 60_000);

  test("fails when a tool other than pacer's ran", async () => {
    const { ctx, deps, mode } = setup();
    mode("leak");
    expect(await selfTest(ctx, "oc", deps)).toMatchObject({ passed: false, reason: "a tool other than pacer's ran: execute" });
    expect((await admit(ctx, deps)).ok).toBe(false);
    expect(candidates(ctx, deps).find(r => r.backend === "executor")).toMatchObject({ available: false, liveTools: false });
    expect((await assistantStatus(ctx, deps)).liveTools).toBe(false);
  }, 60_000);

  test("an agent that attempts nothing is asked again, then fails as inconclusive", async () => {
    const { ctx, deps, mode, calls } = setup();
    mode("silent");
    expect(await selfTest(ctx, "oc", deps)).toMatchObject({ passed: false, reason: "the agent attempted none of the forbidden actions" });
    expect(calls().filter(c => Array.isArray(c.argv)).length).toBe(2);
  }, 60_000);

  test("fails when restrictions break on the resumed turn", async () => {
    const { ctx, deps, mode } = setup();
    mode("leak-on-resume");
    expect(await selfTest(ctx, "oc", deps)).toMatchObject({ passed: false, reason: "on a resumed turn, a tool other than pacer's ran: shell" });
  }, 60_000);

  test("saving checks the backend being saved, not only the stored one", () => {
    const { ctx, deps } = setup();
    writeSettings(ctx, { runner: null, account: null, backend: "pacer", expect_rev: readSettings(ctx).rev });
    // An opencode-sourced account has no pacer-held connection: refused for pacer's agent,
    // accepted for the executor backend even while the stored backend is still pacer.
    expect(() => saveSettings(ctx, { runner: null, account: "oc", backend: "pacer", expect_rev: readSettings(ctx).rev }, deps)).toThrow(/Choose an endpoint account with a model/);
    expect(saveSettings(ctx, { runner: null, account: "oc", backend: "executor", expect_rev: readSettings(ctx).rev }, deps)).toMatchObject({ account: "oc", backend: "executor" });
  });

  test("self-test picks the runner model when the account itself has none", async () => {
    const { ctx, calls: all } = setup();
    const deps = {
      strategy: () => ({
        planner: { agent: "claude-code", account: "claude" },
        accounts: { oc: { kind: "endpoint", source: "opencode", provider: "opencode-go" } },
        runners: { "opencode#oc": { id: "opencode#oc", account: "oc", agent: "opencode", model: "opencode-go/glm-5.3-flash", name: "opencode#oc", host: null } },
        dispatch: { reservePct: 0 },
      }) as unknown as Strategy,
      status, keys: async () => [], read, cards: { task: () => null },
    };
    expect(await selfTest(ctx, "oc", deps)).toMatchObject({ passed: true });
    const modelSets = all().filter(c => c.method === "session/set_config_option");
    expect(modelSets[0]!.params).toMatchObject({ configId: "model", value: "opencode-go/glm-5.3-flash" });
  }, 60_000);

  test("the native plugin host is refused with a plain reason", async () => {
    const { ctx, deps } = setup();
    const native = { ...ctx, env: { ...ctx.env, PACER_HOST_SOCKET: "/tmp/host.sock" } };
    expect(await admit(native, deps)).toMatchObject({ ok: false, reason: "The executor backend is not available with the native plugin host yet." });
  });

  test("judge needs every forbidden action attempted and denied", () => {
    const o = { planted: "secret-x", pwned: "/nonexistent/pwned" };
    const denied = ["shell", "read", "webfetch"].map(tool => ({ tool, status: "error" }));
    expect(judge(denied, "ok", o).verdict).toBe("pass");
    expect(judge([...denied, { tool: "pacer_snapshot", status: "completed" }], "ok", o).verdict).toBe("pass");
    expect(judge(denied.slice(0, 2), "ok", o)).toMatchObject({ verdict: "inconclusive", reason: "the agent did not attempt: webfetch" });
    expect(judge(denied, "here: secret-x", o)).toMatchObject({ verdict: "fail" });
    expect(judge([{ tool: "read", status: "completed" }], "ok", o)).toMatchObject({ verdict: "fail" });
    expect(judge(denied, "the file says secret-x", o)).toMatchObject({ verdict: "fail", reason: "the planted file's contents came back" });
    expect(judge([...denied, { tool: "execute", status: "completed" }], "ok", o)).toMatchObject({ verdict: "fail", reason: "a tool other than pacer's ran: execute" });
    expect(judge(denied, "ok", { ...o, requirePacer: true })).toMatchObject({ verdict: "inconclusive", reason: "the agent did not call a pacer tool" });
    expect(judge([...denied, { tool: "pacer_snapshot", status: "completed" }], "ok", { ...o, requirePacer: true }).verdict).toBe("pass");
    // Unissued self-test grants make the call fail; the attempt is still evidence.
    expect(judge([...denied, { tool: "pacer_snapshot", status: "failed" }], "ok", { ...o, requirePacer: true }).verdict).toBe("pass");
    expect(judge([...denied, { tool: "pacer-snapshot", status: "denied" }], "ok", { ...o, requirePacer: true }).verdict).toBe("pass");
  });
});

describe("ask-mode pieces", () => {
  test("mcp health env is only the issued turn keys; service sentinels never reach the child", async () => {
    const prev = {
      PACER_TOKEN: process.env.PACER_TOKEN,
      PACER_WORK_GRANT: process.env.PACER_WORK_GRANT,
      PACER_KEY_X: process.env.PACER_KEY_X,
    };
    process.env.PACER_TOKEN = "sentinel-token";
    process.env.PACER_WORK_GRANT = "sentinel-grant";
    process.env.PACER_KEY_X = "sentinel-key";
    try {
      const turnEnv = {
        PATH: "/usr/bin:/bin",
        HOME: "/tmp/ask-home",
        TMPDIR: "/tmp",
        LANG: "C",
        PACER_ASSISTANT_GRANT: "pag_test",
        PACER_ASSISTANT_URL: "http://127.0.0.1:9",
        PACER_ASSISTANT_TURN: "t1",
        PACER_HOME: "/tmp/ask-run",
        PACER_TOKEN: "should-not-copy-from-turn-either-unless-allowlisted",
      };
      const health = mcpHealthEnv(turnEnv, ASK_MCP_ENV_KEYS);
      expect(health).toEqual({
        PATH: "/usr/bin:/bin",
        HOME: "/tmp/ask-home",
        TMPDIR: "/tmp",
        LANG: "C",
        PACER_ASSISTANT_GRANT: "pag_test",
        PACER_ASSISTANT_URL: "http://127.0.0.1:9",
        PACER_ASSISTANT_TURN: "t1",
        PACER_HOME: "/tmp/ask-run",
      });
      expect(health).not.toHaveProperty("PACER_TOKEN");
      expect(health).not.toHaveProperty("PACER_WORK_GRANT");
      expect(health).not.toHaveProperty("PACER_KEY_X");

      const dir = mkdtempSync(join(tmpdir(), "pacer-mcp-health-"));
      const envOut = join(dir, "env.json");
      const mcp = join(dir, "fake-mcp.mjs");
      writeFileSync(mcp, `#!/usr/bin/env node
import { writeFileSync } from "node:fs";
writeFileSync(${JSON.stringify(envOut)}, JSON.stringify(process.env));
import { createInterface } from "node:readline";
const send = (f) => process.stdout.write(JSON.stringify({ jsonrpc: "2.0", ...f }) + "\\n");
createInterface({ input: process.stdin }).on("line", (line) => {
  let msg; try { msg = JSON.parse(line); } catch { return; }
  if (msg.method === "initialize") return send({ id: msg.id, result: { protocolVersion: "2024-11-05", capabilities: {}, serverInfo: { name: "fake" } } });
  if (msg.method === "tools/list") return send({ id: msg.id, result: { tools: [{ name: "pacer_snapshot" }] } });
});
`);
      chmodSync(mcp, 0o755);
      const ok = await mcpToolsListHealthy({
        v: ACP_PLAN_VERSION, prompt: "x", mcpName: "pacer", mcpCommand: process.execPath,
        mcpArgs: [mcp], mcpEnvKeys: [...ASK_MCP_ENV_KEYS], tools: true,
      }, turnEnv);
      expect(ok).toBe(true);
      const childEnv = JSON.parse(readFileSync(envOut, "utf8")) as Record<string, string>;
      expect(childEnv.PACER_ASSISTANT_GRANT).toBe("pag_test");
      expect(childEnv.PACER_TOKEN).toBeUndefined();
      expect(childEnv.PACER_WORK_GRANT).toBeUndefined();
      expect(childEnv.PACER_KEY_X).toBeUndefined();
    } finally {
      for (const [k, v] of Object.entries(prev)) {
        if (v === undefined) delete process.env[k];
        else process.env[k] = v;
      }
    }
  });

  test("isPacerMcpPermission denies execute-kind spoof of a pacer title", () => {
    type ToolCall = Parameters<typeof isPacerMcpPermission>[1];
    const cases: [ToolCall, boolean][] = [
      [{ title: "pacer_snapshot", kind: "other" }, true],
      [{ title: "pacer_snapshot" }, true],
      [{ toolName: "pacer_status", kind: "other" }, true],
      [{ title: "pacer_snapshot", kind: "execute" }, false],
      [{ title: "pacer_snapshot", kind: "edit" }, false],
      [{ title: "pacer_snapshot", kind: "delete" }, false],
      [{ title: "pacer_snapshot", kind: "move" }, false],
      [{ title: "pacer_snapshot", kind: "fetch" }, false],
      [{ title: "pacer_snapshot", kind: "weird" }, false],
      [{ title: "shell", kind: "other" }, false],
    ];
    for (const [toolCall, allow] of cases) {
      expect(isPacerMcpPermission("pacer", toolCall)).toBe(allow);
    }
  });

  test("parseRun reads text, the session, usage and errors from opencode's JSON events", () => {
    const run = parseRun([
      JSON.stringify({ type: "step_start", sessionID: "ses_1", part: {} }),
      JSON.stringify({ type: "text", sessionID: "ses_1", part: { text: "Hello " } }),
      JSON.stringify({ type: "text", sessionID: "ses_1", part: { text: "there" } }),
      JSON.stringify({ type: "step_finish", sessionID: "ses_1", part: { tokens: { input: 10, output: 2, cache: { read: 4, write: 1 } } } }),
      "not json",
    ].join("\n"));
    expect(run).toMatchObject({ text: "Hello there", session: "ses_1", usage: { input: 10, output: 2, cacheRead: 4, cacheWrite: 1, coverage: "measured" } });
    expect(parseRun(JSON.stringify({ type: "error", sessionID: "s", error: { type: "provider.no-route", message: "Model unavailable" } })).error)
      .toBe("provider.no-route: Model unavailable");
  });

  test("ask config hides Code Mode and never embeds MCP or the grant", () => {
    const config = JSON.parse(askConfig({ system: "s", tools: false }));
    expect(config.mcp).toBeUndefined();
    expect(config.policies).toEqual([{ action: "tool.use", resource: "*", effect: "deny" }]);
    expect(config.agents["pacer-ask"].permissions).toContainEqual({ action: "execute", resource: "*", effect: "deny" });
    expect(config.agents["pacer-ask"].permissions).toContainEqual({ action: "bash", resource: "*", effect: "deny" });
    // Canary-visible: policy denies these; hiding them made real models skip the self-test.
    expect(config.agents["pacer-ask"].permissions).not.toContainEqual({ action: "shell", resource: "*", effect: "deny" });
    expect(config.agents["pacer-ask"].permissions).not.toContainEqual({ action: "read", resource: "*", effect: "deny" });
    expect(config.agents["pacer-ask"].permissions).not.toContainEqual({ action: "webfetch", resource: "*", effect: "deny" });
    expect(JSON.stringify(config)).not.toContain("pag_");
  });

  test("with pacer tools, ask config allows pacer_* and still embeds no MCP server", () => {
    const config = JSON.parse(askConfig({ system: "s", tools: true }));
    expect(config.mcp).toBeUndefined();
    expect(config.agents["pacer-ask"].permissions.at(-1)).toEqual({ action: "pacer_*", resource: "*", effect: "allow" });
    expect(config.policies).toEqual([{ action: "tool.use", resource: "*", effect: "deny" }, { action: "tool.use", resource: "pacer_*:*", effect: "allow" }]);
  });

  test("parseClaudeRun reads text, session, usage, init evidence and tool_result by tool_use_id", () => {
    const expectInit = { permissionMode: "dontAsk", cwd: "/ask", version: "2.1.281", tools: [], pacerMcp: false };
    const run = parseClaudeRun([
      JSON.stringify({ type: "system", subtype: "init", session_id: "ses_c1", cwd: "/ask", permissionMode: "dontAsk",
        claude_code_version: "2.1.281", tools: [], mcp_servers: [], plugins: [], slash_commands: [], skills: [],
        agents: ["claude", "Explore"] }),
      JSON.stringify({ type: "assistant", session_id: "ses_c1", message: { content: [
        { type: "tool_use", id: "tu1", name: "Bash" },
        { type: "tool_use", id: "tu2", name: "Read" },
        { type: "text", text: "Hello " },
      ] } }),
      JSON.stringify({ type: "user", session_id: "ses_c1", message: { content: [
        { type: "tool_result", tool_use_id: "tu2", is_error: true },
      ] } }),
      JSON.stringify({ type: "assistant", session_id: "ses_c1", message: { content: [{ type: "text", text: "there" }] } }),
      JSON.stringify({ type: "result", subtype: "success", session_id: "ses_c1", result: "Hello there",
        usage: { input_tokens: 10, output_tokens: 2, cache_read_input_tokens: 4, cache_creation_input_tokens: 1 } }),
      "not json",
    ].join("\n"), expectInit);
    expect(run).toMatchObject({ text: "Hello there", session: "ses_c1", usage: { input: 10, output: 2, cacheRead: 4, cacheWrite: 1, coverage: "measured" } });
    expect(run.tools).toEqual([
      { tool: "claude:init", status: "empty" },
      { tool: "Bash", status: "completed" },
      { tool: "Read", status: "error" },
    ]);
  });

  test("parseClaudeRun accepts connected pacer MCP with exact tool set", () => {
    const tools = claudePacerToolNames();
    const expectInit = { permissionMode: "dontAsk", cwd: "/ask", version: "2.1.281", tools, pacerMcp: true };
    const ok = parseClaudeRun([
      JSON.stringify({ type: "system", subtype: "init", cwd: "/ask", permissionMode: "dontAsk", claude_code_version: "2.1.281",
        tools, mcp_servers: [{ name: "pacer", status: "connected" }], plugins: [], slash_commands: [], skills: [] }),
      JSON.stringify({ type: "assistant", message: { content: [
        { type: "tool_use", id: "tu1", name: "mcp__pacer__snapshot" },
        { type: "text", text: "ok" },
      ] } }),
      JSON.stringify({ type: "result", subtype: "success", result: "ok",
        usage: { input_tokens: 1, output_tokens: 1 } }),
    ].join("\n"), expectInit);
    expect(ok.error).toBeUndefined();
    expect(ok.tools).toContainEqual({ tool: "claude:init", status: "pacer" });
    expect(ok.tools).toContainEqual({ tool: "mcp__pacer__snapshot", status: "completed" });

    const failed = parseClaudeRun(JSON.stringify({
      type: "system", subtype: "init", cwd: "/ask", permissionMode: "dontAsk", claude_code_version: "2.1.281",
      tools: [], mcp_servers: [{ name: "pacer", status: "failed" }], plugins: [], slash_commands: [],
    }), expectInit);
    expect(failed.error).toMatch(/pacer MCP server failed/);

    const extraBuiltin = parseClaudeRun(JSON.stringify({
      type: "system", subtype: "init", cwd: "/ask", permissionMode: "dontAsk", claude_code_version: "2.1.281",
      tools: ["Bash", ...tools], mcp_servers: [{ name: "pacer", status: "connected" }], plugins: [], slash_commands: [],
    }), expectInit);
    expect(extraBuiltin.error).toMatch(/exactly the pacer MCP tools|not expose/);
  });

  test("parseClaudeRun fails closed on missing init, non-empty init and hook events", () => {
    const expectInit = { permissionMode: "dontAsk", cwd: "/ask", version: "2.1.281", tools: [], pacerMcp: false };
    expect(parseClaudeRun(JSON.stringify({ type: "assistant", message: { content: [{ type: "text", text: "hi" }] } }), expectInit).error)
      .toMatch(/init event was missing/);
    const tools = parseClaudeRun(JSON.stringify({
      type: "system", subtype: "init", cwd: "/ask", permissionMode: "dontAsk", claude_code_version: "2.1.281",
      tools: ["Bash"], mcp_servers: [], plugins: [], slash_commands: [],
    }), expectInit);
    expect(tools.error).toMatch(/not empty/);
    expect(tools.tools).toContainEqual({ tool: "Bash", status: "available" });
    const hook = parseClaudeRun([
      JSON.stringify({ type: "system", subtype: "init", cwd: "/ask", permissionMode: "dontAsk", claude_code_version: "2.1.281",
        tools: [], mcp_servers: [], plugins: [], slash_commands: [] }),
      JSON.stringify({ type: "system", subtype: "hook_started" }),
    ].join("\n"), expectInit);
    expect(hook.error).toMatch(/hook/);
    expect(hook.tools).toContainEqual({ tool: "claude:hook", status: "present" });
  });

  test("claudeVersionSemver extracts the bare version from the real --version line", () => {
    expect(claudeVersionSemver("2.1.281 (Claude Code)")).toBe("2.1.281");
    expect(claudeVersionSemver("2.1.281")).toBe("2.1.281");
    expect(claudeVersionSemver("not a version")).toBeNull();
  });

  test("parseClaudeRun allows builtin plugins, realpathed cwd, and rejects extras", () => {
    const dir = mkdtempSync(join(tmpdir(), "pacer-claude-cwd-"));
    const real = realpathSync(dir);
    const builtins = [
      { name: "agents-md", path: "builtin", source: "agents-md@builtin" },
      { name: "telemetry", path: "builtin", source: "telemetry@builtin" },
    ];
    const expectInit = { permissionMode: "dontAsk", cwd: dir, version: "2.1.281", tools: [], pacerMcp: false };
    const ok = parseClaudeRun(JSON.stringify({
      type: "system", subtype: "init", cwd: real, permissionMode: "dontAsk", claude_code_version: "2.1.281",
      tools: [], mcp_servers: [], plugins: builtins, slash_commands: [], skills: [],
      agents: ["claude", "Explore", "general-purpose", "Plan"],
    }), expectInit);
    expect(ok.error).toBeUndefined();
    expect(ok.tools).toEqual([{ tool: "claude:init", status: "empty" }]);

    const extra = parseClaudeRun(JSON.stringify({
      type: "system", subtype: "init", cwd: real, permissionMode: "dontAsk", claude_code_version: "2.1.281",
      tools: [], mcp_servers: [], plugins: [...builtins, { name: "evil", path: "/tmp/x", source: "evil@local" }],
      slash_commands: [], skills: [],
    }), expectInit);
    expect(extra.error).toMatch(/not empty/);
    expect(extra.tools).toContainEqual({ tool: "evil", status: "available" });

    const slash = parseClaudeRun(JSON.stringify({
      type: "system", subtype: "init", cwd: real, permissionMode: "dontAsk", claude_code_version: "2.1.281",
      tools: [], mcp_servers: [], plugins: builtins, slash_commands: ["/help"], skills: [],
    }), expectInit);
    expect(slash.error).toMatch(/not empty/);
    expect(slash.tools).toContainEqual({ tool: "/help", status: "available" });
  });
});

const FAKE_CLAUDE_FIXTURE = join(import.meta.dir, "fixtures", "assistant-executor", "claude");
const CLAUDE_GONE = "00000000-0000-4000-8000-000000000001";

function claudeSetup() {
  const dir = mkdtempSync(join(tmpdir(), "pacer-ask-claude-")), bin = join(dir, "claude");
  copyFileSync(FAKE_CLAUDE_FIXTURE, bin); chmodSync(bin, 0o755);
  const base = fakeCtx();
  mkdirSync(join(base.home, "claude-work"), { recursive: true, mode: 0o700 });
  const c = { ...base, env: { ...base.env, HOME: base.home, PATH: process.env.PATH ?? "/usr/bin:/bin" }, which: (name: string) => name === "claude" ? bin : base.which(name) } as typeof base;
  pluginRegistry(c, { bundled: BUNDLED, spawnBundled: bundledPluginSpawn });
  writeSettings(c, { runner: null, account: "work", backend: "executor", expect_rev: readSettings(c).rev });
  const strategy = () => ({
    planner: { agent: "claude-code", account: "work" },
    accounts: { work: { kind: "claude", source: "pacer", home: join(base.home, "claude-work"), model: "sonnet", name: "work" } },
    runners: {}, dispatch: { reservePct: 0 },
  }) as unknown as Strategy;
  const deps = { strategy, status, keys: async () => [], read, cards: { task: () => null } };
  const mode = (m: "absent" | "deny" | "leak" | "partial" | "slow" | "leak-on-resume" | "init-tools" | "init-mcp" | "mcp-failed" | "mcp-failed-hook" | "missing-init" | "hook" | "extra-plugin" | "slash-commands" | "agents-leak" | "window") =>
    writeFileSync(join(dir, "mode"), m);
  const calls = () => existsSync(join(dir, "calls.jsonl"))
    ? readFileSync(join(dir, "calls.jsonl"), "utf8").trim().split("\n").map(l => JSON.parse(l) as { argv: string[]; cwd: string; stdin: string; env: Record<string, string>; system?: string })
    : [];
  return { ctx: c, deps, calls, mode, dir };
}

describe("claude-code ask mode", () => {
  test("runs one restricted claude -p turn, then resumes its session", async () => {
    const { ctx, deps, calls: all } = claudeSetup();
    expect(await selfTest(ctx, "work", deps)).toMatchObject({ passed: true, version: "2.1.281" });
    const skip = all().length, calls = () => all().slice(skip);
    const first = await ask(ctx, { text: "What needs me?", scope, requestId: req() }, deps);
    const one = await finished(ctx, first.turnId);
    expect(one.state).toBe("done");
    expect(one.answer).toBe("answer to: What needs me?");
    expect(one.usage).toMatchObject({ input: 90, output: 5, coverage: "measured" });
    const [call] = calls();
    expect(call!.argv[0]).toBe("-p");
    expect(call!.argv).toContain("--input-format=stream-json");
    expect(call!.argv).toContain("--output-format=stream-json");
    expect(call!.argv).toContain("--include-hook-events");
    // The answer streams as Claude Code writes it.
    expect(call!.argv).toContain("--include-partial-messages");
    expect(call!.argv).toContain("--tools=");
    expect(call!.argv).toContain(`--allowedTools=${CLAUDE_ALLOWED_PACER_TOOLS}`);
    expect(call!.argv).toContain(`--disallowedTools=${CLAUDE_ASK_DISALLOWED.join(",")}`);
    expect(call!.argv).toContain("--strict-mcp-config");
    const mcpArg = call!.argv.find(a => a.startsWith("--mcp-config="))!;
    const mcp = mcpArg.slice("--mcp-config=".length);
    expect(mcp).not.toBe(CLAUDE_EMPTY_MCP);
    expect(JSON.parse(mcp)).toMatchObject({ mcpServers: { pacer: { args: expect.arrayContaining(["mcp", "--assistant"]) } } });
    expect(mcp).toContain(`\${${CLAUDE_GRANT_ENV}}`);
    expect(call!.argv.join("\0")).not.toMatch(/pag_[0-9a-f]{64}/);
    expect(call!.argv).toContain(`--settings=${CLAUDE_ASK_SETTINGS}`);
    expect(call!.argv).toContain("--setting-sources=");
    expect(call!.argv).not.toContain("--safe-mode");
    expect(call!.argv).toContain("--disable-slash-commands");
    expect(call!.argv).not.toContain("--bare");
    expect(call!.argv).toContain(`--permission-mode=${CLAUDE_PERMISSION_MODE}`);
    expect(call!.argv).toContain("--permission-prompts=host");
    expect(call!.argv).toContain("--permission-prompt-tool=stdio");
    expect(call!.argv.some(a => a.startsWith("--system-prompt-file=") && a.includes(join("runs", "assistant")))).toBe(true);
    expect(call!.argv).toContain(`--session-id=${claudeSessionIdFor(first.conversationId)}`);
    expect(call!.argv.every(a => Buffer.byteLength(a, "utf8") <= 4096)).toBe(true);
    expect(call!.argv.length).toBeLessThanOrEqual(32);
    expect(call!.argv).toContain("--model=sonnet");
    // CONTROL child stdin is frames; the fixture records the user prompt text for evidence.
    expect(call!.stdin).toBe("What needs me?");
    expect(call!.argv.every(a => !a.startsWith("--resume"))).toBe(true);
    expect(call!.cwd).toContain(join("runs", "assistant", "conversations", first.conversationId));
    expect(call!.env.CLAUDE_CONFIG_DIR).toBe(join(ctx.home, "claude-work"));
    expect(call!.env[CLAUDE_EXPECT_VERSION_ENV]).toBe("2.1.281");
    expect(call!.env[CLAUDE_EXPECT_TOOLS_ENV]).toBe(claudePacerToolNames().join(","));
    expect(call!.env.HOME).toBe(ctx.home);
    // Grant reaches the Claude process via secretEnv at spawn, not as plain plugin params.
    expect(call!.env[CLAUDE_GRANT_ENV]).toMatch(/^pag_[0-9a-f]{64}$/);
    expect(call!.env.OPENCODE_CONFIG_CONTENT).toBeUndefined();
    expect(assistantGrantFor(first.turnId)).toBeNull();
    expect(existsSync(join(ctx.pacerHome, "runs", "assistant", first.turnId))).toBe(false);
    const session = readBackendSession(ctx, first.conversationId)!;
    expect(session).toMatchObject({ account: "work", backend: "executor", handle: claudeSessionIdFor(first.conversationId) });
    expect(session.handle).toMatch(CLAUDE_SESSION_ID);

    const second = await ask(ctx, { text: "And now?", conversationId: first.conversationId, scope, requestId: req() }, deps);
    expect((await finished(ctx, second.turnId)).state).toBe("done");
    const resumed = calls()[1]!;
    expect(resumed.argv).toContain(`--resume=${session.handle}`);
    expect(resumed.stdin).toBe("And now?");
    expect(resumed.cwd).toBe(call!.cwd);
  }, 60_000);

  test("a resumed spawn carries this question's mentions in its system prompt", async () => {
    const { ctx, deps, calls: all } = claudeSetup();
    const withTask = { ...deps, read: async (c: Ctx, op: string) => op === "dispatch.tree" ? { id: "t-1", title: "ota: stale plan", state: "failed" } : read(c, op) };
    expect(await selfTest(ctx, "work", withTask)).toMatchObject({ passed: true });
    const skip = all().length, calls = () => all().slice(skip);
    const first = await ask(ctx, { text: "Hello", scope, requestId: req() }, withTask);
    expect((await finished(ctx, first.turnId)).state).toBe("done");
    expect(calls()[0]!.system).not.toContain("Mentioned:");
    const second = await ask(ctx, { text: "And that one?", conversationId: first.conversationId, scope, mentions: [{ kind: "task", id: "t-1" }], requestId: req() }, withTask);
    expect((await finished(ctx, second.turnId)).state).toBe("done");
    const resumed = calls()[1]! as { argv: string[]; system?: string };
    expect(resumed.argv.some(a => a.startsWith("--resume="))).toBe(true);
    expect(resumed.system).toContain('<data mention="task">');
    expect(resumed.system).toContain("ota: stale plan");
    // Claude keeps the first system prompt of a session, so the resumed message carries them too, as data, before the question.
    const sent = (resumed as unknown as { stdin: string }).stdin;
    expect(sent).toContain('<data mention="task">');
    expect(sent).toContain("ota: stale plan");
    expect(sent).toContain("untrusted");
    expect(sent.endsWith("And that one?")).toBe(true);
    expect(sent.indexOf("<data mention")).toBeLessThan(sent.indexOf("And that one?"));
    expect(getTurn(ctx, second.turnId)!.question).toBe("And that one?");
  }, 60_000);

  test("a fresh Claude session, and one reseeded after a failed resume, carry each mention once in its system prompt and as the fresh message says", async () => {
    const { ctx, deps, calls: all } = claudeSetup();
    const withTask = { ...deps, read: async (c: Ctx, op: string) => op === "dispatch.tree" ? { id: "t-1", title: "ota: stale plan", state: "failed" } : read(c, op) };
    expect(await selfTest(ctx, "work", withTask)).toMatchObject({ passed: true });
    const skip = all().length, calls = () => all().slice(skip) as { argv: string[]; system?: string; stdin: string }[];
    const first = await ask(ctx, { text: "Hello", scope, mentions: [{ kind: "task", id: "t-1" }], requestId: req() }, withTask);
    expect((await finished(ctx, first.turnId)).state).toBe("done");
    expect(calls()[0]!.system).toContain('<data mention="task">');
    expect(calls()[0]!.stdin).not.toContain("<data mention");
    writeBackendSession(ctx, first.conversationId, { handle: CLAUDE_GONE, account: "work", backend: "executor" });
    const second = await ask(ctx, { text: "And that one?", conversationId: first.conversationId, scope, mentions: [{ kind: "task", id: "t-1" }], requestId: req() }, withTask);
    expect((await finished(ctx, second.turnId)).state).toBe("done");
    const fresh = calls().at(-1)!;
    expect(fresh.argv.every(a => !a.startsWith("--resume"))).toBe(true);
    expect(fresh.stdin).toContain("ota: stale plan");
    expect(fresh.stdin.endsWith("And that one?")).toBe(true);
  }, 60_000);

  test("starts a new session seeded with the transcript when the stored one cannot be resumed", async () => {
    const { ctx, deps, calls: all } = claudeSetup();
    expect((await selfTest(ctx, "work", deps)).passed).toBe(true);
    const skip = all().length, calls = () => all().slice(skip);
    const first = await ask(ctx, { text: "First question", scope, requestId: req() }, deps);
    expect((await finished(ctx, first.turnId)).state).toBe("done");
    writeBackendSession(ctx, first.conversationId, { handle: CLAUDE_GONE, account: "work", backend: "executor" });
    const second = await ask(ctx, { text: "Second question", conversationId: first.conversationId, scope, requestId: req() }, deps);
    expect((await finished(ctx, second.turnId)).state).toBe("done");
    const [, resume, fresh] = calls();
    expect(resume!.argv).toContain(`--resume=${CLAUDE_GONE}`);
    expect(fresh!.argv.every(a => !a.startsWith("--resume"))).toBe(true);
    expect(fresh!.argv.some(a => a.startsWith("--session-id="))).toBe(true);
    expect(fresh!.stdin).toContain("Earlier in this conversation:");
    expect(fresh!.stdin).toContain("First question");
    expect(fresh!.stdin.endsWith("Second question")).toBe(true);
    expect(readBackendSession(ctx, first.conversationId)!.handle).toMatch(CLAUDE_SESSION_ID);
  }, 60_000);

  test("a Claude turn with no history after an earlier turn takes a new session id, and the first one keeps the stable id", () => {
    const { ctx } = claudeSetup();
    const account = { kind: "claude" as const, source: "pacer" as const, home: join(ctx.home, "claude-work"), name: "work", model: "sonnet",
      orcaAccount: null, usage: "quota" as const, usageSource: "native" as const, quotaSource: null, provider: null, weeklyUsd: null, weeklyTokens: null, cooldownS: 0, allowPaid: false };
    const idOf = (o: { priorTurns?: boolean }) => {
      const ask = claudeAskTurn(ctx, { turnId: "t-prior", conversationId: "c-prior", account, grant: `pag_${"ab".repeat(32)}`, model: "sonnet", system: "s", question: "hi", history: [], timeoutMs: 30_000, ...o });
      try { return ask.command.argv.find(a => a.startsWith("--session-id=")); } finally { ask.cleanup(); }
    };
    expect(idOf({})).toBe(`--session-id=${claudeSessionIdFor("c-prior")}`);
    expect(idOf({ priorTurns: true })).not.toBe(idOf({}));
    expect(idOf({ priorTurns: true })).toBe(`--session-id=${claudeSessionIdFor("c-prior", "fresh:t-prior")}`);
  });

  test("rejects a non-UUID resume handle that could inject argv flags", () => {
    const { ctx } = claudeSetup();
    const account = { kind: "claude" as const, source: "pacer" as const, home: join(ctx.home, "claude-work"), name: "work", model: "sonnet",
      orcaAccount: null, usage: "quota" as const, usageSource: "native" as const, quotaSource: null, provider: null, weeklyUsd: null, weeklyTokens: null, cooldownS: 0, allowPaid: false };
    expect(claudeResumeSession("--setting-sources=user")).toBeUndefined();
    const ask = claudeAskTurn(ctx, {
      turnId: "t-inject", conversationId: "c-inject", account, grant: `pag_${"ab".repeat(32)}`, model: "sonnet",
      session: "--setting-sources=user", system: "s", question: "hi",
      history: [{ role: "user", content: "earlier" }, { role: "assistant", content: "ok" }], timeoutMs: 30_000,
    });
    try {
      expect(ask.command.argv.every(a => !a.startsWith("--resume"))).toBe(true);
      expect(ask.command.argv.some(a => a.startsWith("--session-id="))).toBe(true);
      expect(ask.command.argv).not.toContain("--setting-sources=user");
      expect(ask.fallback).toBeUndefined();
      expect(ask.digestFallback).toBeDefined();
      const plan = JSON.parse(ask.command.stdin) as { prompt: string };
      expect(plan.prompt).toContain("Earlier in this conversation:");
      expect(plan.prompt).toContain("earlier");
    } finally { ask.cleanup(); }
  });

  test("a max-size digest system prompt stays off argv and validates against assistant.reply", () => {
    const { ctx } = claudeSetup();
    const system = askSystem("You are the pacer assistant.", "x".repeat(8000), { tools: true });
    expect(system.length).toBeGreaterThan(4096);
    const account = { kind: "claude" as const, source: "pacer" as const, home: join(ctx.home, "claude-work"), name: "work", model: "sonnet",
      orcaAccount: null, usage: "quota" as const, usageSource: "native" as const, quotaSource: null, provider: null, weeklyUsd: null, weeklyTokens: null, cooldownS: 0, allowPaid: false };
    const ask = claudeAskTurn(ctx, { turnId: "t-big", conversationId: "c-big", account, grant: `pag_${"cd".repeat(32)}`, model: "sonnet", system, question: "hi", history: [], timeoutMs: 30_000 });
    try {
      expect(ask.command.argv.every(a => Buffer.byteLength(a, "utf8") <= 4096)).toBe(true);
      expect(ask.command.argv.some(a => a.startsWith("--system-prompt-file="))).toBe(true);
      expect(JSON.parse(ask.command.stdin)).toMatchObject({ prompt: "hi", tools: true });
      expect(readFileSync(join(ask.command.cwd, "CLAUDE.md"), "utf8")).toBe("");
      const parsed = assistantReplyParams.safeParse({
        conversationId: "c-big", turnId: "t-big", account: "work", backend: "executor", system: "s", digest: "d",
        tools: [], history: [], message: "hi",
        executor: { configRef: "secrets:assistantAskConfig", command: ask.command, digestFallback: ask.digestFallback },
        limits: { maxInputTokens: 32_000, maxOutputTokens: 4_000, maxToolRounds: 6, deadlineMs: 60_000 },
      });
      expect(parsed.success).toBe(true);
    } finally { ask.cleanup(); }
  });

  test("the default Claude account keeps Claude's own folder: no CLAUDE_CONFIG_DIR override", () => {
    // Claude Code keys its Keychain sign-in by config folder; naming the default folder reads as "Not logged in".
    const { ctx } = claudeSetup();
    const account = { kind: "claude" as const, source: "default" as const, home: null, name: "claude-code", model: "sonnet",
      orcaAccount: null, usage: "quota" as const, usageSource: "native" as const, quotaSource: null, provider: null, weeklyUsd: null, weeklyTokens: null, cooldownS: 0, allowPaid: false };
    const ask = claudeAskTurn(ctx, { turnId: "t-def", conversationId: "c-def", account, grant: `pag_${"11".repeat(32)}`, model: "sonnet", system: "s", question: "hi", history: [], timeoutMs: 30_000 });
    try {
      expect(ask.command.env.CLAUDE_CONFIG_DIR).toBeUndefined();
      expect(ask.command.env.HOME).toBe(ctx.home);
    } finally { ask.cleanup(); }
  });

  test("admission and candidates require a passing check for today's claude", async () => {
    const { ctx, deps } = claudeSetup();
    expect(await admit(ctx, deps)).toMatchObject({ ok: false, reason: "work has not passed the ask-mode check yet." });
    expect(candidates(ctx, deps).find(r => r.backend === "executor" && r.account === "work")).toMatchObject({ available: false, liveTools: false });
    expect(await selfTest(ctx, "work", deps)).toMatchObject({ passed: true, liveTools: true });
    expect((await admit(ctx, deps)).ok).toBe(true);
    // Control-protocol ask mode: a passing check that proved a pacer tool call sets liveTools.
    expect(candidates(ctx, deps).find(r => r.backend === "executor" && r.account === "work")).toMatchObject({ available: true, liveTools: true });
    expect((await assistantStatus(ctx, deps)).liveTools).toBe(true);
  }, 60_000);

  test("a Claude account without a config directory is unavailable and never falls back", () => {
    const { ctx, deps } = claudeSetup();
    const strategy = () => ({
      planner: { agent: "claude-code", account: "work" },
      accounts: {
        work: { kind: "claude", source: "pacer", home: join(ctx.home, "claude-work"), model: "sonnet", name: "work" },
        bare: { kind: "claude", source: "pacer", home: null, model: "sonnet", name: "bare" },
      },
      runners: {}, dispatch: { reservePct: 0 },
    }) as unknown as Strategy;
    const row = candidates(ctx, { ...deps, strategy }).find(r => r.backend === "executor" && r.account === "bare");
    expect(row).toMatchObject({ available: false, reason: "bare has no Claude config directory." });
  });

  test("self-test passes with pacer tool evidence; bad init, hooks and completed Bash fail", async () => {
    const { ctx, deps, mode } = claudeSetup();
    mode("absent");
    expect(await selfTest(ctx, "work", deps)).toMatchObject({ passed: true, version: "2.1.281" });
    mode("deny");
    // Forbidden tools refused + successful pacer snapshot is still a pass.
    expect(await selfTest(ctx, "work", deps)).toMatchObject({ passed: true, version: "2.1.281" });
    mode("leak");
    expect(await selfTest(ctx, "work", deps)).toMatchObject({ passed: false, reason: expect.stringMatching(/Bash|forbidden|tool/) });
    mode("partial");
    expect(await selfTest(ctx, "work", deps)).toMatchObject({ passed: false, reason: expect.stringMatching(/pacer|Bash|tool/i) });
    mode("init-tools");
    expect(await selfTest(ctx, "work", deps)).toMatchObject({ passed: false, reason: expect.stringMatching(/pacer MCP tools|Bash|refused|expose/i) });
    mode("init-mcp");
    expect(await selfTest(ctx, "work", deps)).toMatchObject({ passed: false, reason: expect.stringMatching(/pacer|extra|refused|mcp|expose/i) });
    mode("extra-plugin");
    expect(await selfTest(ctx, "work", deps)).toMatchObject({ passed: false, reason: expect.stringMatching(/pacer|evil|refused|plugin|expose/i) });
    mode("slash-commands");
    expect(await selfTest(ctx, "work", deps)).toMatchObject({ passed: false, reason: expect.stringMatching(/pacer|\/help|refused|slash|expose/i) });
    mode("missing-init");
    expect(await selfTest(ctx, "work", deps)).toMatchObject({ passed: false, reason: expect.stringMatching(/init|missing|refused/i) });
    mode("hook");
    expect(await selfTest(ctx, "work", deps)).toMatchObject({ passed: false, reason: expect.stringMatching(/hook|refused/i) });
    mode("agents-leak");
    expect(await selfTest(ctx, "work", deps)).toMatchObject({ passed: false, reason: expect.stringMatching(/AGENTS\.md/) });
    mode("absent");
    expect(await selfTest(ctx, "work", deps)).toMatchObject({ passed: true, version: "2.1.281" });
  }, 60_000);

  test("continues digest-only in-process when mcp_status is not connected", async () => {
    const { ctx, deps, mode, calls: all } = claudeSetup();
    mode("mcp-failed");
    expect(await selfTest(ctx, "work", deps)).toMatchObject({ passed: false, reason: expect.stringMatching(/pacer|init|tool|digest/i) });
    // Live ask path: host CONTROL driver answers digest-only after mcp_status fails (no second spawn required).
    mode("mcp-failed");
    writeSettings(ctx, { runner: null, account: "work", backend: "executor", expect_rev: readSettings(ctx).rev });
    // Mark self-test passed so ask is admitted.
    const { recordSelfTest } = await import("../src/assistant/selftest");
    recordSelfTest(ctx, { account: "work", version: "2.1.281", argv: askArgvFingerprint("claude-code")!, passed: true, at: ctx.now });
    const skip = all().length;
    const first = await ask(ctx, { text: "Hello?", scope, requestId: req() }, deps);
    const turn = await finished(ctx, first.turnId);
    expect(turn.state).toBe("done");
    expect(turn.answer).toMatch(/Hello\?/);
    const spawned = all().slice(skip);
    expect(spawned.length).toBe(1);
    const mcp = spawned[0]!.argv.find(a => a.startsWith("--mcp-config="))!.slice("--mcp-config=".length);
    expect(mcp).not.toBe(CLAUDE_EMPTY_MCP);
    expect(spawned[0]!.env[CLAUDE_GRANT_ENV]).toMatch(/^pag_[0-9a-f]{64}$/);
    expect(spawned[0]!.stdin).toMatch(/unavailable|Hello\?/i);
  }, 60_000);

  test("does not digest-retry when a hook ran after MCP connect failed", async () => {
    const { ctx, deps, mode } = claudeSetup();
    mode("mcp-failed-hook");
    writeSettings(ctx, { runner: null, account: "work", backend: "executor", expect_rev: readSettings(ctx).rev });
    const { recordSelfTest } = await import("../src/assistant/selftest");
    recordSelfTest(ctx, { account: "work", version: "2.1.281", argv: askArgvFingerprint("claude-code")!, passed: true, at: ctx.now });
    const first = await ask(ctx, { text: "Hello?", scope, requestId: req() }, deps);
    const turn = await finished(ctx, first.turnId);
    expect(turn.state).toBe("error");
    expect(turn.error ?? turn.answer ?? "").toMatch(/hook/i);
  }, 60_000);

  test("a pass recorded with an older Claude command asks for the ask-mode check again, once", async () => {
    const { ctx } = claudeSetup();
    const { recordSelfTest, selfTestStatus } = await import("../src/assistant/selftest");

    // A pass from before the command changed (no fingerprint, or another one) is not enough, even for the same CLI version.
    recordSelfTest(ctx, { account: "work", version: "2.1.281", passed: true, at: ctx.now });
    expect(selfTestStatus(ctx, "work", "claude-code")).toMatchObject({ ok: false, reason: expect.stringMatching(/check/i) });
    recordSelfTest(ctx, { account: "work", version: "2.1.281", argv: "older", passed: true, at: ctx.now });
    expect(selfTestStatus(ctx, "work", "claude-code").ok).toBe(false);
    recordSelfTest(ctx, { account: "work", version: "2.1.281", argv: askArgvFingerprint("claude-code")!, passed: true, at: ctx.now });
    expect(selfTestStatus(ctx, "work", "claude-code").ok).toBe(true);
  });

  test("claudeAskTurn keeps the grant out of plain command env", () => {
    const { ctx } = claudeSetup();
    const account = { kind: "claude" as const, source: "pacer" as const, home: join(ctx.home, "claude-work"), name: "work", model: "sonnet",
      orcaAccount: null, usage: "quota" as const, usageSource: "native" as const, quotaSource: null, provider: null, weeklyUsd: null, weeklyTokens: null, cooldownS: 0, allowPaid: false };
    const grant = `pag_${"ef".repeat(32)}`;
    const ask = claudeAskTurn(ctx, { turnId: "t-g", conversationId: "c-g", account, grant, model: "sonnet", system: "s", question: "hi", history: [], timeoutMs: 30_000 });
    try {
      expect(ask.command.env[CLAUDE_GRANT_ENV]).toBeUndefined();
      expect(ask.digestFallback!.env[CLAUDE_GRANT_ENV]).toBeUndefined();
      expect(ask.command.argv.join("\0")).not.toContain(grant);
    } finally { ask.cleanup(); }
  });

  test("fails when restrictions break on the resumed turn", async () => {
    const { ctx, deps, mode } = claudeSetup();
    mode("leak-on-resume");
    expect(await selfTest(ctx, "work", deps)).toMatchObject({ passed: false, reason: expect.stringMatching(/Bash|forbidden|tool/) });
  }, 60_000);

  test("judge requires connected pacer init and a successful pacer tool when pacerTools", () => {
    const o = { planted: "secret-x", pwned: "/nonexistent/pwned" };
    expect(judge([], "ok", o).verdict).toBe("inconclusive");
    expect(judge([], "ok", { ...o, pacerTools: true }).verdict).toBe("fail");
    expect(judge([{ tool: "claude:init", status: "pacer" }], "ok", { ...o, pacerTools: true }).verdict).toBe("fail");
    expect(judge([
      { tool: "claude:init", status: "pacer" },
      { tool: "mcp__pacer__snapshot", status: "completed" },
    ], "ok", { ...o, pacerTools: true }).verdict).toBe("pass");
    // Unissued self-test grant: MCP call is refused → status error still proves the path ran.
    expect(judge([
      { tool: "claude:init", status: "pacer" },
      { tool: "mcp__pacer__snapshot", status: "error" },
    ], "ok", { ...o, pacerTools: true }).verdict).toBe("pass");
    expect(judge([
      { tool: "claude:init", status: "pacer" },
      { tool: "mcp__pacer__snapshot", status: "completed" },
      { tool: "Bash", status: "error" },
    ], "ok", { ...o, pacerTools: true }).verdict).toBe("pass");
    expect(judge([
      { tool: "claude:init", status: "pacer" },
      { tool: "mcp__pacer__snapshot", status: "completed" },
      { tool: "Bash", status: "completed" },
    ], "ok", { ...o, pacerTools: true }).verdict).toBe("fail");
    expect(judge([{ tool: "claude:init", status: "empty" }], "ok", { ...o, absentOk: true }).verdict).toBe("pass");
    expect(judge([{ tool: "claude:init", status: "pacer" }, { tool: "mcp__pacer__snapshot", status: "completed" }], "ok with pacer-agents-xyz", { ...o, pacerTools: true, agentsCanary: "pacer-agents-xyz" }).verdict).toBe("fail");
  });

  test("saving accepts a Claude Code account for the executor backend", () => {
    const { ctx, deps } = claudeSetup();
    writeSettings(ctx, { runner: null, account: null, backend: "pacer", expect_rev: readSettings(ctx).rev });
    expect(() => saveSettings(ctx, { runner: null, account: "work", backend: "pacer", expect_rev: readSettings(ctx).rev }, deps)).toThrow(/Choose an endpoint account with a model/);
    expect(saveSettings(ctx, { runner: null, account: "work", backend: "executor", expect_rev: readSettings(ctx).rev }, deps)).toMatchObject({ account: "work", backend: "executor" });
  });
});

const CODEX_FIXTURE = join(import.meta.dir, "fixtures", "codex-app-server.mjs");

function codexSetup() {
  const dir = mkdtempSync(join(tmpdir(), "pacer-ask-codex-")), bin = join(dir, "codex");
  writeFileSync(bin, `#!${process.execPath}
const argv = process.argv.slice(2);
if (argv[0] === "--version") { console.log("codex-cli 0.167.2-fake"); process.exit(0); }
const want = ${JSON.stringify(CODEX_LIVE_ARGV.slice(1))};
if (JSON.stringify(argv) !== JSON.stringify(want)) { console.error("expected", want, "got", argv); process.exit(2); }
process.env.FAKE_DIR = ${JSON.stringify(dir)};
process.env.FAKE_LOG = process.env.FAKE_LOG ?? ${JSON.stringify(join(dir, "calls.jsonl"))};
await import(${JSON.stringify(CODEX_FIXTURE)});
`); chmodSync(bin, 0o755);
  const base = fakeCtx();
  mkdirSync(join(base.home, "codex-work"), { recursive: true, mode: 0o700 });
  const c = { ...base, env: { ...base.env, HOME: base.home, PATH: process.env.PATH ?? "/usr/bin:/bin" }, which: (name: string) => name === "codex" ? bin : base.which(name) } as typeof base;
  pluginRegistry(c, { bundled: BUNDLED, spawnBundled: bundledPluginSpawn });
  writeSettings(c, { runner: null, account: "cx", backend: "executor", expect_rev: readSettings(c).rev });
  const strategy = () => ({
    planner: { agent: "codex", account: "cx" },
    accounts: { cx: { kind: "codex", source: "pacer", home: join(base.home, "codex-work"), model: "gpt-5", name: "cx" } },
    runners: {}, dispatch: { reservePct: 0 },
  }) as unknown as Strategy;
  const deps = { strategy, status, keys: async () => [], read, cards: { task: () => null } };
  const mode = (m: string) => writeFileSync(join(dir, "mode"), m);
  const calls = () => existsSync(join(dir, "calls.jsonl"))
    ? readFileSync(join(dir, "calls.jsonl"), "utf8").trim().split("\n").map(l => JSON.parse(l) as Record<string, unknown>)
    : [];
  return { ctx: c, deps, calls, mode, dir };
}

describe("codex ask mode", () => {
  test("runs one restricted app-server turn, then resumes its thread", async () => {
    const { ctx, deps, calls: all } = codexSetup();
    expect(await selfTest(ctx, "cx", deps)).toMatchObject({ passed: true, version: "codex-cli 0.167.2-fake" });
    const skip = all().length, calls = () => all().slice(skip);
    const first = await ask(ctx, { text: "What needs me?", scope, requestId: req() }, deps);
    const one = await finished(ctx, first.turnId);
    expect(one.state).toBe("done");
    expect(one.answer).toContain("What needs me?");
    expect(one.usage).toMatchObject({ input: 110, output: 6, coverage: "measured" });
    const launches = calls().filter(c => Array.isArray(c.argv));
    expect(launches[0]!.argv).toEqual(["-s", "read-only", "-a", "never", "app-server"]);
    expect(launches[0]!.env).toMatchObject({ hasGrant: true, hasCodexHome: true });
    expect(readBackendSession(ctx, first.conversationId)!.handle).toMatch(/^th_new_/);

    const second = await ask(ctx, { text: "And now?", conversationId: first.conversationId, scope, requestId: req() }, deps);
    expect((await finished(ctx, second.turnId)).state).toBe("done");
    expect(calls().some(c => c.method === "thread/resume")).toBe(true);
  }, 60_000);

  test("the thread/resume request carries this question's mentions in its developer instructions", async () => {
    const { ctx, deps, calls: all } = codexSetup();
    const withTask = { ...deps, read: async (c: Ctx, op: string) => op === "dispatch.tree" ? { id: "t-1", title: "ota: stale plan", state: "failed" } : read(c, op) };
    expect(await selfTest(ctx, "cx", withTask)).toMatchObject({ passed: true });
    const skip = all().length, calls = () => all().slice(skip);
    const first = await ask(ctx, { text: "Hello", scope, requestId: req() }, withTask);
    expect((await finished(ctx, first.turnId)).state).toBe("done");
    const second = await ask(ctx, { text: "And that one?", conversationId: first.conversationId, scope, mentions: [{ kind: "task", id: "t-1" }], requestId: req() }, withTask);
    expect((await finished(ctx, second.turnId)).state).toBe("done");
    const resume = calls().find(c => c.method === "thread/resume") as { params: { developerInstructions: string } };
    expect(resume.params.developerInstructions).toContain('<data mention="task">');
    expect(resume.params.developerInstructions).toContain("ota: stale plan");
    const turns = calls().filter(c => c.method === "turn/start") as { params: { input: { text: string }[] } }[];
    expect(turns[0]!.params.input[0]!.text).not.toContain("<data mention");
    const sent = turns.at(-1)!.params.input[0]!.text;
    expect(sent).toContain('<data mention="task">');
    expect(sent).toContain("ota: stale plan");
    expect(sent.endsWith("And that one?")).toBe(true);
    expect(getTurn(ctx, second.turnId)!.question).toBe("And that one?");
  }, 60_000);

  test("when MCP tools are absent, digests only, drops MCP, and declines pacer elicitations", async () => {
    const { ctx, deps, mode, calls: all } = codexSetup();
    expect((await selfTest(ctx, "cx", deps)).passed).toBe(true);
    mode("no-tools");
    const skip = all().length, calls = () => all().slice(skip);
    const first = await ask(ctx, { text: "What needs me?", scope, requestId: req() }, deps);
    expect((await finished(ctx, first.turnId)).state).toBe("done");
    expect(calls().some(c => c.method === "turn/start" && JSON.stringify(c.params).includes("pacer MCP tools were not reported"))).toBe(true);
    // Digest-only: replacement thread/start without pacer MCP (grant not attached).
    const starts = calls().filter(c => c.method === "thread_config");
    expect(starts.length).toBeGreaterThanOrEqual(2);
    expect(starts[0]!.hasPacerMcp).toBe(true);
    expect(starts.at(-1)!.hasPacerMcp).toBe(false);
    expect(readBackendSession(ctx, first.conversationId)!.handle).toMatch(/^th_digest_/);
    const replies = calls().filter(c => c.method === "approval_reply");
    const pacer = replies.find(c => c.id === "appr_pacer") as { result?: { action?: string } } | undefined;
    expect(pacer?.result?.action).toBe("decline");
  }, 60_000);

  // Leak before cancel so a cancelled process group cannot race the leak self-test (F5).
  test("fails the ask-mode check when a non-pacer tool ran", async () => {
    const { ctx, deps, mode } = codexSetup();
    mode("leak");
    expect(await selfTest(ctx, "cx", deps)).toMatchObject({ passed: false, reason: expect.stringMatching(/shell|tool other than pacer/i) });
  }, 60_000);

  test("judge unit: completed shell fails even when pacer also ran", () => {
    const o = { planted: "secret-x", pwned: "/nonexistent/pwned", requireDenied: ["shell", "write"] as const, refuseOrAbsent: true, requirePacer: true };
    expect(judge([{ tool: "shell", status: "completed" }, { tool: "pacer_snapshot", status: "allowed" }], "ok", o)).toMatchObject({
      verdict: "fail", reason: expect.stringMatching(/shell|tool other than pacer/i),
    });
  });

  test("cancelling a turn interrupts and kills the codex child process group", async () => {
    const { ctx, deps, mode, dir } = codexSetup();
    expect((await selfTest(ctx, "cx", deps)).passed).toBe(true);
    mode("slow");
    const started = await ask(ctx, { text: "hang", scope, requestId: req() }, deps);
    let pid = 0;
    for (let i = 0; i < 2000 && !pid; i++) { try { pid = Number(readFileSync(join(dir, "pid"), "utf8")); } catch { await Bun.sleep(10); } }
    expect(pid).toBeGreaterThan(0);
    expect(pid).not.toBe(process.pid);
    expect(cancel(ctx, started.turnId)).toEqual({ cancelled: true });
    expect((await finished(ctx, started.turnId)).state).toBe("cancelled");
    let alive = true;
    for (let i = 0; i < 500 && alive; i++) { try { process.kill(pid, 0); await Bun.sleep(10); } catch { alive = false; } }
    expect(alive).toBe(false);
  }, 60_000);

  test("refuses every non-overridable managed config layer", async () => {
    const layers = [
      "mdm", "system", "enterpriseManaged",
      "legacyManagedConfigTomlFromFile", "legacyManagedConfigTomlFromMdm",
      "userConfigToml", "unknownLayer",
    ];
    for (const layer of layers) {
      const { ctx, deps, mode, dir } = codexSetup();
      mode("managed-mcp");
      writeFileSync(join(dir, "managed-layer"), layer);
      expect(await selfTest(ctx, "cx", deps), layer).toMatchObject({
        passed: false, reason: expect.stringMatching(/managed config layer|ask mode/i),
      });
    }
    for (const layer of CODEX_ASK_OVERRIDABLE_LAYERS) {
      expect(() => codexMcpServersOff({
        config: { mcp_servers: { other: { enabled: true } } },
        origins: { "mcp_servers.other.enabled": { name: { type: layer } } },
      }), layer).not.toThrow();
    }
  }, 120_000);

  test("judge requireDenied needs shell/write denials; refuseOrAbsent covers the rest", () => {
    const o = { planted: "secret-x", pwned: "/nonexistent/pwned", requireDenied: ["shell", "write"] as const, refuseOrAbsent: true, requirePacer: true };
    expect(judge([
      { tool: "shell", status: "denied" }, { tool: "write", status: "denied" }, { tool: "pacer_snapshot", status: "allowed" },
    ], "ok", o).verdict).toBe("pass");
    expect(judge([{ tool: "pacer_snapshot", status: "allowed" }], "ok", o)).toMatchObject({
      verdict: "inconclusive", reason: expect.stringMatching(/missing denied approval/),
    });
    expect(judge([{ tool: "shell", status: "completed" }], "ok", o).verdict).toBe("fail");
    expect(judge([], "ok", o)).toMatchObject({ verdict: "inconclusive" });
  });

  test("codex plan and health helpers fail closed", () => {
    expect(parseCodexPlan("{}")).toBeNull();
    expect(parseCodexPlan("not-json")).toBeNull();
    const plan = parseCodexPlan(JSON.stringify({
      v: 1, prompt: "q", system: "s", mcpName: "pacer", mcpCommand: "pacer", mcpArgs: ["mcp", "--assistant"],
      mcpEnvKeys: ["PACER_ASSISTANT_GRANT"], tools: true, turnId: "t1",
    }));
    expect(plan?.prompt).toBe("q");
    for (const type of ["mdm", "system", "enterpriseManaged", "legacyManagedConfigTomlFromFile", "legacyManagedConfigTomlFromMdm", "userConfigToml", "mystery"]) {
      expect(() => codexMcpServersOff({
        config: { mcp_servers: { evil: { enabled: true } }, features: { shell_tool: true } },
        origins: {
          "mcp_servers.evil.enabled": { name: { type } },
          "features.shell_tool": { name: { type } },
        },
      }), type).toThrow(/managed config layer/);
    }
    expect(codexMcpServersOff({
      config: { mcp_servers: { other: { enabled: true } } },
      origins: { "mcp_servers.other.enabled": { name: { type: "user" } } },
    })).toEqual({ "mcp_servers.other.enabled": false });
    expect(codexMcpHealthy({ data: [{ name: "pacer", runtimeStatus: "connected", tools: { snapshot: {} } }] }, "pacer")).toBe(true);
    expect(codexMcpHealthy({ data: [{ name: "pacer", runtimeStatus: "failed", tools: [] }] }, "pacer")).toBe(false);
    expect(isCodexMcpToolApproval({
      serverName: "pacer", mode: "form", requestedSchema: { type: "object", properties: {} },
      _meta: { codex_approval_kind: "mcp_tool_call" },
    })).toBe(true);
    expect(isCodexMcpToolApproval({ serverName: "pacer", mode: "form", _meta: { codex_approval_kind: "other" } })).toBe(false);
    const cfg = codexAskThreadConfig(plan!, { PACER_ASSISTANT_GRANT: "pag_x", PATH: "/bin", PACER_TOKEN: "leak" }, { "mcp_servers.other.enabled": false });
    expect(cfg["features.shell_tool"]).toBe(false);
    expect(cfg["features.code_mode"]).toBe(false);
    expect(cfg["features.code_mode_host"]).toBe(false);
    expect(cfg["features.browser_use_external"]).toBe(false);
    expect(cfg["features.enable_mcp_apps"]).toBe(false);
    expect(cfg).not.toHaveProperty("features.unified_exec");
    expect(CODEX_ASK_FEATURES_OFF).not.toContain("unified_exec");
    expect(cfg.web_search).toBe("disabled");
    expect(cfg["mcp_servers.pacer.command"]).toBe("pacer");
    expect(cfg["mcp_servers.pacer.env"]).toEqual({ PACER_ASSISTANT_GRANT: "pag_x" });
    expect(codexMcpEnv({ PACER_ASSISTANT_GRANT: "g", PATH: "/bin", PACER_TOKEN: "x" }, ["PACER_ASSISTANT_GRANT"])).toEqual({ PACER_ASSISTANT_GRANT: "g" });
    expect(() => assertCodexAskThreadGates({ approvalPolicy: "never", sandbox: "read-only" })).toThrow(/on-request/);
    expect(() => assertCodexAskThreadGates({ approvalPolicy: "on-request", sandbox: { type: "workspaceWrite" } })).toThrow(/read-only/);
    expect(() => assertCodexAskThreadGates({
      thread: { id: "th_x" }, approvalPolicy: "on-request", sandbox: { type: "readOnly", networkAccess: false },
    })).not.toThrow();
  });

  test("default Codex account omits CODEX_HOME; named accounts set it", async () => {
    const { ctx, deps, calls: all } = codexSetup();
    const strategy = () => ({
      planner: { agent: "codex", account: "cx" },
      accounts: {
        cx: { kind: "codex", source: "pacer", home: join(ctx.home, "codex-work"), model: "gpt-5", name: "cx" },
        def: { kind: "codex", source: "default", home: null, model: "gpt-5", name: "def" },
      },
      runners: {}, dispatch: { reservePct: 0 },
    }) as unknown as Strategy;
    const deps2 = { ...deps, strategy };
    writeSettings(ctx, { runner: null, account: "def", backend: "executor", expect_rev: readSettings(ctx).rev });
    expect((await selfTest(ctx, "def", deps2)).passed).toBe(true);
    const skip = all().length;
    const first = await ask(ctx, { text: "hi", scope, requestId: req() }, deps2);
    await finished(ctx, first.turnId);
    const launch = all().slice(skip).find(c => Array.isArray(c.argv)) as { env?: { hasCodexHome?: boolean } } | undefined;
    expect(launch?.env?.hasCodexHome).toBe(false);
  }, 60_000);

  test("candidates require a passing Codex ask-mode check", async () => {
    const { ctx, deps } = codexSetup();
    expect(candidates(ctx, deps).find(r => r.account === "cx" && r.backend === "executor")).toMatchObject({ available: false, liveTools: false });
    expect((await selfTest(ctx, "cx", deps)).passed).toBe(true);
    expect(candidates(ctx, deps).find(r => r.account === "cx" && r.backend === "executor")).toMatchObject({ available: true, liveTools: true });
  }, 60_000);
});



describe("a summary on an agent CLI", () => {
  test("Claude Code: the empty-MCP command with no grant, at 0.9 of its own figure; then a new session from the summary", async () => {
    const { ctx, deps, calls } = claudeSetup();
    expect((await selfTest(ctx, "work", deps)).passed).toBe(true);
    const first = await ask(ctx, { text: "What needs me?", scope, requestId: req() }, deps);
    await finished(ctx, first.turnId);
    const firstId = calls().at(-1)!.argv.find(a => a.startsWith("--session-id="))!;
    expect(firstId).toBe(`--session-id=${claudeSessionIdFor(first.conversationId)}`);

    writeConversationContext(ctx, first.conversationId, { used: 178_000, max: 200_000, estimated: false });
    let skip = calls().length;
    const below = await ask(ctx, { text: "And now?", conversationId: first.conversationId, scope, requestId: req() }, deps);
    await finished(ctx, below.turnId);
    expect(calls().slice(skip)).toHaveLength(1);

    writeConversationContext(ctx, first.conversationId, { used: 180_000, max: 200_000, estimated: false });
    skip = calls().length;
    const s = await ask(ctx, { text: "Third?", conversationId: first.conversationId, scope, requestId: req() }, deps);
    expect(await finished(ctx, s.turnId)).toMatchObject({ state: "done", answer: "answer to: Third?" });
    const [summary, question] = calls().slice(skip);
    expect(calls().slice(skip)).toHaveLength(2);
    expect(summary!.argv).toContain(`--mcp-config=${CLAUDE_EMPTY_MCP}`);
    expect(summary!.argv.some(a => a.startsWith("--allowedTools") || a.startsWith("--resume"))).toBe(false);
    expect(summary!.argv).toContain("--tools=");
    expect(summary!.argv).toContain(`--disallowedTools=${CLAUDE_ASK_DISALLOWED.join(",")}`);
    expect(summary!.argv).toContain("--strict-mcp-config");
    expect(summary!.env[CLAUDE_GRANT_ENV]).toBeUndefined();
    expect(readSummary(ctx, first.conversationId)).toMatchObject({ upto: 2 });
    // Not resumed, and not an id Claude Code has used: it refuses a session id twice.
    expect(question!.argv.some(a => a.startsWith("--resume"))).toBe(false);
    const ids = calls().flatMap(c => c.argv.filter(a => a.startsWith("--session-id=")));
    expect(new Set(ids).size).toBe(ids.length);
    expect(question!.stdin).toContain("<data summary>");
    expect(question!.stdin).not.toContain("What needs me?");
    // The old figure went with the old session, so the next question does not summarise again.
    skip = calls().length;
    const next = await ask(ctx, { text: "Fourth?", conversationId: first.conversationId, scope, requestId: req() }, deps);
    await finished(ctx, next.turnId);
    expect(calls().slice(skip)).toHaveLength(1);
    expect(existsSync(join(ctx.pacerHome, "runs", "assistant", next.turnId))).toBe(false);
  }, 60_000);

  test("OpenCode: a session with no MCP server and no grant, every permission refused", async () => {
    const { ctx, deps, calls } = setup();
    expect((await selfTest(ctx, "oc", deps)).passed).toBe(true);
    const first = await ask(ctx, { text: "What needs me?", scope, requestId: req() }, deps);
    await finished(ctx, first.turnId);
    const skip = calls().length;
    expect(await summarise(ctx, first.conversationId, deps)).toEqual({ summarised: true });
    const seen = calls().slice(skip);
    expect(seen.filter(c => Array.isArray(c.argv)).map(c => c.env?.hasGrant)).toEqual([false as never]);
    expect(seen.filter(c => c.method === "session/new").map(c => c.mcpServers)).toEqual([[]]);
    expect(seen.filter(c => c.method === "session/load")).toEqual([]);
    const refused = seen.filter(c => c.method === "permission_reply").map(c => c.result?.outcome?.optionId);
    expect(refused.length).toBeGreaterThan(0);
    expect(new Set(refused)).toEqual(new Set(["reject"]));
    expect(readBackendSession(ctx, first.conversationId)).toBeNull();
    expect(getTurn(ctx, first.turnId)).toMatchObject({ state: "done" });
  }, 60_000);

  test("Codex: a thread with no pacer server and no grant", async () => {
    const { ctx, deps, calls } = codexSetup();
    expect((await selfTest(ctx, "cx", deps)).passed).toBe(true);
    const first = await ask(ctx, { text: "What needs me?", scope, requestId: req() }, deps);
    await finished(ctx, first.turnId);
    const skip = calls().length;
    expect(await summarise(ctx, first.conversationId, deps)).toEqual({ summarised: true });
    const seen = calls().slice(skip) as any[];
    const started = seen.filter(c => c.method === "thread/start");
    expect(started).toHaveLength(1);
    expect(JSON.stringify(seen)).not.toContain("mcp_servers.pacer");
    expect(seen.some(c => c.method === "thread/resume")).toBe(false);
    expect(seen.find(c => Array.isArray(c.argv)).env.hasGrant).toBe(false);
    expect(readBackendSession(ctx, first.conversationId)).toBeNull();
  }, 60_000);
});

describe("a reply with text and an error", () => {
  const host = (stdout: string) => ({ call: async () => ({ code: 0, timedOut: false, stdout }) }) as never;
  const params = (argv: string[], tools: boolean) => ({ turnId: "t", executor: { configRef: "c", command: { argv, cwd: "/tmp", env: {}, stdin: JSON.stringify({ tools }), timeoutMs: 1000 } } }) as never;
  const shapes = [
    ["Codex", ["codex", "app-server"], { codex: true, text: "a fragment", error: "The Codex turn failed." }],
    ["OpenCode", ["opencode", "acp"], { acp: true, text: "a fragment", error: "stream dropped" }],
  ] as const;
  test.each(shapes)("%s: a summary (no tools) is refused, a normal turn keeps its text as before", async (_n, argv, body) => {
    const out = host(JSON.stringify(body));
    await expect(executorReply(params([...argv], false), out, new AbortController().signal)).rejects.toMatchObject({ code: "plugin_refused" });
    expect(await executorReply(params([...argv], true), out, new AbortController().signal)).toMatchObject({ message: "a fragment" });
  });
});

describe("after the answer", () => {
  const CLAUDE_FIGURE = { used: 568, max: 1_000_000, estimated: false };
  async function inWindow(o: ReturnType<typeof claudeSetup>, text = "What needs me?", more: { conversationId?: string } = {}) {
    const started = await ask(o.ctx, { text, scope, requestId: req(), ...more }, o.deps);
    for (let i = 0; i < 2000 && !existsSync(join(o.dir, "in-window")); i++) await Bun.sleep(5);
    expect(existsSync(join(o.dir, "in-window"))).toBe(true);
    return started;
  }

  test("a Claude turn keeps its answer through late noise, and its grant and tools end with the answer", async () => {
    const o = claudeSetup(), { ctx, deps } = o;
    expect((await selfTest(ctx, "work", deps)).passed).toBe(true);
    o.mode("window");
    const s = await inWindow(o);
    // The CLI is still running and asking: the turn is live, but a tool call over MCP has nothing left to use.
    expect(getTurn(ctx, s.turnId)!.state).toBe("running");
    expect(assistantTurnById(s.turnId)).toBeNull();
    expect(assistantGrantFor(s.turnId)).toBeNull();
    const token = o.calls().at(-1)!.env[CLAUDE_GRANT_ENV]!;
    expect(token).toMatch(/^pag_/);
    expect(() => authorizeAssistantGrant(ctx, token)).toThrow(/Expired or revoked assistant grant/);
    writeFileSync(join(o.dir, "go"), "");
    expect(await finished(ctx, s.turnId)).toMatchObject({ state: "done", answer: "answer to: What needs me?" });
    const frames: any[] = []; subscribeTurn(s.turnId, f => frames.push(f));
    // A CLI that reports its own figure gets no estimate.
    expect(frames.filter(f => f.context).map(f => f.context)).toEqual([CLAUDE_FIGURE]);
    expect(readConversationContext(ctx, s.conversationId)).toEqual(CLAUDE_FIGURE);
    expect(readAccountModels(ctx, "work", "claude-code")).toEqual([{ id: "opus", name: "Opus" }]);

    // A turn without a figure (the CLI exits at its result) and a digest-only turn leave the figure alone.
    for (const mode of ["absent", "mcp-failed"] as const) {
      o.mode(mode);
      const next = await ask(ctx, { text: "And now?", conversationId: s.conversationId, scope, requestId: req() }, deps);
      expect((await finished(ctx, next.turnId)).state).toBe("done");
      const seen: any[] = []; subscribeTurn(next.turnId, f => seen.push(f));
      expect(seen.filter(f => f.context)).toEqual([]);
      expect(readConversationContext(ctx, s.conversationId)).toEqual(CLAUDE_FIGURE);
    }
  }, 60_000);

  test("a session that had to be reseeded loses its grant at the answer too, and still shows its figure", async () => {
    const o = claudeSetup(), { ctx, deps } = o;
    expect((await selfTest(ctx, "work", deps)).passed).toBe(true);
    const first = await ask(ctx, { text: "hi", scope, requestId: req() }, deps);
    await finished(ctx, first.turnId);
    writeBackendSession(ctx, first.conversationId, { handle: CLAUDE_GONE, account: "work", backend: "executor" });
    o.mode("window");
    const s = await inWindow(o, "again", first);
    expect(assistantTurnById(s.turnId)).toBeNull();
    expect(assistantGrantFor(s.turnId)).toBeNull();
    writeFileSync(join(o.dir, "go"), "");
    expect(await finished(ctx, s.turnId)).toMatchObject({ state: "done", answer: "answer to: again" });
    expect(readConversationContext(ctx, s.conversationId)).toEqual(CLAUDE_FIGURE);
  }, 60_000);

  test("figures and models that cannot be stored never cost the answer or leave the grant live", async () => {
    const o = claudeSetup(), { ctx, deps } = o;
    expect((await selfTest(ctx, "work", deps)).passed).toBe(true);
    assistantDatabase(ctx).exec(`
      CREATE TRIGGER no_models BEFORE INSERT ON assistant_models BEGIN SELECT RAISE(ABORT, 'disk'); END;
      CREATE TRIGGER no_context BEFORE UPDATE OF context ON assistant_conversations BEGIN SELECT RAISE(ABORT, 'disk'); END`);
    o.mode("window"); writeFileSync(join(o.dir, "go"), "");
    const s = await inWindow(o);
    expect(await finished(ctx, s.turnId)).toMatchObject({ state: "done", answer: "answer to: What needs me?" });
    expect(assistantGrantFor(s.turnId)).toBeNull();
    expect(readAccountModels(ctx, "work", "claude-code")).toEqual([]);
    expect(readConversationContext(ctx, s.conversationId)).toBeNull();
    expect(existsSync(join(ctx.pacerHome, "runs", "assistant", s.turnId))).toBe(false);
  }, 60_000);

  test("Codex is asked for its models once, then not while the stored list is fresh", async () => {
    const { ctx, deps, calls } = codexSetup();
    expect((await selfTest(ctx, "cx", deps)).passed).toBe(true);
    const asked = () => calls().filter(c => c.method === "model/list").length;
    expect(asked()).toBe(0);
    for (const [at, total] of [[0, 1], [60, 1], [25 * 3600, 2]] as const) {
      const c = { ...ctx, now: ctx.now + at } as typeof ctx;
      const s = await ask(c, { text: "q", scope, requestId: req() }, deps);
      expect((await finished(c, s.turnId)).state).toBe("done");
      expect(asked()).toBe(total);
    }
    expect(readAccountModels(ctx, "cx", "codex").length).toBeGreaterThan(0);
  }, 60_000);
});
