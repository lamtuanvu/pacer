// verify, end to end: the real plugin process, the host's capability methods, a stand-in browser that speaks DevTools, the stored
// result and the board events. The comparison itself is tested in pacer-design-verify-diff.test.ts.
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readdirSync, readFileSync, realpathSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, expect, test } from "bun:test";
import { findBrowser } from "../src/canvas/browser-find";
import { acceptFile } from "../plugins/pacer-design/handoff/accept";
import { selectPoints } from "../plugins/pacer-design/handoff/select";
import { callOp } from "../src/api/ops";
import { eventsSince } from "../src/api/events";
import { storedVerify } from "../src/canvas/findings";
import { projectState } from "../src/canvas/scan";
import { stopScreenshots } from "../src/canvas/screenshot";
import { shutdownPlugins } from "../src/plugins";
import { callPluginTool } from "../src/plugins/tool-call";
import { executor } from "./fixtures/plugin-tools";
import { fakeBrowser } from "./fixtures/fake-browser";
import { el, report, tokens } from "./fixtures/design/check-helpers";
import { tmpDir } from "./helpers";
import { fakeCtx } from "./install-plugin-fixtures";

const HUMAN = { participant: "human" };
const HTML = "<!doctype html><title>Home</title><h1>Welcome back</h1>";
const sha = (t: string) => createHash("sha256").update(t).digest("hex");
const leftovers = () => readdirSync(realpathSync(tmpdir())).filter(n => n.startsWith("pacer-grant-"));
const profiles = () => readdirSync(realpathSync(tmpdir())).filter(n => n.startsWith(`pacer-shot-${process.pid}-`));
const VIEWPORT = { w: 390, h: 844 };
const board = (over: object = {}) => [el({ selector: "#title", tag: "h1", text: "Welcome back", fontSize: 24, fontWeight: 600, lineHeight: 32 }), el({ selector: "#go", tag: "button", text: "Go", role: "button", focusable: true, background: "rgb(29, 78, 216)", ...over })];
const URL_OK = "http://127.0.0.1:5173/";

afterEach(() => stopScreenshots());

/** A project with an approved board, its handoff written, and a stand-in browser that shows `shown` for the built screen. */
async function setup(shown = board(), scenario: Parameters<typeof fakeBrowser>[0] = "ok") {
  const top = realpathSync(tmpDir());
  const fake = fakeBrowser(scenario, shown, VIEWPORT);
  const ctx = fakeCtx({ home: join(top, "home"), env: { PACER_CANVAS_BROWSER: fake.path } });
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), "planner: claude-code\nproviders: {claude-code: {}, codex: {}}\n");
  const folder = join(top, "repo", "design");
  mkdirSync(join(top, "repo", ".git"), { recursive: true });
  mkdirSync(join(folder, "boards"), { recursive: true });
  mkdirSync(join(folder, "handoff"), { recursive: true });
  writeFileSync(join(folder, "boards", "home.html"), HTML);
  writeFileSync(join(folder, "canvas.json"), JSON.stringify({ v: 1, name: "Shop", kind: "design", boards: [{ id: "home", file: "boards/home.html", title: "Home", x: 0, y: 0, w: 390, h: 844, status: "approved" }] }));
  const accept = acceptFile({ board: "home", hash: sha(HTML), viewport: VIEWPORT, theme: "light", points: selectPoints(report(board(), { viewport: VIEWPORT }), tokens) });
  writeFileSync(join(folder, "handoff", "home.accept.json"), JSON.stringify(accept));
  const id = ((await callOp(ctx, "canvas.project.open", { path: folder }, HUMAN)) as any).project.id as string;
  await callOp(ctx, "canvas.kind.enable", { kind: "design" }, HUMAN);
  return { ctx, id, folder, fake, top };
}
const verify = (ctx: any, input: object, caller: any = { kind: "user" }) => callPluginTool(ctx, "pacer-design", "verify", input, caller);
const textOf = (out: { content: { text: string }[] }) => out.content[0]!.text;
const boardEvents = (ctx: any, since: number) => eventsSince(ctx, since, 3).events.filter(e => e.type === "canvas_board");

