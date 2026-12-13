import { platform } from "../../platform";
import type { BrowserApi } from "../../data/api";
import { useWorkspaceKey, useWorkspaceState, useViewActive } from '../../workspace/state';
import { useEffect, useRef, useState } from "preact/hooks";
import { workspaceManager } from "../../workspace/manager";
import { useTaskContext } from "../task-shared";
import { Button } from "../../ds/Button";
type LogHandlers = { open: () => void; log: (event: MessageEvent) => void; done: () => void; error: (error?: unknown) => void };
type LogSource = { onopen: ((event: Event) => void) | null; onerror: ((event: Event) => void) | null; addEventListener(type: string, listener: (event: MessageEvent) => void): void; close(): void };
/** Follow the v3 log stream once the service's hello confirms protocol 3; an older service is an error, not a fallback. */
export function followLog(api: Pick<BrowserApi,"hello">, id: string, handlers: LogHandlers, Source?: new (url: string) => LogSource) {
 let active=true,stream:LogSource|undefined;
 void api.hello().then(hello=>{
  if(!active)return;
  if(hello.protocol.split('.')[0]!=='3'){handlers.error(new Error('This service speaks an older protocol. Update pacer.'));return;}
  const path=`/v3/tasks/${encodeURIComponent(id)}/log?follow=1`;
  stream=Source?new Source(path):platform.subscribeEvents(path);
  stream.onopen=()=>{if(active)handlers.open();};
  stream.addEventListener('log',event=>{if(active)handlers.log(event);});
  stream.addEventListener('done',()=>{if(active){handlers.done();active=false;stream?.close();}});
  stream.onerror=()=>{if(active)handlers.error();};
 }).catch(error=>{if(active)handlers.error(error);});
 return ()=>{active=false;stream?.close();};
}
/** Follow output for tasks without a PTY recording. */
export function PlainLog({id}:{id:string}){
 const key=useWorkspaceKey(id),{api,state}=useTaskContext();
 const [text,setText]=useWorkspaceState(key,'plainLog',''),[status,setStatus]=useState('Connecting to output…'),[error,setError]=useState(''),[follow,setFollow]=useWorkspaceState(useWorkspaceKey(id), "logFollow", true);
 const visible=useViewActive();
 useEffect(()=>()=>{workspaceManager.remove(key,'plainLog');},[key]);
 const box=useRef<HTMLPreElement>(null);
 // Follow the v3 log stream only while the view is visible. The stream replays from the start on open,
 // so a kept-alive view shows its last text until the replay replaces it.
 useEffect(()=>{if(!visible)return;setError('');setStatus('Connecting to output…');return followLog(api,id,{
  open:()=>{setText('');setError('');setStatus('Following output');},
  log:event=>{try{const chunk=JSON.parse(event.data);setText(value=>(value+(typeof chunk.stdout==='string'?chunk.stdout:'')+(typeof chunk.stderr==='string'?chunk.stderr:'')).slice(-512*1024));}catch{setError('Could not read this output chunk.');}},
  done:()=>setStatus('Output ended'),
  error:error=>{if(error){setStatus('Could not connect to output');setError(error instanceof Error?error.message:'Could not connect to output.');}else setStatus('Reconnecting to output…');},
 });},[api,id,visible,state.connectionRevision]);
 useEffect(()=>{if(follow&&box.current)box.current.scrollTop=box.current.scrollHeight;},[text,follow]);
 // The output is the panel's content: a status strip above a log that fills the remaining height.
 const tone=error||status==='Could not connect to output'?'bad':status==='Following output'?'info':status==='Output ended'?'muted':'warn';
 return <div className="pc-plain-log">
  <div className="pc-plain-log__bar"><span aria-hidden="true" className={`pc-workspace-dot pc-workspace-dot--${tone}${tone==='info'?' pc-status-dot__dot--live':''}`}/><span role="status">{status}</span>
   {error&&<span role="alert" className="pc-plain-log__error">{error}</span>}
   {!follow&&<Button size="sm" className="pc-plain-log__follow" onClick={()=>setFollow(true)}>Follow output</Button>}</div>
  <pre ref={box} data-scroll-id={`plain-log:${id}`} role="log" aria-label="Session output" tabIndex={0} className="pc-session-follow-log pc-plain-log__body" onScroll={e=>{const node=e.currentTarget;setFollow(node.scrollHeight-node.clientHeight-node.scrollTop<32);}}>{text||<span className="pc-plain-log__empty">Waiting for output…</span>}</pre>
 </div>;
}
