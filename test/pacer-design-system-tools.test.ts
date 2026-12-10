// system-read and system-init of pacer-design, through granted trees (the same `fs.tree` answers a real plugin gets), and once
// through the real plugin process.
import { afterEach, expect, test } from "bun:test";
import { existsSync, mkdirSync, readFileSync, realpathSync, symlinkSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import type { HostClient } from "@pacer/plugin";
import { createTrees } from "../packages/plugin-sdk/src/trees";
import { handlers, inputOfArgv } from "../plugins/pacer-design";
import { parseTokens } from "../plugins/pacer-design/system/tokens";
import { callOp } from "../src/api/ops";
import { shutdownPlugins } from "../src/plugins";
import { createCallAuthority, type CallAuthority } from "../src/plugins/authority";
import { answerTree, prepareTreeAuthority } from "../src/plugins/capability-tree";
import { canvasTreeRequests } from "../src/plugins/canvas-grant";
import { callPluginTool, runPluginCommand } from "../src/plugins/tool-call";
import { withTrees } from "../src/plugins/tree-grant";
import type { Ctx } from "../src/types";
import { executor } from "./fixtures/plugin-tools";
import { tmpDir } from "./helpers";
import { fakeCtx } from "./install-plugin-fixtures";

const HUMAN = { participant: "human" };
const fixture = (path: string) => readFileSync(new URL(`./fixtures/design/${path}`, import.meta.url), "utf8");
const authorities: CallAuthority[] = [];
afterEach(async () => { await Promise.all(authorities.splice(0).map(a => a.revoke())); });

function world() {
  const top = realpathSync(tmpDir());
  const ctx = fakeCtx({ home: join(top, "home") });
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), "planner: claude-code\nproviders: {claude-code: {}, codex: {}}\n");
  const repo = join(top, "repo");
  mkdirSync(join(repo, ".git"), { recursive: true });
  return { top, ctx, repo };
}
async function open(ctx: Ctx, folder: string, index: object = {}): Promise<string> {
  mkdirSync(folder, { recursive: true });
  writeFileSync(join(folder, "canvas.json"), JSON.stringify({ v: 1, name: "P", boards: [], ...index }));
  return ((await callOp(ctx, "canvas.project.open", { path: folder }, HUMAN)) as any).project.id;
}
function put(root: string, files: Record<string, string>) {
  for (const [path, text] of Object.entries(files)) { mkdirSync(dirname(join(root, path)), { recursive: true }); writeFileSync(join(root, path), text); }
}
const pacerDs = (repo: string) => put(join(repo, "ds"), { "tokens.json": fixture("pacer-ds/tokens.json"), "components.css": fixture("pacer-ds/components.css") });
const indexOf = (folder: string) => JSON.parse(readFileSync(join(folder, "canvas.json"), "utf8"));

type Caller = Parameters<typeof canvasTreeRequests>[1];
type Task = Parameters<typeof canvasTreeRequests>[2];
/** What the plugin sees in one call: the trees the host would grant, behind the SDK's own tree client. */
function session(ctx: Ctx, caller: Caller, task: Task, project: unknown, from?: unknown): HostClient {
  const resources = withTrees(ctx, canvasTreeRequests(ctx, caller, task, project, [], from)) ?? { reads: [], commands: [], stores: [] };
  const owner = createCallAuthority(ctx, resources, { grants: ["fs.tree"], deadlineMs: Date.now() + 60_000 });
  authorities.push(owner);
  prepareTreeAuthority(owner);
  return { trees: createTrees((method, params) => answerTree(owner, method, params as any) as Promise<any>) } as unknown as HostClient;
}
const planner = { kind: "planner" as const };
/** One tool call as the plugin's handler runs it. */
async function tool(ctx: Ctx, name: string, input: Record<string, unknown>, caller: Caller = planner, task?: Task) {
  const host = session(ctx, caller, task, input.project, input.from);
  const result = await (handlers["mcpTool.call"] as any)({ name, input, caller }, host, new AbortController().signal) as { content: { text: string }[]; isError: boolean };
  return { isError: result.isError, text: result.content[0]!.text, json: result.isError ? null : JSON.parse(result.content[0]!.text) };
}

