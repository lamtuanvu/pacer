// What the host accepts of a plugin's comparison (P3-R32): only a result that fits a report the host made in the same call, with
// hashes the host read itself, recorded for the caller's own view.
import { createHash } from "node:crypto";
import { mkdirSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { buildView } from "../app/src/screens/canvas/verify-model";
import { join } from "node:path";
import { afterEach, expect, test } from "bun:test";
import { acceptFile } from "../plugins/pacer-design/handoff/accept";
import { selectPoints } from "../plugins/pacer-design/handoff/select";
import { callOp } from "../src/api/ops";
import { storedVerify } from "../src/canvas/findings";
import { lastAttempt, latestShots } from "../src/canvas/shots";
import { existsSync } from "node:fs";
import { hostGrant } from "../src/canvas/host-grant";
import { projectState } from "../src/canvas/scan";
import { stopScreenshots } from "../src/canvas/screenshot";
import { registerWork } from "../src/dispatch/work";
import { shutdownPlugins } from "../src/plugins";
import { createCallAuthority, type CallAuthority } from "../src/plugins/authority";
import { canvasResources } from "../src/plugins/canvas-grant";
import { answerCanvas } from "../src/plugins/capability-canvas";
import { checkProject } from "../src/canvas/check-schedule";
import { callPluginTool } from "../src/plugins/tool-call";
import { createTask, updateTask } from "../src/tasks/store";
import type { Ctx } from "../src/types";
import { fakeBrowser } from "./fixtures/fake-browser";
import { el, report, tokens } from "./fixtures/design/check-helpers";
import { tmpDir } from "./helpers";
import { fakeCtx } from "./install-plugin-fixtures";

const HUMAN = { participant: "human" };
const HTML = "<!doctype html><title>Home</title><h1>Welcome back</h1>";
const sha = (t: string) => createHash("sha256").update(t).digest("hex");
const VIEWPORT = { w: 390, h: 844 };
const URL_OK = "http://127.0.0.1:5173/";
const shown = [el({ selector: "#title", tag: "h1", text: "Welcome back" }), el({ selector: "#go", tag: "button", text: "Go", role: "button", focusable: true })];
const authorities: CallAuthority[] = [];
afterEach(async () => { await Promise.all(authorities.splice(0).map(a => a.revoke())); await stopScreenshots(); });
const git = (dir: string, ...a: string[]) => { const r = Bun.spawnSync(["git", "-c", "user.email=t@example.com", "-c", "user.name=t", ...a], { cwd: dir }); if (r.exitCode) throw Error(r.stderr.toString()); };

const handoffFor = (html: string) => JSON.stringify(acceptFile({ board: "home", hash: sha(html), viewport: VIEWPORT, theme: "light", points: selectPoints(report(shown, { viewport: VIEWPORT }), tokens) }));

async function world() {
  const top = realpathSync(tmpDir());
  const fake = fakeBrowser("ok", shown, VIEWPORT);
  const ctx = fakeCtx({ home: join(top, "home"), env: { PACER_CANVAS_BROWSER: fake.path } });
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), "planner: claude-code\nproviders: {claude-code: {}, codex: {}}\n");
  const repo = join(top, "repo"), folder = join(repo, "design");
  mkdirSync(join(folder, "boards"), { recursive: true });
  writeFileSync(join(folder, "boards", "home.html"), HTML);
  writeFileSync(join(folder, "canvas.json"), JSON.stringify({ v: 1, name: "Shop", kind: "design", boards: [{ id: "home", file: "boards/home.html", title: "Home", x: 0, y: 0, w: 390, h: 844, status: "approved" }] }));
  mkdirSync(join(folder, "handoff"), { recursive: true });
  writeFileSync(join(folder, "handoff", "home.accept.json"), handoffFor(HTML));
  git(repo, "init", "-q", "-b", "main"); git(repo, "add", "."); git(repo, "commit", "-qm", "base");
  const id = ((await callOp(ctx, "canvas.project.open", { path: folder }, HUMAN)) as any).project.id as string;
  await callOp(ctx, "canvas.kind.enable", { kind: "design" }, HUMAN);
  return { ctx, id, folder, repo };
}

