// One-step consent for a canvas kind (`canvas.kind.*`) and the canvas.projects capability, under a temporary home.
import { afterEach, expect, test } from "bun:test";
import { existsSync, mkdirSync, readFileSync, realpathSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { assertCallerCanInvoke } from "../src/api/caller-policy";
import { callOp } from "../src/api/ops";
import { listKinds } from "../src/canvas/kinds";
import { plannerTools } from "../src/core/plugins";
import { installPlanner } from "../src/install";
import { pluginRegistry, shutdownPlugins } from "../src/plugins";
import { createCallAuthority, type CallAuthority } from "../src/plugins/authority";
import { answerTree, prepareTreeAuthority } from "../src/plugins/capability-tree";
import { canvasTreeRequests, projectTreeName, sourceTreeName } from "../src/plugins/canvas-grant";
import { callPluginTool, listedPluginTools, projectOfArgv, runPluginCommand } from "../src/plugins/tool-call";
import { plannerToolPlugins } from "../src/plugins/tool-consent";
import { withTrees } from "../src/plugins/tree-grant";
import type { Ctx } from "../src/types";
import { executor } from "./fixtures/plugin-tools";
import { pluginsCmd } from "../src/commands/plugins";
import { updateTask } from "../src/tasks/store";
import { PACER } from "./install-helpers";
import { fakeCtx } from "./install-plugin-fixtures";
import { tmpDir } from "./helpers";

const HUMAN = { participant: "human" };
const planner = (ctx: Ctx): Ctx => ({ ...ctx, env: { ...ctx.env, CLAUDECODE: "1" } });
const rejects = async (promise: Promise<unknown>, code: string) => {
  let error: unknown;
  try { await promise; } catch (e) { error = e; }
  expect(error).toMatchObject({ code });
};
/** A home as setup leaves it: a strategy file, which plugin grants are written into. */
function home(options: Partial<Ctx> = {}): Ctx {
  const ctx = fakeCtx(options);
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), "planner: claude-code\nproviders: {claude-code: {}, codex: {}}\n");
  return ctx;
}
const skillPath = (ctx: Ctx) => join(ctx.home, ".codex", "skills", "pacer-design", "SKILL.md");

test("enable is for the person; a preview changes nothing and says what the step will do", async () => {
  const ctx = home();
  await installPlanner({ ctx, pacerArgv: PACER }, "codex");
  expect(existsSync(skillPath(ctx))).toBe(false);

  await rejects(callOp(ctx, "canvas.kind.enable", { kind: "design" }), "not_allowed");
  await rejects(callOp(planner(ctx), "canvas.kind.enable", { kind: "design" }, HUMAN), "not_allowed");
  await rejects(callOp(planner(ctx), "canvas.kind.disable", { kind: "design" }, HUMAN), "not_allowed");
  expect(() => assertCallerCanInvoke({ ...ctx, env: { ...ctx.env, PACER_ROLE: "executor" } }, "canvas.kind.enable", { kind: "design", preview: true })).toThrow(/executor/);
  expect(() => assertCallerCanInvoke({ ...ctx, env: { ...ctx.env, PACER_ROLE: "executor" } }, "canvas.kind.list", {})).toThrow(/executor/);
  await rejects(callOp(ctx, "canvas.kind.enable", { kind: "no-such-kind", preview: true }), "not_found");
  await rejects(callOp(ctx, "canvas.kind.enable", { kind: "design", extra: 1 }, HUMAN), "invalid_input");

  const preview = await callOp(planner(ctx), "canvas.kind.enable", { kind: "design", preview: true }) as any;
  expect(preview).toMatchObject({ applied: false, kind: "design", title: "Design", plugin: "pacer-design", enabled: false });
  expect(preview.will.tools).toEqual(["system-read", "system-init", "check", "handoff", "verify", "critique-rubric"].map(tool => `plugin__pacer-design__${tool}`));
  expect(preview.will.folders.note).toContain("loopback addresses (127.0.0.1, ::1, localhost) and show their text and pictures to the agent");
  expect(preview.will.commands).toEqual(["system-read", "system-init", "check", "handoff", "verify", "critique-rubric"]);
  expect(preview.will.capabilities).toEqual(["fs.tree", "canvas.projects"]);
  expect(preview.will.folders.note).toContain("registered canvas project folders");
  expect(preview.will.harnessFiles).toEqual([{ harness: "codex", file: skillPath(ctx) }]);
  // Nothing happened.
  expect(existsSync(skillPath(ctx))).toBe(false);
  expect(plannerToolPlugins(ctx).has("pacer-design")).toBe(false);
  expect(pluginRegistry(ctx).list(ctx).find(p => p.id === "pacer-design")).toMatchObject({ state: "disabled", grant: null });
  expect(listKinds(ctx)).toMatchObject([{ kind: "design", enabled: false, tools: [], commands: [], skills: [{ name: "pacer-design", installed: false }] }]);
});

