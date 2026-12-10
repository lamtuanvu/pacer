// Fix wave for the whole-branch review of phase 3b: gone views, "no renderer", idle writes and which projects a check plugin applies to.
import { afterEach, expect, spyOn, test } from "bun:test";
import { mkdirSync, realpathSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { callOp } from "../src/api/ops";
import { eventsSince } from "../src/api/events";
import { clientControl } from "../src/clients/control";
import * as report from "../src/canvas/report";
import { checkProject, RETRY_MAX_S, RETRY_MIN_S, retryWait } from "../src/canvas/check-schedule";
import { checkersFor, listFindings, projectCheckers, runChecks, UNVERIFIED_NO_RENDERER, UNVERIFIED_RULE, checkViewport } from "../src/canvas/check";
import { checkRecord, isOverridden, rememberedKinds, replaceFindings, withIds } from "../src/canvas/findings";
import { blockedNote } from "../src/canvas/scan";
import { reportKey, reportPath } from "../src/canvas/report";
import type { ProjectState } from "../src/canvas/scan";
import { canvasDatabase } from "../src/canvas/store";
import { shutdownPlugins } from "../src/plugins";
import { createTask, updateTask } from "../src/tasks/store";
import type { Ctx } from "../src/types";
import { tmpDir } from "./helpers";
import { checkHome, CHECK_KIND, disableChecker, enableChecker, installChecker } from "./fixtures/canvas-check-plugins";

const HUMAN = { participant: "human" };
const homes: Ctx[] = [];
afterEach(async () => { for (const c of homes.splice(0)) await shutdownPlugins(c); });
const entry = (id: string) => ({ id, file: `${id}.html`, title: id, x: 0, y: 0, w: 400, h: 300, status: "draft" });
const git = (dir: string, ...a: string[]) => { const r = Bun.spawnSync(["git", "-c", "user.email=t@example.com", "-c", "user.name=t", ...a], { cwd: dir }); if (r.exitCode) throw Error(r.stderr.toString()); };

async function setup(boards: Record<string, string>, o: { plugins?: string[]; index?: Record<string, unknown> } = {}) {
  const ctx = checkHome();
  homes.push(ctx);
  for (const id of o.plugins ?? ["fx-check-a"]) { installChecker(ctx, id); await enableChecker(ctx, id); }
  const repo = realpathSync(tmpDir());
  const root = join(repo, "design");
  mkdirSync(join(root, "system"), { recursive: true });
  writeFileSync(join(root, "canvas.json"), JSON.stringify({ v: 1, name: "App", ...(o.index ?? { kind: CHECK_KIND }), boards: Object.keys(boards).map(entry) }));
  for (const [b, text] of Object.entries(boards)) writeFileSync(join(root, `${b}.html`), text);
  writeFileSync(join(root, "system", "tokens.css"), ":root{--x:1}");
  git(repo, "init", "-q", "-b", "main"); git(repo, "add", "."); git(repo, "commit", "-qm", "base");
  const id = (await callOp(ctx, "canvas.project.open", { path: root }, HUMAN) as ProjectState).project.id;
  return { ctx, repo, root, id };
}
const get = async (ctx: Ctx, id: string) => await callOp(ctx, "canvas.project.get", { id }) as ProjectState;
const status = async (ctx: Ctx, id: string, board: string) => (await get(ctx, id)).boards.find(b => b.id === board && b.view === "base")!;
const set = async (ctx: Ctx, id: string, board: string, change: Record<string, unknown>, deps: object = {}) =>
  await callOp(ctx, "canvas.board.set", { id, board, expect_rev: (await get(ctx, id)).project.rev, ...change }, { inService: true, ...deps }) as ProjectState;
function render(ctx: Ctx, id: string, board: string, view = "base"): void {
  const now = reportKey(ctx, id, board, view), size = checkViewport(now.board);
  for (const theme of ["light", "dark"] as const) {
    const path = reportPath(ctx, id, board, now.key, size, theme);
    mkdirSync(join(path, ".."), { recursive: true });
    writeFileSync(path, JSON.stringify({ v: 1, board, hash: now.board.hash, viewport: size, theme, truncated: false, elements: [] }));
  }
}
const check = (ctx: Ctx, id: string, board: string, view = "base") => { render(ctx, id, board, view); return runChecks(ctx, id, board, view); };
const page = (ctx: Ctx, id: string) => clientControl(ctx.pacerHome).enroll("app", "main", [`canvas.report:${id}`]);

test("I1: when a task's copy of a board goes away, the person's override on the base board and its findings stay", async () => {
  const { ctx, repo, root, id } = await setup({ a: "FAIL base" });
  const task = createTask(ctx, { brief: { goal: "g", repo }, kind: null, requestedExecutor: null, timeoutS: 60 });
  const wt = join(ctx.pacerHome, "worktrees", "repo", task.id);
  mkdirSync(join(wt, ".."), { recursive: true });
  git(repo, "worktree", "add", "-q", "-b", "task", wt);
  const real = realpathSync(wt);
  updateTask(ctx, task.id, t => { t.state = "running"; t.worktree = real; });
  const view = `task:${task.id}`;
  await check(ctx, id, "a");
  await set(ctx, id, "a", { status: "ready", override_findings: true }, HUMAN);
  writeFileSync(join(real, "design", "a.html"), "FAIL task");
  expect((await get(ctx, id)).boards.some(b => b.view === view)).toBe(true);
  await check(ctx, id, "a", view);
  expect(listFindings(ctx, id, { view }).length).toBeGreaterThan(0);
  const baseFindings = listFindings(ctx, id, { view: "base" }).map(f => f.id);
  // The task's copy is put back: it equals base again and its view no longer lists the board.
  writeFileSync(join(real, "design", "a.html"), "FAIL base");
  expect((await get(ctx, id)).boards.some(b => b.view === view)).toBe(false);
  const before = eventsSince(ctx, 0, 3).last;
  await checkProject(ctx, id);
  expect(listFindings(ctx, id, { view })).toEqual([]);
  expect(checkRecord(ctx, id, view, "a")).toBeNull();
  // The base board keeps what a person decided and what was found.
  expect(listFindings(ctx, id, { view: "base" }).map(f => f.id)).toEqual(baseFindings);
  expect(isOverridden(ctx, id, "base", "a", reportKey(ctx, id, "a").key)).toBe(true);
  expect((await status(ctx, id, "a")).status).toBe("ready");
  // No removal event for the base board's findings.
  const events = eventsSince(ctx, before, 3).events.map(e => JSON.stringify(e));
  expect(events.filter(e => e.includes(`${id}/base/a`) && e.includes("removed"))).toEqual([]);
  void root;
});

test("I1: a clean board that is gone leaves no check record behind", async () => {
  const { ctx, root, id } = await setup({ a: "fine", b: "fine" });
  await check(ctx, id, "a"); await check(ctx, id, "b");
  expect(checkRecord(ctx, id, "base", "b")).not.toBeNull();
  const file = JSON.parse(require("node:fs").readFileSync(join(root, "canvas.json"), "utf8"));
  file.boards = file.boards.filter((b: { id: string }) => b.id !== "b");
  writeFileSync(join(root, "canvas.json"), JSON.stringify(file));
  await checkProject(ctx, id);
  expect(checkRecord(ctx, id, "base", "b")).toBeNull();
  expect(checkRecord(ctx, id, "base", "a")).not.toBeNull();
});

test("I2: a check made with no page open does not stay 'no renderer' once the reports exist", async () => {
  const { ctx, id } = await setup({ a: "fine" });
  await runChecks(ctx, id, "a");
  expect(listFindings(ctx, id, { board: "a" }).some(f => f.rule === UNVERIFIED_RULE && f.message === UNVERIFIED_NO_RENDERER)).toBe(true);
  render(ctx, id, "a");
  const state = await set(ctx, id, "a", { status: "ready" });
  expect(state.boards.find(b => b.id === "a")!.status).toBe("ready");
  expect(listFindings(ctx, id, { board: "a" }).some(f => f.rule === UNVERIFIED_RULE)).toBe(false);
});

test("I2: the schedule rechecks a 'no renderer' board once a page showing the project connects, and not before", async () => {
  const { ctx, id } = await setup({ a: "fine" });
  expect(await checkProject(ctx, id)).toBe(1);
  expect(listFindings(ctx, id, { board: "a" }).some(f => f.rule === UNVERIFIED_RULE)).toBe(true);
  // No page: nothing to retry, however often it looks.
  expect(await checkProject(ctx, id)).toBe(0);
  expect(await checkProject(ctx, id)).toBe(0);
  page(ctx, id);
  render(ctx, id, "a");
  expect(await checkProject(ctx, id)).toBe(1);
  expect(listFindings(ctx, id, { board: "a" }).some(f => f.rule === UNVERIFIED_RULE)).toBe(false);
  expect(await checkProject(ctx, id)).toBe(0);
});

test("I2: a page that connects but cannot render is retried once per interval, not on every pass", async () => {
  const { ctx, id } = await setup({ a: "fine" });
  await checkProject(ctx, id);
  page(ctx, id);
  // The page is there but answers nothing in time (no report is supplied and none is claimed).
  const first = await checkProject(ctx, id);
  const second = await checkProject(ctx, id);
  expect([first, second]).toEqual([1, 0]);
}, 30_000);

test("acceptance2 bug 1: a retry that fails too does not leave 'no renderer' until a manual check; the next interval tries again", async () => {
  const { ctx, root, id } = await setup({ a: "fine" });
  page(ctx, id);
  // An edit made outside pacer while the page is connected; the page does not answer in time.
  writeFileSync(join(root, "a.html"), "edited");
  expect(await checkProject(ctx, id)).toBe(1);
  expect(listFindings(ctx, id, { board: "a" }).some(f => f.rule === UNVERIFIED_RULE)).toBe(true);
  page(ctx, id); // a page the service took for gone enrols again on its next poll
  ctx.now += RETRY_MIN_S + 1;
  expect(await checkProject(ctx, id)).toBe(1); // the one retry; the page still does not answer
  expect(listFindings(ctx, id, { board: "a" }).some(f => f.rule === UNVERIFIED_RULE)).toBe(true);
  // The page can render now: the next interval's retry clears it with no manual check.
  render(ctx, id, "a");
  page(ctx, id);
  ctx.now += RETRY_MIN_S + 1;
  expect(await checkProject(ctx, id)).toBe(1);
  expect(listFindings(ctx, id, { board: "a" }).some(f => f.rule === UNVERIFIED_RULE)).toBe(false);
}, 60_000);

test("acceptance2 bug 2: turning the checks off and on keeps a person's override while the content is unchanged, and ends it when the content changes", async () => {
  const { ctx, root, id } = await setup({ a: "FAIL base" });
  await check(ctx, id, "a");
  await set(ctx, id, "a", { status: "ready", override_findings: true }, HUMAN);
  const key = reportKey(ctx, id, "a").key;
  expect(isOverridden(ctx, id, "base", "a", key)).toBe(true);
  await disableChecker(ctx, "fx-check-a");
  await checkProject(ctx, id);
  expect(listFindings(ctx, id, { board: "a" })).toEqual([]);
  await enableChecker(ctx, "fx-check-a");
  render(ctx, id, "a");
  await checkProject(ctx, id);
  expect(listFindings(ctx, id, { board: "a" }).length).toBeGreaterThan(0);
  expect(isOverridden(ctx, id, "base", "a", key)).toBe(true);
  expect((await status(ctx, id, "a")).status).toBe("ready");
  // A change of content ends the override.
  writeFileSync(join(root, "a.html"), "FAIL changed");
  expect(isOverridden(ctx, id, "base", "a", reportKey(ctx, id, "a").key)).toBe(false);
}, 60_000);

test("I2: a tab that drops and enrols again cannot make the recheck more often than the minimum interval", async () => {
  const { ctx, id } = await setup({ a: "fine" });
  let pages = 0;
  const spy = spyOn(report, "connectedPages").mockImplementation(() => pages);
  try {
    await checkProject(ctx, id);
    pages = 1;
    expect(await checkProject(ctx, id)).toBe(1);
    for (let i = 0; i < 3; i++) {
      pages = 0; await checkProject(ctx, id);
      pages = 1; expect(await checkProject(ctx, id)).toBe(0);
    }
    ctx.now += RETRY_MIN_S + 1;
    pages = 0; await checkProject(ctx, id);
    pages = 1;
    expect(await checkProject(ctx, id)).toBe(1);
  } finally { spy.mockRestore(); }
}, 60_000);

test("C2: each failed retry of a board no page can render doubles the wait, up to the maximum", async () => {
  expect([1, 2, 3, 4, 5, 6, 20].map(retryWait)).toEqual([60, 120, 240, 480, 900, 900, 900].map(s => s * RETRY_MIN_S / 60));
  expect(retryWait(99)).toBe(RETRY_MAX_S);
  const { ctx, id } = await setup({ a: "fine" });
  const spy = spyOn(report, "connectedPages").mockImplementation(() => 1);
  try {
    expect(await checkProject(ctx, id)).toBe(1); // first check: nothing renders it
    expect(await checkProject(ctx, id)).toBe(1); // the first retry comes at once
    for (let n = 1; n <= 5; n++) {
      ctx.now += retryWait(n) - 1;
      expect(await checkProject(ctx, id)).toBe(0); // not before the doubled wait
      ctx.now += 1;
      expect(await checkProject(ctx, id)).toBe(1);
    }
  } finally { spy.mockRestore(); }
}, 120_000);

test("C8: the board status counts rows: a blocking finding in both themes is one, another element is another", async () => {
  const { ctx, id } = await setup({ a: "fine" });
  await check(ctx, id, "a");
  await set(ctx, id, "a", { status: "ready" }, HUMAN);
  const hash = (await status(ctx, id, "a")).hash!;
  const block = (selector: string, theme: "light" | "dark") => ({ plugin: "fx-check-a", rule: "a11y.contrast", severity: "block" as const, message: "contrast too low", selector, theme });
  replaceFindings(ctx, id, "base", "a", withIds(id, "base", "a", hash, [block("#title", "light"), block("#title", "dark")]));
  expect(await status(ctx, id, "a")).toMatchObject({ status: "draft", status_note: blockedNote(1) });
  replaceFindings(ctx, id, "base", "a", withIds(id, "base", "a", hash, [block("#title", "light"), block("#title", "dark"), block("#go", "dark")]));
  expect(await status(ctx, id, "a")).toMatchObject({ status: "draft", status_note: blockedNote(2) });
}, 60_000);

test("M3: a page that arrives starts the doubling over; a tab that drops and enrols again does not", async () => {
  const { ctx, id } = await setup({ a: "fine" });
  let pages = 1;
  const spy = spyOn(report, "connectedPages").mockImplementation(() => pages);
  try {
    expect(await checkProject(ctx, id)).toBe(1); // first check: nothing renders it
    expect(await checkProject(ctx, id)).toBe(1); // retry 1, at once
    ctx.now += retryWait(1); expect(await checkProject(ctx, id)).toBe(1); // retry 2
    ctx.now += retryWait(2); expect(await checkProject(ctx, id)).toBe(1); // retry 3: the next waits retryWait(3) = 240 s
    // The same tab drops and enrols again within a few seconds: no new page, the wait stays.
    pages = 0; ctx.now += 5; await checkProject(ctx, id);
    pages = 1; ctx.now += 5; expect(await checkProject(ctx, id)).toBe(0);
    ctx.now += RETRY_MIN_S; expect(await checkProject(ctx, id)).toBe(0);
    // The canvas had no page for a minute, then one is opened: it is tried within RETRY_MIN_S of the last retry, not 240 s.
    pages = 0; await checkProject(ctx, id);
    ctx.now += RETRY_MIN_S; await checkProject(ctx, id);
    pages = 1; expect(await checkProject(ctx, id)).toBe(1);
    // A second page alongside one that cannot render starts it over too.
    ctx.now += retryWait(1); expect(await checkProject(ctx, id)).toBe(1); // n = 2 now
    ctx.now += RETRY_MIN_S; expect(await checkProject(ctx, id)).toBe(0);
    pages = 2; expect(await checkProject(ctx, id)).toBe(1);
  } finally { spy.mockRestore(); }
}, 120_000);

test("I5: with no check plugin, an idle pass writes nothing; with one, a pass over unchanged boards writes nothing either", async () => {
  const none = await setup({ a: "fine" }, { plugins: [] });
  const changes = (ctx: Ctx) => canvasDatabase(ctx).query<{ n: number }, []>("SELECT total_changes() AS n").get()!.n;
  await checkProject(none.ctx, none.id);
  const base = changes(none.ctx);
  await checkProject(none.ctx, none.id); await checkProject(none.ctx, none.id);
  expect(changes(none.ctx)).toBe(base);
  const some = await setup({ a: "fine" });
  page(some.ctx, some.id);
  render(some.ctx, some.id, "a");
  await checkProject(some.ctx, some.id);
  const settled = changes(some.ctx);
  await checkProject(some.ctx, some.id); await checkProject(some.ctx, some.id);
  expect(changes(some.ctx)).toBe(settled);
});

test("P3-R17: a project with no kind gets no checks; naming a kind later narrows to that kind", async () => {
  const { ctx, id, root } = await setup({ a: "FAIL" }, { plugins: ["fx-check-a", "fx-check-b"], index: {} });
  expect(projectCheckers(ctx, id)).toEqual([]);
  expect(checkersFor(ctx, [""])).toEqual([]);
  expect((await set(ctx, id, "a", { status: "ready" })).boards.find(b => b.id === "a")!.status).toBe("ready");
  installChecker(ctx, "fx-check-c", "other-kind"); await enableChecker(ctx, "fx-check-c");
  writeFileSync(join(root, "canvas.json"), JSON.stringify({ v: 1, name: "App", kind: CHECK_KIND, boards: [entry("a")] }));
  expect(projectCheckers(ctx, id).map(c => c.id).sort()).toEqual(["fx-check-a", "fx-check-b"]);
  expect(rememberedKinds(ctx, id)).not.toContain("");
});
