import { activeAgentSessions, agentSessionsRevision } from "../../session/agents-state";
import { arch, platform } from "node:os";
import { execFileSync } from "node:child_process";
import { policySummary } from "../../plugins/policy";
import { desktopUpdateStatuses } from "../../update/desktop/service";
import { readProjectStrategies, type ProjectStrategyFile } from "../../config/project-strategies";
import { resolveProjectSelection } from "../../engine/project-routing";
import { validateExecution } from "../../config/execution";
import { resolveRunner } from "../../config/runner-id";
import { machineGuardState } from "../../engine/machine";
import { cachedPath, schedulePathRefresh, waitingIO } from "../../core/path-probe";
import { redactEndpointError } from "../../endpoints/state";
import { readPause } from "../../core/pause";
import { deliveryPresenters } from "../../clients/registry";
import { applyStore } from "../../attention/store";
import { deriveCanvasAttention } from "../../canvas/attention";
import { deriveTaskItems } from "../../core/task-attention";
import {
  deriveWorkflowAttention,
  openBlockingPersonQuestionAskerIds,
  suppressOrdinaryQuestionItems,
} from "../../workflow/attention";
import { discoveryRuleInput } from "../../discovery/prompts";
import { executorsFor } from "../../engine/rank";
import { listTasksWhere } from "../../tasks/store";
import { isEngineOwnedKind } from "../../tasks/engine-owned";
import type { ExecutorRow } from "./types";
import pkg from "../../../package.json";
import type { Ctx } from "../../types";
import type { Status } from "../../engine/status";
import type { Strategy } from "../../config/strategy";
import type { HostCfg } from "../../config/hosts";
import type { SetupChecklist } from "../../setup/checklist";
import { checkSetup as check, withStatus } from "../../setup/check";
import { listRepos, labelsFor } from "../../core/repos";
import { PROTOCOL_VERSION } from "../protocol";
import { buildExecutors, buildAccounts, buildPlanner } from "./capacity";
import { buildCounts, buildToday, buildHosts, buildSetup } from "./summary";
import { composeSnapshotRuns } from "./runs";
import type { ApiTask, ReadModelFields, ServiceNotifiers } from "./types";
export type * from "./types";
export { composeSnapshotRuns } from "./runs";
const machineOS = (() => {
 if (platform() !== "darwin") return platform();
 try { return `macOS ${execFileSync("/usr/bin/sw_vers", ["-productVersion"], { encoding: "utf8", timeout: 1000 }).trim()}`; }
 catch { return "macOS (version unavailable)"; }
})();
const startedAt=Math.floor(Date.now()/1000-process.uptime());
const cache=new Map<string,{at:number;promise:Promise<{setup:SetupChecklist;accounts:{name:string;signedIn:boolean|null}[]}>}>();
export async function readModelContext(ctx:Ctx) {
 const hit=cache.get(ctx.pacerHome);if(hit&&ctx.now>=hit.at&&ctx.now-hit.at<5)return hit.promise;
 // account.list spawns `orca account list`; the snapshot reads sign-in state from stored auth marks instead.
 const promise=check({...ctx,readOnly:true},{snapshotProbe:false,deferStatus:true}).then(setup=>({setup,accounts:[] as {name:string;signedIn:boolean|null}[]}));
 cache.set(ctx.pacerHome,{at:ctx.now,promise});
 try{return await promise;}catch(e){cache.delete(ctx.pacerHome);throw e;}
}
export function buildReadModel(ctx:Ctx,input:{status:Status;strategy:Strategy;tasks:ApiTask[];listedTasks?:ApiTask[];setup:SetupChecklist;hosts:HostCfg[];signedIn?:{name:string;signedIn:boolean|null}[];prune?:true|ReadonlySet<string>}):ReadModelFields {
 const policy=policySummary(ctx);
 // `tasks` keeps run step tasks (marked runStep) so Needs you and the run view
 // stay honest. `listedTasks` is the ordinary list behind counts, today and
 // repo rows. Machine and host capacity are counted from running records.
 const capacityTasks = input.tasks.filter(t => !isEngineOwnedKind(t.kind));
 const listed = (input.listedTasks ?? capacityTasks).filter(t => !isEngineOwnedKind(t.kind));
 // Slot use and host running counts come from every running record, not the
 // capped presentation list. A page of newer queued steps must not zero them.
 const runningRecords = listTasksWhere(ctx, { states: ["running"] }).filter(t => t.kind !== "workflow-root");
 // A record's host is the run's host, else the host of the runner it runs on.
 const hostOf = (t: { run?: { host?: string }; executor?: string | null }) => t.run?.host ?? (t.executor ? resolveRunner(input.strategy, t.executor)?.host ?? null : null);
 const slotTasks = [
  ...capacityTasks.filter(t => t.state !== "running"),
  ...runningRecords.map(t => ({ state: "running" as const, executor: t.executor ?? t.requestedExecutor ?? null, host: hostOf(t), updatedAt: t.createdAt })),
 ];
 const {status,strategy}=input,executors=buildExecutors(status,strategy,slotTasks,ctx.now,ctx),accounts=buildAccounts(status,strategy,ctx).map(a=>({...a,signedIn:a.signedIn===false?false:input.signedIn?.find(row=>row.name===a.name)?.signedIn??a.signedIn})),planner=buildPlanner(status),hosts=buildHosts(input.hosts,executors,capacityTasks,ctx).map(host => ({ ...host, running: runningRecords.filter(t => !isEngineOwnedKind(t.kind) && hostOf(t) === host.alias).length })),setup=buildSetup(withStatus(input.setup,status,ctx,capacityTasks.some(t=>!!t.review)),policy);
 let policies: ProjectStrategyFile | undefined, policyError: string | undefined;
 try { policies = readProjectStrategies(ctx); } catch (error) { policyError = error instanceof Error ? error.message : String(error); }
 // Engine-owned tasks stay out of ordinary attention (D2.12).
 const attentionTasks = capacityTasks.map(task => ({ ...task, title: task.fullTitle ?? task.title }));
 const ordinary = suppressOrdinaryQuestionItems(
  deriveTaskItems({now:ctx.now,tasks:attentionTasks,executors,accounts,planner,hosts,setup,update:null,retryTarget:t=>policyError ? null : retryTargetFor(t,strategy,executors,policies),discovery:discoveryRuleInput(ctx,ctx.now)}),
  openBlockingPersonQuestionAskerIds(ctx),
 );
 const attention=applyStore(ctx,[
  ...ordinary,
  ...deriveWorkflowAttention(ctx),
  ...deriveCanvasAttention(ctx),
 ], input.prune);
 const paused=readPause(ctx),secrets=Object.entries(ctx.env).filter(([key])=>/key|token|secret|password/i.test(key)).map(([,value])=>value??"").filter(Boolean);
 const safe=(text:string|null)=>text===null?null:redactEndpointError(text,secrets).replace(/[A-Z0-9._%+-]+@[A-Z0-9.-]+\.[A-Z]{2,}/gi,"[redacted]");
 const pause=paused?{...paused,reason:safe(paused.reason),by:safe(paused.by)}:null;
 const recent=listed.filter(t=>["queued","running"].includes(t.state)||(!t.dismissed&&t.updatedAt>=ctx.now-86400));
 const repos=[...listRepos(ctx,recent.map(t=>t.repo))],known=new Set(repos.map(r=>r.key));
 for(const t of recent)if(!known.has(t.repo.key)){repos.push(t.repo);known.add(t.repo.key);}
 const labels=labelsFor(repos);
 const notifiers=serviceNotifiers(ctx);
 const exec = validateExecution(strategy.execution);
  // Orchestrate tasks are hidden from lists but still occupy local capacity.
  // workflow-root is hidden and does NOT occupy capacity (not an executor process).
  // Run steps do. The count is the running records themselves, not the 200-row window.
  const localRunningRecord = (t: { state: string; executor?: string | null; run?: { host?: string } }) =>
   t.state === "running" && !(t.run?.host ?? (t.executor ? resolveRunner(strategy, t.executor)?.host : null));
  const usedLocal = runningRecords.filter(localRunningRecord).length + activeAgentSessions(ctx).length;
 const machine = {agentSessionsRevision:agentSessionsRevision(ctx),os: machineOS, arch: arch(), used: usedLocal, ...machineCap(exec.localMaxTasks ?? null), ...machineGuardState(exec)};
 return {policy,desktopUpdates:desktopUpdateStatuses(ctx),machine,pause,attention,service:{...(policyError ? {projectStrategyError: policyError} : {}),version:pkg.version,protocol:PROTOCOL_VERSION,pid:process.pid,startedAt,notifiers,notifier:notifiers.os,...waitingField()},planner,executors,accounts,hosts,repos:repos.map(r=>{schedulePathRefresh(r.path);return {...r,label:labels.get(r.key)!,...(cachedPath(r.path).unreachable?{unreachable:true as const}:{})};}),setup,counts:buildCounts(listed,executors,setup,hosts,attention),today:buildToday(ctx,listed),runs:composeSnapshotRuns(ctx)};
}