test("enable turns the kind on in one step, and disable reverses all three parts", async () => {
  const ctx = home();
  await installPlanner({ ctx, pacerArgv: PACER }, "codex");

  const on = await callOp(ctx, "canvas.kind.enable", { kind: "design" }, HUMAN) as any;
  expect(on).toMatchObject({ applied: true, kind: { kind: "design", enabled: true, plugin: "pacer-design" } });
  // 1. the plugin is enabled, with its capabilities granted
  const info = pluginRegistry(ctx).list(ctx).find(p => p.id === "pacer-design")!;
  expect(info.enabled).toBe(true);
  expect(info.grant?.capabilities).toEqual(["fs.tree", "canvas.projects"]);
  // 2. planner sessions list its tools, and a delegated agent's list does not gain them from this step
  expect(plannerToolPlugins(ctx).has("pacer-design")).toBe(true);
  expect(listedPluginTools(ctx, "planner").filter(tool => tool.plugin === "pacer-design").map(tool => tool.name)).toEqual(on.kind.tools);
  expect(on.kind.tools).toHaveLength(6);
  // 3. its skill is in the connected harness, next to the pacer skill
  expect(readFileSync(skillPath(ctx), "utf8")).toContain("name: pacer-design");
  expect(on.kind.skills).toEqual([{ name: "pacer-design", installed: true }]);
  // The same step again changes nothing.
  expect(await callOp(ctx, "canvas.kind.enable", { kind: "design" }, HUMAN)).toMatchObject({ applied: true });
  expect(listKinds(ctx)[0]!.enabled).toBe(true);

  const off = await callOp(ctx, "canvas.kind.disable", { kind: "design" }, HUMAN) as any;
  expect(off.kind).toMatchObject({ enabled: false, tools: [], commands: [], skills: [{ installed: false }] });
  expect(pluginRegistry(ctx).list(ctx).find(p => p.id === "pacer-design")).toMatchObject({ enabled: false, state: "disabled" });
  expect(plannerToolPlugins(ctx).has("pacer-design")).toBe(false);
  expect(listedPluginTools(ctx, "planner").filter(tool => tool.plugin === "pacer-design")).toEqual([]);
  expect(existsSync(skillPath(ctx))).toBe(false);
  expect(existsSync(join(ctx.home, ".codex", "skills", "pacer", "SKILL.md"))).toBe(true);

  // Turned on again, it is the same step.
  await callOp(ctx, "canvas.kind.enable", { kind: "design" }, HUMAN);
  expect(existsSync(skillPath(ctx))).toBe(true);
  expect(listKinds(ctx)[0]!.enabled).toBe(true);
});

test("a kind off by default stays off through a plain plugin enable that has no consent", async () => {
  const ctx = home();
  // A plugin never turned on is in no list, and the person cannot opt planners into it before it is on.
  expect(plannerTools(ctx).map(tool => tool.id)).not.toContain("pacer-design");
  await rejects(callOp(ctx, "plugin.tool.allow", { plugin: "pacer-design", allow: true }, HUMAN), "plugin_unavailable");
  const result = await pluginRegistry(ctx).enable(ctx, "pacer-design", false);
  expect(result).toMatchObject({ id: "pacer-design", state: "needs_grant", needs: ["fs.tree", "canvas.projects"] });
  expect(pluginRegistry(ctx).list(ctx).find(p => p.id === "pacer-design")).toMatchObject({ enabled: false });
});

