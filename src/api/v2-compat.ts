/** The overlap adapter. Conversions are pure and never mutate the v3 model. */
import { sortItems } from "../attention/rules";
import { legacySetup, legacyCheck } from "../setup/v2";
import type { LinkSnapshot, BudgetData } from '../link/envelope';
import { isDiscoveryItemId, isWorkflowAttentionId, isWorkflowAttentionItem } from '../link/outbox-index';
import type { SnapshotV2, SnapshotV3 } from './read-model/types';
import { callOp, opJsonSchemas, LEGACY_TASK_LIST, type OpDeps } from './ops';
import { CoreError } from '../core/errors';
import type { Ctx } from '../types';
import { helloBody, type ApiEventV2, type ApiEventV3 } from './protocol';

// The current 2.x service is 2.8.0; PREVIOUS names the promised 2.7 overlap baseline.
export const V2_PROTOCOL = '2.8.0';
export const V2_EVENT_TYPES = ['budget','task','mode','alert','config','pause','reset','executor','account','host','repo','counts','attention','activity','job','notify'];
export const V2_STATE = Symbol('v2 snapshot state');
export const V2_EVENT = Symbol('v2 event');
export type CompatSnapshot = SnapshotV3 & { [V2_STATE]?: Pick<LinkSnapshot,'budget'|'alerts'|'console'|'consoles'|'serviceInstalled'> };
export type CompatEvent = ApiEventV3 & { [V2_EVENT]?: ApiEventV2 | null };

/** Operations added after 2.8.0. 2.x is frozen, so they exist only in v3. */
export const V3_ONLY_OPS = new Set(['service.handover','work.pause','work.resume','service.work','snapshot.get','client.control.enroll','client.control.targets','client.control.request','client.control.result','client.control.claim','client.control.complete','api.list','api.describe','runner.settings.get','runner.settings.save','runner.models.get','runner.models.set','runner.models.set_many','desktop.capture.register','desktop.capture.targets','desktop.capture.request','desktop.capture.claim','desktop.capture.complete','desktop.capture.result','desktop.update.adopt','desktop.update.adoptCancel','desktop.update.status','desktop.update.check','desktop.update.download','desktop.update.restart','desktop.update.cancel','desktop.update.configure','task.takeover','task.hand_back','service.install','onboarding.skip','onboarding.try','doctor.run','project.strategy.list','project.strategy.get','project.strategy.set','project.strategy.remove','task.prune','task.restore','apps.list','apps.add','apps.open','apps.update','apps.remove','plugin.list','plugin.enable','plugin.disable','plugin.remove','plugin.doctor','plugin.ui.list','plugin.ui.render','plugin.ui.action','plugin.ui.visibility','plugin.settings.get','plugin.settings.set','files.search','issue.import','issue.search','executor.models.available']);

for (const op of ["desktop.reconcile.status", "desktop.reconcile.request", "desktop.reconcile.cancel"]) V3_ONLY_OPS.add(op);

for (const op of ['dispatch.config.get','dispatch.tierTargets.get','dispatch.tierTargets.set','dispatch.preview','dispatch.explain','dispatch.submit','dispatch.child','dispatch.tree','dispatch.list','dispatch.events','dispatch.wait','dispatch.review','dispatch.retry','dispatch.answer','dispatch.stop','dispatch.dependencies','dispatch.dependencies.waive','dispatch.models','dispatch.refresh','dispatch.analytics','dispatch.enforcement','dispatch.enforcement.probe','dispatch.enforcement.denied','dispatch.enforcement.consent','dispatch.learning.reset']) V3_ONLY_OPS.add(op);

export function v2Hello() {
 const {previous:_,coreBuild: _coreBuild,...hello}=helloBody();
 return {...hello,protocol:V2_PROTOCOL,ops:hello.ops.filter(op=>!V3_ONLY_OPS.has(op)),events:[...V2_EVENT_TYPES]};
}