test("system-init extract against pacer's design system writes every colour and size token and records source and sourceHash", async () => {
  const { ctx, repo } = world();
  pacerDs(repo);
  const folder = join(repo, "design");
  const id = await open(ctx, folder, { kind: "design", name: "Keep me" });
  const done = await tool(ctx, "system-init", { project: id, mode: "extract", from: "ds" });
  expect(done.isError, done.text).toBe(false);
  expect(done.json.written.sort()).toEqual(["system/RULES.md", "system/components/components.css", "system/tokens.css", "system/tokens.json"]);

  const tokens = parseTokens(JSON.parse(readFileSync(join(folder, "system", "tokens.json"), "utf8")));
  const source = JSON.parse(fixture("pacer-ds/tokens.json"));
  for (const token of source.color.tokens) expect(tokens.color[token.name], token.name).toEqual(token.value);
  for (const token of source.spacing.tokens) expect(tokens.space).toContain(parseFloat(token.value));
  // Component geometry stays out of the spacing scale (P3-R25) but is in the file, the CSS and the rules.
  expect(tokens.space).not.toContain(28);
  expect(JSON.parse(readFileSync(join(folder, "system", "tokens.json"), "utf8")).size["control-compact"].$value).toBe("28px");
  expect(readFileSync(join(folder, "system", "RULES.md"), "utf8")).toContain("## Component sizes");
  const css = readFileSync(join(folder, "system", "tokens.css"), "utf8");
  expect(css).toContain("--surface-page: #ffffff;");
  expect(css).toContain("--size-control-compact: 28px;");
  expect(css).toContain("prefers-color-scheme: dark");
  expect(readFileSync(join(folder, "system", "components", "components.css"), "utf8")).toBe(fixture("pacer-ds/components.css"));

  // canvas.json keeps its other fields and gains the link and the hash of the source.
  const index = indexOf(folder);
  expect(index).toMatchObject({ v: 1, name: "Keep me", kind: "design", system: { source: "ds" } });
  expect(index.system.sourceHash).toBe(done.json.sourceHash);
  expect(index.system.sourceHash).toMatch(/^[0-9a-f]{64}$/);
  // A project linked to the source needs no from the next time (force: the system exists now).
  const again = await tool(ctx, "system-init", { project: id, mode: "extract", force: true });
  expect(again.isError, again.text).toBe(false);
  expect(again.json.sourceHash).toBe(done.json.sourceHash);
  // The source changed: the recorded hash differs.
  put(join(repo, "ds"), { "components.css": ".btn { color: red }" });
  const changed = await tool(ctx, "system-init", { project: id, mode: "extract", force: true });
  expect(changed.json.sourceHash).not.toBe(done.json.sourceHash);
});

test("system-init extract reads custom properties from css files", async () => {
  const { ctx, repo } = world();
  put(join(repo, "styles"), { "theme.css": fixture("css-vars/theme.css"), "RULES.md": fixture("css-vars/RULES.md") });
  const id = await open(ctx, join(repo, "design"));
  const done = await tool(ctx, "system-init", { project: id, mode: "extract", from: "styles" });
  expect(done.isError, done.text).toBe(false);
  const tokens = parseTokens(JSON.parse(readFileSync(join(repo, "design", "system", "tokens.json"), "utf8")));
  expect(tokens.color.brand).toEqual({ light: "#0a5cff", dark: "#6ea0ff" });
  expect(existsSync(join(repo, "design", "system", "components"))).toBe(false);
  expect(readFileSync(join(repo, "design", "system", "RULES.md"), "utf8")).toContain("--brand");
});

