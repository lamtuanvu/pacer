import { afterEach, expect, spyOn, test } from "bun:test";
import { lstatSync, mkdirSync, readFileSync, realpathSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
const command_rm = (path: string) => rmSync(path, { recursive: true, force: true });
import { join } from "node:path";
import { callOp } from "../src/api/ops";
import { eventsSince } from "../src/api/events";
import { checkProject, startCanvasChecks } from "../src/canvas/check-schedule";
import { isOverridden, rememberedKinds } from "../src/canvas/findings";
import { blocking, checkersFor, checkViewport, projectCheckers, listFindings, runChecks, UNVERIFIED_NO_RENDERER, UNVERIFIED_RULE, UNVERIFIED_TRUNCATED } from "../src/canvas/check";
import { readIndexFile } from "../src/canvas/files";
import { reportKey, reportPath } from "../src/canvas/report";
import { assertCallerCanInvoke } from "../src/api/caller-policy";
import { canvasCmd } from "../src/commands/canvas";
import type { ProjectState } from "../src/canvas/scan";
import { pluginRegistry, shutdownPlugins } from "../src/plugins";
import { PluginRegistry } from "../src/plugins/registry";
import type { Ctx } from "../src/types";
import { tmpDir } from "./helpers";
import { checkHome, CHECK_KIND, disableChecker, enableChecker, installChecker } from "./fixtures/canvas-check-plugins";

const HUMAN = { participant: "human" };
const homes: Ctx[] = [];
afterEach(async () => { for (const c of homes.splice(0)) await shutdownPlugins(c); });

const entry = (id: string, extra: Record<string, unknown> = {}) => ({ id, file: `${id}.html`, title: id, x: 0, y: 0, w: 400, h: 300, status: "draft", ...extra });

/** A home with the given check plugins enabled and a project whose boards hold the given text. */
async function setup(boards: Record<string, string>, plugins: string[] = ["fx-check-a"], index: Record<string, unknown> = { kind: CHECK_KIND }) {
  const ctx = checkHome();
  homes.push(ctx);
  for (const id of plugins) { installChecker(ctx, id); await enableChecker(ctx, id); }
  const root = join(realpathSync(tmpDir()), "design", "app");
  mkdirSync(join(root, "system"), { recursive: true });
  writeFileSync(join(root, "canvas.json"), JSON.stringify({ v: 1, name: "App", ...index, boards: Object.keys(boards).map(id => entry(id)) }));
  for (const [id, text] of Object.entries(boards)) writeFileSync(join(root, `${id}.html`), text);
  writeFileSync(join(root, "system", "tokens.css"), ":root{--x:1}");
  const state = await callOp(ctx, "canvas.project.open", { path: root }, HUMAN) as ProjectState;
  return { ctx, root, id: state.project.id };
}
const get = async (ctx: Ctx, id: string) => await callOp(ctx, "canvas.project.get", { id }) as ProjectState;
const status = async (ctx: Ctx, id: string, board: string) => (await get(ctx, id)).boards.find(b => b.id === board)!;
const set = async (ctx: Ctx, id: string, board: string, change: Record<string, unknown>, deps: object = {}) =>
  await callOp(ctx, "canvas.board.set", { id, board, expect_rev: (await get(ctx, id)).project.rev, ...change }, { inService: true, ...deps }) as ProjectState;

/** What a page that rendered the board would have uploaded: one stored report for each theme, for the content as it is now. */
function render(ctx: Ctx, id: string, board: string, truncated = false): void {
  const now = reportKey(ctx, id, board), size = checkViewport(now.board);
  for (const theme of ["light", "dark"] as const) {
    const path = reportPath(ctx, id, board, now.key, size, theme);
    mkdirSync(join(path, ".."), { recursive: true });
    writeFileSync(path, JSON.stringify({ v: 1, board, hash: now.board.hash, viewport: size, theme, truncated, elements: [] }));
  }
}
/** A check with the board rendered. */
const check = (ctx: Ctx, id: string, board: string, truncated = false) => { render(ctx, id, board, truncated); return runChecks(ctx, id, board); };
async function rejects(p: Promise<unknown>, code: string, text?: RegExp) {
  let err: unknown;
  try { await p; } catch (e) { err = e; }
  expect(err).toBeDefined();
  expect((err as { code?: string }).code).toBe(code);
  if (text) expect((err as Error).message).toMatch(text);
}

test("a check plugin's findings are stored per board, view and plugin, and replaced by the next run", async () => {
  const { ctx, id } = await setup({ a: "FAIL WARN", b: "fine" }, ["fx-check-a", "fx-check-b"]);
  await check(ctx, id, "a");
  await check(ctx, id, "b");
  const a = listFindings(ctx, id, { board: "a" });
  expect(a.map(f => f.rule).sort()).toEqual(["fx-check-a.fail", "fx-check-a.warn", "fx-check-b.fail", "fx-check-b.warn"]);
  expect(a.every(f => f.plugin.startsWith("fx-check-") && /^fnd_[0-9a-f]{12}$/.test(f.id))).toBe(true);
  expect(a.find(f => f.rule === "fx-check-a.fail")).toMatchObject({ severity: "block", selector: "#hero", viewport: "phone", theme: "dark", view: "base" });
  expect(listFindings(ctx, id, { board: "b" }).filter(f => f.plugin !== "pacer")).toEqual([]);
  expect(listFindings(ctx, id, { severity: "block" }).length).toBe(2);
  // The next run replaces, it does not add.
  writeFileSync(join(ctx.home, "x"), "");
  await check(ctx, id, "a");
  expect(listFindings(ctx, id, { board: "a" }).length).toBe(4);
});

test("finding text from a plugin is plain, bounded text", async () => {
  const { ctx, id } = await setup({ a: "FAIL" });
  await check(ctx, id, "a");
  const f = listFindings(ctx, id, { board: "a" }).find(x => x.severity === "block")!;
  expect(f.message).toBe("fx-check-a: fails here"); // the plugin sent a colour escape; it is stripped
  expect(f.message).not.toContain("\u001b");
});

test("a plugin that throws, floods or answers badly costs only its own findings", async () => {
  for (const board of ["throw", "malformed", "flood"]) {
    const { ctx, id } = await setup({ [board]: "FAIL" }, ["fx-check-a"]);
    await check(ctx, id, board);
    const found = listFindings(ctx, id, { board });
    const notes = found.filter(f => f.plugin === "fx-check-a");
    expect(notes.length).toBe(1);
    expect(notes[0]).toMatchObject({ rule: "check.failed", severity: "info" });
    expect(notes[0]!.message).toContain("fx-check-a");
    expect(blocking(ctx, id, board)).toEqual([]);
  }
});

test("one plugin failing leaves another plugin's findings in place", async () => {
  const { ctx, id } = await setup({ throw1: "FAIL" }, ["fx-check-a", "fx-check-b"]);
  await check(ctx, id, "throw1");
  // Both throw on this board id, so each leaves exactly one note and nothing else.
  expect(listFindings(ctx, id, { board: "throw1" }).filter(f => f.rule === "check.failed").map(f => f.plugin).sort()).toEqual(["fx-check-a", "fx-check-b"]);
});

test("a slow plugin is cut off at its deadline and leaves a note", async () => {
  const { ctx, id } = await setup({ slow: "FAIL" });
  const began = Date.now();
  await check(ctx, id, "slow");
  expect(Date.now() - began).toBeLessThan(25_000);
  expect(listFindings(ctx, id, { board: "slow" }).find(f => f.plugin === "fx-check-a")).toMatchObject({ rule: "check.failed", severity: "info" });
}, 40_000);

test("the findings gate says so in data.reason; a stale revision does not", async () => {
  const { ctx, id } = await setup({ a: "FAIL" });
  await check(ctx, id, "a");
  const rev = (await get(ctx, id)).project.rev;
  const gate = await callOp(ctx, "canvas.board.set", { id, board: "a", expect_rev: rev, status: "ready" }, { inService: true }).catch(e => e);
  expect(gate).toMatchObject({ code: "conflict", data: { reason: "findings_block" } });
  const { toApiError } = await import("../src/api/errors");
  expect(toApiError(gate).data).toEqual({ reason: "findings_block" });
  const stale = await callOp(ctx, "canvas.board.set", { id, board: "a", expect_rev: rev + 5, status: "draft" }, { inService: true }).catch(e => e);
  expect(stale).toMatchObject({ code: "conflict" });
  expect((stale as { data?: unknown }).data).toBeUndefined();
}, 60_000);

test("board add with ready keeps the board a draft while a blocking finding is open, and says so", async () => {
  const { ctx, id, root } = await setup({ a: "<p>ok</p>" });
  writeFileSync(join(root, "bad.html"), "FAIL");
  const rev = (await get(ctx, id)).project.rev;
  const gate = await callOp(ctx, "canvas.board.add", { id, board: "bad", file: "bad.html", title: "Bad", status: "ready", expect_rev: rev }, { inService: true }).catch(e => e);
  expect(gate).toMatchObject({ code: "conflict", data: { reason: "findings_block" } });
  expect((gate as Error).message).toContain("board bad was added as a draft");
  expect((gate as { hint?: string }).hint).toContain(`pacer canvas board set ${id} bad --status ready`);
  const index = readIndexFile(root);
  expect(index.ok && index.index.boards.find(b => b.id === "bad")).toMatchObject({ status: "draft" });
}, 60_000);

test("ready and approved wait for blocking findings: the count is named, an agent cannot override", async () => {
  const { ctx, id, root } = await setup({ a: "FAIL" });
  await check(ctx, id, "a");
  await rejects(set(ctx, id, "a", { status: "ready" }), "conflict", /1 blocking finding/);
  await rejects(set(ctx, id, "a", { status: "approved" }, HUMAN), "conflict", /blocking/);
  await rejects(set(ctx, id, "a", { status: "ready", override_findings: true }), "not_allowed");
  expect((await status(ctx, id, "a")).status).toBe("draft");
  const state = await set(ctx, id, "a", { status: "ready", override_findings: true }, HUMAN);
  expect(state.boards.find(b => b.id === "a")!.status).toBe("ready");
  expect(JSON.parse(readFileSync(join(root, "canvas.json"), "utf8")).boards[0].status).toBe("ready");
  // override_findings with nothing to override is a mistake in the call.
  await rejects(set(ctx, id, "a", { title: "x", override_findings: true }, HUMAN), "invalid_input");
});

test("an override is kept for the board's content and lapses when the content changes", async () => {
  const { ctx, id, root } = await setup({ a: "FAIL" });
  await check(ctx, id, "a");
  await set(ctx, id, "a", { status: "ready", override_findings: true }, HUMAN);
  expect((await status(ctx, id, "a")).status).toBe("ready");
  // The content changes and still fails: the board is not ready on the person's earlier word.
  writeFileSync(join(root, "a.html"), "FAIL again");
  const waiting = await status(ctx, id, "a");
  expect(waiting.status).toBe("draft");
  expect(waiting.status_note ?? "").toMatch(/checking/);
  await check(ctx, id, "a");
  const shown = await status(ctx, id, "a");
  expect(shown.status).toBe("draft");
  expect(shown.status_note ?? "").toMatch(/blocking/);
});

test("a board that passes can be ready, and its findings go when the content stops failing", async () => {
  const { ctx, id, root } = await setup({ a: "FAIL" });
  await check(ctx, id, "a");
  expect(blocking(ctx, id, "a").length).toBe(1);
  writeFileSync(join(root, "a.html"), "fixed");
  render(ctx, id, "a");
  const state = await set(ctx, id, "a", { status: "ready" });
  expect(state.boards.find(b => b.id === "a")!.status).toBe("ready");
  expect(blocking(ctx, id, "a")).toEqual([]);
});

test("agent-written status in canvas.json cannot get past an open blocking finding", async () => {
  const { ctx, id, root } = await setup({ a: "FAIL", b: "FAIL" });
  await check(ctx, id, "a");
  await check(ctx, id, "b");
  const file = JSON.parse(readFileSync(join(root, "canvas.json"), "utf8"));
  file.boards[0].status = "ready";
  file.boards[1].status = "approved";
  writeFileSync(join(root, "canvas.json"), JSON.stringify(file));
  const a = await status(ctx, id, "a"), b = await status(ctx, id, "b");
  expect(a.status).toBe("draft");
  expect(b.status).toBe("draft");
  expect(a.status_note).toMatch(/blocking/);
  expect(b.status_note).toMatch(/blocking/);
});

test("with no check plugin enabled, ready works as before and takes no check", async () => {
  const { ctx, id } = await setup({ a: "FAIL" }, []);
  const began = Date.now();
  const state = await set(ctx, id, "a", { status: "ready" });
  expect(state.boards.find(b => b.id === "a")!.status).toBe("ready");
  expect(Date.now() - began).toBeLessThan(2000);
  expect(listFindings(ctx, id)).toEqual([]);
});

test("a project of another kind is not checked by this plugin", async () => {
  const { ctx, id } = await setup({ a: "FAIL" }, ["fx-check-a"], { kind: "other-kind" });
  expect(checkersFor(ctx, ["other-kind"])).toEqual([]);
  const state = await set(ctx, id, "a", { status: "ready" });
  expect(state.boards.find(b => b.id === "a")!.status).toBe("ready");
});

test("an absent or damaged layout report is reported as not verified, with the exact messages", async () => {
  const { ctx, id } = await setup({ a: "fine" });
  await runChecks(ctx, id, "a");
  const absent = listFindings(ctx, id, { board: "a" }).filter(f => f.rule === UNVERIFIED_RULE);
  expect(absent.length).toBeGreaterThan(0);
  expect(absent.every(f => f.message === UNVERIFIED_NO_RENDERER && f.plugin === "pacer")).toBe(true);
  expect(UNVERIFIED_NO_RENDERER).toBe("Not verified: no renderer");
  expect(UNVERIFIED_TRUNCATED).toBe("Not verified: report truncated");
});

test("a stored report that is cut short or malformed does not count as a report", async () => {
  const { ctx, id } = await setup({ a: "fine" });
  const now = reportKey(ctx, id, "a");
  for (const theme of ["light", "dark"] as const) {
    const path = reportPath(ctx, id, "a", now.key, checkViewport(now.board), theme);
    mkdirSync(join(path, ".."), { recursive: true });
    writeFileSync(path, '{"v":1,"truncated":');
  }
  await runChecks(ctx, id, "a");
  const unverified = listFindings(ctx, id, { board: "a" }).filter(f => f.rule === UNVERIFIED_RULE);
  expect(unverified.length).toBeGreaterThan(0);
  expect(unverified.every(f => f.message === UNVERIFIED_NO_RENDERER && f.severity === "block")).toBe(true);
  // A truncated report that parses is reported as cut short.
  render(ctx, id, "a", true);
  await runChecks(ctx, id, "a");
  expect(listFindings(ctx, id, { board: "a" }).some(f => f.rule === UNVERIFIED_RULE && f.message === UNVERIFIED_TRUNCATED)).toBe(true);
});

test("the plugin is given the board, the assets folder and no report path it cannot read", async () => {
  const { ctx, id, root } = await setup({ echo: "x" });
  await check(ctx, id, "echo");
  const f = listFindings(ctx, id, { board: "echo" }).find(x => x.plugin === "fx-check-a")!;
  const seen = JSON.parse(f.message);
  expect(seen.boardPath).toBe(join(root, "echo.html"));
  expect(seen.assetsPath).toBe(join(root, "system"));
  expect(seen.kind).toBe(CHECK_KIND);
});

test("an assets path that names something outside the project is never given to a plugin", async () => {
  for (const bad of ["/", "..", "../outside", "../../", ".git", ".", "/etc"]) {
    const { ctx, id, root } = await setup({ echo: "x" });
    const file = JSON.parse(readFileSync(join(root, "canvas.json"), "utf8"));
    file.system = { source: bad };
    writeFileSync(join(root, "canvas.json"), JSON.stringify(file));
    await check(ctx, id, "echo");
    const f = listFindings(ctx, id, { board: "echo" }).find(x => x.plugin === "fx-check-a");
    const given = f ? JSON.parse(f.message).assetsPath : null;
    expect(given === null || given.startsWith(root)).toBe(true);
    expect(given).not.toBe(root);
  }
});

test("a symlinked assets folder that leads out of the project is not granted", async () => {
  const { ctx, id, root } = await setup({ echo: "x" });
  const outside = realpathSync(tmpDir());
  mkdirSync(join(root, "link-parent"));
  symlinkSync(outside, join(root, "link-parent", "out"));
  const file = JSON.parse(readFileSync(join(root, "canvas.json"), "utf8"));
  file.system = { source: "link-parent/out" };
  writeFileSync(join(root, "canvas.json"), JSON.stringify(file));
  await check(ctx, id, "echo");
  const f = listFindings(ctx, id, { board: "echo" }).find(x => x.plugin === "fx-check-a");
  const given = f ? JSON.parse(f.message).assetsPath : null;
  expect(given === null || !given.startsWith(outside)).toBe(true);
});

test("kind and system survive when pacer rewrites canvas.json", async () => {
  const { ctx, id, root } = await setup({ a: "x" }, ["fx-check-a"], { kind: CHECK_KIND, system: { source: "system", sourceHash: "abc" } });
  await set(ctx, id, "a", { title: "Renamed" });
  const read = readIndexFile(root);
  expect(read.ok && read.index.kind).toBe(CHECK_KIND);
  expect(read.ok && read.index.system).toEqual({ source: "system", sourceHash: "abc" });
});

test("the same content is checked once: two calls at once share a run, and a change drops the stale result", async () => {
  const { ctx, id, root } = await setup({ a: "FAIL" });
  const [one, two] = await Promise.all([check(ctx, id, "a"), check(ctx, id, "a")]);
  expect(one.map(f => f.id)).toEqual(two.map(f => f.id));
  // Content changes while a run is out: what that run found is for the old content and is not stored.
  const run = check(ctx, id, "a");
  writeFileSync(join(root, "a.html"), "different now");
  await run;
  const next = await check(ctx, id, "a");
  expect(next.filter(f => f.plugin === "fx-check-a" && f.severity === "block")).toEqual([]);
  expect(blocking(ctx, id, "a")).toEqual([]);
});

test("findings are announced as events and survive a second identical run without a new event", async () => {
  const { ctx, id } = await setup({ a: "FAIL" });
  const count = () => eventsSince(ctx, 0, 3).events.filter(e => e.type === "canvas_finding").length;
  await check(ctx, id, "a");
  const first = count();
  expect(first).toBeGreaterThan(0);
  await check(ctx, id, "a");
  expect(count()).toBe(first);
});

test("the scheduler checks a project that changed, once, and settles", async () => {
  const { ctx, id, root } = await setup({ a: "FAIL" });
  const checks = startCanvasChecks(() => ctx, { debounceMs: 20, pollMs: 60_000 });
  try {
    render(ctx, id, "a");
    checks.poke(id);
    await checks.settled();
    expect(blocking(ctx, id, "a").length).toBe(1);
    writeFileSync(join(root, "a.html"), "ok");
    render(ctx, id, "a");
    checks.poke(id); checks.poke(id); checks.poke(id);
    await checks.settled();
    expect(blocking(ctx, id, "a")).toEqual([]);
  } finally { checks.stop(); }
});

test("disabling the check plugin removes the findings it made", async () => {
  const { ctx, id } = await setup({ a: "FAIL" });
  await check(ctx, id, "a");
  expect(listFindings(ctx, id).length).toBeGreaterThan(0);
  await disableChecker(ctx, "fx-check-a");
  await checkProject(ctx, id);
  expect(listFindings(ctx, id)).toEqual([]);
});

test("the finding operations: list filters, check.run needs the service in this process", async () => {
  const { ctx, id } = await setup({ a: "FAIL", b: "WARN" });
  await check(ctx, id, "a");
  await check(ctx, id, "b");
  const all = await callOp(ctx, "canvas.finding.list", { id }) as { findings: { board: string; severity: string }[] };
  expect(all.findings.some(f => f.board === "a" && f.severity === "block")).toBe(true);
  const warn = await callOp(ctx, "canvas.finding.list", { id, severity: "warn" }) as { findings: { board: string }[] };
  expect(warn.findings.every(f => f.board === "b")).toBe(true);
  const run = await callOp(ctx, "canvas.check.run", { id, board: "a" }, HUMAN) as { checked: number; checkers: string[]; findings: unknown[] };
  expect(run.checked).toBe(1);
  expect(run.checkers).toEqual(["fx-check-a"]);
});

// ---- Fix round 1 ----

const writeIndex = (root: string, change: (file: any) => void) => {
  const file = JSON.parse(readFileSync(join(root, "canvas.json"), "utf8"));
  change(file);
  writeFileSync(join(root, "canvas.json"), JSON.stringify(file));
};

test("C1: changing or removing kind in canvas.json does not take the gate away", async () => {
  for (const change of [(f: any) => { f.kind = "bogus-kind"; }, (f: any) => { delete f.kind; }]) {
    const { ctx, id, root } = await setup({ a: "FAIL" });
    await check(ctx, id, "a");
    writeIndex(root, f => { f.boards[0].status = "ready"; });
    expect((await status(ctx, id, "a")).status).toBe("draft");
    writeIndex(root, change);
    await checkProject(ctx, id);
    expect(blocking(ctx, id, "a").length).toBe(1);
    const shown = await status(ctx, id, "a");
    expect(shown.status).toBe("draft");
    expect(shown.status_note ?? "").toMatch(/blocking/);
    await rejects(set(ctx, id, "a", { status: "ready" }), "conflict", /blocking/);
  }
});

test("C1: an agent closing and reopening the project does not forget its kinds; only the person's reset does", async () => {
  const { ctx, id, root } = await setup({ a: "FAIL" });
  writeIndex(root, f => { f.kind = "bogus-kind"; });
  await callOp(ctx, "canvas.project.close", { id });
  const again = await callOp(ctx, "canvas.project.open", { path: root }) as ProjectState;
  expect(again.project.id).toBe(id);
  expect(projectCheckers(ctx, id).map(c => c.id)).toEqual(["fx-check-a"]);
  await check(ctx, id, "a");
  await rejects(set(ctx, id, "a", { status: "ready" }), "conflict", /blocking/);
  await rejects(callOp(ctx, "canvas.project.set", { id, forget_check_kinds: true }), "not_allowed");
  expect(projectCheckers(ctx, id).length).toBe(1);
  await callOp(ctx, "canvas.project.set", { id, forget_check_kinds: true }, HUMAN);
  expect(projectCheckers(ctx, id)).toEqual([]);
});

test("I1: an override lapses when the shared assets change, and is bound to the view", async () => {
  const { ctx, id, root } = await setup({ a: "FAIL" });
  await check(ctx, id, "a");
  await set(ctx, id, "a", { status: "ready", override_findings: true }, HUMAN);
  expect((await status(ctx, id, "a")).status).toBe("ready");
  // The board file is the same; the tokens it renders with are not.
  writeFileSync(join(root, "system", "tokens.css"), ":root{--x:2}");
  const waiting = await status(ctx, id, "a");
  expect(waiting.status).toBe("draft");
  render(ctx, id, "a");
  await runChecks(ctx, id, "a");
  const after = await status(ctx, id, "a");
  expect(after.status).toBe("draft");
  expect(after.status_note ?? "").toMatch(/blocking/);
  const key = reportKey(ctx, id, "a").key;
  expect(isOverridden(ctx, id, "base", "a", key)).toBe(false);
  expect(isOverridden(ctx, id, "task:t-other", "a", key)).toBe(false);
});

test("I2: outside the service nothing is checked, no finding is written and the gate fails closed", async () => {
  const { ctx, id } = await setup({ a: "FAIL" });
  const offline = (change: Record<string, unknown>, deps: object = {}) => callOp(ctx, "canvas.board.set", { id, board: "a", expect_rev: 0, ...change }, deps);
  // The service has not checked this content: an agent in its own process gets unavailable, not "no blocks".
  const rev = (await get(ctx, id)).project.rev;
  await rejects(callOp(ctx, "canvas.board.set", { id, board: "a", expect_rev: rev, status: "ready" }), "unavailable", /pacer/);
  await rejects(callOp(ctx, "canvas.board.set", { id, board: "a", expect_rev: rev, status: "approved" }, HUMAN), "unavailable", /start pacer/i);
  expect(listFindings(ctx, id)).toEqual([]);
  expect((await status(ctx, id, "a")).status).toBe("draft");
  void offline;
  // Once the service has checked the content, the stored blocks apply to a caller outside it as well.
  await check(ctx, id, "a");
  await rejects(callOp(ctx, "canvas.board.set", { id, board: "a", expect_rev: rev, status: "ready" }), "conflict", /blocking/);
  const before = listFindings(ctx, id).map(f => f.id);
  await callOp(ctx, "canvas.board.set", { id, board: "a", expect_rev: rev, status: "ready", override_findings: true }, HUMAN);
  expect(listFindings(ctx, id).map(f => f.id)).toEqual(before);
});

test("I2: approved from the terminal does not run a check; with no service and checks applying it says to start pacer", async () => {
  const { ctx, id } = await setup({ a: "FAIL" });
  const cli = { ...ctx, env: { ...ctx.env, PACER_API: "inprocess" } };
  const out = await canvasCmd(["board", "set", id, "a", "--status", "approved"], cli, { isTTY: true } as never);
  expect(out.code).not.toBe(0);
  expect(out.err).toMatch(/start pacer/i);
  expect(listFindings(ctx, id)).toEqual([]);
});

test("I3: an idle pass over many boards takes one scan, not one per board", async () => {
  const boards: Record<string, string> = {};
  for (let i = 0; i < 120; i++) boards[`b${i}`] = "ok ".repeat(10000);
  const { ctx, id } = await setup(boards);
  for (const b of Object.keys(boards)) render(ctx, id, b);
  await checkProject(ctx, id);
  const began = performance.now();
  expect(await checkProject(ctx, id)).toBe(0);
  expect(performance.now() - began).toBeLessThan(300);
}, 120_000);

test("I4: a board that was never checked is not shown ready while checks apply", async () => {
  const { ctx, id, root } = await setup({ a: "fine" });
  render(ctx, id, "a");
  await checkProject(ctx, id);
  writeIndex(root, f => { f.boards.push(entry("n", { status: "ready" })); });
  writeFileSync(join(root, "n.html"), "FAIL");
  const shown = await status(ctx, id, "n");
  expect(shown.status).toBe("draft");
  expect(shown.status_note ?? "").toMatch(/checking/);
});

test("I4: a project opened with checks applying shows a new ready board as checking before any check ran", async () => {
  const { ctx, id, root } = await setup({ a: "fine" });
  writeIndex(root, f => { f.boards.push(entry("n", { status: "ready" })); });
  writeFileSync(join(root, "n.html"), "FAIL");
  expect((await status(ctx, id, "n")).status).toBe("draft");
});

test("I5: the refusal tells a person how to proceed", async () => {
  const { ctx, id } = await setup({ a: "x" });
  await runChecks(ctx, id, "a");
  let person: any, agent: any;
  try { await set(ctx, id, "a", { status: "ready" }, HUMAN); } catch (e) { person = e; }
  try { await set(ctx, id, "a", { status: "ready" }); } catch (e) { agent = e; }
  expect(person.hint).toContain("--override-findings");
  expect(person.hint).toMatch(/open this project's canvas/i);
  expect(agent.hint).not.toContain("--override-findings");
  expect(agent.hint).toContain("pacer canvas findings");
});

test("M1: a board that is gone rejects the promise instead of throwing at the call", async () => {
  const { ctx, id } = await setup({ a: "x" });
  let threw = false, pending: Promise<unknown> | undefined;
  try { pending = runChecks(ctx, id, "nope"); } catch { threw = true; }
  expect(threw).toBe(false);
  await expect(pending).rejects.toBeDefined();
});

// ---- Fix round 2 ----

/** A clean board that was checked, edited after the plugin went away: it must read as it does with no check plugin. */
async function afterPluginGone(gone: (ctx: Ctx, root: string) => Promise<void>) {
  const { ctx, id, root } = await setup({ a: "fine" });
  await check(ctx, id, "a");
  await checkProject(ctx, id);
  await gone(ctx, root);
  writeIndex(root, f => { f.boards[0].status = "ready"; });
  writeFileSync(join(root, "a.html"), "edited");
  return { ctx, id, root };
}
const checks = (ctx: Ctx, id: string) => (async () => { const c = startCanvasChecks(() => ctx, { debounceMs: 5, pollMs: 60_000 }); try { c.poke(id); await c.settled(); } finally { c.stop(); } })();

test("R2: a plugin that is disabled, removed or refused leaves no board stuck on checking", async () => {
  const how: Record<string, (ctx: Ctx, root: string) => Promise<void>> = {
    disabled: async ctx => { await disableChecker(ctx, "fx-check-a"); },
    removed: async ctx => { await pluginRegistry(ctx).remove(ctx, "fx-check-a"); },
    refused: async ctx => { writeFileSync(join(ctx.pacerHome, "plugins", "fx-check-a", "pacer-plugin.json"), "{ not json"); },
  };
  for (const [name, gone] of Object.entries(how)) {
    const { ctx, id } = await afterPluginGone(gone);
    await checkProject(ctx, id);
    const shown = await status(ctx, id, "a");
    expect([name, shown.status, shown.status_note]).toEqual([name, "ready", undefined]);
    expect(projectCheckers(ctx, id)).toEqual([]);
  }
});

test("R2: a service started with the plugin already disabled settles the same way, and re-enabling checks again", async () => {
  const { ctx, id } = await afterPluginGone(async c => { await disableChecker(c, "fx-check-a"); });
  expect((await status(ctx, id, "a")).status_note ?? "").toMatch(/checking/);
  await checks(ctx, id);
  expect(await status(ctx, id, "a")).toMatchObject({ status: "ready" });
  // The remembered kind stays: the plugin back means the project is checked again.
  await enableChecker(ctx, "fx-check-a");
  expect(projectCheckers(ctx, id).map(c => c.id)).toEqual(["fx-check-a"]);
  writeFileSync(join(ctx.pacerHome, "x"), "");
  await checkProject(ctx, id);
  expect((await status(ctx, id, "a")).status_note ?? "").toMatch(/checking|blocking/);
});

test("R4: only kinds that an installed check plugin declares are remembered", async () => {
  const { ctx, id, root } = await setup({ a: "x" });
  for (let i = 0; i < 20; i++) {
    writeIndex(root, f => { f.kind = `junk-kind-${i}`; });
    await get(ctx, id);
  }
  expect(rememberedKinds(ctx, id)).toEqual([CHECK_KIND]);
});

// ---- Fix round 3 ----

/** Drives the checker to `failing` with content that really makes it exit. */
async function crashChecker(ctx: Ctx, id: string, root: string) {
  const state = () => pluginRegistry(ctx).list(ctx).find(p => p.id === "fx-check-a")!.state;
  for (let i = 0; i < 12 && state() !== "failing"; i++) {
    writeIndex(root, f => { f.boards.push(entry(`exit${i}`)); });
    writeFileSync(join(root, `exit${i}.html`), "x");
    await runChecks(ctx, id, `exit${i}`).catch(() => undefined);
    await Bun.sleep(300);
  }
  expect(state()).toBe("failing");
}

test("R5: a checker that keeps exiting is failing and keeps the gate closed; only a person ends it", async () => {
  const { ctx, id, root } = await setup({ a: "FAIL", b: "fine" });
  await check(ctx, id, "a");
  await check(ctx, id, "b");
  await set(ctx, id, "a", { status: "ready", override_findings: true }, HUMAN);
  await crashChecker(ctx, id, root);
  await checkProject(ctx, id);
  // The stored blocks and the person's override survive; nothing was wiped.
  expect(blocking(ctx, id, "a").some(f => f.rule === "fx-check-a.fail")).toBe(true);
  expect((await status(ctx, id, "a")).status).toBe("ready");
  // A board that changes (or is new) while the checker is failing is held, with a finding that says who and what to do.
  writeIndex(root, f => { f.boards[1].status = "ready"; });
  writeFileSync(join(root, "b.html"), "changed while failing");
  await checkProject(ctx, id);
  const held = await status(ctx, id, "b");
  expect(held.status).toBe("draft");
  const unavailable = listFindings(ctx, id, { board: "b" }).find(f => f.rule === "check.unavailable")!;
  expect(unavailable).toMatchObject({ plugin: "pacer", severity: "block" });
  expect(unavailable.message).toContain("fx-check-a");
  expect(unavailable.message).toMatch(/reset|disable/);
  await rejects(set(ctx, id, "b", { status: "ready" }), "conflict", /blocking/);
  // Resetting it checks again; disabling it settles the boards as with no check plugin.
  await enableChecker(ctx, "fx-check-a");
  await checkProject(ctx, id);
  expect(listFindings(ctx, id, { board: "b" }).some(f => f.rule === "check.unavailable")).toBe(false);
}, 120_000);

test("R5: `plugin enable` from another process (the CLI) resets a failing checker in the service, once, and the held boards are checked again", async () => {
  const { ctx, id, root } = await setup({ b: "fine" });
  await check(ctx, id, "b");
  await crashChecker(ctx, id, root);
  writeIndex(root, f => { f.boards[0].status = "ready"; });
  writeFileSync(join(root, "b.html"), "changed while failing");
  await checkProject(ctx, id);
  expect((await status(ctx, id, "b")).status).toBe("draft");
  const service = pluginRegistry(ctx), state = () => service.list(ctx).find(p => p.id === "fx-check-a")!.state;
  // Ordinary refreshes and polls do not reset it.
  for (let i = 0; i < 3; i++) { service.refresh(ctx); await checkProject(ctx, id); }
  expect(state()).toBe("failing");
  // The CLI is another process: its own registry over the same home. Its enable is the person's reset.
  const cli = new PluginRegistry({ bundled: [], spawnBundled: () => { throw new Error("no bundled plugins here"); } });
  await cli.enable(ctx, "fx-check-a", true);
  await cli.shutdown();
  service.refresh(ctx);
  expect(state()).not.toBe("failing");
  // The scheduler checks the held board again with no edit.
  await checkProject(ctx, id);
  expect(listFindings(ctx, id, { board: "b" }).some(f => f.rule === "check.unavailable")).toBe(false);
  // One enable gives one reset: it fails again when it keeps exiting, and refreshes do not clear that.
  await crashChecker(ctx, id, root);
  for (let i = 0; i < 3; i++) service.refresh(ctx);
  expect(state()).toBe("failing");
}, 180_000);

test("R5: the native door's enable (nativeReset in another Core) resets a failing checker in the service as well", async () => {
  const { ctx, id, root } = await setup({ b: "fine" });
  await crashChecker(ctx, id, root);
  const service = pluginRegistry(ctx);
  const other = new PluginRegistry({ bundled: [], spawnBundled: () => { throw new Error("no bundled plugins here"); } });
  other.refresh(ctx);
  other.nativeReset(ctx, "fx-check-a");
  await other.shutdown();
  service.refresh(ctx);
  expect(service.list(ctx).find(p => p.id === "fx-check-a")!.state).not.toBe("failing");
}, 120_000);

test("R5: with the native plugin host on, a marker from another process resets nothing, and the message does not promise that a CLI enable does", async () => {
  const { ctx, id, root } = await setup({ b: "fine" });
  await check(ctx, id, "b");
  await crashChecker(ctx, id, root);
  // From here on the service has the native owner's socket in its environment.
  ctx.env.PACER_HOST_SOCKET = join(ctx.pacerHome, "run", "host.sock");
  const service = pluginRegistry(ctx);
  const cli = new PluginRegistry({ bundled: [], spawnBundled: () => { throw new Error("no bundled plugins here"); } });
  await cli.enable(ctx, "fx-check-a", true);
  await cli.shutdown();
  service.refresh(ctx);
  expect(service.list(ctx).find(p => p.id === "fx-check-a")!.state).toBe("failing");
  writeIndex(root, f => { f.boards[0].status = "ready"; });
  writeFileSync(join(root, "b.html"), "changed while failing");
  await runChecks(ctx, id, "b");
  const held = listFindings(ctx, id, { board: "b" }).find(f => f.rule === "check.unavailable")!;
  expect(held.message).toContain("in the pacer app");
  expect(held.message).not.toContain("pacer plugin enable");
  delete ctx.env.PACER_HOST_SOCKET;
}, 120_000);

test("R5: the owner's refusal of a plugin it holds as failing is 'cannot answer', not an info check.failed", async () => {
  const { ctx, id, root } = await setup({ b: "fine" });
  const service = pluginRegistry(ctx);
  const { CoreError } = await import("../src/core/errors");
  const spy = spyOn(service, "call").mockImplementation((async () => { throw new CoreError("plugin_unavailable", "plugin fx-check-a is failing: 3 failures within a minute", "Enable the plugin through the pacer service."); }) as never);
  try {
    await check(ctx, id, "b").catch(() => undefined);
    const findings = listFindings(ctx, id, { board: "b" });
    expect(findings.some(f => f.rule === "check.unavailable" && f.severity === "block")).toBe(true);
    expect(findings.some(f => f.rule === "check.failed")).toBe(false);
    // Another refusal stays an info finding.
    spy.mockImplementation((async () => { throw new CoreError("plugin_unavailable", "plugin fx-check-a is waiting to restart after a crash"); }) as never);
    writeFileSync(join(root, "b.html"), "changed again");
    await check(ctx, id, "b").catch(() => undefined);
    const again = listFindings(ctx, id, { board: "b" });
    expect(again.some(f => f.rule === "check.failed" && f.severity === "info")).toBe(true);
    expect(again.some(f => f.rule === "check.unavailable")).toBe(false);
  } finally { spy.mockRestore(); }
}, 120_000);

test("a reset marker is written by rename, a link at its path is not followed, and an unreadable one resets nothing", async () => {
  const { ctx } = await setup({ b: "fine" });
  const dir = join(ctx.pacerHome, "plugin-resets");
  const target = join(ctx.pacerHome, "elsewhere");
  writeFileSync(target, "keep");
  command_rm(join(dir, "fx-check-a"));
  symlinkSync(target, join(dir, "fx-check-a"));
  const cli = new PluginRegistry({ bundled: [], spawnBundled: () => { throw new Error("none"); } });
  await cli.enable(ctx, "fx-check-a", true);
  await cli.shutdown();
  expect(readFileSync(target, "utf8")).toBe("keep");
  expect(lstatSync(join(dir, "fx-check-a")).isFile()).toBe(true);
  // A failed write is reported.
  command_rm(dir);
  writeFileSync(dir, "a file where the folder should be");
  const again = new PluginRegistry({ bundled: [], spawnBundled: () => { throw new Error("none"); } });
  await expect(again.enable(ctx, "fx-check-a", true)).rejects.toThrow(/could not be told to reset/);
  await again.shutdown();
}, 120_000);

test("I7: a checker that failed and recovers through enable releases its held board with no edit to the board", async () => {
  const { ctx, id, root } = await setup({ b: "fine" });
  await check(ctx, id, "b");
  await crashChecker(ctx, id, root);
  await checkProject(ctx, id);
  expect(listFindings(ctx, id, { board: "b" }).some(f => f.rule === "check.unavailable")).toBe(true);
  await enableChecker(ctx, "fx-check-a");
  await checkProject(ctx, id);
  expect(listFindings(ctx, id, { board: "b" }).some(f => f.rule === "check.unavailable")).toBe(false);
  expect(blocking(ctx, id, "b")).toEqual([]);
}, 120_000);

test("I8: with the checker failing before the first check, a person's override makes the board ready, and again after an edit and a new override", async () => {
  const { ctx, id, root } = await setup({ b: "fine" });
  await crashChecker(ctx, id, root);
  await set(ctx, id, "b", { status: "ready", override_findings: true }, HUMAN);
  expect((await status(ctx, id, "b")).status).toBe("ready");
  await checkProject(ctx, id);
  expect((await status(ctx, id, "b")).status).toBe("ready");
  writeFileSync(join(root, "b.html"), "edited while failing");
  await checkProject(ctx, id);
  await set(ctx, id, "b", { status: "ready", override_findings: true }, HUMAN);
  expect((await status(ctx, id, "b")).status).toBe("ready");
}, 120_000);

test("a plugin's own error that reads like the owner's refusal is a failed check, not 'cannot answer'", async () => {
  const { ctx, id } = await setup({ b: "fine" });
  const service = pluginRegistry(ctx);
  const { PluginReportedError } = await import("../src/core/errors");
  const spy = spyOn(service, "call").mockImplementation((async () => { throw new PluginReportedError("plugin_unavailable", "plugin fx-check-a is failing: all of it"); }) as never);
  try {
    await check(ctx, id, "b").catch(() => undefined);
    const findings = listFindings(ctx, id, { board: "b" });
    expect(findings.some(f => f.rule === "check.unavailable")).toBe(false);
    expect(findings.some(f => f.rule === "check.failed" && f.severity === "info")).toBe(true);
  } finally { spy.mockRestore(); }
}, 120_000);

test("with the native plugin host, an enable whose marker cannot be written still succeeds", async () => {
  const { ctx } = await setup({ b: "fine" });
  command_rm(join(ctx.pacerHome, "plugin-resets"));
  writeFileSync(join(ctx.pacerHome, "plugin-resets"), "a file where the folder should be");
  ctx.env.PACER_HOST_SOCKET = join(ctx.pacerHome, "run", "host.sock");
  const cli = new PluginRegistry({ bundled: [], spawnBundled: () => { throw new Error("none"); } });
  try { await expect(cli.enable(ctx, "fx-check-a", true)).resolves.toMatchObject({ id: "fx-check-a" }); }
  finally { delete ctx.env.PACER_HOST_SOCKET; await cli.shutdown(); }
}, 120_000);

test("nativeReset refreshes before it writes the marker, so a failed write does not skip the refresh", async () => {
  const { ctx } = await setup({ b: "fine" });
  command_rm(join(ctx.pacerHome, "plugin-resets"));
  writeFileSync(join(ctx.pacerHome, "plugin-resets"), "a file where the folder should be");
  const other = new PluginRegistry({ bundled: [], spawnBundled: () => { throw new Error("none"); } });
  other.refresh(ctx);
  const refresh = spyOn(other, "refresh");
  try {
    expect(() => other.nativeReset(ctx, "fx-check-a")).toThrow(/could not be told to reset/);
    expect(refresh).toHaveBeenCalledTimes(1);
  } finally { refresh.mockRestore(); await other.shutdown(); }
}, 120_000);

test("R5: disabling a failing checker settles the boards", async () => {
  const { ctx, id, root } = await setup({ b: "fine" });
  await check(ctx, id, "b");
  await crashChecker(ctx, id, root);
  writeIndex(root, f => { f.boards[0].status = "ready"; });
  writeFileSync(join(root, "b.html"), "changed while failing");
  await checkProject(ctx, id);
  expect((await status(ctx, id, "b")).status).toBe("draft");
  await disableChecker(ctx, "fx-check-a");
  await checkProject(ctx, id);
  expect(await status(ctx, id, "b")).toMatchObject({ status: "ready" });
}, 120_000);

test("R5: a plugin whose update needs a grant it was not given keeps the gate closed", async () => {
  const { ctx, id, root } = await setup({ a: "FAIL" });
  await check(ctx, id, "a");
  const manifestPath = join(ctx.pacerHome, "plugins", "fx-check-a", "pacer-plugin.json");
  const m = JSON.parse(readFileSync(manifestPath, "utf8"));
  m.version = "2.0.0"; m.capabilities = [{ name: "fs.read" }];
  writeFileSync(manifestPath, JSON.stringify(m));
  expect(pluginRegistry(ctx).list(ctx).find(p => p.id === "fx-check-a")!.state).toBe("needs_grant");
  writeIndex(root, f => { f.boards[0].status = "ready"; });
  await checkProject(ctx, id);
  expect(blocking(ctx, id, "a").length).toBeGreaterThan(0);
  expect((await status(ctx, id, "a")).status).toBe("draft");
});

test("R5: a single exit leaves one info finding for that board and nothing else changes", async () => {
  const { ctx, id } = await setup({ exit1: "x", b: "FAIL" });
  await check(ctx, id, "b");
  await check(ctx, id, "exit1");
  expect(listFindings(ctx, id, { board: "exit1" }).filter(f => f.plugin === "fx-check-a")).toMatchObject([{ rule: "check.failed", severity: "info" }]);
  expect(blocking(ctx, id, "b").some(f => f.rule === "fx-check-a.fail")).toBe(true);
}, 60_000);

test("R5: an executor session cannot enable, disable or remove a plugin, with or without a grant, nor allow a planner's use of its tools", () => {
  const ctx = checkHome();
  const executor = { ...ctx, env: { ...ctx.env, PACER_ROLE: "executor", PACER_TASK_ID: "t-20261207-000000-abcd" } };
  const grant = { ...ctx, env: { ...ctx.env, PACER_ROLE: "executor", PACER_WORK_GRANT: `pwg_${"0".repeat(64)}` } };
  for (const who of [executor, grant]) {
    for (const params of [{ id: "fx-check-a" }, { id: "fx-check-a", grant: true }, { id: "fx-check-a", grant: false }]) expect(() => assertCallerCanInvoke(who, "plugin.enable", params)).toThrow(/executor/);
    for (const op of ["plugin.disable", "plugin.remove"]) expect(() => assertCallerCanInvoke(who, op, { id: "fx-check-a" })).toThrow(/executor/);
    expect(() => assertCallerCanInvoke(who, "plugin.tool.allow", { plugin: "fx-check-a", allow: true })).toThrow(/executor/);
    // Reading is fine.
    for (const op of ["plugin.list", "plugin.doctor"]) expect(() => assertCallerCanInvoke(who, op, {})).not.toThrow();
  }
});
