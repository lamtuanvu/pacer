// The layout report's service side: the broker's internal action, the upload route and the stored file.
import { expect, test } from "bun:test";
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, readdirSync, readFileSync, realpathSync, statSync, truncateSync, utimesSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { InProcessClient } from "../src/api/client";
import { eventsSince } from "../src/api/events";
import { callOp } from "../src/api/ops";
import { clientControl } from "../src/clients/control";
import { pruneReports, REPORT_MAX_BYTES, reportKey, reportPath, requestReport, type ReportElement } from "../src/canvas/report";
import { REPORT_POLL_MS, REPORT_TIMEOUT_MS, REPORT_UNCLAIMED_MS, reportUploadSchema } from "../src/canvas/report-schema";
import type { ProjectState } from "../src/canvas/scan";
import { canvasReportRoute } from "../src/serve/canvas-report";
import { createTask, updateTask } from "../src/tasks/store";
import type { Ctx } from "../src/types";
import { fakeCtx, tmpDir } from "./helpers";

const HUMAN = { participant: "human" };
const V = { w: 400, h: 300 };
const opts = { viewport: V, theme: "light" as const };
const element = (over: Partial<ReportElement> = {}): ReportElement => ({
  selector: "#a", tag: "p", rect: { x: 0, y: 0, w: 10, h: 10 }, text: "hi", color: "rgb(0, 0, 0)", background: "rgba(0, 0, 0, 0)",
  fontFamily: "Arial", fontSize: 16, fontWeight: 400, lineHeight: 19.2, radius: [0, 0, 0, 0], padding: [0, 0, 0, 0], gap: null,
  overflowX: false, overflowY: false, clipped: false, role: null, name: null, focusable: false, href: null, ...over,
});

async function fixture(ctx: Ctx = fakeCtx()) {
  const root = join(realpathSync(tmpDir()), "design");
  mkdirSync(join(root, "system"), { recursive: true });
  writeFileSync(join(root, "canvas.json"), JSON.stringify({ v: 1, name: "App", boards: [
    { id: "a", file: "a.html", title: "A", x: 0, y: 0, w: 400, h: 300, status: "draft" },
    { id: "p", file: "a.html", title: "P", x: 0, y: 0, w: 400.5, h: 700, status: "draft", viewport: "phone" }] }));
  writeFileSync(join(root, "a.html"), "<p>a one</p>");
  writeFileSync(join(root, "system", "tokens.css"), ":root{--x:1}");
  const state = await callOp(ctx, "canvas.project.open", { path: root }, HUMAN) as ProjectState;
  return { ctx, root, id: state.project.id, token: state.project.token };
}

const post = (ctx: Ctx, id: string, worker: string, body: string) => canvasReportRoute(new Request(`http://127.0.0.1/v3/canvas/report/${id}`, {
  method: "POST", headers: { "X-Pacer-Client-Worker": worker }, body }), ctx);

type Claimed = { request_id: string; action: Record<string, any> };
/** A fake page showing a project's canvas: claims report requests and answers each with `answer`. */
async function page(ctx: Ctx, project: string, answer: (claimed: Claimed, worker: string, n: number) => Promise<string | undefined>, features = [`canvas.report:${project}`], window = "main") {
  const { client_id, worker_token } = await callOp(ctx, "client.control.enroll", { kind: "app", window, ...(features.length ? { features } : {}) }) as { client_id: string; worker_token: string };
  const claims: Claimed[] = [];
  let on = true;
  const done = (async () => {
    while (on) {
      const claimed = await callOp(ctx, "client.control.claim", { client_id, worker_token }) as Claimed | null;
      if (!claimed) { await Bun.sleep(5); continue; }
      claims.push(claimed);
      const error = await answer(claimed, worker_token, claims.length);
      await callOp(ctx, "client.control.complete", { request_id: claimed.request_id, worker_token, ...(error ? { error } : { result: {} }) }).catch(() => {});
    }
  })();
  return { client_id, worker_token, claims, stop: async () => { on = false; await done; } };
}
const upload = (ctx: Ctx, elements: unknown[] = [element()], truncated = false) => async (c: Claimed, worker: string) => {
  const res = await post(ctx, c.request_id, worker, JSON.stringify({ v: 1, truncated, elements }));
  return res!.ok ? undefined : "client_failed";
};
const failure = async (p: Promise<unknown>) => { try { await p; } catch (e) { return e as { code: string; message: string; data?: unknown }; } throw new Error("did not fail"); };

