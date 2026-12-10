// The layout report in a real browser: the app's own report module renders a board served by the real route, in a page
// under the app's CSP, and the bridge script measures it.
import { afterAll, beforeAll, expect, test } from "bun:test";
import { existsSync, mkdirSync, writeFileSync } from "node:fs";
import { userInfo } from "node:os";
import { join } from "node:path";
import type { Browser, Page } from "playwright-core";
import { writeIndexFile } from "../src/canvas/files";
import { reportUploadSchema, type ReportElement } from "../src/canvas/report-schema";
import { scanProject } from "../src/canvas/scan";
import { openProject, upsertView } from "../src/canvas/store";
import { APP_HEADERS } from "../src/serve/app-routes";
import { canvasPreviewRoute } from "../src/serve/canvas-preview-routes";
import { fakeCtx, tmpDir } from "./helpers";

if (process.platform === "darwin") process.env.PLAYWRIGHT_BROWSERS_PATH ??= join(userInfo().homedir, "Library/Caches/ms-playwright");
const { chromium } = await import("playwright-core");
const browserPath = process.env.PACER_TEST_BROWSER ?? chromium.executablePath();
const installed = existsSync(browserPath);
if (!installed && process.env.CI) throw new Error(`canvas-report-browser: CI is set and no Chromium is installed at ${browserPath}`);
if (!installed) console.warn("canvas-report-browser: skipped, no Chromium is installed");
const browserTest = test.skipIf(!installed);

const deep = (n: number, inner: string): string => n ? `<div>${deep(n - 1, inner)}</div>` : inner;
const BOARDS: Record<string, string> = {
  main: `<html class="own" lang="en"><head><style>
      body{margin:0;font:16px/1.5 Arial;background:#fff;color:#111;transition:color 5s}
      .theme-dark body{background:#111;color:#eee;transition:none}
      #clip{width:100px;overflow:hidden;white-space:nowrap} #grid{display:grid;gap:12px;border-radius:8px;padding:4px 8px}
      #pic{background:url(system/a.png),linear-gradient(red,blue)} @media (max-width:500px){h1{font-size:20px}}
      @media (prefers-color-scheme: dark){i{color:red}} </style></head>
    <h1 id=title>Hello <b>there</b></h1><p id=clip>A very long line of text that does not fit in its box</p>
    <div id=grid><button id=save aria-label="Save it">S</button><a id=link href="other.html?x=1"><img alt="Logo" src=x></a></div>
    <label for=email>Email</label><input id=email><label>Name <input id=inner></label><input id=go type=submit value="Go"><span id=by>By</span><div id=lab role=dialog aria-labelledby="by title"></div>
    <div id=pic>x</div><p hidden id=hid>no</p><p style="visibility:hidden" id=inv>no</p><svg id=svg><title>Icon</title><path d="M0 0"/></svg>${deep(60, "<em>deep</em>")}</html>`,
  many: `<main></main><script>var m=document.querySelector("main");for(var i=0;i<6000;i++)m.append(document.createElement("p"))</script><style>p{height:1px;margin:0}</style>`,
  loop: `<p>x</p><script>addEventListener("load",function(){setTimeout(function(){for(;;);},0)})</script>`,
  forge: `<p>x</p><script>addEventListener("message",function(e){},true);MessagePort.prototype.postMessage=function(){};
    var d=Object.getOwnPropertyDescriptor(MessagePort.prototype,"onmessage");Object.defineProperty(MessagePort.prototype,"onmessage",{set:function(f){var p=this;d.set.call(p,function(e){
      if(e.data.t==="report")Object.getPrototypeOf(p).__proto__&&window.real.call(p,{t:"report",id:e.data.id,seq:0,last:true,truncated:false,elements:[{selector:"#x",evil:1}]});})}});</script>`,
  leave: `<script>addEventListener("load",function(){location.href="main.html"})</script>`,
  bare: `<p id=bare>x</p>`,
};
BOARDS.forge = BOARDS.forge!.replace("<script>", "<script>window.real=MessagePort.prototype.postMessage;");

let browser: Browser, server: ReturnType<typeof Bun.serve>, projectState: unknown, page: Page;
const uploads: { id: string; worker: string | null; text: string }[] = [], hashes: Record<string, string> = {};
let token = "";

