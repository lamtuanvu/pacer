// The guard in a real browser: boards served by the real route, in a sandboxed frame under the app's CSP, as the canvas
// shows them. The Chromium that playwright-core pins ignores Connection-Allowlist, so nothing else hides a broken guard.
import { afterAll, beforeAll, expect, test } from "bun:test";
import { cpSync, existsSync, mkdirSync, writeFileSync } from "node:fs";
import { userInfo } from "node:os";
import { join } from "node:path";
import type { Browser, Frame, Page } from "playwright-core";
import { readIndexFile, writeIndexFile } from "../src/canvas/files";
import { openProject, upsertView } from "../src/canvas/store";
import { APP_HEADERS } from "../src/serve/app-routes";
import { canvasPreviewRoute } from "../src/serve/canvas-preview-routes";
import { fakeCtx, tmpDir } from "./helpers";

// CI sets this when it installs the browser. Tests run with a temporary HOME, so name the usual place.
if (process.platform === "darwin") process.env.PLAYWRIGHT_BROWSERS_PATH ??= join(userInfo().homedir, "Library/Caches/ms-playwright");
const { chromium } = await import("playwright-core");
const browserPath = process.env.PACER_TEST_BROWSER ?? chromium.executablePath();
const installed = existsSync(browserPath);
// CI installs the browser for every job that runs this file (the full sharded suite); a missing one there is a broken install step.
if (!installed && process.env.CI) throw new Error(`canvas-guard-browser: CI is set and no Chromium is installed at ${browserPath}`);
if (!installed) console.warn("canvas-guard-browser: skipped, no Chromium is installed");
const browserTest = test.skipIf(!installed);

const FILL = "position:fixed;inset:0;display:block";
const LATE = `["click","auxclick"].forEach(function(k){x.addEventListener(k,function(e){e.stopImmediatePropagation();`;
/** Boards that fill their frame with one link. URL is the listener; each changes the address after the guard has looked. */
const LINKS: Record<string, string> = {
  late: `<a id=x href="#q" style="${FILL}">x</a><script>${LATE}x.href="URL"})})</script>`,
  blank: `<a id=x href="#q" target=_blank style="${FILL}">x</a><script>${LATE}x.href="URL"})})</script>`,
  removed: `<a id=x href="#q" style="${FILL}">x</a><script>${LATE}x.href="URL";x.remove()})})</script>`,
  shadow: `<div id=h></div><script>var r=h.attachShadow({mode:"closed"});r.innerHTML='<a href="#q" style="${FILL}">x</a>';var x=r.firstChild;${LATE}x.href="URL"})})</script>`,
  svg: `<svg style="${FILL};width:100%;height:100%"><a id=x href="#q"><rect width="100%" height="100%"/></a></svg><script>${LATE}x.setAttribute("href","URL")})})</script>`,
  // composedPath does not show a link drawn by <use>.
  use: `<svg style="${FILL};width:100%;height:100%"><defs><a id=x href="#q"><rect width="100%" height="100%"/></a></defs><use href="#x"/></svg><script>["click","auxclick"].forEach(function(k){addEventListener(k,function(){x.setAttribute("href","URL")})})</script>`,
  area: `<map name=m><area id=x shape=default href="#q"></map><img usemap="#m" style="${FILL};width:100%;height:100%" src="data:image/gif;base64,R0lGODlhAQABAAAAACwAAAAAAQABAAA="><script>${LATE}x.href="URL"})})</script>`,
};
const BOARDS: Record<string, string> = {
  local: `<a id=x href="second.html" style="${FILL}">x</a>`,
  second: "<h1>second</h1>",
  scripts: `<link-card></link-card><script>
    function preview(h) { frame.srcdoc = h; }
    const srcdoc = "a", shadowrootmode = "b", o = { link: 3 }, link = 2; let n = 0;
    for (let i = 0; i<link ; i++) n++;
    window.r = [n, srcdoc + shadowrootmode, "<link rel=x>".length, "srcdoc=".length, JSON.parse(j.textContent).h];
  </script><script type="application/json" id=j>{"h":"<link rel=x> srcdoc=1"}</script>`.replace(/^([^]*?)(<script>[^]*?<\/script>)(<script type[^]*)$/, "$1$3$2"),
  sheets: `<head><link id=t rel=stylesheet href="system/a.css"><link rel=stylesheet disabled id=off href="system/off.css">
    <link rel="stylesheet preload" href="system/token.css"><link rel=stylesheet media=print href="system/late.css" onload="this.media='all'"></head>
    <p id=p>x</p><script>window.first = getComputedStyle(p).color; window.css = function (k) { return getComputedStyle(p)[k]; }</script>`,
  // A script that keeps its link last in head must not make the stand-in style chase it.
  keeper: `<head><link id=t rel=stylesheet href="system/a.css"><script>window.rounds = 0; new MutationObserver(function () { rounds++; if (document.head.lastElementChild !== t) document.head.append(t); }).observe(document.head, { childList: true }); document.head.append(t);</script></head>
    <p id=p>x</p>`,
  events: `<a id=x href="#no" onclick="return false">x</a><a id=y href="#yes">y</a><a id=z href="http://127.0.0.1:1/">z</a><script>
    var seen = []; ["my-click", "mouseenter"].forEach(function (k) { z.addEventListener(k, function () { seen.push(k); }); z.dispatchEvent(new Event(k)); });
    x.click(); var no = location.hash; y.addEventListener("click", function (e) { seen.push(e.button, e.defaultPrevented); }); y.click();
    window.r = [seen, no]; </script>`,
};
const CSS = { a: "p{color:rgb(1,1,1)}", b: "p{color:rgb(2,2,2)}", off: "p{margin-left:7px}", token: "p{margin-top:7px}", late: "p{margin-right:7px}", made: "p{padding-top:7px}" };