test("no page on the project's canvas: no_renderer, also when a tray, an older page, another screen or another canvas is open", async () => {
  const { ctx, id } = await fixture();
  expect(await failure(requestReport(ctx, id, "a", opts))).toMatchObject({ code: "unavailable", message: "no_renderer", data: { reason: "no_renderer" } });
  const tray = await page(ctx, id, upload(ctx), [`canvas.report:${id}`], "tray"), old = await page(ctx, id, upload(ctx), []), bare = await page(ctx, id, upload(ctx), ["canvas.report"]);
  const elsewhere = await page(ctx, (await fixture(ctx)).id, upload(ctx));
  try {
    expect(await failure(requestReport(ctx, id, "a", opts))).toMatchObject({ message: "no_renderer" });
    expect(await failure(callOp(ctx, "canvas.board.report", { id, board: "a" }))).toMatchObject({ code: "unavailable", message: "no_renderer" });
  } finally { for (const p of [tray, old, bare, elsewhere]) { await p.stop(); expect(p.claims).toEqual([]); } }
});

test("a connected page's report is stored 0600 and served again without a second request", async () => {
  const { ctx, id, token } = await fixture();
  const p = await page(ctx, id, upload(ctx));
  try {
    const first = await requestReport(ctx, id, "a", opts);
    expect(first.report).toMatchObject({ v: 1, board: "a", viewport: V, theme: "light", truncated: false, elements: [element()] });
    expect(statSync(first.path).mode & 0o777).toBe(0o600);
    expect(statSync(join(first.path, "..")).mode & 0o777).toBe(0o700);
    expect(JSON.parse(readFileSync(first.path, "utf8"))).toEqual(first.report);
    expect(first.path).toBe(reportPath(ctx, id, "a", reportKey(ctx, id, "a").key, V, "light"));
    expect(await requestReport(ctx, id, "a", opts)).toEqual(first);
    expect(p.claims).toHaveLength(1);
    expect(p.claims[0]!.action).toEqual({ type: "canvas.report", project: id, view: "base", board: "a", hash: first.report.hash, viewport: V, theme: "light", timeout_ms: expect.any(Number) });
    expect((await requestReport(ctx, id, "a", { ...opts, theme: "dark" })).path).not.toBe(first.path);
    expect(p.claims).toHaveLength(2);
    // The page is told at once, and neither the event nor the action carries the preview token or a credential.
    const events = eventsSince(ctx, 0, 3).events.filter(e => e.type === "control");
    expect(events.length).toBeGreaterThan(0);
    for (const s of [JSON.stringify(events), JSON.stringify(p.claims)]) { expect(s).not.toContain(token); expect(s).not.toContain(p.worker_token); }
    expect(JSON.stringify(await callOp(ctx, "client.control.targets", {}))).not.toContain("features");
  } finally { await p.stop(); }
});

test("a page's measured page colour is stored with the report and served again; an upload without one still is", async () => {
  const { ctx, id } = await fixture();
  const p = await page(ctx, id, async (c, worker) => {
    const body = c.action.theme === "dark" ? { v: 1, truncated: false, elements: [element()], pageBackground: "rgb(18, 18, 18)" } : { v: 1, truncated: false, elements: [element()] };
    return (await post(ctx, c.request_id, worker, JSON.stringify(body)))!.ok ? undefined : "client_failed";
  });
  try {
    const dark = await requestReport(ctx, id, "a", { ...opts, theme: "dark" });
    expect(dark.report.pageBackground).toBe("rgb(18, 18, 18)");
    expect(JSON.parse(readFileSync(dark.path, "utf8")).pageBackground).toBe("rgb(18, 18, 18)");
    expect(await requestReport(ctx, id, "a", { ...opts, theme: "dark" })).toEqual(dark);
    const light = await requestReport(ctx, id, "a", opts);
    expect(light.report).not.toHaveProperty("pageBackground");
    expect(await requestReport(ctx, id, "a", opts)).toEqual(light);
    expect(p.claims).toHaveLength(2);
  } finally { await p.stop(); }
  expect(reportUploadSchema.safeParse({ v: 1, truncated: false, elements: [], pageBackground: "x".repeat(201) }).success).toBe(false);
  expect(reportUploadSchema.safeParse({ v: 1, truncated: false, elements: [], pageBackground: 7 }).success).toBe(false);
});