/** One call's authority, as the host makes it for a person's call that names the project. */
async function call(ctx: Ctx, id: string, caller: any = { kind: "user" }, task?: any) {
  const granted = await hostGrant(ctx, id, canvasResources(ctx, caller, task, id));
  const authority = createCallAuthority(ctx, granted.resources!, { grants: ["fs.tree", "canvas.projects"], deadlineMs: Date.now() + 60_000 });
  authorities.push(authority);
  return { authority, dispose: granted.dispose };
}
const urlReport = (a: CallAuthority, url = URL_OK) => answerCanvas(a, "capability.canvas.urlReport", { board: "home", url, viewport: VIEWPORT, theme: "light" });
const record = (a: CallAuthority, over: object = {}) => answerCanvas(a, "capability.canvas.verifyRecord", { board: "home", result: { board: "home", hash: sha(HTML), url: URL_OK, matched: 2, mismatches: [], extraElements: 0, at: 1, ...over } });
const refused = async (p: Promise<unknown>) => { try { await p; } catch (e) { return e as { code: string; message: string }; } throw new Error("was accepted"); };

test("a forged result with no report in the call is refused, and nothing is stored", async () => {
  const { ctx, id } = await world();
  const { authority, dispose } = await call(ctx, id);
  try {
    expect(await refused(record(authority))).toMatchObject({ code: "not_allowed", message: expect.stringContaining("no built screen was reported") });
    expect(storedVerify(ctx, id, "base", "home")).toBeNull();
    // A report made in another call does not count either.
    const other = await call(ctx, id);
    try { await urlReport(other.authority); expect(await refused(record(authority))).toMatchObject({ code: "not_allowed" }); } finally { other.dispose(); }
  } finally { dispose(); await shutdownPlugins(ctx); }
});

test("a result whose hash, address or counts do not fit the report is refused; one that fits is recorded with the host's hash", async () => {
  const { ctx, id } = await world();
  const { authority, dispose } = await call(ctx, id);
  try {
    await urlReport(authority);
    expect(await refused(record(authority, { hash: sha("something else") }))).toMatchObject({ code: "not_allowed" });
    expect(await refused(record(authority, { url: "http://127.0.0.1:9999/" }))).toMatchObject({ code: "not_allowed" });
    expect(await refused(record(authority, { matched: 1 }))).toMatchObject({ code: "not_allowed" });
    expect(await refused(record(authority, { extraElements: 5 }))).toMatchObject({ code: "not_allowed" });
    expect(await refused(record(authority, { mismatches: [{ key: "not-a-point", selector: "#x", kind: "missing" }] }))).toMatchObject({ code: "not_allowed" });
    expect(storedVerify(ctx, id, "base", "home")).toBeNull();
    await record(authority);
    expect(storedVerify(ctx, id, "base", "home")).toMatchObject({ hash: sha(HTML), matched: 2 });
  } finally { dispose(); await shutdownPlugins(ctx); }
});

test("a board or handoff that changed after the report makes the record fail with conflict", async () => {
  const { ctx, id, folder } = await world();
  const { authority, dispose } = await call(ctx, id);
  try {
    await urlReport(authority);
    writeFileSync(join(folder, "boards", "home.html"), `${HTML}<p>later</p>`);
    expect(await refused(record(authority))).toMatchObject({ code: "conflict" });
    expect(await refused(urlReport(authority))).toMatchObject({ code: "conflict" });
  } finally { dispose(); await shutdownPlugins(ctx); }
});

