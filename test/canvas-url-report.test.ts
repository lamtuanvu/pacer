// The layout report of a built screen on a loopback address: which addresses are accepted, that a page may not leave loopback,
// that nothing is left behind, and (with a browser installed) a real page.
import { afterEach, expect, test } from "bun:test";
import { spawn, type ChildProcess, type SpawnOptions } from "node:child_process";
import { chmodSync, existsSync, mkdirSync, readFileSync, readdirSync, statSync, writeFileSync } from "node:fs";
import { createServer } from "node:net";
import { networkInterfaces, tmpdir } from "node:os";
import { join } from "node:path";
import { findBrowser } from "../src/canvas/browser-find";
import { stopScreenshots } from "../src/canvas/screenshot";
import { ownPorts, publishOwnPorts, registerOwnPort } from "../src/serve/own-ports";
import { assertLoopbackUrl, isLoopbackHost, reportUrl, URL_REPORT_TIMEOUT_MS } from "../src/canvas/url-report";
import { fakeCtx, tmpDir } from "./helpers";
import { ELEMENT, fakeBrowser } from "./fixtures/fake-browser";

const URL_5173 = "http://127.0.0.1:5173/";
const opts = { viewport: { w: 390, h: 844 }, theme: "light" as const };
const failure = async (p: Promise<unknown>) => { try { await p; } catch (e) { return e as { code: string; message: string; hint?: string; data?: { reason?: string } }; } throw new Error("did not fail"); };
const TEMP = process.platform === "linux" ? "/tmp" : tmpdir();
const profiles = (): string[] => readdirSync(TEMP).filter(n => n.startsWith(`pacer-shot-${process.pid}-`));
const running = (text: string): string[] => Bun.spawnSync(["ps", "-axww", "-o", "pid=,command="]).stdout.toString().split("\n").filter(l => l.includes(text));

afterEach(() => stopScreenshots());

test("only loopback addresses are accepted; every other host, scheme and form is refused", () => {
  expect(URL_REPORT_TIMEOUT_MS).toBe(30000);
  for (const ok of ["http://127.0.0.1:5173/", "http://127.0.0.1/", "http://localhost:3000/a/b?x=1#y", "http://LOCALHOST:3000/", "http://[::1]:8080/", "http://127.1:80/"]) expect(assertLoopbackUrl(ok)).toBeInstanceOf(URL);
  for (const bad of [
    "http://127.9.8.7:1/", "http://127.0.0.2:3000/",
    "https://example.com", "http://example.com:80/", "http://192.168.1.5:3000/", "http://10.0.0.1/", "http://169.254.169.254/", "http://0.0.0.0:3000/", "http://[::]:3000/",
    "http://[::ffff:127.0.0.1]:3000/", "http://[::ffff:7f00:1]/", "http://localhost.:3000/", "http://foo.localhost:3000/", "http://localhost.evil.com/", "http://127.0.0.1.evil.com/",
    "http://user:pw@127.0.0.1:3000/", "http://127.0.0.1@evil.com/", "http://evil.com#@127.0.0.1/", "https://127.0.0.1:3000/", "ftp://127.0.0.1/", "ws://127.0.0.1:3000/",
    "file:///etc/passwd", "file://localhost/etc/passwd", "data:text/html,<p>x</p>", "javascript:alert(1)", "about:blank", "blob:http://127.0.0.1/x", "", "not a url", "//127.0.0.1/", "127.0.0.1:3000",
    `http://127.0.0.1/${"a".repeat(2100)}`,
  ]) expect(() => assertLoopbackUrl(bad)).toThrow(expect.objectContaining({ code: "invalid_input" }));
  expect(isLoopbackHost("127.0.0.1")).toBe(true);
  expect(isLoopbackHost("127.255.255.255")).toBe(false);
  expect(isLoopbackHost("128.0.0.1")).toBe(false);
});

