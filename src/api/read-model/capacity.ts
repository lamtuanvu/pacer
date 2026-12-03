import { addAgentSessionSlots } from "../../session/agents-state";
import { accountEvidenceScope } from "../../evidence/scope";
import { eligibilityPresentation } from "../../view-model/eligibility";
import type { Ctx, UsageState } from "../../types";
import { slotLimit, slotBlock, type SlotUse } from "../../engine/slots";
import { readRunnerCheck } from "../../core/runner-check";
import { listJobs } from "../../jobs/registry";
import { accountAuthFailure } from "../../usage/auth";
import { redactEndpointError } from "../../endpoints/state";
import type { Status } from "../../engine/status";
import type { Strategy } from "../../config/strategy";
import { parseRunnerId, resolveRunner, orderedExecutorIds } from "../../config/runner-id";
import { executorsFor } from "../../engine/rank";
import { bindingWindow } from "../../engine/verdict";
import { verdictWords } from "../../view-model/panel";
import type { AccountSummary, ApiTask, ExecutorRow, PlannerMeter } from "./types";

/** The record's quoted window; derived row fields read it so a row cannot disagree with it. */
function recordBinding(record: UsageState | undefined): import("../../engine/verdict").WindowStatus | null {
  return record ? bindingWindow(record.windows) : null;
}

