// Layout reports: a page showing the project's canvas renders a board and uploads its computed layout, which is stored under
// PACER_HOME/canvas/reports (0600 in 0700 directories, SEC-7) for later checks. The request goes over client control as an
// internal action (nobody can make one through client.control.request); the report comes back over its own upload route,
// because an operation's body may not be that large (SEC-4). Runs in the service's main thread, where the pages connect.
import { readdirSync, readFileSync, statSync, unlinkSync } from "node:fs";
import { dirname, join } from "node:path";
import { clientControl, type ReportAction } from "../clients/control";
import { CoreError } from "../core/errors";
import { writeJsonAtomic } from "../fsutil";
import { publish } from "../link/publish";
import type { Ctx } from "../types";
import { keyer } from "./report-key";
import { forgetStored, pruneBytes } from "./stored";
import { layoutReportSchema, REPORT_MAX_BYTES, REPORT_TIMEOUT_MS, REPORT_UNCLAIMED_MS, reportUploadSchema, type LayoutReport } from "./report-schema";
import { projectState, type BoardState } from "./scan";
import { getProject } from "./store";
import { BASE_VIEW } from "./views";

export { REPORT_MAX_BYTES, REPORT_MAX_ELEMENTS, REPORT_TIMEOUT_MS, type LayoutReport, type ReportElement } from "./report-schema";

/** Stored reports (and screenshots) per board; the oldest go first. */
const KEEP = 24;

type Viewport = { w: number; h: number };
type Theme = "light" | "dark";
export interface ReportOptions { view?: string; viewport: Viewport; theme: Theme }

export const unavailable = (reason: "no_renderer" | "timeout" | "report_failed" | "screenshot_failed", hint: string) => new CoreError("unavailable", reason, hint, { reason });


/** A board as it is now, and the key of its reports: its content and everything else that decides how it renders. */
export function reportKey(ctx: Ctx, projectId: string, board: string, view: string = BASE_VIEW): { key: string; board: BoardState & { hash: string }; token: string } {
  if (!getProject(ctx, projectId)?.token) throw new CoreError("not_found", `unknown canvas project ${projectId}`);
  const state = projectState(ctx, projectId);
  const found = state.boards.find(b => b.id === board && b.view === view), root = state.views.find(v => v.view === view)?.root;
  if (!found || !root) throw new CoreError("not_found", `unknown board ${board} in view ${view}`);
  if (found.hash === null) throw new CoreError("invalid_input", `${found.file} is ${found.problem === "too_large" ? "too large" : "missing"}, so it has no layout`);
  const key = keyer(ctx, projectId, v => state.views.find(x => x.view === v)?.root)(view, found.file, found.hash);
  return { key, board: found as BoardState & { hash: string }, token: state.project.token };
}

/** Where a report is stored. `hash` is the board's `reportKey`. */
export function reportPath(ctx: Ctx, projectId: string, board: string, hash: string, viewport: Viewport, theme: string): string {
  return join(reportsDir(ctx.pacerHome), projectId, board, `${hash}-${viewport.w}x${viewport.h}-${theme}.json`);
}

type Meta = Omit<LayoutReport, "truncated" | "elements" | "pageBackground">;
/** The stored report, or null when there is none or it is not the one asked for. */
function stored(path: string, meta: Meta): LayoutReport | null {
  try {
    // The file holds the upload plus the few fields of `meta`.
    if (statSync(path).size > REPORT_MAX_BYTES + 4096) return null;
    const { truncated, elements, pageBackground, ...rest } = layoutReportSchema.parse(JSON.parse(readFileSync(path, "utf8")));
    return Bun.deepEquals(rest, meta) ? { ...rest, truncated, elements, ...(pageBackground === undefined ? {} : { pageBackground }) } : null;
  } catch { return null; }
}

const reportsDir = (pacerHome: string): string => join(pacerHome, "canvas", "reports");
/** Stored reports of all projects together. */
const MAX_STORED_BYTES = 256 * 1024 * 1024;
/** Removes the oldest reports of any board until the rest fit; never `keep`. */
export const pruneReports = (pacerHome: string, keep: string, max = MAX_STORED_BYTES): void => pruneBytes(reportsDir(pacerHome), keep, max);
/** Removes the reports of a project, or of one of its boards. */
export const forgetReports = (ctx: Ctx, projectId: string, board = ""): void => forgetStored(reportsDir(ctx.pacerHome), projectId, board);

/** Keeps the newest files beside `path`, and `path` itself. */
export function pruneOldest(path: string): void {
  try {
    const dir = dirname(path), files = readdirSync(dir).map(f => ({ path: join(dir, f), at: statSync(join(dir, f)).mtimeMs })).sort((a, b) => b.at - a.at);
    for (const old of files.slice(KEEP)) if (old.path !== path) unlinkSync(old.path);
  } catch { /* another cleanup got there first */ }
}

interface Pending { projectId: string; view: string; key: string; path: string; meta: Meta; uploading: boolean; report?: LayoutReport; error?: CoreError }
const pending = new Map<string, Pending>();
const inFlight = new Map<string, Promise<{ path: string; report: LayoutReport }>>();

/**
 * The layout of a board as it is now, at a viewport and theme: the stored report, else a connected page makes one. Fails
 * with `unavailable`: `no_renderer` when no page shows this project's canvas, `timeout` when none answered in time.
 */