test("a refused address, or a viewport out of range, starts no browser", async () => {
  const calls: string[] = [];
  const ctx = fakeCtx({ env: { PACER_CANVAS_BROWSER: "/bin/sh" } });
  const deps = { spawn: ((command: string) => { calls.push(command); throw new Error("must not start"); }) as never };
  for (const url of ["https://example.com", "http://192.168.1.5:3000/", "file:///etc/passwd", "data:text/html,x", "javascript:alert(1)"]) expect(await failure(reportUrl(ctx, url, opts, deps))).toMatchObject({ code: "invalid_input" });
  for (const viewport of [{ w: 0, h: 800 }, { w: 390, h: 9000 }, { w: 1.5, h: 800 }]) expect(await failure(reportUrl(ctx, "http://127.0.0.1:1/", { ...opts, viewport }, deps))).toMatchObject({ code: "invalid_input" });
  expect(calls).toEqual([]);
  expect(profiles()).toEqual([]);
});

test("pacer's own ports are refused, for the address and for what the page requests", async () => {
  const calls: string[] = [];
  const deps = { spawn: ((command: string) => { calls.push(command); throw new Error("must not start"); }) as never };
  const undo = registerOwnPort(5173);
  try {
    expect(() => assertLoopbackUrl("http://127.0.0.1:5173/", new Set([5173]))).toThrow(expect.objectContaining({ code: "invalid_input" }));
    expect(await failure(reportUrl(fakeCtx({ env: { PACER_CANVAS_BROWSER: "/bin/sh" } }), URL_5173, opts, deps))).toMatchObject({ code: "invalid_input", message: expect.stringContaining("pacer's own") });
    // The port the configuration names is pacer's too.
    expect(await failure(reportUrl(fakeCtx({ env: { PACER_CANVAS_BROWSER: "/bin/sh", PACER_PORT: "5999" } }), "http://localhost:5999/", opts, deps))).toMatchObject({ code: "invalid_input" });
    expect(calls).toEqual([]);
  } finally { undo(); }
  // After the service stops, the port is free for a dev server again.
  const fake = fakeBrowser("ok");
  await reportUrl(ctxOf(fake.path), URL_5173, opts);
  // A request of the page to a port of pacer's own is blocked; so is a main frame that goes there.
  const undoPage = registerOwnPort(9);
  try {
    const page = fakeBrowser("ok");
    await reportUrl(ctxOf(page.path), URL_5173, opts);
    const at = (m: string) => page.log().filter(l => l.method === m);
    expect(at("Fetch.failRequest").map(l => l.params.requestId)).toEqual(["r3", "r4"]);
    const leave = fakeBrowser("script");
    expect(await failure(reportUrl(ctxOf(leave.path), URL_5173, opts))).toMatchObject({ code: "not_allowed" });
  } finally { undoPage(); }
});

test("no browser: no_renderer, after the address was checked", async () => {
  const e = await failure(reportUrl(fakeCtx({ env: { PACER_CANVAS_BROWSER: "none" } }), "http://127.0.0.1:1/", opts));
  expect(e).toMatchObject({ code: "unavailable", data: { reason: "no_renderer" } });
});

// ---- A browser that speaks just enough DevTools (test/fixtures/fake-browser.ts) ----

const ctxOf = (path: string) => fakeCtx({ env: { PACER_CANVAS_BROWSER: path } });
const recorder = () => {
  const calls: { command: string; args: string[]; child: ChildProcess }[] = [];
  return { calls, spawn: (command: string, args: string[], options: SpawnOptions) => { const child = spawn(command, args, options); calls.push({ command, args, child }); return child; } };
};

