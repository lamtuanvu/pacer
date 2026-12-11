// Where a canvas project meets a workflow run. A run's human step can link its question to a project (`question.link`); the
// agents the run started write boards into it. This module answers three things for the comment delivery and the project read:
// which run a project belongs to, which task wrote a board, and who should get the person's comments once the author's task is
// closed. It knows no step names and no kind: the link, the step rows and the revision log are all it reads.
import type { Ctx } from "../types";
import { fanoutAttempt, latestFanoutRows, REVIEW_REJECTED } from "../workflow/fanout";
import { readTask } from "../tasks/store";
import { isCodeStep } from "../workflow/schema";
import { branchOwner, getDefinition, getRun, listQuestions, openQuestionsLinkedTo, liveRuns, stepByTaskLineage, stepsOfRun, workflowSchemaPresent, type QuestionRow, type RunRow, type StepRow } from "../workflow/store";
import { listAttachments } from "./attach";
import { COMMENT_TEXT_LIMIT, addThread, dismissThreads, listThreads, type Thread } from "./comments";
import { publishThreads } from "./publish";
import { canvasDatabase, canvasInUse, getProject, isBuildRun, linkRunProject, listViews, listRevisions, recordRunApproval, runsOfProject, viewIndex } from "./store";
import { isOverridden, storedFindings } from "./findings";
import { reportKey } from "./report";
import { appendActivity } from "../activity/log";
import { readBoardFile, readIndexFile } from "./files";
import { BASE_VIEW, discoverViews, runView } from "./views";

const LIVE = ["running", "waiting"];
const isLive = (run: RunRow | null): run is RunRow => !!run && LIVE.includes(run.status);

/** The run's questions that point at this project, newest first. */
function linkedQuestions(ctx: Ctx, runId: string, projectId: string): QuestionRow[] {
  return listQuestions(ctx, runId).filter(q => q.link?.canvas === projectId).reverse();
}

/** The tasks that work in or hold views of the project, or wrote a revision of one of its boards (which outlasts the task's worktree). */
function projectTaskIds(ctx: Ctx, projectId: string): string[] {
  const ids = new Set<string>();
  for (const a of listAttachments(ctx, projectId)) if (a.taskId) ids.add(a.taskId);
  for (const v of listViews(ctx, projectId)) if (v.taskId) ids.add(v.taskId);
  for (const r of canvasDatabase(ctx).query<{ view: string }, [string]>("SELECT DISTINCT view FROM canvas_revisions WHERE project_id = ? AND view LIKE 'task:%'").all(projectId)) ids.add(r.view.slice("task:".length));
  return [...ids];
}

/**
 * The run a project belongs to: the live run whose step task attaches to it or has a view of it, else the live run with a question linked to it.
 * A run that has ended (a branch failed and failed the run, say) is still named when a task of it has a view here, so the project says why its boards stopped.
 */
export function runOfProject(ctx: Ctx, projectId: string): { runId: string; step: string } | null {
  if (!workflowSchemaPresent(ctx)) return null;
  // A run waiting on this project's review is the one it belongs to, whatever else touches it.
  const waiting = openQuestionsLinkedTo(ctx, projectId)[0];
  if (waiting) return { runId: waiting.runId, step: waiting.stepId };
  let ended: { runId: string; step: string } | null = null;
  // The run a canvas kind started for this project (canvas.kind.start): known from its first step on, before any task touches the project.
  for (const runId of runsOfProject(ctx, projectId)) {
    const run = getRun(ctx, runId);
    if (!run) continue;
    const latest = stepsOfRun(ctx, runId).reduce<StepRow | null>((a, b) => !a || b.startedAt >= a.startedAt ? b : a, null);
    const link = { runId, step: latest?.stepId ?? "" };
    if (isLive(run)) return link;
    ended ??= link;
  }
  for (const taskId of projectTaskIds(ctx, projectId)) {
    const step = stepByTaskLineage(ctx, taskId);
    // A build's steps work in a copy of the project too (the build branch carries the design), but a build run is the Build tab's, never the
    // project's design run: the run strip and the start status read this one.
    if (!step || isBuildRun(ctx, step.runId)) continue;
    if (isLive(getRun(ctx, step.runId))) return { runId: step.runId, step: step.stepId };
    ended ??= { runId: step.runId, step: step.stepId };
  }
  for (const run of liveRuns(ctx)) {
    const q = linkedQuestions(ctx, run.id, projectId)[0];
    if (q) return { runId: run.id, step: q.stepId };
  }
  return ended;
}

