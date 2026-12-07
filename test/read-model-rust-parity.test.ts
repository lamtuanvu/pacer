import { afterAll, beforeAll, expect, test } from "bun:test";
import { buildAccounts, buildExecutors, buildPlanner } from "../src/api/read-model/capacity";
import { apiTasks } from "../src/api/read-model/tasks";
import { writeJsonAtomic } from "../src/fsutil";
import { join } from "node:path";
import { mkdirSync } from "node:fs";
import { dirname } from "node:path";
import { capacityFixture, record } from "./read-model-helpers";

import { buildRustProbe, rustRequest, closeRustProbe, readModelCtx as fakeCtx } from "./read-model-rust-helpers";
import type { ApiTask } from "../src/api/read-model/types";

beforeAll(buildRustProbe, 600_000);
afterAll(closeRustProbe);

test("Rust capacity matches TS for priority, failure precedence, shared caps, checks, and eligibility", async () => {
  for (let i = 0; i < 16; i++) {
    const ctx = fakeCtx({ now: 100000 }), { s, st } = capacityFixture();
    s.pacing.order = i % 2 ? ["cursor", "codex"] : [];
    s.execution.local_max_tasks = i % 3 ? 2 : null;
    s.runners.codex!.maxTasks = 4;
    s.runners["codex@devbox"]!.maxTasks = 4;
    const tasks = [record("running",ctx.now,{executor:"codex"}),record("running",ctx.now,{executor:"cursor"}),record("running",ctx.now,{executor:"codex@devbox",run:{host:"devbox"} as never})].map(t => ({ ...t, host:t.run?.host??null, updatedAt:ctx.now })) as unknown as ApiTask[];
    const p = st.providers.find(p => p.id === "codex")!;
    if (i === 1) p.blockedReason = "Authorization: Bearer sk-private-token\nsecret";
    if (i === 2) { p.brokenReason = "broken"; p.signedOutReason = "signed out"; }
    if (i === 3) { p.installed = false; p.signedOutReason = "signed out"; }
    if (i === 4) p.endpointNotTested = true;
    if (i === 5) s.runners.codex!.enabled = false;
    if (i >= 6 && i <= 8) p.eligibility = { state: i === 6 ? "ineligible" : i === 7 ? "uncertain" : "eligible", reasons:[{code:"budget_missing",evidenceIds:[]}],evaluatedAt:99900,evidenceAgeS:10,validUntil:null,availability:"ready",budget:i===6?"exhausted":"unknown",spendingRisk:"unknown" };
    if (i === 9) writeJsonAtomic(join(ctx.pacerHome,"state/runner-checks.json"), { codex:{at:ctx.now,passed:false,detail:"oops sk-private-token person@example.test"} });
    const actual = await rustRequest(ctx,{op:"capacity",status:st,strategy:s,tasks});
    const expected = {executors:buildExecutors(st,s,tasks,ctx.now,ctx),accounts:buildAccounts(st,s,ctx),planner:buildPlanner(st)};
    expect(JSON.stringify(actual)).toBe(JSON.stringify(expected));
  }
},120_000);

test("Rust capacity rows quote the usage record like TS", async () => {
  const { computeStatus } = await import("../src/engine/status");
  const { validateStrategy } = await import("../src/config/strategy");
  const { claudeCachePaths } = await import("../src/usage/claude");
  const { markExhausted } = await import("../src/usage/reactive");
  const { withLoginIndicators } = await import("./helpers");
  const compare = async (ctx: Parameters<typeof computeStatus>[0], s: Parameters<typeof computeStatus>[1], st: Awaited<ReturnType<typeof computeStatus>>) =>
    expect(JSON.stringify(await rustRequest(ctx, { op: "capacity", status: st, strategy: s, tasks: [] })))
      .toBe(JSON.stringify({ executors: buildExecutors(st, s, [], ctx.now, ctx), accounts: buildAccounts(st, s, ctx), planner: buildPlanner(st) }));
  const ctx = withLoginIndicators(fakeCtx({ now: 100000 }));
  const s = validateStrategy({ planner: "claude-code", accounts: { claude: { kind: "claude" } }, runners: { "claude-code": {} }, pacing: { policy: "even" }, routing: [{ default: ["claude-code"] }] }, "test");
  const file = claudeCachePaths(ctx, s.accounts.claude)[0]!;
  mkdirSync(dirname(file), { recursive: true });
  await Bun.write(file, JSON.stringify({
    seven_day: { used_percentage: 40, resets_at: ctx.now + 3 * 86400 },
    five_hour: { used_percentage: 20, resets_at: ctx.now + 3600 },
    captured_at: ctx.now - 60,
  }));
  const st = await computeStatus(ctx, s, { profile: null });
  expect(st.accounts![0]!.usageState!.figure).toMatchObject({ window: "weekly", usedPct: 40 });
  expect(st.providers[0]!.usageState!.freshness).toBe("fresh");
  await compare(ctx, s, st);
  // An active mark makes the record quote the limit figure; the rows follow.
  markExhausted(ctx, "claude", ctx.now + 3600, { manual: true });
  const st2 = await computeStatus(ctx, s, { profile: null });
  expect(st2.accounts![0]!.usageState!.figure).toMatchObject({ window: "limit", usedPct: 100, resetsAt: ctx.now + 3600 });
  await compare(ctx, s, st2);
}, 120_000);

