import { owesDecision } from "../../messaging/liveness";
import { getWork } from "../../dispatch/work";
import { activeAgentSessions } from "../../session/agents-state";
import { fullTaskTitle } from "../../core/short-title";
import { repoFor, registeredRepo, listRepos, labelsFor } from "../../core/repos";
import { taskData } from "../../link/pump";
import type { TaskData } from "../../link/envelope";
import type { TaskRecord } from "../../tasks/types";
import { awaitsAnswer } from "../../tasks/types";
import { loadRunStepIndex, ordinaryVisibilityOfRecord } from "../../workflow/ordinary-list";
import { ordinaryVisibility } from "../../workflow/ordinary-visibility";
import type { Ctx } from "../../types";
import { unreadCounts } from "../../messaging/store";
import { getLiveness, listLiveness, type LivenessRow } from "../../messaging/liveness-store";
import { parentOfTask } from "../../messaging/participants";
import type { ApiTask } from "./types";
import { taskAccountModel } from "../../tasks/account-model";

type UnreadCounts = ReturnType<typeof unreadCounts>;
/** apiTasks batches this once (listLiveness) instead of two SELECTs per task (own + parent). */
type LivenessLookup = (node: string) => LivenessRow | null;
export function apiTask(ctx: Ctx,t: TaskRecord, repoLabels?: Map<string,string>, counts?: UnreadCounts, activeCount?:number, liveness?: LivenessLookup): ApiTask {
 const work=getWork(ctx,t.id);
 const unread=(counts??unreadCounts(ctx,"human",[t.id])).get(t.id);
 const lookupLiveness=liveness??(node=>getLiveness(ctx,node));
 // parentOfTask(ctx,t), not parentOf(ctx,`task:${t.id}`): t is already a fresh read of this
 // exact record, so this skips a second store lookup of it (see parentOfTask's comment).
 const own=lookupLiveness(`task:${t.id}`), parent=parentOfTask(ctx,t), parentRow=parent?lookupLiveness(parent):null;
 // A caller's owed decision marks only the settled tasks it owes; failed, limit and question tasks raise their own item.
 const parentApplies=parentRow?.reason!=="caller_decision"||(["done","partial"].includes(t.state)&&owesDecision(t));
 const live=own?.reason?own:parentRow?.reason&&parentRow.escalatedAt&&parentApplies?parentRow:null;
 const repo=t.repo??registeredRepo(ctx,t.brief.repo)??{...repoFor(ctx,t.brief.repo),identityUnverified:true as const},labels=repoLabels??labelsFor([...listRepos({...ctx,readOnly:true}),repo]);
 const active=activeCount??activeAgentSessions(ctx).filter(s=>s.task_id===t.id).length;
 // The read model places the diagnostics fields after host (Rust parity), so leave them out of the event shape here.
 const {diagnosticCheck:_check,diagnosticRecheck:_recheck,...event}=taskData(t);
 const accountModel=taskAccountModel(t);
 // Additive flags clients ignore if unknown: human-started roots, and when liveness was escalated.
 const userStarted = !!work && !work.parentId && t.origin === "human";
 const workView = work ? { rootId: work.rootId, parentId: work.parentId, depth: work.depth, allowDelegation: work.options.allowDelegation, ...(userStarted ? { userStarted: true } : {}) } : undefined;
 const livenessView = live ? { stalled: !!live.stalledAt, reason: live.reason, ...(live.node !== `task:${t.id}` ? { waitingOn: live.node } : {}), since: live.since, ...(live.escalatedAt ? { escalatedAt: live.escalatedAt } : {}) } : undefined;
 return {...event,...(workView?{work:workView}:{}),...(active?{activeAgentSessions:active}:{}),...(t.archived?{archived:true,archivePath:t.archivePath}:{}),fullTitle:fullTaskTitle(t),...(t.question?{question:t.question}:{}),...(t.promptWait?{promptWait:t.promptWait}:{}),rev:t.rev,queue:t.queue??null,...(t.source?{source:t.source}:{}),...(t.origin?{origin:t.origin}:{}),repo:{...repo,label:labels.get(repo.key)!},kind:t.kind??null,host:t.run?.host??null,account:accountModel.account,model:accountModel.model,...(t.diagnosticCheck?{diagnosticCheck:t.diagnosticCheck}:{}),...(t.diagnosticRecheck?{diagnosticRecheck:t.diagnosticRecheck}:{}),...(livenessView?{liveness:livenessView}:{}),...(unread?{messages:{unreadForHuman:unread.unread,...(unread.question?{question:{id:unread.question.id,text:unread.question.body.slice(0,1000),at:unread.question.createdAt}}:{})}}:{})};
}
/** Batch labels once: apiTask alone reads task-backed repository labels. */
export function apiTasks(ctx: Ctx, records: TaskRecord[]): ApiTask[] {
 const repos=records.map(t=>t.repo??registeredRepo(ctx,t.brief.repo)??{...repoFor(ctx,t.brief.repo),identityUnverified:true as const});
 const labels=labelsFor([...listRepos({...ctx,readOnly:true},repos),...repos]);
 const counts=unreadCounts(ctx,"human",records.map(t=>t.id));
 const active=new Map<string,number>();
 for(const s of activeAgentSessions(ctx))active.set(s.task_id,(active.get(s.task_id)??0)+1);
 // One SELECT for every node instead of up to two (own + parent) per task: msg_liveness is
 // small (only nodes that ever stalled), so this is a plain in-memory lookup from here on.
 const livenessByNode=new Map(listLiveness(ctx).map(row=>[row.node,row]));
 const liveness:LivenessLookup=node=>livenessByNode.get(node)??null;
 return records.map((t,i)=>apiTask(ctx,{...t,repo:repos[i]},labels,counts,active.get(t.id)??0,liveness));
}
/** Preserve task.list's per-task label scope, sharing registry reads and label work. */
export function apiTaskPage(ctx: Ctx, records: TaskRecord[]): ApiTask[] {
 if (!records.length) return [];
 const registered = listRepos({...ctx,readOnly:true});
 const counts = unreadCounts(ctx,"human",records.map(t=>t.id));
 const labels = new Map<string, Map<string,string>>();
 const legacyRepos = new Map<string, ApiTask["repo"]>();
 return records.map(t => {
  let repo = t.repo ?? legacyRepos.get(t.brief.repo);
  if (!repo) {
   repo = registeredRepo(ctx,t.brief.repo) ?? {...repoFor(ctx,t.brief.repo),identityUnverified:true as const};
   legacyRepos.set(t.brief.repo,repo);
  }
  const key = JSON.stringify([repo.key,repo.path]);
  let names = labels.get(key);
  if (!names) { names = labelsFor([...registered,repo]); labels.set(key,names); }
  return apiTask(ctx,{...t,repo},names,counts);
 });
}
/**
 * Recent window shared by the published task list and the attention input.
 * Needs-input tasks (stored, and running with an open question via `visibleTaskState`)
 * never age out. One that was answered, retried or dismissed is not kept for its state.
 * Tasks that still await an answer, and tasks that are still running, are kept
 * in addition to the newest 200. Running rows are live executor and host facts.
 */
