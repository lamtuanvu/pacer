// The layout report of a page that is not a board: the built screen of a project, on this machine's own loopback address.
//
// The page is the person's (a dev server), not a hostile board, so it may load its own files and talk to its own server. It
// still gets no way out: the browser has the dead proxy for every address but loopback and resolves no name but `localhost`,
// and every request is checked here as well. A page, a redirect or a script that takes the main frame to an address that is not
// loopback ends the run with `not_allowed`; a subresource of another host is blocked and the page goes on.
//
// The browser is the one of screenshot.ts (own profile, own process group, at most two at once, killed at its deadline, both
// gone before this returns). The report is made by the bridge's layout code (`PAGE_REPORT_SOURCE`), evaluated in an isolated
// world of the page, so a board and a built screen are measured by the same function and the page's scripts cannot patch it.
import { spawn as nodeSpawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { closeSync, mkdirSync, openSync, renameSync, unlinkSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";
import { CoreError } from "../core/errors";
import type { Ctx } from "../types";
import { PAGE_REPORT_SOURCE } from "./bridge";
import { ownPorts } from "../serve/own-ports";
import { findBrowser } from "./browser-find";
import { REPORT_MAX_BYTES, unavailable } from "./report";
import { reportUploadSchema, type LayoutReport } from "./report-schema";
import { failed, isShot, leave, noBrowser, place, runBrowser, type Devtools, type SpawnFn } from "./screenshot";

export const URL_REPORT_TIMEOUT_MS = 30000;
/** After the page has loaded: time for its fonts, data and first animation frames. */
const SETTLE_MS = 600;
/** What one run may ask of the browser; a page decides how many requests it makes. */
const MAX_REQUESTS = 5000, MAX_SHOT_BYTES = 64 * 1024 * 1024;
const VIEWPORT_MAX = 8000;

const NOT_LOOPBACK = "The page went to an address that is not on this machine's own loopback address.";
const leftLoopback = () => new CoreError("not_allowed", NOT_LOOPBACK, "Verification loads only http://127.0.0.1:<port>/, http://[::1]:<port>/ and http://localhost:<port>/ addresses (never a port pacer itself listens on), and the page may not leave them.");

/** The host of a parsed URL is this machine's loopback address: `localhost` itself, `127.0.0.1` or `::1` (the browser resolves exactly these three, and no name else). */
export function isLoopbackHost(hostname: string): boolean {
  return hostname === "localhost" || hostname === "[::1]" || hostname === "127.0.0.1";
}

/**
 * The address of a built screen as a URL, or `invalid_input`. Only `http:` on a loopback host, with no user name or password:
 * a LAN address, any other host name (a name is never looked up), `file:`, `data:` and `javascript:` are refused here, before
 * a browser starts. The URL parser has already turned `127.1`, `0x7f.1` and `2130706433` into their dotted form.
 */
export function assertLoopbackUrl(url: string, own: ReadonlySet<number> = new Set()): URL {
  let parsed: URL;
  try { parsed = new URL(url); } catch { throw new CoreError("invalid_input", "that is not a URL", "Give the address of the running screen, for example http://127.0.0.1:5173/"); }
  if (parsed.protocol !== "http:") throw new CoreError("invalid_input", `${parsed.protocol} addresses are not verified`, "Only http://127.0.0.1:<port>/, http://[::1]:<port>/ and http://localhost:<port>/ are.");
  if (parsed.username !== "" || parsed.password !== "") throw new CoreError("invalid_input", "the address has a user name or password", "Leave them out.");
  if (!isLoopbackHost(parsed.hostname)) throw new CoreError("invalid_input", "only this machine's own loopback addresses are verified", "Use http://127.0.0.1:<port>/, http://[::1]:<port>/ or http://localhost:<port>/; a LAN address or a name is never loaded.");
  if (own.has(portOf(parsed))) throw new CoreError("invalid_input", "that port is pacer's own", "pacer does not load pages from the ports it listens on; give the address of the screen you built.");
  if (url.length > 2048) throw new CoreError("invalid_input", "the address is longer than 2048 characters");
  return parsed;
}

const portOf = (u: URL): number => Number(u.port || (u.protocol === "https:" ? 443 : 80));
const hostOf = (url: string, own: ReadonlySet<number> = new Set()): { loopback: boolean; scheme: string } => {
  try { const u = new URL(url); return { scheme: u.protocol, loopback: u.protocol === "http:" && isLoopbackHost(u.hostname) && u.username === "" && u.password === "" && !own.has(portOf(u)) }; }
  catch { return { scheme: "", loopback: false }; }
};
/** The browser's own give-up on a connection that was made and never answered: the page report's timeout. */
const SILENT_ERRORS = /ERR_(?:CONNECTION_)?TIMED_OUT/;
/** A connection that was made and then dropped at once, with no page: not a wait that ran out. */
const DROPPED_ERRORS = /ERR_EMPTY_RESPONSE|ERR_CONNECTION_(?:RESET|CLOSED)/;

/** Addresses that are the page's own data, not the network. */
const LOCAL_SCHEMES = new Set(["data:", "blob:", "about:"]);

interface Page { report: Omit<LayoutReport, "board" | "hash">; png: Buffer }
interface Job { over: boolean }

type Json = Record<string, any>;

/** Loads the address and returns what the page looks like. Never waits longer than `fail` takes to be called. */
async function inspect(dt: Devtools, own: ReadonlySet<number>, url: string, opts: { viewport: { w: number; h: number }; theme: "light" | "dark" }, job: Job, fail: (error: CoreError) => void): Promise<Page> {
  const { browserContextId } = await dt.send("Target.createBrowserContext");
  await dt.send("Browser.setDownloadBehavior", { behavior: "deny", browserContextId });
  const { targetId } = await dt.send("Target.createTarget", { url: "about:blank", browserContextId });
  const { sessionId } = await dt.send("Target.attachToTarget", { targetId, flatten: true });
  const page = (method: string, params: Json = {}) => dt.send(method, params, sessionId);
  let requests = 0, chained: Promise<unknown> = Promise.resolve();
  const loaded = new Set<string>();
  let onLoaded = () => {};

  const decide = async ({ requestId, request, resourceType, frameId }: Json) => {
    if (job.over) return;
    const { loopback, scheme } = hostOf(request.url, own);
    if (loopback || LOCAL_SCHEMES.has(scheme)) return page("Fetch.continueRequest", { requestId });
    // The main frame is the page itself: it may not leave. Anything else that reaches out is refused and the page goes on.
    if (resourceType === "Document" && frameId === targetId && scheme !== "") return fail(leftLoopback());
    return page("Fetch.failRequest", { requestId, errorReason: "BlockedByClient" });
  };
  dt.on((method, params, session) => {
    if (method === "Fetch.requestPaused" && session === sessionId) {
      if (++requests > MAX_REQUESTS) fail(failed("The page makes too many requests."));
      else if (!job.over) chained = chained.then(() => decide(params)).catch(() => {});
    } else if (method === "Page.frameNavigated" && session === sessionId && !params.frame.parentId) {
      // Wherever the main frame is now, it is loopback (or the browser's own error page, which says the load failed).
      const { loopback } = hostOf(params.frame.url, own);
      if (!loopback && params.frame.url !== "about:blank" && !/^chrome-error:/.test(params.frame.url)) fail(leftLoopback());
    } else if (method === "Page.lifecycleEvent" && session === sessionId && (params.name === "load" || params.name === "networkIdle")) { loaded.add(params.loaderId); onLoaded(); }
    // A dialog would hold the page for ever.
    else if (method === "Page.javascriptDialogOpening" && session === sessionId) page("Page.handleJavaScriptDialog", { accept: false }).catch(() => {});
    else if (method === "Target.targetCreated" && params.targetInfo.browserContextId === browserContextId && params.targetInfo.type === "page" && params.targetInfo.targetId !== targetId) dt.send("Target.closeTarget", { targetId: params.targetInfo.targetId }).catch(() => {});
    else if (method === "Target.targetCrashed" && params.targetId === targetId) fail(failed("The page crashed the browser's tab."));
  });
  await dt.send("Target.setDiscoverTargets", { discover: true });
  await page("Page.enable");
  await page("Page.setLifecycleEventsEnabled", { enabled: true });
  await page("Fetch.enable", { patterns: [{ urlPattern: "*" }] });
  await page("Emulation.setDeviceMetricsOverride", { width: opts.viewport.w, height: opts.viewport.h, deviceScaleFactor: 1, mobile: false });
  await page("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: opts.theme }] });
  const { loaderId, errorText } = await page("Page.navigate", { url });
  // The browser's own wait on a silent server ran out: the page report's timeout. A connection dropped at once is a failure, said as such.
  if (errorText && SILENT_ERRORS.test(errorText)) throw unavailable("timeout", "The built screen was not loaded and measured in time.");
  if (errorText && DROPPED_ERRORS.test(errorText)) throw unavailable("report_failed", `The server at ${new URL(url).host} closed the connection without sending a page.`);
  if (errorText || !loaderId) throw unavailable("report_failed", `Nothing showed a page at ${new URL(url).host}. Is the dev server running on that port?`);
  await new Promise<void>(resolve => { onLoaded = () => { if (loaded.has(loaderId)) resolve(); }; onLoaded(); });
  await Bun.sleep(SETTLE_MS);

  // An isolated world: the page's scripts see none of what runs here.
  const { frameTree } = await page("Page.getFrameTree");
  const { executionContextId } = await page("Page.createIsolatedWorld", { frameId: frameTree.frame.id, worldName: "pacer-report" });
  const done = await page("Runtime.evaluate", { contextId: executionContextId, expression: PAGE_REPORT_SOURCE, awaitPromise: true, returnByValue: true });
  if (done.exceptionDetails || typeof done.result?.value !== "string") throw unavailable("report_failed", "The page could not be measured.");
  if (done.result.value.length > REPORT_MAX_BYTES + 1024) throw unavailable("report_failed", "The page's layout report is too large.");
  let parsed: ReturnType<typeof reportUploadSchema.safeParse>;
  try { parsed = reportUploadSchema.safeParse(JSON.parse(done.result.value)); } catch { throw unavailable("report_failed", "The page's layout report could not be read."); }
  if (!parsed.success) throw unavailable("report_failed", "The page's layout report is not valid.");
  const png = Buffer.from((await page("Page.captureScreenshot", { format: "png" })).data, "base64");
  const { truncated, elements, pageBackground } = parsed.data;
  return { report: { v: 1, viewport: opts.viewport, theme: opts.theme, truncated, elements, ...(pageBackground === undefined ? {} : { pageBackground }) }, png };
}

function writeShot(path: string, bytes: Buffer): void {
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
}

export interface UrlReportOptions {
  viewport: { w: number; h: number };
  theme: "light" | "dark";
  /** The board the report is for, and its content hash: they go into the report as they are. */
  board?: string; hash?: string;
  /** Where the picture of the built screen goes (a PNG); without one the picture is not kept. */
  screenshot?: string;
  timeoutMs?: number;
}

/**
 * Loads a built screen on a loopback address in a headless browser of its own and returns its layout report (the bridge's,
 * with the elements of the whole page) and, when `screenshot` names a place, the path of its picture.
 * Fails with `invalid_input` for an address that is not loopback (before any browser starts), `not_allowed` when the page
 * leaves loopback, and `unavailable` with `no_renderer`, `timeout` (30 s) or `report_failed`. After any outcome no browser
 * process and no profile is left.
 */
export async function reportUrl(ctx: Ctx, url: string, opts: UrlReportOptions, deps: { spawn?: SpawnFn } = {}): Promise<{ report: LayoutReport; screenshotPath: string | null }> {
  const own = ownPorts(ctx), address = assertLoopbackUrl(url, own);
  const { w, h } = opts.viewport;
  if (!Number.isInteger(w) || !Number.isInteger(h) || w < 1 || h < 1 || w > VIEWPORT_MAX || h > VIEWPORT_MAX) throw new CoreError("invalid_input", `the viewport is whole pixels from 1 to ${VIEWPORT_MAX}`);
  const deadline = Date.now() + (opts.timeoutMs ?? URL_REPORT_TIMEOUT_MS);
  const browser = findBrowser(ctx.env, process.platform);
  if (!browser) throw noBrowser();
  const limit = opts.timeoutMs ?? URL_REPORT_TIMEOUT_MS;
  // Which limit was hit: the one of this report, not the board picture's.
  const timedOut = (e: unknown) => e instanceof CoreError && e.code === "unavailable" && e.data?.reason === "timeout" ? unavailable("timeout", `The built screen was not loaded and measured within ${Math.round(limit / 1000)} s (the limit of the page report).`) : e;
  try { await place(deadline, ctx.operation?.signal); } catch (e) { throw timedOut(e); }
  try {
    const job: Job = { over: false };
    const seen = await runBrowser(ctx, browser, job, deps.spawn ?? nodeSpawn, deadline, (dt, fail) => inspect(dt, own, address.href, opts, job, fail), "loopback");
    if (opts.screenshot !== undefined) {
      if (seen.png.length > MAX_SHOT_BYTES) throw failed("The picture is too large.");
      if (!isShot(seen.png, opts.viewport)) throw failed("The browser made no picture of that size.");
      writeShot(opts.screenshot, seen.png);
    }
    return { report: { ...seen.report, board: opts.board ?? "", hash: opts.hash ?? "" }, screenshotPath: opts.screenshot ?? null };
  } catch (e) { throw timedOut(e); }
  finally { leave(); }
}