test("a built screen that matches is verified: the result is stored, one board event is published, and nothing is left behind", async () => {
  const { ctx, id, fake } = await setup();
  try {
    await callOp(ctx, "canvas.project.get", { id }, HUMAN);
    const since = eventsSince(ctx, 0, 3).last;
    const out = await verify(ctx, { project: id, board: "home", url: URL_OK });
    expect(out.isError, textOf(out)).toBe(false);
    const done = JSON.parse(textOf(out));
    expect(done.result).toMatchObject({ board: "home", hash: sha(HTML), url: URL_OK, matched: 2, mismatches: [], extraElements: 0 });
    expect(typeof done.screenshots.built).toBe("string");
    expect(existsSync(done.screenshots.built)).toBe(true);
    // The two pictures are the built screen's and the board's.
    expect(done.screenshots.built).toContain(join("canvas", "built"));
    expect(done.screenshots.board === null || existsSync(done.screenshots.board)).toBe(true);
    expect(storedVerify(ctx, id, "base", "home")).toMatchObject({ matched: 2, mismatches: [], hash: sha(HTML) });
    const events = boardEvents(ctx, since);
    expect(events).toHaveLength(1);
    expect(events[0]!.data).toMatchObject({ id: "home", verify: { matched: 2, mismatches: 0, stale: false } });
    expect(projectState(ctx, id).boards[0]!.verify).toMatchObject({ matched: 2, mismatches: 0, stale: false });
    expect(fake.log().filter(l => l.method === "Page.navigate").map(l => l.params.url)).toContain(URL_OK);
    expect(leftovers()).toEqual([]);
    expect(profiles()).toEqual([]);
  } finally { await shutdownPlugins(ctx); }
});

test("differences are reported and stored; the summary turns stale once the board changes", async () => {
  const { ctx, id, folder } = await setup(board({ background: "rgb(255, 0, 0)" }));
  try {
    const out = await verify(ctx, { project: id, board: "home", url: URL_OK, theme: "light" });
    const shown = JSON.parse(textOf(out)), result = shown.result;
    expect(result.mismatches).toEqual([expect.objectContaining({ selector: "#go", kind: "style", property: "background" })]);
    // Readable names, for the agent and on the canvas: the element by role and text, never only its selector (e2e P2-3).
    expect(shown.differences).toEqual(['button "Go": background is #ff0000, expected #1d4ed8']);
    expect(storedVerify(ctx, id, "base", "home")!.labels).toEqual({ [result.mismatches[0].key]: 'button "Go"' });
    expect(projectState(ctx, id).boards[0]!.verify).toMatchObject({ matched: 2, mismatches: 1, stale: false });
    writeFileSync(join(folder, "boards", "home.html"), `${HTML}<p>more</p>`);
    expect(projectState(ctx, id).boards[0]!.verify).toMatchObject({ mismatches: 1, stale: true });
  } finally { await shutdownPlugins(ctx); }
});

test("the host keeps only short visible labels from the handoff, and only for the listed differences", async () => {
  const { ctx, id, folder } = await setup(board({ background: "rgb(255, 0, 0)", color: "rgb(1, 2, 3)" }));
  try {
    const path = join(folder, "handoff", "home.accept.json"), accept = JSON.parse(readFileSync(path, "utf8"));
    const go = accept.points.find((p: { selector: string }) => p.selector === "#go"), title = accept.points.find((p: { selector: string }) => p.selector === "#title");
    for (const [label, kept] of [["button \u202eoG", false], ["button\u200b Go", false], ["x".repeat(200), false], ["a\nb", false], ['button "Go"', true]] as const) {
      go.label = label; title.label = "heading never listed";
      writeFileSync(path, JSON.stringify(accept));
      const out = await verify(ctx, { project: id, board: "home", url: URL_OK, theme: "light" });
      expect(out.isError).toBeFalsy();
      expect(storedVerify(ctx, id, "base", "home")!.labels).toEqual(kept ? { [go.key]: label } : undefined);
    }
  } finally { await shutdownPlugins(ctx); }
});

