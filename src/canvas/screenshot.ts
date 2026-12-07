// Board screenshots: a board rendered by a headless Chromium-family browser of its own, stored as a PNG under
// PACER_HOME/canvas/shots (0600 in 0700 directories, SEC-7).
//
// A board is hostile, so the browser gets no network at all: every name lookup fails and every connection, loopback
// included, goes to a proxy that is not there. pacer drives it over a pipe (no debugging port) and answers the requests
// it intercepts itself, from the preview route, and only those for the board's own view. They are made under a made-up
// address, so the project's preview token never reaches the browser, let alone a command line or the picture.
//
// Each screenshot has a new profile under PACER_HOME/canvas/browser and its own process group, both gone before it
// returns. When the service dies, its browser sees the pipe close and ends, and the profile is removed later.
import { spawn as nodeSpawn, type ChildProcess, type SpawnOptions } from "node:child_process";
import { randomBytes } from "node:crypto";
import { closeSync, mkdirSync, mkdtempSync, openSync, readdirSync, readFileSync, renameSync, rmSync, unlinkSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import type { Readable, Writable } from "node:stream";
import { CoreError } from "../core/errors";
import { canvasPreviewRoute } from "../serve/canvas-preview-routes";
import type { Ctx } from "../types";
import { findBrowser } from "./browser-find";
import { pruneOldest, reportKey, unavailable, type ReportOptions } from "./report";
import { BASE_VIEW } from "./views";

export const SCREENSHOT_TIMEOUT_MS = 20000;
/** Browsers running at once; other screenshots wait inside their own deadline. */
const MAX_RUNNING = 2;
/** After the board has loaded: time for its fonts and first animation frames. */
const SETTLE_MS = 400;
/** What one screenshot may ask of the service: a board decides how often its files are read. */
const MAX_REQUESTS = 2000, MAX_SERVED_BYTES = 256 * 1024 * 1024, MAX_MESSAGE_BYTES = 256 * 1024 * 1024;

export type SpawnFn = (command: string, args: string[], options: SpawnOptions) => ChildProcess;
/** `preview` answers for the preview route, and `timeoutMs` is the whole call's limit; both for tests. */
export interface ScreenshotDeps { spawn?: SpawnFn; timeoutMs?: number; preview?: (req: Request) => Response | null }
export interface Screenshot { path: string; width: number; height: number }

const noBrowser = () => unavailable("no_renderer", "Screenshots need Chrome, Chromium, Edge or Brave on the machine that runs pacer. PACER_CANVAS_BROWSER names one that is somewhere else.");
const timedOut = () => unavailable("timeout", "The browser did not show the board in time.");
const failed = (why: string) => unavailable("screenshot_failed", why);

// ---- The browser process ----

interface Running { child: ChildProcess | null; base: string; stop: (error: CoreError) => void; done: Promise<unknown> }
const running = new Set<Running>();

/** Kills the group of a browser this module started, and nothing else: a group outlives its leader until its last member. */
function killGroup(pid: number | undefined): boolean {
  if (!pid) return false;
  try { process.kill(-pid, "SIGKILL"); return true; } catch { return false; }
}
const removeProfile = (base: string): void => { try { rmSync(base, { recursive: true, force: true, maxRetries: 10, retryDelay: 50 }); } catch { /* sweepProfiles gets it */ } };

async function dispose(run: Running, exited: Promise<void>): Promise<void> {
  killGroup(run.child?.pid);
  if (run.child) await Promise.race([exited, Bun.sleep(3000)]);
  for (let i = 0; i < 40 && killGroup(run.child?.pid); i++) await Bun.sleep(50);
  removeProfile(run.base);
}

/** The service is ending now: no time to wait for anything. */
function endAll(): void {
  for (const run of running) { killGroup(run.child?.pid); removeProfile(run.base); }
}
const SIGNALS = ["SIGTERM", "SIGINT", "SIGHUP"] as const;
function onSignal(signal: NodeJS.Signals): void {
  endAll();
  watchExit(false);
  // As if nobody had listened, unless somebody else does.
  if (!process.listenerCount(signal)) process.kill(process.pid, signal);
}
function watchExit(on: boolean): void {
  for (const s of SIGNALS) { process.removeListener(s, onSignal); if (on) process.on(s, onSignal); }
  process.removeListener("exit", endAll);
  if (on) process.on("exit", endAll);
}

/** Ends every screenshot under way and waits until its browser and profile are gone. */
export async function stopScreenshots(): Promise<void> {
  const all = [...running];
  for (const run of all) run.stop(failed("pacer is stopping."));
  await Promise.all(all.map(run => run.done));
}

const profilesDir = (pacerHome: string): string => join(pacerHome, "canvas", "browser");

/** Removes the profiles of services that were killed. A profile is named after the process that made it. */
export function sweepProfiles(pacerHome: string): void {
  let names: string[];
  try { names = readdirSync(profilesDir(pacerHome)); } catch { return; }
  for (const name of names) {
    const pid = Number(/^([1-9]\d*)-/.exec(name)?.[1]);
    if (!pid) continue;
    try { process.kill(pid, 0); } catch (e) { if ((e as NodeJS.ErrnoException).code === "ESRCH") removeProfile(join(profilesDir(pacerHome), name)); }
  }
}

function browserArgs(base: string): string[] {
  return [
    "--headless=new", "--remote-debugging-pipe", `--user-data-dir=${base}/profile`, "--no-first-run", "--no-default-browser-check",
    "--use-mock-keychain", "--password-store=basic", "--disable-extensions", "--disable-component-extensions-with-background-pages", "--disable-sync",
    "--disable-component-update", "--disable-background-networking", "--disable-breakpad", "--hide-scrollbars",
    // No network: nothing listens on the proxy's port, loopback goes to it too, and no name (its own included) resolves.
    "--proxy-server=127.0.0.1:9", "--proxy-bypass-list=<-loopback>", "--host-resolver-rules=MAP * ~NOTFOUND",
    "--force-webrtc-ip-handling-policy=disable_non_proxied_udp", "about:blank",
  ];
}

// ---- The DevTools protocol over the browser's pipe: JSON messages that end with a NUL ----

type Json = Record<string, any>;
interface Devtools { send(method: string, params?: Json, sessionId?: string): Promise<Json>; on(listener: (method: string, params: Json, sessionId?: string) => void): void }

function devtools(child: ChildProcess, fail: (error: CoreError) => void): Devtools {
  const input = child.stdio[3] as Writable, output = child.stdio[4] as Readable;
  const replies = new Map<number, { resolve: (v: Json) => void; reject: (e: Error) => void }>();
  const listeners: ((method: string, params: Json, sessionId?: string) => void)[] = [];
  let next = 0, parts: Buffer[] = [], size = 0;
  const receive = (text: string) => {
    let m: Json;
    try { m = JSON.parse(text); } catch { return fail(failed("The browser's answer could not be read.")); }
    const reply = m.id === undefined ? undefined : replies.get(m.id);
    if (reply) {
      replies.delete(m.id);
      // Its text can quote addresses: not passed on.
      if (m.error) reply.reject(failed("The browser refused a request.")); else reply.resolve(m.result ?? {});
    } else if (m.method) for (const l of listeners) l(m.method, m.params ?? {}, m.sessionId);
  };
  output.on("data", (chunk: Buffer) => {
    let from = 0;
    for (let end; (end = chunk.indexOf(0, from)) >= 0; from = end + 1) {
      parts.push(chunk.subarray(from, end));
      const text = Buffer.concat(parts).toString("utf8");
      parts = []; size = 0;
      receive(text);
    }
    if (from < chunk.length) { parts.push(chunk.subarray(from)); size += chunk.length - from; }
    if (size > MAX_MESSAGE_BYTES) fail(failed("The browser's answer is too large."));
  });
  // The process's end says what happened.
  for (const s of [input, output]) s.on("error", () => {});
  return {
    send: (method, params = {}, sessionId) => new Promise((resolve, reject) => {
      replies.set(++next, { resolve, reject });
      input.write(`${JSON.stringify({ id: next, method, params, ...(sessionId ? { sessionId } : {}) })}\0`);
    }),
    on: l => { listeners.push(l); },
  };
}

interface Job { viewport: { w: number; h: number }; theme: "light" | "dark"; /** The board's address, as the browser knows it. */ url: string; /** A request's answer; null refuses it. */ answer(url: string, method: string): Response | null }

/** Shows the board in a fresh page and returns the PNG. Never waits longer than `fail` takes to be called. */
async function photograph(dt: Devtools, job: Job, fail: (error: CoreError) => void): Promise<Buffer> {
  const { browserContextId } = await dt.send("Target.createBrowserContext");
  await dt.send("Browser.setDownloadBehavior", { behavior: "deny", browserContextId });
  const { targetId } = await dt.send("Target.createTarget", { url: "about:blank", browserContextId });
  const { sessionId } = await dt.send("Target.attachToTarget", { targetId, flatten: true });
  const page = (method: string, params: Json = {}) => dt.send(method, params, sessionId);
  let shown = false, pages = 0, requests = 0, bytes = 0;
  const loaded = new Set<string>();
  let onLoaded = () => {};

  const serve = async ({ requestId, request, resourceType }: Json) => {
    if (++requests > MAX_REQUESTS) return fail(failed("The board asks for too many files."));
    let res: Response | null = null;
    // One document, the board, and no frame loads one. A navigation refused here leaves the page as it is.
    const document = resourceType === "Document";
    if (!document || (!shown && request.url === job.url)) res = job.answer(request.url, request.method);
    if (document) {
      if (!shown && res?.status !== 200) return fail(failed("The board could not be read."));
      shown = true;
    }
    if (!res) return page("Fetch.failRequest", { requestId, errorReason: "Aborted" });
    const body = Buffer.from(await res.arrayBuffer());
    if ((bytes += body.length) > MAX_SERVED_BYTES) return fail(failed("The board's files are too large."));
    return page("Fetch.fulfillRequest", { requestId, responseCode: res.status, responseHeaders: [...res.headers].map(([name, value]) => ({ name, value })), body: body.toString("base64") });
  };
  dt.on((method, params, session) => {
    // A request can be gone by the time it is answered.
    if (method === "Fetch.requestPaused" && session === sessionId) serve(params).catch(() => {});
    // The preview's own headers refuse an address elsewhere with an error page, and about:blank is never requested.
    else if (method === "Page.frameNavigated" && session === sessionId && !params.frame.parentId) { if (++pages > 1) fail(failed("The board left its own page.")); }
    // `networkIdle` stands in for the load event of a board that tried to leave while it was loading.
    else if (method === "Page.lifecycleEvent" && session === sessionId && (params.name === "load" || params.name === "networkIdle")) { loaded.add(params.loaderId); onLoaded(); }
    else if (method === "Target.targetCreated" && params.targetInfo.browserContextId === browserContextId && params.targetInfo.type === "page" && params.targetInfo.targetId !== targetId) dt.send("Target.closeTarget", { targetId: params.targetInfo.targetId }).catch(() => {});
    else if (method === "Target.targetCrashed" && params.targetId === targetId) fail(failed("The board crashed the browser's page."));
  });
  await dt.send("Target.setDiscoverTargets", { discover: true });
  await page("Page.enable");
  await page("Page.setLifecycleEventsEnabled", { enabled: true });
  await page("Fetch.enable", { patterns: [{ urlPattern: "*" }] });
  await page("Emulation.setDeviceMetricsOverride", { width: job.viewport.w, height: job.viewport.h, deviceScaleFactor: 1, mobile: false });
  await page("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: job.theme }] });
  const { loaderId, errorText } = await page("Page.navigate", { url: job.url });
  if (errorText || !loaderId) throw failed("The board could not be opened.");
  await new Promise<void>(resolve => { onLoaded = () => { if (loaded.has(loaderId)) resolve(); }; onLoaded(); });
  await Bun.sleep(SETTLE_MS);
  return Buffer.from((await page("Page.captureScreenshot", { format: "png" })).data, "base64");
}

/** The size in a PNG's header, or null when it is not one. */
function pngSize(bytes: Buffer): { w: number; h: number } | null {
  return bytes.length > 33 && bytes.subarray(0, 8).equals(Buffer.from("\x89PNG\r\n\x1a\n", "latin1")) ? { w: bytes.readUInt32BE(16), h: bytes.readUInt32BE(20) } : null;
}
const isShot = (bytes: Buffer, { w, h }: { w: number; h: number }): boolean => { const s = pngSize(bytes); return s?.w === w && s.h === h; };

/** Runs one browser for one job. Every way out goes through `dispose`. */
async function runBrowser(ctx: Ctx, browser: string, job: Job, spawn: SpawnFn, deadline: number): Promise<Buffer> {
  sweepProfiles(ctx.pacerHome);
  mkdirSync(profilesDir(ctx.pacerHome), { recursive: true, mode: 0o700 });
  const base = mkdtempSync(join(profilesDir(ctx.pacerHome), `${process.pid}-`));
  let stop!: (error: CoreError) => void, finished!: () => void, left!: () => void;
  const stopped = new Promise<never>((_, reject) => { stop = reject; }), exited = new Promise<void>(resolve => { left = resolve; });
  stopped.catch(() => {});
  const run: Running = { child: null, base, stop, done: new Promise<void>(resolve => { finished = resolve; }) };
  if (!running.size) watchExit(true);
  running.add(run);
  const timer = setTimeout(() => stop(timedOut()), Math.max(0, deadline - Date.now()));
  const signal = ctx.operation?.signal, aborted = () => stop(failed("The caller stopped waiting."));
  signal?.addEventListener("abort", aborted, { once: true });
  if (signal?.aborted) aborted();
  try {
    const work = async () => {
      mkdirSync(join(base, "tmp"), { mode: 0o700 });
      let answered = false;
      try {
        const child = run.child = spawn(browser, browserArgs(base), {
          detached: true, stdio: ["ignore", "ignore", "ignore", "pipe", "pipe"], cwd: base,
          env: { PATH: "/usr/bin:/bin", HOME: base, TMPDIR: join(base, "tmp"), MAC_CHROMIUM_TMPDIR: join(base, "tmp") },
        });
        // A program that ends before it has said anything is no browser that works here.
        child.on("error", () => { left(); stop(noBrowser()); });
        child.on("exit", () => { left(); stop(answered ? failed("The browser ended early.") : noBrowser()); });
        const dt = devtools(child, stop);
        await dt.send("Browser.getVersion");
        answered = true;
        return await photograph(dt, job, stop);
      } catch (e) {
        if (e instanceof CoreError) throw e;
        throw run.child ? failed("The browser could not be used.") : noBrowser();
      }
    };
    const made = work();
    made.catch(() => {});
    return await Promise.race([made, stopped]);
  } finally {
    clearTimeout(timer);
    signal?.removeEventListener("abort", aborted);
    await dispose(run, exited);
    running.delete(run);
    if (!running.size) watchExit(false);
    finished();
  }
}

// ---- The operation ----

let busy = 0;
const queue: (() => void)[] = [];

/** A place among the running browsers, or a failure when the deadline comes first. */
function place(deadline: number): Promise<void> {
  if (busy < MAX_RUNNING) { busy++; return Promise.resolve(); }
  return new Promise((resolve, reject) => {
    const take = () => { clearTimeout(timer); resolve(); };
    const timer = setTimeout(() => { queue.splice(queue.indexOf(take), 1); reject(timedOut()); }, Math.max(0, deadline - Date.now()));
    queue.push(take);
  });
}
/** Hands the place on. */
function leave(): void { const next = queue.shift(); if (next) next(); else busy--; }

function store(path: string, bytes: Buffer): void {
  mkdirSync(dirname(path), { recursive: true, mode: 0o700 });
  const tmp = `${path}.${process.pid}.${randomBytes(6).toString("hex")}.tmp`;
  const fd = openSync(tmp, "wx", 0o600);
  try {
    try { writeFileSync(fd, bytes); } finally { closeSync(fd); }
    renameSync(tmp, path);
  } catch (e) {
    try { unlinkSync(tmp); } catch { /* never made */ }
    throw e;
  }
  pruneOldest(path);
}

/**
 * A picture of a board as it is now, at a viewport and theme: the stored one, else a browser makes it. The same content,
 * shared files, viewport and theme have the same path. Fails with `unavailable`: `no_renderer` without a browser that
 * works, `timeout`, or `screenshot_failed`.
 */
export async function screenshotBoard(ctx: Ctx, projectId: string, board: string, opts: ReportOptions, deps: ScreenshotDeps = {}): Promise<Screenshot> {
  const deadline = Date.now() + (deps.timeoutMs ?? SCREENSHOT_TIMEOUT_MS);
  const { viewport: { w, h }, theme, view = BASE_VIEW } = opts;
  const now = reportKey(ctx, projectId, board, view);
  const path = join(ctx.pacerHome, "canvas", "shots", projectId, board, `${now.key}-${w}x${h}-${theme}.png`);
  const shot: Screenshot = { path, width: w, height: h };
  const stored = () => { try { return isShot(readFileSync(path), { w, h }); } catch { return false; } };
  if (stored()) return shot;
  const browser = findBrowser(ctx.env, process.platform);
  if (!browser) throw noBrowser();
  await place(deadline);
  try {
    // Another caller may have made it meanwhile.
    if (stored()) return shot;
    const preview = deps.preview ?? (req => canvasPreviewRoute(req, ctx));
    const own = (secret: string) => `http://127.0.0.1/canvas-preview/${secret}/${encodeURIComponent(view)}/`;
    const outside = own(randomBytes(32).toString("hex")), inside = own(now.token);
    const bytes = await runBrowser(ctx, browser, {
      viewport: { w, h }, theme, url: `${outside}${now.board.file.split(/[/\\]/).map(encodeURIComponent).join("/")}?theme=${theme}`,
      answer(url, method) {
        if (!url.startsWith(outside)) return null;
        const real = new URL(inside + url.slice(outside.length));
        return real.href.startsWith(inside) && method === "GET" ? preview(new Request(real)) : null;
      },
    }, deps.spawn ?? nodeSpawn, deadline);
    if (!isShot(bytes, { w, h })) throw failed("The browser made no picture of that size.");
    if (reportKey(ctx, projectId, board, view).key !== now.key) throw new CoreError("conflict", "the board changed while it was rendered", "Ask for the screenshot again.");
    store(path, bytes);
    return shot;
  } finally { leave(); }
}