test("Rust task titles, UTF-16 bounds, archived/old windows and legacy labels match TS", async () => {
  const ctx = fakeCtx();
  const goals = ["\uFEFFsummary:\n# Repair `foo` in the worker. Then reply", "😀".repeat(100)+" end", "- [Repair the worker](https://example.test/a(b)) and retry", "A snake_case __word__ under_score", "Repair /tmp/work/file.ts safely", "\u0085keep this", "Goal:\n```js\nconst x=1\n```\n# Start again!"];
  for (const [i, goal] of goals.entries()) {
    const t=record("queued",ctx.now,{id:`t-20261010-190000-${String(i).padStart(4,"0")}`,brief:{repo:ctx.home,goal}});
    const actual=await rustRequest(ctx,{op:"tasks",records:[t]});
    expect(JSON.stringify(actual)).toBe(JSON.stringify(apiTasks(ctx,[t])));
  }
},120_000);

test("Rust task reads expose a diagnostics fix's check and recheck like TS", async () => {
  const {createTask,readTask,updateTask}=await import("../src/tasks/store");
  const ctx=fakeCtx();
  const plain=createTask(ctx,{brief:{repo:ctx.home,goal:"Ordinary task"},kind:null,requestedExecutor:null,timeoutS:60});
  const running=createTask(ctx,{brief:{repo:ctx.home,goal:"Fix check: CLI codex"},kind:"debug",requestedExecutor:null,timeoutS:60});
  updateTask(ctx,running.id,t=>{t.diagnosticCheck="CLI codex";});
  const fixed=createTask(ctx,{brief:{repo:ctx.home,goal:"Fix check: Usage codex"},kind:"debug",requestedExecutor:null,timeoutS:60});
  updateTask(ctx,fixed.id,t=>{t.state="done";t.diagnosticCheck="Usage codex";t.diagnosticRecheck={at:ctx.now,passed:false,level:null,detail:"check did not run"};});
  const records=[plain,running,fixed].map(t=>readTask(ctx,t.id)!);
  const expected=apiTasks(ctx,records);
  expect(expected.map(t=>[t.diagnosticCheck,t.diagnosticRecheck?.passed])).toEqual([[undefined,undefined],["CLI codex",undefined],["Usage codex",false]]);
  expect(JSON.stringify(await rustRequest(ctx,{op:"tasks",records}))).toBe(JSON.stringify(expected));
},120_000);

test("Rust scoped auth marks, background checks, and host state keep current read-model semantics", async () => {
 const {markAuthFailed}=await import("../src/usage/auth");
 const {accountEvidenceScope}=await import("../src/evidence/scope");
 const ctx=fakeCtx({now:100000}), {s,st}=capacityFixture();
 st.providers=[];
 markAuthFailed(ctx,"claude-code","authentication failed",{scope:accountEvidenceScope(s.accounts["claude-code"]!,s.hosts)});
 writeJsonAtomic(join(ctx.pacerHome,"state/jobs/test.json"),{id:"test",kind:"runner.check",target:"codex",state:"running",startedAt:ctx.now,pid:process.pid});
 const actual=await rustRequest(ctx,{op:"capacity",status:st,strategy:s,tasks:[]});
 expect(JSON.stringify(actual)).toBe(JSON.stringify({executors:buildExecutors(st,s,[],ctx.now,ctx),accounts:buildAccounts(st,s,ctx),planner:buildPlanner(st)}));
},120_000);

test("Rust replay preserves hidden legacy event payloads separately from standalone conversion", async () => {
 const {appendOutbox}=await import("../src/link/store");
 const {eventsSince}=await import("../src/api/events");
 const ctx=fakeCtx();
 appendOutbox(ctx,[
  ...["machine","message","planner","desktop.update","liveness","notify"].map((kind,i)=>({seq:i+1,at:ctx.now,envelope:{type:"entity" as const,data:{kind,id:`row-${i}`,value:{id:`row-${i}`}}}} as never)),
  {seq:7,at:ctx.now,envelope:{type:"assistant",data:{turnId:"turn",conversationId:"conversation",state:"done"}}},
  {seq:8,at:ctx.now,envelope:{type:"config",data:{area:"machine",at:ctx.now}}},
 ]);
 for(const protocol of [2,3] as const){
  const actual=await rustRequest(ctx,{op:"events",since:0,protocol});
  expect(JSON.stringify(actual)).toBe(JSON.stringify(eventsSince(ctx,0,protocol)));
 }
},120_000);