test("the enabled plugin answers as a real process: a built tool answers, one that needs a project says so, and a planner needs the opt-in", async () => {
  const ctx = home();
  await rejects(callPluginTool(ctx, "pacer-design", "check", {}, { kind: "user" }), "plugin_unavailable");
  await callOp(ctx, "canvas.kind.enable", { kind: "design" }, HUMAN);
  try {
    // Every tool is built: `check` without a project says what it needs.
    const tool = await callPluginTool(ctx, "pacer-design", "critique-rubric", {}, { kind: "planner" });
    expect(tool).toMatchObject({ isError: false });
    expect(JSON.stringify(tool.content)).toContain("rubric");
    const pending = await callPluginTool(ctx, "pacer-design", "check", {}, { kind: "planner" });
    expect(pending).toMatchObject({ isError: true });
    expect(JSON.stringify(pending.content)).toContain("project is required");
    expect(await runPluginCommand(ctx, "pacer-design", "check", [], undefined, { kind: "user" })).toMatchObject({ exitCode: 1 });
    await callOp(ctx, "canvas.kind.disable", { kind: "design" }, HUMAN);
    await rejects(callPluginTool(ctx, "pacer-design", "check", {}, { kind: "planner" }), "plugin_unavailable");
  } finally { await shutdownPlugins(ctx); }
});

// ---- the canvas.projects capability ----

const authorities: CallAuthority[] = [];
afterEach(async () => { await Promise.all(authorities.splice(0).map(a => a.revoke())); });

function world() {
  const top = realpathSync(tmpDir());
  const ctx = home({ home: join(top, "home") });
  return { top, ctx };
}
async function open(ctx: Ctx, folder: string, system?: { source: string }): Promise<string> {
  mkdirSync(folder, { recursive: true });
  writeFileSync(join(folder, "canvas.json"), JSON.stringify({ v: 1, name: "P", boards: [], ...(system ? { system } : {}) }));
  writeFileSync(join(folder, "marker.txt"), `project at ${folder}`);
  return ((await callOp(ctx, "canvas.project.open", { path: folder }, HUMAN)) as any).project.id;
}
/** The plugin's side of one call: roots, then reads and writes through the handles. */
async function plugin(ctx: Ctx, caller: Parameters<typeof canvasTreeRequests>[1], task: Parameters<typeof canvasTreeRequests>[2], project?: unknown) {
  const resources = withTrees(ctx, canvasTreeRequests(ctx, caller, task, project)) ?? { reads: [], commands: [], stores: [] };
  const owner = createCallAuthority(ctx, resources, { grants: ["fs.tree"], deadlineMs: Date.now() + 60_000 });
  authorities.push(owner);
  prepareTreeAuthority(owner);
  const roots = ((resources.trees ?? []).length ? await answerTree(owner, "capability.fs.tree.roots", {}) as { trees: { tree: string; name: string; mode: string }[] } : { trees: [] }).trees;
  const handle = (name: string) => roots.find(root => root.name === name)?.tree;
  const code = async (action: Promise<unknown>) => { try { await action; return "ok"; } catch (e) { return (e as { code?: string }).code ?? String(e); } };
  return {
    roots, handle,
    read: (name: string, path: string) => answerTree(owner, "capability.fs.tree.read", { tree: handle(name) ?? "none", path }) as Promise<{ base64: string }>,
    write: (name: string, path: string) => answerTree(owner, "capability.fs.tree.write", { tree: handle(name) ?? "none", path, base64: Buffer.from("x").toString("base64") }),
    code,
  };
}
const text = (read: { base64: string }) => Buffer.from(read.base64, "base64").toString();