export async function requestReport(ctx: Ctx, projectId: string, board: string, opts: ReportOptions, o: { timeoutMs?: number; unclaimedMs?: number } = {}): Promise<{ path: string; report: LayoutReport }> {
  const { viewport: { w, h }, theme, view = BASE_VIEW } = opts;
  const now = reportKey(ctx, projectId, board, view);
  const path = reportPath(ctx, projectId, board, now.key, { w, h }, theme);
  const meta: Meta = { v: 1, board, hash: now.board.hash, viewport: { w, h }, theme };
  const report = stored(path, meta);
  if (report) return { path, report };
  let made = inFlight.get(path);
  if (!made) {
    made = render(ctx, { projectId, view, key: now.key, path, meta, uploading: false }, o.timeoutMs ?? REPORT_TIMEOUT_MS, o.unclaimedMs ?? REPORT_UNCLAIMED_MS).finally(() => inFlight.delete(path));
    inFlight.set(path, made);
  }
  return made;
}

/** How many pages that show this project's canvas are connected, as far as is known. */
export const connectedPages = (ctx: Ctx, projectId: string): number => clientControl(ctx.pacerHome).reportPages(projectId).length;

function render(ctx: Ctx, job: Pending, timeoutMs: number, unclaimedMs: number): Promise<{ path: string; report: LayoutReport }> {
  const broker = clientControl(ctx.pacerHome), start = Date.now(), project = job.projectId;
  const nobody = () => unavailable("no_renderer", "Open this project's canvas in pacer, in a browser or the desktop app, then try again.");
  return new Promise((resolve, reject) => {
    // Only a page whose person is on this canvas may run one of its boards.
    const pages = broker.reportPages(project);
    if (!pages.length) return reject(nobody());
    const { hash, board, viewport, theme } = job.meta;
    // No preview token: the page gets it by reading the project, and client control's requests can be read by any caller.
    const id = broker.requestReport({ type: "canvas.report", project, view: job.view, board, hash, viewport, theme }, timeoutMs, () => settle(unavailable("report_failed", "The open pacer page could not render the board.")));
    const timer = setTimeout(() => settle(unavailable("timeout", "The open pacer page did not render the board in time. Bring it to the front, then try again.")), timeoutMs);
    // A page that is there claims a request as soon as it is free.
    let quiet = start;
    const watch = setInterval(() => {
      if (!broker.unclaimed(id)) quiet = Date.now();
      else if (Date.now() - quiet >= unclaimedMs) { broker.dropSilent(project, quiet); settle(nobody()); }
    }, 50);
    const settle = (error: CoreError) => {
      clearTimeout(timer);
      clearInterval(watch);
      pending.delete(id);
      broker.forget(id);
      if (job.report) resolve({ path: job.path, report: job.report }); else reject(job.error ?? error);
    };
    pending.set(id, job);
    // Tells the pages to look at once rather than at their next poll.
    void publish(ctx, [{ type: "entity", data: { kind: "control", id: `canvas.report:${id}`, value: { action: "canvas.report", recipients: pages } } }]);
  });
}

/** Reserves a request's one upload, before its body is read. The caller calls `release` when it is done. */
export function beginReportUpload(ctx: Ctx, id: string, worker: string): { accept(body: Uint8Array): void; release(): void } {
  clientControl(ctx.pacerHome).authorizeReport(id, worker);
  const job = pending.get(id);
  if (!job) throw new CoreError("not_found", "Report request expired or does not exist");
  if (job.uploading || job.report) throw new CoreError("conflict", "Report is already being uploaded");
  job.uploading = true;
  return { accept: body => accept(ctx, id, job, body), release: () => { job.uploading = false; } };
}

function accept(ctx: Ctx, id: string, job: Pending, body: Uint8Array): void {
  let raw: unknown;
  try { raw = JSON.parse(new TextDecoder().decode(body)); } catch { throw new CoreError("invalid_input", "Report is not JSON"); }
  const parsed = reportUploadSchema.safeParse(raw);
  if (!parsed.success) throw new CoreError("invalid_input", "Report does not match its schema");
  const now = reportKey(ctx, job.projectId, job.meta.board, job.view);
  if (now.key !== job.key) throw (job.error = new CoreError("conflict", "the board changed while it was rendered", "Ask for the report again."));
  if (pending.get(id) !== job) throw new CoreError("not_found", "Report request expired or does not exist");
  // A board knows its own address: keep the preview token out of the file.
  const { truncated, elements, pageBackground } = parsed.data;
  const report = JSON.parse(JSON.stringify({ ...job.meta, truncated, elements, ...(pageBackground === undefined ? {} : { pageBackground }) }).replaceAll(now.token, "[token]")) as LayoutReport;
  writeJsonAtomic(job.path, report);
  pruneOldest(job.path);
  pruneReports(ctx.pacerHome, job.path);
  job.report = report;
}

/** The stored reports of a board for one report key (any viewport and theme), as `{ path, bytes }`. */
export function storedReportsForKey(ctx: Ctx, projectId: string, board: string, key: string): { path: string; bytes: number }[] {
  const dir = join(reportsDir(ctx.pacerHome), projectId, board), out: { path: string; bytes: number }[] = [];
  try {
    for (const name of readdirSync(dir).sort()) {
      if (!name.startsWith(`${key}-`) || !name.endsWith(".json")) continue;
      const st = statSync(join(dir, name));
      if (st.isFile() && st.size <= REPORT_MAX_BYTES + 4096) out.push({ path: join(dir, name), bytes: st.size });
    }
  } catch { /* none yet */ }
  return out;
}
