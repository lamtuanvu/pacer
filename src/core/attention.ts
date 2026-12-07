import type { Ctx } from "../types";
import { loadStrategy } from "../config/strategy";
import { computeStatus } from "../engine/status";
import { listActiveAndRecentTasks } from "../tasks/store";
import { isEngineOwnedKind } from "../tasks/engine-owned";
import { taskRecordStatus } from "../tasks/api";
import { snapshotTasks } from "../api/read-model/tasks";
import { buildExecutors, buildAccounts, buildPlanner } from "../api/read-model/capacity";
import { buildSetup } from "../api/read-model/summary";
import { readModelContext, retryTargetFor } from "../api/read-model";
import { deriveTaskItems as deriveItems } from "./task-attention";
import { dismissItem, snoozeItem } from "../attention/store";
import { dismiss as dismissTasks } from "./tasks";
import { discoveryRuleInput } from "../discovery/prompts";
import {
  deriveWorkflowAttention,
  openBlockingPersonQuestionAskerIds,
  suppressOrdinaryQuestionItems,
} from "../workflow/attention";
import { deriveCanvasAttention } from "../canvas/attention";
import { assertDismissable } from "../workflow/review";

/** Ordinary attention never surfaces engine-owned tasks (D2.12). */
function attentionTasks(ctx: Ctx) {
  return listActiveAndRecentTasks(ctx).filter(t => !isEngineOwnedKind(t.kind));
}

function mergeAttention(ctx: Ctx, ordinary: ReturnType<typeof deriveItems>) {
  const filtered = suppressOrdinaryQuestionItems(ordinary, openBlockingPersonQuestionAskerIds(ctx));
  return [...filtered, ...deriveWorkflowAttention(ctx), ...deriveCanvasAttention(ctx)];
}

async function raisedItems(ctx: Ctx) {
  let strategy;
  try { strategy=loadStrategy(ctx); } catch {
    const context=await readModelContext(ctx);
    const tasks = snapshotTasks(ctx, attentionTasks(ctx).map(t => taskRecordStatus(ctx, t)), { includeRunSteps: true });
    return mergeAttention(ctx, deriveItems({now:ctx.now,tasks,executors:[],accounts:[],planner:null,setup:buildSetup(context.setup),update:null,retryTarget:()=>null,discovery:discoveryRuleInput(ctx,ctx.now)}));
  }
  const [status,context]=await Promise.all([computeStatus({...ctx,readOnly:true},strategy),readModelContext(ctx)]);
  const tasks=snapshotTasks(ctx,attentionTasks(ctx).map(t=>taskRecordStatus(ctx,t)),{includeRunSteps:true});
  const executors=buildExecutors(status,strategy,tasks,ctx.now);
  const accounts=buildAccounts(status,strategy,ctx);
  return mergeAttention(ctx, deriveItems({now:ctx.now,tasks,executors,accounts,planner:buildPlanner(status),setup:buildSetup(context.setup),update:null,retryTarget:t=>retryTargetFor(t,strategy,executors),discovery:discoveryRuleInput(ctx,ctx.now)}));
}
/** Workflow-run items. Dismissing one only hides it, even when it names a
 *  task: the run still waits on that task. A review gate is refused outright. */
const WORKFLOW_ITEM = /^(run_review|budget_[a-z_]+|orchestrator_failed|step_failed|unresolved_wake|publish_hold):/;

export async function dismiss(ctx: Ctx, id: string) {
  let pending: ReturnType<typeof dismissTasks> | undefined;
  const result = dismissItem(ctx,id,await raisedItems(ctx),item=>{if(item.taskId&&!WORKFLOW_ITEM.test(item.id)){assertDismissable(ctx,item.taskId);pending=dismissTasks(ctx,[item.taskId]);}});
  await pending;
  return result;
}
export async function snooze(ctx: Ctx, id: string, duration: "1h" | "4h" | "1d") {
  return snoozeItem(ctx,id,duration,await raisedItems(ctx));
}