test("canvas.projects grants registered project folders read and write, and a linked source read only; nothing outside", async () => {
  const { top, ctx } = world();
  const repo = join(top, "repo");
  mkdirSync(join(repo, ".git"), { recursive: true });
  mkdirSync(join(repo, "ds"), { recursive: true });
  writeFileSync(join(repo, "ds", "tokens.json"), "{}");
  writeFileSync(join(repo, "secret.txt"), "not a project file");
  writeFileSync(join(top, "outside.txt"), "outside every project");
  symlinkSync(top, join(repo, "design-link"));
  const id = await open(ctx, join(repo, "design"), { source: "ds" });
  mkdirSync(join(top, "unregistered"));
  writeFileSync(join(top, "unregistered", "canvas.json"), JSON.stringify({ v: 1, name: "U", boards: [] }));

  const call = await plugin(ctx, { kind: "planner" }, undefined);
  expect(call.roots.map(root => [root.name, root.mode])).toEqual([[projectTreeName(id), "read-write"], [sourceTreeName(id), "read"]]);
  expect(text(await call.read(projectTreeName(id), "marker.txt"))).toContain("project at");
  expect(text(await call.read(sourceTreeName(id), "tokens.json"))).toBe("{}");
  expect(await call.code(call.write(projectTreeName(id), "system/tokens.css"))).toBe("ok");
  expect(readFileSync(join(repo, "design", "system", "tokens.css"), "utf8")).toBe("x");
  // The source is read only, and neither tree reaches a sibling, the repository around it, a link or version-control data.
  expect(await call.code(call.write(sourceTreeName(id), "tokens.json"))).toBe("capability_denied");
  for (const path of ["../secret.txt", "../../outside.txt", "design-link/outside.txt", ".git/config", "/etc/hosts"])
    expect(await call.code(call.read(projectTreeName(id), path)), path).not.toBe("ok");
  expect(await call.code(call.read(sourceTreeName(id), "../secret.txt"))).not.toBe("ok");
  // A folder that is not a registered project has no tree, and its name opens nothing.
  expect(call.roots.some(root => root.name.includes("unregistered"))).toBe(false);
  expect(await call.code(call.read("project-cnv-aaaaaaaaaa", "canvas.json"))).toBe("capability_denied");
});

test("a project the input names must be registered; the call is refused before the plugin sees any folder", async () => {
  const { top, ctx } = world();
  const id = await open(ctx, join(top, "one"));
  const other = await open(ctx, join(top, "two"));
  expect(canvasTreeRequests(ctx, { kind: "planner" }, undefined, other).map(request => request.name)).toEqual([projectTreeName(other)]);
  for (const bad of ["cnv_aaaaaaaaaa", "../one", 7, "", { id }])
    expect(() => canvasTreeRequests(ctx, { kind: "user" }, undefined, bad)).toThrow(/not registered/);
  // A project that was closed is not registered any more.
  await callOp(ctx, "canvas.project.close", { id });
  expect(() => canvasTreeRequests(ctx, { kind: "user" }, undefined, id)).toThrow(/not registered/);
  expect(canvasTreeRequests(ctx, { kind: "user" }, undefined).map(request => request.name)).toEqual([projectTreeName(other)]);
});

test("a source that links outside its repository, or is missing, leaves the project without a source tree", async () => {
  const { top, ctx } = world();
  const repo = join(top, "repo");
  mkdirSync(join(repo, ".git"), { recursive: true });
  mkdirSync(join(top, "elsewhere"));
  const sources = ["../elsewhere", join(top, "elsewhere"), "missing", "ds/../../elsewhere"];
  for (const [i, source] of sources.entries()) {
    const id = await open(ctx, join(repo, `design-${i}`), { source });
    expect(canvasTreeRequests(ctx, { kind: "planner" }, undefined, id).map(request => request.name), source).toEqual([projectTreeName(id)]);
  }
});