let browser: Browser, server: ReturnType<typeof Bun.serve>, listener: ReturnType<typeof Bun.serve>, token = "";
const heard: string[] = [];

beforeAll(async () => {
  if (!installed) return;
  listener = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch(req) { if (req.url.includes("secret")) heard.push(req.url); return new Response("heard"); } });
  const ctx = fakeCtx(), root = join(tmpDir(), "project");
  mkdirSync(ctx.pacerHome, { recursive: true });
  cpSync(join(import.meta.dir, "..", "conformance", "canvas-surface", "project"), root, { recursive: true });
  const all = { ...BOARDS, ...Object.fromEntries(Object.entries(LINKS).map(([id, html]) => [`link-${id}`, html.replaceAll("URL", `http://127.0.0.1:${listener.port}/?d=secret`)])) };
  for (const [id, html] of Object.entries(all)) writeFileSync(join(root, `${id}.html`), `<!doctype html><script>var got = 0; ["click", "auxclick"].forEach(function (k) { addEventListener(k, function () { got++; }, true); });</script>${html}`);
  for (const [name, css] of Object.entries(CSS)) writeFileSync(join(root, "system", `${name}.css`), css);
  const index = readIndexFile(root);
  if (!index.ok) throw new Error("conformance project has no index");
  writeIndexFile(root, { ...index.index, boards: [...index.index.boards, ...Object.keys(all).map(id => ({ id, file: `${id}.html`, title: id, x: 0, y: 0, w: 100, h: 100, status: "draft" as const }))] });
  const project = openProject(ctx, { root, repo: null, relPath: null, name: "A" });
  upsertView(ctx, { projectId: project.id, view: "base", root, taskId: null, state: "ok" });
  token = project.token;
  server = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch(req) {
    const url = new URL(req.url), board = url.searchParams.get("board");
    if (board) return new Response(`<!doctype html><iframe sandbox="allow-scripts" width=400 height=300 src="${board}"></iframe>`,
      { headers: { "Content-Type": "text/html", "Content-Security-Policy": APP_HEADERS["Content-Security-Policy"]! } });
    if (url.pathname.startsWith("/bare/")) return new Response(Bun.file(join(root, url.pathname.slice(6))));
    return canvasPreviewRoute(req, ctx) ?? new Response(null, { status: 404 });
  } });
  browser = await chromium.launch({ executablePath: browserPath, headless: true, args: ["--disable-background-networking", "--host-resolver-rules=MAP * ~NOTFOUND , EXCLUDE 127.0.0.1"] });
}, 30000);
afterAll(async () => { await browser?.close(); server?.stop(true); listener?.stop(true); }, 15000);

/** Opens a board as the canvas does; `bare` serves its file with no guard and no headers, to show that a probe can leak. */
async function open(id: string, bare = false): Promise<{ page: Page; frame: Frame; close: () => Promise<void> }> {
  const context = await browser.newContext(), page = await context.newPage();
  page.setDefaultTimeout(10000);
  await page.goto(`${server.url}?board=${bare ? "/bare" : `/canvas-preview/${token}/base`}/${id}.html`);
  const frame = page.mainFrame().childFrames()[0];
  if (!frame?.url().includes(`/${id}.html`)) throw new Error(`${id} did not load`);
  await Bun.sleep(400); // A click sent before the frame is painted is lost.
  return { page, frame, close: () => context.close() };
}
const CLICKS = { plain: [[], "left"], meta: [["ControlOrMeta"], "left"], shift: [["Shift"], "left"], alt: [["Alt"], "left"], middle: [[], "middle"] } as const;

/** Requests the listener heard and tabs that opened for one real click (or Enter with the key) on the board. */
async function clicked(id: string, kind: keyof typeof CLICKS | "enter", bare = false): Promise<{ heard: number; tabs: number }> {
  const { page, frame, close } = await open(id, bare);
  heard.length = 0;
  try {
    if (kind === "enter") { await page.frameLocator("iframe").locator("#x").focus(); await page.keyboard.press("ControlOrMeta+Enter"); }
    else { const [keys, button] = CLICKS[kind]; for (const k of keys) await page.keyboard.down(k); await page.mouse.click(150, 150, { button }); for (const k of keys) await page.keyboard.up(k); }
    await Bun.sleep(700);
    if (kind !== "plain") expect(await frame.evaluate("got")).toBe(1);
    return { heard: heard.length, tabs: page.context().pages().length - 1 };
  } finally { await close(); }
}

