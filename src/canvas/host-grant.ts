// What a call of a plugin that declares `canvas.projects` gets about the project it names, besides the project folder: the
// current layout reports of the boards it concerns (`reports`) and the service's approval records (`approvals/approvals.json`),
// as read only trees over a private copy that goes with the call. A plugin reads these because canvas.json is written by
// agents and proves nothing. Reports are the base view's, at the board's current key (its content and the shared files it
// renders with), so a render of an executor's view or of older system files is never granted.
import type { CallResources } from "../plugins/authority";
import { withTrees } from "../plugins/tree-grant";
import type { Ctx } from "../types";
import { privateFolder, type PrivateFile } from "./private-copy";
import { reportKey, storedReportsForKey } from "./report";
import { realpathSync } from "node:fs";
import { projectTreeName } from "../plugins/canvas-grant";
import { projectState } from "./scan";
import { listApprovals, listRunApprovals, listViews } from "./store";
import { BASE_VIEW, runOfView } from "./views";

export interface HostGrant { resources: CallResources | undefined; dir: string | null; dispose: () => void }
export interface HostGrantOptions {
  /** The boards the call names; when none, the boards a person approved. */
  boards?: readonly string[];
  sourceRunId?: string;
}

/** Most the reports of one call may weigh together. */
export const GRANT_REPORTS_MAX_BYTES = 16 * 1024 * 1024;
/** Most boards one call grants reports for (and one handoff covers). */
export const GRANT_BOARDS_MAX = 12;

/** Approved content hash by board id, as one JSON file: `{ v: 1, project, approvals: { <board>: <sha256 of the approved board file> } }`. */
/** A call that reads a design run's copy gets that copy's approvals (the person's review of the run), never the base view's. */
export const approvalsText = (ctx: Ctx, projectId: string, view: string = BASE_VIEW): string =>
  `${JSON.stringify({ v: 1, project: projectId, approvals: Object.fromEntries([...(view === BASE_VIEW ? listApprovals(ctx, projectId) : listRunApprovals(ctx, projectId, view))].sort(([a], [b]) => (a < b ? -1 : 1))) })}\n`;

/** The view and real folder the call's project tree is: a task's copy when the tree is that, else the project itself (base). */
function callView(ctx: Ctx, projectId: string, resources: CallResources | undefined): { view: string; root: string } | null {
  const tree = resources?.trees?.find(t => t.name === projectTreeName(projectId));
  if (!tree) return null;
  const real = (path: string) => { try { return realpathSync.native(path); } catch { return null; } };
  const own = listViews(ctx, projectId).find(v => v.view !== BASE_VIEW && v.state === "ok" && real(v.root) === tree.path);
  return { view: own?.view ?? BASE_VIEW, root: tree.path };
}

export async function hostGrant(ctx: Ctx, projectId: string, resources: CallResources | undefined, options: HostGrantOptions = {}): Promise<HostGrant> {
  // The reports are of the base view's boards; a call that reads a design run's copy (the person's or planner's choice, read only; the run's
  // approved design) gets that copy's, and its approvals. An executor's own view never brings its renders.
  const chosen = callView(ctx, projectId, resources)?.view;
  const from = chosen !== undefined && runOfView(chosen) !== null ? chosen : BASE_VIEW;
  const state = projectState(ctx, projectId), approvals = from === BASE_VIEW ? listApprovals(ctx, projectId) : listRunApprovals(ctx, projectId, from);
  const base = state.boards.filter(b => b.view === from && b.hash !== null);
  const targets = (options.boards?.length ? base.filter(b => options.boards!.includes(b.id)) : base.filter(b => approvals.get(b.id) === b.hash)).slice(0, GRANT_BOARDS_MAX);
  const files: PrivateFile[] = [];
  let bytes = 0, n = 0;
  for (const b of targets) {
    let key: string;
    try { key = reportKey(ctx, projectId, b.id, from).key; } catch { continue; }
    for (const r of storedReportsForKey(ctx, projectId, b.id, key)) {
      if (bytes + r.bytes > GRANT_REPORTS_MAX_BYTES) continue;
      bytes += r.bytes;
      files.push({ name: `reports/${n++}.json`, from: r.path, optional: true });
    }
  }
  const made = privateFolder("pacer-grant-", [...files, { name: "approvals/approvals.json", text: approvalsText(ctx, projectId, from) }], ["reports", "approvals", "built"]);
  try {
    // Separate trees: a plugin lists `reports` without meeting the approvals file. `built` is empty until the plugin asks the host
    // for the report of a built screen (`capability.canvas.urlReport`), which the host writes there; it goes with the call.
    const granted = withTrees(ctx, [{ name: "reports", root: `${made.dir}/reports`, mode: "read" }, { name: "approvals", root: `${made.dir}/approvals`, mode: "read" }, { name: "built", root: `${made.dir}/built`, mode: "read" }], resources);
    const where = callView(ctx, projectId, granted);
    return { resources: granted && where ? { ...granted, canvas: { project: projectId, built: `${made.dir}/built`, ...where, ...(options.sourceRunId ? { sourceRunId: options.sourceRunId } : {}) } } : granted, dir: made.dir, dispose: made.dispose };
  } catch (error) { made.dispose(); throw error; }
}