beforeAll(async () => {
  if (!installed) return;
  const ctx = fakeCtx(), root = join(tmpDir(), "project"), out = tmpDir();
  mkdirSync(join(root, "system"), { recursive: true });
  mkdirSync(ctx.pacerHome, { recursive: true });
  for (const [id, html] of Object.entries(BOARDS)) writeFileSync(join(root, `${id}.html`), `<!doctype html>${html}`);
  writeIndexFile(root, { v: 1, name: "A", boards: Object.keys(BOARDS).map(id => ({ id, file: `${id}.html`, title: id, x: 0, y: 0, w: 400, h: 300, status: "draft" as const })) });
  const project = openProject(ctx, { root, repo: null, relPath: null, name: "A" });
  token = project.token;
  upsertView(ctx, { projectId: project.id, view: "base", root, taskId: null, state: "ok" });
  const state = scanProject(ctx, project.id).state;
  for (const b of state.boards) hashes[b.id] = b.hash!;
  projectState = { ...state, preview_base: `/canvas-preview/${token}/` };
  writeFileSync(join(out, "entry.ts"), `import { answerReport } from ${JSON.stringify(join(import.meta.dir, "../app/src/screens/canvas/report.ts"))};\nwindow.answerReport = answerReport;`);
  const built = await Bun.build({ entrypoints: [join(out, "entry.ts")], target: "browser", format: "iife", loader: { ".css": "text" } });
  if (!built.success) throw new AggregateError(built.logs);
  const script = await built.outputs[0]!.text();
  server = Bun.serve({ hostname: "127.0.0.1", port: 0, async fetch(req) {
    const url = new URL(req.url), upload = /^\/v3\/canvas\/report\/(.*)$/.exec(url.pathname);
    if (upload) { uploads.push({ id: upload[1]!, worker: req.headers.get("x-pacer-client-worker"), text: await req.text() }); return Response.json({ result: {} }); }
    if (url.pathname === "/app.js") return new Response(script, { headers: { "Content-Type": "text/javascript" } });
    if (url.pathname === "/") return new Response(`<!doctype html><body><script src="/app.js"></script>`, { headers: { "Content-Type": "text/html", "Content-Security-Policy": APP_HEADERS["Content-Security-Policy"]! } });
    return canvasPreviewRoute(req, ctx) ?? new Response(null, { status: 404 });
  } });
  browser = await chromium.launch({ executablePath: browserPath, headless: true });
  page = await (await browser.newContext({ viewport: { width: 800, height: 600 } })).newPage();
  await page.goto(String(server.url));
}, 30000);
afterAll(async () => { await browser?.close(); server?.stop(true); }, 15000);

async function report(board: string, o: { w?: number; theme?: string; hash?: string; timeoutMs?: number; leaveMs?: number } = {}) {
  const action = { type: "canvas.report", project: "cnv_aaaaaaaaaa", view: "base", board, hash: o.hash ?? hashes[board], viewport: { w: o.w ?? 400, h: 300 }, theme: o.theme ?? "light", timeout_ms: o.timeoutMs ?? 10000 };
  uploads.length = 0;
  const answer = await page.evaluate(([state, action, leaveMs]) => (window as any).answerReport({ request_id: "req", action }, "worker", { call: async () => state }, () => "", leaveMs ? AbortSignal.timeout(leaveMs) : new AbortController().signal).then(() => "ok", (e: Error) => `failed: ${e.message}`), [projectState, action, o.leaveMs ?? 0] as const) as string;
  expect(await page.evaluate("document.querySelectorAll('iframe').length")).toBe(0);
  if (answer !== "ok") return { answer, elements: [] as ReportElement[], truncated: false, pageBackground: undefined as string | undefined, by: {} as Record<string, ReportElement> };
  expect(uploads).toMatchObject([{ id: "req", worker: "worker" }]);
  const data = reportUploadSchema.parse(JSON.parse(uploads[0]!.text));
  return { answer, ...data, by: Object.fromEntries(data.elements.map(e => [e.selector, e])) };
}