test("a page on loopback gives its layout report and a picture; other hosts are blocked and loopback ones go on", async () => {
  const fake = fakeBrowser("ok"), r = recorder(), shot = join(tmpDir(), "out", "built.png");
  const { report, screenshotPath } = await reportUrl(ctxOf(fake.path), "http://127.0.0.1:5173/home", { ...opts, board: "home", hash: "h1", screenshot: shot }, { spawn: r.spawn });
  expect(report).toMatchObject({ v: 1, board: "home", hash: "h1", viewport: opts.viewport, theme: "light", truncated: false });
  expect(report.elements).toEqual([ELEMENT]);
  expect(screenshotPath).toBe(shot);
  expect(statSync(shot).mode & 0o777).toBe(0o600);
  expect(statSync(join(shot, "..")).mode & 0o777).toBe(0o700);
  const log = fake.log(), at = (m: string) => log.filter(l => l.method === m);
  expect(at("Page.navigate")[0]!.params.url).toBe("http://127.0.0.1:5173/home");
  expect(at("Emulation.setEmulatedMedia")[0]!.params.features[0]).toEqual({ name: "prefers-color-scheme", value: "light" });
  expect(at("Fetch.continueRequest").map(l => l.params.requestId)).toEqual(["r1", "r3", "r5"]);
  expect(at("Fetch.failRequest").map(l => [l.params.requestId, l.params.errorReason])).toEqual([["r4", "BlockedByClient"]]);
  // The page's own scripts cannot patch the code that measures it: an isolated world.
  expect(at("Page.createIsolatedWorld")).toHaveLength(1);
  expect(at("Runtime.evaluate")[0]!.params).toMatchObject({ contextId: 7, awaitPromise: true, returnByValue: true });
  // The browser may reach loopback and nothing else.
  const args = r.calls[0]!.args;
  expect(args).toContain("--proxy-server=127.0.0.1:9");
  expect(args).toContain("--host-resolver-rules=MAP localhost 127.0.0.1, EXCLUDE 127.0.0.1, EXCLUDE ::1, MAP * ~NOTFOUND");
  expect(args.some(a => a.startsWith("--proxy-bypass-list"))).toBe(false);
  expect(profiles()).toEqual([]);
});

test("a redirect to a host that is not loopback aborts the run with not_allowed and leaves nothing", async () => {
  const fake = fakeBrowser("redirect"), r = recorder();
  const e = await failure(reportUrl(ctxOf(fake.path), "http://127.0.0.1:5173/", opts, { spawn: r.spawn }));
  expect(e).toMatchObject({ code: "not_allowed" });
  expect(e.message).not.toContain("example.com");
  expect(fake.log().some(l => l.method === "Runtime.evaluate" || l.method === "Page.captureScreenshot")).toBe(false);
  await Bun.sleep(100);
  expect(profiles()).toEqual([]);
  expect(running(fake.path)).toEqual([]);
});

test("the browser's own timeout on a silent server is a timeout naming the limit; an instant drop or a refusal is report_failed, worded as such (live P5)", async () => {
  const e = await failure(reportUrl(ctxOf(fakeBrowser("timed-out").path), "http://127.0.0.1:5173/", opts));
  expect(e).toMatchObject({ code: "unavailable", data: { reason: "timeout" } });
  expect(`${e.message} ${e.hint}`).toMatch(/30 s.*limit of the page report/);
  const dropped = await failure(reportUrl(ctxOf(fakeBrowser("reset").path), "http://127.0.0.1:5173/", opts));
  expect(dropped).toMatchObject({ code: "unavailable", data: { reason: "report_failed" } });
  expect(dropped.hint).toContain("closed the connection without sending a page");
  expect(dropped.hint).not.toContain("30 s");
  expect(await failure(reportUrl(ctxOf(fakeBrowser("refused").path), "http://127.0.0.1:5173/", opts))).toMatchObject({ code: "unavailable", data: { reason: "report_failed" } });
  expect(profiles()).toEqual([]);
});

test("a script that takes the page to another host aborts the run with not_allowed", async () => {
  const fake = fakeBrowser("script");
  expect(await failure(reportUrl(ctxOf(fake.path), "http://localhost:5173/", opts))).toMatchObject({ code: "not_allowed" });
  expect(profiles()).toEqual([]);
});

test("a page that never loads fails with a timeout, and the browser and its profile are gone", async () => {
  const fake = fakeBrowser("hang"), r = recorder();
  const started = Date.now();
  const e = await failure(reportUrl(ctxOf(fake.path), "http://127.0.0.1:5173/", { ...opts, timeoutMs: 1500 }, { spawn: r.spawn }));
  expect(e).toMatchObject({ code: "unavailable", data: { reason: "timeout" } });
  expect(e.hint).toContain("limit of the page report");
  expect(Date.now() - started).toBeLessThan(6000);
  expect(r.calls).toHaveLength(1);
  expect(r.calls[0]!.child.exitCode !== null || r.calls[0]!.child.signalCode !== null).toBe(true);
  expect(profiles()).toEqual([]);
});

