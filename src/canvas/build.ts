/**
 * Starting a build from approved boards: the person's step after approval. It never decides what an approval is and never names a kind.
 *   1. the workflow is checked first (an unknown one is refused with the installed list, before anything is written);
 *   2. each board must be shown as approved by the service's own records (scan.ts `shownStatus`), never by what canvas.json says;
 *   3. the kind's own `handoffTool` is called through the same host path as a person's tool call, so it gets the same grants;
 *   4. the run's brief names the handoff files (repository-relative) and the check command the tool returned;
 *   5. the project folder as it is on disk (committed or not) is carried onto the run's branch, so the person never needs git. Boards a design run
 *      left approved on its own copy (its worktree, the run's view) are built from that copy: its folder is carried instead, and the
 *      person's checkout is never read or touched.
 */
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, posix, relative, sep } from "node:path";
import { CoreError } from "../core/errors";
import { callPluginTool } from "../plugins/tool-call";
import { getRun, listDefinitions, liveRuns, type RunRow } from "../workflow/store";
import { gitQuietEnv, resolveRunBase } from "../workflow/branch";
import type { Ctx } from "../types";
import { projectKind } from "./check";
import { listKinds } from "./kinds";
import { projectState, type ProjectState } from "./scan";
import { rememberedKinds } from "./findings";
import { buildsOfRun, canvasDatabase, runsOfProject } from "./store";
import type { ProjectRow } from "./store";
import { PLUGIN_ID } from "../plugins/tools-protocol";
import { BASE_VIEW, gitToplevel, runOfView, runView } from "./views";

const projectIdRe = /^cnv_[a-z2-7]{10}$/, BOARD_ID = /^[a-z0-9][a-z0-9-]{0,63}$/, TOOL_NAME = /^[a-z][a-z0-9-]{0,63}$/;

/** The workflow a build starts when none is named. It is a workflow of the pacer-dev plugin. */
export const DEFAULT_BUILD_WORKFLOW = "pacer-dev/feature";
export const BUILD_BOARDS_MAX = 12;

export interface BuildPlan {
  workflow: string;
  repo: string;
  title: string;
  brief: string;
  /** Repository-relative paths of the handoff's files, which the run commits on its own branch before its first step. */
  handoff: string[];
  /** The handoff's files by repository-relative path: the run's seed, never written into the person's checkout. */
  files: { path: string; text: string }[];
  /** The commit the run branch starts from. */
  base: { ref: string; sha: string };
  /** The project folder as the person has it on disk, which replaces that folder on the run's branch. */
  design: DesignTree;
  sourceView: string;
  /** Each board's content the handoff was made for. */
  hashes: Record<string, string>;
  boards: string[];
}