export function buildExecutors(st: Status,s: Strategy,tasks: Pick<ApiTask, "state" | "executor" | "host" | "updatedAt">[],now: number,ctx?: Ctx): ExecutorRow[] {
 const use:SlotUse={byExecutor:{},byHost:{},local:0};
 for(const t of tasks.filter(t=>t.state==="running")){
  if(t.executor)use.byExecutor[t.executor]=(use.byExecutor[t.executor]??0)+1;
  const host=t.host??(t.executor?resolveRunner(s,t.executor)?.host:null);
  if(host)use.byHost[host]=(use.byHost[host]??0)+1;else use.local++;
 }
 if(ctx)addAgentSessionSlots(ctx,use);
 const jobs=ctx?listJobs(ctx):[];
 const planner=resolveRunner(s,st.planner)?.id??st.planner;
 const order=[...new Set([...(planner?[planner]:[]),...orderedExecutorIds(s)])];
 const rows:ExecutorRow[]=order.map((id,index)=>{
  const r=resolveRunner(s,id),p=st.providers.find(p=>p.id===id),account=r?.account??p?.account??parseRunnerId(id)?.account??"";
  const record=p?.usageState,recordWindow=recordBinding(record);
  const host=r?.host??null,used=use.byExecutor[id]??0,max=slotLimit(s,id).executor;
  const limits=slotLimit(s,id), shared=limits.host ?? limits.local;
  const limitedBy=shared !== null && max > shared ? (host ? "host" as const : "machine" as const) : undefined;
  const enabled=r?.enabled!==false,lastCheck=ctx?readRunnerCheck(ctx,id):null,block=slotBlock(s,id,use);
  const recentFailures=tasks.filter(t=>t.executor===id&&t.state==="failed"&&t.updatedAt>=now-86400).length;
  let state:ExecutorRow["state"]="ready",reason:string|undefined;
  if(!enabled){state="disabled";reason="disabled";}
  else if(jobs.some(j=>j.kind==="runner.check"&&j.target===id&&j.state==="running")){state="checking";}
  else if(p?.blockedReason){state="blocked";reason=p.blockedReason;}
  else if(p?.brokenReason || p?.unavailableReason || p?.installed===false){state="down";reason=p.brokenReason??p.unavailableReason??"not installed";}
  else if(p?.signedOutReason){state="down";reason=p.signedOutReason;}
  else if(p?.eligibility?.state==="ineligible"){state=p.eligibility.budget==="exhausted"?"exhausted":"down";reason=eligibilityPresentation(p.eligibility,now).detail;}
  else if(!p?.eligibility&&p?.verdict==="EXHAUSTED"){state="exhausted";}
  else if(lastCheck?.passed===false){state="failing";reason=lastCheck.detail;}
  else if(recentFailures>=2){state="failing";reason=`${recentFailures} recent failures`;}
  else if(block){state="full";reason=block;}
  else if(used>0)state="busy";
  // Routing keeps a not-tested endpoint (endpoint spec §5); show that it is unproven instead of Ready.
  const untested=state==="ready"&&p?.endpointNotTested===true;
  if(untested)reason="not tested — run a check";
  if(reason)reason=redactEndpointError(reason).replace(/[A-Z0-9._%+-]+@[A-Z0-9.-]+\.[A-Z]{2,}/gi,"[redacted]");
  const places=[...new Set(Object.values(s.runners).filter(other=>other.account===account).map(other=>other.host??"this Mac"))].sort((a,b)=>a==="this Mac"?-1:b==="this Mac"?1:a.localeCompare(b)).join(" + ")||"this Mac";
  const tones:Record<ExecutorRow["state"],ExecutorRow["tone"]>={ready:"good",busy:"info",full:"info",failing:"warn",down:"bad",exhausted:"bad",blocked:"muted",disabled:"muted",checking:"info"};
  const assessment=eligibilityPresentation(p?.eligibility,now);
  return {...(p?.eligibility?{eligibility:p.eligibility,stale:record?record.freshness==="historical":p.stale}:{}),id,agent:r?.agent??p?.agent??parseRunnerId(id)?.agent??id,account,host,model:r?.model??null,rank:id===planner?"planner":index,enabled,state,tone:p?.eligibility?.state==="uncertain"?"warn":tones[state],sub:reason??(!p?.eligibility?`${verdictWords(p?.verdict??"UNKNOWN")} · ${places}`:`${assessment.label} · ${assessment.detail}${assessment.age?` · ${assessment.age}`:""} · ${places}`),...(reason?{reason}:{}),usedPct:record?record.figure?.usedPct??null:p?.binding?.usedPct??null,pacePct:record?recordWindow?.pace??null:p?.binding?.pace??null,...(p?.usage==="unmetered"?{paceReason:"unmetered"}:!p?.binding?{paceReason:"no limit reported"}:{}),slots:{used,max},...(limitedBy?{limitedBy}:{}),...(untested?{untested:true as const}:{}),...(record?{usageState:record}:{}),lastCheck:lastCheck?{...lastCheck,detail:redactEndpointError(lastCheck.detail).replace(/[A-Z0-9._%+-]+@[A-Z0-9.-]+\.[A-Z]{2,}/gi,"[redacted]")}:null,recentFailures,next:false};
 });
 const next=st.executors.ranked.find(e=>rows.some(r=>r.id===e.id&&r.eligibility?.state!=="ineligible"&&["ready","busy","failing"].includes(r.state)));
 if(next)rows.find(r=>r.id===next.id)!.next=true;
 return rows;
}
/**
 * Sign-in comes from the status, which applies the shared local sign-in check
 * (usage/signin.ts) to each local, non-planner runner, so an account and its
 * executors never disagree. Endpoints have no sign-in (null). Planner-only and
 * remote-only accounts are not checked locally: false after a recorded
 * authentication failure, otherwise null.
 */