test("a report the browser cannot give is report_failed, with nothing left", async () => {
  const fake = fakeBrowser("bad-report");
  expect(await failure(reportUrl(ctxOf(fake.path), "http://127.0.0.1:5173/", opts))).toMatchObject({ code: "unavailable", data: { reason: "report_failed" } });
  expect(profiles()).toEqual([]);
});

test("a caller that goes away ends the browser", async () => {
  const fake = fakeBrowser("hang"), gone = new AbortController();
  const done = failure(reportUrl({ ...ctxOf(fake.path), operation: { signal: gone.signal } }, "http://127.0.0.1:5173/", opts));
  await Bun.sleep(300);
  expect(profiles()).toHaveLength(1);
  gone.abort();
  expect(await done).toMatchObject({ code: "unavailable" });
  expect(profiles()).toEqual([]);
});

// ---- A real browser, when one is installed ----

const real = findBrowser(process.env, process.platform);
const realTest = real ? test : test.skip;

async function pageServer(handler: (req: Request) => Response | Promise<Response>) {
  const server = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch: handler });
  return { url: `http://127.0.0.1:${server.port}`, stop: () => server.stop(true) };
}
const html = (body: string) => new Response(`<!doctype html><meta charset=utf-8><style>h1{color:rgb(0,0,255);font-size:24px;margin:0}</style>${body}`, { headers: { "content-type": "text/html" } });
const realCtx = () => fakeCtx({ env: { ...process.env, PACER_CANVAS_BROWSER: real! } as Record<string, string> });

const lanAddress = (): string | undefined => Object.values(networkInterfaces()).flat().find(i => i && i.family === "IPv4" && !i.internal)?.address;

realTest("a real page: its elements are measured, on 127.0.0.1, localhost and ::1, and it cannot reach a LAN address", async () => {
  const lan = lanAddress();
  let seen = 0;
  const outside = createServer(socket => { seen++; socket.destroy(); }).listen(0, "0.0.0.0");
  const outsidePort = (outside.address() as { port: number }).port;
  const app = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch: req => new URL(req.url).pathname === "/" ? html(`<h1 id="t">Hello</h1>${lan ? `<link rel="preconnect" href="http://${lan}:${outsidePort}"><link rel="dns-prefetch" href="//127.evil.invalid"><img src="http://${lan}:${outsidePort}/pixel.png"><script>fetch("http://${lan}:${outsidePort}/x").catch(()=>{});try{new WebSocket("ws://${lan}:${outsidePort}/")}catch(e){};navigator.sendBeacon("http://${lan}:${outsidePort}/b","x");navigator.serviceWorker&&navigator.serviceWorker.register("data:text/javascript,1").catch(()=>{})</script>` : ""}`) : new Response("nf", { status: 404 }) });
  const v6 = (() => { try { return Bun.serve({ hostname: "::1", port: 0, fetch: () => html("<h1>Six</h1>") }); } catch { return null; } })();
  try {
    const out = join(tmpDir(), "shot.png");
    for (const host of ["127.0.0.1", "localhost"]) {
      const { report } = await reportUrl(realCtx(), `http://${host}:${app.port}/`, { viewport: { w: 400, h: 300 }, theme: "light", screenshot: out });
      expect(report.elements.find(e => e.tag === "h1")).toMatchObject({ text: "Hello", color: "rgb(0, 0, 255)", fontSize: 24 });
    }
    expect(existsSync(out)).toBe(true);
    if (v6) expect((await reportUrl(realCtx(), `http://[::1]:${v6.port}/`, opts)).report.elements.find(e => e.tag === "h1")).toMatchObject({ text: "Six" });
    expect(seen).toBe(0);
    expect(profiles()).toEqual([]);
  } finally { app.stop(true); outside.close(); v6?.stop(true); }
}, 90000);