test("an executor's call reaches only the projects inside its own worktree", async () => {
  const { top, ctx } = world();
  mkdirSync(ctx.pacerHome, { recursive: true });
  const task = executor(ctx, join(top, "repo"));
  const other = executor(ctx, join(top, "repo"));
  const mine = await open(ctx, join(task.worktree, "design"));
  const theirs = await open(ctx, join(other.worktree, "design"));
  const outside = await open(ctx, join(top, "base", "design"));
  const caller = { kind: "executor" as const, taskId: task.id, workdir: task.worktree };
  const record = { id: task.id, worktree: task.worktree };

  const call = await plugin(ctx, caller, record);
  expect(call.roots.map(root => root.name)).toEqual([projectTreeName(mine)]);
  expect(text(await call.read(projectTreeName(mine), "marker.txt"))).toContain(task.worktree);
  expect(await call.code(call.read(projectTreeName(mine), "../../../../base/design/marker.txt"))).not.toBe("ok");
  // Naming another task's project, or one that lives outside the worktree, is refused.
  for (const named of [theirs, outside]) expect(() => canvasTreeRequests(ctx, caller, record, named)).toThrow(/inside this task's worktree/);
  // Without a task record there is nothing to reach.
  expect(canvasTreeRequests(ctx, caller, undefined)).toEqual([]);
});

// ---- pacer canvas kinds | enable | disable ----

import { canvasCmd } from "../src/commands/canvas";

function cli(): Ctx {
  const ctx = home();
  ctx.env.PACER_API = "inprocess";
  return ctx;
}

test("pacer canvas kinds lists the kind off; enable shows the plan and asks; --yes applies; disable reverses it", async () => {
  const ctx = cli();
  await installPlanner({ ctx, pacerArgv: PACER }, "codex");
  const person = { isTTY: true };
  expect((await canvasCmd(["kinds"], ctx, person)).out).toMatch(/^design {2}off {2}Design {2}plugin pacer-design \(disabled\) {2}skill pacer-design \(not installed\)$/);
  expect(JSON.parse((await canvasCmd(["kinds", "--json"], ctx, person)).out).kinds[0]).toMatchObject({ kind: "design", enabled: false });

  // Declining changes nothing, and says what it would have done.
  const questions: string[] = [];
  const declined = await canvasCmd(["enable", "design"], ctx, { ...person, confirm: async q => { questions.push(q); return false; } });
  expect(declined.code).toBe(1);
  expect(questions[0]).toContain(skillPath(ctx));
  expect(questions[0]).toContain("plugin__pacer-design__system-read");
  expect(existsSync(skillPath(ctx))).toBe(false);

  const on = await canvasCmd(["enable", "design", "--yes"], ctx, person);
  expect(on).toMatchObject({ code: 0, out: "design: on" });
  expect(existsSync(skillPath(ctx))).toBe(true);
  expect((await canvasCmd(["kinds"], ctx, person)).out).toMatch(/^design {2}on {2}Design {2}plugin pacer-design \((?:idle|starting|ready)\) {2}6 tools {2}skill pacer-design$/);

  expect(await canvasCmd(["disable", "design"], ctx, person)).toMatchObject({ code: 0, out: "design: off" });
  expect(existsSync(skillPath(ctx))).toBe(false);
  expect(plannerToolPlugins(ctx).has("pacer-design")).toBe(false);
});

test("pacer canvas enable and disable are refused for an agent, in a planner session or without a person's terminal", async () => {
  const ctx = cli();
  for (const env of [{ CLAUDECODE: "1" }, {}]) {
    const agent = { ...ctx, env: { ...ctx.env, ...env } };
    const r = await canvasCmd(["enable", "design", "--yes"], agent, env.CLAUDECODE ? { isTTY: true } : { isTTY: false });
    expect(r.code).toBe(2);
    expect(r.err).toContain("for the person");
    expect((await canvasCmd(["disable", "design"], agent, { isTTY: false })).code).toBe(2);
  }
  expect(plannerToolPlugins(ctx).has("pacer-design")).toBe(false);
  expect((await canvasCmd(["enable"], ctx)).code).toBe(2);
  expect((await canvasCmd(["enable", "no-such-kind", "--yes"], ctx, { isTTY: true })).err).toContain("no plugin offers");
});

// ---- fix round 1 ----

test("plugin enable never turns on an off-by-default plugin: planner, executor and person are refused, and nothing is written", async () => {
  const ctx = home();
  await installPlanner({ ctx, pacerArgv: PACER }, "codex");
  const task = executor(ctx);
  const executorCtx: Ctx = { ...ctx, env: { ...ctx.env, PACER_ROLE: "executor", PACER_TASK_ID: task.id } };
  const attempts: [Ctx, object, object][] = [
    [planner(ctx), { id: "pacer-design", grant: true }, HUMAN], [planner(ctx), { id: "pacer-design" }, {}], [planner(ctx), { id: "pacer-design", grant: true }, {}],
    [ctx, { id: "pacer-design", grant: true }, HUMAN],
  ];
  for (const [who, params, deps] of attempts) await rejects(callOp(who, "plugin.enable", params, deps), "not_allowed");
  expect(() => assertCallerCanInvoke(executorCtx, "plugin.enable", { id: "pacer-design", grant: true })).toThrow(/executor/);
  await rejects(callOp(executorCtx, "plugin.enable", { id: "pacer-design", grant: true }), "not_allowed");
  const refusal: any = await callOp(planner(ctx), "plugin.enable", { id: "pacer-design", grant: true }).catch((e: any) => e);
  expect(refusal.hint).toContain("pacer canvas enable <kind>");
  expect(`${refusal.message} ${refusal.hint}`).not.toMatch(/(^|[^-])\bdesign\b/);
  // Nothing happened.
  expect(existsSync(skillPath(ctx))).toBe(false);
  expect(plannerToolPlugins(ctx).has("pacer-design")).toBe(false);
  expect(listedPluginTools(ctx, "executor").some(tool => tool.plugin === "pacer-design")).toBe(false);
  expect(pluginRegistry(ctx).list(ctx).find(p => p.id === "pacer-design")).toMatchObject({ state: "disabled", grant: null });
  expect((await pluginsCmd(["enable", "pacer-design", "--yes"], planner(ctx))).code).not.toBe(0);
  // The person's way still works; after turning the kind off a planner cannot turn it back on.
  await callOp(ctx, "canvas.kind.enable", { kind: "design" }, HUMAN);
  expect(listKinds(ctx)[0]!.enabled).toBe(true);
  await callOp(ctx, "canvas.kind.disable", { kind: "design" }, HUMAN);
  await rejects(callOp(planner(ctx), "plugin.enable", { id: "pacer-design", grant: true }), "not_allowed");
  expect(existsSync(skillPath(ctx))).toBe(false);
  expect(pluginRegistry(ctx).list(ctx).find(p => p.id === "pacer-design")?.enabled).toBe(false);
});

test("an upgraded home keeps pacer-design off, and its other plugin state is left alone", () => {
  const ctx = home();
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), "planner: claude-code\nproviders: {claude-code: {}}\nplugins:\n  disabled: [pacer-notify]\n");
  const list = pluginRegistry(ctx).list(ctx);
  expect(list.find(p => p.id === "pacer-design")).toMatchObject({ state: "disabled", enabled: false, grant: null });
  expect(list.find(p => p.id === "pacer-notify")).toMatchObject({ state: "disabled" });
  expect(list.find(p => p.id === "pacer-dev")?.enabled).toBe(true);
  expect(plannerTools(ctx).map(tool => tool.id)).not.toContain("pacer-design");
});