for (const op of ["setup.health", "setup.skip"]) V3_ONLY_OPS.add(op);
for (const op of ["account.usage.check", "limits.refresh", "session.draft.create", "session.prepare", "session.create", "session.context", "session.end", "session.resume", "session.attachment.prepare", "session.file.read"]) V3_ONLY_OPS.add(op);
for (const op of ["notifications.test", "notifications.ack", "notifications.request", "notifications.health"]) V3_ONLY_OPS.add(op);
for (const op of ["insights.summary"]) V3_ONLY_OPS.add(op);
for (const op of ["machine.get", "machine.set", "machine.rotate"]) V3_ONLY_OPS.add(op);
for (const op of ["discovery.list", "discovery.set", "discovery.respond", "discovery.network.get", "discovery.network.set"]) V3_ONLY_OPS.add(op);
for (const op of ["terminal.list", "terminal.create", "terminal.rename", "terminal.close"]) V3_ONLY_OPS.add(op);
for (const op of ["assistant.status", "assistant.ask", "assistant.cancel", "assistant.summarise", "assistant.conversations", "assistant.conversation", "assistant.turn", "assistant.delete", "assistant.fork", "assistant.settings.get", "assistant.settings.set", "assistant.candidates", "assistant.card.record", "assistant.card.refresh", "assistant.tool", "assistant.selftest"]) V3_ONLY_OPS.add(op);
for (const op of ["msg.send", "msg.inbox", "msg.wait", "msg.log", "msg.read", "msg.confirm", "msg.close", "msg.policy", "tree.status", "liveness.status"]) V3_ONLY_OPS.add(op);
for (const op of ["project.messaging.get", "project.messaging.set", "project.messaging.remove"]) V3_ONLY_OPS.add(op);
for (const op of ["workflow.validate", "workflow.add", "workflow.list", "run.start", "run.get", "run.list", "run.answer", "run.stop", "step.result", "step.artifact", "step.skip", "step.retry", "run.set_auto", "run.set_budget", "run.set_priority", "run.pause", "run.resume", "run.seen", "run.set_planner", "run.retry_orchestrator", "run.decide", "run.choose", "run.submit_graph", "run.sync_base", "run.publish", "run.cleanup", "question.ask", "question.answer", "question.escalate", "question.get", "question.list", "question.convert_prompt"]) V3_ONLY_OPS.add(op);
for (const op of ["canvas.project.list", "canvas.project.open", "canvas.project.create", "canvas.project.get", "canvas.project.close", "canvas.project.export", "canvas.board.list", "canvas.board.get", "canvas.board.set", "canvas.board.add", "canvas.board.remove", "canvas.board.revisions", "canvas.board.restore", "canvas.project.set", "canvas.attach", "canvas.detach", "canvas.comment.list", "canvas.comment.add", "canvas.comment.reply", "canvas.comment.setState", "canvas.comment.send", "canvas.comment.wait", "canvas.board.report", "canvas.board.screenshot", "canvas.url.report", "canvas.finding.list", "canvas.check.run", "canvas.kind.list", "canvas.kind.enable", "canvas.kind.disable", "canvas.kind.start", "canvas.kind.build"]) V3_ONLY_OPS.add(op);
for (const op of ["plugin.tool.list", "plugin.tool.call", "plugin.command.run", "plugin.tool.allow"]) V3_ONLY_OPS.add(op);
// v2 is frozen: the UNMETERED verdict is a protocol 3 addition, so 2.x rows keep OK.
const v2Verdict = (verdict: string) => verdict === 'UNMETERED' ? 'OK' : verdict;