realTest("a real page's report carries the page colour the browser rendered: its own, else the canvas of its colour scheme", async () => {
  const pages: Record<string, string> = {
    "/own": `<style>html{background:rgb(1,2,3)}</style><h1>x</h1>`,
    "/scheme": `<meta name=color-scheme content="light dark"><h1>x</h1>`,
    "/plain": `<h1>x</h1>`,
  };
  const app = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch: req => html(pages[new URL(req.url).pathname] ?? "") });
  try {
    const colour = async (path: string, theme: "light" | "dark") => (await reportUrl(realCtx(), `http://127.0.0.1:${app.port}${path}`, { ...opts, theme })).report.pageBackground;
    expect(await colour("/own", "dark")).toBe("rgb(1, 2, 3)");
    expect(await colour("/scheme", "light")).toBe("rgb(255, 255, 255)");
    // A page that opts into dark gets the browser's dark canvas, whatever the project's tokens say.
    const dark = await colour("/scheme", "dark");
    expect(dark).toMatch(/^rgb\(\d+, \d+, \d+\)$/);
    expect(dark).not.toBe("rgb(255, 255, 255)");
    // A page that does not opt into dark stays white in the dark theme.
    expect(await colour("/plain", "dark")).toBe("rgb(255, 255, 255)");
    expect(profiles()).toEqual([]);
  } finally { app.stop(true); }
}, 90000);

realTest("a real redirect to another host aborts with not_allowed; a server that is down is report_failed; a server that never answers is a timeout", async () => {
  const redirect = await pageServer(() => new Response(null, { status: 302, headers: { location: "http://example.com/" } }));
  const hang = await pageServer(() => new Promise<Response>(() => {}));
  const down = await pageServer(() => new Response("x"));
  const downUrl = down.url;
  down.stop();
  try {
    expect(await failure(reportUrl(realCtx(), `${redirect.url}/`, opts))).toMatchObject({ code: "not_allowed" });
    expect(await failure(reportUrl(realCtx(), `${downUrl}/`, opts))).toMatchObject({ code: "unavailable", data: { reason: "report_failed" } });
    expect(await failure(reportUrl(realCtx(), `${hang.url}/`, { ...opts, timeoutMs: 3000 }))).toMatchObject({ code: "unavailable", data: { reason: "timeout" } });
    await Bun.sleep(200);
    expect(profiles()).toEqual([]);
  } finally { redirect.stop(); hang.stop(); }
}, 90000);

realTest("a real server that accepts the connection and drops it without a page is report_failed, not a timeout", async () => {
  const sockets: import("node:net").Socket[] = [];
  const silent = createServer(s => { sockets.push(s); s.on("error", () => {}); setTimeout(() => s.destroy(), 500); });
  await new Promise<void>(r => silent.listen(0, "127.0.0.1", r));
  try {
    const e = await failure(reportUrl(realCtx(), `http://127.0.0.1:${(silent.address() as { port: number }).port}/`, { ...opts, timeoutMs: 20000 }));
    expect(e).toMatchObject({ code: "unavailable", data: { reason: "report_failed" } });
    expect(e.hint).toContain("closed the connection without sending a page");
  } finally { sockets.forEach(s => s.destroy()); silent.close(); }
}, 60000);

test("the ports a running service published are pacer's own for another process of the same home too, until it stops (M5)", () => {
  const ctx = fakeCtx();
  mkdirSync(ctx.pacerHome, { recursive: true });
  expect(ownPorts(ctx).has(6123)).toBe(false);
  const undo = publishOwnPorts(ctx.pacerHome, [6123, 6124]);
  try {
    // What a CLI-local plugin call sees: nothing registered in its own process, the service's file read.
    expect([...ownPorts(ctx)]).toEqual(expect.arrayContaining([6123, 6124]));
    expect(ownPorts({ ...ctx, pacerHome: join(ctx.pacerHome, "other") }).has(6123)).toBe(false);
  } finally { undo(); }
  expect(ownPorts(ctx).has(6123)).toBe(false);
  // A file a service that is gone left behind does not count.
  writeFileSync(join(ctx.pacerHome, "state", "own-ports.json"), JSON.stringify({ pid: 2 ** 22 + 7, ports: [6125] }));
  expect(ownPorts(ctx).has(6125)).toBe(false);
});