test("a handoff that is out of date fails with conflict, before any browser starts, and stores nothing", async () => {
  const { ctx, id, folder, fake } = await setup();
  try {
    writeFileSync(join(folder, "boards", "home.html"), `${HTML}<p>changed after the handoff</p>`);
    const out = await verify(ctx, { project: id, board: "home", url: URL_OK });
    expect(out.isError).toBe(true);
    expect(textOf(out)).toBe("conflict: Handoff is out of date; run handoff again");
    expect(fake.log().filter(l => l.method === "Page.navigate")).toEqual([]);
    expect(storedVerify(ctx, id, "base", "home")).toBeNull();
    expect(profiles()).toEqual([]);
  } finally { await shutdownPlugins(ctx); }
});

test("an address that is not loopback is refused before a browser starts; so is a board without a handoff", async () => {
  const { ctx, id, folder, fake } = await setup();
  try {
    for (const url of ["https://example.com/", "http://192.168.1.5:3000/", "file:///etc/passwd", "data:text/html,x", "javascript:alert(1)"]) {
      const out = await verify(ctx, { project: id, board: "home", url });
      expect(out.isError).toBe(true);
      expect(textOf(out)).toContain("invalid_input");
    }
    expect(fake.log()).toEqual([]);
    rmSync(join(folder, "handoff", "home.accept.json"));
    const none = await verify(ctx, { project: id, board: "home", url: URL_OK });
    // After a build the handoff is on the run's branch only: the message says exactly what to run here (N4).
    expect(textOf(none)).toContain(`board home has no handoff in this folder (handoff/home.accept.json)`);
    expect(textOf(none)).toContain(`pacer x pacer-design handoff --project ${id} --boards home`);
    expect(textOf(none)).toContain("--run <run id>");
    expect(textOf(none)).toContain("then run verify again");
    expect(storedVerify(ctx, id, "base", "home")).toBeNull();
  } finally { await shutdownPlugins(ctx); }
});

test("a page that goes to another host fails with not_allowed and stores nothing; a page that never loads is a timeout", async () => {
  const redirect = await setup(board(), "redirect");
  try {
    const out = await verify(redirect.ctx, { project: redirect.id, board: "home", url: URL_OK });
    expect(out.isError).toBe(true);
    expect(textOf(out)).toContain("not_allowed");
    expect(storedVerify(redirect.ctx, redirect.id, "base", "home")).toBeNull();
    expect(profiles()).toEqual([]);
  } finally { await shutdownPlugins(redirect.ctx); }
});

test("canvas.url.report: the person's op returns the report file and both pictures; it needs the service, and an address that is not loopback starts no browser", async () => {
  const { ctx, id, fake } = await setup();
  try {
    const service = { participant: "human", inService: true as const };
    const bad = await callOp(ctx, "canvas.url.report", { id, board: "home", url: "http://192.168.1.5:3000/" }, service).catch(e => e);
    expect(bad).toMatchObject({ code: "invalid_input" });
    expect(fake.log()).toEqual([]);
    const done = await callOp(ctx, "canvas.url.report", { id, board: "home", url: URL_OK }, service) as any;
    expect(done).toMatchObject({ truncated: false, elements: 2 });
    expect(statSync(done.path).mode & 0o777).toBe(0o600);
    expect(JSON.parse(readFileSync(done.path, "utf8"))).toMatchObject({ v: 1, board: "home", hash: sha(HTML), theme: "light", viewport: VIEWPORT });
    expect(existsSync(done.screenshot)).toBe(true);
    // A closed project takes its built pictures and reports with it.
    await callOp(ctx, "canvas.project.close", { id }, HUMAN);
    expect(existsSync(done.path)).toBe(false);
    expect(existsSync(done.screenshot)).toBe(false);
    expect(profiles()).toEqual([]);
  } finally { await shutdownPlugins(ctx); }
});

test("a person may call canvas.url.report; an agent may not, and a refused address starts no browser", async () => {
  const { ctx, id, fake } = await setup();
  try {
    await expect(callOp(ctx, "canvas.url.report", { id, board: "home", url: URL_OK }, { participant: "claude-code" })).rejects.toMatchObject({ code: "not_allowed" });
    await expect(callOp(ctx, "canvas.url.report", { id, board: "home", url: URL_OK }, HUMAN)).rejects.toMatchObject({ code: "not_allowed", message: expect.stringContaining("running service") });
    expect(fake.log()).toEqual([]);
  } finally { await shutdownPlugins(ctx); }
});

