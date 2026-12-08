/** What the host does when a plugin that declares `canvas.projects` asks, during a call that names a project, for a built screen's report or records a comparison (`canvas-protocol.ts`). */
import { closeSync, openSync, renameSync, unlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { createHash, randomBytes } from "node:crypto";
import { CoreError } from "../core/errors";
import { readBoardFile } from "../canvas/files";
import { projectState } from "../canvas/scan";
import { pokeCanvas } from "../canvas/watch";
import { builtReport, discardPictures, fileHash, recordComparison, type RunPictures } from "../canvas/verify";
import { recordAttempt } from "../canvas/shots";
import { URL_REPORT_TIMEOUT_MS } from "../canvas/url-report";
import type { CallAuthority } from "./authority";
import { BUILT_REPORT_FILE, CANVAS_METHODS } from "./canvas-protocol";

/** The report of a built screen goes where the call's read only tree `built` shows it. */
function writeBuilt(dir: string, text: string): void {
  const path = join(dir, BUILT_REPORT_FILE), tmp = `${path}.${process.pid}.${randomBytes(6).toString("hex")}.tmp`;
  const fd = openSync(tmp, "wx", 0o600);
  try {
    try { writeFileSync(fd, text); } finally { closeSync(fd); }
    renameSync(tmp, path);
  } catch (error) {
    try { unlinkSync(tmp); } catch { /* never made */ }
    throw error;
  }
}

/** What the host saw when it made a report in this call: what a recorded result must fit. */
interface Seen { url: string; boardHash: string; acceptHash: string; points: Set<string>; elements: number; truncated: boolean; pictures: RunPictures }
const reported = new WeakMap<CallAuthority, Map<string, Seen>>();

/** The handoff's acceptance file as the host reads it from the call's view folder: its hash, the board hash it says it was written for, and its point keys. */
function readAccept(root: string, board: string): { hash: string; for: string; points: Set<string> } {
  let read;
  try { read = readBoardFile(root, `handoff/${board}.accept.json`); } catch { read = null; }
  if (!read || !("hash" in read)) throw new CoreError("not_found", `board ${board} has no handoff (handoff/${board}.accept.json); run handoff first`);
  let raw: { board?: unknown; hash?: unknown; points?: unknown };
  try { raw = JSON.parse(new TextDecoder().decode(read.bytes)); } catch { throw new CoreError("invalid_input", "the handoff's acceptance file is not valid JSON"); }
  if (raw.board !== board || typeof raw.hash !== "string" || !Array.isArray(raw.points)) throw new CoreError("invalid_input", "the handoff's acceptance file is not one for this board");
  return { hash: read.hash, for: raw.hash, points: new Set(raw.points.map(p => (p as { key?: unknown })?.key).filter((k): k is string => typeof k === "string")) };
}

/** The board file's current hash in the call's view, read by the host. */
function boardHash(ctx: CallAuthority["ctx"], project: string, view: string, root: string, board: string): string {
  const state = projectState(ctx, project);
  const entry = state.boards.find(b => b.view === view && b.id === board) ?? state.boards.find(b => b.id === board && b.view === "base");
  const hash = entry ? fileHash(root, entry.file) : null;
  if (hash === null) throw new CoreError("not_found", `unknown board ${board}`);
  return hash;
}

export async function answerCanvas(authority: CallAuthority, method: string, params: unknown): Promise<unknown> {
  authority.assertGranted("canvas.projects");
  const canvas = authority.resources.canvas;
  // Only the project the call's input named, which the host checked for the caller before the plugin started.
  if (!canvas) throw new CoreError("capability_denied", "this call names no canvas project");
  const def = CANVAS_METHODS[method];
  if (!def) throw new CoreError("unknown_op", `unknown host method ${method}`);
  const p = def.params.parse(params) as Record<string, any>;
  // The call's own signal: a caller that goes away ends the browser.
  const ctx = { ...authority.ctx, operation: { ...authority.ctx.operation, signal: authority.signal } };
  const where = { view: canvas.view, root: canvas.root };
  if (method === "capability.canvas.urlReport") {
    // The handoff must be for the board as it is: the host reads both files itself.
    const now = boardHash(ctx, canvas.project, where.view, where.root, p.board), accept = readAccept(where.root, p.board);
    if (accept.for !== now) throw new CoreError("conflict", "Handoff is out of date; run handoff again");
    const input = p as { url: string; viewport: { w: number; h: number }; theme: "light" | "dark" };
    let built;
    try { built = await builtReport(ctx, canvas.project, p.board, input, where, { run: true }); }
    catch (error) {
      // What the person sees under Build: the address, the reason code, and the limit when time ran out.
      if (error instanceof CoreError && error.code !== "conflict" && !ctx.operation?.signal?.aborted) {
        const timeout = error.code === "unavailable" && error.message === "timeout";
        try { recordAttempt(ctx, canvas.project, where.view, p.board, { url: input.url, code: error.code === "unavailable" ? error.message : error.code, message: error.code === "unavailable" ? (error.hint ?? error.message) : error.message, ...(error.code !== "unavailable" && error.hint ? { hint: error.hint } : {}), at: Date.now(), ...(timeout ? { limitMs: URL_REPORT_TIMEOUT_MS, limit: "the page report" } : {}) }); await pokeCanvas(ctx, canvas.project); } catch { /* the failure itself is what the caller gets */ }
      }
      throw error;
    }
    const pictures: RunPictures = { built: built.screenshot, board: built.boardScreenshot, viewport: input.viewport, theme: input.theme };
    if (built.report.hash !== now) { discardPictures(built.screenshot); throw new CoreError("conflict", "the board changed while it was reported", "Run verify again."); }
    writeBuilt(canvas.built, JSON.stringify(built.report));
    const memory = reported.get(authority) ?? new Map<string, Seen>();
    memory.set(p.board, { url: p.url, boardHash: now, acceptHash: accept.hash, points: accept.points, elements: built.report.elements.length, truncated: built.report.truncated, pictures });
    reported.set(authority, memory);
    return { report: BUILT_REPORT_FILE, elements: built.report.elements.length, truncated: built.report.truncated, hash: now, screenshot: built.screenshot, boardScreenshot: built.boardScreenshot, boardScreenshotWhy: built.boardScreenshotWhy };
  }
  // A result is accepted only for a report this call made, and only as far as the host can check it against what it read itself.
  const seen = reported.get(authority)?.get(p.board);
  const result = p.result as { board: string; hash: string; url: string; matched: number; extraElements: number; mismatches: { key: string; kind: string }[] };
  if (result.board !== p.board) throw new CoreError("invalid_input", "the result is for another board");
  if (!seen) throw new CoreError("not_allowed", "no built screen was reported for this board in this call; a result is recorded only for one the host reported");
  if (result.url !== seen.url) throw new CoreError("not_allowed", "the result is for another address than the one reported");
  const nowBoard = boardHash(ctx, canvas.project, where.view, where.root, p.board), nowAccept = readAccept(where.root, p.board);
  if (nowBoard !== seen.boardHash || nowAccept.hash !== seen.acceptHash || nowAccept.for !== nowBoard) throw new CoreError("conflict", "Handoff is out of date; run handoff again");
  if (result.hash !== seen.boardHash) throw new CoreError("not_allowed", "the result's hash is not the board's content that was reported");
  // Counts the host can recompute from the report and the handoff's points.
  const missing = new Set(result.mismatches.filter(m => m.kind === "missing").map(m => m.key));
  if (result.mismatches.some(m => !seen.points.has(m.key)) || result.matched !== seen.points.size - missing.size || result.extraElements !== seen.elements - result.matched || seen.truncated)
    throw new CoreError("not_allowed", "the result does not fit the report and the handoff's points");
  await recordComparison(ctx, canvas.project, where.view, p.board, { ...p.result, hash: seen.boardHash }, seen.pictures);
  return { ok: true };
}