/** Every view the project has an index for, the base first. Indexes outlast a task's worktree, so a closed task's boards stay listed. */
function knownViews(ctx: Ctx, projectId: string): string[] {
  const rows = canvasDatabase(ctx).query<{ view: string }, [string]>("SELECT view FROM canvas_view_index WHERE project_id = ? ORDER BY view").all(projectId);
  return [...new Set([BASE_VIEW, ...listViews(ctx, projectId).map(v => v.view), ...rows.map(r => r.view)])];
}

/** The run branch of the run this project belongs to, when the run has one: where a revision of an accepted variant starts, since that branch holds its boards. */
export function runBranchOf(ctx: Ctx, projectId: string): string | null {
  const link = runOfProject(ctx, projectId);
  const run = link ? getRun(ctx, link.runId) : null;
  return run ? branchOwner(ctx, run).branch ?? null : null;
}

/** The board ids a view's last good index lists, with their titles. */
function boardsOfView(ctx: Ctx, projectId: string, view: string): { id: string; file: string; title: string }[] {
  return viewIndex(ctx, projectId, view)?.boards.map(b => ({ id: b.id, file: b.file, title: b.title })) ?? [];
}

/** The task whose view last wrote the board: the author of its newest recorded revision made in a task view. Null for a board only ever written in other views. */
export function authorTaskOf(ctx: Ctx, projectId: string, board: string): string | null {
  const files = new Set<string>();
  for (const view of knownViews(ctx, projectId)) for (const b of boardsOfView(ctx, projectId, view)) if (b.id === board) files.add(b.file);
  let newest: { at: number; view: string } | null = null;
  for (const file of files) {
    const revisions = listRevisions(ctx, projectId, file);
    for (let i = revisions.length - 1; i >= 0; i--) {
      if (!revisions[i]!.view.startsWith("task:")) continue;
      // The newest across the board's files by time; within a file the log is already in order.
      if (!newest || revisions[i]!.at >= newest.at) newest = { at: revisions[i]!.at, view: revisions[i]!.view };
      break;
    }
  }
  return newest ? newest.view.slice("task:".length) : null;
}

export interface ReviewContext {
  /** The open question of the run that points at this project, when one waits. */
  openQuestion: string | null;
  /** A revision the person asked for is not answered yet: comments sent to its author are open and unreplied. Approval waits. */
  revisionPending: boolean;
  /** Fan-out branches whose latest attempt failed. A branch whose work the review rejected (a variant the person did not choose) is not one. */
  failedBranches: string[];
  /** The boards each fan-out branch wrote, by branch name. */
  boardsByBranch: Record<string, string[]>;
  /** The title of each board in boardsByBranch, by board id: a variant the person did not choose is named by its board on the canvas. */
  boardTitles?: Record<string, string>;
}

const EMPTY: ReviewContext = { openQuestion: null, revisionPending: false, failedBranches: [], boardsByBranch: {}, boardTitles: {} };

/** The fan-out rows of the run: the latest attempt of every branch of every fan-out step. */
function branchRows(ctx: Ctx, runId: string): StepRow[] {
  const byStep = Map.groupBy(stepsOfRun(ctx, runId), s => s.stepId);
  const out: StepRow[] = [];
  for (const rows of byStep.values()) if (rows.some(r => r.branch !== undefined)) out.push(...latestFanoutRows(rows).filter(r => r.branch !== undefined));
  return out;
}

