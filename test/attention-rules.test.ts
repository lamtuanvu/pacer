import { describe, expect, test } from "bun:test";
import {
  CALLER_GONE_AFTER_S, deriveItems, notifyLevelForRun, runExternalCaller, runOwnedByHuman,
  type RuleInput, type RunAttentionKind,
} from "../src/attention/rules";
import { apiTask } from "../src/api/read-model/tasks";
import { deriveTaskItems } from "../src/core/task-attention";
import { buildCounts } from "../src/api/read-model/summary";
import { buildReadModel } from "../src/api/read-model";
import { capacityFixture, record } from "./read-model-helpers";
import { fakeCtx } from "./helpers";

const ctx = fakeCtx();
function input(): RuleInput { return { now: ctx.now, tasks: [], executors: [], accounts: [], planner: null, setup: { complete: true, open: 0, items: [] }, update: null, retryTarget: () => null }; }
const task = (state: Parameters<typeof record>[0], at = ctx.now) => apiTask(ctx, record(state, at));
test("unanswered needs_input raises a blocked question and clears after answering or stopping", () => {
 const raw=record("needs_input",ctx.now,{source:"ui"});
 raw.question={text:'which db? $(echo no)\n' + "x".repeat(220),at:ctx.now-10};
 const t=apiTask(ctx,raw);
 expect(deriveItems({...input(),tasks:[t]})[0]).toMatchObject({id:`question:${t.id}`,kind:"question",severity:"blocked",notify:"important",detail:raw.question.text.slice(0,200),since:raw.question.at,actions:[{label:"Answer",op:"task.answer",params:{id:t.id}},{label:"Stop",op:"task.stop",params:{id:t.id}}]});
 for(const patch of [{question:{...raw.question,answer:"postgres"}},{retriedBy:"next"},{dismissed:true},{state:"stopped"}]) expect(deriveItems({...input(),tasks:[{...t,...patch}]})).toEqual([]);
});

test("planner-delegated question is not important; user-started question is; request-review on delegated task is", () => {
  const q = { text: "Which db?", at: ctx.now };
  const plannerQ = { ...task("needs_input"), source: "planner" as const, question: q };
  const userQ = { ...task("needs_input"), source: "ui" as const, question: q };
  const review = { ...task("done"), source: "planner" as const, reviewRequest: { note: "Please review", at: ctx.now } };
  expect(deriveItems({ ...input(), tasks: [plannerQ] })[0]).toMatchObject({ kind: "question", notify: "all" });
  expect(deriveItems({ ...input(), tasks: [userQ] })[0]).toMatchObject({ kind: "question", notify: "important" });
  expect(deriveItems({ ...input(), tasks: [review] })[0]).toMatchObject({ kind: "review", notify: "important" });
  expect(deriveItems({ ...input(), tasks: [{ ...task("needs_input"), question: q }] })[0]).toMatchObject({ notify: "all" });
});

test("cli-sourced task with external agent origin is not important", () => {
  const q = { text: "Which approach?", at: ctx.now };
  const plannerViaCli = {
    ...task("needs_input"),
    source: "cli" as const,
    origin: "external:claude-code:1c692ab2-8ecc-48ed-ba08-7010929fc652",
    question: q,
  };
  const humanCli = { ...task("needs_input"), source: "cli" as const, origin: "human", question: q };
  expect(deriveItems({ ...input(), tasks: [plannerViaCli] })[0]).toMatchObject({ kind: "question", notify: "all" });
  expect(deriveItems({ ...input(), tasks: [humanCli] })[0]).toMatchObject({ kind: "question", notify: "important" });
});

test("stuck stalled executor_down and discovery are not important; account_signin stays important", () => {
  const idle = { ...task("running"), progress: { phase: "idle" as const, lastOutputAt: ctx.now - 600, files: 0, commits: 0, logBytes: 0 } };
  expect(deriveItems({ ...input(), tasks: [idle] })[0]).toMatchObject({ kind: "stuck", notify: "all" });
  const stalled = { ...task("done"), liveness: { stalled: true, reason: "no_progress", since: ctx.now - 60 } };
  expect(deriveItems({ ...input(), tasks: [stalled] })[0]).toMatchObject({ kind: "stalled", notify: "all" });
  const { s, st } = capacityFixture();
  const model = buildReadModel(ctx, { strategy: s, status: st, tasks: [], hosts: [], setup: { complete: true, checkedAt: ctx.now, ready: false, items: [] } });
  const executor = { ...model.executors.find(e => e.rank !== "planner")!, state: "down" as const };
  expect(deriveItems({ ...input(), executors: [executor] })[0]).toMatchObject({ kind: "executor_down", notify: "all" });
  const account = { ...model.accounts.find(a => a.name === executor.account)!, signedIn: false };
  expect(deriveItems({ ...input(), accounts: [account], executors: [{ ...executor, state: "ready" }] })[0]).toMatchObject({ kind: "account_signin", notify: "important" });
});

