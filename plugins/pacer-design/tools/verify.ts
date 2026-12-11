import { createHash } from "node:crypto";
import { PluginError, type HostClient } from "@pacer/plugin";
import { readReport } from "../checks";
import { parseAccept, staleBy } from "../handoff/accept";
import { capMismatches, describeMismatches, diffPoints, extraElementNames, type VerifyResult } from "../verify/diff";
import { folder, projectAccess, ToolError } from "./access";
import { readIndex } from "./check";

const BOARD_ID = /^[a-z0-9][a-z0-9-]{0,63}$/;
/** The most differences one result lists (the host keeps no more). */
const MISMATCHES_MAX = 500;
const URL_MAX = 2048;

export interface VerifyOutput { result: VerifyResult; differences: string[];
  /** The built screen's elements no acceptance point matched (result.extraElements counts them), by name; not differences, only what else is there. */
  extras: string[]; screenshots: { built: string | null; board: string | null }; notes: string[] }

/**
 * No handoff in the folder verify reads. After `pacer canvas build` this is expected in the person's checkout: the build commits its
 * handoff on the run's branch only, so verify reads the run's worktree when given `--run`.
 */
export const noHandoff = (project: string, board: string): string =>
  `board ${board} has no handoff in this folder (handoff/${board}.accept.json). A build run's handoff is on the run's branch, not in your checkout: add --run <run id> to verify in the run's worktree (pacer x pacer-design verify --project ${project} --board ${board} --url <url> --run <run id>). To check a screen built from this checkout instead, write a handoff here with pacer x pacer-design handoff --project ${project} --boards ${board}, then run verify again.`;

/** What the host said when it refused or failed a request, in the tool's own words: its code first, as the other tools do. */
function hostFailure(error: unknown): ToolError {
  if (!(error instanceof PluginError)) return new ToolError(error instanceof Error ? error.message : String(error));
  const why = error.code === "unavailable" ? ` (${error.message})` : "";
  const detail = error.code === "unavailable" ? error.hint ?? error.message : [error.message, error.hint].filter(Boolean).join(" ");
  return new ToolError(`${error.code}${why}: ${detail}`);
}

/**
 * `verify { project, board, url, viewport?, theme? }`: loads the built screen at a loopback address (the host does, in a browser of
 * its own), measures it as a board is measured and compares it with the acceptance points of the board's handoff. Only the points
 * are compared. The result is kept on the board for the canvas. The tool never changes product code and marks nothing reviewed.
 */
export async function verify(input: { project?: unknown; board?: unknown; url?: unknown; viewport?: unknown; theme?: unknown }, host: HostClient): Promise<VerifyOutput> {
  if (typeof input.board !== "string" || !BOARD_ID.test(input.board)) throw new ToolError("board is required: the id of a board that was handed off");
  if (typeof input.url !== "string" || !input.url || input.url.length > URL_MAX) throw new ToolError(`url is required: the address of the running screen, for example http://127.0.0.1:5173/`);
  if (input.theme !== undefined && input.theme !== "light" && input.theme !== "dark") throw new ToolError("theme is light or dark");
  const vp = input.viewport as { w?: unknown; h?: unknown } | undefined;
  if (vp !== undefined && !(typeof vp === "object" && vp !== null && Number.isInteger(vp.w) && Number.isInteger(vp.h))) throw new ToolError("viewport is { w, h } in whole pixels");
  const { project } = await projectAccess(host, input.project);
  const board = input.board;

  const index = readIndex(await project.read("canvas.json"));
  const entry = index.boards.find(b => b.id === board);
  if (!entry) throw new ToolError(`the project has no board ${board}`);
  const acceptText = await project.read(`handoff/${board}.accept.json`);
  const accept = acceptText === null ? null : parseAccept(acceptText);
  if (!accept || accept.board !== board) throw new ToolError(noHandoff(String(input.project), board));
  const bytes = await project.readBytes(entry.file);
  if (bytes === null) throw new ToolError(`the board file ${entry.file} does not exist`);
  // The board changed after the handoff: the points no longer describe it.
  if (staleBy(accept, createHash("sha256").update(bytes).digest("hex"))) throw new ToolError("conflict: Handoff is out of date; run handoff again");

  const viewport = vp === undefined ? accept.viewport : { w: vp.w as number, h: vp.h as number }, theme = (input.theme as "light" | "dark" | undefined) ?? accept.theme;
  let made: { report: string; truncated: boolean; screenshot: string | null; boardScreenshot: string | null; boardScreenshotWhy: string | null };
  try { made = await host.call("capability.canvas.urlReport", { board, url: input.url, viewport, theme }); }
  catch (error) { throw hostFailure(error); }
  const builtRoot = (await host.trees!.roots()).find(r => r.name === "built");
  const text = builtRoot ? await folder(host.trees!, builtRoot.tree, false).read(made.report) : null;
  let built = null;
  try { built = text === null ? null : readReport(JSON.parse(text)); } catch { /* reported below */ }
  if (!built) throw new ToolError("the host's layout report of the built screen could not be read");
  const notes: string[] = [];
  if (made.truncated) throw new ToolError("The built screen has more elements than one report holds, so acceptance points may be missing from it. Verify a smaller screen or a view with less on it.");
  const full = diffPoints(accept, built, { url: input.url, at: Date.now() });
  const cut = capMismatches(full.mismatches, MISMATCHES_MAX);
  if (cut.omitted) notes.push(`${full.mismatches.length} differences were found; ${MISMATCHES_MAX} are listed (every missing element among them) and ${cut.omitted} are left out`);
  const result: VerifyResult = { ...full, mismatches: cut.mismatches, ...(cut.omitted ? { omitted: cut.omitted } : {}) };
  try { await host.call("capability.canvas.verifyRecord", { board, result }); }
  catch (error) { throw hostFailure(error); }
  if (made.boardScreenshot === null) notes.push(`no picture of the board was made: ${made.boardScreenshotWhy ?? "the host's browser could not show it"}`);
  const extras = extraElementNames(accept, built);
  if (extras.more) notes.push(`${result.extraElements} elements of the built screen match no acceptance point; ${extras.names.length} are named in extras`);
  return { result, differences: describeMismatches(accept, result.mismatches), extras: extras.names, screenshots: { built: made.screenshot, board: made.boardScreenshot }, notes };
}