/** Agent-written words, on one line and without the characters that would open code. */
const plain = (text: string, max = 80): string => text.replace(/[`"'<>\\{}$\u0000-\u001f\u007f]+/g, " ").replace(/\s+/g, " ").trim().slice(0, max);

/** The installed workflow ids a build may start (not invalid, not disabled). */
function startable(ctx: Ctx): string[] {
  return [...new Set(listDefinitions(ctx).filter(def => !def.invalid && !def.disabled).map(def => def.id))].sort();
}

export function assertBuildWorkflow(ctx: Ctx, requested: string | undefined): string {
  const workflow = requested ?? DEFAULT_BUILD_WORKFLOW;
  const installed = startable(ctx);
  if (installed.includes(workflow.split("@")[0]!)) return workflow;
  const list = installed.length ? installed.join(", ") : "none";
  const what = requested === undefined ? `the default build workflow ${DEFAULT_BUILD_WORKFLOW} is not installed` : `unknown workflow '${workflow}'`;
  throw new CoreError("not_found", `${what}. Installed workflows: ${list}`, requested === undefined ? "Name one with --workflow <id>." : `Pick one of: ${list}`, { installed });
}

interface HandoffOut { files: { path: string; text: string }[]; boards: { board: string; hash: string; verify: boolean }[] }
const HANDOFF_FILE_MAX = 1024 * 1024;
/** The folder of the project a handoff writes, relative to the project folder. */
const HANDOFF_DIR = "handoff/";
const bad = (why: string) => new CoreError("conflict", `the handoff tool answered with something that is not a handoff of the boards asked for (${why})`);

/** A file name the plugin gave, as a path in the project's handoff folder: the seed commits nothing else, so nothing else is hidden in it. */
function plainPath(path: unknown): string {
  if (typeof path !== "string" || !SAFE_PATH.test(path)) throw bad("a file name is not plain");
  const clean = posix.normalize(path);
  if (clean !== path || clean.startsWith("../") || clean === ".." || clean.startsWith("/") || clean.split("/").includes("..")) throw bad("a file is outside the project folder");
  if (!clean.startsWith(HANDOFF_DIR)) throw bad(`a file is outside the project's ${HANDOFF_DIR} folder`);
  return clean;
}

/** What a plugin says is data: it must be exactly the boards asked for, and files that stay inside the project folder. */
function parseHandoff(text: string, asked: readonly string[]): HandoffOut {
  let raw: any;
  try { raw = JSON.parse(text); } catch { throw bad("not JSON"); }
  if (!raw || !Array.isArray(raw.files) || !raw.files.length || raw.files.length > 4 * BUILD_BOARDS_MAX || !Array.isArray(raw.boards)) throw bad("wrong shape");
  const files = raw.files.map((f: any) => {
    if (!f || typeof f.text !== "string" || f.text.length > HANDOFF_FILE_MAX) throw bad("a file has no text, or too much");
    return { path: plainPath(f.path), text: f.text };
  });
  if (new Set(files.map((f: { path: string }) => f.path)).size !== files.length) throw bad("a file is named twice");
  const boards = raw.boards.map((b: any) => {
    if (!b || typeof b.board !== "string" || typeof b.hash !== "string" || !/^[0-9a-f]{64}$/.test(b.hash)) throw bad("a board entry is not valid");
    return { board: b.board, hash: b.hash, verify: b.verify === true };
  });
  const names = boards.map((b: { board: string }) => b.board);
  if (new Set(names).size !== names.length || names.length !== asked.length || asked.some(id => !names.includes(id))) throw bad("other boards than asked for");
  return { files, boards };
}
const SAFE_PATH = /^[A-Za-z0-9_][A-Za-z0-9_. @+-]*(\/[A-Za-z0-9_.@+-][A-Za-z0-9_. @+-]*)*$/;

/**
 * Where the approved boards are: the base view (the person's checkout), else the copy of a design run whose review the person approved (its
 * view, `checkout:run-<id>`), newest run first. All boards of one build come from one place. Approval is the service's record of the person's
 * act on the content the board has now, never canvas.json's word.
 */
function buildSource(ctx: Ctx, state: ProjectState, boards: readonly string[], project: ProjectRow): { view: string; root: string } {
  const approvedIn = (view: string) => boards.every(id => state.boards.some(b => b.id === id && b.view === view && b.status === "approved"));
  if (approvedIn(BASE_VIEW)) return { view: BASE_VIEW, root: project.root };
  // The project's design runs newest first, and only those that ended done: the person approved their design at the review.
  const done = runsOfProject(ctx, project.id).filter(id => getRun(ctx, id)?.status === "done").map(runView);
  const run = done.map(view => state.views.find(v => v.view === view && v.state === "ok")).find(v => v && approvedIn(v.view));
  if (run) return { view: run.view, root: run.root };
  // Say why, of the base's copy when it has the board, else of a run's.
  const runViews = new Set(state.views.filter(v => runOfView(v.view) !== null).map(v => v.view));
  for (const id of boards) {
    const board = state.boards.find(b => b.id === id && b.view === BASE_VIEW) ?? state.boards.find(b => b.id === id && runViews.has(b.view));
    if (!board) throw new CoreError("not_found", `unknown board ${id}`);
    if (board.status !== "approved") throw new CoreError("conflict", `board ${id} is not approved (shown as ${board.status}${board.status_note ? `: ${board.status_note}` : ""})`, `A person approves it first: pacer canvas board set ${project.id} ${id} --status approved`);
  }
  throw new CoreError("conflict", "the boards are approved in different places (some in your checkout, some in a design run); build them separately");
}

export async function planBuild(ctx: Ctx, project: ProjectRow & { root: string }, input: { boards: string[]; workflow?: string }): Promise<BuildPlan> {
  const workflow = assertBuildWorkflow(ctx, input.workflow);
  const boards = [...new Set(input.boards)];
  const state = projectState(ctx, project.id);
  const source = buildSource(ctx, state, boards, project);
  const fromRun = source.view !== BASE_VIEW;
  // The kind and its handoff tool come from the plugin's contribution; the core names neither. A design run's project may have no canvas.json
  // in the person's checkout: its kind is the one the service remembered (canvas.kind.start records it), never the run copy's agent-written file.
  const remembered = fromRun ? rememberedKinds(ctx, project.id) : [];
  const kindId = projectKind(ctx, project) ?? (remembered.length === 1 ? remembered[0] : undefined);
  const kind = kindId === undefined ? undefined : listKinds(ctx).find(k => k.kind === kindId);
  if (!kind) throw new CoreError("invalid_input", "this project names no canvas kind that a plugin offers, so there is no handoff to build from", "pacer canvas kinds lists them");
  if (!kind.enabled) throw new CoreError("conflict", `the canvas kind ${kind.kind} is off`, `Turn it on first: pacer canvas enable ${kind.kind}`);
  if (!kind.handoffTool) throw new CoreError("invalid_input", `the canvas kind ${kind.kind} offers no handoff tool, so nothing can be built from its boards`);
  const repo = gitToplevel(project.root);
  if (!repo) throw new CoreError("invalid_input", "the project folder is not inside a git repository, so a build run has no repository to work in");
  const prefix = relative(repo, project.root).split(sep).join("/");
  if (prefix.startsWith("..") || (prefix !== "" && !SAFE_PATH.test(prefix))) throw new CoreError("invalid_input", "the project folder is outside its repository or has an unusual name");

  const base = await resolveRunBase(ctx, repo).then(b => ({ ref: b.base_ref, sha: b.base_sha }));
  // The folder the design is read from: the person's checkout, or the design run's worktree (same repository, same folder in it).
  const designRepo = fromRun ? gitToplevel(source.root) : repo;
  if (!designRepo || relative(designRepo, source.root).split(sep).join("/") !== prefix) throw new CoreError("conflict", "the design run's copy of the project is not in the same folder of the repository");
  // The boards as they are now, committed or not: their approval is of this content.
  const design = await designOnDisk(ctx, designRepo, prefix);

  // The handoff comes back unwritten: the run commits it on its own branch, so the person's checkout, index and branch stay as they are. It reads
  // the boards where they were approved: a design run's copy is named as the view, which the host grants read only.
  const out = await callPluginTool(ctx, kind.plugin, kind.handoffTool, { project: project.id, boards, write: false, ...(fromRun ? { view: source.view } : {}) }, { kind: "user" });
  const text = out.content.map(c => c.text).join("\n");
  if (out.isError) throw new CoreError("conflict", `the handoff did not run: ${plain(text, 600)}`);
  const done = parseHandoff(text, boards);
  // The handoff describes the boards it read; a design that changed meanwhile is not the one approved and handed off.
  if (!sameDesign(design, await designOnDisk(ctx, designRepo, prefix))) throw new CoreError("conflict", "the design changed while the build was starting", "Check the boards are still approved, then build again.");
  // Joined and normalised again: nothing may climb out of the repository, with or without a prefix.
  const files = done.files.map(f => ({ path: posix.normalize(prefix ? `${prefix}/${f.path}` : f.path), text: f.text }));
  const handoff = files.map(f => f.path);
  if (handoff.some(path => path === ".." || path.startsWith("../") || path.startsWith("/"))) throw bad("a file is outside the repository");
  // The command is the core's: the kind's plugin id and ids checked against their grammars. The plugin only says whether the tool exists.
  if (!PLUGIN_ID.test(kind.plugin) || !projectIdRe.test(project.id) || !TOOL_NAME.test(kind.handoffTool)) throw new CoreError("conflict", "the project, plugin or handoff tool name is not valid");
  const checks = done.boards.map(b => {
    if (!BOARD_ID.test(b.board)) throw bad("a board id is not valid");
    return b.verify
      ? `- board ${b.board} (content ${b.hash.slice(0, 12)}): \`pacer x ${kind.plugin} verify --project ${project.id} --board ${b.board} --url http://127.0.0.1:<port>/\``
      : `- board ${b.board} (content ${b.hash.slice(0, 12)}): the kind offers no check command; say so in your result`;
  });
  const brief = [
    `Build the approved screens of the canvas project "${plain(state.project.name)}" (${project.id}) as the product's real UI. Boards: ${boards.join(", ")}.`,
    "",
    "Read first (paths are relative to the repository):",
    ...handoff.map(path => `- ${path}`),
    "",
    "The .md file of each board is its build brief; the .accept.json file lists the measurable acceptance points. Do not edit the boards or the handoff files; if a board must change, say so in your result.",
    "",
    "When a screen runs on this machine, check it against its board (replace <port> with the port you serve it on, on 127.0.0.1, [::1] or localhost):",
    ...checks,
    "",
    "The run is not published until each board's check has passed for the content handed off: a missing check, or one with differences, holds its publish approval.",
    "",
    `A delegated agent may not hold the plugin tools. If you cannot run the check, do not skip it silently and do not claim the screen matches: report in your result that the check needs the planner or the person, with the board and the address the screen runs on. The handoff is on this run's branch only: whoever runs the check from outside the run's worktree (the planner or the person) adds \`--run <this run's id>\`, so it reads the run's worktree and never their own checkout.`,
  ].join("\n");
  return { workflow, repo, title: plain(`Build ${boards.join(", ")} from the handoff`, 120), brief, handoff, files, base, design, sourceView: source.view, boards, hashes: Object.fromEntries(done.boards.map(b => [b.board, b.hash])) };
}

/** At most this many files in a project folder are carried onto a build run's branch. */
export const DESIGN_FILES_MAX = 5000;
/** At most this many bytes of a project folder are carried onto a build run's branch. */
export const DESIGN_BYTES_MAX = 100 * 1024 * 1024;
type DesignMode = "100644" | "100755" | "120000";
export interface DesignTree { prefix: string; files: { path: string; blob: string; mode: DesignMode }[] }

/**
 * The project folder as it is on disk: what `git add -A` would stage there (ignored files left out, a deleted file gone, a link
 * stored as a link, never followed), staged into an index of its own so the person's checkout, index and branch never change.
 * The blobs are stored now, so the run branch gets exactly this content even if the folder changes later.
 */
async function designOnDisk(ctx: Ctx, repo: string, prefix: string): Promise<DesignTree> {
  const where = prefix || ".";
  const dir = mkdtempSync(join(tmpdir(), "pacer-build-"));
  try {
    const env = { ...gitQuietEnv(ctx), GIT_INDEX_FILE: join(dir, "index") };
    const git = async (args: string[], what: string, stdin?: string): Promise<string> => {
      const r = await ctx.run(["git", "-C", repo, ...args], 120_000, { env, ...(stdin !== undefined ? { stdin } : {}) });
      if (r.code !== 0) throw new CoreError("unavailable", `git could not ${what}`, plain(r.stderr, 300));
      return r.stdout;
    };
    const head = await ctx.run(["git", "-C", repo, "rev-parse", "--verify", "-q", "HEAD^{tree}"], 30_000, { env });
    await git(head.code === 0 ? ["read-tree", head.stdout.trim()] : ["read-tree", "--empty"], "read the design's files");
    await git(["add", "-A", "--", where], "store the design's files");
    // "<mode> <blob> <stage>\t<path>", NUL-separated: no path is quoted or split.
    const files = (await git(["ls-files", "-s", "-z", "--", where], "list the design's files")).split("\0").filter(Boolean).flatMap(entry => {
      const tab = entry.indexOf("\t"), [mode, blob] = entry.slice(0, tab).split(" ");
      // A submodule (160000) is not a design file.
      return mode === "100644" || mode === "100755" || mode === "120000" ? [{ path: entry.slice(tab + 1), blob: blob!, mode: mode as DesignMode }] : [];
    });
    if (files.length > DESIGN_FILES_MAX) throw new CoreError("conflict", `the project folder holds ${files.length} files, more than the ${DESIGN_FILES_MAX} a build carries`, "Move what is not part of the design out of the project folder, or ignore it in .gitignore, then build again.");
    if (files.length) {
      const sizes = (await git(["cat-file", "--batch-check=%(objectsize)"], "measure the design's files", files.map(f => f.blob).join("\n") + "\n")).trim().split("\n");
      const bytes = sizes.reduce((sum, n) => sum + (Number(n) || 0), 0);
      if (bytes > DESIGN_BYTES_MAX) throw new CoreError("conflict", `the project folder holds ${Math.ceil(bytes / 1048576)} MB, more than the ${DESIGN_BYTES_MAX / 1048576} MB a build carries`, "Move what is not part of the design out of the project folder, or ignore it in .gitignore, then build again.");
    }
    return { prefix, files };
  } finally { rmSync(dir, { recursive: true, force: true }); }
}
const sameDesign = (a: DesignTree, b: DesignTree): boolean => a.files.length === b.files.length
  && a.files.every((f, i) => f.path === b.files[i]!.path && f.blob === b.files[i]!.blob && f.mode === b.files[i]!.mode);

const building = new Map<string, Promise<unknown>>();
/**
 * Builds of one project, one at a time in this process (builds start only in the service). Planning waits on git and the
 * handoff tool, so two submits would otherwise both find no run in `existingBuildRun` and both start one.
 */
export function oneBuildAtATime<T>(projectId: string, action: () => Promise<T>): Promise<T> {
  const before = building.get(projectId) ?? Promise.resolve();
  const mine = before.catch(() => {}).then(action);
  const settled = mine.catch(() => {});
  building.set(projectId, settled);
  void settled.then(() => { if (building.get(projectId) === settled) building.delete(projectId); });
  return mine;
}

/** A double submit: a run still going for the same repository, workflow and brief (the brief names the boards' content) is the first one's. */
export function existingBuildRun(ctx: Ctx, plan: Pick<BuildPlan, "workflow" | "repo" | "brief">): RunRow | undefined {
  const id = plan.workflow.split("@")[0]!;
  return liveRuns(ctx).find(run => run.workflow === id && run.repo === plan.repo && run.brief === plan.brief);
}

/**
 * A board whose content a build run is still building: the service's record of this board and content, by a run that has
 * not ended. A second build of it is refused, whatever the request (another workflow, more boards), so two runs never build one design.
 */
export function liveBuildOf(ctx: Ctx, projectId: string, plan: Pick<BuildPlan, "hashes">): { board: string; runId: string } | undefined {
  const query = canvasDatabase(ctx).query<{ board: string; runId: string }, [string, string, string]>(
    `SELECT b.board, b.run_id AS runId FROM canvas_build_boards b JOIN workflow_runs r ON r.id = b.run_id
     WHERE b.project_id = ? AND b.board = ? AND b.hash = ? AND r.status IN ('running','waiting') LIMIT 1`);
  for (const [board, hash] of Object.entries(plan.hashes)) {
    const busy = query.get(projectId, board, hash);
    if (busy) return busy;
  }
  return undefined;
}

/**
 * "The run checks its work" (Build tab): a build run that a canvas build started is not published until a verify of each board's handed-off
 * content by this build or one of its descendants has passed (no differences). Checked before push and before approval is claimed, so
 * the question stays open: the person (or the planner) runs the check with --run, or answers revise. Without a passing result the refusal says
 * plainly which board was not checked or how it differs. A run no canvas build started is not held.
 */
export function assertBuildVerified(ctx: Ctx, runId: string): void {
  const builds = buildsOfRun(ctx, runId);
  if (!builds.length) return;
  const parts: string[] = [];
  for (const b of builds) {
    if (b.mismatches === null) parts.push(`board ${b.board} has not been checked against the built screen (no verify of the content that was handed off)`);
    else if (b.mismatches > 0) parts.push(`board ${b.board} differs from the built screen in ${b.mismatches} ${b.mismatches === 1 ? "place" : "places"}`);
  }
  if (!parts.length) return;
  const root = builds[0]!.runId;
  throw new CoreError("conflict", `The build cannot be published yet: ${parts.join("; ")}.`,
    `Run the check command in the build run's brief with --run ${root} against the running screen, or answer revise to have the build fixed.`,
    { reason: "verify_block", run_id: root, boards: builds.map(b => b.board) });
}
