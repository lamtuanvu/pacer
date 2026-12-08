/**
 * Starting a build from approved boards: the person's step after approval. It never decides what an approval is and never names a kind.
 *   1. the workflow is checked first (an unknown one is refused with the installed list, before anything is written);
 *   2. each board must be shown as approved by the service's own records (scan.ts `shownStatus`), never by what canvas.json says;
 *   3. the kind's own `handoffTool` is called through the same host path as a person's tool call, so it gets the same grants;
 *   4. the run's brief names the handoff files (repository-relative) and the check command the tool returned.
 */
import { posix, relative, sep } from "node:path";
import { CoreError } from "../core/errors";
import { callPluginTool } from "../plugins/tool-call";
import { listDefinitions, liveRuns, type RunRow } from "../workflow/store";
import type { Ctx } from "../types";
import { projectKind } from "./check";
import { listKinds } from "./kinds";
import { projectState } from "./scan";
import type { ProjectRow } from "./store";
import { PLUGIN_ID } from "../plugins/tools-protocol";
const projectIdRe = /^cnv_[a-z2-7]{10}$/, BOARD_ID = /^[a-z0-9][a-z0-9-]{0,63}$/;
import { BASE_VIEW, gitToplevel } from "./views";

/** The workflow a build starts when none is named. It is a workflow of the pacer-dev plugin. */
export const DEFAULT_BUILD_WORKFLOW = "pacer-dev/feature";
export const BUILD_BOARDS_MAX = 12;

export interface BuildPlan {
  workflow: string;
  repo: string;
  title: string;
  brief: string;
  /** Repository-relative paths of the files the handoff wrote. */
  handoff: string[];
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

interface HandoffOut { written: string[]; boards: { board: string; hash: string; verify: boolean }[] }
const bad = (why: string) => new CoreError("conflict", `the handoff tool answered with something that is not a handoff of the boards asked for (${why})`);
/** What a plugin says is data: it must be exactly the boards asked for, and files that stay inside the project folder. */
function parseHandoff(text: string, asked: readonly string[]): HandoffOut {
  let raw: any;
  try { raw = JSON.parse(text); } catch { throw bad("not JSON"); }
  if (!raw || !Array.isArray(raw.written) || raw.written.length > 4 * BUILD_BOARDS_MAX || !Array.isArray(raw.boards)) throw bad("wrong shape");
  const written: string[] = raw.written.map((path: unknown) => {
    if (typeof path !== "string" || !SAFE_PATH.test(path)) throw bad("a file name is not plain");
    const clean = posix.normalize(path);
    if (clean !== path || clean.startsWith("../") || clean === ".." || clean.startsWith("/") || clean.split("/").includes("..")) throw bad("a file is outside the project folder");
    return clean;
  });
  const boards = raw.boards.map((b: any) => {
    if (!b || typeof b.board !== "string" || typeof b.hash !== "string" || !/^[0-9a-f]{64}$/.test(b.hash)) throw bad("a board entry is not valid");
    return { board: b.board, hash: b.hash, verify: b.verify === true };
  });
  const names = boards.map((b: { board: string }) => b.board);
  if (new Set(names).size !== names.length || names.length !== asked.length || asked.some(id => !names.includes(id))) throw bad("other boards than asked for");
  return { written, boards };
}
const SAFE_PATH = /^[A-Za-z0-9_][A-Za-z0-9_. @+-]*(\/[A-Za-z0-9_.@+-][A-Za-z0-9_. @+-]*)*$/;

export async function planBuild(ctx: Ctx, project: ProjectRow & { root: string }, input: { boards: string[]; workflow?: string }): Promise<BuildPlan> {
  const workflow = assertBuildWorkflow(ctx, input.workflow);
  const boards = [...new Set(input.boards)];
  // The kind and its handoff tool come from the plugin's contribution; the core names neither.
  const kindId = projectKind(ctx, project);
  const kind = kindId === undefined ? undefined : listKinds(ctx).find(k => k.kind === kindId);
  if (!kind) throw new CoreError("invalid_input", "this project names no canvas kind that a plugin offers, so there is no handoff to build from", "pacer canvas kinds lists them");
  if (!kind.enabled) throw new CoreError("conflict", `the canvas kind ${kind.kind} is off`, `Turn it on first: pacer canvas enable ${kind.kind}`);
  if (!kind.handoffTool) throw new CoreError("invalid_input", `the canvas kind ${kind.kind} offers no handoff tool, so nothing can be built from its boards`);
  // Approval is the service's record of the person's act on the content the board has now, never canvas.json's word.
  const state = projectState(ctx, project.id);
  for (const id of boards) {
    const board = state.boards.find(b => b.id === id && b.view === BASE_VIEW);
    if (!board) throw new CoreError("not_found", `unknown board ${id}`);
    if (board.status !== "approved") throw new CoreError("conflict", `board ${id} is not approved (shown as ${board.status}${board.status_note ? `: ${board.status_note}` : ""})`, `A person approves it first: pacer canvas board set ${project.id} ${id} --status approved`);
  }
  const repo = gitToplevel(project.root);
  if (!repo) throw new CoreError("invalid_input", "the project folder is not inside a git repository, so a build run has no repository to work in");
  const prefix = relative(repo, project.root).split(sep).join("/");
  if (prefix.startsWith("..") || (prefix !== "" && !SAFE_PATH.test(prefix))) throw new CoreError("invalid_input", "the project folder is outside its repository or has an unusual name");

  const out = await callPluginTool(ctx, kind.plugin, kind.handoffTool, { project: project.id, boards }, { kind: "user" });
  const text = out.content.map(c => c.text).join("\n");
  if (out.isError) throw new CoreError("conflict", `the handoff did not run: ${plain(text, 600)}`);
  const done = parseHandoff(text, boards);
  // Joined and normalised again: nothing may climb out of the repository, with or without a prefix.
  const handoff = done.written.map(path => posix.normalize(prefix ? `${prefix}/${path}` : path));
  if (handoff.some(path => path === ".." || path.startsWith("../") || path.startsWith("/"))) throw bad("a file is outside the repository");
  // The command is the core's: the kind's plugin id and ids checked against their grammars. The plugin only says whether the tool exists.
  if (!PLUGIN_ID.test(kind.plugin) || !projectIdRe.test(project.id)) throw new CoreError("conflict", "the project or plugin id is not valid");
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
    "When a screen runs on this machine, check it against its board (replace <port> with the port you serve it on, on 127.0.0.1 or localhost):",
    ...checks,
    "",
    "A delegated agent may not hold the plugin tools. If you cannot run the check, do not skip it silently and do not claim the screen matches: report in your result that the check needs the planner or the person, with the board and the address the screen runs on.",
  ].join("\n");
  return { workflow, repo, title: plain(`Build ${boards.join(", ")} from the handoff`, 120), brief, handoff, boards };
}

/** A double submit: a run still going for the same repository, workflow and brief (the brief names the boards' content) is the first one's. */
export function existingBuildRun(ctx: Ctx, plan: Pick<BuildPlan, "workflow" | "repo" | "brief">): RunRow | undefined {
  const id = plan.workflow.split("@")[0]!;
  return liveRuns(ctx).find(run => run.workflow === id && run.repo === plan.repo && run.brief === plan.brief);
}