test("system-init refuses to overwrite an existing system/ unless force is true", async () => {
  const { ctx, repo } = world();
  const folder = join(repo, "design");
  const id = await open(ctx, folder);
  expect((await tool(ctx, "system-init", { project: id, mode: "create" })).isError).toBe(false);
  writeFileSync(join(folder, "system", "RULES.md"), "my own rules\n");
  const refused = await tool(ctx, "system-init", { project: id, mode: "create" });
  expect(refused.isError).toBe(true);
  expect(refused.text).toContain("force: true");
  expect(readFileSync(join(folder, "system", "RULES.md"), "utf8")).toBe("my own rules\n");
  for (const force of ["yes", 1]) expect((await tool(ctx, "system-init", { project: id, mode: "create", force })).isError).toBe(true);
  expect((await tool(ctx, "system-init", { project: id, mode: "create", force: true })).isError).toBe(false);
  expect(readFileSync(join(folder, "system", "RULES.md"), "utf8")).toContain("# Design rules");
});

test("system-init create writes a neutral starter that system-read reads back", async () => {
  const { ctx, repo } = world();
  const folder = join(repo, "design");
  const id = await open(ctx, folder, { system: { source: "ds", sourceHash: "old" } });
  const made = await tool(ctx, "system-init", { project: id, mode: "create" });
  expect(made.json.written).toContain("system/tokens.json");
  // A starter has no source: the old link is cleared.
  expect(indexOf(folder).system).toBeUndefined();
  const read = await tool(ctx, "system-read", { project: id });
  expect(read.json.system.tokens.color.text).toEqual({ light: "#18181b", dark: "#fafafa" });
  expect(read.json.system.components).toEqual([
    { name: "button", example: "system/components/button.html" },
    { name: "card", example: "system/components/card.html" },
    { name: "field", example: "system/components/field.html" },
  ]);
  expect(read.json.system.styles).toEqual(["system/components/components.css"]);
  expect(read.json.system.rules).toContain("# Design rules");
  expect(read.json.system.files).toEqual({ tokens: "system/tokens.json", css: "system/tokens.css", rules: "system/RULES.md" });
  expect(read.json.system.source).toBeNull();
  expect(readFileSync(join(folder, "system", "tokens.css"), "utf8")).toContain("--space-8: 8px;");
});

test("system-read on a project without a system returns { system: null }", async () => {
  const { ctx, repo } = world();
  const id = await open(ctx, join(repo, "design"));
  const read = await tool(ctx, "system-read", { project: id });
  expect(read).toMatchObject({ isError: false, json: { system: null } });
  // A tokens file that does not parse is an error that says why, not a silent empty system.
  put(join(repo, "design"), { "system/tokens.json": JSON.stringify({ color: { a: { $value: "{color.b}" }, b: { $value: "{color.a}" } } }) });
  const broken = await tool(ctx, "system-read", { project: id });
  expect(broken.isError).toBe(true);
  expect(broken.text).toMatch(/system\/tokens.json is not valid: alias cycle/);
});

test("system-init import reads a Design Tokens file of the repository, and refuses one that is not valid", async () => {
  const { ctx, repo } = world();
  put(repo, { "tokens/brand.json": JSON.stringify({ color: { brand: { $value: "#0a5cff" } }, space: { a: { $value: "8px" } } }),
    "tokens/loop.json": JSON.stringify({ color: { a: { $value: "{color.a}" } } }) });
  const folder = join(repo, "design");
  const id = await open(ctx, folder);
  const done = await tool(ctx, "system-init", { project: id, mode: "import", from: "tokens/brand.json" });
  expect(done.isError, done.text).toBe(false);
  expect(parseTokens(JSON.parse(readFileSync(join(folder, "system", "tokens.json"), "utf8"))).color.brand).toEqual({ light: "#0a5cff" });
  expect(indexOf(folder).system).toBeUndefined();
  // Nothing is written for a file that fails: the existing system stays.
  const bad = await tool(ctx, "system-init", { project: id, mode: "import", from: "tokens/loop.json", force: true });
  expect(bad.isError).toBe(true);
  expect(bad.text).toContain("alias cycle");
  expect(parseTokens(JSON.parse(readFileSync(join(folder, "system", "tokens.json"), "utf8"))).color.brand).toBeDefined();
  // A file that is not there never gets a tree.
  await expect(tool(ctx, "system-init", { project: id, mode: "import", from: "tokens/none.json", force: true })).rejects.toMatchObject({ code: "capability_denied" });
  expect((await tool(ctx, "system-init", { project: id, mode: "import", force: true })).text).toContain("needs from");
});