export function serviceNotifiers(ctx: Ctx): ServiceNotifiers {
 const notifiers: ServiceNotifiers = { os: null, terminal: null, browser: null };
 for (const presenter of deliveryPresenters(ctx)) {
  notifiers[presenter.medium] = { client_id: presenter.client_id, kind: presenter.kind };
 }
 return notifiers;
}

/** A repo-path call stuck for ten seconds or more, e.g. behind a macOS removable-volume prompt. */
/** The machine row's cap fields. max stays numeric for 3.0 clients; without a cap it is MAX_SAFE_INTEGER. */
export function machineCap(hardCap:number|null){return {max:hardCap ?? Number.MAX_SAFE_INTEGER,hardCap,unlimited:hardCap===null};}
function waitingField(){const waiting=waitingIO();return waiting?{waiting}:{};}

export function retryTargetFor(task:ApiTask,strategy:Strategy,executors:ExecutorRow[],policies?:ProjectStrategyFile):string|null {
 if (task.repo.identityUnverified && policies && Object.values(policies.projects).some(p=>p.executors!==null)) return null;
 const selection=policies ? resolveProjectSelection(strategy,task.repo.key,policies.projects) : undefined;
 return (selection?.executors ?? executorsFor(task.kind,strategy)).find(id=>id!==task.executor && executors.some(e=>e.id===id && e.enabled && e.rank!=="planner" && e.state==="ready" && e.slots.used<e.slots.max))??null;
}