test("an executor with a task view records only to its own view, never to base, and measures its own copy", async () => {
  const { ctx, id, repo } = await world();
  try {
    const task = createTask(ctx, { brief: { goal: "g", repo }, kind: null, requestedExecutor: null, timeoutS: 60 });
    registerWork(ctx, task.id, { allowDelegation: true });
    const wt = join(ctx.pacerHome, "worktrees", "repo", task.id);
    mkdirSync(join(wt, ".."), { recursive: true });
    git(repo, "worktree", "add", "-q", "-b", "task", wt);
    const real = realpathSync(wt);
    updateTask(ctx, task.id, t => { t.state = "running"; t.worktree = real; });
    // The executor's copy of the board differs from base, and so does its handoff.
    const mine = `${HTML}<p>my copy</p>`;
    writeFileSync(join(real, "design", "boards", "home.html"), mine);
    writeFileSync(join(real, "design", "handoff", "home.accept.json"), handoffFor(mine));
    const view = `task:${task.id}`;
    expect(projectState(ctx, id).views.map(v => v.view)).toContain(view);
    const caller = { kind: "executor" as const, taskId: task.id, workdir: real };
    const out = await callPluginTool(ctx, "pacer-design", "verify", { project: id, board: "home", url: URL_OK }, caller);
    expect(out.isError, out.content[0]!.text).toBe(false);
    expect(storedVerify(ctx, id, view, "home")).toMatchObject({ hash: sha(mine), matched: 2 });
    expect(storedVerify(ctx, id, "base", "home")).toBeNull();
    expect(projectState(ctx, id).boards.find(b => b.view === "base")!.verify).toBeUndefined();
    expect(projectState(ctx, id).boards.find(b => b.view === view)!.verify).toMatchObject({ matched: 2, stale: false });
    // The person's base board, verified later by the person, is separate.
    const person = await callPluginTool(ctx, "pacer-design", "verify", { project: id, board: "home", url: URL_OK }, { kind: "user" });
    expect(person.isError, person.content[0]!.text).toBe(false);
    expect(storedVerify(ctx, id, "base", "home")).toMatchObject({ hash: sha(HTML) });
    expect(storedVerify(ctx, id, view, "home")).toMatchObject({ hash: sha(mine) });
  } finally { await shutdownPlugins(ctx); }
});

test("a verify run's pictures are kept with its result and no other; a person's ad-hoc report keeps none (I-4)", async () => {
  const { ctx, id } = await world();
  const { authority, dispose } = await call(ctx, id);
  try {
    await urlReport(authority);
    // Reported, not yet recorded: nothing is registered for the board.
    expect(latestShots(ctx, id, "base", "home")).toBeNull();
    await record(authority);
    const stored = storedVerify(ctx, id, "base", "home")!, shots = latestShots(ctx, id, "base", "home")!;
    expect(shots.at).toBe(stored.at);
    expect(shots.built!).toMatch(/^shot_[0-9a-f]{12}$/);
    const got = await callOp(ctx, "canvas.board.get", { id, board: "home" }) as { compared: { shots: { built: string } | null } };
    expect(got.compared.shots?.built).toBe(shots.built!);
    // The person's own report of another address, at the same size: the pictures of the verify run stay as they were.
    await callOp(ctx, "canvas.url.report", { id, board: "home", url: "http://127.0.0.1:6000/", viewport: VIEWPORT, theme: "light" }, HUMAN).catch(() => undefined);
    expect(latestShots(ctx, id, "base", "home")).toEqual(shots);
  } finally { dispose(); await shutdownPlugins(ctx); }
});

test("a verify that is refused before it loads anything is kept, with its address and reason, until a result is recorded", async () => {
  const { ctx, id } = await world();
  const { authority, dispose } = await call(ctx, id);
  try {
    expect(await refused(urlReport(authority, "http://192.168.1.20:5173/"))).toMatchObject({ code: "invalid_input" });
    expect(lastAttempt(ctx, id, "base", "home")).toMatchObject({ url: "http://192.168.1.20:5173/", code: "invalid_input" });
    expect(projectState(ctx, id).boards[0]!.attempt).toBeDefined();
    await urlReport(authority);
    await record(authority);
    expect(lastAttempt(ctx, id, "base", "home")).toBeNull();
    expect(existsSync(join(ctx.pacerHome, "canvas"))).toBe(true);
  } finally { dispose(); await shutdownPlugins(ctx); }
});

