import { afterEach, expect, test } from "bun:test";
import { z } from "zod";
import { chmodSync, mkdirSync, symlinkSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { callOp } from "../src/api/ops";
import { pluginRegistry, shutdownPlugins } from "../src/plugins";
import {
  AGENT_SKILL_BODY_MAX_BYTES, AGENT_SKILLS_MAX, PLUGIN_CONTRIBUTION_MAX, PLUGIN_MCP_NAME_MAX,
  EXTENSION_METHODS, EXTENSION_POINTS, PLUGIN_PROTOCOL_VERSION, installedSkillName, manifestSchema, methodPoint,
  canvasCheckParams, canvasCheckResult, commandRunParams, commandRunResult, mcpToolCallParams, mcpToolCallResult,
  agentSkillBodyFits, PLANNER_SKILLS_SERIALIZED_MAX_BYTES, TOOL_OUTPUT_FIELD_MAX_BYTES, TOOL_RESULT_MAX_BYTES, CANVAS_CHECK_DEADLINE_MS, CANVAS_FINDINGS_MAX, CANVAS_FINDING_MESSAGE_MAX,
} from "../src/plugins/protocol";
import { plannerInstallParams } from "../src/plugins/planner-protocol";
import { fakeCtx, tmpDir } from "./helpers";

const base = { id: "fx-contrib", version: "1.0.0", publisher: "test", host: ">=1.13.0" };
const tool = (name: string) => ({ name, description: "Does a thing", inputSchema: { type: "object" } });
const command = (name: string) => ({ name, summary: "Does a thing" });
const manifest = (contributes: Record<string, unknown>, extra: Record<string, unknown> = {}) => ({ ...base, contributes, ...extra });
const issues = (m: unknown) => { const r = manifestSchema.safeParse(m); return r.success ? [] : r.error.issues.map(i => `${i.path.join(".")}: ${i.message}`); };
const names = (n: number, prefix = "t") => Array.from({ length: n }, (_, i) => `${prefix}${String(i).padStart(2, "0")}`);

test("protocol 1.13.0 adds four contributions and three methods", () => {
  expect(PLUGIN_PROTOCOL_VERSION).toBe("1.13.0");
  for (const point of ["mcpTools", "commands", "canvasCheck", "agentSkill"]) expect(EXTENSION_POINTS as readonly string[]).toContain(point);
  expect(Object.keys(EXTENSION_METHODS)).toEqual(expect.arrayContaining(["mcpTool.call", "command.run", "canvas.check"]));
  expect(EXTENSION_METHODS["canvas.check"]!.deadlineMs).toBe(CANVAS_CHECK_DEADLINE_MS);
  expect(CANVAS_CHECK_DEADLINE_MS).toBe(10_000);
  // The manifest key differs from the method's first segment; the host must map, not split.
  expect(methodPoint("mcpTool.call")).toBe("mcpTools");
  expect(methodPoint("command.run")).toBe("commands");
  expect(methodPoint("canvas.check")).toBe("canvasCheck");
  expect(methodPoint("workflow.definitions")).toBe("workflow");
});

test("each new contribution needs host >=1.13.0", () => {
  const cases: Record<string, unknown> = {
    mcpTools: [tool("echo")], commands: [command("echo")],
    canvasCheck: { kind: { id: "design", title: "Design" } },
    agentSkill: { skills: [{ name: "design", description: "Design skill", file: "skills/design.md" }] },
  };
  for (const [point, value] of Object.entries(cases)) {
    expect(manifestSchema.safeParse(manifest({ [point]: value })).success).toBe(true);
    for (const host of [">=1.12.0", "^1.12", "^1", "*", ">=1.12.9"]) {
      const found = issues(manifest({ [point]: value }, { host }));
      expect(found.some(i => i.startsWith("host:") && i.includes(`contributes.${point} sets host to >=1.13.0`))).toBe(true);
    }
  }
});

test("tool and command names follow the plugin id grammar with no underscore", () => {
  for (const point of ["mcpTools", "commands"] as const) {
    const make = (name: string) => manifest({ [point]: [point === "mcpTools" ? tool(name) : command(name)] });
    for (const good of ["echo", "system-read", "a1", "0x"]) expect(manifestSchema.safeParse(make(good)).success).toBe(true);
    for (const bad of ["a_b", "Echo", "a", "-lead", "x".repeat(65), "has space", "dot.name", ""]) expect(manifestSchema.safeParse(make(bad)).success).toBe(false);
  }
  expect(issues(manifest({ mcpTools: [tool("echo"), tool("echo")] })).some(i => /duplicate/i.test(i))).toBe(true);
  expect(issues(manifest({ commands: [command("echo"), command("echo")] })).some(i => /duplicate/i.test(i))).toBe(true);
});

test("at most 24 tools and 24 commands", () => {
  expect(PLUGIN_CONTRIBUTION_MAX).toBe(24);
  expect(manifestSchema.safeParse(manifest({ mcpTools: names(24).map(tool) })).success).toBe(true);
  expect(manifestSchema.safeParse(manifest({ mcpTools: names(25).map(tool) })).success).toBe(false);
  expect(manifestSchema.safeParse(manifest({ commands: names(24).map(command) })).success).toBe(true);
  expect(manifestSchema.safeParse(manifest({ commands: names(25).map(command) })).success).toBe(false);
});

test("the MCP name plugin__<id>__<tool> is at most 64 characters", () => {
  expect(PLUGIN_MCP_NAME_MAX).toBe(64);
  const id = "p".repeat(40);
  // "plugin__" (8) + 40 + "__" (2) + tool
  const fits = "t".repeat(PLUGIN_MCP_NAME_MAX - 8 - 40 - 2);
  expect(`plugin__${id}__${fits}`.length).toBe(64);
  expect(manifestSchema.safeParse(manifest({ mcpTools: [tool(fits)] }, { id })).success).toBe(true);
  const over = manifestSchema.safeParse(manifest({ mcpTools: [tool(`${fits}t`)] }, { id }));
  expect(over.success).toBe(false);
  if (!over.success) expect(over.error.issues.some(i => i.path.join(".") === "contributes.mcpTools.0.name" && /64/.test(i.message))).toBe(true);
  // Commands have no MCP name, so the length rule does not apply to them.
  expect(manifestSchema.safeParse(manifest({ commands: [command("t".repeat(60))] }, { id })).success).toBe(true);
});

test("tool and command fields are bounded and strict", () => {
  expect(manifestSchema.safeParse(manifest({ mcpTools: [{ ...tool("echo"), description: "x".repeat(1024) }] })).success).toBe(true);
  expect(manifestSchema.safeParse(manifest({ mcpTools: [{ ...tool("echo"), description: "x".repeat(1025) }] })).success).toBe(false);
  expect(manifestSchema.safeParse(manifest({ mcpTools: [{ ...tool("echo"), description: "" }] })).success).toBe(false);
  expect(manifestSchema.safeParse(manifest({ mcpTools: [{ ...tool("echo"), extra: 1 }] })).success).toBe(false);
  expect(manifestSchema.safeParse(manifest({ mcpTools: [{ name: "echo", description: "d" }] })).success).toBe(false);
  expect(manifestSchema.safeParse(manifest({ mcpTools: [{ ...tool("echo"), inputSchema: { type: "object", pad: "x".repeat(40_000) } }] })).success).toBe(false);
  expect(manifestSchema.safeParse(manifest({ commands: [{ ...command("echo"), summary: "x".repeat(257) }] })).success).toBe(false);
  expect(manifestSchema.safeParse(manifest({ commands: [{ ...command("echo"), extra: 1 }] })).success).toBe(false);
  expect(manifestSchema.safeParse(manifest({ commands: [{ ...command("echo"), args: { type: "object" } }] })).success).toBe(false);
  expect(manifestSchema.safeParse(manifest({ mcpTools: { echo: tool("echo") } })).success).toBe(false);
});

test("agentSkill declares at most four skills with grammar names and a bundle-relative file", () => {
  const skill = (name: string, file = "skills/a.md") => ({ name, description: "Does a thing", file });
  const make = (skills: unknown[]) => manifest({ agentSkill: { skills } });
  expect(AGENT_SKILLS_MAX).toBe(4);
  expect(manifestSchema.safeParse(make(names(4, "s").map(n => skill(n)))).success).toBe(true);
  expect(manifestSchema.safeParse(make(names(5, "s").map(n => skill(n)))).success).toBe(false);
  expect(manifestSchema.safeParse(make([])).success).toBe(false);
  expect(manifestSchema.safeParse(make([skill("a_b")])).success).toBe(false);
  expect(manifestSchema.safeParse(make([skill("Design")])).success).toBe(false);
  expect(issues(make([skill("dup"), skill("dup", "b.md")])).some(i => /duplicate/i.test(i))).toBe(true);
  for (const file of ["/etc/passwd", "../x.md", "a/../../x.md", "a\\b.md", "", "x".repeat(257), "a\0b.md", "a\nb.md", "a\u001b[31m.md", "a\u202eb.md", "a\u2066b.md", "a\u0085b.md", "a\u200fb.md", "a\u007fb.md"]) expect(manifestSchema.safeParse(make([skill("ok", file)])).success).toBe(false);
  const declared = { mcpTools: [tool("check"), tool("system-read")] };
  // A skill's `tools` was never read by anything: the manifest refuses it as an unknown field.
  expect(manifestSchema.safeParse(manifest({ ...declared, agentSkill: { skills: [{ ...skill("ok"), tools: ["check"] }] } })).success).toBe(false);
  expect(manifestSchema.safeParse(make([{ ...skill("ok"), body: "inline" }])).success).toBe(false);
  expect(manifestSchema.safeParse(manifest({ agentSkill: {} })).success).toBe(false);
  // The installed name is <plugin>-<skill>, or the plugin id when the names match, and stays within 64 characters.
  expect(installedSkillName("pacer-design", "design")).toBe("pacer-design-design");
  expect(installedSkillName("pacer-design", "pacer-design")).toBe("pacer-design");
  expect(issues(manifest({ agentSkill: { skills: [skill("s".repeat(40))] } }, { id: "p".repeat(40) })).some(i => /64/.test(i))).toBe(true);
});

test("the skill body limit is a named constant checked in bytes", () => {
  expect(AGENT_SKILL_BODY_MAX_BYTES).toBe(32 * 1024);
  expect(agentSkillBodyFits("x".repeat(AGENT_SKILL_BODY_MAX_BYTES))).toBe(true);
  expect(agentSkillBodyFits("x".repeat(AGENT_SKILL_BODY_MAX_BYTES + 1))).toBe(false);
  // 3-byte characters: under the character limit, over the byte limit.
  expect(agentSkillBodyFits("€".repeat(AGENT_SKILL_BODY_MAX_BYTES / 3 + 1))).toBe(false);
});

test("canvasCheck declares one kind", () => {
  const make = (canvasCheck: unknown, extra: Record<string, unknown> = {}) => manifest({ canvasCheck, ...extra });
  expect(manifestSchema.safeParse(make({ kind: { id: "design", title: "Design" } })).success).toBe(true);
  expect(manifestSchema.safeParse(make({ kind: { id: "design", title: "Design", startWorkflow: "fx-contrib/feature", handoffTool: "handoff" } }, { mcpTools: [tool("handoff")] })).success).toBe(true);
  for (const bad of [{}, { kind: { id: "de_sign", title: "Design" } }, { kind: { id: "design" } }, { kind: { id: "design", title: "" } },
    { kind: { id: "design", title: "x".repeat(65) } }, { kind: { id: "design", title: "Design", handoffTool: "bad_tool" } },
    { kind: { id: "design", title: "Design", extra: 1 } }, { kind: { id: "design", title: "Design" }, extra: 1 }])
    expect(manifestSchema.safeParse(make(bad)).success).toBe(false);
});

test("mcpTool.call and command.run are strict and bounded", () => {
  const caller = { kind: "planner" as const };
  expect(mcpToolCallParams.safeParse({ name: "echo", input: { a: 1 }, caller }).success).toBe(true);
  expect(mcpToolCallParams.safeParse({ name: "echo", input: null, caller: { kind: "executor", taskId: "t1", workdir: "/w", repo: "/r" } }).success).toBe(true);
  for (const bad of [{ name: "e_cho", input: {}, caller }, { name: "echo", input: {}, caller: { kind: "robot" } }, { name: "echo", input: {} },
    { name: "echo", input: {}, caller, extra: 1 }, { name: "echo", input: {}, caller: { kind: "user", extra: 1 } },
    { name: "echo", input: { pad: "x".repeat(300_000) }, caller }])
    expect(mcpToolCallParams.safeParse(bad).success).toBe(false);
  expect(mcpToolCallResult.safeParse({ content: [{ type: "text", text: "ok" }], isError: false }).success).toBe(true);
  for (const bad of [{ content: "ok", isError: false }, { content: [{ type: "image", data: "x" }], isError: false }, { content: [], isError: "no" },
    { content: [{ type: "text", text: "x".repeat(300_000) }], isError: false }, { content: Array.from({ length: 33 }, () => ({ type: "text", text: "x" })), isError: false }])
    expect(mcpToolCallResult.safeParse(bad).success).toBe(false);

  expect(commandRunParams.safeParse({ name: "echo", argv: ["a", "b"], caller }).success).toBe(true);
  expect(commandRunParams.safeParse({ name: "echo", argv: [], stdin: "x", caller }).success).toBe(true);
  for (const bad of [{ name: "echo", argv: "a b", caller }, { name: "echo", argv: ["a\0"], caller }, { name: "echo", argv: Array.from({ length: 65 }, () => "a"), caller },
    { name: "echo", argv: ["x".repeat(4097)], caller }, { name: "echo", argv: [], stdin: "x".repeat(300_000), caller }, { name: "echo", argv: [] }, { name: "echo", argv: [], caller, extra: 1 }])
    expect(commandRunParams.safeParse(bad).success).toBe(false);
  expect(commandRunResult.safeParse({ stdout: "out", stderr: "", exitCode: 0 }).success).toBe(true);
  for (const bad of [{ stdout: "x", stderr: "", exitCode: 256 }, { stdout: "x", stderr: "", exitCode: 1.5 }, { stdout: "x".repeat(300_000), stderr: "", exitCode: 0 }, { stdout: "x", stderr: "" }])
    expect(commandRunResult.safeParse(bad).success).toBe(false);
});

test("canvas.check params carry one report per viewport and theme; findings are bounded", () => {
  const params = {
    project: { id: "cnv_abcdefghij", name: "Site", kind: "design" },
    board: { id: "home", file: "home.html", viewport: "phone" },
    hash: "sha256:abc", projectPath: "/p", boardPath: "/p/home.html", assetsPath: "/p/assets",
    reports: [{ path: "/r/1.json", viewport: "phone", theme: "light" }, { path: "/r/2.json", viewport: "phone", theme: "dark" }],
  };
  expect(canvasCheckParams.safeParse(params).success).toBe(true);
  expect(canvasCheckParams.safeParse({ ...params, assetsPath: null, reports: [] }).success).toBe(true);
  expect(canvasCheckParams.safeParse({ project: { id: "cnv_abcdefghij", name: "Site" }, board: { id: "home", file: "home.html" }, hash: "h", projectPath: "/p", boardPath: "/p/home.html", assetsPath: null, reports: [] }).success).toBe(true);
  for (const bad of [{ ...params, reports: [{ path: "/r", viewport: "watch", theme: "light" }] }, { ...params, reports: [{ path: "/r", viewport: "phone", theme: "sepia" }] },
    { ...params, reports: [{ path: "/r", viewport: "phone" }] }, { ...params, reports: Array.from({ length: 13 }, () => params.reports[0]) },
    { ...params, extra: 1 }, { ...params, boardPath: undefined }, { ...params, reportPath: "/r" }])
    expect(canvasCheckParams.safeParse(bad).success).toBe(false);

  const finding = { rule: "token.color", severity: "block", message: "raw colour", selector: "main > p:nth-child(2)" };
  expect(canvasCheckResult.safeParse({ findings: [finding] }).success).toBe(true);
  expect(canvasCheckResult.safeParse({ findings: [{ rule: "r", severity: "info", message: "m" }] }).success).toBe(true);
  expect(CANVAS_FINDINGS_MAX).toBe(200);
  expect(CANVAS_FINDING_MESSAGE_MAX).toBe(500);
  expect(canvasCheckResult.safeParse({ findings: Array.from({ length: 200 }, () => finding) }).success).toBe(true);
  expect(canvasCheckResult.safeParse({ findings: Array.from({ length: 201 }, () => finding) }).success).toBe(false);
  expect(canvasCheckResult.safeParse({ findings: [{ ...finding, message: "x".repeat(500) }] }).success).toBe(true);
  for (const bad of [{ ...finding, message: "x".repeat(501) }, { ...finding, message: "" }, { ...finding, severity: "error" }, { ...finding, rule: "" }, { ...finding, extra: 1 }, { ...finding, selector: "x".repeat(1025) }])
    expect(canvasCheckResult.safeParse({ findings: [bad] }).success).toBe(false);
  expect(canvasCheckResult.safeParse({}).success).toBe(false);
});

test("planner.install env carries bounded plugin skills", () => {
  const env = { now: 1, pacerArgv: ["pacer"], plannerKey: "claude-code" };
  const request = (extra: Record<string, unknown>) => ({ agent: "claude-code", home: "/h", pacerHome: "/h/.pacer", binary: null, env: { ...env, ...extra } });
  const skill = { plugin: "pacer-design", name: "design", installedName: "pacer-design-design", description: "Design", body: "# Design\n" };
  expect(plannerInstallParams.safeParse(request({})).success).toBe(true);
  expect(plannerInstallParams.safeParse(request({ skills: [] })).success).toBe(true);
  expect(plannerInstallParams.safeParse(request({ skills: [skill] })).success).toBe(true);
  expect(plannerInstallParams.safeParse(request({ skills: [{ ...skill, tools: ["check"] }] })).success).toBe(false);
  expect(plannerInstallParams.safeParse(request({ skills: [{ ...skill, body: "x".repeat(AGENT_SKILL_BODY_MAX_BYTES) }] })).success).toBe(true);
  for (const bad of [{ ...skill, body: "x".repeat(AGENT_SKILL_BODY_MAX_BYTES + 1) }, { ...skill, body: "€".repeat(AGENT_SKILL_BODY_MAX_BYTES / 3 + 1) },
    { ...skill, plugin: "bad_plugin" }, { ...skill, installedName: "../x" }, { ...skill, extra: 1 }, { ...skill, description: "" }])
    expect(plannerInstallParams.safeParse(request({ skills: [bad] })).success).toBe(false);
  expect(plannerInstallParams.safeParse(request({ skills: Array.from({ length: 17 }, (_, i) => ({ ...skill, name: `s${i}`, installedName: `pacer-design-s${i}` })) })).success).toBe(false);
});

// Declaring the contributions is valid and the plugin starts. Tools and commands then need a service (plugin-tools.test.ts);
// the host does nothing with a canvas check or a skill yet.
const contexts: ReturnType<typeof fakeCtx>[] = [];
afterEach(async () => { await Promise.all(contexts.splice(0).map(ctx => shutdownPlugins(ctx))); });

test("declaring the contributions is valid, starts nothing and asks nothing", async () => {
  const dir = tmpDir();
  const ctx = fakeCtx({ home: dir, pacerHome: join(dir, ".pacer"), env: { PATH: `${dirname(process.execPath)}:${process.env.PATH ?? ""}` }, now: Date.now() / 1000 });
  contexts.push(ctx);
  symlinkSync(join(import.meta.dir, "..", "node_modules"), join(dir, "node_modules"), "dir");
  mkdirSync(join(ctx.pacerHome, "plugins", "fx-ignored"), { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), "planner: claude-code\nproviders:\n  claude-code: {}\n");
  const plugin = join(ctx.pacerHome, "plugins", "fx-ignored");
  writeFileSync(join(plugin, "pacer-plugin.json"), JSON.stringify({
    id: "fx-ignored", version: "1.0.0", publisher: "test", host: ">=1.13.0", entry: "main.ts", capabilities: [],
    contributes: {
      mcpTools: [tool("echo")], commands: [command("echo")],
      canvasCheck: { kind: { id: "design", title: "Design" } },
      agentSkill: { skills: [{ name: "design", description: "Design skill", file: "skills/design.md" }] },
    },
  }));
  writeFileSync(join(plugin, "main.ts"), `#!/usr/bin/env bun
import { readFileSync } from "node:fs";
import { serve, stdinLines } from "@pacer/plugin";
await serve({ manifest: JSON.parse(readFileSync("pacer-plugin.json", "utf8")), input: stdinLines(), handlers: { "diagnostic.ping": async () => ({ ok: true, uptimeS: 0 }) } });
`);
  chmodSync(join(plugin, "main.ts"), 0o755);

  // Consent asks nothing about the new contributions (the later tasks add their prompts).
  const enabled = await callOp(ctx, "plugin.enable", { id: "fx-ignored" }) as { state: string; needs?: string[]; surfaces?: unknown; workflows?: unknown };
  expect(enabled.state).toMatch(/^(needs_grant|idle|starting|ready)$/);
  if (enabled.state === "needs_grant") {
    expect(enabled.needs ?? []).toEqual([]);
    expect(enabled.workflows).toBeUndefined();
    await callOp(ctx, "plugin.enable", { id: "fx-ignored", grant: true });
  }
  const listed = (await callOp(ctx, "plugin.list", {}) as { plugins: { id: string; state: string; contributes: string[] }[] }).plugins.find(p => p.id === "fx-ignored")!;
  expect(listed.contributes).toEqual(expect.arrayContaining(["mcpTools", "commands", "canvasCheck", "agentSkill"]));
  const report = (await callOp(ctx, "plugin.doctor", { id: "fx-ignored" }) as { reports: { ok: boolean; served: string[] }[] }).reports[0]!;
  expect(report.ok).toBe(true);
  // No registry state, workflow or surface appears for them.
  expect(pluginRegistry(ctx).list(ctx).find(p => p.id === "fx-ignored")!.surfaces).toEqual([]);
  expect((await callOp(ctx, "workflow.list", {}) as { id: string }[]).some(w => w.id.startsWith("fx-ignored/"))).toBe(false);
}, 30000);

test("the TypeScript SDK serves the three typed handlers and claims the manifest keys", async () => {
  const { serve, mcpToolCall, commandRun, canvasCheck, PROTOCOL } = await import("@pacer/plugin");
  expect(PROTOCOL).toBe("1.13.0");
  const queue: string[] = []; const state = { wake: null as (() => void) | null, closed: false };
  const input = { async *[Symbol.asyncIterator]() { for (;;) { while (queue.length) yield queue.shift()!; if (state.closed) return; await new Promise<void>(r => (state.wake = r)); } } };
  const send = (o: unknown) => { queue.push(JSON.stringify(o)); state.wake?.(); };
  const out: Record<string, any>[] = [];
  const m = { id: "fx-sdk", version: "1.0.0", publisher: "t", host: ">=1.13.0", contributes: { mcpTools: [tool("echo")], commands: [command("echo")], canvasCheck: { kind: { id: "design", title: "Design" } } } };
  const done = serve({ manifest: m, input, write: line => out.push(JSON.parse(line)), handlers: {
    ...mcpToolCall(p => ({ content: [{ type: "text", text: `tool ${p.name} ${p.caller.kind}` }], isError: false })),
    ...commandRun(p => ({ stdout: p.argv.join(","), stderr: "", exitCode: 0 })),
    ...canvasCheck(p => ({ findings: [{ rule: "r", severity: "info", message: p.board.file }] })),
  } });
  send({ jsonrpc: "2.0", id: 1, method: "plugin.hello", params: { protocol: "1.13.0", pacer: "0.0.0", manifest: m, config: {}, grants: [] } });
  send({ jsonrpc: "2.0", id: 2, method: "mcpTool.call", params: { name: "echo", input: {}, caller: { kind: "planner" } } });
  send({ jsonrpc: "2.0", id: 3, method: "command.run", params: { name: "echo", argv: ["a", "b"], caller: { kind: "user" } } });
  send({ jsonrpc: "2.0", id: 4, method: "canvas.check", params: { board: { id: "b", file: "b.html" } } });
  const end = Date.now() + 3000;
  while (out.length < 4 && Date.now() < end) await Bun.sleep(5);
  state.closed = true; state.wake?.(); await done;
  const byId = (id: number) => out.find(o => o.id === id)!;
  expect(byId(1).result).toMatchObject({ protocol: "1.13.0", contributes: ["mcpTools", "commands", "canvasCheck"] });
  expect(mcpToolCallResult.safeParse(byId(2).result).success).toBe(true);
  expect(commandRunResult.safeParse(byId(3).result).success).toBe(true);
  expect(canvasCheckResult.safeParse(byId(4).result).success).toBe(true);
});

// Fix round 1: shapes that cannot be tightened after release.
const MiB = 1024 * 1024;
const skillOf = (name: string, extra: Record<string, unknown> = {}) => ({ name, description: "Does a thing", file: "skills/a.md", ...extra });

test("handoffTool names a tool of the same manifest", () => {
  const kind = (extra: Record<string, unknown>) => manifest({ canvasCheck: { kind: { id: "design", title: "Design", ...extra } } }, { });
  const withTools = (extra: Record<string, unknown>) => ({ ...kind(extra), contributes: { ...kind(extra).contributes, mcpTools: [tool("handoff")] } });
  expect(issues(kind({ handoffTool: "handoff" })).some(i => i.startsWith("contributes.canvasCheck.kind.handoffTool:") && /mcpTools/.test(i))).toBe(true);
  expect(issues(withTools({ handoffTool: "handoff" }))).toEqual([]);
  expect(issues(withTools({ handoffTool: "other" })).some(i => i.startsWith("contributes.canvasCheck.kind.handoffTool:"))).toBe(true);
});

test("startWorkflow is <this plugin>/<name> in the workflow name grammar", () => {
  const make = (startWorkflow: string) => manifest({ canvasCheck: { kind: { id: "design", title: "Design", startWorkflow } } });
  for (const good of ["fx-contrib/feature", "fx-contrib/a", "fx-contrib/my_flow-2"]) expect(issues(make(good))).toEqual([]);
  for (const bad of ["feature", "other-plugin/feature", "fx-contrib/", "/feature", "fx-contrib/Feature", "fx-contrib/a/b", "fx-contrib/-x", `fx-contrib/${"x".repeat(65)}`, "fx-contrib/a b"])
    expect(manifestSchema.safeParse(make(bad)).success).toBe(false);
  expect(issues(make("other-plugin/feature")).some(i => i.startsWith("contributes.canvasCheck.kind.startWorkflow:") && /fx-contrib/.test(i))).toBe(true);
});

test("env.skills installedName equals installedSkillName(plugin, name) and is unique", () => {
  const env = { now: 1, pacerArgv: ["pacer"], plannerKey: "claude-code" };
  const request = (skills: unknown[]) => ({ agent: "claude-code", home: "/h", pacerHome: "/h/.pacer", binary: null, env: { ...env, skills } });
  const entry = (plugin: string, name: string, installedName = installedSkillName(plugin, name)) => ({ plugin, name, installedName, description: "d", body: "b" });
  expect(plannerInstallParams.safeParse(request([entry("foo", "bar")])).success).toBe(true);
  expect(plannerInstallParams.safeParse(request([entry("foo", "foo")])).success).toBe(true);
  const wrong = plannerInstallParams.safeParse(request([entry("foo", "bar", "something-else")]));
  expect(wrong.success).toBe(false);
  if (!wrong.success) expect(wrong.error.issues.some(i => i.path.join(".") === "env.skills.0.installedName" && /installedSkillName|<plugin>-<name>/.test(i.message))).toBe(true);
  // foo-bar + baz and foo + bar-baz both install as foo-bar-baz.
  const collide = plannerInstallParams.safeParse(request([entry("foo-bar", "baz"), entry("foo", "bar-baz")]));
  expect(collide.success).toBe(false);
  if (!collide.success) expect(collide.error.issues.some(i => i.path.join(".") === "env.skills.1.installedName" && /foo-bar-baz/.test(i.message) && /collid|already|duplicate/i.test(i.message))).toBe(true);
});

test("env.skills is bounded in serialized size, well under the line limit", () => {
  expect(PLANNER_SKILLS_SERIALIZED_MAX_BYTES).toBeLessThanOrEqual(MiB / 2);
  const env = { now: 1, pacerArgv: ["pacer"], plannerKey: "claude-code" };
  const request = (skills: unknown[]) => ({ agent: "claude-code", home: "/h", pacerHome: "/h/.pacer", binary: null, env: { ...env, skills } });
  // 16 bodies of 32 KiB of newlines escape to 64 KiB each: about 1 MiB on the wire.
  const heavy = Array.from({ length: 16 }, (_, i) => ({ plugin: `p${i}x`, name: "s1", installedName: `p${i}x-s1`, description: "d", body: "\n".repeat(AGENT_SKILL_BODY_MAX_BYTES) }));
  expect(plannerInstallParams.safeParse(request(heavy)).success).toBe(false);
  expect(plannerInstallParams.safeParse(request(heavy.slice(0, 4))).success).toBe(true);
  // A raw-text body of the same size serializes to the same size and fits.
  const plain = heavy.slice(0, 12).map(s => ({ ...s, body: "x".repeat(AGENT_SKILL_BODY_MAX_BYTES) }));
  expect(plannerInstallParams.safeParse(request(plain)).success).toBe(true);
});

test("a tool inputSchema is a JSON Schema with type object at the root", () => {
  const make = (inputSchema: unknown) => manifest({ mcpTools: [{ name: "echo", description: "d", inputSchema }] });
  expect(manifestSchema.safeParse(make({ type: "object", properties: { a: { type: "string" } } })).success).toBe(true);
  for (const bad of [{}, { type: "string" }, { type: ["object", "null"] }, { properties: {} }, { anyOf: [{ type: "object" }] }, { type: "Object" }])
    expect(manifestSchema.safeParse(make(bad)).success).toBe(false);
  expect(issues(make({ type: "string" })).some(i => i.startsWith("contributes.mcpTools.0.inputSchema:") && /type.*object/.test(i))).toBe(true);
});

test("pluginCaller is a discriminated rule", () => {
  const call = (caller: unknown) => mcpToolCallParams.safeParse({ name: "echo", input: {}, caller }).success;
  expect(call({ kind: "executor", taskId: "t1", workdir: "/w" })).toBe(true);
  expect(call({ kind: "executor", taskId: "t1", workdir: "/w", repo: "/r" })).toBe(true);
  expect(call({ kind: "executor", workdir: "/w" })).toBe(false);
  expect(call({ kind: "executor", taskId: "t1" })).toBe(false);
  expect(call({ kind: "executor" })).toBe(false);
  expect(call({ kind: "user" })).toBe(true);
  expect(call({ kind: "user", repo: "/r" })).toBe(true);
  expect(call({ kind: "user", taskId: "t1" })).toBe(false);
  expect(call({ kind: "user", workdir: "/w" })).toBe(false);
  expect(call({ kind: "planner" })).toBe(true);
  expect(call({ kind: "planner", workdir: "/w", repo: "/r" })).toBe(true);
  expect(call({ kind: "planner", taskId: "t1" })).toBe(false);
  expect(commandRunParams.safeParse({ name: "echo", argv: [], caller: { kind: "executor" } }).success).toBe(false);
});

test("result limits are measured on the serialized form, so a legal result fits one line", () => {
  const line = (message: unknown) => Buffer.byteLength(JSON.stringify({ jsonrpc: "2.0", id: 4294967295, result: message }), "utf8") + 1;
  // Control characters escape to six bytes each: this text is 25 000 raw bytes and 150 000 serialized.
  const control = "\u0001".repeat(25_000);
  expect(mcpToolCallResult.safeParse({ content: [{ type: "text", text: control }], isError: false }).success).toBe(false);
  // The largest legal result, built from the worst-case escape, still fits the 1 MiB line.
  const worst = "\u0001".repeat(Math.floor(TOOL_OUTPUT_FIELD_MAX_BYTES / 6) - 1);
  for (const blocks of [1, 2, 3, 4, 8, 32]) {
    const result = { content: Array.from({ length: blocks }, () => ({ type: "text" as const, text: worst })), isError: false };
    if (mcpToolCallResult.safeParse(result).success) expect(line(result)).toBeLessThanOrEqual(MiB);
    else expect(blocks).toBeGreaterThan(1);
  }
  // Newline text: 100 000 raw bytes is 200 000 serialized, over the 128 KiB field limit.
  expect(mcpToolCallResult.safeParse({ content: [{ type: "text", text: "\n".repeat(100_000) }], isError: false }).success).toBe(false);
  expect(mcpToolCallResult.safeParse({ content: [{ type: "text", text: "\n".repeat(60_000) }], isError: false }).success).toBe(true);
  expect(TOOL_RESULT_MAX_BYTES).toBeLessThan(MiB);
  // Whole result: many legal blocks cannot add up past the serialized total.
  const many = { content: Array.from({ length: 32 }, () => ({ type: "text" as const, text: "x".repeat(TOOL_OUTPUT_FIELD_MAX_BYTES - 16) })), isError: false };
  expect(mcpToolCallResult.safeParse(many).success).toBe(false);
  // command.run: each of stdout and stderr is bounded serialized.
  expect(commandRunResult.safeParse({ stdout: "\n".repeat(100_000), stderr: "", exitCode: 0 }).success).toBe(false);
  expect(commandRunResult.safeParse({ stdout: "\n".repeat(60_000), stderr: "\n".repeat(60_000), exitCode: 0 }).success).toBe(true);
  const maxCommand = { stdout: worst, stderr: worst, exitCode: 255 };
  if (commandRunResult.safeParse(maxCommand).success) expect(line(maxCommand)).toBeLessThanOrEqual(MiB);
  // Request side: stdin and argv are measured serialized too.
  const caller = { kind: "user" as const };
  expect(commandRunParams.safeParse({ name: "echo", argv: [], stdin: "\n".repeat(150_000), caller }).success).toBe(false);
  expect(commandRunParams.safeParse({ name: "echo", argv: Array.from({ length: 64 }, () => "\n".repeat(4000)), caller }).success).toBe(false);
});

test("commands carry no args schema; argv reaches the plugin unparsed", () => {
  const schema = JSON.stringify(z.toJSONSchema(manifestSchema));
  expect(schema).not.toMatch(/Documents the command's arguments/);
  const method = JSON.stringify(z.toJSONSchema(commandRunParams));
  expect(method).toMatch(/never a shell string/);
});

test("a finding names the report that raised it", () => {
  const finding = { rule: "r", severity: "warn", message: "m" };
  expect(canvasCheckResult.safeParse({ findings: [{ ...finding, viewport: "phone", theme: "dark" }] }).success).toBe(true);
  expect(canvasCheckResult.safeParse({ findings: [{ ...finding, viewport: "tablet" }, { ...finding, theme: "light" }, finding] }).success).toBe(true);
  for (const bad of [{ viewport: "watch" }, { theme: "sepia" }, { viewport: 1 }]) expect(canvasCheckResult.safeParse({ findings: [{ ...finding, ...bad }] }).success).toBe(false);
});

test("there is one plugin id grammar", async () => {
  const protocol = await import("../src/plugins/protocol");
  const tools = await import("../src/plugins/tools-protocol");
  expect((protocol as Record<string, unknown>).PLUGIN_ID).toBe((tools as Record<string, unknown>).PLUGIN_ID);
  expect("PLUGIN_NAME_GRAMMAR" in protocol).toBe(false);
  expect("PLUGIN_NAME_GRAMMAR" in tools).toBe(false);
});

test("skill notes strip control and bidirectional characters when printed", async () => {
  const { skillLines } = await import("../src/commands/plugins");
  expect(skillLines(["skills/a‮b‏.md \u001b[31mgone\u0085"])).toBe("\n  skills: skills/ab.md [31mgone");
});
