import { directInputAvailable } from "../session/send";
import { answerLiveTask } from "./tasks";
import { prepareCreationAdmission } from "../tasks/creation-admission";
import { beginWorkSync,finishUnlaunchedWorkSync,validatePendingWorkSync } from "../update/desktop/admission";
import { validateInput } from "../tasks/api";
import { requireProjectExecutor,requirePolicyIdentity } from "./project-policy";
import { readProjectStrategies } from "../config/project-strategies";
import { resolveRunner } from "../config/runner-id";
import { executorExclusion } from "../executors/availability";
import { createHash } from "node:crypto";
import { existsSync, realpathSync } from "node:fs";
import type { Ctx } from "../types";
import { CoreError } from "./errors";
import { delegate as delegateTask, stop as stopTask, review as reviewTask, wait as waitTask } from "./tasks";
import { launchTaskRunner, spawnRunner, type DelegateInput, type SpawnRunner } from "../tasks/api";
import { readTask, listTasksWhere, updateTask } from "../tasks/store";
import type { TaskRecord } from "../tasks/types";
import { withoutPlannerSession } from "../exec/process";
import { TERMINAL_STATES } from "../tasks/types";
import { loadStrategy, MissingStrategyError, KINDS } from "../config/strategy";
import { SLOT_STATES, slotBlock, slotUse } from "../engine/slots";
import { executorsFor } from "../engine/rank";
import { buildModelInventory } from "../dispatch/inventory";
import { meetsRequirements } from "../dispatch/candidates";
import { projectSnapshot, resolvePolicyRepoInput, } from "./project-policy";
import { requireRepoDirectory } from "./repos";
import {boundedGitRead} from "./git";
import { withLock, withLockSync } from "./lock";
import { isExecutorSession } from "../install/role";
import { authorizeAssistantGrant, getWork, registerWork, requireWorkScope, authorizeWorkGrant, workOptionsSchema, workTree, workTotals, workWaitTotals, workEvents, pendingChildren, pendingDependencies, syncDependentWaits, beginChildWait, endChildWait, type WorkOptions } from "../dispatch/work";
import { authorizeEnforcementToken } from "../dispatch/enforcement-token";
import { appendWorkEvent, dispatchDatabase, boundedJson } from "../dispatch/store";
import { recordWorkReview } from "../dispatch/learning";
import { pidAlive } from "../link/store";
import { authorizeRunGrantOperation, callerRunParticipant } from "../workflow/run-grant";
import { isRunReadOp } from "../workflow/run-read";
import { STEP_SELF_OPS, questionStaysOnStep, verifiedStepWorker } from "../workflow/step-identity";
import { isWorkflowExecutorTask } from "../workflow/step-task";

// The assistant grant (`pag_`): the internal issue/revoke API the assistant service calls (spec §3).
export { issueAssistantGrant, authorizeAssistantGrant, revokeAssistantGrants, ASSISTANT_GRANT_KIND, type AssistantGrant } from "../dispatch/work";

export interface WorkInput {difficulty?: WorkOptions["difficulty"]; model?: string;goal:string;repo?:string;kind?:string;title?:string;acceptance?:string;acceptanceTimeoutMin?:number;context?:string;constraints?:string;executor?:string;options?:Partial<WorkOptions>;requestId?:string}
const hash=(value:unknown)=>createHash("sha256").update(JSON.stringify(value)).digest("hex");

/** Executors review a child they personally dispatched through a valid work grant; never their own task (F4). */
export const TASK_REVIEW_REFUSAL =
  'PACER_ROLE=executor: executors cannot review their own task; only a child they dispatched this run (use pacer dispatch review).';

/** Executors never send a child back or retry it through task.review; those go through the dispatch commands. */
export const TASK_REVIEW_VARIANTS_REFUSAL =
  'PACER_ROLE=executor: send_back and retry verdicts are for the planner or a person; retry or answer a child with pacer dispatch retry / pacer dispatch answer.';