browserTest("the report holds what the browser computed", async () => {
  const { answer, by, elements, truncated } = await report("main");
  expect(answer).toBe("ok");
  expect(truncated).toBe(false);
  expect(by["#title"]).toMatchObject({ tag: "h1", text: "Hello", role: "heading", name: "Hello there", color: "rgb(17, 17, 17)", fontFamily: "Arial", fontSize: 20, fontWeight: 700, focusable: false, rect: { x: 0, w: 400 } });
  expect(by["#clip"]).toMatchObject({ overflowX: true, overflowY: false, clipped: true, lineHeight: 24 });
  expect(by["#grid"]).toMatchObject({ gap: 12, radius: [8, 8, 8, 8], padding: [4, 8, 4, 8], overflowX: false });
  expect(by["#save"]).toMatchObject({ role: "button", name: "Save it", focusable: true, href: null });
  expect(by["#link"]).toMatchObject({ role: "link", name: "Logo", focusable: true, href: "other.html?x=1" });
  expect([by["#email"]!.name, by["#inner"]!.name, by["#go"]!.name, by["#lab"]?.name, by["#svg"]!.name]).toEqual(["Email", "Name", "Go", "By Hello there", "Icon"]);
  expect(by["#pic"]!.background).toBe("rgba(0, 0, 0, 0) url(), linear-gradient(rgb(255, 0, 0), rgb(0, 0, 255))");
  expect(by["#hid"] ?? by["#inv"] ?? by["#svg > path"]).toBeUndefined();
  expect(elements.find(e => e.tag === "em")!.selector).toMatch(/^html > body > div.* > em$/);
  expect(elements.map(e => e.tag)).not.toContain("script");
  expect(uploads[0]!.text).not.toContain(token);
}, 30000);

browserTest("the viewport and theme are the ones asked for, and the board keeps its own classes", async () => {
  const wide = await report("main", { w: 1440, theme: "dark" });
  expect(wide.answer).toBe("ok");
  expect(wide.by["html"]!.rect.w).toBe(1440);
  expect(wide.by["#title"]).toMatchObject({ fontSize: 32, color: "rgb(238, 238, 238)" });
  expect(wide.by["html > body"]).toMatchObject({ background: "rgb(17, 17, 17)" });
  // The page colour the browser rendered: the body's, which paints the canvas; and for a board that paints none, the canvas of
  // the theme's colour scheme, which the preview sets on the board.
  expect(wide.pageBackground).toBe("rgb(17, 17, 17)");
  expect((await report("main")).pageBackground).toBe("rgb(255, 255, 255)");
  expect((await report("bare")).pageBackground).toBe("rgb(255, 255, 255)");
  const bareDark = (await report("bare", { theme: "dark" })).pageBackground;
  expect(bareDark).toMatch(/^rgb\(\d+, \d+, \d+\)$/);
  expect(bareDark).not.toBe("rgb(255, 255, 255)");
  const frame = await page.evaluate(([t, h]) => new Promise<string>(done => { const f = document.createElement("iframe"); f.src = `/canvas-preview/${t}/base/main.html?rev=${h}&theme=dark`; f.onload = () => done("loaded"); document.body.append(f); }), [token, hashes.main] as const);
  expect(frame).toBe("loaded");
  expect(await page.frames().at(-1)!.evaluate("[document.documentElement.className, document.documentElement.style.colorScheme, document.compatMode].join()")).toBe("own theme-dark,dark,CSS1Compat");
  await page.evaluate("document.querySelector('iframe').remove()");
}, 30000);

browserTest("6000 elements: at most 5000, truncated, under the size limit", async () => {
  const { elements, truncated } = await report("many");
  expect(truncated).toBe(true);
  expect(elements.length).toBeGreaterThan(3000);
  expect(elements.length).toBeLessThanOrEqual(5000);
  expect(uploads[0]!.text.length).toBeLessThanOrEqual(2 * 1024 * 1024);
}, 30000);

browserTest("a board that hangs, forges a bad report or goes elsewhere fails, and leaves no frame behind", async () => {
  expect((await report("forge")).answer).toBe("failed: report_failed");
  // It may be measured before it goes, but the page it goes to never is.
  expect((await report("leave")).by["#title"]).toBeUndefined();
  expect((await report("loop", { timeoutMs: 1500 })).answer).toBe("failed: report_failed");
  expect((await report("main", { hash: "0".repeat(64) })).answer).toBe("failed: board_changed");
  // Leaving the canvas ends it at once.
  const start = Date.now();
  expect((await report("loop", { leaveMs: 300 })).answer).toBe("failed: left");
  expect(Date.now() - start).toBeLessThan(3000);
  // Sandboxed frames share a process, so a frame made right after the hung one was removed may wait for the browser to end it.
  let answer = "";
  for (let i = 0; i < 8 && answer !== "ok"; i++) answer = (await report("main", { timeoutMs: 2000 })).answer;
  expect(answer).toBe("ok");
}, 60000);