test("promptWait raises stuck with notify all even for a human-owned task", () => {
  const t = {
    ...task("running"),
    source: "ui" as const,
    promptWait: { text: "Overwrite? [Y/n]", at: ctx.now - 40 },
  };
  const items = deriveItems({ ...input(), tasks: [t] });
  expect(items).toContainEqual(expect.objectContaining({
    id: `prompt_wait:${t.id}`,
    kind: "stuck",
    notify: "all",
  }));
});
test("ordinary completions never escalate for missing verdicts", () => {
 for (const acceptanceState of ["passed", "none", "pending"] as const) {
  for (const elapsed of [0, 600, 86400]) {
   const t = {...task("done"), source: "planner" as const, acceptanceState};
   expect(deriveItems({...input(), now: ctx.now + elapsed, tasks: [t]})).toEqual([]);
  }
 }
});
test("only explicit review requests raise a decision; failures and incomplete work take precedence", () => {
 const request = {note:"Check the permission change", at:ctx.now};
 const t = {...task("done"), reviewRequest: request};
 expect(deriveItems({...input(),tasks:[t]})[0]).toMatchObject({kind:"review",detail:request.note,actions:[{label:"Review changes",op:"ui.open"}]});
 for (const [state, acceptanceState, detail] of [["done","failed","Acceptance checks failed"],["partial","none","Execution is incomplete"],["partial","failed","Acceptance checks failed"]] as const) {
  const current = {...t,state,acceptanceState};
  const items = deriveItems({...input(),tasks:[current]});
  expect(items).toHaveLength(1);
  expect(items[0]).toMatchObject({kind:"failed",severity:"problem",detail});
  expect(items[0]!.actions.some(a=>a.op==="task.review")).toBe(false);
  for (const patch of [{review:{accepted:true,at:ctx.now,kind:null,note:null}},{resolved:"reviewed"},{dismissed:true},{retriedBy:"next"}]) {
   expect(deriveItems({...input(),tasks:[{...current,...patch}]})).toEqual([]);
  }
 }
});
test("failed and limit offer a concrete retry and clear on retry, dismissal or review", () => {
 for (const state of ["failed","limit"] as const) {
  const t=task(state), i={...input(),tasks:[t],retryTarget:()=>"cursor#cursor"};
  expect(deriveItems(i)[0]).toMatchObject({id:`${state}:${t.id}`,actions:[{label:"Retry on Cursor",op:"task.retry",params:{id:t.id,executor:"cursor#cursor"}},{label:"See error",op:"ui.open"}]});
  for (const patch of [{retriedBy:"next"},{dismissed:true},{review:{accepted:false,at:ctx.now,kind:null,note:null}}]) expect(deriveItems({...i,tasks:[{...t,...patch}]})).toEqual([]);
  expect(deriveItems({...i,retryTarget:()=>null})[0]?.actions[0]).toMatchObject({label:"Retry",params:{id:t.id}});
 }
 expect(deriveItems({...input(),tasks:[task("stopped")]})).toEqual([]);
});
test("idle tasks are blocked and sort before failures then reviews, oldest first", () => {
 const idle={...task("running"),progress:{phase:"idle",lastOutputAt:ctx.now-600,files:0,commits:0,logBytes:0}};
 const items=deriveItems({...input(),tasks:[{...task("done"),reviewRequest:{note:"Inspect",at:ctx.now}},task("failed",ctx.now-10),idle,task("failed",ctx.now-20)]});
 expect(items.map(i=>i.kind)).toEqual(["stuck","failed","failed","review"]);
 expect(items[1]?.since).toBeLessThan(items[2]!.since);
 expect(items[0]?.actions[0]).toMatchObject({op:"ui.open",label:"Open task"});
 expect(deriveItems({...input(),tasks:[{...idle,progress:{...idle.progress,phase:"testing"}}]})).toEqual([]);
});
test("condition rules raise and clear with required enabled data", () => {
 const {s,st}=capacityFixture();
 const model=buildReadModel(ctx,{strategy:s,status:st,tasks:[],hosts:[],setup:{complete:true,checkedAt:ctx.now,ready:false,items:[]}});
 const executor={...model.executors.find(e=>e.rank!=="planner")!,state:"down" as const};
 expect(deriveItems({...input(),executors:[executor]})[0]?.kind).toBe("executor_down");
 expect(deriveItems({...input(),executors:[{...executor,enabled:false}]})).toEqual([]);
 expect(deriveItems({...input(),executors:[{...executor,rank:"planner"}]})).toEqual([]);
 expect(deriveItems({...input(),executors:[{...executor,state:"ready"}]})).toEqual([]);
 const account={...model.accounts.find(a=>a.name===executor.account)!,signedIn:false};
 expect(deriveItems({...input(),accounts:[account],executors:[{...executor,state:"ready"}]})[0]?.kind).toBe("account_signin");
 expect(deriveItems({...input(),accounts:[{...account,signedIn:true}],executors:[{...executor,state:"ready"}]})).toEqual([]);
 expect(deriveItems({...input(),accounts:[account]})).toEqual([]);
 for(const [verdict,mode,raised] of [["ahead","strict",false],["ahead","emergency",false],["ahead","normal",false],["out","normal",true],["on_pace","strict",false]] as const) {
  const items=deriveItems({...input(),planner:{...model.planner!,verdict,mode}});
  expect(items.length).toBe(raised?1:0);if(raised)expect(items[0]?.actions.map(a=>a.op)).toEqual(["ui.open","mode.hold"]);
 }
 const setup={complete:false,open:1,items:[{id:"service",title:"Service",status:"pending" as const,required:true},{id:"optional",title:"Optional",status:"pending" as const,required:false}]};
 expect(deriveItems({...input(),setup})[0]).toMatchObject({id:"setup:service",notify:"all"});
 expect(deriveItems({...input(),setup:{...setup,items:setup.items.map(i=>({...i,status:"done"}))}})).toEqual([]);
 expect(deriveItems({...input(),update:{latest:"9.0",available:true}})[0]).toMatchObject({id:"update:9.0",notify:"all"});
 expect(deriveItems({...input(),update:{latest:"9.0",available:false}})).toEqual([]);
});

