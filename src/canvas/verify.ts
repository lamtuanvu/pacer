// Verification of a built screen against a board (phase 5): what the host does for it. The comparison itself is a design
// plugin's (the canvas core names no kind and makes no model call); the host loads the loopback address, reports the page with
// the bridge's report function, keeps the pictures, and records the plugin's result so the canvas can show it.
import { closeSync, mkdirSync, openSync, renameSync, unlinkSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { randomBytes } from "node:crypto";
import { CoreError } from "../core/errors";
import type { Ctx } from "../types";
import { buildsOfRun } from "./store";
import { recordVerify } from "./findings";
import type { LayoutReport } from "./report";
import { readBoardFile } from "./files";
import { SCREENSHOT_TIMEOUT_MS, screenshotBoard } from "./screenshot";
import { projectState } from "./scan";
import { registerShots } from "./shots";
import { forgetStored } from "./stored";
import { reportUrl, URL_REPORT_TIMEOUT_MS } from "./url-report";
import type { StoredVerifyResult } from "./verify-schema";
import { BASE_VIEW } from "./views";
import { pokeCanvas } from "./watch";

const builtDir = (pacerHome: string): string => join(pacerHome, "canvas", "built");
/** Removes the pictures and reports of built screens of a project, or of one of its boards. */
export const forgetBuilt = (ctx: Ctx, projectId: string, board = ""): void => forgetStored(builtDir(ctx.pacerHome), projectId, board);

export interface BuiltReport {
  report: LayoutReport;
  /** The picture of the built screen, and one of the board at the same size (null when it could not be made, with the reason). */
  screenshot: string | null; boardScreenshot: string | null; boardScreenshotWhy: string | null;
}
/** The pictures a verify run made, to be kept with its result and with no other (see `recordComparison`). */
export interface RunPictures { built: string | null; board: string | null; viewport: { w: number; h: number }; theme: "light" | "dark" }

/** Time for a whole report with its two pictures: inside the 60 s a tool call has, with room to record the result. */
export const BUILT_BUDGET_MS = 45_000;
/** The board's picture is made only with at least this much of the budget left. */
const BOARD_PICTURE_MIN_MS = 8_000;

/** Where a call acts: the view, and the folder that view's boards are read from (the person's project folder for base). */
export interface Where { view: string; root: string }

/** The content hash of a file of a view's folder, read by the host (never taken from a plugin), or null when there is none. */
export function fileHash(root: string, rel: string): string | null {
  try { const read = readBoardFile(root, rel); return "hash" in read ? read.hash : null; } catch { return null; }
}

/**
 * The layout report of a built screen at a loopback address, for a board in the caller's view (base when `where` is not given):
 * its `hash` is the content of the board file in that view's folder now, read here. Also a picture of the built screen and one
 * of that board at the same size, kept under PACER_HOME (0600). A verify run (`opts.run`) keeps its pictures in files of its own, so no other
 * report replaces them; they are shown only with the result that run records (`recordComparison`).
 * The board's picture is made only when a browser can and the budget allows; its failure is no failure of the report.
 */
export async function builtReport(ctx: Ctx, projectId: string, boardId: string, input: { url: string; viewport: { w: number; h: number }; theme: "light" | "dark" }, where?: Where, opts: { run?: boolean } = {}): Promise<BuiltReport> {
  const state = projectState(ctx, projectId);
  const view = where?.view ?? BASE_VIEW;
  const board = state.boards.find(b => b.view === view && b.id === boardId) ?? state.boards.find(b => b.view === BASE_VIEW && b.id === boardId);
  if (!board) throw new CoreError("not_found", `unknown board ${boardId}`);
  const hash = where ? fileHash(where.root, board.file) : board.hash;
  if (hash === null) throw new CoreError("not_found", `the board file of ${boardId} could not be read`);
  const started = Date.now();
  const { w, h } = input.viewport, stem = join(builtDir(ctx.pacerHome), projectId, boardId, `${view === BASE_VIEW ? "" : `${encodeURIComponent(view)}-`}${w}x${h}-${input.theme}${opts.run ? `-run-${randomBytes(4).toString("hex")}` : ""}`);
  const { report, screenshotPath } = await reportUrl(ctx, input.url, { viewport: input.viewport, theme: input.theme, board: boardId, hash, screenshot: `${stem}.png`, timeoutMs: URL_REPORT_TIMEOUT_MS });
  let boardScreenshot: string | null = null, why: string | null = null;
  const left = BUILT_BUDGET_MS - (Date.now() - started);
  if (left < BOARD_PICTURE_MIN_MS) why = `skipped: only ${Math.max(0, Math.round(left / 1000))} s of the ${BUILT_BUDGET_MS / 1000} s budget were left after the page report`;
  else {
    try { boardScreenshot = (await screenshotBoard(ctx, projectId, boardId, { view, viewport: input.viewport, theme: input.theme }, { timeoutMs: Math.min(SCREENSHOT_TIMEOUT_MS, left) })).path; }
    catch (error) {
      if (ctx.operation?.signal?.aborted) throw error;
      why = error instanceof CoreError ? `${error.message}${error.hint ? `: ${error.hint}` : ""}` : "failed";
    }
  }
  return { report, screenshot: screenshotPath, boardScreenshot, boardScreenshotWhy: why };
}

/** Keeps a report of a built screen as a file (0600 in 0700 folders), for a caller that reads it from disk. */
export function storeBuiltReport(ctx: Ctx, projectId: string, report: LayoutReport): string {
  const path = join(builtDir(ctx.pacerHome), projectId, report.board, `${report.viewport.w}x${report.viewport.h}-${report.theme}.json`);
  mkdirSync(dirname(path), { recursive: true, mode: 0o700 });
  const tmp = `${path}.${process.pid}.${randomBytes(6).toString("hex")}.tmp`;
  const fd = openSync(tmp, "wx", 0o600);
  try {
    try { writeFileSync(fd, JSON.stringify(report)); } finally { closeSync(fd); }
    renameSync(tmp, path);
  } catch (error) {
    try { unlinkSync(tmp); } catch { /* never made */ }
    throw error;
  }
  return path;
}

/** Records a comparison for a board in a view (see `resultView`) and tells subscribers (one board event). */
export async function recordComparison(ctx: Ctx, projectId: string, view: string, boardId: string, result: StoredVerifyResult, pictures?: RunPictures, sourceRunId?: string): Promise<void> {
  const state = projectState(ctx, projectId);
  if (!state.boards.some(b => b.id === boardId && (b.view === view || b.view === BASE_VIEW))) throw new CoreError("not_found", `unknown board ${boardId}`);
  const stored = recordVerify(ctx, projectId, view, boardId, result, sourceRunId);
  // The pictures are tied to this result by its time: a result recorded without a run's pictures shows none.
  if (pictures) registerShots(ctx, projectId, view, boardId, pictures, stored.at);
  await pokeCanvas(ctx, projectId);
}

/**
 * A build comparison belongs to the approved board the build handed off, including a design run's own copy.
 * Other comparisons follow the caller's view. A board the caller's view changed (it shows as that view's own board) is the
 * view's work and keeps its result. A board the view left as base has it shows only as the base board: the agent compared its built
 * screen with that board, so the result is the base board's, noted with the view it came from. Recording it under the view would
 * leave it on a board nobody sees, and the check schedule would sweep it as a gone board.
 */
export function resultView(ctx: Ctx, projectId: string, view: string, boardId: string, sourceRunId: string | undefined, hash: string): { view: string; from?: string } {
  if (sourceRunId) {
    const build = buildsOfRun(ctx, sourceRunId).find(b => b.projectId === projectId && b.board === boardId && b.hash === hash);
    if (build?.sourceView && projectState(ctx, projectId).boards.some(b => b.id === boardId && b.view === build.sourceView)) {
      return { view: build.sourceView, ...(view !== BASE_VIEW && view !== build.sourceView ? { from: view } : {}) };
    }
  }
  if (view === BASE_VIEW) return { view };
  const own = projectState(ctx, projectId).boards.some(b => b.view === view && b.id === boardId);
  return own ? { view } : { view: BASE_VIEW, from: view };
}

/** Removes the picture of a verify run that will not be recorded. */
export function discardPictures(...files: (string | null)[]): void {
  for (const f of files) if (f) try { unlinkSync(f); } catch { /* already gone */ }
}