test("a damaged stored report is made again", async () => {
  const { ctx, id } = await fixture();
  const p = await page(ctx, id, upload(ctx));
  try {
    const first = await requestReport(ctx, id, "a", opts);
    for (const bad of ["{", JSON.stringify({ ...first.report, theme: "dark" }), JSON.stringify({ ...first.report, elements: [{}] })]) {
      writeFileSync(first.path, bad);
      expect(await requestReport(ctx, id, "a", opts)).toEqual(first);
    }
    expect(p.claims).toHaveLength(4);
  } finally { await p.stop(); }
});

test("changing the board or a shared asset makes a new report", async () => {
  const { ctx, root, id } = await fixture();
  const p = await page(ctx, id, upload(ctx));
  try {
    const paths = [(await requestReport(ctx, id, "a", opts)).path];
    writeFileSync(join(root, "system", "tokens.css"), ":root{--x:22}");
    paths.push((await requestReport(ctx, id, "a", opts)).path);
    writeFileSync(join(root, "a.html"), "<p>a two</p>");
    paths.push((await requestReport(ctx, id, "a", opts)).path);
    expect(new Set(paths).size).toBe(3);
    expect(p.claims).toHaveLength(3);
  } finally { await p.stop(); }
});

test("a report of a board that changed while it rendered is refused", async () => {
  const { ctx, root, id } = await fixture();
  const p = await page(ctx, id, async (c, worker) => { writeFileSync(join(root, "a.html"), "<p>changed</p>"); return upload(ctx)(c, worker); });
  try { expect(await failure(requestReport(ctx, id, "a", opts))).toMatchObject({ code: "conflict" }); } finally { await p.stop(); }
});

test("callers asking for the same report share one request, and other requests wait their turn on the page", async () => {
  const { ctx, id } = await fixture();
  let at = 0, most = 0;
  const p = await page(ctx, id, async (c, worker) => { most = Math.max(most, ++at); await Bun.sleep(30); const r = await upload(ctx)(c, worker); at--; return r; });
  try {
    const all = await Promise.all([opts, opts, { ...opts, theme: "dark" as const }, { ...opts, viewport: { w: 500, h: 300 } }].map(o => requestReport(ctx, id, "a", o)));
    expect(all[0]).toEqual(all[1]!);
    expect(p.claims).toHaveLength(3);
    expect(most).toBe(1);
  } finally { await p.stop(); }
});

test("a request nobody answers times out, and the page is free for the next one", async () => {
  const { ctx, id } = await fixture();
  const p = await page(ctx, id, async (c, worker, n) => { if (n === 1) await Bun.sleep(400); return n === 1 ? undefined : upload(ctx)(c, worker); });
  try {
    expect(await failure(requestReport(ctx, id, "a", opts, { timeoutMs: 150 }))).toMatchObject({ code: "unavailable", message: "timeout", data: { reason: "timeout" } });
    expect((await requestReport(ctx, id, "a", opts)).report.elements).toHaveLength(1);
  } finally { await p.stop(); }
});

test("a page that fails, or says it is done without a report, fails the request at once", async () => {
  const { ctx, id } = await fixture();
  let answer: string | undefined = "client_failed";
  const p = await page(ctx, id, async () => answer);
  try {
    expect(await failure(requestReport(ctx, id, "a", opts))).toMatchObject({ code: "unavailable", message: "report_failed" });
    answer = undefined;
    expect(await failure(requestReport(ctx, id, "a", opts))).toMatchObject({ code: "unavailable", message: "report_failed" });
    // Finished requests do not pile up in the broker that every client shares.
    expect(clientControl(ctx.pacerHome).stored(p.claims[0]!.request_id)).toBeUndefined();
  } finally { await p.stop(); }
});