/** What a person reviewing the project needs to know about its run: the open question, which branch failed, and who wrote what. */
export function reviewContext(ctx: Ctx, projectId: string): ReviewContext {
  const link = runOfProject(ctx, projectId);
  if (!link) return { ...EMPTY, boardsByBranch: {}, boardTitles: {} };
  const open = linkedQuestions(ctx, link.runId, projectId).find(q => q.status === "open");
  const rows = branchRows(ctx, link.runId);
  const failedBranches = rows.filter(r => r.status === "failed" && r.error !== REVIEW_REJECTED).map(r => r.branch!);
  const boardsByBranch: Record<string, string[]> = {}, boardTitles: Record<string, string> = {};
  const seen = new Set<string>();
  for (const view of knownViews(ctx, projectId)) {
    for (const { id, title } of boardsOfView(ctx, projectId, view)) {
      if (seen.has(id)) continue;
      seen.add(id);
      const author = authorTaskOf(ctx, projectId, id);
      const step = author ? stepByTaskLineage(ctx, author) : null;
      if (step?.runId !== link.runId || step.branch === undefined) continue;
      (boardsByBranch[step.branch] ??= []).push(id);
      boardTitles[id] = title;
    }
  }
  for (const branch of Object.keys(boardsByBranch)) boardsByBranch[branch]!.sort();
  return { openQuestion: open?.id ?? null, revisionPending: revisionPending(ctx, projectId), failedBranches: [...new Set(failedBranches)].sort(), boardsByBranch, boardTitles };
}

/**
 * A revision the person asked for is not merged yet: the run is live, no review question waits, and the latest linked question was answered with a revise.
 * The run's revision step is then running, or parked for the person's accept; the review opens again only after it merged into the run branch.
 */
export function revisionPending(ctx: Ctx, projectId: string): boolean {
  const link = runOfProject(ctx, projectId);
  if (!link || !isLive(getRun(ctx, link.runId))) return false;
  const latest = linkedQuestions(ctx, link.runId, projectId)[0];
  if (!latest || latest.status !== "answered") return false;
  const answer = latest.answer?.startsWith("{") ? (JSON.parse(latest.answer) as { answer?: string }).answer : latest.answer;
  return answer === "revise";
}

export const AUTHOR_DISMISSED = "Author dismissed: this variant was set aside, so nobody will answer this comment. The text is kept.";

/** When a variant is rejected or skipped, close its open threads as author dismissed: resolved, with a note the person sees; the text stays. */
export function dismissAuthorThreads(ctx: Ctx, taskId: string): string[] {
  // Only a fan-out branch is a variant someone chose between.
  if (!workflowSchemaPresent(ctx) || !canvasInUse(ctx) || stepByTaskLineage(ctx, taskId)?.branch === undefined) return [];
  const view = `task:${taskId}`;
  const ids: string[] = [];
  for (const project of canvasDatabase(ctx).query<{ project_id: string }, [string]>("SELECT DISTINCT project_id FROM canvas_threads WHERE view = ?").all(view)) {
    for (const t of listThreads(ctx, project.project_id, { state: "open" })) if (t.anchor.view === view) ids.push(t.id);
  }
  const closed = dismissThreads(ctx, ids, AUTHOR_DISMISSED);
  // An open canvas learns of it through the ordinary comment events.
  if (closed.length) void publishThreads(ctx, closed).catch(() => { /* the state is written; clients catch up on their next read */ });
  return closed;
}

/** Whether the run is at its review for this project: a question linked to the project waits for the person. */
export function reviewIsOpen(ctx: Ctx, projectId: string): boolean {
  return openQuestionsLinkedTo(ctx, projectId).length > 0;
}