function signedIn(st: Status,s: Strategy,name: string,failures: Record<string,number>): boolean|null {
 if(s.accounts[name]?.kind==="endpoint")return null;
 const checked=Object.values(s.runners).filter(r=>r.account===name&&r.host===null&&!(r.agent===s.planner.agent&&r.account===s.planner.account)).map(r=>st.providers.find(p=>p.id===r.id||p.id===r.name)).filter(p=>!!p);
 if(checked.some(p=>p.signedOutReason))return false;
 if(checked.some(p => p.cliSignedIn === null))return null;
 if(checked.length)return true;
 // Remote-only and planner-only accounts keep a recorded authentication failure.
 return Object.hasOwn(failures,name)?false:null;
}
export function buildAccounts(st: Status,s: Strategy,ctx?: Ctx): AccountSummary[] {
 const failures=ctx?Object.fromEntries(Object.values(s.accounts).filter(a=>accountAuthFailure(ctx,accountEvidenceScope(a,s.hosts))).map(a=>[a.name,ctx.now])):{};
 return Object.values(s.accounts).map(a=>{
  const runners=Object.values(s.runners).filter(r=>r.account===a.name),p=st.providers.find(p=>p.account===a.name||runners.some(r=>r.id===p.id)),status=st.accounts?.find(row=>row.name===a.name);
  const record=status?.usageState,window=recordBinding(record);
  const row={...(status?.eligibility?{eligibility:status.eligibility}:{}),stale:record?record.freshness==="historical":status?.stale??p?.stale??true,capturedAt:status?.capturedAt??null,name:a.name,agent:runners[0]?.agent??a.kind,source:a.source,
   usedPct:record?record.figure?.usedPct??null:status?.usedPct??p?.binding?.usedPct??null,
   pacePct:record?window?.pace??null:status?.pacePct??p?.binding?.pace??null,
   window:record?record.figure?.window??null:status?.window??p?.binding?.name??null,
   resetsAt:record?record.figure?.resetsAt??null:status?.resetsAt??p?.binding?.resetsAt??null,
   verdict:record?.verdict??status?.verdict??p?.verdict??"UNKNOWN",signedIn:signedIn(st,s,a.name,failures),executors:runners.map(r=>r.id),spendUsdWeek:record?record.spend?.usdWeek??null:status?.spendUsd??null,capUsdWeek:a.weeklyUsd};
  return record?{...row,usageState:record}:row;
 });
}
export function buildPlanner(st: Status): PlannerMeter | null {
 if(!st.planner)return null;
 const p=st.providers.find(p=>p.id===st.planner),record=p?.usageState,b=record?recordBinding(record):p?.binding??null;
 // The meter reads the runner record's verdict (ADR 0030); without a record, the provider's.
 const plannerVerdict=record?.verdict??p?.verdict??"UNKNOWN";
 const known=!!b&&plannerVerdict!=="UNKNOWN";
 const verdict:PlannerMeter["verdict"]=!known?"unknown":({BEHIND:"behind",EXPIRING:"behind",ON_PACE:"on_pace",OK:"on_pace",UNMETERED:"on_pace",AHEAD:"ahead",NEAR_LIMIT:"ahead",EXHAUSTED:"out"} as Record<string,PlannerMeter["verdict"]>)[plannerVerdict]??"unknown";
 // The row quotes the record's figure, not its binding window (ADR 0030).
 const usedPct=known?record?record.figure?.usedPct??null:b!.usedPct:null,pacePct=known?b!.pace??null:null,deltaPts=usedPct!==null&&pacePct!==null?Math.round(usedPct-pacePct):null;
 let advice="No usage reading for the planner yet.";
 if(verdict==="behind"&&deltaPts!==null)advice=`${-deltaPts} pts under pace — spend it.`;
 if(verdict==="on_pace")advice="On pace.";
 if(verdict==="ahead"&&deltaPts!==null)advice=`${deltaPts} pts ahead of pace — delegate more.`;
 const outResets=known?record?record.figure?.resetsAt??null:b!.resetsAt:null;
 if(verdict==="out"&&outResets!=null){const d=new Date(outResets*1000);advice=`Out of quota — back ${["Sun","Mon","Tue","Wed","Thu","Fri","Sat"][d.getDay()]} ${String(d.getHours()).padStart(2,"0")}:${String(d.getMinutes()).padStart(2,"0")}.`;}
 return {...(p?.eligibility?{eligibility:p.eligibility}:{}),runner:st.planner,agent:p?.agent??parseRunnerId(st.planner)?.agent??st.planner,usedPct,pacePct,deltaPts,verdict,activeHoursLeft:known?b!.activeHoursLeft??null:null,resetsAt:known?outResets:null,window:known?record?record.figure?.window??null:b!.name:null,stale:record?record.freshness==="historical":p?.stale??false,advice,mode:st.mode,...(st.modeHold?{modeHeldUntil:st.modeHold.until}:{}),...(record?{usageState:record}:{})};
}