test("quota hold clears attention and sign-in actions name their concrete targets",()=>{
 const {s,st}=capacityFixture();
 const model=buildReadModel(ctx,{strategy:s,status:st,tasks:[],hosts:[],setup:{complete:true,checkedAt:ctx.now,ready:false,items:[]}});
 const planner={...model.planner!,verdict:"out" as const,modeHeldUntil:ctx.now+60};
 expect(deriveItems({...input(),planner})).toEqual([]);
 expect(deriveItems({...input(),planner:{...planner,modeHeldUntil:ctx.now}})[0]?.actions[1]).toEqual({label:"Keep normal",op:"mode.hold",params:{mode:"normal"}});
 const executor=model.executors.find(e=>e.rank!=="planner")!,account=model.accounts.find(a=>a.name===executor.account)!;
 expect(deriveItems({...input(),executors:[executor],accounts:[{...account,signedIn:false}]})[0]?.actions).toEqual([{label:"Sign in",op:"account.signin",params:{name:account.name}},{label:"Disable",op:"runner.set",params:{id:executor.id,enabled:false}}]);
});

test("queued tasks waiting for a slot or pause never need attention, even after 600 seconds",()=>{
 for(const reason of ["no_slot","paused"] as const) {
  const t={...task("queued",ctx.now-3600),queue:{reason,since:ctx.now-3600,position:1},progress:{phase:"idle",lastOutputAt:ctx.now-3600,files:0,commits:0,logBytes:0}};
  expect(deriveItems({...input(),tasks:[t]})).toEqual([]);
 }
});
test("superseded failed and partial attempts contribute no duplicate attention",()=>{
 for(const state of ["failed","partial"] as const) for(const nextState of ["queued","running","done"] as const) {
  const original=task(state,ctx.now-1200),next={...task(nextState,ctx.now-700),retryOf:original.id};
  const items=deriveTaskItems({...input(),tasks:[original,next]});
  expect(items.map(i=>i.taskId)).toEqual([]);
  expect(buildCounts([original,next],[],input().setup,[],items)).toMatchObject({attention:0,review:0});
  expect(deriveTaskItems({...input(),tasks:[{...original,retriedBy:next.id},next]})).toHaveLength(0);
 }
});
test("task attention titles use the short task title",()=>{
 const raw=record("failed",ctx.now,{title:"Queue fix"});
 expect(deriveTaskItems({...input(),tasks:[apiTask(ctx,raw)]})[0]?.title).toBe("Queue fix");
});