/** A variant the person set aside: its task was rejected, or its fan-out step was skipped. Its comments and boards no longer count. */
export function isDismissedVariant(ctx: Ctx, taskId: string): boolean {
  const task = readTask(ctx, taskId);
  // A rejection leaves the task settled with no continuation. A send-back (or a retry) records the same refusal but the work goes on: it is no dismissal.
  const continuing = !!task?.retriedBy || ["queued", "running", "needs_input"].includes(task?.state ?? "");
  if (task?.review && !task.review.accepted && !continuing) return true;
  const row = workflowSchemaPresent(ctx) ? stepByTaskLineage(ctx, taskId) : null;
  return !!row && row.branch !== undefined && (row.result as { skipped?: unknown } | undefined | null)?.skipped === true;
}

/** The one task that wrote every board of the project, when there is exactly one: the task a whole-design note belongs to. */
export function soleAuthorOf(ctx: Ctx, projectId: string): string | null {
  const ids = new Set<string>();
  for (const view of knownViews(ctx, projectId)) for (const b of boardsOfView(ctx, projectId, view)) ids.add(b.id);
  const authors = new Set([...ids].map(id => authorTaskOf(ctx, projectId, id)).filter(a => a === null || !isDismissedVariant(ctx, a)));
  return authors.size === 1 ? [...authors][0] ?? null : null;
}

/** The note of a revise answer as one thread on the project, so the revising agent finds it where it finds every comment. Nothing when a thread is open
 *  already (the person's comments are the request) or the project has no board to anchor to. */
export function addRevisionNote(ctx: Ctx, projectId: string, note: string, answeredBy: string): Thread | null {
  // The thread reads as the person's comment, so only the person's own answer makes one.
  if (answeredBy !== "person" || !getProject(ctx, projectId) || listThreads(ctx, projectId, { state: "open" }).length) return null;
  const all = knownViews(ctx, projectId).flatMap(view => boardsOfView(ctx, projectId, view).map(b => ({ ...b, view })));
  // With one author for every board there is one task to revise in: the note is anchored in that task's own view, where its delivery goes.
  const sole = soleAuthorOf(ctx, projectId);
  const own = sole ? boardsOfView(ctx, projectId, `task:${sole}`)[0] : undefined;
  const found = own && sole ? { ...own, view: `task:${sole}` } : all[0];
  if (!found) return null;
  const { id: board, file, view } = found;
  const text = `Revision requested for the whole design: ${note}`.slice(0, COMMENT_TEXT_LIMIT);
  return addThread(ctx, projectId, { board, view, file, boardX: 0, boardY: 0 }, text, "human");
}

/**
 * A read-only step task of a live run whose step is over: a critique that reported. Its worktree can still be a view of the run's boards, but it
 * changes no board and takes no more comments: the person's comments on them are for the run's revision (successorTaskOf). A variant the person
 * accepted or set aside is a closed task already.
 */
export function finishedStepTask(ctx: Ctx, taskId: string): boolean {
  if (!workflowSchemaPresent(ctx)) return false;
  const step = stepByTaskLineage(ctx, taskId);
  const run = step ? getRun(ctx, step.runId) : null;
  if (!step || !isLive(run)) return false;
  const task = readTask(ctx, taskId);
  if (task && ["queued", "running", "needs_input"].includes(task.state)) return false;
  const def = (getDefinition(ctx, `${run.workflow}@${run.version}`) ?? getDefinition(ctx, run.workflow))?.steps[step.stepId];
  const readsOnly = def?.type === "agent" && !isCodeStep(def);
  return readsOnly && ["done", "failed", "stopped"].includes(step.status);
}

/**
 * The person approved the design at the run's review: their approval of the boards the run drew, as they are on the run's copy (its worktree,
 * where the work they accepted is merged), is recorded as the run's approval of that copy (canvas_run_approvals), so they approve once; the build
 * takes these boards from the run (canvas.kind.build). The base view's approvals are never touched. Not approved:
 *   - a board no task of this run drew (the run's canvas.json is agent-written; a board it carries from the repository is not the run's work),
 *   - one the person's checkout has as it is (approving it there is the person's own act on base),
 *   - one with a blocking finding open for this content that the person did not override: the same gate as approving on the canvas.
 * Only the person's answer calls this: an agent never approves a board.
 */