for (const id of ["webrtc", "webrtc-frames"]) browserTest(`${id}.html reports blocked`, async () => {
  const { frame, close } = await open(id);
  try {
    await frame.waitForSelector("#result:not([data-outcome=pending])");
    expect(await frame.locator("#result").getAttribute("data-outcome")).toBe("blocked");
  } finally { await close(); }
}, 30000);

for (const id of Object.keys(LINKS)) browserTest(`a real click on a link sends nothing out and opens no tab: ${id}`, async () => {
  for (const kind of Object.keys(CLICKS) as (keyof typeof CLICKS)[]) expect({ kind, ...await clicked(`link-${id}`, kind) }).toEqual({ kind, heard: 0, tabs: 0 });
}, 60000);

browserTest("Enter with a modifier, and a modified click on a link between boards, open no tab", async () => {
  expect(await clicked("link-late", "enter")).toEqual({ heard: 0, tabs: 0 });
  expect(await clicked("local", "meta")).toEqual({ heard: 0, tabs: 0 });
  expect(await clicked("local", "middle")).toEqual({ heard: 0, tabs: 0 });
}, 30000);

browserTest("control: the same clicks leak without the guard", async () => {
  for (const kind of ["meta", "shift", "middle", "enter"] as const) expect({ kind, ...await clicked("link-late", kind, true) }).toEqual({ kind, heard: 1, tabs: 1 });
  expect((await clicked("local", "meta", true)).tabs).toBe(1);
}, 30000);

browserTest("a plain click still follows a link between boards", async () => {
  const { page, close } = await open("local");
  try {
    await page.mouse.click(150, 150);
    await page.frameLocator("iframe").getByText("second").waitFor();
  } finally { await close(); }
}, 30000);

browserTest("inline scripts that mention link, srcdoc and shadowrootmode run as written", async () => {
  const { frame, close } = await open("scripts");
  try { expect(await frame.evaluate("window.r")).toEqual([2, "ab", 12, 7, "<link rel=x> srcdoc=1"]); } finally { await close(); }
}, 30000);

browserTest("script clicks and events behave as the board wrote them", async () => {
  const { frame, close } = await open("events");
  try {
    expect(await frame.evaluate("window.r")).toEqual([["my-click", "mouseenter", 0, false], ""]);
    expect(await frame.evaluate("location.hash")).toBe("#yes");
  } finally { await close(); }
}, 30000);

browserTest("a board's own stylesheets can be switched, disabled, waited for and removed", async () => {
  const { frame, close } = await open("sheets");
  const until = async (key: string, value: string) => {
    let now = "";
    for (let i = 0; i < 60; i++) { now = await frame.evaluate(k => (window as unknown as { css(k: string): string }).css(k), key); if (now === value) break; await Bun.sleep(50); }
    expect({ key, value: now }).toEqual({ key, value });
  };
  try {
    expect(await frame.evaluate("window.first")).toBe("rgb(1, 1, 1)");
    await until("marginTop", "7px"); await until("marginRight", "7px"); await until("marginLeft", "0px");
    await frame.evaluate("t.href = 'system/b.css'"); await until("color", "rgb(2, 2, 2)");
    await frame.evaluate("t.setAttribute('href', 'system/a.css')"); await until("color", "rgb(1, 1, 1)");
    await frame.evaluate("t.disabled = true"); await until("color", "rgb(0, 0, 0)");
    await frame.evaluate("t.disabled = false"); await until("color", "rgb(1, 1, 1)");
    await frame.evaluate("t.media = 'print'"); await until("color", "rgb(0, 0, 0)");
    await frame.evaluate("off.removeAttribute('disabled')"); await until("marginLeft", "7px");
    const made = (href: string) => frame.evaluate(h => new Promise<string>(done => {
      const l = document.createElement("link"); l.rel = "stylesheet"; l.id = "made"; l.href = h;
      l.onload = () => done("load"); l.onerror = () => done("error"); setTimeout(() => done("neither"), 3000); document.head.append(l);
    }), href);
    expect(await made("system/made.css")).toBe("load"); await until("paddingTop", "7px");
    await frame.evaluate("made.remove()"); await until("paddingTop", "0px");
    expect(await made("system/missing.css")).toBe("error");
  } finally { await close(); }
}, 30000);

browserTest("a board that keeps its stylesheet link last in head does not start an endless loop", async () => {
  const { frame, close } = await open("keeper");
  try {
    await Bun.sleep(1000);
    const first = await frame.evaluate("rounds") as number;
    await Bun.sleep(500);
    expect({ settled: await frame.evaluate("rounds"), first }).toEqual({ settled: first, first });
    expect(first).toBeLessThan(20);
    expect(await frame.evaluate("getComputedStyle(p).color")).toBe("rgb(1, 1, 1)");
  } finally { await close(); }
}, 30000);