export async function submitWork(ctx:Ctx,input:WorkInput,spawn:SpawnRunner=spawnRunner){
 if(ctx.env.PACER_WORK_GRANT)return delegateChild(ctx,input,spawn);
 if(ctx.env.PACER_ROLE==="executor")throw new CoreError("not_allowed","A scoped work grant is required");
 if(!input.repo)throw new CoreError("invalid_input","Repository is required");
 const repo=await resolvePolicyRepoInput(ctx,input.repo);await requireRepoDirectory(repo.path);
 const options=workOptionsSchema.parse({...input.options,kind:input.kind??input.options?.kind});
 const task=delegateTask(ctx,{brief:{goal:input.goal,repo:repo.path,acceptance:input.acceptance,acceptanceTimeoutMin:input.acceptanceTimeoutMin,context:input.context,constraints:input.constraints},title:input.title,
  repoRef:repo,repoValidated:true,kind:(KINDS as readonly string[]).includes(input.kind??"")?input.kind:null,executor:input.executor,requestId:input.requestId,source:"planner",dispatch:options},spawn);
 return task;
}
export async function delegateChild(ctx:Ctx,input:WorkInput,spawn:SpawnRunner=spawnRunner){
 const startedAt=performance.now();ctx={...ctx,env:{...ctx.env}};input=structuredClone(input);
 const fresh=()=>({...ctx,now:ctx.now+(performance.now()-startedAt)/1000});
 const token=ctx.env.PACER_WORK_GRANT;if(!token)throw new CoreError("not_allowed","A scoped work grant is required");
 const caller=authorizeWorkGrant(fresh(),token),parent=readTask(ctx,caller.taskId)!;
 if(input.repo&&input.repo!==parent.brief.repo)throw new CoreError("not_allowed","Child work must use its parent's repository");
 if(!input.requestId)throw new CoreError("invalid_input","Child delegation requires an idempotency requestId");
 const options=workOptionsSchema.parse({...caller.options,...input.options,...(input.difficulty ? {difficulty:input.difficulty} : {}),...(input.model ? {model:input.model} : {}),kind:input.kind??input.options?.kind,requirements:input.options?.requirements??caller.options.requirements,preferences:input.options?.preferences??caller.options.preferences});
 if(!caller.options.allowDelegation)throw new CoreError("not_allowed","This work cannot delegate children");
 loadStrategy(fresh());
 const scope=caller.taskId,key=hash(input.requestId),fingerprint=hash(input);
 const db=dispatchDatabase(ctx);db.exec("CREATE TABLE IF NOT EXISTS work_requests(scope TEXT NOT NULL,key TEXT NOT NULL,fingerprint TEXT NOT NULL,task_id TEXT NOT NULL,PRIMARY KEY(scope,key))");
 const existing=db.query<{fingerprint:string;task_id:string},[string,string]>("SELECT * FROM work_requests WHERE scope=? AND key=?").get(scope,key);
 if(existing){if(existing.fingerprint!==fingerprint)throw new CoreError("conflict","Idempotency key was used for different child work");return readTask(ctx,existing.task_id)!;}
 const parentCheckout=parent.run?.workdir??parent.worktree??parent.result?.worktree??parent.brief.repo;
 const head=await boundedGitRead(ctx.run,["git","-C",parentCheckout,"rev-parse","--verify","HEAD"],10_000);
 const parentBase=head.stdout.trim();
 if(head.code!==0||!/^[0-9a-f]{40,64}$/.test(parentBase))throw new CoreError("not_allowed","Cannot resolve the parent worktree commit for isolated child work");
 const validateProgress=(candidate:Readonly<DelegateInput>)=>{
  const currentCtx=fresh(),currentCaller=authorizeWorkGrant(currentCtx,token),currentParent=readTask(currentCtx,currentCaller.taskId);
  if(!currentParent||currentParent.rev!==parent.rev||JSON.stringify(currentCaller)!==JSON.stringify(caller))throw new CoreError("conflict","Parent work changed during child admission");
  const root=getWork(currentCtx,currentCaller.rootId),options=candidate.dispatch!;
  if(!root?.options.allowDelegation||!currentCaller.options.allowDelegation)throw new CoreError("not_allowed","Parent cannot delegate");
  // workflow-root stays running for the life of a run; exclude it like reserveDispatch.
  const running=listTasksWhere(currentCtx,{states:["running"]});
  if(running.filter(task=>task.kind!=="workflow-root"&&getWork(currentCtx,task.id)?.rootId===currentCaller.rootId).length>=root.options.maxConcurrent)throw new CoreError("not_allowed","Child cannot make progress: root concurrency is occupied; this executor cannot suspend");
  let ancestor=currentCaller;
  for(;;){
   const count=db.query<{task_id:string},[string]>("WITH RECURSIVE subtree(id) AS (SELECT task_id FROM work_nodes WHERE task_id=? UNION ALL SELECT child.task_id FROM work_nodes child JOIN subtree ON child.parent_id=subtree.id) SELECT t.id AS task_id FROM subtree JOIN tasks t ON t.id=subtree.id WHERE t.state='running'").all(ancestor.taskId)
    .filter(r=>readTask(currentCtx,r.task_id)?.kind!=="workflow-root").length;
   if(count>=ancestor.options.maxConcurrent)throw new CoreError("not_allowed","Child cannot make progress: ancestor concurrency is occupied; this executor cannot suspend");
   if(!ancestor.parentId)break;const next=getWork(currentCtx,ancestor.parentId);if(!next)throw new CoreError("conflict","Ancestor work changed");ancestor=next;
  }
  let strategy;try{strategy=loadStrategy(currentCtx);}catch(error){if(error instanceof MissingStrategyError)throw new CoreError("conflict","Strategy changed during child admission");throw error;}
  const selection=projectSnapshot(currentCtx,strategy,currentParent.repo?.key??"").selection;
  const route=new Set(selection?.executors??executorsFor(options.kind??candidate.kind??null,strategy)),models=buildModelInventory(strategy,[],currentCtx.now);
  const permitted=Object.values(strategy.runners).filter(runner=>runner.enabled!==false&&route.has(runner.id)&&(!candidate.executor||runner.id===(resolveRunner(strategy,candidate.executor)?.id??candidate.executor))
   &&!executorExclusion(currentCtx,strategy,runner.id)&&(options.allowDelegation||runner.agent!==strategy.planner.agent||runner.account!==strategy.planner.account)
   &&models.some(model=>model.runner===runner.id&&meetsRequirements(model,options.requirements)&&(!options.model||model.binding.kind==="exact"&&model.binding.id===options.model)));
  const use=slotUse(listTasksWhere(currentCtx,{states:SLOT_STATES}),currentCtx);
  if(!permitted.some(runner=>!slotBlock(strategy,runner.id,use)))throw new CoreError("not_allowed","Child cannot make progress with the available executor slots and model policy; increase capacity or use another executor");
 };
 validateProgress({brief:{goal:input.goal,repo:parent.brief.repo},dispatch:options,executor:input.executor,kind:null});
 return withLock(ctx,`work-request-${hash([scope,key])}`,async()=>{
  authorizeWorkGrant(fresh(),token);
  const prior=db.query<{fingerprint:string;task_id:string},[string,string]>("SELECT * FROM work_requests WHERE scope=? AND key=?").get(scope,key);
  if(prior){if(prior.fingerprint!==fingerprint)throw new CoreError("conflict","Idempotency key was used for different child work");return readTask(ctx,prior.task_id)!;}
  const request:DelegateInput={difficulty:options.difficulty, difficultySource:"brief",model:options.model,brief:{goal:input.goal,repo:parent.brief.repo,acceptance:input.acceptance,acceptanceTimeoutMin:input.acceptanceTimeoutMin,context:input.context,constraints:input.constraints,base:parentBase,worktreeBase:"head"},title:input.title,
   repoRef:parent.repo,repoValidated:true,kind:(KINDS as readonly string[]).includes(input.kind??"")?input.kind:null,executor:input.executor,source:"planner",dispatch:options,workParent:caller.taskId,
   workGrant:token,workRequest:{scope,key,fingerprint},worktree:"new",worktree_reason:"Isolated delegated child work",
   // A child of a workflow's executor task launches headless, as its parent does.
   ...(isWorkflowExecutorTask(ctx,caller.taskId)?{interactive:false,workflowStep:true}:{}),
   admissionTaskLock:caller.taskId,admissionPaths:[parentCheckout],admissionValidate:validateProgress,
   admissionPrepare:async()=>{const current=await boundedGitRead(ctx.run,["git","-C",parentCheckout,"rev-parse","--verify","HEAD"],10000);if(current.code!==0||current.stdout.trim()!==parentBase)throw new CoreError("conflict","Parent HEAD changed during child admission");}};
  const current=fresh();return delegateTask({...current,env:{...current.env,PACER_ROLE:undefined,PACER_WORK_GRANT:undefined}},request,spawn,loadStrategy(current));
 });
}
import type { ScopedWorkTree } from "@pacer/view-model/wire/core";
export type { ScopedWorkTree } from "@pacer/view-model/wire/core";
export function scopedWorkTree(ctx:Ctx,id:string){
 const tree=workTree(ctx,id);if(ctx.env.PACER_WORK_GRANT)requireWorkScope(ctx,ctx.env.PACER_WORK_GRANT,id);
 const visible=new Set<string>([id]);for(const n of tree.nodes)if(n.parentId&&visible.has(n.parentId))visible.add(n.taskId);
 const granted=!!ctx.env.PACER_WORK_GRANT;
 const nodes=tree.nodes.filter(n=>visible.has(n.taskId)).map(n=>granted?{...n,rootId:id,parentId:n.taskId===id?null:n.parentId,dependencies:n.dependencies.filter(dep=>visible.has(dep))}:n);
 return {...tree,rootId:granted?id:tree.rootId,nodes,totals:workTotals(nodes,workWaitTotals(ctx,nodes.map(n=>n.taskId)))} as ScopedWorkTree;
}
export function scopedWorkEvents(ctx:Ctx,id:string,after:number){const tree=scopedWorkTree(ctx,id),visible=new Set(tree.nodes.map(n=>n.taskId)),events=workEvents(ctx,id,after);return{events:events.filter(e=>visible.has(e.task_id)),next:events.at(-1)?.seq??after,hasMore:events.length===500};}
export async function reviewWork(ctx:Ctx,id:string,accepted:boolean,note?:string,expectRev?:number){
 const startedAt=performance.now(),fresh=()=>({...ctx,now:ctx.now+(performance.now()-startedAt)/1000});
 const work=getWork(ctx,id);if(!work)throw new CoreError("unknown_task","Unknown work");
 return withLock(ctx,`work-review-${work.rootId}`,async()=>{
  if(ctx.env.PACER_WORK_GRANT)requireWorkScope(fresh(),ctx.env.PACER_WORK_GRANT,id,true);
  const task=readTask(ctx,id);if(!task)throw new CoreError("unknown_task","Unknown work");
  if(expectRev===undefined||task.rev!==expectRev)throw new CoreError("conflict","Work revision changed; reload before reviewing");
  if(task.review)throw new CoreError("conflict","Work was already reviewed");
  if(accepted&&pendingChildren(ctx,id).length)throw new CoreError("conflict","Required children must be reviewed first");
  const current=fresh();
  const result=await reviewTask({...current,env:{...current.env,PACER_ROLE:undefined}},id,{verdict:accepted?"accept":"reject",note,expectRev});
  // R3-I4: a merge conflict returns accepted:false with no verdict — do not emit work.reviewed or sync waits.
  if(result.accepted===false&&result.merge)return result;
  recordWorkReview(ctx,id,ctx.env.PACER_WORK_GRANT?"requesting-agent":"human");
  appendWorkEvent(ctx,id,"work.reviewed",{accepted,provenance:ctx.env.PACER_WORK_GRANT?"requesting-agent":"human",note:note?.slice(0,2000)??null});
  syncDependentWaits(ctx,id);
  return result;
 });
}
type RetryWorkInput={expectRev:number;requestId:string;feedback?:string;executor?:string};
type AnswerWorkInput={expectRev:number;requestId:string;text:string};
async function restartWork(ctx:Ctx,id:string,input:RetryWorkInput|AnswerWorkInput,kind:"retry"|"answer",spawn:SpawnRunner):Promise<NonNullable<ReturnType<typeof readTask>>>{
 const startedAt=performance.now();
 if(ctx.env.PACER_WORK_GRANT)requireWorkScope(ctx,ctx.env.PACER_WORK_GRANT,id,true);
 else if(ctx.env.PACER_ROLE==="executor")throw new CoreError("not_allowed","A scoped work grant is required");
 if(!/^[\w.-]{1,128}$/.test(input.requestId))throw new CoreError("invalid_input","A stable request ID of 1–128 letters, digits, dots, dashes or underscores is required");
 if(kind==="answer"&&(!(input as AnswerWorkInput).text||((input as AnswerWorkInput).text.length>2000)))throw new CoreError("invalid_input","Answer must contain 1–2000 characters");
 if(kind==="retry"&&((input as RetryWorkInput).feedback?.length??0)>2000)throw new CoreError("invalid_input","Feedback must contain at most 2000 characters");
 const key=createHash("sha256").update(`${kind}:${input.requestId}`).digest("hex");
 const fingerprint=createHash("sha256").update(JSON.stringify({kind,input})).digest("hex");
 const replayDb=dispatchDatabase(ctx);
 const replay=replayDb.query<{fingerprint:string},[string,string]>("SELECT fingerprint FROM work_retry_requests WHERE task_id=? AND key=?").get(id,key);
 if(replay){if(replay.fingerprint!==fingerprint)throw new CoreError("conflict","Request ID was used for different work");return readTask(ctx,id)!;}
 const lease=beginWorkSync(ctx,{kind:"operation",id,label:"Restarting managed work"});
 try{return await withLock(ctx,`work-retry-${id}`,async()=>{
  const db=dispatchDatabase(ctx);
  if(ctx.env.PACER_WORK_GRANT)requireWorkScope(ctx,ctx.env.PACER_WORK_GRANT,id,true);
  const prior=db.query<{fingerprint:string;attempt:number},[string,string]>("SELECT fingerprint,attempt FROM work_retry_requests WHERE task_id=? AND key=?").get(id,key);
  if(prior){if(prior.fingerprint!==fingerprint)throw new CoreError("conflict","Request ID was used for different work");return readTask(ctx,id)!;}
  const before=readTask(ctx,id),work=getWork(ctx,id);
  if(!before||!work)throw new CoreError("unknown_task","Unknown managed work");
  if(kind === "answer" && directInputAvailable(before)) {
    if(work.options.expiresAt !== undefined && work.options.expiresAt <= ctx.now) throw new CoreError("not_allowed","Work deadline has expired");
    const answered = await answerLiveTask(ctx,id,(input as AnswerWorkInput).text,input.expectRev);
    db.query("INSERT INTO work_retry_requests(task_id,key,fingerprint,attempt) VALUES(?,?,?,?)").run(id,key,fingerprint,before.attempts.length+1);
    return answered;
  }
  const fresh=()=>({...ctx,now:ctx.now+(performance.now()-startedAt)/1000});
  const checkRestart=(transactionCtx:Ctx)=>{
    if(ctx.env.PACER_WORK_GRANT)requireWorkScope(transactionCtx,ctx.env.PACER_WORK_GRANT,id,true);
    const task=readTask(ctx,id)!,current=getWork(ctx,id)!;
   if(task.rev!==input.expectRev)throw new CoreError("conflict","Work revision changed; reload before retrying");
   if(task.archived||!["failed","partial","limit","needs_input","stopped","done"].includes(task.state)||task.review?.accepted||task.state==="done"&&task.review?.accepted!==false)throw new CoreError("conflict","Work is not eligible for another attempt");
   if(task.state==="stopped"&&ctx.env.PACER_WORK_GRANT)throw new CoreError("not_allowed","Only the owner may restart stopped work");
   if(task.runnerPid&&pidAlive(task.runnerPid)||task.childPid&&pidAlive(task.childPid))throw new CoreError("conflict","Previous executor is still active");
   if(task.worktree&&!existsSync(task.worktree))throw new CoreError("conflict","Task worktree is unavailable; restore it before retrying");
   if(current.options.expiresAt!==undefined&&current.options.expiresAt<=transactionCtx.now)throw new CoreError("not_allowed","Work deadline has expired");
   if(task.attempts.length>=(current.options.maxAttempts??3))throw new CoreError("not_allowed","Managed work attempt limit reached");
   if(pendingDependencies(ctx,id).length)throw new CoreError("conflict","Required dependencies have not been reviewed");
   for(let ancestor=current.parentId?getWork(ctx,current.parentId):null;ancestor;ancestor=ancestor.parentId?getWork(ctx,ancestor.parentId):null){if(readTask(ctx,ancestor.taskId)?.state==="stopped")throw new CoreError("not_allowed","A stopped ancestor cannot resume child work");}
   if(kind==="answer"&&(task.state!=="needs_input"||!task.question||task.question.answer!==undefined))throw new CoreError("conflict","Work is not waiting for an answer");
   if(kind==="retry"&&(input as RetryWorkInput).executor)throw new CoreError("invalid_input","Executor overrides are not yet supported for managed retry");
    return {task,current};
  };
  checkRestart(fresh());
  if(before.worktree){
   if(!existsSync(before.worktree))throw new CoreError("conflict","Task worktree is unavailable; restore it before retrying");
   if(realpathSync(before.worktree)!==realpathSync(before.brief.repo)){
    const original=await boundedGitRead(ctx.run,["git","-C",before.brief.repo,"rev-parse","--path-format=absolute","--git-common-dir"],10000);
    const candidate=await boundedGitRead(ctx.run,["git","-C",before.worktree,"rev-parse","--path-format=absolute","--git-common-dir"],10000);
    if(original.code!==0||candidate.code!==0||!original.stdout.trim()||!candidate.stdout.trim()||realpathSync(original.stdout.trim())!==realpathSync(candidate.stdout.trim()))throw new CoreError("conflict","Task worktree no longer belongs to its repository");
   }
  }
  let answerBase:string|undefined;
  if(kind==="answer"){
   const worktree=before.worktree??before.result?.worktree;
   if(worktree){if(!existsSync(worktree))throw new CoreError("conflict","Worktree is unavailable for answering");
    const head=await boundedGitRead(ctx.run,["git","-C",worktree,"rev-parse","--verify","HEAD"],10000);
    if(head.code!==0||!/^[0-9a-f]{40}$/.test(head.stdout.trim()))throw new CoreError("invalid_input","Cannot read the asking executor's worktree HEAD");
    answerBase=head.stdout.trim();}
  }
  const strategy=()=>{try{return loadStrategy(fresh());}catch(error){if(error instanceof MissingStrategyError)return undefined;throw error;}};
  const initialStrategy=strategy();
  const policyKind=work.options.kind??before.kind??null;
  const requested=kind==="answer"?before.result?.executor??before.executor??before.attempts.at(-1)?.executor??before.requestedExecutor:before.requestedExecutor;
  const placement=before.placement?.requested??before.run?.mode??(before.worktree?"new":"auto");
  const checkout=before.worktree??before.result?.worktree;
  const validateConfigured=(candidate:{kind:string|null;requestedExecutor:string|null;placement:string},count:number)=>{
    checkRestart(fresh());validatePendingWorkSync(fresh(),lease);
    if(!count)return; // Missing strategy has the defined EMPTY_PLUGINS/no-policy semantics.
    const current=strategy();if(!current)throw new CoreError("conflict","Policy configuration changed");
    const problems=validateInput(current,{brief:before.brief,repoValidated:true,kind:candidate.kind===policyKind?null:candidate.kind,executor:candidate.requestedExecutor,dispatch:work.options});
    const runner=candidate.requestedExecutor?resolveRunner(current,candidate.requestedExecutor):null;
    if(runner?.enabled===false)problems.push("Executor is disabled");
    if(candidate.requestedExecutor&&executorExclusion(fresh(),current,candidate.requestedExecutor))problems.push("Executor is unavailable");
    if(problems.length)throw new CoreError("not_allowed",problems.join("; "));
    const projects=readProjectStrategies(fresh());
    if(!before.repo&&Object.values(projects.projects).some(project=>project.executors))throw new CoreError("invalid_input","Resolve the managed repository before applying project policies");
    if(before.repo){requirePolicyIdentity(fresh(),before.repo);requireProjectExecutor(projectSnapshot(fresh(),current,before.repo.key).selection,candidate.requestedExecutor);}
    if(candidate.requestedExecutor&&!buildModelInventory(current,[],fresh().now).some(model=>model.runner===candidate.requestedExecutor&&meetsRequirements(model,work.options.requirements)&&(!work.options.model||model.binding.kind==="exact"&&model.binding.id===work.options.model)))throw new CoreError("not_allowed","Executor does not satisfy managed model policy");
  };
  const admission=await prepareCreationAdmission(fresh(),{goal:before.brief.goal,repo:before.brief.repo,kind:policyKind,requestedExecutor:requested??null,placement},{
    taskLock:id,additionalDirectories:checkout?[checkout]:[],eligibleRunnerIds:initialStrategy?Object.keys(initialStrategy.runners):[],allowedPlacements:[placement],
    contextFingerprint:()=>JSON.stringify({task:readTask(ctx,id),work:getWork(ctx,id),root:getWork(ctx,work.rootId),strategy:strategy()??null,projects:readProjectStrategies(fresh())}),
    validateCurrent:validateConfigured,
    validateAmend:candidate=>{try{if(candidate.requestedExecutor!==(requested??null)||candidate.placement!==placement)return false;validateConfigured(candidate,1);return true;}catch{return false;}},
    validateArtifacts:async()=>{
      if(answerBase&&checkout){const head=await boundedGitRead(ctx.run,["git","-C",checkout,"rev-parse","--verify","HEAD"],10000);if(head.code!==0||head.stdout.trim()!==answerBase)throw new CoreError("conflict","Answer worktree HEAD changed during policy admission");}
      if(before.worktree&&realpathSync(before.worktree)!==realpathSync(before.brief.repo)){
        const original=await boundedGitRead(ctx.run,["git","-C",before.brief.repo,"rev-parse","--path-format=absolute","--git-common-dir"],10000);
        const candidate=await boundedGitRead(ctx.run,["git","-C",before.worktree,"rev-parse","--path-format=absolute","--git-common-dir"],10000);
        if(original.code!==0||candidate.code!==0||!original.stdout.trim()||!candidate.stdout.trim()||realpathSync(original.stdout.trim())!==realpathSync(candidate.stdout.trim()))throw new CoreError("conflict","Task worktree no longer belongs to its repository");
      }
    },
  });
  let created=false;
  const updated=await admission.consume(({input:authorized,revalidate})=>db.transaction(()=>{
   revalidate();
   const transactionCtx={...ctx,now:ctx.now+(performance.now()-startedAt)/1000};
   if(ctx.env.PACER_WORK_GRANT)requireWorkScope(transactionCtx,ctx.env.PACER_WORK_GRANT,id,true);
   const existing=db.query<{fingerprint:string},[string,string]>("SELECT fingerprint FROM work_retry_requests WHERE task_id=? AND key=?").get(id,key);
   if(existing){if(existing.fingerprint!==fingerprint)throw new CoreError("conflict","Request ID was used for different work");return readTask(ctx,id)!;}
   const {task,current}=checkRestart(transactionCtx);
   const changedKind=authorized.kind!==policyKind;
   if(changedKind)db.query("UPDATE work_nodes SET options=? WHERE task_id=?").run(boundedJson({...current.options,kind:authorized.kind??undefined}),id);
   const old={state:task.state,result:task.result?.status??null,review:task.review??null,attempts:task.attempts.length};
   db.query("UPDATE work_grants SET revoked=1 WHERE task_id=?").run(id);
   db.query("DELETE FROM work_reservations WHERE task_id=?").run(id);
   const next=updateTask(transactionCtx,id,t=>{
    if(changedKind)t.kind=authorized.kind;
    if(kind==="answer"){
     const text=(input as AnswerWorkInput).text;
     t.brief.qa=[...(t.brief.qa??[]),{q:t.question!.text,a:text}];
     if(answerBase)t.brief.base=answerBase;
     t.requestedExecutor=t.result?.executor??t.executor??t.attempts.at(-1)?.executor??t.requestedExecutor;
    }else if((input as RetryWorkInput).feedback?.trim())t.brief.feedback=[t.brief.feedback,(input as RetryWorkInput).feedback!.trim()].filter(Boolean).join("\n\n");
    t.worktree=t.worktree??t.result?.worktree;
    t.state="queued";t.queue={reason:"waiting_retry",detail:"Restart requested",since:transactionCtx.now,position:1,nextAt:transactionCtx.now};delete t.settledAt;delete t.result;delete t.review;delete t.resolved;delete t.resolutionCheckedAt;delete t.question;delete t.reviewRequest;
    delete t.run;delete t.runnerPid;delete t.childPid;delete t.pendingAttempt;delete t.attemptStartedAt;delete t.progress;delete t.executor;delete t.backend;
   });
   db.query("INSERT INTO work_retry_requests(task_id,key,fingerprint,attempt) VALUES(?,?,?,?)").run(id,key,fingerprint,task.attempts.length+1);
   created=true;
   appendWorkEvent(transactionCtx,id,kind==="answer"?"work.answer_recorded":"work.retry_requested",{attempt:task.attempts.length+1,previous:old,requestIdHash:key});
   return next;
  }).immediate());
  if(!created)return updated;
  try{launchTaskRunner({...ctx,env:{...ctx.env,PACER_WORK_GRANT:undefined,PACER_ROLE:undefined}},id,spawn);}catch(error){appendWorkEvent(ctx,id,"work.launch_deferred",{reason:error instanceof Error?error.message:"Launch failed"});}
  return updated;
 });}finally{finishUnlaunchedWorkSync(ctx,lease);}
}
/** Restart a settled managed root for a policy-admitted message turn. */
export function restartWorkForTurn(ctx: Ctx, id: string, turn: NonNullable<TaskRecord["pendingTurn"]>, spawn: SpawnRunner, o: {expectRev: number; onReset?: () => void}): TaskRecord {
 return withLockSync(ctx, `work-retry-${id}`, () => {
  const own = {...ctx, env: {...withoutPlannerSession(ctx.env), PACER_WORK_GRANT: undefined, PACER_ROLE: undefined}};
  const db = dispatchDatabase(ctx);
  const current = readTask(ctx, id), work = getWork(ctx, id);
   if (!current || !work) throw new CoreError("unknown_task", "Unknown managed work");
   if (current.rev !== o.expectRev) throw new CoreError("conflict", "Work revision changed; reload before continuing");
   if (current.archived || !["done", "failed", "partial", "limit", "needs_input"].includes(current.state) || current.review?.accepted) throw new CoreError("conflict", "Work is not eligible for a message turn");
   if (current.attempts.length >= (work.options.maxAttempts ?? 3)) throw new CoreError("not_allowed", "Managed work attempt limit reached");
   if (work.options.expiresAt !== undefined && work.options.expiresAt <= ctx.now) throw new CoreError("not_allowed", "Work deadline has expired");
   if (pendingDependencies(ctx, id).length) throw new CoreError("conflict", "Required dependencies have not been reviewed");
   if (current.worktree && !existsSync(current.worktree)) throw new CoreError("conflict", "Task worktree is unavailable; restore it before continuing");
   if (current.runnerPid && pidAlive(current.runnerPid) || current.childPid && pidAlive(current.childPid)) throw new CoreError("conflict", "Previous executor is still active");
   db.query("UPDATE work_grants SET revoked=1 WHERE task_id=?").run(id);
   db.query("DELETE FROM work_reservations WHERE task_id=?").run(id);
   const next = updateTask(ctx, id, t => {
    t.pendingTurn = turn; t.requestedExecutor = turn.executor;
    // As in startTurnIfIdle: kept, it would settle this turn as needs_input again and hold what arrives meanwhile.
    if (t.question && t.question.answer === undefined) delete t.question;
    t.worktree = t.worktree ?? t.result?.worktree;
    t.state = "queued"; t.queue = {reason:"waiting_retry",detail:"Message turn requested",since:ctx.now,position:1,nextAt:ctx.now};
    delete t.settledAt; delete t.result; delete t.review; delete t.resolved; delete t.resolutionCheckedAt; delete t.reviewRequest;
    delete t.run; delete t.runnerPid; delete t.childPid; delete t.pendingAttempt; delete t.attemptStartedAt; delete t.progress; delete t.executor; delete t.backend;
   });
   appendWorkEvent(ctx,id,"work.turn_requested",{turn:turn.id,attempt:current.attempts.length+1});
   o.onReset?.();
  try { launchTaskRunner(own, id, spawn); } catch (error) { appendWorkEvent(ctx,id,"work.launch_deferred",{reason:error instanceof Error?error.message:"Launch failed"}); }
  return next;
 });
}
export async function retryWork(ctx:Ctx,id:string,input:RetryWorkInput,spawn:SpawnRunner=spawnRunner){return restartWork(ctx,id,input,"retry",spawn);}
export async function answerWork(ctx:Ctx,id:string,input:AnswerWorkInput,spawn:SpawnRunner=spawnRunner){return restartWork(ctx,id,input,"answer",spawn);}
export function stopWork(ctx:Ctx,id:string,expectRev?:number){
 if(ctx.env.PACER_WORK_GRANT)requireWorkScope(ctx,ctx.env.PACER_WORK_GRANT,id);
 const task=readTask(ctx,id);if(!task)throw new CoreError("unknown_task","Unknown work");if(expectRev!==undefined&&task.rev!==expectRev)throw new CoreError("conflict","Task changed");
 const tree=scopedWorkTree(ctx,id);// A lane waiting on its question can still own a live worker; stopping the work stops that worker too.
 for(const n of tree.nodes)if(n.state!=="archived"&&(!(TERMINAL_STATES as readonly string[]).includes(n.state)||n.state==="needs_input"&&readTask(ctx,n.taskId)?.live))stopTask(ctx,n.taskId);
 return readTask(ctx,id)!;
}
export async function waitWork(ctx:Ctx,id:string,timeout=600){
 const parent=ctx.env.PACER_WORK_GRANT?requireWorkScope(ctx,ctx.env.PACER_WORK_GRANT,id).taskId:null;
 if(parent===id)throw new CoreError("not_allowed","A work item cannot wait for itself");
 if(parent)beginChildWait(ctx,parent);
 try{return await waitTask(ctx,id,timeout);}finally{if(parent)endChildWait({...ctx,now:Date.now()/1000},parent);}
}

