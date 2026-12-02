import { useWorkspaceKey, useWorkspaceState, useViewActive } from '../../workspace/state';
import type { ComponentChildren } from "preact";
import { useEffect, useRef, useState } from "preact/hooks";
import type { TaskDetail } from '../../../../src/core/task-detail';
import type { SessionInfo } from '../../../../src/session/service';
import { reasonCopy, sessionTime } from "../../../../src/view-model/copy";
import { markAgent } from "../../../../src/view-model/agents";
import { taskStatus } from "../../../../src/view-model/words";
import { useDialogs } from "../../ds/useDialogs";
import { keys } from "../../keys/instance";
import { useActions } from "../../data/action-context";
import { useFrame } from "../../shell/slots";
import { useQuery, useSessionLiveReread, useTaskContext } from "../task-shared";
import { handBackSession, takeoverSession, type TakeoverState } from "./takeover";
import { sessionChangeText, sessionDetail } from "./controller";
import { Session } from "./Session";
import { Conversation, type SessionSlots } from "./Conversation";
import { SessionPanel, SessionHeader, SessionFiles, SessionWorkspace, SessionInsights, WorktreeChanges, type SessionPanelTab, type TaskDiff } from "./SessionPanel";
import { Button } from "../../ds/Button";
import { SectionHeading } from "../../ds/SectionHeading";
import { parseDiff } from "../../model/diff";
import { changeConversation } from "../../model/conversation";
import type { Action } from './types';
import { LazyThread } from "./LazyThread";
import { livenessNotice, type LivenessInput } from "../../model/thread";
import { messageQuestion } from '../../model/task-answer';
import { isConnectingError } from '../../data/api';
import { takesMessages } from '../../../../src/view-model/words';