test("system-init checks its input before it touches anything", async () => {
  const { ctx, repo } = world();
  const folder = join(repo, "design");
  const id = await open(ctx, folder);
  for (const input of [{ mode: "magic" }, {}, { mode: 7 }, { mode: "create", force: "yes" }]) {
    const result = await tool(ctx, "system-init", { project: id, ...input });
    expect(result.isError, JSON.stringify(input)).toBe(true);
  }
  // A source the host cannot place in the repository is refused before the plugin runs.
  for (const from of [5, " ", ["ds"], "missing-folder"]) await expect(tool(ctx, "system-init", { project: id, mode: "extract", from })).rejects.toMatchObject({ code: "capability_denied" });
  expect(existsSync(join(folder, "system"))).toBe(false);
  mkdirSync(join(repo, "empty"));
  writeFileSync(join(repo, "empty", "note.txt"), "x");
  expect((await tool(ctx, "system-init", { project: id, mode: "extract", from: "empty" })).text).toMatch(/no adapter recognises/);
  expect((await tool(ctx, "system-init", { project: id, mode: "extract" })).text).toMatch(/needs a source/);
  expect(existsSync(join(folder, "system"))).toBe(false);
});

test("a source outside the project's repository, or a project that is not registered, is refused before the plugin sees anything", async () => {
  const { top, ctx, repo } = world();
  put(top, { "elsewhere/tokens.json": fixture("pacer-ds/tokens.json") });
  const id = await open(ctx, join(repo, "design"));
  symlinkSync(join(top, "elsewhere"), join(repo, "link"));
  for (const from of ["link", "../elsewhere", "ds/../../elsewhere"])
    expect(() => canvasTreeRequests(ctx, planner, undefined, id, [], from), from).toThrow(/not a folder of its repository/);
  for (const from of [join(top, "elsewhere"), join(repo, "design"), "/etc", "C:\\x"])
    expect(() => canvasTreeRequests(ctx, planner, undefined, id, [], from), from).toThrow(/not an absolute path/);
  expect(() => canvasTreeRequests(ctx, planner, undefined, "cnv_aaaaaaaaaa", [], "ds")).toThrow(/not registered/);
  // The tool itself, given no trees for a project it names, says so.
  const none = await (handlers["mcpTool.call"] as any)({ name: "system-read", input: { project: id }, caller: planner }, { trees: { roots: async () => [] } }, new AbortController().signal);
  expect(none.isError).toBe(true);
  expect(none.content[0].text).toContain("not available to this call");
});

test("an executor's call is limited to a project in its worktree", async () => {
  const { top, ctx } = world();
  const task = executor(ctx, join(top, "repo"));
  const other = executor(ctx, join(top, "repo"));
  const mine = await open(ctx, join(task.worktree, "design"));
  const theirs = await open(ctx, join(other.worktree, "design"));
  const outside = await open(ctx, join(top, "base", "design"));
  const caller = { kind: "executor" as const, taskId: task.id, workdir: task.worktree };
  const record = { id: task.id, worktree: task.worktree };

  const made = await tool(ctx, "system-init", { project: mine, mode: "create" }, caller, record);
  expect(made.isError, made.text).toBe(false);
  expect(existsSync(join(task.worktree, "design", "system", "tokens.json"))).toBe(true);
  expect((await tool(ctx, "system-read", { project: mine }, caller, record)).json.system).not.toBeNull();
  // Another task's project and one outside the worktree never reach the plugin.
  const places = new Map([[theirs, join(other.worktree, "design")], [outside, join(top, "base", "design")]]);
  for (const [project, folder] of places) {
    for (const name of ["system-read", "system-init"]) await expect(tool(ctx, name, { project, mode: "create" }, caller, record)).rejects.toMatchObject({ code: "capability_denied" });
    expect(existsSync(join(folder, "system"))).toBe(false);
  }
  // A source outside the worktree is refused too, even for the project the task owns.
  put(top, { "base/ds/tokens.json": fixture("pacer-ds/tokens.json") });
  await expect(tool(ctx, "system-init", { project: mine, mode: "extract", from: "../../../base/ds", force: true }, caller, record)).rejects.toMatchObject({ code: "capability_denied" });
});