/** Every transport, including in-process callers, must pass this gate. */
export function authorizeWorkOperation(ctx:Ctx,name:string,params:unknown):void{
 // The assistant-turn identity comes first and answers for nothing else: `assistant.tool`, for the
 // one turn its grant names, while that grant is live. An unknown, expired or revoked `pag_` is
 // refused here and never falls through to the operator's permissions (spec §2).
 const assistantToken=ctx.env.PACER_ASSISTANT_GRANT;
 if(assistantToken){
  const grant=authorizeAssistantGrant(ctx,assistantToken);
  if(name!=="assistant.tool")throw new CoreError("not_allowed","An assistant grant runs assistant.tool only.");
  const turnId=(params as {turnId?:unknown})?.turnId;
  if(typeof turnId!=="string"||!turnId)throw new CoreError("invalid_input","turnId is required");
  if(turnId!==grant.turnId)throw new CoreError("not_allowed","This assistant grant belongs to another turn.");
  return;
 }
 // The workflow run grant (`prg_`) answers next: only RUN_GRANT_OPS on its own run (API-5b).
 // An unknown, expired or revoked bearer is refused here and never treated as the operator or an executor.
 if(ctx.env.PACER_RUN_GRANT){
  authorizeRunGrantOperation(ctx,name,params);
  return;
 }
 // Orchestrator role without a live prg_ must not fall through to the operator path (M1).
 if(ctx.env.PACER_ROLE==="orchestrator"){
  throw new CoreError("not_allowed","PACER_ROLE=orchestrator requires a live PACER_RUN_GRANT");
 }
 // A presented work grant is checked before any run read. Ambient PACER_TASK_ID
 // cannot authorize a read, or stand in for an expired or mismatched grant.
 if(ctx.env.PACER_WORK_GRANT){
  const caller=authorizeWorkGrant(ctx,ctx.env.PACER_WORK_GRANT);
  const envId=ctx.env.PACER_TASK_ID;
  if(typeof envId==="string"&&envId&&envId!==caller.taskId)throw new CoreError("not_allowed","Credential does not match the task identity");
 }
 // An enforcement credential is verified before a run read. It is not a bypass
 // for a stale task id, and it does not widen the step-self operations below.
 if(isRunReadOp(name)&&ctx.env.PACER_ENFORCEMENT_TOKEN){
  const enf=authorizeEnforcementToken(ctx,ctx.env.PACER_ENFORCEMENT_TOKEN);
  const envId=ctx.env.PACER_TASK_ID;
  if(typeof envId==="string"&&envId&&envId!==enf.taskId)throw new CoreError("not_allowed","Credential does not match the task identity");
 }
 // Resolved run participants may read run state even when a work grant would
 // otherwise refuse the operation. The handler checks the target and redacts.
 // The principal is the verified credential when one is present (callerRunParticipant).
 if(isRunReadOp(name)&&callerRunParticipant(ctx))return;
 // A step worker reports on its own step with its attempt credential (ADR 0029 decision 10). Anything
 // that does not verify falls through to the refusals below.
 if(STEP_SELF_OPS.includes(name)){
  const step=verifiedStepWorker(ctx);
  if(step){
   if(name==="question.ask"&&!questionStaysOnStep(step,params))throw new CoreError("not_allowed","A step worker may ask only about its own step");
   return;
  }
 }
 if(ctx.env.PACER_ENFORCEMENT_TOKEN){
  if(name!=="dispatch.enforcement.denied")throw new CoreError("not_allowed","Enforcement identity only reports a native child denial");
  return;
 }
 if(name==="dispatch.enforcement.denied")throw new CoreError("not_allowed","An enforcement identity is required");
 if(name==="task.review"&&isExecutorSession(ctx))assertExecutorTaskReview(ctx,params);
 const token=ctx.env.PACER_WORK_GRANT;if(!token){if(ctx.env.PACER_ROLE==="executor"&&name.startsWith("dispatch."))throw new CoreError("not_allowed","A scoped work grant is required");return;}
 if(["msg.send","msg.inbox","msg.wait","msg.log","msg.read","msg.close","msg.policy","tree.status","liveness.status"].includes(name)){authorizeWorkGrant(ctx,token);return;}
 // Design canvas: the operations limit the caller to its own worktree's projects and views. Never comment.add or comment.send.
 if(["canvas.project.open","canvas.project.create","canvas.project.get","canvas.board.list","canvas.board.get","canvas.board.set","canvas.board.report","canvas.board.screenshot","canvas.finding.list","canvas.check.run","canvas.attach","canvas.detach","canvas.comment.list","canvas.comment.reply","canvas.comment.setState","canvas.comment.wait"].includes(name)){authorizeWorkGrant(ctx,token);return;}
 // Plugin tools and commands: the operations derive the executor from this grant (ops-plugin-tools.ts). Never plugin.tool.allow.
 if(["plugin.tool.list","plugin.tool.call","plugin.command.run"].includes(name)){authorizeWorkGrant(ctx,token);return;}
 const caller=authorizeWorkGrant(ctx,token);
 const allowed=["dispatch.child","dispatch.tree","dispatch.events","dispatch.wait","dispatch.review","dispatch.retry","dispatch.answer","dispatch.stop","task.get","task.wait","task.log","task.diff","task.review"];
 if(!allowed.includes(name))throw new CoreError("not_allowed","Operation is not allowed by this work grant");
 if(name==="dispatch.child")return;
 const id=(params as {id?:unknown})?.id;if(typeof id!=="string")throw new CoreError("invalid_input","Task id is required");
 requireWorkScope(ctx,token,id,["dispatch.review","dispatch.retry","dispatch.answer","task.review"].includes(name));void caller;
}

/** F4: an executor may accept or reject only a child within its own valid work grant; never its own task. */
function assertExecutorTaskReview(ctx: Ctx, params: unknown): void {
 const p = (params as { verdict?: unknown; id?: unknown }) ?? {};
 if (p.verdict === "send_back" || p.verdict === "retry") throw new CoreError("not_allowed", TASK_REVIEW_VARIANTS_REFUSAL);
 const token = ctx.env.PACER_WORK_GRANT, id = p.id;
 if (!token || typeof id !== "string" || !id) throw new CoreError("not_allowed", TASK_REVIEW_REFUSAL);
 try { requireWorkScope(ctx, token, id, true); } catch { throw new CoreError("not_allowed", TASK_REVIEW_REFUSAL); }
}