function budget(s: SnapshotV3): BudgetData | null {
 if(!s.planner)return null;
 return {generatedAt:s.at,strategy:s.strategies.flatMap(x=>typeof x!=='string'&&x.active?[x.name]:[])[0]??'default',planner:s.planner.runner,mode:s.planner.mode,
 providers:s.executors.map(e=>{const a=s.accounts.find(a=>a.name===e.account);return {...(e.eligibility?{eligibility:e.eligibility}:{}),id:e.id,agent:e.agent,account:e.account,verdict:v2Verdict(a?.verdict??'UNKNOWN'),usedPct:e.usedPct,pacePct:e.pacePct,resetsAt:a?.resetsAt??null,window:a?.window??null,stale:e.rank==='planner'?s.planner!.stale:false,...(e.state==='blocked'?{blockedReason:e.reason??e.sub}:{}),...(e.state==='down'?{brokenReason:e.reason??e.sub}:{})};}),
 ranked:s.executors.filter(e=>e.rank!=='planner'&&e.enabled&&e.eligibility?.state!=='ineligible'&&['ready','busy'].includes(e.state)).sort((a,b)=>Number(a.rank)-Number(b.rank)).map(e=>({id:e.id,verdict:v2Verdict(s.accounts.find(a=>a.name===e.account)?.verdict??'UNKNOWN')}))};
}
/** Strip promptWait from snapshot tasks; additive fields (fullTitle/derived/work) stay on the frozen v2 snapshot surface. */
function stripPromptWait<T extends object>(task: T): Omit<T, "promptWait"> {
 const { promptWait: _pw, ...rest } = task as T & { promptWait?: unknown };
 return rest;
}

export function toV2Snapshot(s: CompatSnapshot): SnapshotV2 {
 const legacy=s[V2_STATE],setup=legacySetup(s.setup);
 const {desktopUpdates: _desktopUpdates, runs: _runs, ...compatible}=s;
 const tasks=Array.isArray(compatible.tasks)?compatible.tasks.map(t =>
  t && typeof t === "object" ? stripPromptWait(t) : t
 ):compatible.tasks;
 const withVerdicts={...compatible,...(tasks!==undefined?{tasks}:{}),accounts:compatible.accounts.map(a=>({...a,verdict:v2Verdict(a.verdict)}))};
 const attention=sortItems(s.attention.flatMap(a=>{
  if(a.id==="setup:connect"||isDiscoveryItemId(a.id)||isWorkflowAttentionItem(a))return [];
  const id=a.id==="setup:planner"?"setup:strategy":a.id;
  const item=setup.items.find(i=>`setup:${i.id}`===id);
  const compatibleAction = (action: typeof a.actions[number]) => action.op === "dispatch.retry" || action.op === "dispatch.answer"
   ? {...action,op:"ui.open",params:{view:"task",id:action.params.id,...(action.op === "dispatch.answer" ? {tab:"answer"} : {})}} : action;
  a = {...a,actions:a.actions.map(compatibleAction)};
  if(!item)return [a]; // Plugin reload notices are independent of the checklist.
  if(item.status==="done")return [];
  return [{...a,id,title:item.title,actions:a.actions.map(action=>action.op==="ui.open"?{...action,params:{...action.params,section:item.id}}:action)}];
 }));
 const counts={...s.counts,attention:attention.length,problems:attention.filter(a=>a.severity!=="decide").length,setupOpen:setup.open};
 // 2.x clients read machine.max as a number. Without a fixed local cap, the effective
 // ceiling is the sum of the local executors' own limits.
 const machine=s.machine?.unlimited?{...s.machine,max:Math.max(1,s.executors.filter(e=>e.rank!=='planner'&&e.host===null&&e.enabled).reduce((n,e)=>n+e.slots.max,0))}:s.machine;
 return {...withVerdicts,machine,setup,attention,counts,seq:s.seq>=V3_CURSOR_BASE?s.seq-V3_CURSOR_BASE:s.seq,v:1,budget:legacy?legacy.budget:budget(s),alerts:legacy?legacy.alerts:s.attention.filter(a=>!isDiscoveryItemId(a.id)&&!isWorkflowAttentionItem(a)).map(a=>({key:a.id,level:a.severity==='blocked'?'error' as const:a.severity==='problem'?'warn' as const:'info' as const,title:a.title,body:a.detail,at:a.raisedAt})),
 console:legacy?.console??null,consoles:legacy?.consoles??[],serviceInstalled:legacy?.serviceInstalled??s.setup.items.some(i=>i.id==='service'&&i.status==='done'),service:{...s.service,protocol:V2_PROTOCOL}};
}
/**
 * LAN discovery is v3-only: its event, its config area, its attention items and their notifications never reach v2 clients.
 * Workflow attention (budget / orchestrator_failed) is likewise v3-only — its actions call run.* ops.
 * v2 counts events leave the open discovery items out (see eventsSince).
 */
