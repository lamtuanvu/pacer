// Snapshot of 8df5fe2eb^:src/session/viewers.ts; only import paths relocated.
import type { Socket } from 'node:net';
import { FrameType, WireDecoder, wire, type Frame } from '../../../src/session/framing.ts';
import { negotiate, parseVersions } from '../../../src/session/protocol.ts';
import { stripQueryReplies } from './production-queries.ts';
const CAP=1024*1024, SLICE=64*1024, CURSOR_REPORT_MS=2000;
/**
 * The delivery window (ADR 0023, decision 4): quiet period before a grant, how long a granted requester may take to start
 * typing, when a request fails, and how long a window whose requester started typing may hold others' input at most.
 */
export const DELIVERY_TIMING={quietMs:1500,windowMs:2000,timeoutMs:10000,maxWindowMs:10000};
export type DeliveryTiming=typeof DELIVERY_TIMING;
type DeliveryFailure={ok:false;cause:string;reason:string;from?:string};
const CANCELLED:DeliveryFailure={ok:false,cause:'cancelled',reason:'the delivery was cancelled'};
/** The window ended before its requester typed anything; its later input is dropped, so the requester knows nothing was typed. */
const EXPIRED_UNUSED:DeliveryFailure={ok:false,cause:'expired-unused',reason:'the delivery window expired before any input was typed'};
/** The controller label a viewer's hello is recorded under, in control frames and `session.state`. */
export const viewerLabel=(h:{client?:unknown;label?:unknown})=>`${h.client==='app'?'app':'cli'}:${String(h.label??'viewer').replace(/[\x00-\x1f\x7f]/g,'').slice(0,64)}`;
/** A viewer's display name for user-facing delivery reasons: its label without the raw kind prefix (`app:`, `cli:`). */
export const viewerName=(label:string)=>label.replace(/^(?:app|cli):/,'')||'another viewer';
interface Viewer {
 socket:Socket; joined:boolean; blocked:boolean; pending:Buffer[]; bytes:number; resync:boolean; label:string;
 snapshot?:{bytes:Buffer;offset:number}; exitCode?:number; exitAt?:number; done?:()=>void; negotiate?:boolean;
 /** Negotiated protocol minor, 1 without a hello range. */
 minor:number; readOnly:boolean; took:boolean; size?:{cols:number;rows:number};
 /** Its window expired unused: its input is dropped until it sends a new deliver request or a cancel. */
 expiredUnused?:boolean;
}
/** Bounded output queues. Snapshot state is shared, and streamed in small writes. */
export interface ControlHandlers { release?:(label:string)=>void;
 /** `delivery`: the bytes are pacer's own input inside its delivery window, not a person typing. */
 input:(bytes:Buffer,delivery?:boolean)=>void; resize:(cols:number,rows:number)=>void }
