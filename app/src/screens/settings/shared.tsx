import { PageColumns } from "../../ds/Page";
import { budgetResourceRevision } from "../../data/budget-revision";
import { displayPath, settingsText } from "./presentation";
import { useNotifications } from "../../data/notification-context";
import { Alert } from "../../ds/Alert";
import { createContext } from 'preact';
import { jobKindCopy, jobStateCopy } from "../../../../src/view-model/copy";
import { SegmentedControl, Skeleton, EmptyState, TextRow } from "../../ds/Patterns";
export { Field } from "../../ds/Controls";
import { clock } from "../../../../src/view-model/time";
import { settingsMigrationMessage } from "../../../../src/view-model/feedback";
import { SectionHeading } from "../../ds/SectionHeading";
import { useContext, useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import type { ComponentChildren } from 'preact';
import type { Job } from '../../../../src/api/read-model/types';
import type { BrowserApi } from '../../data/api';
import { isConnectingError } from '../../data/api';
import { useActions } from "../../data/action-context";
import { Button } from "../../ds/Button";
import { ErrorMessage, useTaskContext } from "../task-shared";
import { withQuery, type RouteQuery } from "../../router";
import { FrameSlot, PageHead, useFrame } from "../../shell/slots";
import styles from './settings.css' with {type:'text'};
const styledDocuments = new WeakSet<Document>();
/** Constructed sheets keep these standalone screens compatible with the app's strict style CSP. */
export function useSettingsStyles() {
 useEffect(()=>{if(styledDocuments.has(document))return;const sheet=new CSSStyleSheet();sheet.replaceSync(styles);document.adoptedStyleSheets=[...document.adoptedStyleSheets,sheet];styledDocuments.add(document);},[]);
}
export function latestJob(event:Job|undefined,polled:Job|undefined):Job|undefined {
 if(event&&event.state!=='running')return event;
 return polled??event;
}
export const SettingsPageContext = createContext<string | null>(null);
/** The route's repo and scope, so links between settings pages keep them. */
export const SettingsQueryContext = createContext<RouteQuery>({ repo: null, scope: null });
export function useScoped() { const query = useContext(SettingsQueryContext); return (href: string) => withQuery(href, query); }

export function Section({id,title,detail,actions,children,step}:{id:string;title:string;detail?:string;actions?:ComponentChildren;children:ComponentChildren;step?:number}) {
 useSettingsStyles();
 const page = useContext(SettingsPageContext) === id;
 if (step !== undefined) return <section aria-label={title} id={id} className="pc-settings-step"><span className="pc-settings-step__number" aria-hidden="true">{step}</span><div className="pc-settings-step__body"><div className="pc-settings-step__heading"><h2>{title}</h2>{detail && <p>{detail}</p>}{actions}</div>{children}</div></section>;
 return <section aria-label={title} id={id} className="u3-section">{(!page || detail || actions) && <div className="u3-heading"><div>{!page && <SectionHeading>{title}</SectionHeading>}{detail&&<p>{detail}</p>}</div><div className="u3-actions">{actions}</div></div>}{children}</section>;
}
/** Board page heading and block rhythm shared by the Slice 6b editors. */
export function SettingsBoard({id,title,caption,actions,children,aside}:{id:string;title:string;caption:string;actions?:ComponentChildren;children:ComponentChildren;aside?:ComponentChildren}) {
 useSettingsStyles();
 const frame = useFrame();
 // Open the shell inspector only while an executor detail is selected; close it again when the selection clears.
 useLayoutEffect(() => {
  const details = frame?.details;
  if (!details) return;
  if (!!aside !== details.open) details.toggle();
 }, [aside ? true : false, frame?.details?.open]);
 const board = <section id={id} aria-label={title} className="pc-settings-board u3-settings-board">
  {children}
 </section>;
 return <><PageHead><header className="pc-settings-board__header u3-board-header"><h1>{title}</h1><p>{caption}</p>{actions&&<div className="u3-actions u3-board-actions">{actions}</div>}</header></PageHead>
 <FrameSlot name="right">{aside}</FrameSlot>
 {aside && frame?.inline ? <PageColumns layout="agents" main={board} aside={aside}/> : board}</>;
}
export function resourceRevision(op: string, invalidations: Record<string, number>): string {
 const budget = budgetResourceRevision(op, invalidations);
 if (budget !== undefined) return budget;
 // update.check itself publishes an update event; reacting to it creates a request loop. Message threads have their own counters.
 return JSON.stringify(Object.entries(invalidations).filter(([area]) => !area.startsWith("msg:")).filter(([area]) => op.startsWith("plugin.") ? (op.startsWith("plugin.ui.") ? ["plugin", "plugins", "plugin-ui"] : ["plugin", "plugins"]).includes(area) : area !== "plugin" && area !== "plugin-ui" && (op !== "update.check" || area !== "update")));
}
/** `enabled: false` reads nothing, for a resource whose subject does not exist yet. */
export function useResource<T>(op:string,params:unknown={},initial?:T,enabled=true) {
 useSettingsStyles();
 const {api,state}=useTaskContext();const [data,setData]=useState(initial),[error,setError]=useState<unknown>(),[loading,setLoading]=useState(initial===undefined),[refreshing,setRefreshing]=useState(false),[revision,reload]=useState(0);
 const generation=useRef(0);
 const loadedKey=useRef<string>();
 const dataRef=useRef(data);
 useEffect(()=>{dataRef.current=data;},[data]);
 const serialized=JSON.stringify(params),invalidations=budgetResourceRevision(op,state.invalidations,state.snapshot?.accounts) ?? resourceRevision(op,state.invalidations);
 // A change of op or params is a new resource, not a background refresh of the old key's data.
 const key=JSON.stringify([op,serialized]);
 useEffect(()=>{if(!enabled){setLoading(false);return;}let active=true;const ticket=++generation.current;const keyChanged=loadedKey.current!==undefined&&loadedKey.current!==key;loadedKey.current=key;const initialLoad=keyChanged||dataRef.current===undefined;if(initialLoad){setData(undefined);setLoading(true);setRefreshing(false);}else{setRefreshing(true);}setError(undefined);void api.call<T>(op,JSON.parse(serialized)).then(r=>{if(active&&ticket===generation.current)setData(r);},e=>{if(active&&ticket===generation.current)setError(e);}).finally(()=>{if(active&&ticket===generation.current){setLoading(false);setRefreshing(false);}});return()=>{active=false;};},[api,op,serialized,revision,invalidations,state.connected,enabled]);
 return {data,error,loading,refreshing,setData:(next:T)=>{generation.current++;setLoading(false);setRefreshing(false);setData(next);},reload:()=>reload(v=>v+1)};
}
export function ResourceState({resource,empty,children}:{resource:{data:unknown;loading:boolean;error:unknown;reload:()=>void};empty?:string;children:ComponentChildren}) {
 if(resource.error)return <><ErrorMessage error={resource.error}/><Button onClick={resource.reload}>Try again</Button></>;
 if(resource.data===undefined)return resource.loading?<Skeleton layout="settings"/>:<EmptyState title="No data available."/>;
 if(Array.isArray(resource.data)&&resource.data.length===0)return <EmptyState title={empty??'Nothing here yet.'}/>;
 return <>{children}</>;
}
export interface OperationResult {data:unknown;message:string;hint?:string;command?:string;job?:Job;jobId?:string;path?:string;undo?:string;warning?:string}
export async function performOperation(call:BrowserApi['call'],op:string,params:unknown):Promise<OperationResult> {
 const data=await call<unknown>(op,params),r=(data&&typeof data==='object'?data:{}) as Record<string,unknown>;
 const candidate=(r.job??(r.steps&&r.id?r:undefined)) as Job|string|undefined;
 return {data,path:typeof r.path==='string'?r.path:undefined,undo:typeof r.undo==='string'?r.undo:undefined,message:typeof r.message==='string'?settingsText(r.message):typeof r.opened==='boolean'?r.opened?'Opened in terminal.':'Run this command in a terminal.':candidate?'Check progress below.':'Saved.',hint:typeof r.hint==='string'?settingsText(r.hint):r.migrated?settingsMigrationMessage:undefined,command:typeof r.command==='string'?r.command:undefined,warning:typeof r.warning==='string'?settingsText(r.warning):undefined,...(typeof candidate==='string'?{jobId:candidate}:candidate?{job:candidate,jobId:candidate.id}:{})};
}
export function shouldNotifySuccess(result: OperationResult, enabled = true): boolean {
 return !result.jobId && !result.warning && enabled;
}
export function useOperation(onDone?:()=>void, options: {notifySuccess?: boolean; notifyJob?: boolean} = {}) {
 const notifications=useNotifications();
 const runner=useActions();
 const {api,state}=useTaskContext(),[busy,setBusy]=useState(false),[error,setError]=useState<unknown>(),[result,setResult]=useState<OperationResult>();const pending=useRef(false);
 const jobId=result?.jobId, eventJob=jobId?state.jobs[jobId]:undefined;
 const job=latestJob(eventJob,result?.job);
 const completed=useRef<string>();const pollFailed=useRef(false);
 useEffect(()=>{if(job&&job.state!=='running'&&pollFailed.current){pollFailed.current=false;setError(undefined);}if(!jobId||job&&job.state!=='running')return;let active=true;let timer:ReturnType<typeof setTimeout>;
 // A job that restarts the service (update.apply) is unreachable for a while; poll again once pacer is back, and clear a failed poll when one succeeds.
 if(!state.connected)return;
 const poll=async()=>{try{const current=await api.call<Job>('job.get',{id:jobId});if(active){setResult(r=>r?{...r,job:current}:r);if(pollFailed.current){pollFailed.current=false;setError(undefined);}}}catch(e){if(active){pollFailed.current=true;setError(isConnectingError(e)?undefined:e);}}if(active)timer=setTimeout(poll,1500);};void poll();return()=>{active=false;clearTimeout(timer);};},[api,jobId,job?.state,state.connected]);
 useEffect(()=>{if(job&&job.state!=='running'&&completed.current!==job.id){completed.current=job.id;if(options.notifyJob!==false)notifications?.notify({key:`job:${job.id}`,tone:job.state==='passed'?'success':'error',title:job.state==='passed'?'Check completed':'Check needs attention',message:job.error?.message ? settingsText(job.error.message) : undefined});onDone?.();}},[job]);
 async function run(op:string,params:unknown,done?:(data:any)=>void) {
  if(pending.current)return;pending.current=true;setBusy(true);setError(undefined);setResult(undefined);
  try{const r=await performOperation(async <T,>(operation:string,payload:unknown)=>{
   const key=`settings:${operation}:${JSON.stringify(payload)}`;
   const outcome=await runner.run(key,{label:operation,op:operation,params:payload as Record<string,unknown>});
   if(outcome.status==='error'||outcome.status==='handled')throw new Error(outcome.message+('hint' in outcome&&outcome.hint?` · ${outcome.hint}`:''));
   return runner.result(key) as T;
  },op,params);setResult(r);if(shouldNotifySuccess(r, options.notifySuccess !== false))notifications?.notify({key:`settings:${op}`,tone:"success",title:r.message==="Saved."?"Changes saved":r.message});await done?.(r.data);if(!r.jobId)onDone?.();return r;}
  catch(e){setError(new Error(settingsText(e instanceof Error ? e.message : String(e))));}finally{pending.current=false;setBusy(false);}
 }
 return {unavailable:runner?.unavailable?.(),busy:busy||job?.state==='running',error,result,job,run,clear:()=>{setError(undefined);setResult(undefined);}};
}
export function JobProgress({job}:{job:Job}) {
 return <div className="u3-progress" role="status" aria-live="polite"><TextRow label="Check progress" value={jobKindCopy(job.kind)} meta={jobStateCopy(job.state)} /><ul>{job.steps.map((step,i)=><li key={i}><span className={`u3-status u3-status--${step.state}`}>{jobStateCopy(step.state)}</span> {settingsText(step.name)}{step.detail&&<span className="u3-muted"> · {settingsText(step.detail)}</span>}</li>)}</ul>{job.error&&<Alert tone="error" title={settingsText(job.error.message)} announce={false}>{job.error.hint ? settingsText(job.error.hint) : undefined}</Alert>}</div>;
}
export function Feedback({action}:{action:ReturnType<typeof useOperation>}) {
 const notifications=useNotifications();
 return <div className="u3-feedback">{action.unavailable&&<p className="muted">{action.unavailable}</p>}<ErrorMessage error={action.error}/>{action.result&&<>{!notifications&&!action.job&&!action.result.warning&&<span>{settingsText(action.result.message)}</span>}{action.result.warning&&<Alert tone="warning" title={settingsText(action.result.warning)}/>}{action.result.hint&&<p>{settingsText(action.result.hint)}</p>}{action.result.command&&<Button size="sm" onClick={() => void navigator.clipboard.writeText(action.result!.command!)}>Copy terminal instructions</Button>}{action.result.path&&<p>Path: <code>{displayPath(action.result.path)}</code></p>}{action.result.undo&&<p>You can disconnect this integration from Settings.</p>}</>}{action.job&&<JobProgress job={action.job}/>}</div>;
}
export function Segment(props:{variant?:"board";label:string;value:string;options:{value:string;label:string}[];onChange:(value:string)=>void;disabled?:boolean}) {return <SegmentedControl {...props}/>;}
export const words=(value:string)=>value.replaceAll('_',' ');
export const time=(value:number|null)=>value===null?'Not checked':clock(value,Date.now()/1000);
/** Keep host jobs visible after navigation or a service reconnect. */
export function JobList({target,onComplete}:{target:string;onComplete:()=>void}) {
 const {state}=useTaskContext(),query=useResource<Job[]>('job.list',{target});
 const jobs=new Map((query.data??[]).map(job=>[job.id,job]));
 for(const event of Object.values(state.jobs))if(event.target===target)jobs.set(event.id,latestJob(event,jobs.get(event.id))!);
 const running=[...jobs.values()].some(job=>job.state==='running'),signature=[...jobs.values()].filter(job=>job.state!=='running').map(job=>`${job.id}:${job.state}`).join('|');
 const trackedJobSignature=[...jobs.values()].map(job=>`${job.id}:${job.state}:${job.endedAt ?? 0}:${job.steps.map(step=>`${step.name}:${step.state}:${step.detail ?? ""}`).join(",")}`).join('|');
 const last=useRef('');
 // The initial useResource read covers the jobs visible on mount; only later job changes reload.
 const lastTracked=useRef('');
 useEffect(()=>{if(signature&&last.current!==signature){last.current=signature;onComplete();}},[signature]);
 useEffect(()=>{if(!running||!trackedJobSignature)return;if(!lastTracked.current){lastTracked.current=trackedJobSignature;return;}if(lastTracked.current===trackedJobSignature)return;lastTracked.current=trackedJobSignature;query.reload();},[trackedJobSignature,running]);
  useEffect(()=>{ if(!running)return; const timer=setInterval(()=>{ if (typeof document !== "undefined" && document.visibilityState !== "visible") return; query.reload(); },30000); return()=>clearInterval(timer); },[running]);
 return <><ErrorMessage error={query.error}/>{[...jobs.values()].sort((a,b)=>b.startedAt-a.startedAt).slice(0,3).map(job=><JobProgress key={job.id} job={job}/>)}</>;
}

/** Let the tooltip dismiss first, then keep Escape from leaving Settings. */
export function containTooltipEscape(event: Pick<KeyboardEvent, "key" | "preventDefault" | "stopPropagation">) {
  if (event.key === "Escape") { event.preventDefault(); event.stopPropagation(); }
}