export function v3OnlyEvent(e: {type: string; data: unknown}): boolean {
 const d=e.data as {area?:unknown;id?:unknown;key?:unknown;kind?:unknown}|null;
 return e.type==='control'||e.type==='discovery.found'||e.type==='terminal'||e.type==='canvas_project'||e.type==='canvas_board'||e.type==='canvas_comment'||e.type==='canvas_attachment'||e.type==='canvas_finding'||e.type==='config'&&d?.area==='discovery'
  ||e.type==='attention'&&(isDiscoveryItemId(d?.id)||isWorkflowAttentionId(d?.id)||d?.kind==='orchestrator_failed')
  ||e.type==='notify'&&(isDiscoveryItemId(d?.key)||isWorkflowAttentionId(d?.key));
}
export { isDiscoveryItemId, isWorkflowAttentionId, isWorkflowAttentionItem };
/** promptWait is v3-only; strip it from task event payloads on the frozen 2.x surface. */
function stripPromptWaitFromEvent(e: ApiEventV2 | null): ApiEventV2 | null {
 if (!e || e.type !== 'task' || !e.data || typeof e.data !== 'object' || Array.isArray(e.data)) return e;
 const { promptWait: _pw, ...data } = e.data as Record<string, unknown>;
 return { ...e, data };
}
export function toV2Event(e: CompatEvent): ApiEventV2 | null {
 if(e.type==='desktop.update')return null;
 if(V2_EVENT in e)return stripPromptWaitFromEvent(e[V2_EVENT]??null);
 // Messaging (msg.*) is v3-only, so v2 clients get no message events either.
 // Workflow runs, decisions and structured questions are v3-only.
 if(e.type==='planner'||e.type==='assistant'||e.type==='machine'||e.type==='message'||e.type==='run'||e.type==='decision'||e.type==='question'||e.type==='discovery.found'||e.type==='control'||e.type==='terminal'||e.type==='canvas_project'||e.type==='canvas_board'||e.type==='canvas_comment'||e.type==='canvas_attachment'||e.type==='canvas_finding')return null;
 // The machine and discovery operations are v3-only, so v2 clients have no area to refetch.
 if(e.type==='config'&&['machine','discovery'].includes(String((e.data as {area?:unknown}|null)?.area)))return null;
 return stripPromptWaitFromEvent({...e,type:e.type,seq:e.seq>=V3_CURSOR_BASE?e.seq-V3_CURSOR_BASE:e.seq});
}
// A disjoint safe-integer cursor namespace makes persisted 2.x cursors detectable,
// including empty outboxes and upgrades with no retention gap.
export const V3_CURSOR_BASE = 3_000_000_000_000;