test("an upload is checked: credential, schema, size and JSON", async () => {
  const { ctx, id, token } = await fixture();
  const got: number[] = [];
  const bodies = ["{", JSON.stringify({ v: 1, truncated: false, elements: [{ ...element(), extra: 1 }] }), JSON.stringify({ v: 1, truncated: false, elements: [element({ text: "x".repeat(201) })] }),
    JSON.stringify({ v: 1, truncated: false, elements: Array.from({ length: 5001 }, () => 1) }), " ".repeat(REPORT_MAX_BYTES + 1)];
  const other = await callOp(ctx, "client.control.enroll", { kind: "app", window: "tray" }) as { worker_token: string };
  const p = await page(ctx, id, async (c, worker) => {
    got.push((await post(ctx, c.request_id, other.worker_token, "{}"))!.status, (await post(ctx, c.request_id, "", "{}"))!.status, (await post(ctx, crypto.randomUUID(), worker, "{}"))!.status);
    for (const body of bodies) got.push((await post(ctx, c.request_id, worker, body))!.status);
    return "client_failed";
  });
  try {
    await failure(requestReport(ctx, id, "a", opts));
    expect(got).toEqual([403, 403, 404, 400, 400, 400, 400, 413]);
    expect(existsSync(reportPath(ctx, id, "a", reportKey(ctx, id, "a").key, V, "light"))).toBe(false);
  } finally { await p.stop(); }
  // The preview token a board can write into its own text is not stored.
  const q = await page(ctx, id, upload(ctx, [element({ text: `/canvas-preview/${token}/x` })]));
  try {
    const { path, report } = await requestReport(ctx, id, "a", opts);
    expect(readFileSync(path, "utf8")).not.toContain(token);
    expect(JSON.stringify(report)).not.toContain(token);
  } finally { await q.stop(); }
});

test("canvas.board.report answers with the path and counts, at the board's own size unless told otherwise", async () => {
  const { ctx, id } = await fixture();
  const p = await page(ctx, id, upload(ctx, [element(), element()], true));
  try {
    expect(await callOp(ctx, "canvas.board.report", { id, board: "a" })).toEqual({ path: expect.stringContaining("400x300-light"), truncated: true, elements: 2 });
    expect(await callOp(ctx, "canvas.board.report", { id, board: "p", theme: "dark" })).toMatchObject({ path: expect.stringContaining("375x700-dark") });
    expect(await callOp(ctx, "canvas.board.report", { id, board: "a", view: "base", viewport: { w: 390, h: 844 } })).toMatchObject({ path: expect.stringContaining("390x844-light") });
    expect(await failure(callOp(ctx, "canvas.board.report", { id, board: "nope" }))).toMatchObject({ code: "not_found" });
    expect(await failure(callOp(ctx, "canvas.board.report", { id, board: "a", viewport: { w: 0, h: 1 } }))).toMatchObject({ code: "invalid_input" });
    expect(await failure(callOp(ctx, "canvas.board.report", { id, board: "a", theme: "../x" }))).toMatchObject({ code: "invalid_input" });
  } finally { await p.stop(); }
});

test("nobody can ask for a report through client.control.request", async () => {
  const { ctx, id } = await fixture();
  const { client_id } = await callOp(ctx, "client.control.enroll", { kind: "app", window: "main", features: [`canvas.report:${id}`, "later"] }) as { client_id: string };
  expect(await failure(callOp(ctx, "client.control.request", { client_id, action: { type: "canvas.report", project: id, view: "base", board: "a", hash: "x", viewport: V, theme: "light" } }))).toMatchObject({ code: "invalid_input" });
  // The canvas's report worker is no target for the actions a page takes.
  expect(await callOp(ctx, "client.control.targets", {})).toEqual([]);
  expect(await failure(callOp(ctx, "client.control.request", { client_id, action: { type: "theme.get" } }))).toMatchObject({ code: "not_found" });
  const main = await callOp(ctx, "client.control.enroll", { kind: "app", window: "main" }) as { client_id: string };
  expect(await failure(callOp(ctx, "client.control.request", { client_id: main.client_id, action: { type: "canvas.report", project: id, view: "base", board: "a", hash: "x", viewport: V, theme: "light" } }))).toMatchObject({ code: "invalid_input" });
});

test("without a running service the operation is refused", async () => {
  const ctx = fakeCtx(), client = new InProcessClient(() => ctx, { protocol: 3 });
  for (const op of ["canvas.board.report", "canvas.board.screenshot"]) expect(await failure(client.call(op, { id: "cnv_aaaaaaaaaa", board: "a" }))).toMatchObject({ code: "not_allowed" });
});