test("dismissed or stopped retries restore the original attention",()=>{
 for(const state of ["failed","partial"] as const) for(const retry of ["dismissed","stopped","missing"] as const) for(const forward of [false,true]) {
  const original=task(state,ctx.now-1200), next={...task(retry==="stopped"?"stopped":"running",ctx.now-700),retryOf:original.id,dismissed:retry==="dismissed"};
  const tasks=[{...original,...(forward?{retriedBy:next.id}:{})},...(retry==="missing"?[]:[next])];
  const items=deriveTaskItems({...input(),tasks});
  // A forward link to a retry not yet in the snapshot still hides the original, so clients drop it at once.
  const hidden=retry==="missing"&&forward;
  expect(items.map(i=>i.taskId)).toEqual(hidden?[]:[original.id]);
  expect(buildCounts(tasks,[],input().setup,[],items)).toMatchObject({attention:hidden?0:1,review:0});
 }
});

test("ahead-of-pace advice stays on the planner without inflating attention counts", () => {
 for (const mode of ["normal", "strict", "emergency"] as const) {
  const {s,st}=capacityFixture();
  st.mode=mode;
  const provider=st.providers.find(p=>p.id===st.planner)!;
  provider.verdict="AHEAD";
  provider.binding={...provider.binding!,usedPct:90,pace:50,verdict:"AHEAD"};
  const base={strategy:s,status:st,hosts:[],setup:{complete:true,checkedAt:ctx.now,ready:false,items:[]}};
  const model=buildReadModel(ctx,{...base,tasks:[]});
  expect(model.planner).toMatchObject({verdict:"ahead",mode,advice:"40 pts ahead of pace — delegate more."});
  expect(model.attention).toEqual([]);
  expect(model.counts).toMatchObject({attention:0,problems:0});

  const failed=task("failed");
  const actionable=buildReadModel(ctx,{...base,tasks:[failed]});
  expect(actionable.attention.map(i=>i.kind)).toEqual(["failed"]);
  expect(actionable.counts).toMatchObject({attention:1,problems:1});
  expect(actionable.counts.byRepo[failed.repo.key]?.attention).toBe(1);
 }
});

test("review counts count decisions, not failing requested tasks",()=>{
 const t={...task("partial"),reviewRequest:{note:"Inspect",at:ctx.now}};
 const items=deriveTaskItems({...input(),tasks:[t]});
 expect(buildCounts([t],[],input().setup,[],items)).toMatchObject({attention:1,problems:1,review:0});
});

test("managed work actions use revision-scoped dispatch requests", () => {
 for (const state of ["failed", "limit"] as const) {
  const t = {...task(state), rev: 7, work: {rootId:"root",parentId:null,depth:0}};
  expect(deriveItems({...input(),tasks:[t],retryTarget:()=>"cursor#cursor"})[0]?.actions[0]).toEqual({label:"Retry",op:"dispatch.retry",params:{id:t.id,expect_rev:7,requestId:`${t.id}.7.retry`}});
 }
 const t = {...task("needs_input"),rev:8,work:{rootId:"root",parentId:null,depth:0},question:{text:"Question?",at:ctx.now}};
 expect(deriveItems({...input(),tasks:[t]})[0]?.actions[0]).toEqual({label:"Answer",op:"dispatch.answer",params:{id:t.id,expect_rev:8,requestId:`${t.id}.8.answer`}});
});