export function v2Params(name:string,params:unknown):unknown {
 if(name==='task.delegate'&&params&&typeof params==='object'&&!Array.isArray(params)){
  const {dispatch:_,difficulty:_difficulty,model:_model,...legacy}=params as Record<string,unknown>;return legacy;
 }
 if(name==='client.register'&&params&&typeof params==='object'&&!Array.isArray(params)){
  const {capture:_,notification_permission:__,notification_alerts:___,...legacy}=params as Record<string,unknown>;
  return legacy;
 }
 if(name==='client.heartbeat'&&params&&typeof params==='object'&&!Array.isArray(params)){
  const {notifier:_,notification_permission:__,notification_alerts:___,...legacy}=params as Record<string,unknown>;
  return legacy;
 }
 // `q` is a protocol 3 addition; the frozen 2.x surface stays as documented
 // (additionalProperties: false) and rejects it like any unrecognized key.
 if(name==='task.list'&&params&&typeof params==='object'&&!Array.isArray(params)&&('q' in params||'include_run_steps' in params))
  throw new CoreError('invalid_input',`params: Unrecognized key: "${'q' in params ? 'q' : 'include_run_steps'}"`);
 if(name==='runner.add' && params && typeof params==='object' && 'agent' in params && params.agent==='grok'){
  if('interactive' in params && params.interactive==='runner-add'){
   // This extra field was ignored by the interactive form. Removing it also
   // prevents a malformed interactive request from matching the v3 direct form.
   const {agent:_,...interactive}=params;
   return interactive;
  }
  throw new CoreError('invalid_input','agent: "grok" requires protocol 3');
 }
 // `update_channel` is a protocol 3 addition; the frozen 2.x config.set keys stay as documented.
 if(name==='config.set'&&params&&typeof params==='object'&&!Array.isArray(params)&&(params as {key?:unknown}).key==='update_channel')
  throw new CoreError('invalid_input','key: "update_channel" requires protocol 3');
 // The planner tier fallback is a protocol 3 addition (setting and route difficulty).
 if(name==='config.set'&&params&&typeof params==='object'&&!Array.isArray(params)&&(params as {key?:unknown}).key==='pacing.planner_tier_fallback')
  throw new CoreError('invalid_input','key: "pacing.planner_tier_fallback" requires protocol 3');
 if(name==='routing.route'&&params&&typeof params==='object'&&!Array.isArray(params)&&'difficulty' in params)
  throw new CoreError('invalid_input','params: Unrecognized key: "difficulty"');
 if(name!=='task.review'||!params||typeof params!=='object'||Array.isArray(params))return params;
 const p=params as Record<string,unknown>;
 if(p.accepted!==undefined&&typeof p.accepted!=='boolean')throw new CoreError('invalid_input','accepted: expected boolean');
 const {accepted,...rest}=p;
 return {...rest,...(p.verdict===undefined&&typeof accepted==='boolean'?{verdict:accepted?'accept':'reject'}:{})};
}
export function toV2OpResult(name:string,result:any):unknown {
 if(name==='client.register'&&result&&typeof result==='object'){
  const {capture_worker:_,...rest}=result;
  return rest;
 }
 if(name==='setup.check')return legacyCheck(result);
 if(name==='version.get')return {...result,protocol:V2_PROTOCOL};
 if(name==='task.diff')return {...result,diff:result.patch};
 // `fullTitle` and `derived` are 3.x additions; 2.x responses stay byte-identical.
 // promptWait is v3-only (M-g); 2.x task JSON stays frozen without it.
 const legacyTask=(task:any)=>{if(!task||typeof task!=='object')return task;const {fullTitle:_,promptWait:_pw,...rest}=task;return rest;};
 if(name==='task.list'){const list=result?.[LEGACY_TASK_LIST]??result;if(Array.isArray(list))return list.map(legacyTask);return list&&Array.isArray(list.tasks)?{...list,tasks:list.tasks.map(legacyTask)}:list;}
 if(name==='task.get'&&result&&typeof result==='object'){const {derived:_,work:__,...rest}=legacyTask(result);return rest;}
 if(name==='task.review'&&result&&typeof result==='object'&&!Array.isArray(result))return 'task' in result?{...result,task:legacyTask(result.task)}:legacyTask(result);
 return result;
}
export async function callV2Op(ctx:Ctx,name:string,params:unknown,deps?:OpDeps):Promise<unknown> {
 if(V3_ONLY_OPS.has(name))throw new CoreError('unknown_op',`unknown operation "${name}"`,`${name} requires protocol 3`);
 if(name==='client.register' && params && typeof params==='object')params=Object.fromEntries(Object.entries(params).filter(([key])=>key!=='capture'));
 return toV2OpResult(name,await callOp(ctx,name,v2Params(name,params),deps));
}