test("Rust wire JSON preserves JS substrings ending in a UTF-16 high surrogate", async () => {
 const {createTask}=await import("../src/tasks/store");
 const {insertMessage}=await import("../src/messaging/store");
 const {appendOutbox}=await import("../src/link/store");
 const {eventsSince,liveSnapshot}=await import("../src/api/events");
 const {rustSnapshot}=await import("./read-model-rust-helpers");
 const ctx=fakeCtx({readOnly:true});
 for(const length of [199,999]){
  const task=createTask(ctx,{brief:{repo:ctx.home,goal:"Answer the question"},kind:null,requestedExecutor:null,timeoutS:60});
  insertMessage(ctx,{taskId:task.id,rootId:`task:${task.id}`,from:`task:${task.id}`,to:"human",kind:"question",body:"a".repeat(length)+"😀",replyTo:null,requestId:null});
  expect(JSON.stringify(await rustRequest(ctx,{op:"tasks",records:[task]}))).toBe(JSON.stringify(apiTasks(ctx,[task])));
  appendOutbox(ctx,[{seq:length,at:ctx.now,envelope:{type:"task",data:{id:task.id,state:task.state,goal:task.brief.goal,executor:null,backend:null,worktree:null,updatedAt:ctx.now}}}]);
 }
 for(const protocol of [2,3] as const)expect(JSON.stringify(await rustRequest(ctx,{op:"events",since:0,protocol}))).toBe(JSON.stringify(eventsSince(ctx,0,protocol)));
 const options={status:async()=>({generatedAt:ctx.now,strategy:"default",planner:"codex",mode:"normal",disabled:false,calendarPace:false,providers:[],executors:{ranked:[],excluded:[]}} as never)};
 const expected=await liveSnapshot(ctx,options);
 const actual=await rustSnapshot(ctx,expected,options,3) as typeof expected;
 expect(JSON.stringify(actual.snapshot.tasks)).toBe(JSON.stringify(expected.snapshot.tasks));
 expect(JSON.stringify(actual.snapshot.attention)).toBe(JSON.stringify(expected.snapshot.attention));
},120_000);