describe("workflow run ownership notify rules", () => {
 const now = 1_700_000_000;
 const run = (origin?: string, updatedAt = now) => ({ origin, updatedAt });
 const BLOCKING: RunAttentionKind[] = [
  "budget_spent", "budget_msg_spent", "orchestrator_failed", "orchestrator_blocked",
  "unresolved_wake", "question",
 ];

 test("runOwnedByHuman covers human and legacy NULL origins, including inherited child runs", () => {
  expect(runOwnedByHuman(run("human"))).toBe(true);
  expect(runOwnedByHuman({ origin: "human", parentRunId: "root" })).toBe(true);
  expect(runOwnedByHuman(run(undefined))).toBe(true);
  expect(runOwnedByHuman(null)).toBe(true);
  expect(runOwnedByHuman(run("external:claude-code:sess"))).toBe(false);
  expect(runOwnedByHuman(run("unknown:orchestrator"))).toBe(false);
 });

 test("runExternalCaller returns only an identified external origin", () => {
  expect(runExternalCaller(run("external:claude-code:sess"))).toBe("external:claude-code:sess");
  expect(runExternalCaller(run("human"))).toBeNull();
  expect(runExternalCaller(run("external:local"))).toBe("external:local");
  expect(runExternalCaller(run("unknown:orchestrator"))).toBeNull();
  expect(runExternalCaller(run())).toBeNull();
  expect(runExternalCaller(null)).toBeNull();
 });

 test("blocking kinds are important for a human-owned root at any age", () => {
  for (const kind of BLOCKING) {
   expect(notifyLevelForRun(kind, run("human", now - 10), now, { since: now - 10 })).toBe("important");
   expect(notifyLevelForRun(kind, run("human", now - 86_400), now)).toBe("important");
  }
 });

 test("blocking kinds on a planner-owned root wait out CALLER_GONE_AFTER_S", () => {
  const planner = run("external:codex:sess", now - 10);
  for (const kind of BLOCKING) {
   expect(notifyLevelForRun(kind, planner, now, { since: now - 10 })).toBe("all");
   expect(notifyLevelForRun(kind, planner, now, { since: now - CALLER_GONE_AFTER_S })).toBe("important");
   expect(notifyLevelForRun(kind, planner, now, { since: now - CALLER_GONE_AFTER_S - 1 })).toBe("important");
  }
 });

 test("a NULL-origin (legacy) blocking item stays important like a pre-upgrade run", () => {
  for (const kind of BLOCKING) {
   expect(notifyLevelForRun(kind, run(undefined, now - 10), now)).toBe("important");
   expect(notifyLevelForRun(kind, run(undefined, now - 86_400), now)).toBe("important");
  }
 });

 test("an explicit unknown:<id> origin is not human-owned and has no external caller", () => {
  const unknown = run("unknown:orchestrator", now - 10);
  expect(runOwnedByHuman(unknown)).toBe(false);
  expect(runExternalCaller(unknown)).toBeNull();
  for (const kind of BLOCKING) {
   expect(notifyLevelForRun(kind, unknown, now)).toBe("all");
   expect(notifyLevelForRun(kind, unknown, now, { since: now - CALLER_GONE_AFTER_S })).toBe("important");
  }
 });

 test("warnings and questions that unblocks nothing are always level all", () => {
  for (const kind of ["budget_warn", "budget_msg_warn"] as RunAttentionKind[]) {
   expect(notifyLevelForRun(kind, run("human"), now)).toBe("all");
   expect(notifyLevelForRun(kind, run("external:codex"), now, { since: now - 86_400 })).toBe("all");
  }
  expect(notifyLevelForRun("question", run("human"), now, { unblocks: "nothing" })).toBe("all");
  expect(notifyLevelForRun("question", run("external:codex"), now, {
   unblocks: "nothing", since: now - 86_400,
  })).toBe("all");
 });

 test("caller-gone escalation needs a known, non-future since", () => {
  expect(notifyLevelForRun("budget_spent", { origin: "external:codex" }, now)).toBe("all");
  expect(notifyLevelForRun("budget_spent", { origin: "external:codex" }, now, { since: now + 10 })).toBe("all");
 });
});

test("a stalled or asking workflow planner is opened, never offered a message it cannot receive", () => {
  const planner = { ...task("done"), kind: "orchestrate", liveness: { stalled: true, reason: "no_progress", since: ctx.now - 60 }, messages: { unreadForHuman: 1, question: { id: "m_q", text: "Which?", at: ctx.now - 30 } } };
  const items = deriveItems({ ...input(), tasks: [planner] });
  expect(items.map(item => [item.kind, item.actions.map(action => [action.label, action.params])]).sort()).toEqual([
    ["message", [["Open task", { view: "task", id: planner.id }]]],
    ["stalled", [["Open task", { view: "task", id: planner.id }]]],
  ]);
});