export class ViewerHub {
 private holder:Viewer|null=null;
 private current:Viewer|null=null;
 private author:Viewer|null=null;
 private cursorReportUntil=0;
 get controller(){return this.holder?.label??null;}
 /** The client that most recently typed or focused; only 1.2 hosts track it. */
 get active(){return this.current?.label??null;}
 private viewers=new Set<Viewer>();
 private pending=new Set<Viewer>();
 private cachedSnapshot?:Buffer;
 private closing=false;
 private timing:DeliveryTiming;
 /** Waiting deliver requests in arrival order; at most one holds the window. */
 private requests:{viewer:Viewer;deadline:number}[]=[];
 /** Before the requester's first input `timer` expires the window; once it types only done, cancel, disconnect or `cap` end it. */
 private window:{viewer:Viewer;timer:ReturnType<typeof setTimeout>;cap:ReturnType<typeof setTimeout>;typing:boolean}|null=null;
 /** Other clients' input that arrived during the window, applied in order when it ends. */
 private held:{viewer:Viewer;bytes:Buffer}[]=[];
 private lastInputAt=0;
 private lastInputFrom:string|null=null;
 /** The client that typed printable input since the last line end, if any, and roughly how many characters are unsent. */
 private pendingLine:string|null=null;
 private pendingChars=0;
 private deliveryTimer?:ReturnType<typeof setTimeout>;
 get size(){return this.viewers.size;}
 constructor(private snapshot:()=>Buffer,private since:(from:number)=>Buffer[]|null,
  private enqueue:(fn:()=>void)=>void,private marker:(kind:string,label:string)=>void=()=>{},private changed:(viewers:number,controller:string|null,active:string|null)=>void=()=>{},
  private control?:ControlHandlers,private protocol?:{pacer:string;versions:readonly [number,number]},timing:Partial<DeliveryTiming>={},
  /** The built-in terminal: pacer never types into a login shell, so every `deliver` is refused. */
  private refuseDeliver=false){
  this.timing={...DELIVERY_TIMING,...timing};
 }
 /** A 1.2 host has no controller: every viewer that is not read-only can type (ADR 0023). */
 private get shared(){return (this.protocol?.versions[1]??1)>=2;}
 /** The host answered a cursor position query; clients' reports of it are stripped for a short window. */
 answeredCursorReport(){this.cursorReportUntil=Date.now()+CURSOR_REPORT_MS;}
 private publish(){this.changed(this.size,this.controller,this.active);}
 private state(v:Viewer,reason?:string){
  const reply=v.negotiate&&this.protocol?{versions:[...this.protocol.versions],pacer:this.protocol.pacer}:{};
  v.negotiate=false;
  const you=this.shared?(v.minor>=2?!v.readOnly:v.took):this.holder===v;
  // Additive 1.2-only field: 1.1 clients (and 1.1 hosts) never see it, so the frame stays byte-compatible.
  return wire(FrameType.control,{controller:this.controller,you,...(this.shared&&v.minor>=2?{active:this.active}:{}),...(reason?{reason}:{}),...reply});
 }
 /** Every 1.2 viewer learns who typed last when the active client changes (ADR 0023, F6 follow-up). */
 private broadcastActive(){
  if(!this.shared)return;
  for(const v of this.viewers)if(v.joined&&v.minor>=2)this.send(v,this.state(v));
 }
 private setController(v:Viewer|null,reason:string){
  const old=this.holder;if(old===v)return;
  this.holder=v;this.cachedSnapshot=undefined;
  if(old)this.marker('control-released',old.label);
  if(v)this.marker('control-taken',v.label);
  this.publish();
  for(const viewer of this.viewers)this.send(viewer,this.state(viewer,reason));
 }
 private activate(v:Viewer){
  if(this.current===v)return;
  this.current=v;this.cachedSnapshot=undefined;this.publish();
  if(v.size)this.control?.resize(v.size.cols,v.size.rows);
  this.broadcastActive();
 }
 private freshSnapshot(){return this.cachedSnapshot??=this.snapshot();}
 private flush(v:Viewer){
  while(!v.blocked&&!v.socket.destroyed){
   if(v.snapshot){
    const state=v.snapshot,end=Math.min(state.bytes.length,state.offset+SLICE);
    v.blocked=!v.socket.write(state.bytes.subarray(state.offset,end));state.offset=end;
    if(end===state.bytes.length)v.snapshot=undefined;
   }else if(v.resync){
    v.resync=false;v.blocked=!v.socket.write(wire(FrameType.resync,{}));
    v.snapshot={bytes:Buffer.concat([this.freshSnapshot(),this.state(v)]),offset:0};
   }else if(v.pending.length){
    const bytes=v.pending.shift()!;v.bytes-=bytes.length;v.blocked=!v.socket.write(bytes);
   }else{
    if(v.exitCode!==undefined){v.socket.end(wire(FrameType.exit,{code:v.exitCode,...(v.exitAt!==undefined?{at:Math.round(v.exitAt)}:{})}),v.done);v.exitCode=undefined;v.exitAt=undefined;}
    return;
   }
  }
 }
 private send(v:Viewer,bytes:Buffer){
  if(v.socket.destroyed||v.resync)return;
  if(v.bytes+v.socket.writableLength+bytes.length>CAP){v.pending=[];v.bytes=0;v.resync=true;this.flush(v);return;}
  v.pending.push(bytes);v.bytes+=bytes.length;this.flush(v);
 }
 add(socket:Socket){
  // Even a rejected connection must never surface an unhandled socket error in the host.
  socket.on('error',()=>socket.destroy());
  if(this.closing){socket.destroy();return;}
  const v:Viewer={socket,joined:false,blocked:false,pending:[],bytes:0,resync:false,label:'viewer',minor:1,readOnly:false,took:false};
  this.pending.add(v);
  const helloTimer=setTimeout(()=>socket.destroy(),5000);helloTimer.unref();
  const decoder=new WireDecoder();
  socket.on('close',()=>{
   clearTimeout(helloTimer);this.pending.delete(v);
   const joined=this.viewers.delete(v);v.pending=[];v.snapshot=undefined;v.done?.();
   const wasActive=this.current===v;
   if(this.holder===v)this.setController(null,'disconnected');
   if(this.author===v)this.author=null;
   if(this.current===v)this.current=null;
   if(!this.closing){
    this.requests=this.requests.filter(r=>r.viewer!==v);
    if(this.window?.viewer===v)this.finish();else this.pump();
   }
   if(joined){this.cachedSnapshot=undefined;this.publish();if(wasActive)this.broadcastActive();}
   if(v.joined&&!this.closing)this.enqueue(()=>this.marker('detach',v.label));
  });
  socket.on('drain',()=>this.enqueue(()=>{v.blocked=false;this.flush(v);}));
  socket.on('data',data=>{try{for(const f of decoder.push(Buffer.from(data))){
   if(f.type===FrameType.hello&&!v.joined){
    const h=JSON.parse(f.data.toString());
    const versions=h.versions===undefined?null:parseVersions(h.versions);
    if(h.v!==1||(h.from!==undefined&&(!Number.isSafeInteger(h.from)||h.from<0))||(h.versions!==undefined&&!versions)){socket.destroy();return;}
    clearTimeout(helloTimer);
    this.enqueue(()=>{
     if(socket.destroyed||v.joined||this.closing)return;
     const minor=negotiate(versions,this.protocol?.versions??[1,1]);
     if(minor===null){socket.end(wire(FrameType.exit,{code:1,reason:'This session runs on an older pacer. Reopen to update.'}));return;}
     if(this.size>=16){socket.end(wire(FrameType.exit,{code:1,reason:'Session already has 16 viewers; detach a viewer and try again.'}));return;}
     this.pending.delete(v);this.viewers.add(v);v.joined=true;v.negotiate=!!versions&&!!this.protocol;
     v.minor=minor;v.readOnly=h.readOnly===true;
     v.label=viewerLabel(h);
     this.cachedSnapshot=undefined;this.publish();
     const missing=h.from===undefined?null:this.since(h.from);
     if(missing===null){v.snapshot={bytes:Buffer.concat([this.freshSnapshot(),this.state(v)]),offset:0};this.flush(v);}
     else {for(const b of missing)this.send(v,wire(FrameType.output,b));this.send(v,this.state(v));}
     this.marker('attach',v.label);
    });
   }else if(f.type===FrameType.take||f.type===FrameType.release||f.type===FrameType.input||f.type===FrameType.size||f.type===FrameType.focus||f.type===FrameType.deliver){
    // Serialize admission, control and PTY actions with output/snapshot updates.
    this.enqueue(()=>{
     if(!v.joined||socket.destroyed||this.closing)return;
     try {if(this.shared)this.sharedFrame(v,f);else this.controllerFrame(v,f);}
     catch{socket.destroy();}
    });
   }
  }}catch{socket.destroy();}});
 }
 /** Session protocol 1.1: one controller; only its input and size reach the PTY. */
 private controllerFrame(v:Viewer,f:Frame){
  if(f.type===FrameType.take){
   const body=JSON.parse(f.data.toString());
   if(this.holder===v)this.send(v,this.state(v));
   else if(!this.holder||body.force===true)this.setController(v,'taken');
   else this.send(v,this.state(v,'refused'));
  }else if(f.type===FrameType.release){
   if(this.holder===v){this.setController(null,'released');this.control?.release?.(v.label);}
  }else if(f.type===FrameType.focus||f.type===FrameType.deliver||this.holder!==v)return;
  else if(f.type===FrameType.input){if(f.data.length)this.control?.input(f.data);}
  else {const size=dimensions(f.data);if(size)this.control?.resize(size.cols,size.rows);}
 }
 /**
  * Session protocol 1.2: no controller. A 1.1 client types only between its take, which is always granted and makes
  * it active, and its release, which still hands back a takeover. The PTY size follows the most recently active client.
  */
 private sharedFrame(v:Viewer,f:Frame){
  if(f.type===FrameType.take){
   JSON.parse(f.data.toString());
   if(v.readOnly){this.send(v,this.state(v,'read-only'));return;}
   v.took=true;this.send(v,this.state(v));this.activate(v);
  }else if(f.type===FrameType.release){
   if(!v.took)return;
   v.took=false;this.send(v,this.state(v,'released'));
   if(v.minor<2)this.control?.release?.(v.label);
  }else if(f.type===FrameType.deliver){if(v.minor>=2)this.deliverFrame(v,JSON.parse(f.data.toString()));}
  else if(v.readOnly||(v.minor<2&&!v.took))return;
  else if(f.type===FrameType.input){
   if(v.expiredUnused)return;
   const bytes=stripQueryReplies(f.data,Date.now()<this.cursorReportUntil);
   if(!bytes.length)return;
   // The requester's own paste and Enter do not delay the next delivery.
   if(this.window?.viewer===v){
    if(!this.window.typing){this.window.typing=true;clearTimeout(this.window.timer);}
    this.apply(v,bytes);
   }else {
    this.lastInputAt=Date.now();this.lastInputFrom=v.label;
    if(this.window)this.held.push({viewer:v,bytes});else this.apply(v,bytes);
   }
   this.pump();
  }else if(f.type===FrameType.focus)this.activate(v);
  else {
   const size=dimensions(f.data);if(!size)return;
   v.size=size;if(this.current===v)this.control?.resize(size.cols,size.rows);
  }
 }
 /** The window owner's delivery is attributed in the recording but neither makes it the active client nor counts as typing. */
 private apply(v:Viewer,bytes:Buffer){
  const delivery=this.window?.viewer===v;
  if(this.author!==v){this.author=v;this.marker('input',v.label);}
  if(this.viewers.has(v)&&!delivery)this.activate(v);
  this.control?.input(bytes,delivery);
  const line=pendingAfter(bytes,this.pendingChars);
  this.pendingChars=line.count;
  this.pendingLine=line.count===0?null:line.typed?v.label:this.pendingLine;
 }
 /**
  * A 1.2 client asks for a delivery window (`{}`), ends it after its paste and Enter (`{done:true}`), or withdraws it
  * (`{cancel:true}`). Every request ends with one `delivered` frame to the requester; a completed one also tells the other
  * 1.2 clients who delivered.
  */
 private deliverFrame(v:Viewer,body:{done?:unknown;cancel?:unknown}){
  if(v.readOnly){this.send(v,wire(FrameType.delivered,{ok:false,cause:'read-only',reason:'read-only viewers cannot deliver input'}));return;}
  if(this.refuseDeliver){this.send(v,wire(FrameType.delivered,{ok:false,cause:'refused',reason:'this terminal does not accept automated input'}));return;}
  const queued=this.requests.findIndex(r=>r.viewer===v),owns=this.window?.viewer===v;
  if(body.done!==true||body.cancel===true)v.expiredUnused=false;
  if(body.done===true||body.cancel===true){
   if(owns)this.finish(body.done===true?{ok:true}:CANCELLED);
   else if(queued>=0){this.requests.splice(queued,1);this.send(v,wire(FrameType.delivered,CANCELLED));this.pump();}
   return;
  }
  if(owns||queued>=0){this.send(v,wire(FrameType.delivered,{ok:false,cause:'duplicate',reason:'a delivery is already pending'}));return;}
  this.requests.push({viewer:v,deadline:Date.now()+this.timing.timeoutMs});
  this.pump();
 }
 /** Fail requests past their deadline, grant the next one once quiet with no pending line, and schedule the next check. */
 private pump(){
  clearTimeout(this.deliveryTimer);this.deliveryTimer=undefined;
  if(this.closing)return;
  const now=Date.now();
  for(const r of this.requests.filter(r=>now>=r.deadline)){
   this.requests.splice(this.requests.indexOf(r),1);
   this.send(r.viewer,wire(FrameType.delivered,this.failure()));
  }
  const quietAt=this.lastInputAt+this.timing.quietMs;
  if(!this.window&&this.requests.length&&!this.pendingLine&&now>=quietAt)this.grant(this.requests.shift()!);
  const next=Math.min(...this.requests.map(r=>r.deadline),!this.window&&this.requests.length&&!this.pendingLine?quietAt:Infinity);
  if(Number.isFinite(next)){this.deliveryTimer=setTimeout(()=>this.enqueue(()=>this.pump()),Math.max(1,next-now));this.deliveryTimer.unref?.();}
 }
 private failure():DeliveryFailure{
  if(this.pendingLine)return {ok:false,cause:'pending',from:this.pendingLine,reason:`unsent input in the agent from ${viewerName(this.pendingLine)}`};
  if(this.window)return {ok:false,cause:'busy',from:this.window.viewer.label,reason:`another delivery from ${viewerName(this.window.viewer.label)} is in progress`};
  const from=this.lastInputFrom??'another client';
  return {ok:false,cause:'input',from,reason:`recent input from ${viewerName(from)}`};
 }
 private grant(r:{viewer:Viewer}){
  const expire=(ms:number)=>{
   const timer=setTimeout(()=>this.enqueue(()=>{
    const w=this.window;if(!w)return;
    if(w.timer===timer&&!w.typing){w.viewer.expiredUnused=true;this.finish(EXPIRED_UNUSED);}
    else if(w.cap===timer)this.finish({ok:false,cause:'expired',reason:'the delivery window expired'});
   }),ms);
   timer.unref?.();
   return timer;
  };
  this.window={viewer:r.viewer,timer:expire(this.timing.windowMs),cap:expire(this.timing.maxWindowMs),typing:false};
  this.send(r.viewer,wire(FrameType.granted,{windowMs:this.timing.windowMs}));
 }
 /** End the window, apply held input in arrival order, and report the result unless the requester is gone. */
 private finish(result?:{ok:true}|DeliveryFailure){
  const w=this.window;if(!w)return;
  clearTimeout(w.timer);clearTimeout(w.cap);this.window=null;
  for(const h of this.held.splice(0))this.apply(h.viewer,h.bytes);
  if(result?.ok){
   const body=wire(FrameType.delivered,{ok:true,label:w.viewer.label});
   for(const v of this.viewers)if(v.minor>=2)this.send(v,body);
  }else if(result)this.send(w.viewer,wire(FrameType.delivered,result));
  this.pump();
 }
 broadcast(bytes:Buffer){this.cachedSnapshot=undefined;for(const v of this.viewers)if(v.joined)this.send(v,bytes);}
 destroy(){this.dropDeliveries();for(const v of [...this.pending,...this.viewers])v.socket.destroy();this.pending.clear();this.viewers.clear();this.holder=null;this.current=null;this.author=null;this.cachedSnapshot=undefined;this.changed(0,null,null);}
 private dropDeliveries(){
  clearTimeout(this.deliveryTimer);if(this.window){clearTimeout(this.window.timer);clearTimeout(this.window.cap);}
  this.window=null;this.requests=[];this.held=[];
 }
 /** Ends every viewer with the exit code and, when the host recorded it, the real end time (Unix seconds). */
 async end(code:number,at?:number){
  this.closing=true;
  this.dropDeliveries();
  this.setController(null,'ended');
  this.current=null;
  this.changed(this.size,null,null);
  for(const v of this.pending)v.socket.destroy();
  await Promise.all([...this.viewers].map(v=>new Promise<void>(resolve=>{
   v.done=resolve;v.exitCode=code;v.exitAt=at;
   if(v.socket.destroyed){resolve();return;}
   this.flush(v);
  })));
 }
}
/**
 * Roughly how many characters wait unsent in the agent's input line after `bytes`, starting from `count`: each printable
 * character adds one, Backspace or DEL removes one, and Enter, Ctrl-C, Ctrl-U or a lone Esc clears the line. Escape
 * sequences (arrows, function keys, bracketed-paste markers) change nothing. `typed`: the bytes added text. A heuristic:
 * the host cannot see the agent's editor, so cursor movement, history recall and menu keys are invisible to it.
 */