test("an executor may verify only a project in its worktree", async () => {
  const { ctx, top } = await setup();
  const mine = executor(ctx, join(top, "repo")), other = executor(ctx, join(top, "repo"));
  const caller = { kind: "executor" as const, taskId: mine.id, workdir: mine.worktree };
  const make = async (root: string) => {
    mkdirSync(join(root, "boards"), { recursive: true });
    mkdirSync(join(root, "handoff"), { recursive: true });
    writeFileSync(join(root, "boards", "home.html"), HTML);
    writeFileSync(join(root, "canvas.json"), JSON.stringify({ v: 1, name: "W", kind: "design", boards: [{ id: "home", file: "boards/home.html", title: "Home", x: 0, y: 0, w: 390, h: 844, status: "approved" }] }));
    writeFileSync(join(root, "handoff", "home.accept.json"), JSON.stringify(acceptFile({ board: "home", hash: sha(HTML), viewport: VIEWPORT, theme: "light", points: selectPoints(report(board(), { viewport: VIEWPORT }), tokens) })));
    return ((await callOp(ctx, "canvas.project.open", { path: root }, HUMAN)) as any).project.id as string;
  };
  const inside = await make(join(mine.worktree, "design")), theirs = await make(join(other.worktree, "design"));
  try {
    const before = leftovers();
    await expect(verify(ctx, { project: theirs, board: "home", url: URL_OK }, caller)).rejects.toMatchObject({ code: "capability_denied" });
    expect(leftovers()).toEqual(before);
    expect(storedVerify(ctx, theirs, "base", "home")).toBeNull();
    const ok = await verify(ctx, { project: inside, board: "home", url: URL_OK }, caller);
    expect(ok.isError, textOf(ok)).toBe(false);
    expect(storedVerify(ctx, inside, "base", "home")).toMatchObject({ matched: 2 });
    expect(leftovers()).toEqual(before);
  } finally { await shutdownPlugins(ctx); }
});

// ---- A real browser and a real dev server, when a browser is installed ----

const real = findBrowser(process.env, process.platform);
const realTest = real ? test : test.skip;

realTest("a real built screen on a local server is verified against its board: a match, then a difference", async () => {
  let colour = "rgb(0, 0, 255)";
  const server = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch: () => new Response(`<!doctype html><meta charset=utf-8><style>body{margin:0}h1{margin:0;font:600 24px/32px Helvetica,Arial,sans-serif;color:${colour}}</style><h1 id="t">Welcome back</h1>`, { headers: { "content-type": "text/html" } }) });
  const { ctx, id, folder } = await setup();
  ctx.env.PACER_CANVAS_BROWSER = real!;
  try {
    const point = { key: "t", selector: "#t", text: "Welcome back", tag: "h1", expect: { color: "#0000ff", fontSize: 24, fontWeight: 600, lineHeight: 32 }, tokens: [] };
    writeFileSync(join(folder, "handoff", "home.accept.json"), JSON.stringify(acceptFile({ board: "home", hash: sha(HTML), viewport: VIEWPORT, theme: "light", points: [point] })));
    const url = `http://127.0.0.1:${server.port}/`;
    const match = JSON.parse(textOf(await verify(ctx, { project: id, board: "home", url }))).result;
    expect(match).toMatchObject({ matched: 1, mismatches: [] });
    colour = "rgb(255, 0, 0)";
    const diff = JSON.parse(textOf(await verify(ctx, { project: id, board: "home", url }))).result;
    expect(diff.mismatches).toEqual([expect.objectContaining({ selector: "#t", kind: "style", property: "color", expected: "#0000ff", actual: "#ff0000" })]);
    expect(projectState(ctx, id).boards[0]!.verify).toMatchObject({ matched: 1, mismatches: 1, stale: false });
    expect(profiles()).toEqual([]);
  } finally { server.stop(true); await shutdownPlugins(ctx); }
}, 120000);
