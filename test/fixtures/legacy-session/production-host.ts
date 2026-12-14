// Snapshot of 8df5fe2eb^:src/session/host.ts; only import paths relocated.
import { beginWorkSync, claimWorkSync, attachRunEvidenceSync, finishWorkSync, markSurvivorSync } from "../../../src/update/desktop/admission.ts";
import { makeCtx } from "../../../src/ctx.ts";
import { nativeTerminalEnv } from "../../../src/session/environment.ts";
import { readReport, writeReport, clearHeldReport } from "../../../src/session/reports.ts";
import { createServer, createConnection } from "node:net";
import { chmodSync, existsSync, mkdirSync, readFileSync, readdirSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { basename, dirname, join } from "node:path";
import { createHash } from "node:crypto";
import { tmpdir } from "node:os";
import { ViewerHub } from "./production-viewers.ts";
import { ownProcessIdentity } from "../../../src/update/desktop/process-identity.ts";
import { currentVersion } from "../../../src/update/version.ts";
import { SESSION_PROTOCOL, writeSessionVersion } from "../../../src/session/protocol.ts";
import { Recording } from "../../../src/session/recording.ts";
import { FrameType, WireDecoder, wire } from "../../../src/session/framing.ts";
import { SecretMasker } from "./production-masking.ts";
import { isCursorReport } from "./production-queries.ts";
import { killTree } from "../../../src/exec/process.ts";
import { WRAPPER_SH } from "../../../src/supervisor/wrapper.ts";
import type { InteractionMode } from "../../../src/tasks/types.ts";
import { isTaskId, readTask } from "../../../src/tasks/store.ts";
import { heldOpenForHuman } from "../../../src/messaging/participants.ts";
/** `terminal`: a built-in workspace terminal, whose host refuses pacer's deliveries. */
export interface SessionLaunch { interactionMode?:InteractionMode; taskId?:string; completionNonce?:string; takeover?:boolean; interactive?:boolean; terminal?:boolean; argv:string[]; cwd:string; capBytes?:number; pacerHome?:string; keepColor?:string[] }
/** The task that owns a run. Prefer the id carried in session.json; older runs still use runs/<task>/<attempt>. */
export function launchTaskId(dir:string, launch:SessionLaunch):string|undefined {
  if(launch.taskId && isTaskId(launch.taskId)) return launch.taskId;
  const derived=basename(dirname(dir));
  return isTaskId(derived)?derived:undefined;
}
export function socketPath(dir:string):string {
  const direct=join(dir,"session.sock");
  if(Buffer.byteLength(direct) < 104) return direct;
  const root=join(tmpdir(),`pacer-${process.getuid?.() ?? "user"}`);
  mkdirSync(root,{recursive:true,mode:0o700}); chmodSync(root,0o700);
  return join(root,`${createHash("sha256").update(dir).digest("hex").slice(0,12)}.sock`);
}
export function sessionSecrets(env:NodeJS.ProcessEnv,home:string):string[] {
  const values=Object.entries(env).filter(([name])=>name.startsWith("PACER_KEY_")).map(([,v])=>v!);
  try { for(const f of readdirSync(join(home,"secrets"))) if(f.endsWith(".key")) values.push(readFileSync(join(home,"secrets",f),"utf8")); } catch { /* optional store */ }
  return values;
}
/** Internal exec-channel entry point used when sshd disallows streamlocal forwarding. */
export async function pipeSession(path:string):Promise<number> {
  if(!path.startsWith("/") || path.includes("\0")) throw Error("invalid session socket path");
  const socket=createConnection(path);
  try {
    await new Promise<void>((resolve,reject)=>{socket.once("connect",resolve);socket.once("error",reject);});
    return await new Promise<number>(resolve=>{
      const stop=()=>socket.destroy();
      socket.on("error",()=>{socket.destroy();});
      socket.once("close",()=>{
        process.stdin.unpipe(socket);process.stdin.pause();
        process.stdin.off("error",stop);process.stdout.off("error",stop);
        resolve(0);
      });
      process.stdin.on("error",stop);process.stdout.on("error",stop);
      process.stdin.pipe(socket);socket.pipe(process.stdout,{end:false});
    });
  } finally {socket.destroy();}
}

/** Detached host entry point. Configuration is prepared by startRun; no strategy reads here. */
export async function sessionHost(dir:string):Promise<number> {
  if(dir.startsWith("socket:"))return pipeSession(dir.slice(7));
  const config = JSON.parse(readFileSync(join(dir,"session.json"),"utf8")) as SessionLaunch;
  const ctx = makeCtx({ pacerHome: config.pacerHome ?? dirname(dirname(dirname(dir))) });
  const inherited = process.env.PACER_ADMISSION_DIR === dir ? process.env.PACER_ADMISSION_SESSION : undefined;
  const lease = inherited ?? beginWorkSync(ctx, { kind: "session", id: createHash("sha256").update(dir).digest("hex"), label: "Executor session" });
  claimWorkSync(ctx, lease);
  attachRunEvidenceSync(ctx, lease, dir);
  // A session host keeps its terminal across service and desktop updates (ADR 2026-11-25).
  try { markSurvivorSync(ctx, lease); } catch { /* best effort: an unmarked lease still blocks updates */ }
  // Executor subprocesses must not inherit the private admission capability.
  delete process.env.PACER_ADMISSION_SESSION; delete process.env.PACER_ADMISSION_DIR; delete process.env.PACER_COMPLETION_NONCE;
  // Interactive roots a person started keep their terminal after reporting done; the report stays in
  // the run's report file for the UI and the user's stop (or the agent's own exit) ends the session.
  let held = false;
  try {
    const id = launchTaskId(dir, config);
    const task = id ? readTask(ctx, id) : undefined;
    held = !!task && heldOpenForHuman(ctx, task);
  } catch { /* a missing or unreadable task must not stop the host; default to a reapable run */ }
  const result = await sessionHostAdmitted(dir, held);
  writeFileSync(join(dir, "admission.complete"), (config.completionNonce ?? lease) + "\n", { mode: 0o600 });
  finishWorkSync(ctx, lease);
  return result;
}
async function sessionHostAdmitted(dir:string, heldOpen = false):Promise<number> {
  const launch=JSON.parse(readFileSync(join(dir,"session.json"),"utf8")) as SessionLaunch;
  if(launch.cwd.startsWith("~/"))launch.cwd=join(process.env.HOME ?? "",launch.cwd.slice(2));
  const atomic=(name:string,value:string)=>{writeFileSync(join(dir,`${name}.tmp`),value,{mode:0o600});renameSync(join(dir,`${name}.tmp`),join(dir,name));};
  atomic("pid",String(process.pid)); atomic("started",String(Date.now()/1000));
  try { writeSessionVersion(dir, ownProcessIdentity()); } catch { /* optional metadata */ }
  writeFileSync(join(dir,"stdout"),"",{mode:0o600}); writeFileSync(join(dir,"stderr"),"",{mode:0o600});
  const recording=new Recording(dir,{capBytes:launch.capBytes});
  const mask=new SecretMasker(sessionSecrets(process.env,launch.pacerHome ?? dirname(dirname(dirname(dir)))));
  let queue=Promise.resolve(), stopping=false;
  let hub:ViewerHub | undefined;
  let lastController:string|null=null;
  let terminalClosed!:()=>void;
  const closed=new Promise<void>(resolve=>{terminalClosed=resolve;});
  let recordingEnabled=true;
  const disableRecording=()=>{
    recordingEnabled=false;
    recording.disable();
  };
  process.on("uncaughtException",disableRecording);
  process.on("unhandledRejection",disableRecording);
  const removeErrorHandlers=()=>{
    process.off("uncaughtException",disableRecording);
    process.off("unhandledRejection",disableRecording);
  };
  const enqueue=(fn:()=>void|Promise<void>)=>{queue=queue.then(fn).catch(disableRecording);};
  hub=new ViewerHub(()=>wire(FrameType.snapshot,{...recording.snapshot(),controller:hub!.controller,active:hub!.active,viewers:hub!.size}),
    from=>recordingEnabled?recording.since(from):null,enqueue,(kind,label)=>{if(recordingEnabled)try{recording.marker(kind,label);}catch{disableRecording();}},(viewers,controller,active)=>{
      if(controller!==lastController){
        lastController=controller;
        try{writeFileSync(join(dir,'session.activity'),'',{mode:0o600});}catch{/* optional activity */}
      }
      try{atomic('session.state',JSON.stringify({viewers,controller,active,cols:recording.term.cols,rows:recording.term.rows}));}catch{/* optional live metadata */}
    },{
      release:label=>{if(launch.takeover)writeReport(dir,"done",`Handed back by ${label}`,"user");},
      input:(bytes,delivery)=>{
        if(bytes.length)try{
          writeFileSync(join(dir,"session.input"),"",{mode:0o600});
          if(!delivery){
            writeFileSync(join(dir,"session.human-input"),"",{mode:0o600});
            // A submitted line starts a new user turn; the previous turn's completion no longer holds.
            // Terminal replies a viewer sends on attach (escape sequences) are not a turn.
            if(bytes[0]!==0x1b&&bytes.includes(0x0d))clearHeldReport(dir);
          }
        }catch{/* optional input markers */}
        proc.terminal?.write(bytes);
        try{writeFileSync(join(dir,'session.activity'),'',{mode:0o600});}catch{/* optional activity */}
      },
      resize:(cols,rows)=>{
        proc.terminal?.resize(cols,rows);
        try{recording.resize(cols,rows);}catch{disableRecording();}
        try{atomic('session.state',JSON.stringify({viewers:hub!.size,controller:hub!.controller,active:hub!.active,cols,rows}));}catch{/* optional metadata */}
        send(wire(FrameType.resize,{cols,rows}));
      },
    },{pacer:currentVersion(),versions:SESSION_PROTOCOL},{},launch.terminal===true);
  try{atomic('session.state',JSON.stringify({viewers:0,controller:null,active:null,cols:120,rows:40}));}catch{/* optional live metadata */}
  const send=(bytes:Buffer)=>hub!.broadcast(bytes);
  let proc:Bun.Subprocess;
  try {
    if(typeof Bun.Terminal !== "function") throw Error("PTY unavailable");
    proc=Bun.spawn(launch.interactive ? launch.argv : ["/bin/sh","-c",'input="$1"; shift; exec "$@" < "$input"',"pacer-session",existsSync(join(dir,"stdin"))?join(dir,"stdin"):"/dev/null",...launch.argv],{
      cwd:launch.cwd,env:{...nativeTerminalEnv(process.env,Array.isArray(launch.keepColor)?launch.keepColor:[]),PWD:launch.cwd},
      terminal:{cols:120,rows:40,name:"xterm-256color",data(_term,data){
        try {
          // Count every redraw, even while masking or line normalization buffers output.
          writeFileSync(join(dir,"session.activity"),"",{mode:0o600});
          if(!recordingEnabled) return;
          const chunk=mask.push(Buffer.from(data));
          if(chunk.length) enqueue(async()=>{if(recordingEnabled)await recording.output(chunk);send(wire(FrameType.output,chunk));});
        } catch { disableRecording(); }
      },exit(){terminalClosed();}},
    });
  } catch (error) {
    if (launch.interactive) {
      removeErrorHandlers();
      await recording.close();
      writeFileSync(join(dir, "stderr"), `pacer: interactive mode requires PTY support: ${String(error)}\n`, {mode: 0o600});
      atomic("session.ended",String(Date.now()/1000));
      atomic("exit", "127");
      return 127;
    }
    // Missing PTY support must retain the pipe wrapper's exit/stdout contract.
    removeErrorHandlers();
    await recording.close();
    for(const f of ["session.log","session.log.1","session.ckpt"]) rmSync(join(dir,f),{force:true});
    writeFileSync(join(dir,"session.host"),"none",{mode:0o600});
    const script=join(dir,"run.sh");writeFileSync(script,WRAPPER_SH,{mode:0o700});
    const fallback=Bun.spawn(["/bin/sh",script,dir,...launch.argv],{cwd:launch.cwd,env:process.env,stdin:"ignore",stdout:"ignore",stderr:"ignore"});
    const stop=()=>killTree(fallback.pid,"SIGTERM");
    for(const sig of ["SIGTERM","SIGINT","SIGHUP"] as const) process.on(sig,stop);
    try {return await fallback.exited;} finally {for(const sig of ["SIGTERM","SIGINT","SIGHUP"] as const) process.off(sig,stop);}
  }
  const stop=()=>{stopping=true;killTree(proc.pid,"SIGTERM");};
  for(const sig of ["SIGTERM","SIGINT","SIGHUP"] as const) process.on(sig,stop);
  atomic("child",String(proc.pid));
  try {writeFileSync(join(dir,"session.host"),"builtin",{mode:0o600});} catch { /* optional session metadata */ }
  // The host answers terminal queries itself; the hub strips clients' replies. xterm supplies fixed DA replies.
  recording.term.onData(reply=>{if(isCursorReport(reply))hub!.answeredCursorReport();proc.terminal?.write(reply);});
  for(const code of [10,11]) recording.term.parser.registerOscHandler(code,body=>{
    if(body!=="?") return false;
    proc.terminal?.write(`\x1b]${code};rgb:${code===10?"ffff/ffff/ffff":"0000/0000/0000"}\x1b\\`);return true;
  });
  let path:string | undefined;
  try { path=socketPath(dir); } catch { /* unavailable socket directory does not stop the PTY */ }
  const server=createServer(socket=>{
    hub!.add(socket);
  });
  server.on("error",()=>{/* attach is optional; the PTY continues */});
  try {
    if(!path) throw Error("session socket unavailable");
    await new Promise<void>((resolve,reject)=>{server.once("error",reject);server.listen(path!,()=>{server.off("error",reject);resolve();});});
    chmodSync(path!,0o600);
    if(path && path!==join(dir,"session.sock")) writeFileSync(join(dir,"session.sock.path"),path,{mode:0o600});
  } catch { /* a socket failure must never terminate the attempt */ }
  // Completion is also consumed here so reporting still ends the TUI if its supervisor died.
  let escalation: ReturnType<typeof setTimeout> | undefined;
  const reports = launch.interactive && launch.interactionMode !== "conversation" && !heldOpen ? setInterval(() => {
    const report = readReport(dir);
    if (!stopping && (report?.status === "done" || report?.status === "failed")) {
      stop();
      escalation = setTimeout(() => killTree(proc.pid, "SIGKILL"), 5000);
    }
  }, 100) : undefined;
  let code: number;
  let endedAt:number|undefined;
  try { code = await proc.exited; endedAt=Date.now()/1000; atomic("session.ended",String(endedAt)); }
  finally { if (reports) clearInterval(reports); if (escalation) clearTimeout(escalation); }
  // Process exit and PTY EOF are separate. Bound the drain if a descendant holds the slave.
  await Promise.race([closed,Bun.sleep(250)]);
  proc.terminal?.close();
  try {
    if(recordingEnabled) {
      const tail=mask.flush(); if(tail.length) enqueue(async()=>{await recording.output(tail);send(wire(FrameType.output,tail));});
    }
  } catch { disableRecording(); }
  await queue;
  const result=stopping?143:code;atomic("exit",String(result));
  server.close();
  // The exit frame carries the session's real end time so viewers date the exit truthfully.
  await Promise.race([hub.end(result,endedAt),Bun.sleep(250)]);
  hub.destroy();
  try { await recording.close(); } catch { disableRecording(); }
  if(path) rmSync(path,{force:true});rmSync(join(dir,"session.sock.path"),{force:true});
  for(const sig of ["SIGTERM","SIGINT","SIGHUP"] as const) process.off(sig,stop);
  removeErrorHandlers();
  return result;
}