export function pendingAfter(bytes:Buffer,count:number):{count:number;typed:boolean}{
 let typed=false;
 for(let i=0;i<bytes.length;i++){
  const b=bytes[i]!;
  if(b===0x1b){if(i===bytes.length-1)count=0;else i=escapeEnd(bytes,i);}
  else if(b===0x0d||b===0x0a||b===0x03||b===0x15)count=0;
  else if(b===0x7f||b===0x08)count=Math.max(0,count-1);
  // UTF-8 continuation bytes belong to the character their lead byte already counted.
  else if(b>=0x20&&(b&0xc0)!==0x80){count++;typed=true;}
 }
 return {count,typed};
}
/** Index of the last byte of the escape sequence starting at `i`. */
function escapeEnd(bytes:Buffer,i:number):number{
 const kind=bytes[i+1];
 if(kind===undefined)return i;
 if(kind===0x5b){let j=i+2;while(j<bytes.length&&!(bytes[j]!>=0x40&&bytes[j]!<=0x7e))j++;return j;}
 if([0x5d,0x50,0x5e,0x5f,0x58].includes(kind)){
  let j=i+2;while(j<bytes.length&&bytes[j]!==0x07&&!(bytes[j]===0x1b&&bytes[j+1]===0x5c))j++;
  return bytes[j]===0x1b?j+1:j;
 }
 return kind===0x4f?i+2:i+1;
}
function dimensions(data:Buffer){
 const {cols,rows}=JSON.parse(data.toString());
 return [cols,rows].every(n=>Number.isInteger(n)&&n>0)&&cols<=1000&&rows<=500?{cols:cols as number,rows:rows as number}:null;
}