test("--project=<id> narrows a command like --project <id>", () => {
  expect(projectOfArgv(["--project=cnv_aaaaaaaaaa", "x"])).toBe("cnv_aaaaaaaaaa");
  expect(projectOfArgv(["a", "--project", "cnv_bbbbbbbbbb"])).toBe("cnv_bbbbbbbbbb");
  expect(projectOfArgv(["a"])).toBeUndefined();
});

test("a project whose folder cannot be granted is left out of an unscoped call, said in the notes, and refused when named", async () => {
  const { top, ctx } = world();
  const good = await open(ctx, join(top, "good"));
  const bad = await open(ctx, ctx.home);
  const notes: string[] = [];
  expect(canvasTreeRequests(ctx, { kind: "planner" }, undefined, undefined, notes).map(r => r.name)).toEqual([projectTreeName(good)]);
  expect(notes.join("\n")).toContain(bad);
  expect(() => canvasTreeRequests(ctx, { kind: "planner" }, undefined, bad)).toThrow(/home/);
});

test("an executor whose worktree is a symlink reaches the projects inside the real worktree", async () => {
  const { top, ctx } = world();
  const task = executor(ctx, join(top, "repo"));
  const id = await open(ctx, join(task.worktree, "design"));
  const link = join(top, "worktree-link");
  symlinkSync(task.worktree, link);
  updateTask(ctx, task.id, t => { t.worktree = link; });
  const caller = { kind: "executor" as const, taskId: task.id, workdir: link };
  expect(canvasTreeRequests(ctx, caller, { id: task.id, worktree: link }).map(r => r.name)).toEqual([projectTreeName(id)]);
  const outside = await open(ctx, join(top, "base", "design"));
  expect(() => canvasTreeRequests(ctx, caller, { id: task.id, worktree: link }, outside)).toThrow(/worktree/);
});