test("an executor's verify of a board it did not edit is the base board's result, noted as the task's, and a check pass keeps it", async () => {
  const { ctx, id, repo } = await world();
  try {
    const task = createTask(ctx, { brief: { goal: "g", repo }, kind: null, requestedExecutor: null, timeoutS: 60 });
    registerWork(ctx, task.id, { allowDelegation: true });
    const wt = join(ctx.pacerHome, "worktrees", "repo", task.id);
    mkdirSync(join(wt, ".."), { recursive: true });
    git(repo, "worktree", "add", "-q", "-b", "task", wt);
    const real = realpathSync(wt);
    updateTask(ctx, task.id, t => { t.state = "running"; t.worktree = real; });
    const view = `task:${task.id}`;
    // A build run's handoff is on its branch only: the person's folder has none, the task's worktree has it.
    rmSync(join(repo, "design", "handoff"), { recursive: true });
    // The task's copy of the board is the base board's content, so the task view shows no board of its own.
    const state = projectState(ctx, id);
    expect(state.views.map(v => v.view)).toContain(view);
    expect(state.boards.map(b => b.view)).toEqual(["base"]);
    const executor = { kind: "executor" as const, taskId: task.id, workdir: real };
    // A refused attempt by the task is the base board's too, and says it is the task's (P3-R39).
    const refusedOut = await callPluginTool(ctx, "pacer-design", "verify", { project: id, board: "home", url: "http://192.168.1.20:5173/" }, executor);
    expect(refusedOut.isError).toBe(true);
    expect(lastAttempt(ctx, id, "base", "home")).toMatchObject({ code: "invalid_input", from: view });
    const out = await callPluginTool(ctx, "pacer-design", "verify", { project: id, board: "home", url: URL_OK }, executor);
    expect(out.isError, out.content[0]!.text).toBe(false);
    expect(storedVerify(ctx, id, view, "home")).toBeNull();
    expect(storedVerify(ctx, id, "base", "home")).toMatchObject({ hash: sha(HTML), matched: 2, from: view });
    expect(latestShots(ctx, id, "base", "home")).not.toBeNull();
    const base = projectState(ctx, id).boards[0]!;
    expect(base.verify).toMatchObject({ matched: 2, stale: false });
    // The Build tab reads the base board: the task's handoff and its result show there, so it is compared, not "not built yet".
    expect(base.handoff).toMatchObject({ stale: false, points: 2, from: view });
    expect(buildView(base)).toEqual({ kind: "compared", stale: false });
    const got = await callOp(ctx, "canvas.board.get", { id, board: "home" }) as { compared: { result: { from?: string } } };
    expect(got.compared.result.from).toBe(view);
    // The check schedule's sweep of gone boards leaves it alone.
    await checkProject(ctx, id);
    expect(storedVerify(ctx, id, "base", "home")).toMatchObject({ from: view });
    // A plugin cannot claim a task itself: `from` is the host's.
    const { authority, dispose } = await call(ctx, id, executor, { id: task.id, worktree: real });
    try {
      await urlReport(authority);
      expect(await refused(record(authority, { from: "task:t_forged" }))).toBeDefined();
      expect(storedVerify(ctx, id, "base", "home")).toMatchObject({ from: view });
    } finally { dispose(); }
  } finally { await shutdownPlugins(ctx); }
});

test("a result cut at the limit is accepted with the count it left out; a cut that is not at the limit is refused", async () => {
  const { ctx, id } = await world();
  const { authority, dispose } = await call(ctx, id);
  try {
    await urlReport(authority);
    const keys: string[] = JSON.parse(handoffFor(HTML)).points.map((p: { key: string }) => p.key);
    const many = Array.from({ length: 500 }, (_, i) => ({ key: keys[i % keys.length]!, selector: `#e${i}`, kind: "style", property: "color", expected: "a", actual: "b" }));
    expect(await refused(record(authority, { mismatches: many.slice(0, 10), omitted: 4 }))).toMatchObject({ code: "not_allowed" });
    await record(authority, { mismatches: many, omitted: 300 });
    expect(storedVerify(ctx, id, "base", "home")).toMatchObject({ omitted: 300 });
    expect(projectState(ctx, id).boards[0]!.verify).toMatchObject({ mismatches: 800 });
  } finally { dispose(); await shutdownPlugins(ctx); }
});