test("the commands take flags", () => {
  expect(inputOfArgv(["--project", "cnv_aaaaaaaaaa", "--mode=extract", "--from", "ds", "--force"])).toEqual({ project: "cnv_aaaaaaaaaa", mode: "extract", from: "ds", force: true });
  expect(() => inputOfArgv(["--bogus", "1"])).toThrow(/unexpected argument/);
  expect(() => inputOfArgv(["positional"])).toThrow(/unexpected argument/);
  expect(() => inputOfArgv(["--mode"])).toThrow(/needs a value/);
});

test("through the real plugin process: extract, read, and the command twin", async () => {
  const { ctx, repo } = world();
  pacerDs(repo);
  const folder = join(repo, "design");
  const id = await open(ctx, folder);
  await callOp(ctx, "canvas.kind.enable", { kind: "design" }, HUMAN);
  try {
    const made = await callPluginTool(ctx, "pacer-design", "system-init", { project: id, mode: "extract", from: "ds" }, { kind: "user" });
    expect(made.isError, JSON.stringify(made.content)).toBe(false);
    expect(JSON.parse((made.content[0] as any).text).sourceHash).toBe(indexOf(folder).system.sourceHash);
    const read = await callPluginTool(ctx, "pacer-design", "system-read", { project: id }, { kind: "user" });
    expect(JSON.parse((read.content[0] as any).text).system.tokens.color["surface-page"]).toEqual({ light: "#ffffff", dark: "#09090b" });
    const refused = await callPluginTool(ctx, "pacer-design", "system-init", { project: id, mode: "create" }, { kind: "user" });
    expect(refused.isError).toBe(true);
    const command = await runPluginCommand(ctx, "pacer-design", "system-read", ["--project", id], undefined, { kind: "user" });
    expect(command.exitCode).toBe(0);
    expect(JSON.parse(command.stdout).system.source).toBe("ds");
    const forced = await runPluginCommand(ctx, "pacer-design", "system-init", ["--project", id, "--mode", "extract", "--from", "ds", "--force"], undefined, { kind: "user" });
    expect(forced.exitCode, forced.stderr).toBe(0);
    expect(await runPluginCommand(ctx, "pacer-design", "system-init", ["--project", id, "--mode", "bad"], undefined, { kind: "user" })).toMatchObject({ exitCode: 1 });
    await expect(callPluginTool(ctx, "pacer-design", "system-read", { project: "cnv_aaaaaaaaaa" }, { kind: "user" })).rejects.toMatchObject({ code: "capability_denied" });
  } finally { await shutdownPlugins(ctx); }
});

