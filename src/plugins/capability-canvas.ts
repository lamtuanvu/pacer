/** What the host does when a plugin that declares `canvas.projects` asks, during a call that names a project, for a built screen's report or records a comparison (`canvas-protocol.ts`). */
import { closeSync, openSync, renameSync, unlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { createHash, randomBytes } from "node:crypto";
import { CoreError } from "../core/errors";
import { readBoardFile } from "../canvas/files";
import { projectState } from "../canvas/scan";
import { pokeCanvas } from "../canvas/watch";
import { builtReport, discardPictures, fileHash, recordComparison, resultView, type RunPictures } from "../canvas/verify";
import { recordAttempt } from "../canvas/shots";
import { URL_REPORT_TIMEOUT_MS } from "../canvas/url-report";
import { LABEL_MAX, VERIFY_MISMATCHES_MAX, type VerifyResult } from "../canvas/verify-schema";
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
interface Seen { url: string; boardHash: string; acceptHash: string; points: Set<string>; labels: Map<string, string>; elements: number; truncated: boolean; pictures: RunPictures }
const reported = new WeakMap<CallAuthority, Map<string, Seen>>();

/** The handoff's acceptance file as the host reads it from the call's view folder: its hash, the board hash it says it was written for, and its point keys. */
function readAccept(root: string, board: string, project: string): { hash: string; for: string; points: Set<string>; labels: Map<string, string> } {
  let read;
  try { read = readBoardFile(root, `handoff/${board}.accept.json`); } catch { read = null; }
  if (!read || !("hash" in read)) throw new CoreError("not_found", `board ${board} has no handoff in this folder (handoff/${board}.accept.json); a build run's handoff is on the run's branch`, `Write one here with pacer x pacer-design handoff --project ${project} --boards ${board}, then run verify again.`);
  let raw: { board?: unknown; hash?: unknown; points?: unknown };
  try { raw = JSON.parse(new TextDecoder().decode(read.bytes)); } catch { throw new CoreError("invalid_input", "the handoff's acceptance file is not valid JSON"); }
  if (raw.board !== board || typeof raw.hash !== "string" || !Array.isArray(raw.points)) throw new CoreError("invalid_input", "the handoff's acceptance file is not one for this board");
  const labels = new Map<string, string>();
  for (const p of raw.points as { key?: unknown; label?: unknown }[]) {
    // A label is only shown, as text: one that is not a short single line of visible text (no control, bidi or zero-width characters) is left out, and the selector names the element instead.
    if (typeof p?.key === "string" && typeof p.label === "string" && p.label.length <= LABEL_MAX && !/[\u0000-\u001f\u007f-\u009f\u200b-\u200f\u202a-\u202e\u2066-\u2069\ufeff]/.test(p.label)) labels.set(p.key, p.label);
  }
  return { hash: read.hash, for: raw.hash, points: new Set(raw.points.map(p => (p as { key?: unknown })?.key).filter((k): k is string => typeof k === "string")), labels };
}

/** The board file's current hash in the call's view, read by the host. */
function boardHash(ctx: CallAuthority["ctx"], project: string, view: string, root: string, board: string): string {
  const state = projectState(ctx, project);
  const entry = state.boards.find(b => b.view === view && b.id === board) ?? state.boards.find(b => b.id === board && b.view === "base");
  const hash = entry ? fileHash(root, entry.file) : null;
  if (hash === null) throw new CoreError("not_found", `unknown board ${board}`);
  return hash;
}

type Canvas = NonNullable<CallAuthority["resources"]["canvas"]>;
type UrlInput = { board: string; url: string; viewport: { w: number; h: number }; theme: "light" | "dark" };
type ResultInput = { board: string; hash: string; url: string; matched: number; extraElements: number; omitted?: number; mismatches: { key: string; kind: string }[] };

/** What the person sees under Build when a verify fails before a result: the address, the reason code, and the limit when time ran out. */
function noteFailure(ctx: CallAuthority["ctx"], canvas: Canvas, input: UrlInput, hash: string, error: CoreError): void {
  const unavailable = error.code === "unavailable", timeout = unavailable && error.message === "timeout";
  const place = resultView(ctx, canvas.project, canvas.view, input.board, canvas.sourceRunId, hash);
  recordAttempt(ctx, canvas.project, place.view, input.board, {
    url: input.url,
    code: unavailable ? error.message : error.code,
    message: unavailable ? (error.hint ?? error.message) : error.message,
    ...(!unavailable && error.hint ? { hint: error.hint } : {}),
    at: Date.now(),
    ...(timeout ? { limitMs: URL_REPORT_TIMEOUT_MS, limit: "the page report" } : {}),
    ...(place.from ? { from: place.from } : {}),
  });
}

async function urlReport(authority: CallAuthority, ctx: CallAuthority["ctx"], canvas: Canvas, input: UrlInput): Promise<unknown> {
  const where = { view: canvas.view, root: canvas.root };
  // The handoff must be for the board as it is: the host reads both files itself.
  const now = boardHash(ctx, canvas.project, where.view, where.root, input.board), accept = readAccept(where.root, input.board, canvas.project);
  if (accept.for !== now) throw new CoreError("conflict", "Handoff is out of date; run handoff again");
  let built;
  try { built = await builtReport(ctx, canvas.project, input.board, input, where, { run: true }); }
  catch (error) {
    if (error instanceof CoreError && error.code !== "conflict" && !ctx.operation?.signal?.aborted) {
      try { noteFailure(ctx, canvas, input, now, error); await pokeCanvas(ctx, canvas.project); } catch { /* the failure itself is what the caller gets */ }
    }
    throw error;
  }
  const pictures: RunPictures = { built: built.screenshot, board: built.boardScreenshot, viewport: input.viewport, theme: input.theme };
  if (built.report.hash !== now) { discardPictures(built.screenshot); throw new CoreError("conflict", "the board changed while it was reported", "Run verify again."); }
  writeBuilt(canvas.built, JSON.stringify(built.report));
  const memory = reported.get(authority) ?? new Map<string, Seen>();
  memory.set(input.board, { url: input.url, boardHash: now, acceptHash: accept.hash, points: accept.points, labels: accept.labels, elements: built.report.elements.length, truncated: built.report.truncated, pictures });
  reported.set(authority, memory);
  return { report: BUILT_REPORT_FILE, elements: built.report.elements.length, truncated: built.report.truncated, hash: now, screenshot: built.screenshot, boardScreenshot: built.boardScreenshot, boardScreenshotWhy: built.boardScreenshotWhy };
}

/** The counts the host can recompute from the report and the handoff's points; a list cut at the limit keeps every missing element. */
function fitsReport(result: ResultInput, seen: Seen): boolean {
  const missing = new Set(result.mismatches.filter(m => m.kind === "missing").map(m => m.key));
  if (result.omitted !== undefined && result.mismatches.length !== VERIFY_MISMATCHES_MAX) return false;
  if (result.mismatches.some(m => !seen.points.has(m.key)) || seen.truncated) return false;
  return result.matched === seen.points.size - missing.size && result.extraElements === seen.elements - result.matched;
}

async function verifyRecord(authority: CallAuthority, ctx: CallAuthority["ctx"], canvas: Canvas, board: string, result: ResultInput): Promise<unknown> {
  // A result is accepted only for a report this call made, and only as far as the host can check it against what it read itself.
  const seen = reported.get(authority)?.get(board);
  if (result.board !== board) throw new CoreError("invalid_input", "the result is for another board");
  if (!seen) throw new CoreError("not_allowed", "no built screen was reported for this board in this call; a result is recorded only for one the host reported");
  if (result.url !== seen.url) throw new CoreError("not_allowed", "the result is for another address than the one reported");
  const nowBoard = boardHash(ctx, canvas.project, canvas.view, canvas.root, board), nowAccept = readAccept(canvas.root, board, canvas.project);
  if (nowBoard !== seen.boardHash || nowAccept.hash !== seen.acceptHash || nowAccept.for !== nowBoard) throw new CoreError("conflict", "Handoff is out of date; run handoff again");
  if (result.hash !== seen.boardHash) throw new CoreError("not_allowed", "the result's hash is not the board's content that was reported");
  if (!fitsReport(result, seen)) throw new CoreError("not_allowed", "the result does not fit the report and the handoff's points");
  const place = resultView(ctx, canvas.project, canvas.view, board, canvas.sourceRunId, seen.boardHash);
  const labels = Object.fromEntries(result.mismatches.flatMap(m => { const label = seen.labels.get(m.key); return label === undefined ? [] : [[m.key, label]]; }));
  const stored = { ...(result as VerifyResult), hash: seen.boardHash, ...(place.from ? { from: place.from } : {}), ...(Object.keys(labels).length ? { labels } : {}) };
  await recordComparison(ctx, canvas.project, place.view, board, stored, seen.pictures, canvas.sourceRunId);
  return { ok: true };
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
  if (method === "capability.canvas.urlReport") return urlReport(authority, ctx, canvas, p as UrlInput);
  return verifyRecord(authority, ctx, canvas, p.board, p.result as ResultInput);
}
