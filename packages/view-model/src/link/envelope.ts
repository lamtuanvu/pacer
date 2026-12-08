import type { TaskQuestion, TaskDiagnosticRecheck, TaskStopPending } from "../wire/task";
import type { PauseState } from "../wire/pause";
import { sliceText } from "../util";
import type { NotificationData } from "./notification";
/** Durable outbox events and compatibility snapshot data. */
export const PLUGIN_KEY = "lamtuanvu.pacer";
export const LIMITS = { providers: 32, tasks: 20, alerts: 10, goal: 200, title: 120, body: 1000, id: 128, heartbeatS: 30 } as const;
export type Level = "info" | "warn" | "error";
export interface ProviderLine { eligibility?: import("@pacer/protocol-schema/shared/evidence-types").EligibilityDecision; id: string; agent?: string; account?: string; unavailableReason?: string; verdict: string; usedPct: number | null; pacePct: number | null; resetsAt: number | null; window: string | null; stale: boolean; /** The row's one usage record; TUI presentation quotes usageView over it when present. */ usageState?: import("@pacer/protocol-schema/shared/usage-types").UsageState; brokenReason?: string; blockedReason?: string; blockedUntil?: number | null }
export interface BudgetData { generatedAt: number; strategy: string; planner: string; mode: string; providers: ProviderLine[]; ranked: { id: string; verdict: string }[] }
/** `controller` is deprecated and null for session protocol 1.2 hosts; `active` is the client that most recently typed or focused. */
export interface SessionData { host:"builtin"|"orca"|"none"; live:boolean; controller:string|null; active?:string|null; viewers:number }
export type AcceptanceState = "passed" | "failed" | "none" | "pending" | "running";
export interface TaskData { /** Set on a workflow run step kept in the snapshot. Ordinary lists omit these rows. */ runStep?: true; question?: TaskQuestion | undefined; interactionMode?: import("../wire/task").InteractionMode; conversation?: import("../wire/task").ConversationState; stopPending?: import("../wire/task").TaskStopPending | undefined; reviewRequest?: { note: string; at: number }; acceptanceState?: AcceptanceState; title?: string; session?:SessionData; progress?: { phase: string; lastOutputAt: number | null; files: number; commits: number; logBytes: number }; terminalPresent?: boolean; resolved?: string; review?: {accepted:boolean;kind:string|null;note:string|null;at:number}; id: string; state: string; goal: string; executor: string | null; backend: string | null; worktree: string | null; /** Account and model the attempt runs on; omitted when unknown (see `taskAccountModel`). */ account?: string | null; model?: string | null; updatedAt: number; dismissed?: boolean; retryOf?: string; retriedBy?: string; brokenExecutor?: string; brokenReason?: string; attemptStartedAt?: number; runnerAlive?: boolean; placement?: {mode:"current"|"new";why:string}; diagnosticCheck?: string; diagnosticRecheck?: import("../wire/task").TaskDiagnosticRecheck | undefined }
export interface ModeData { mode: string; previous: string | null; strategy: string; at: number }
export interface AlertData { key: string; level: Level; title: string; body: string; at: number; error?: string; notification?: NotificationData }
/** Carries no text: other windows only learn that assistant History changed. */
export interface AssistantEventData { turnId: string; conversationId: string; state: "done" | "error" | "cancelled" }
/** A machine on the LAN that a prompt was taken for. name and version are sanitized but unverified (SEC-16). */
export interface DiscoveryFoundData { discoveryId: string; name: string; version: string }
export interface ConfigData { area: string; at: number }
export interface EntityData { kind: "desktop.update" | "planner" | "plugin" | "executor" | "account" | "host" | "repo" | "counts" | "attention" | "activity" | "job" | "notify" | "machine" | "message" | "liveness" | "run" | "decision" | "question" | "control" | "terminal" | "canvas_project" | "canvas_board" | "canvas_comment" | "canvas_attachment" | "canvas_finding"; id: string; value?: unknown; removed?: true }
export type OutboxEvent = { type: "pause"; data: PauseState | {removed:true} } | { type: "entity"; data: EntityData } | { type: "config"; data: ConfigData } | { type: "budget"; data: BudgetData } | { type: "task"; data: TaskData } | { type: "mode"; data: ModeData } | { type: "alert"; data: AlertData } | { type: "assistant"; data: AssistantEventData } | { type: "discovery.found"; data: DiscoveryFoundData };
export interface ConsoleData { version?: string; worktreeId?: string; handle: string | null; paneKey: string | null; pid: number; startedAt: number; heartbeatAt: number; busyUntil?: number }
export interface StrategyData { name:string; active:boolean; summary:string; description:string }
export interface LinkSnapshot { attention?: import("../attention/types").AttentionItem[]; counts?: import("../read-model/types").Counts; serviceInstalled?: boolean; v: 1; seq: number; at: number; budget: BudgetData | null; mode: ModeData | null; tasks: TaskData[]; alerts: AlertData[]; console: ConsoleData | null; consoles?: ConsoleData[]; strategies?: (string | StrategyData)[] }
export type CmdName = "check-setup" | "check-updates" | "update" | "focus" | "attach" | "delegate" | "retry" | "retry-all" | "dismiss" | "block" | "unblock" | "stop" | "use" | "refresh" | "strategy-build" | "notify-level" | "config-set" | "account-remove" | "runner-remove" | "open-terminal";
export interface CmdData { target?:"orca"|"terminal"; cmd: CmdName; key?: string; value?: string; name?: string; command?: "account-add" | "account-add-orca" | "runner-add" | "init"; level?: "off" | "important" | "all"; branch?: string; displayName?: string; paneKey?: string; worktreeId?: string; path?: string; strategy?: string; goal?: string; acceptance?: string; executor?: string; taskId?: string; taskIds?: string[]; for?: string; agent?: string; from?: string; brief?: string }
const isObj = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);
const str = (v: unknown, max: number): string | null => typeof v === "string" ? sliceText(v, max) : null;
const optStr = (v: unknown, max: number): string | null => {
  if (typeof v !== "string" || v.length === 0) return null;
  return sliceText(v, max) || null;
};
const num = (v: unknown): number | null => typeof v === "number" && Number.isFinite(v) ? v : null;
const LEVELS: readonly Level[] = ["info", "warn", "error"];
export function clip(s: string, max: number): string { return s.length <= max ? s : `${sliceText(s, Math.max(0, max - 3))}...`; }
function parseBudget(d: unknown): BudgetData | null {
  if (!isObj(d)) return null;
  const generatedAt = num(d.generatedAt), strategy = str(d.strategy, 128), planner = str(d.planner, 64), mode = str(d.mode, 32);
  if (generatedAt === null || strategy === null || planner === null || mode === null) return null;
  const providers = (Array.isArray(d.providers) ? d.providers : []).slice(0, LIMITS.providers).flatMap((p): ProviderLine[] => {
    if (!isObj(p)) return []; const id = str(p.id, 64), verdict = str(p.verdict, 32); if (id === null || verdict === null) return [];
    return [{ id, ...(optStr(p.agent,64) && optStr(p.account,64) ? {agent:optStr(p.agent,64)!,account:optStr(p.account,64)!} : {}), ...(optStr(p.unavailableReason,500)?{unavailableReason:optStr(p.unavailableReason,500)!}:{}), verdict, usedPct: num(p.usedPct), pacePct: num(p.pacePct), resetsAt: num(p.resetsAt), window: optStr(p.window, 32), stale: p.stale === true, ...(optStr(p.brokenReason,500) ? {brokenReason:optStr(p.brokenReason,500)!} : {}), ...(optStr(p.blockedReason,500) ? {blockedReason:optStr(p.blockedReason,500)!,blockedUntil:num(p.blockedUntil)} : {}) }];
  });
  const ranked = (Array.isArray(d.ranked) ? d.ranked : []).slice(0, LIMITS.providers).flatMap((r) => {
    if (!isObj(r)) return []; const id = str(r.id, 64), verdict = str(r.verdict, 32); return id === null || verdict === null ? [] : [{ id, verdict }];
  });
  return { generatedAt, strategy, planner, mode, providers, ranked };
}
function parseTask(d: unknown): TaskData | null {
  if (!isObj(d)) return null; const id = str(d.id, LIMITS.id), state = str(d.state, 16), updatedAt = num(d.updatedAt);
  if (!id || !state || updatedAt === null) return null;
  return { id, state, updatedAt, ...(optStr(d.title, 60)?.trim() ? {title:optStr(d.title,60)!.trim()} : {}), goal: str(d.goal, LIMITS.goal) ?? "", executor: optStr(d.executor, 64), backend: optStr(d.backend, 32), worktree: optStr(d.worktree, 4096),
    ...(optStr(d.account, 64) ? {account:optStr(d.account,64)!} : {}),
    ...(optStr(d.model, 200) ? {model:optStr(d.model,200)!} : {}),
    ...(["delegated", "conversation"].includes(String(d.interactionMode)) ? {interactionMode: d.interactionMode as TaskData["interactionMode"]} : {}),
    ...(isObj(d.conversation) && ["starting", "working", "waiting", "idle", "ended"].includes(String(d.conversation.activity)) ? {
      conversation: {
        activity: d.conversation.activity as import("../wire/task").ConversationActivity,
        ...(optStr(d.conversation.agentSessionId, 128) ? {agentSessionId: optStr(d.conversation.agentSessionId, 128)!} : {}),
        ...(["user", "agent_exit", "failure"].includes(String(d.conversation.endReason)) ? {endReason: d.conversation.endReason as "user" | "agent_exit" | "failure"} : {}),
      },
    } : {}),
    ...(isObj(d.placement) && ["current","new"].includes(String(d.placement.mode)) && typeof d.placement.why==="string" ? {placement:{mode:d.placement.mode as "current"|"new",why:sliceText(d.placement.why,240)}} : {}),
    ...(isObj(d.stopPending) && Number.isSafeInteger(d.stopPending.attempt) && (d.stopPending.attempt as number) > 0 &&
      num(d.stopPending.requestedAt) !== null && optStr(d.stopPending.providerId, 128) &&
      Number.isSafeInteger(d.stopPending.graceMs) && (d.stopPending.graceMs as number) >= 0 &&
      (d.stopPending.graceMs as number) <= 25_000 ? {stopPending: {
        attempt: d.stopPending.attempt as number, requestedAt: num(d.stopPending.requestedAt)!,
        providerId: optStr(d.stopPending.providerId, 128)!, graceMs: d.stopPending.graceMs as number,
      }} : {}),
    ...(isObj(d.session) && ["builtin","orca","none"].includes(String(d.session.host)) && typeof d.session.live==='boolean' && num(d.session.viewers)!==null
      ? {session:{host:d.session.host as SessionData['host'],live:d.session.live,controller:optStr(d.session.controller,64),...("active" in d.session?{active:optStr(d.session.active,64)}:{}),viewers:Math.max(0,Math.min(99,Math.floor(num(d.session.viewers)!)))}} : {}),
    ...(typeof d.terminalPresent==="boolean"?{terminalPresent:d.terminalPresent}:{}),
    ...(optStr(d.resolved,240)?{resolved:optStr(d.resolved,240)!}:{}),
    ...(isObj(d.reviewRequest) && typeof d.reviewRequest.note === "string" && d.reviewRequest.note.length <= 2000 && num(d.reviewRequest.at) !== null ? { reviewRequest: { note: d.reviewRequest.note, at: num(d.reviewRequest.at)! } } : {}),
    ...(["passed", "failed", "none", "pending", "running"].includes(String(d.acceptanceState)) ? { acceptanceState: d.acceptanceState as AcceptanceState } : {}),
    ...(isObj(d.review)&&typeof d.review.accepted==="boolean"&&num(d.review.at)!==null?{review:{accepted:d.review.accepted,kind:optStr(d.review.kind,64),note:optStr(d.review.note,1000),at:num(d.review.at)!}}:{}),
    ...(d.dismissed === true ? {dismissed:true} : {}),
    ...(optStr(d.retriedBy,128) ? {retriedBy:optStr(d.retriedBy,128)!} : {}),
    ...(optStr(d.retryOf,128) ? {retryOf:optStr(d.retryOf,128)!} : {}),
    ...(optStr(d.brokenExecutor,64) ? {brokenExecutor:optStr(d.brokenExecutor,64)!} : {}),
    ...(optStr(d.brokenReason,500) ? {brokenReason:optStr(d.brokenReason,500)!} : {}),
    ...(num(d.attemptStartedAt) !== null ? {attemptStartedAt:num(d.attemptStartedAt)!} : {}),
    ...(isObj(d.progress) && typeof d.progress.phase === "string" && num(d.progress.files) !== null && num(d.progress.commits) !== null && num(d.progress.logBytes) !== null
      ? { progress: { phase: sliceText(d.progress.phase, 16), lastOutputAt: num(d.progress.lastOutputAt), files: num(d.progress.files)!, commits: num(d.progress.commits)!, logBytes: num(d.progress.logBytes)! } } : {}),
    ...(typeof d.runnerAlive === "boolean" ? {runnerAlive:d.runnerAlive} : {}),
    ...(optStr(d.diagnosticCheck,200) ? {diagnosticCheck:optStr(d.diagnosticCheck,200)!} : {}),
    ...(isObj(d.diagnosticRecheck) && typeof d.diagnosticRecheck.passed === "boolean" && num(d.diagnosticRecheck.at) !== null &&
      "level" in d.diagnosticRecheck && (d.diagnosticRecheck.level === null || ["ok","warn","fail","info"].includes(d.diagnosticRecheck.level as string))
      ? {diagnosticRecheck:{at:num(d.diagnosticRecheck.at)!,passed:d.diagnosticRecheck.passed,level:d.diagnosticRecheck.level as "ok"|"warn"|"fail"|"info"|null,detail:optStr(d.diagnosticRecheck.detail,1000) ?? ""}} : {}),
  };
}
function parseMode(d: unknown): ModeData | null {
  if (!isObj(d)) return null; const mode = str(d.mode, 32), strategy = str(d.strategy, 128), at = num(d.at);
  if (!mode || strategy === null || at === null) return null; return { mode, strategy, at, previous: optStr(d.previous, 32) };
}
function parseAlert(d: unknown): AlertData | null {
  if (!isObj(d)) return null; const error = optStr(d.error, LIMITS.body), level = LEVELS.includes(d.level as Level) ? d.level as Level : error ? "error" : "info";
  const alert: AlertData = { key: optStr(d.key, LIMITS.id) ?? "alert", level, title: clip(optStr(d.title, 4096) ?? "pacer", LIMITS.title), body: clip(str(d.body, 4096) ?? error ?? "", LIMITS.body), at: num(d.at) ?? 0 };
  if (error) alert.error = error;
  const n=d.notification;
  if(isObj(n)&&["failed","done","broken","quota","strategy","session"].includes(String(n.kind))) alert.notification={kind:n.kind as NotificationData["kind"],...(n.fromPanel===true?{fromPanel:true}:{}),...(n.near===true?{near:true}:{}),...(optStr(n.executor,64)?{executor:optStr(n.executor,64)!}:{}),...(optStr(n.goal,1000)?{goal:optStr(n.goal,1000)!}:{}),...(optStr(n.nextExecutor,64)?{nextExecutor:optStr(n.nextExecutor,64)!}:{}),...(optStr(n.strategy,128)?{strategy:optStr(n.strategy,128)!}:{}),...(num(n.resetsAt)!==null?{resetsAt:num(n.resetsAt)!}:{})};
  return alert;
}
function parseConsole(d: unknown): ConsoleData | null {
  if (!isObj(d)) return null; const pid = num(d.pid), startedAt = num(d.startedAt), heartbeatAt = num(d.heartbeatAt);
  if (pid === null || startedAt === null || heartbeatAt === null) return null; return { ...(optStr(d.version, 64) ? { version: optStr(d.version, 64)! } : {}), ...(optStr(d.worktreeId, 1024) ? { worktreeId: optStr(d.worktreeId, 1024)! } : {}), pid, startedAt, heartbeatAt, ...(num(d.busyUntil)!==null?{busyUntil:num(d.busyUntil)!}:{}), handle: optStr(d.handle, 1024), paneKey: optStr(d.paneKey, 2048) };
}
export function parseOutboxEvent(raw: unknown): OutboxEvent | null {
  if (!isObj(raw) || (raw.v !== undefined && raw.v !== 1)) return null;
  switch (raw.type) {
    case "entity": {
      const d=raw.data;
      if(!isObj(d) || !["desktop.update","plugin","planner","executor","account","host","repo","counts","attention","activity","job","notify","machine","message","liveness","run","decision","question","control","terminal","canvas_project","canvas_board","canvas_comment","canvas_attachment","canvas_finding"].includes(String(d.kind)) || typeof d.id!=="string" || !d.id.length || d.id.length>(d.kind==="notify"?512:128))return null;
      return {type:"entity",data:{kind:d.kind as EntityData["kind"],id:d.id,...(d.removed===true?{removed:true}:{value:d.value})}};
    }
    case "pause": {
      const d=raw.data;
      if(!isObj(d))return null;
      if(d.removed===true)return {type:"pause",data:{removed:true}};
      if(d.until!==null&&num(d.until)===null || d.reason!==null&&typeof d.reason!=="string" || d.by!==null&&typeof d.by!=="string")return null;
      return {type:"pause",data:{until:d.until as number|null,reason:d.reason as string|null,by:d.by as string|null}};
    }
    case "config": {
      const d = raw.data;
      if (!isObj(d) || !optStr(d.area, 128) || num(d.at) === null) return null;
      return {type: "config", data: {area: optStr(d.area, 128)!, at: num(d.at)!}};
    }
    case "budget": { const data = parseBudget(raw.data); return data && { type: "budget", data }; }
    case "task": { const data = parseTask(raw.data); return data && { type: "task", data }; }
    case "mode": { const data = parseMode(raw.data); return data && { type: "mode", data }; }
    case "alert": { const data = parseAlert(raw.data); return data && { type: "alert", data }; }
    case "assistant": {
      const d = raw.data;
      if (!isObj(d) || !optStr(d.turnId, LIMITS.id) || !optStr(d.conversationId, LIMITS.id) || !["done", "error", "cancelled"].includes(String(d.state))) return null;
      return { type: "assistant", data: { turnId: optStr(d.turnId, LIMITS.id)!, conversationId: optStr(d.conversationId, LIMITS.id)!, state: d.state as AssistantEventData["state"] } };
    }
    case "discovery.found": {
      const d = raw.data;
      if (!isObj(d) || typeof d.discoveryId !== "string" || !/^[a-z2-7]{26}$/.test(d.discoveryId) || typeof d.name !== "string" || typeof d.version !== "string") return null;
      return { type: "discovery.found", data: { discoveryId: d.discoveryId, name: sliceText(d.name, 64), version: sliceText(d.version, 32) } };
    }
    default: return null;
  }
}
export function emptySnapshot(): LinkSnapshot { return { v: 1, seq: 0, at: 0, budget: null, mode: null, tasks: [], alerts: [], console: null, consoles: [], strategies: [] }; }
export function parseSnapshot(raw: unknown): LinkSnapshot | null {
  if (!isObj(raw) || raw.v !== 1) return null; const seq = num(raw.seq), at = num(raw.at); if (seq === null || !Number.isSafeInteger(seq) || seq < 0 || at === null) return null;
  const list = <T>(v: unknown, f: (x: unknown) => T | null, max: number): T[] => (Array.isArray(v) ? v : []).map(f).filter((x): x is T => x !== null).slice(0, max);
  return { v: 1, seq, at, ...(typeof raw.serviceInstalled === "boolean" ? {serviceInstalled: raw.serviceInstalled} : {}), budget: raw.budget == null ? null : parseBudget(raw.budget), mode: raw.mode == null ? null : parseMode(raw.mode), tasks: list(raw.tasks, parseTask, LIMITS.tasks), alerts: list(raw.alerts, parseAlert, LIMITS.alerts), console: raw.console == null ? null : parseConsole(raw.console), consoles: list(raw.consoles, parseConsole, 32), strategies: list<string | StrategyData>(raw.strategies, v => typeof v === "string" ? optStr(v,128) : isObj(v) && optStr(v.name,128) ? {name:optStr(v.name,128)!,active:v.active===true,summary:str(v.summary,1000)??"",description:str(v.description,1000)??""} : null, 32) };
}
/** Pure. `at` is the caller's clock (unix seconds). */
export function reduce(s: LinkSnapshot, e: OutboxEvent, at: number): LinkSnapshot {
  const next: LinkSnapshot = { ...s, seq: s.seq + 1, at };
  switch (e.type) {
    case "entity": break;
    case "assistant": break; // Refresh signal only.
    case "discovery.found": break; // Event only; no snapshot content changes.
    case "config": break; // Refresh signal only; no snapshot content changes.
    case "budget": next.budget = e.data; break;
    case "mode": next.mode = e.data; break;
    case "task": next.tasks = [e.data, ...s.tasks.filter(t => t.id !== e.data.id)].sort((a,b) => b.updatedAt-a.updatedAt).slice(0,LIMITS.tasks); break;
    case "alert": next.alerts = [e.data, ...s.alerts.filter(a => a.key !== e.data.key)].sort((a,b) => b.at-a.at).slice(0,LIMITS.alerts); break;
  } return next;
}
export function contentKey(s: LinkSnapshot): string { return JSON.stringify({ serviceInstalled:s.serviceInstalled, budget:s.budget ? {...s.budget, generatedAt: undefined} : null, mode:s.mode, tasks:s.tasks, alerts:s.alerts, console:s.console, consoles:s.consoles, strategies:s.strategies }); }
export function liveConsole(s: LinkSnapshot, nowS: number): ConsoleData | null { const c=s.console; return c && c.handle && nowS-c.heartbeatAt<=LIMITS.heartbeatS ? c : null; }
export function summaryLine(b: BudgetData | null): string {
  if(!b) return "pacer: no budget data yet"; const p=b.providers.find(x=>x.id===b.planner), pct=p?.usedPct==null?"?":`${Math.round(p.usedPct)}%`;
  return clip(`pacer ${b.mode} | ${b.planner} ${pct} ${p?.verdict??"UNKNOWN"} | next: ${b.ranked[0]?.id??"none"}`,LIMITS.title);
}

/** Old-service event parser entry point used by the app fallback. */
export const parseEnvelope = parseOutboxEvent;