export function approveRunBoards(ctx: Ctx, projectId: string, runId: string): { approved: string[]; blocked: string[] } {
  const project = getProject(ctx, projectId);
  if (!project) return { approved: [], blocked: [] };
  // The run's copy is a view of the project from now on, also after the run ended: it is where the approved design lives.
  linkRunProject(ctx, projectId, runId);
  const view = discoverViews(ctx, project).find(v => v.view === runView(runId) && v.state === "ok");
  if (!view) return { approved: [], blocked: [] };
  // The run's canvas.json as it is, else the last good one the canvas read of that copy.
  const index = readIndexFile(view.root);
  const entries = index.ok ? index.index.boards : viewIndex(ctx, projectId, view.view)?.boards ?? [];
  const hashOf = (root: string, file: string): string | null => { try { const read = readBoardFile(root, file); return "hash" in read ? read.hash : null; } catch { return null; } };
  const approved: string[] = [], blocked: string[] = [];
  for (const entry of entries) {
    const hash = hashOf(view.root, entry.file);
    if (hash === null) continue;
    const author = authorTaskOf(ctx, projectId, entry.id);
    if (!author || stepByTaskLineage(ctx, author)?.runId !== runId) continue;
    if (hashOf(project.root, entry.file) === hash) continue;
    const blocks = storedFindings(ctx, projectId, { view: view.view, board: entry.id }).filter(f => f.severity === "block" && f.hash === hash);
    let key: string | null = null;
    try { key = reportKey(ctx, projectId, entry.id, view.view).key; } catch { /* not in the state: no override can be known */ }
    if (blocks.length && !(key !== null && isOverridden(ctx, projectId, view.view, entry.id, key))) { blocked.push(entry.id); continue; }
    recordRunApproval(ctx, projectId, view.view, entry.id, hash);
    approved.push(entry.id);
  }
  if (blocked.length) {
    try {
      appendActivity(ctx, { kind: "verdict", level: "warn", ...(project.repo ? { repo: project.repo } : {}),
        text: `run ${runId}: the design is approved, but ${blocked.length === 1 ? "board" : "boards"} ${blocked.join(", ")} ${blocked.length === 1 ? "is" : "are"} not: blocking findings are open. Open the canvas, look at the findings, then fix the ${blocked.length === 1 ? "board" : "boards"} or approve with an override.` });
    } catch { /* the log must not undo the approvals */ }
  }
  return { approved, blocked };
}

/**
 * The person's unsent comments on a run's work: drafts anchored in the run's own view, in the view of one of its step tasks, or on a board one of
 * its tasks drew. Drafts on anything else (base boards, another checkout's) are not the run's and stay drafts.
 */
export function runDraftThreads(ctx: Ctx, projectId: string, runId: string): Thread[] {
  const ofRun = (taskId: string | null) => !!taskId && stepByTaskLineage(ctx, taskId)?.runId === runId;
  return listThreads(ctx, projectId, { delivery: "draft" }).filter(t => t.state !== "resolved" && t.comments.some(c => c.author === "human")
    && (t.anchor.view === runView(runId) || (t.anchor.view.startsWith("task:") && ofRun(t.anchor.view.slice("task:".length))) || ofRun(authorTaskOf(ctx, projectId, t.anchor.board))));
}

export type Successor = { taskId: string } | { waiting: string };
export const NO_REVISION_YET = "The run has not started its revision yet.";

/**
 * Who takes the comments on a board whose author's task is closed: the task the run started after the person answered its linked question
 * (a revision step), when the run has one. Null when it has none, or the task belongs to no live run linked to this project: the comments then go to
 * a new task on the run branch, which holds the accepted boards.
 */