test("a file at the top of the repository, or the repository itself, is never a source", async () => {
  const { ctx, repo } = world();
  put(repo, { ".env": "SECRET=1", "package.json": "{}", "ds/tokens.json": fixture("pacer-ds/tokens.json"), "ds/nested/deep.json": "{}", "secret/key.txt": "k" });
  const id = await open(ctx, join(repo, "design"));
  for (const from of [".env", "package.json", "./package.json", ".", "./", "", "ds/..", "ds/../package.json", "design/../.env"])
    expect(() => canvasTreeRequests(ctx, planner, undefined, id, [], from), JSON.stringify(from)).toThrow(/capability_denied|not a folder|repository root|does not exist/i);
  // The tree it would have been is never issued: nothing at the root of the repository is readable.
  await expect(tool(ctx, "system-init", { project: id, mode: "import", from: "package.json" })).rejects.toMatchObject({ code: "capability_denied" });
  await expect(tool(ctx, "system-init", { project: id, mode: "import", from: ".env" })).rejects.toMatchObject({ code: "capability_denied" });
  // A file below a folder names that folder, and only it.
  const requests = canvasTreeRequests(ctx, planner, undefined, id, [], "ds/nested/deep.json");
  expect(requests.map(r => [r.name, r.path ?? ""])).toEqual([[expect.stringMatching(/^project-/), ""], [expect.stringMatching(/^source-/), "ds/nested"]]);
});

test("a named from the grant cannot honour is refused, and from without a project is refused", async () => {
  const { top, ctx, repo } = world();
  put(repo, { "ds/tokens.json": fixture("pacer-ds/tokens.json") });
  const id = await open(ctx, join(repo, "design"));
  expect(() => canvasTreeRequests(ctx, planner, undefined, undefined, [], "ds")).toThrow(/needs the project/);
  expect(() => canvasTreeRequests(ctx, planner, undefined, undefined, [], "")).toThrow(/needs the project/);
  // `./ds` and `ds/./` are the same folder as `ds`.
  for (const from of ["./ds", "ds/", "ds/."]) expect(canvasTreeRequests(ctx, planner, undefined, id, [], from).map(r => r.path)).toEqual([undefined, "ds"]);
  // A project that is in no repository has no source to name.
  const loose = await open(ctx, join(top, "loose", "design"));
  expect(() => canvasTreeRequests(ctx, planner, undefined, loose, [], "ds")).toThrow(/not a folder of its repository/);
  // Through the front door: a tool call with from and no project is refused before the plugin.
  await callOp(ctx, "canvas.kind.enable", { kind: "design" }, HUMAN);
  try {
    await expect(callPluginTool(ctx, "pacer-design", "system-init", { mode: "extract", from: "ds" }, { kind: "user" })).rejects.toMatchObject({ code: "capability_denied" });
    await expect(callPluginTool(ctx, "pacer-design", "system-init", { project: id, mode: "extract", from: "nope" }, { kind: "user" })).rejects.toMatchObject({ code: "capability_denied" });
  } finally { await shutdownPlugins(ctx); }
});

test("the recorded source is the repository-relative folder: never a file, never an absolute path, and the next call finds it", async () => {
  const { ctx, repo } = world();
  pacerDs(repo);
  const folder = join(repo, "design");
  const id = await open(ctx, folder);
  // A file named as the source records its folder.
  const viaFile = await tool(ctx, "system-init", { project: id, mode: "extract", from: "ds/tokens.json" });
  expect(viaFile.isError, viaFile.text).toBe(false);
  expect(indexOf(folder).system.source).toBe("ds");
  // So the next call, with no from, is granted the source again and works.
  expect(canvasTreeRequests(ctx, planner, undefined, id).map(r => r.name)).toHaveLength(2);
  const next = await tool(ctx, "system-init", { project: id, mode: "extract", force: true });
  expect(next.isError, next.text).toBe(false);
  expect(next.json.source).toBe("ds");
  // `./ds/` is stripped to `ds`.
  const dotted = await tool(ctx, "system-init", { project: id, mode: "extract", from: "./ds/", force: true });
  expect(dotted.json.source).toBe("ds");
  // An absolute path is not recorded: the host refuses it before it grants a tree for it (C5), and the plugin would too.
  await expect(tool(ctx, "system-init", { project: id, mode: "extract", from: join(repo, "ds"), force: true })).rejects.toMatchObject({ code: "capability_denied", message: expect.stringMatching(/not an absolute path/) });
  expect(indexOf(folder).system.source).toBe("ds");
  expect(JSON.stringify(indexOf(folder))).not.toContain(repo);
});