/** Keep the existing v2 document/schema check stable until the documentation task. */
export function v2OpJsonSchemas():ReturnType<typeof opJsonSchemas> {
 const schemas=opJsonSchemas();
 const add=schemas['runner.add'].params as unknown as {anyOf:{properties:{agent?:{enum:string[]}}}[]};
 for(const variant of add.anyOf) {
  const agent=variant.properties.agent;
  if(agent)agent.enum=agent.enum.filter(id=>id!=='grok');
 }
 delete (schemas['task.delegate'].params as {properties:Record<string,unknown>}).properties.difficulty;
 delete (schemas['task.delegate'].params as {properties:Record<string,unknown>}).properties.model;
 delete (schemas['task.delegate'].params as {properties:Record<string,unknown>}).properties.dispatch;
 delete (schemas['client.register'].params as {properties:Record<string,unknown>}).properties.capture;
 for(const op of V3_ONLY_OPS)delete schemas[op];
 schemas['task.list'].description="Recent tasks, newest first. Cursor/filter params return a page; limit alone keeps the legacy array until 3.0.";
 // `q` and `include_run_steps` are protocol 3 additions; 2.x stays on its frozen task.list surface.
 delete (schemas['task.list'].params as {properties:Record<string,unknown>}).properties.q;
 delete (schemas['task.list'].params as {properties:Record<string,unknown>}).properties.include_run_steps;
 const registration=schemas['client.register'].params as {properties:Record<string,unknown>};
 delete registration.properties.capture;
 delete registration.properties.notification_permission;
 delete registration.properties.notification_alerts;
 schemas['client.register'].description="Register a client with an optional notifier lease; heartbeat every 30 seconds.";
 delete (schemas['client.heartbeat'].params as {properties:Record<string,unknown>}).properties.notifier;
 delete (schemas['client.heartbeat'].params as {properties:Record<string,unknown>}).properties.notification_permission;
 delete (schemas['client.heartbeat'].params as {properties:Record<string,unknown>}).properties.notification_alerts;
 schemas['client.heartbeat'].description="Renew a client lease, which lapses after 45 seconds without a heartbeat.";
 // Notification sound is a protocol 3 addition; 2.x keeps its frozen level-only surface.
 schemas['notifications.get'].description="Current notification level.";
 schemas['notifications.set'].description="Set notifications to off, important or all.";
 const notifications=schemas['notifications.set'].params as {properties:Record<string,unknown>;required?:string[];additionalProperties?:boolean};
 delete notifications.properties.sound;
 const {additionalProperties:closed,...openNotifications}=notifications;
 schemas['notifications.set'].params={...openNotifications,required:['level'],additionalProperties:closed} as typeof schemas['notifications.set']['params'];
 // `update_channel` is a protocol 3 addition; 2.x keeps its frozen config.set keys.
 const configKey=(schemas['config.set'].params as unknown as {properties:{key:{enum:string[]}}}).properties.key;
 configKey.enum=configKey.enum.filter(key=>key!=='update_channel'&&key!=='pacing.planner_tier_fallback');
 // The route difficulty (planner tier fallback) is a protocol 3 addition.
 delete (schemas['routing.route'].params as {properties:Record<string,unknown>}).properties.difficulty;
 // v3 describes the additive per-file changes and undo flag; v2 keeps its frozen text.
 schemas['agent.preview'].description="Preview agent integration files and the undo command before consenting.";
 schemas['agent.connect'].description="Connect an agent after explicit consent to write its integration files.";
 // The usage record and its deprecation note are protocol 3 additions; 2.x keeps its frozen text.
 schemas['account.list'].description="Accounts, usage and sign-in commands without account emails.";
 const review=schemas['task.review'].params as {properties:Record<string,unknown>;required:string[]};
 review.properties.accepted={type:'boolean'};
 // Property order is part of the generated document.
 const {executor,kind,note,expect_state,...first}=review.properties;
 review.properties={...first,executor,kind,note,expect_state};
 review.required=review.required.filter(k=>k!=='verdict');
 return schemas;
}

for (const name of ["list","get","create","end","retry","resume"]) V3_ONLY_OPS.add(`session.agent.${name}`);
V3_ONLY_OPS.add("doctor.fix.delegate");
V3_ONLY_OPS.add("agent.undo");