test("the upload route sits behind the service's own authentication", async () => {
  const { startServer } = await import("../src/serve/http");
  const { ctx, id } = await fixture();
  const server = startServer(() => ctx, { port: 0, listener: false });
  const url = (r: string) => `http://127.0.0.1:${server.port}/v3/canvas/report/${r}`;
  const statuses: number[] = [];
  const p = await page(ctx, id, async (c, worker) => {
    const body = JSON.stringify({ v: 1, truncated: false, elements: Array.from({ length: 2000 }, () => element()) });
    statuses.push((await fetch(url(c.request_id), { method: "POST", headers: { "X-Pacer-Client-Worker": worker }, body })).status);
    statuses.push((await fetch(url(c.request_id), { headers: { Authorization: `Bearer ${server.token}` } })).status);
    statuses.push((await fetch(url(c.request_id), { method: "POST", headers: { Authorization: `Bearer ${server.token}`, "X-Pacer-Client-Worker": worker }, body })).status);
    return undefined;
  });
  try {
    expect((await requestReport(ctx, id, "a", opts)).report.elements).toHaveLength(2000); // more than the 256 KiB an operation may carry
    expect(statuses).toEqual([401, 405, 200]);
  } finally { await p.stop(); server.stop(); }
});

test("a closed or reloaded tab takes no report from the page that is there", async () => {
  const { ctx, id } = await fixture();
  await callOp(ctx, "client.control.enroll", { kind: "app", window: "main", features: [`canvas.report:${id}`] }); // gone, its lease still runs
  const p = await page(ctx, id, async (c, worker) => { await Bun.sleep(300); return upload(ctx)(c, worker); });
  await callOp(ctx, "client.control.enroll", { kind: "app", window: "main", features: [`canvas.report:${id}`] });
  try {
    await Promise.all((["light", "dark"] as const).map(theme => requestReport(ctx, id, "a", { ...opts, theme }, { timeoutMs: 5000, unclaimedMs: 100 })));
    expect(p.claims).toHaveLength(2);
  } finally { await p.stop(); }
});

test("only closed tabs left: no_renderer soon, and at once the next time", async () => {
  const { ctx, id } = await fixture();
  await callOp(ctx, "client.control.enroll", { kind: "app", window: "main", features: [`canvas.report:${id}`] });
  expect(await failure(requestReport(ctx, id, "a", opts, { unclaimedMs: 100 }))).toMatchObject({ message: "no_renderer" });
  expect(await failure(requestReport(ctx, id, "a", opts, { unclaimedMs: 60000 }))).toMatchObject({ message: "no_renderer" });
});

test("a page is told how long it has, less what the request waited, and a late upload changes nothing", async () => {
  const { ctx, id } = await fixture();
  const path = reportPath(ctx, id, "a", reportKey(ctx, id, "a").key, V, "light"), late: number[] = [];
  const p = await page(ctx, id, async (c, worker, n) => {
    if (n === 1) { await Bun.sleep(300); return "client_failed"; }
    await Bun.sleep(c.action.timeout_ms + 100);
    late.push((await post(ctx, c.request_id, worker, JSON.stringify({ v: 1, truncated: false, elements: [element()] })))!.status);
    return undefined;
  });
  try {
    const first = failure(requestReport(ctx, id, "a", { ...opts, theme: "dark" }, { timeoutMs: 2000 }));
    expect(await failure(requestReport(ctx, id, "a", opts, { timeoutMs: 900 }))).toMatchObject({ message: "timeout" });
    await first;
    while (!late.length) await Bun.sleep(10);
    expect(p.claims[1]!.action.timeout_ms).toBeLessThanOrEqual(650);
    expect(late).toEqual([404]);
    expect(existsSync(path)).toBe(false);
  } finally { await p.stop(); }
});

test("an upload whose body ends after the deadline is refused and stores nothing", async () => {
  const { ctx, id } = await fixture();
  const path = reportPath(ctx, id, "a", reportKey(ctx, id, "a").key, V, "light");
  let status = 0;
  const p = await page(ctx, id, async (c, worker) => {
    const body = new ReadableStream<Uint8Array>({ async pull(out) { await Bun.sleep(500); out.enqueue(new TextEncoder().encode(JSON.stringify({ v: 1, truncated: false, elements: [element()] }))); out.close(); } });
    status = (await canvasReportRoute(new Request(`http://127.0.0.1/v3/canvas/report/${c.request_id}`, { method: "POST", headers: { "X-Pacer-Client-Worker": worker }, body, duplex: "half" } as RequestInit), ctx))!.status;
    return undefined;
  });
  try {
    expect(await failure(requestReport(ctx, id, "a", opts, { timeoutMs: 200 }))).toMatchObject({ message: "timeout" });
    while (!status) await Bun.sleep(10);
    expect(status).toBe(404);
    expect(existsSync(path)).toBe(false);
  } finally { await p.stop(); }
});