/** A task's session: the terminal in the page, its facts and End session in the title bar, Changes and Details in the right panel. */
export function SessionRoute({id, result, work, tab}:{id:string; result?:ComponentChildren; work?:ComponentChildren; tab?:SessionPanelTab}) {
 const {state,api}=useTaskContext(),runner=useActions(),frame=useFrame();
 const [panelTab,setPanelTab]=useWorkspaceState<SessionPanelTab>(useWorkspaceKey(id),'rightTab',tab??'details');
 const visible=useViewActive();
 useEffect(()=>{if(visible&&tab)setPanelTab(tab);},[visible,tab]);
 const dialogs=useDialogs();
 const [shortcutError,setShortcutError]=useState('');
 const [endBusy,setEndBusy]=useState(false);
 const [takeoverBusy,setTakeoverBusy]=useState(false),[takeoverStarting,setTakeoverStarting]=useState(false),[takeoverError,setTakeoverError]=useState(''),[takeRequested,setTakeRequested]=useState(false);
 const takeoverState=useRef<TakeoverState>(),takeoverAbort=useRef<AbortController>();
 const task=useQuery<TaskDetail>('task.get',{id}),session=useQuery<SessionInfo>('task.session',{id}),diff=useQuery<TaskDiff>('task.diff',{id});
 const onSessionLive=useSessionLiveReread(session);
 const takeOver=async(initial?:TakeoverState)=>{
  if(takeoverAbort.current)return;
  const abort=new AbortController();takeoverAbort.current=abort;
  setTakeoverBusy(true);setTakeoverError('');
  try{
   await takeoverSession({id,call:api.call.bind(api),state:initial??takeoverState.current,signal:abort.signal,
    starting:()=>{takeoverState.current='starting';setTakeoverStarting(true);},
    ready:info=>{session.setData(info);setTakeRequested(true);takeoverState.current='driving';}});
   if(!abort.signal.aborted){task.reload();session.reload();}
  }catch(error){if(!abort.signal.aborted)setTakeoverError(message(error)??'Takeover failed');}
  finally{if(!abort.signal.aborted){setTakeoverBusy(false);setTakeoverStarting(false);takeoverAbort.current=undefined;}}
 };
 useEffect(()=>{
  if(!visible)return;
  const pending=new URLSearchParams(location.hash.split('?')[1]).get('takeover');
  if(pending==='starting'||pending==='driving'){
   history.replaceState(null,'',location.href.replace(/([?&])takeover=(starting|driving)(&?)/,(_,before,_state,after)=>after?before:''));
   void takeOver(pending);
  }
  return ()=>{takeoverAbort.current?.abort();};
 },[id,visible]);
 const invoke=async(action:Action)=>{
  const confirmation=runner.needsConfirm(action);
  if(confirmation&&!await dialogs.confirm(confirmation,action.label,action.label))return;
  let currentAction=action;
  if(action.op==='task.retry'&&task.data&&['running','queued'].includes(task.data.state)) {
   const stopped=await runner.run(`session:${id}:task.stop`,{label:'Stop',op:'task.stop',params:{id,expect_rev:task.data.rev}});
   if(stopped.status==='error'||stopped.status==='handled')throw new Error(stopped.message);
   const updated=await api.call<TaskDetail>('task.get',{id});
   currentAction={...action,params:{...action.params,expect_rev:updated.rev}};
  }
  const result=await runner.run(`session:${id}:${action.op}`,currentAction);
  if(result.status==='error'||result.status==='handled')throw new Error(result.message);
  const response=runner.result(`session:${id}:${action.op}`) as {retry?:{task_id:string}}|undefined;
  if(response?.retry?.task_id)location.hash=`#/sessions/${encodeURIComponent(response.retry.task_id)}`;
  task.reload();session.reload();
 };
 const actions=state.snapshot?.attention?.filter(a=>a.taskId===id).flatMap(a=>a.actions)??[];
 const active=!!task.data&&['running','queued'].includes(task.data.state);
 const stop=active?(actions.find(a=>a.op==='task.stop')??(task.data?{label:'Stop',op:'task.stop',params:{id,expect_rev:task.data.rev},style:'danger' as const,confirm:'Stop this session and its executor?'}:undefined)):undefined;
 const data=task.data?{...sessionDetail(task.data),session:session.data,sessionLoading:session.loading,sessionError:session.error,stop,
 retryOptions:task.data.retryOptions.map(option=>({id:option.id,agent:markAgent(option.id),label:option.id,available:option.state==='ready',reason:reasonCopy(option.reason),action:actions.find(a=>a.op==='task.retry'&&a.params.executor===option.id)??{label:active?'Stop and retry':'Retry',op:'task.retry',params:{id,executor:option.id,expect_rev:task.data!.rev},confirm:active?`Stop and retry on ${option.id}?`:undefined}})),
 changes:{data:diff.data?sessionChangeText(diff.data):undefined,loading:diff.loading,error:diff.error}}:undefined;
 const handler=useRef(()=>{});handler.current=()=>{if(stop)void invoke(stop).catch(error=>setShortcutError(message(error)??'Action failed'));};
 useEffect(()=>visible&&stop?keys.register({keys:'s',label:'Stop session',scope:'sessions',run:()=>handler.current()}):undefined,[!!stop,visible]);
 const openPanel=(tab:SessionPanelTab)=>{setPanelTab(tab);if(frame?.details&&!frame.details.open)frame.details.toggle();};
 const t=task.data,unsettled=!!t&&!active&&!t.review&&!t.resolved&&!t.dismissed&&!t.retriedBy;
 // One next step per state, in the panel that holds it; a closed panel must not hide it (UI-13, UI-14).
 const next:{label:string;tab:SessionPanelTab}|undefined=t&&messageQuestion(t)?{label:'Answer question',tab:'details'}:!t||!unsettled?undefined
  :t.work?(t.reviewRequest||t.state==='needs_input'?{label:'Review result',tab:'details'}:undefined)
  :t.state==='needs_input'&&t.question&&t.question.answer===undefined?{label:'Answer question',tab:'details'}
  :t.reviewRequest||t.acceptance.state==='failed'||['partial','failed','limit'].includes(t.state)?{label:'Review result',tab:'details'}:undefined;
 const slots:SessionSlots|undefined=task.data&&{
  title:actions=>actions,
  panel:(details,files,access)=><SessionPanel key={id} id={id} tab={panelTab} onTab={setPanelTab} work={work} unread={task.data?.messages?.unreadForHuman}
   messages={<LazyThread id={id} noMessages={!takesMessages(task.data)} closed={!!task.data?.review||!!task.data?.dismissed||task.data?.state==='stopped'} notice={livenessNotice(task.data as LivenessInput)}/>}
   count={!diff.error && diff.data && !diff.data.note ? (diff.data.files ?? parseDiff(diff.data.patch)).length + diff.data.untracked.length : null}
   readFile={session.data?.attempt != null ? reference=>api.call('session.file.read',{id,attempt:session.data!.attempt!,reference}) : undefined}
   changes={<>{diff.error && !isConnectingError(diff.error) ? <p role="alert">Could not load changes. The worktree may have been removed.</p> : <SessionFiles id={id} diff={diff.data} onOpen={session.data?.attempt != null}/>}{files}</>}
   details={<div className="pc-session-details"><SessionWorkspace task={task.data!}/><SessionInsights task={task.data!} executor={state.snapshot?.accounts?.find(row=>row.executors.includes(task.data!.executor ?? ""))}/>{diff.error && !isConnectingError(diff.error) ? <p role="alert">Could not load changes. The worktree may have been removed.</p> : <SessionFiles id={id} diff={diff.data} onOpen={session.data?.attempt != null}/>}
    <section><SectionHeading as="h3">Acceptance</SectionHeading>{task.data!.acceptance.cmd ? <><code className="pc-session-acceptance">{task.data!.acceptance.cmd}</code><p className="muted">{task.data!.acceptance.state === 'pending' ? 'Runs when the session ends' : task.data!.acceptance.state === 'none' ? 'No checks recorded' : task.data!.acceptance.state === 'passed' ? 'Checks passed' : task.data!.acceptance.state === 'failed' ? 'Checks failed' : 'Checks running'}</p></> : <p className="muted">No acceptance command.</p>}</section>
    {/* A running task's result slot holds only its question composer, so an answer link lands on it (UI-13). */}
    <div className="pc-session-detail-group">{result}{!active && details}</div>{access}</div>}/>,
  showChanges:()=>openPanel('changes'),
 };
 const endSession=active&&task.data ? async()=>{
  if(endBusy)return;
  setEndBusy(true);
  try {
  if(task.data!.interactionMode==='conversation') {
   if(!await dialogs.confirm('End this session? The agent stops. Its output and changes are kept.','End session','End session'))return;
   try { await changeConversation(api,id,'end'); task.reload(); session.reload(); } catch(error) { setShortcutError(message(error)??'Could not end session'); }
  } else if(stop) await invoke(stop).catch(error=>setShortcutError(message(error)??'Could not end session'));
 } finally { setEndBusy(false); }
 } : undefined;
 const nextAction=next && (next.label==='Review result'||(frame?.details&&!frame.details.open)) && <Button size="bar" onClick={()=>{
  if(next.label==='Review result')location.hash=`#/tasks/${encodeURIComponent(id)}/${task.data!.acceptance.state==='failed'||['failed','partial','limit'].includes(task.data!.state)?'failure':'review'}${location.hash.includes('?')?`?${location.hash.split('?')[1]}`:''}`;
  else openPanel(next.tab);
 }}>{next.label}</Button>;
 const header=task.data&&<SessionHeader task={task.data} onEnd={endSession} busy={endBusy} actions={nextAction}/>;
 if(task.data?.interactionMode==='conversation')return <>{dialogs.dialog}{header}{shortcutError&&<p role="alert">{shortcutError}</p>}<Conversation key={id} task={task.data} session={session.data} slots={slots} onSessionLive={onSessionLive} onReload={()=>{task.reload();session.reload();}}/></>;
 return <>{dialogs.dialog}{header}{shortcutError&&<p role="status">{shortcutError}</p>}<Session embedded view="terminal" slots={slots} key={id} onSessionLive={onSessionLive} onTakeSent={()=>setTakeRequested(false)} onHandBack={async()=>{await handBackSession({id,call:api.call.bind(api)});task.reload();session.reload();}} onTakeover={()=>void takeOver()} takeoverBusy={takeoverBusy} takeoverStarting={takeoverStarting} takeoverError={takeoverError} takeRequested={takeRequested} data={data} loading={task.loading} error={task.error} onAction={invoke} onReadFile={request=>api.call('session.file.read',request)} onAttach={async(_,target)=>{const key=`attach:${id}:${target}`;const outcome=await runner.run(key,{label:'Open viewer',op:'task.attach',params:{id,target}});if(outcome.status==='error'||outcome.status==='handled')throw new Error(outcome.message);return runner.result(key) as {opened:boolean;command?:string};}} onReload={task.reload}/></>;
}
const message=(error:unknown)=>error instanceof Error?error.message:error?String(error):undefined;