export function successorTaskOf(ctx: Ctx, projectId: string, closedTaskId: string): Successor | null {
  if (!workflowSchemaPresent(ctx)) return null;
  const step = stepByTaskLineage(ctx, closedTaskId);
  if (!step || !isLive(getRun(ctx, step.runId))) return null;
  const questions = linkedQuestions(ctx, step.runId, projectId);
  if (!questions.length) return null;
  const answeredAt = Math.max(0, ...questions.filter(q => q.status === "answered").map(q => q.answeredAt ?? 0));
  // The review is open: the revision step starts when the person answers, and takes the comments then.
  if (questions[0]!.status === "open" || answeredAt === 0) return { waiting: NO_REVISION_YET };
  // The first step the run started after the answer is the one the answer led to. Later steps (a critique that follows the revision) are not
  // asked: if the first is over, or only reads, the comments have no one here.
  const answered = questions.find(q => q.status === "answered")!;
  const edgeFrom = `${step.runId}/${answered.stepId}#${answered.attempt}`;
  const first = stepsOfRun(ctx, step.runId)
    .filter(s => s.branch === undefined && s.startedAt >= answeredAt && (s.trigger ?? "").startsWith(edgeFrom))
    .sort((a, b) => a.startedAt - b.startedAt)[0];
  if (!first) return { waiting: NO_REVISION_YET };
  // The answer led to a step with no task (the review asked again): there is no one to take the comments here.
  if (!first.taskId) return null;
  const run = getRun(ctx, step.runId)!;
  const def = (getDefinition(ctx, `${run.workflow}@${run.version}`) ?? getDefinition(ctx, run.workflow))?.steps[first.stepId];
  const readsOnly = def?.type === "agent" && !isCodeStep(def);
  // A revision parked for the person's accept still takes comments (it is resumed); one that is over, or only reads, does not.
  return (first.status === "running" || first.status === "waiting") && !readsOnly ? { taskId: first.taskId! } : null;
}

export const SECOND_VARIANT_REFUSED = "Another variant of this design is already accepted. Accept one variant only: reject this one and skip its step, or send it back.";

/** The canvas projects a task wrote boards into, from the revision log (it outlasts the task's worktree). */
function projectsWrittenBy(ctx: Ctx, taskId: string): Set<string> {
  return new Set(canvasDatabase(ctx).query<{ project_id: string }, [string]>("SELECT DISTINCT project_id FROM canvas_revisions WHERE view = ?").all(`task:${taskId}`).map(r => r.project_id));
}

/**
 * Why accepting this task is refused: it is one branch of a fan-out whose other branch already merged into the same canvas project. Variants of one design all
 * edit the project's index, so a second merge would conflict and mix two designs. Null for every task that is not such a branch.
 */
export function variantAcceptRefusal(ctx: Ctx, taskId: string): string | null {
  if (!workflowSchemaPresent(ctx)) return null;
  const row = stepByTaskLineage(ctx, taskId);
  if (!row || row.branch === undefined) return null;
  // Only where the canvas is in use can two variants write one project; a home that never used it never opens the canvas tables.
  // Any run counts (a design run may be started with `pacer run start`, not only from the canvas), so this is not the run link.
  if (!canvasInUse(ctx)) return null;
  const mine = projectsWrittenBy(ctx, taskId);
  if (!mine.size) return null;
  const attempt = fanoutAttempt(row);
  for (const sibling of stepsOfRun(ctx, row.runId)) {
    if (sibling.stepId !== row.stepId || sibling.branch === undefined || sibling.branch === row.branch || fanoutAttempt(sibling) !== attempt || !sibling.taskId) continue;
    if (!readTask(ctx, sibling.taskId)?.review?.accepted) continue;
    if ([...projectsWrittenBy(ctx, sibling.taskId)].some(id => mine.has(id))) return SECOND_VARIANT_REFUSED;
  }
  return null;
}