test("C5: import keeps the component sizes of a system pacer wrote, in tokens.json and tokens.css", async () => {
  const { ctx, repo } = world();
  pacerDs(repo);
  const first = await open(ctx, join(repo, "a"));
  expect((await tool(ctx, "system-init", { project: first, mode: "extract", from: "ds" })).isError).toBe(false);
  const second = join(repo, "b");
  const id = await open(ctx, second);
  const done = await tool(ctx, "system-init", { project: id, mode: "import", from: "a/system/tokens.json" });
  expect(done.isError, done.text).toBe(false);
  expect(JSON.parse(readFileSync(join(second, "system", "tokens.json"), "utf8")).size["control-compact"].$value).toBe("28px");
  expect(readFileSync(join(second, "system", "tokens.css"), "utf8")).toContain("--size-control-compact: 28px;");
});

test("what extract writes, system-read accepts: odd names are left out and said, not written", async () => {
  const { ctx, repo } = world();
  put(join(repo, "styles"), { "t.css": ":root { --_x: #111111; --ok: #222222; --font-_odd: 'X', serif; --shadow-s: 0 0 1px red; --bad: \"unbalanced; --fetch: url(a.png); }" });
  const folder = join(repo, "design");
  const id = await open(ctx, folder);
  const done = await tool(ctx, "system-init", { project: id, mode: "extract", from: "styles" });
  expect(done.isError, done.text).toBe(false);
  expect(done.json.notes.join(" ")).toContain("_x");
  const read = await tool(ctx, "system-read", { project: id });
  expect(read.isError, read.text).toBe(false);
  expect(Object.keys(read.json.system.tokens.color)).toEqual(["ok"]);
  // The css that was written never fetches.
  expect(readFileSync(join(folder, "system", "tokens.css"), "utf8")).not.toMatch(/url\(|https?:|\/\//);
  // Pacer's own system round-trips whole.
  pacerDs(repo);
  const pacer = await tool(ctx, "system-init", { project: id, mode: "extract", from: "ds", force: true });
  expect(pacer.json.notes.join(" ")).toContain("force");
  expect(pacer.json.notes.join(" ")).not.toContain("left out");
  expect((await tool(ctx, "system-read", { project: id })).isError).toBe(false);
});

test("force says it may leave files of the earlier system", async () => {
  const { ctx, repo } = world();
  const id = await open(ctx, join(repo, "design"));
  const first = await tool(ctx, "system-init", { project: id, mode: "create" });
  expect(first.json.notes).toEqual([]);
  const again = await tool(ctx, "system-init", { project: id, mode: "create", force: true });
  expect(again.json.notes.join(" ")).toMatch(/cannot delete/);
});

test("a flag given twice is refused, so the host and the plugin cannot disagree on it", () => {
  for (const argv of [["--from", "a", "--from", "b"], ["--from=a", "--from", "b"], ["--project", "x", "--project=y"], ["--force", "--force"]])
    expect(() => inputOfArgv(argv), argv.join(" ")).toThrow(/given twice/);
});

test("system-init gives a project that names no kind the design kind, so a session-created project is checked; a kind it names stays", async () => {
  const { ctx, repo } = world();
  const folder = join(repo, "fresh");
  const id = await open(ctx, folder);
  expect(indexOf(folder).kind).toBeUndefined();
  const { projectKind } = await import("../src/canvas/check");
  const { getProject } = await import("../src/canvas/store");
  expect(projectKind(ctx, getProject(ctx, id)!)).toBeUndefined();
  const done = await tool(ctx, "system-init", { project: id, mode: "create" });
  expect(done.isError, done.text).toBe(false);
  expect(indexOf(folder).kind).toBe("design");
  expect(projectKind(ctx, getProject(ctx, id)!)).toBe("design");

  const own = join(repo, "own");
  const ownId = await open(ctx, own, { kind: "other-kind" });
  expect((await tool(ctx, "system-init", { project: ownId, mode: "create" })).isError).toBe(false);
  expect(indexOf(own).kind).toBe("other-kind");
});