test("Rust raises the same undelivered canvas comment items as TS", async () => {
 const {liveSnapshot}=await import("../src/api/events");const {rustSnapshot}=await import("./read-model-rust-helpers");
 const {openProject,canvasDatabase}=await import("../src/canvas/store");const {addThread,setDelivery,setThreadState}=await import("../src/canvas/comments");
 const ctx=fakeCtx({readOnly:true,which:()=>null});const options={status:async()=>({generatedAt:ctx.now,strategy:"default",planner:"codex",mode:"normal",disabled:false,calendarPace:false,providers:[],executors:{ranked:[],excluded:[]}} as never)};
 const project=openProject(ctx,{root:"/proj/a",repo:null,relPath:null,name:`\u00a0Café\u001b\n \u202e\"A\"\ufeff 🎨${"🎨".repeat(90)}`});
 const queue=(id:string,view:string,n:number,at:number)=>{
  const ids=Array.from({length:n},()=>addThread(ctx,project.id,{board:"a",view,file:"a.html",boardX:0,boardY:0},"x","human").id);
  setDelivery(ctx,ids,"queued",{batch:id});
  canvasDatabase(ctx).query("INSERT INTO canvas_batches(id,project_id,view,thread_ids,sender,state,at) VALUES(?,?,?,?,'human','queued',?)").run(id,project.id,view,JSON.stringify(ids),at);
  return ids;
 };
 queue("cbt_1","base",2,ctx.now-400);queue("cbt_2","base",1,ctx.now-300);queue("cbt_3","task:t-1",1,ctx.now-300.5);canvasDatabase(ctx).query("UPDATE canvas_batches SET target='task:t-1' WHERE id='cbt_3'").run();queue("cbt_4","checkout:x",1,ctx.now-299);
 for(const t of queue("cbt_5","checkout:y",1,ctx.now-400))setThreadState(ctx,t,"resolved","human");
 const {attach}=await import("../src/canvas/attach");
 for(const [view,age,start] of [["checkout:h1",1800,5000],["checkout:h2",1799,5000]] as const){
  queue(`cbt_${view}`,view,1,ctx.now-start);
  const {lease}=attach(ctx,project.id,view,{kind:"session",ref:"s",participant:"external:local"});
  canvasDatabase(ctx).query("UPDATE canvas_batches SET handed_to=?,handed_at=? WHERE id=?").run(lease,ctx.now-age,`cbt_${view}`);
 }
 // Handed to a task: one still in its attempt, one in a later attempt.
 const {createTask,updateTask}=await import("../src/tasks/store");
 for(const [view,after] of [["checkout:t1",-100],["checkout:t2",100],["checkout:t3",-100]] as const){
  const t=createTask(ctx,{brief:{goal:"x",repo:ctx.home},kind:null,requestedExecutor:null,timeoutS:600});
  updateTask(ctx,t.id,x=>{x.state="running";x.runnerPid=process.pid;x.attemptStartedAt=ctx.now-400+after;if(view==="checkout:t3"){x.state="needs_input";x.question={text:"?",at:ctx.now-390};}});
  queue(`cbt_${view}`,view,1,ctx.now-500);
  const {lease}=attach(ctx,project.id,view,{kind:"task",ref:t.id,participant:`task:${t.id}`});
  canvasDatabase(ctx).query("UPDATE canvas_batches SET handed_to=?,handed_at=?,target=? WHERE id=?").run(lease,ctx.now-400,`task:${t.id}`,`cbt_${view}`);
 }
 const expected=await liveSnapshot(ctx,options);
 const items=expected.snapshot.attention.filter(i=>i.kind==="canvas_delivery");
 expect(items.map(i=>i.id)).toEqual([`canvas_delivery:${project.id}/base`,`canvas_delivery:${project.id}/checkout:h1`,`canvas_delivery:${project.id}/checkout:t2`,`canvas_delivery:${project.id}/task:t-1`]);
 expect(items[0]!.detail).toStartWith("3 comments on “Café");
 expect(items[1]!.detail).toStartWith("The agent has not confirmed 1 comment on “Café");
 expect(items[3]!.detail).toStartWith("The agent has not picked up 1 comment on “Café");
 const actual=await rustSnapshot(ctx,expected,options,3) as typeof expected;
 expect(JSON.stringify(actual.snapshot.attention)).toBe(JSON.stringify(expected.snapshot.attention));
 const {liveV2Snapshot}=await import("../src/api/events");
 expect(JSON.stringify((await liveV2Snapshot(ctx,options)).snapshot)).not.toContain("canvas_delivery");
},120_000);

test("Rust legacy console cache keeps the 2-second window, 30/600-second leases and version filtering", async () => {
 const {liveV2Snapshot}=await import("../src/api/events");const {rustSnapshot}=await import("./read-model-rust-helpers");
 const ctx=fakeCtx({readOnly:true,which:()=>null});const options={status:async()=>({generatedAt:ctx.now,strategy:"default",planner:"codex",mode:"normal",disabled:false,calendarPace:false,providers:[],executors:{ranked:[],excluded:[]}} as never)};
 for(const offset of [0,1,2,31,601]){
  if(offset===1)writeJsonAtomic(join(ctx.pacerHome,"link/console.json"),{handle:"legacy",paneKey:"pane",pid:process.pid,startedAt:ctx.now,heartbeatAt:ctx.now});
  const at={...ctx,now:ctx.now+offset};const expected=await liveV2Snapshot(at,options);const actual=await rustSnapshot(at,expected,options,2) as typeof expected;
  for(const key of ["console","consoles"] as const){const normalize=(v:unknown)=>JSON.stringify(v).replaceAll(`"pid":${process.pid}`,'"pid":0');expect(normalize(actual.snapshot[key])).toBe(normalize(expected.snapshot[key]));}
 }
},120_000);

test("Rust pause redaction uses longest secrets first and retains bare carriage returns", async () => {
 const {liveSnapshot}=await import("../src/api/events");const {rustSnapshot}=await import("./read-model-rust-helpers");
 const ctx=fakeCtx({readOnly:true,which:()=>null,env:{API_KEY:"prefix",TOKEN:"prefix-tail"}});
 writeJsonAtomic(join(ctx.pacerHome,"state/pause.json"),{until:ctx.now+60,reason:"prefix-tail\nprivate",by:"person@example.test\r"});
 const options={status:async()=>({generatedAt:ctx.now,strategy:"default",planner:"codex",mode:"normal",disabled:false,calendarPace:false,providers:[],executors:{ranked:[],excluded:[]}} as never)};
 const expected=await liveSnapshot(ctx,options);const actual=await rustSnapshot(ctx,expected,options,3) as typeof expected;
 expect(actual.snapshot.pause).toEqual(expected.snapshot.pause);
},120_000);