test("an executor gets no report of another task's view or of a project that is not its own", async () => {
  const { ctx, id } = await fixture();
  const repo = realpathSync(tmpDir()), git = (...args: string[]) => execFileSync("git", ["-C", repo, "-c", "user.name=T", "-c", "user.email=t@example.com", ...args], { stdio: "pipe" });
  mkdirSync(join(repo, "design"));
  writeFileSync(join(repo, "design", "canvas.json"), JSON.stringify({ v: 1, name: "R", boards: [{ id: "a", file: "a.html", title: "A", x: 0, y: 0, w: 400, h: 300, status: "draft" }] }));
  writeFileSync(join(repo, "design", "a.html"), "<p>base</p>");
  git("init", "-q"); git("add", "."); git("commit", "-qm", "x");
  const shared = (await callOp(ctx, "canvas.project.open", { path: join(repo, "design") }, HUMAN) as ProjectState).project.id;
  const [mine, theirs] = ["mine", "theirs"].map(name => {
    const worktree = join(realpathSync(tmpDir()), "wt");
    git("worktree", "add", "-q", "--detach", worktree);
    writeFileSync(join(worktree, "design", "a.html"), `<p>${name}</p>`);
    const task = createTask(ctx, { brief: { goal: name, repo }, kind: null, requestedExecutor: null, timeoutS: 600 });
    updateTask(ctx, task.id, t => { t.state = "running"; t.worktree = worktree; });
    return task.id;
  }) as [string, string];
  const executor: Ctx = { ...ctx, env: { ...ctx.env, PACER_ROLE: "executor", PACER_TASK_ID: mine } };
  const p = await page(ctx, shared, upload(ctx)), q = await page(ctx, id, upload(ctx));
  try {
    expect(await failure(callOp(executor, "canvas.board.report", { id: shared, board: "a", view: `task:${theirs}` }))).toMatchObject({ code: "not_found" });
    expect(await failure(callOp(executor, "canvas.board.report", { id, board: "a" }))).toMatchObject({ code: "not_allowed" });
    expect([...p.claims, ...q.claims]).toEqual([]);
    // That view does have the board: the person gets it. The executor gets its own.
    await callOp(ctx, "canvas.board.report", { id: shared, board: "a", view: `task:${theirs}` }, HUMAN);
    await callOp(executor, "canvas.board.report", { id: shared, board: "a" });
    expect(p.claims.map(c => c.action.view)).toEqual([`task:${theirs}`, `task:${mine}`]);
  } finally { await p.stop(); await q.stop(); }
});

test("a page that finds the request by its own poll is not dropped: poll and unclaimed limit fit inside the deadline", () => {
  expect(REPORT_POLL_MS * 1.5).toBeLessThanOrEqual(REPORT_UNCLAIMED_MS);
  expect(REPORT_UNCLAIMED_MS + 8000).toBeLessThanOrEqual(REPORT_TIMEOUT_MS);
});

test("stored reports are kept within a size, and go with their board or project, as pictures do", async () => {
  const { ctx, id } = await fixture(), reports = join(ctx.pacerHome, "canvas", "reports");
  const add = (project: string, board: string, name: string, size: number, age: number) => {
    const path = join(reports, project, board, name);
    mkdirSync(join(path, ".."), { recursive: true });
    writeFileSync(path, ""); truncateSync(path, size); utimesSync(path, Date.now() / 1000 - age, Date.now() / 1000 - age);
    return path;
  };
  const oldest = add("cnv_gone", "x", "1.json", 60, 300), older = add(id, "p", "2.json", 60, 200), kept = add(id, "a", "3.json", 60, 100), now = add(id, "a", "4.json", 60, 400);
  pruneReports(ctx.pacerHome, now, 130);
  expect([oldest, older, kept, now].map(p => existsSync(p))).toEqual([false, false, true, true]);
  const rev = async () => (await callOp(ctx, "canvas.project.get", { id }) as ProjectState).project.rev;
  add(id, "p", "5.json", 1, 0);
  await callOp(ctx, "canvas.board.remove", { id, board: "a", expect_rev: await rev() }, HUMAN);
  expect(readdirSync(join(reports, id))).toEqual(["p"]);
  await callOp(ctx, "canvas.project.close", { id }, HUMAN);
  expect(existsSync(join(reports, id))).toBe(false);
});