function windowTasks(rows: readonly ApiTask[], now: number): ApiTask[] {
 const active = rows.filter(t => (!!t.activeAgentSessions || ["queued","running"].includes(t.state) || awaitsAnswer(t))
   || (!t.dismissed && t.updatedAt>=now-86400));
 const sorted = active.sort((a,b)=>b.updatedAt-a.updatedAt);
 const kept = new Map(sorted.slice(0,200).map(t=>[t.id,t]));
 for (const t of sorted) if (awaitsAnswer(t) || t.state === "running" || !!t.activeAgentSessions) kept.set(t.id, t);
 return [...kept.values()].sort((a,b)=>b.updatedAt-a.updatedAt);
}
function mergeWindows(listed: readonly ApiTask[], steps: readonly ApiTask[]): ApiTask[] {
 const kept = new Map<string, ApiTask>();
 for (const task of listed) kept.set(task.id, task);
 for (const task of steps) if (!kept.has(task.id)) kept.set(task.id, task);
 return [...kept.values()].sort((a, b) => b.updatedAt - a.updatedAt);
}
/**
 * `listed` is the ordinary task list (no engine-owned kinds, no run step tasks).
 * `includingRunSteps` is that ordinary window plus a separate step window, each
 * capped at 200, so step rows cannot crowd an ordinary task out. Running steps
 * stay in the step window past that cap. Capacity is not read from either window.
 */
export function snapshotTaskViews(ctx: Ctx, records: TaskRecord[]): { listed: ApiTask[]; includingRunSteps: ApiTask[] } {
 const index = loadRunStepIndex(ctx);
 const base = records.filter(t => !t.archived && ordinaryVisibilityOfRecord(t, index) !== "engine-owned");
  const rows = apiTasks(ctx, base).map(t => ordinaryVisibilityOfRecord(t, index) === "run-step" ? { ...t, runStep: true as const } : t);
  const listed = windowTasks(rows.filter(t => ordinaryVisibility(t) === "ordinary"), ctx.now);
  const steps = windowTasks(rows.filter(t => ordinaryVisibility(t) === "run-step"), ctx.now);
  return { listed, includingRunSteps: mergeWindows(listed, steps) };
}
/** Ordinary snapshot task list. Pass `includeRunSteps` for attention and capacity. */
export function snapshotTasks(ctx: Ctx, records: TaskRecord[], opts?: { includeRunSteps?: boolean }): ApiTask[] {
 const views = snapshotTaskViews(ctx, records);
 return opts?.includeRunSteps ? views.includingRunSteps : views.listed;
}
export type AttentionTask = Pick<TaskData, "state" | "review" | "resolved" | "dismissed" | "retriedBy" | "reviewRequest" | "acceptanceState">;
export function taskAttentionReason(t: AttentionTask): "checks_failed" | "incomplete" | "review_requested" | null {
 if (!["done", "partial"].includes(t.state) || t.review || t.resolved || t.dismissed || t.retriedBy) return null;
 if (t.acceptanceState === "failed") return "checks_failed";
 if (t.state === "partial") return "incomplete";
 return t.reviewRequest ? "review_requested" : null;
}
export function needsReview(t: AttentionTask): boolean {
 return taskAttentionReason(t) === "review_requested";
}

/** Reverse retry links also cover snapshots published before retriedBy was persisted. */
export function supersededTaskIds(tasks: Pick<TaskData,"id"|"retryOf"|"retriedBy"|"state"|"dismissed">[]): Set<string> {
 const activeRetries = tasks.filter(t=>!t.dismissed&&t.state!=="stopped");
 const ids = new Set(activeRetries.map(t=>t.id));
 return new Set([
  ...tasks.filter(t=>t.retriedBy&&ids.has(t.retriedBy)).map(t=>t.id),
  ...activeRetries.flatMap(t=>t.retryOf?[t.retryOf]:[]),
 ]);
}
