import { afterEach, expect, test } from "bun:test";
import { mkdirSync, rmSync } from "node:fs";
import { join } from "node:path";
import { callOp } from "../src/api/ops";
import { callV2Op, v2Hello } from "../src/api/v2-compat";
import { eventsSince, liveSnapshot } from "../src/api/events";
import { toV2Snapshot } from "../src/api/v2-compat";
import { publish } from "../src/link/publish";
import { startServer } from "../src/serve/http";
import { HttpClient } from "../src/api/http-client";
import { helloBody } from "../src/api/protocol";
import { APP_OLDER_THAN_SERVICE, APP_OLDER_THAN_SERVICE_MESSAGE, LATEST_RELEASE_URL, appOlderThan, createDesktopUpdateRuntime, bindDesktopUpdateRuntime, type NativeAuthorityProvider, type VerifiedNativeSession } from "../src/update/desktop/service";
import * as oldClient from "./fixtures/desktop-update/v0.22.0-update-view";
import { FrameDecoder, encodeFrame, parseAdapterCommand, type VerifiedPipeFactory, type AdapterCommand } from "../src/update/desktop/adapter";
import { requestRestart } from "../src/update/desktop/policy";
import { readUpdate, writeUpdate } from "../src/update/desktop/store";
import type { Candidate, Installation, UpdateStatus } from "../src/update/desktop/types";
import { fakeCtx } from "./helpers";

const candidate: Candidate = { version: "1.1.0", arch: "aarch64", sha256: "a".repeat(64), signature: "private-signature", url: "https://example.invalid/private-archive", protocolMajors: [3], rollbackCompatible: true, notes: "New release" };
const cleanups: (() => void)[] = [];
afterEach(() => { for (const fn of cleanups.splice(0)) fn(); });
function deferred<T>() { let resolve!: (v:T) => void; const promise = new Promise<T>(r=>{resolve=r;}); return {promise,resolve}; }
/**
 * The service no longer starts desktop updates (ADR 0034). What remains is the inbound path: an
 * older version's helper installed this release and left a transaction in a pending phase, which
 * this service recovers through the helper and ends in `complete`/`restored`.
 */
function fixture(options: { ownership?: "managed"|"attached"; hold?: Promise<void>; late?: boolean; outcome?: "committed"|"restored"|"recovery-failed"; attempted?: boolean; publish?: (status: UpdateStatus) => Promise<void>; release?: () => Promise<void>; version?: string; serviceVersion?: string } = {}) {
  const ctx = fakeCtx(); mkdirSync(ctx.pacerHome);
  const installation: Installation = { id: "desktop", appPath: "/tmp/private-desktop.app", bundleId:"dev.pacer.desktop", ownerUid:process.getuid?.()??0, arch:"aarch64", pacerHome:ctx.pacerHome, port:7433, serviceLabel:"com.pacer.serve", ownership:options.ownership??"managed", version:options.version??"1.0.0" };
  const closed=deferred<void>(); let visible=!options.late; let alive=true, boot="boot-1", now=100, reconnects=0;
  const session: VerifiedNativeSession = { installation, desktopClientId:"native-desktop", sessionId:"native-session", bootId:boot,
    desktop:{pid:101,bootId:boot,birth:"desktop-birth"},service:{pid:102,bootId:boot,birth:"service-birth"}, alive:()=>alive, closed:closed.promise };
  const handovers:string[]=[];
  const calls:string[]=[], commands:AdapterCommand[]=[], publications:unknown[]=[], scheduled:{delay:number;callback:()=>void}[]=[];
  let currentSession = session, held: string | null = null;
  const native: NativeAuthorityProvider = { sessions:()=>visible?[currentSession]:[], subscribe:()=>()=>{}, reverify:async()=>{if(!alive)throw Error("gone");},
    authorizeInstall:async()=>true,
    verifyOutcome:async(_s,_r,outcome)=>({ installation:{ ...installation, version:outcome==="committed"?candidate.version:installation.version }, attempted:options.attempted??true }),
    broadcastEvent: async () => {},
  };
  const factory: VerifiedPipeFactory = { capabilities:new Set(["check","download","install","recover"]), async open() {
    let out!:ReadableStreamDefaultController<Uint8Array>, command:AdapterCommand, seq=0;
    const exited=deferred<number>(),decoder=new FrameDecoder();
    const emit=(data:Record<string,unknown>)=>out.enqueue(encodeFrame({schema:command.schema,commandId:command.commandId,installationId:command.installationId,transactionId:command.transactionId,revision:command.revision,nonce:command.nonce,sequence:seq++,...data}));
    const finish=()=>{out.close();exited.resolve(0);};
    return {identity:{version:"1.0.0",bundleId:"dev.pacer.desktop",arch:"aarch64"},stdout:new ReadableStream({start(c){out=c;}}),exited:exited.promise,abort(){calls.push("abort");},stdin:new WritableStream({async write(bytes){
      for(const value of decoder.push(bytes)){
        command=parseAdapterCommand(value);commands.push(command);emit({kind:"hello",version:"1.0.0",bundleId:"dev.pacer.desktop",arch:"aarch64"});
        await options.hold;
        if(command.command==="recover"){emit({kind:"outcome",outcome:options.outcome??"committed"});finish();}
      }
    }})};
  }};
  const runtime=createDesktopUpdateRuntime(()=>ctx,{native,adapter:factory,clock:{nowS:()=>now,monotonicMs:()=>now*1000,bootId:()=>boot},random:()=>0,
    schedule:(callback,delay)=>{scheduled.push({callback,delay});return()=>{};},publish:async status=>{await options.publish?.(status);publications.push(status);},
    admission:{reserveIdle:async()=>{calls.push("reserve");return{reserved:true,blockers:[]};},
      releaseReservation:async()=>{calls.push("release");await options.release?.();held=null;},reconcileAdmission:async()=>{},currentReservation:()=>held},
    handover:async()=>{handovers.push(readUpdate(ctx,"desktop").phase);return{summary:"handed over"};},
    serviceVersion:options.serviceVersion??"1.0.0",
  });
  const unbind=bindDesktopUpdateRuntime(ctx,runtime);cleanups.push(runtime.stop); cleanups.push(unbind);
  const journal=(tx:string)=>join(ctx.pacerHome,"desktop-updates","native","desktop",tx);
  return {ctx,runtime,session,native,factory,unbind,commands,calls,publications,scheduled,handovers,journal,
    get held(){return held;},
    register(){visible=true;},
    /** A transaction an older version's updater left behind: record, reservation and (by default) its helper journal folder. */
    seedPending(phase:"waiting"|"reserved"|"installing"|"recovery-failed",seed:{journal?:boolean;error?:{code:string;message:string}}={}){
      const value=readUpdate(ctx,"desktop");const ready=writeUpdate(ctx,{...value,phase:"ready",candidate,downloadedBytes:10,totalBytes:10,checkedAt:100},value.revision);
      const waiting=requestRestart(ready,{installationId:"desktop",requestId:"old-restart",expectRevision:ready.revision,version:candidate.version,clientId:"native-desktop"},boot);
      const saved=writeUpdate(ctx,{...waiting,phase,...(seed.error?{error:seed.error}:{})},ready.revision);
      if(phase!=="waiting")held=saved.transactionId;
      if(seed.journal!==false)mkdirSync(journal(saved.transactionId!),{recursive:true,mode:0o700});
      return saved.transactionId!;
    },
    stopDesktop(){alive=false;closed.resolve();},reconnectDesktop(){currentSession={...session,sessionId:`native-session-${++reconnects+1}`};alive=true;visible=true;},setBoot(value:string){boot=value;},setNow(value:number){now=value;},
    request(id:string){return{installationId:"desktop",requestId:id,expectRevision:runtime.status("desktop").revision};},
  };
}
const REFUSED = { code: "not_allowed", message: "The desktop app manages its own updates", hint: expect.stringContaining("Settings > Updates") };

test("the five initiating operations refuse with the app hint and start nothing", async () => {
  const f = fixture(); await f.runtime.start(); await f.runtime.settled();
  const base = f.request("refused");
  for (const [op, params] of [["desktop.update.check", base], ["desktop.update.download", base], ["desktop.update.restart", { ...base, version: "1.1.0" }],
    ["desktop.update.cancel", base], ["desktop.update.configure", { ...base, autoDownload: false }]] as const) {
    await expect(callOp(f.ctx, op, params)).rejects.toMatchObject(REFUSED);
  }
  // The same refusal without a running service: the hint never depends on native authority.
  const bare = fakeCtx();
  await expect(callOp(bare, "desktop.update.check", base)).rejects.toMatchObject(REFUSED);
  // Direct runtime calls refuse the same way.
  await expect(f.runtime.check(base)).rejects.toMatchObject(REFUSED);
  expect(() => f.runtime.configure({ ...base, autoDownload: true })).toThrow("The desktop app manages its own updates");
  await f.runtime.settled();
  expect(f.commands).toEqual([]); expect(f.calls).toEqual([]);
  expect(readUpdate(f.ctx, "desktop")).toMatchObject({ phase: "idle", revision: 0, requestHistory: [] });
});

test("ticks never check, download or install, however long the service runs", async () => {
  const f = fixture(); await f.runtime.start();
  for (const now of [100, 200, 100 + 86_400 * 2, 100 + 86_400 * 30]) { f.setNow(now); await f.runtime.tick(); await f.runtime.settled(); }
  f.reconnectDesktop(); await f.runtime.tick(); await f.runtime.settled();
  expect(f.commands).toEqual([]); expect(f.calls).toEqual([]);
});

test("status keeps its shape: idle with no update actions when nothing is in flight", async () => {
  const f = fixture(); await f.runtime.start();
  const status = f.runtime.status("desktop");
  expect(Object.keys(status).sort()).toEqual(["actions", "autoDownload", "blockers", "checkedAt", "current", "downloadedBytes", "error", "installationId", "ownership", "phase", "releaseNotes", "revision", "target", "totalBytes", "transactionId"]);
  expect(status).toMatchObject({ phase: "idle", actions: [], target: null, error: null, transactionId: null, current: "1.0.0" });
});

test("a stale ready, error or interrupted record from the old updater shows idle, never update available", async () => {
  for (const seeded of [
    { phase: "ready" as const, candidate, downloadedBytes: 10, totalBytes: 10, checkedAt: 100 },
    { phase: "error" as const, candidate, error: { code: "update_failed", message: "The update couldn't be installed" } },
    { phase: "idle" as const, candidate, checkedAt: 100 },
    { phase: "downloading" as const, candidate, downloadedBytes: 5, totalBytes: 10 },
  ]) {
    const f = fixture({ late: true }); const value = readUpdate(f.ctx, "desktop");
    writeUpdate(f.ctx, { ...value, ...seeded }, value.revision);
    await f.runtime.start(); f.register(); await f.runtime.tick(); await f.runtime.settled();
    const status = f.runtime.status("desktop");
    expect(status).toMatchObject({ phase: "idle", target: null, releaseNotes: null, error: null, actions: [], downloadedBytes: 0, totalBytes: null });
    expect(f.commands).toEqual([]);
  }
});

test("new operations are v3 only; public desktop registration never establishes native authority", async()=>{
  const ctx=fakeCtx();
  expect(helloBody().ops).toContain("desktop.update.check");expect(v2Hello().ops).not.toContain("desktop.update.check");
  await callOp(ctx,"client.register",{kind:"desktop",version:"1.0.0"});
  await expect(callOp(ctx,"desktop.update.status",{installationId:"desktop"})).rejects.toMatchObject({code:"not_allowed"});
  await expect(callV2Op(ctx,"desktop.update.status",{installationId:"desktop"})).rejects.toMatchObject({code:"unknown_op"});
  for(const extra of [{appPath:"/tmp/forged.app"},{url:"https://evil.invalid"},{publicKey:"forged"},{clientId:"forged"}]){
    await expect(callOp(ctx,"desktop.update.restart",{installationId:"desktop",requestId:"restart",expectRevision:0,version:"1.1.0",...extra})).rejects.toMatchObject({code:"invalid_input"});
  }
});

test("an inbound transaction recovers through the helper, completes, releases and hands over once", async () => {
  const f = fixture(); const tx = f.seedPending("installing");
  await f.runtime.start(); await f.runtime.settled(); await Bun.sleep(0);
  expect(f.commands.map(c => [c.command, c.transactionId])).toEqual([["recover", tx]]);
  expect(readUpdate(f.ctx, "desktop")).toMatchObject({ phase: "complete", transactionId: tx });
  expect(f.calls).toEqual(["release"]); expect(f.held).toBeNull();
  expect(f.handovers).toEqual(["complete"]);
  expect(f.runtime.status("desktop")).toMatchObject({ phase: "idle", actions: [], current: "1.1.0" });
});

test("while an inbound transaction is in flight, status reports its real phase", async () => {
  const hold = deferred<void>(), f = fixture({ hold: hold.promise }); const tx = f.seedPending("reserved");
  await f.runtime.start();
  for (let i = 0; i < 100 && f.commands.length === 0; i++) await Bun.sleep(1);
  expect(f.runtime.status("desktop")).toMatchObject({ phase: "reserved", transactionId: tx, target: "1.1.0", actions: [] });
  // A tick while the helper works releases nothing.
  await f.runtime.tick(); expect(f.held).toBe(tx);
  hold.resolve(); await f.runtime.settled();
  expect(readUpdate(f.ctx, "desktop").phase).toBe("complete");
});

test("late native discovery retries failed verification before recovering the inbound transaction", async()=>{
  const f=fixture({late:true}); const tx=f.seedPending("installing");
  await f.runtime.start();
  const verify=f.native.reverify;
  f.native.reverify=async()=>{throw Error("native startup still settling");};
  f.register();
  await f.runtime.tick();
  expect(f.runtime.status("desktop").actions).toEqual([]);
  expect(f.commands).toEqual([]); expect(f.held).toBe(tx);
  f.native.reverify=verify;
  await f.runtime.tick(); await f.runtime.settled();
  expect(f.commands.map(c=>c.command)).toEqual(["recover"]);
  expect(readUpdate(f.ctx,"desktop").phase).toBe("complete");
});

test("notification outages during recovery retry the latest status without repeating work", async () => {
  let offline = true;
  const f = fixture({ publish: async () => { if (offline) throw Error("private outbox failure"); } });
  f.seedPending("installing");
  await f.runtime.start(); await f.runtime.settled();
  expect(f.runtime.status("desktop").error?.code).toBe("notification_failed");
  offline = false;
  await f.runtime.tick(); await f.runtime.settled();
  expect(f.publications.at(-1)).toMatchObject({ phase: "idle", error: null });
  expect(f.commands.map(c => c.command)).toEqual(["recover"]);
  expect(JSON.stringify(f.runtime.status("desktop"))).not.toContain("private outbox failure");
});

test("failed terminal reservation release retries cleanup without recovering again", async () => {
  let blocked = true;
  const f = fixture({ release: async () => { if (blocked) throw Error("temporary admission failure"); } });
  const tx = f.seedPending("installing");
  await f.runtime.start(); await f.runtime.settled();
  expect(readUpdate(f.ctx, "desktop")).toMatchObject({ phase: "complete", transactionId: tx });
  expect(f.runtime.status("desktop").error?.code).toBe("coordination_failed");
  expect(f.handovers).toEqual([]);
  blocked = false;
  await f.runtime.tick(); await f.runtime.settled();
  expect(f.runtime.status("desktop")).toMatchObject({ phase: "idle", error: null, actions: [] });
  expect(f.held).toBeNull();
  expect(f.commands.filter(c => c.command === "recover")).toHaveLength(1);
});

test("a coordination failure on one installation does not poison another", async () => {
  const f = fixture();
  const other: VerifiedNativeSession = { ...f.session, sessionId: "other-session", desktopClientId: "other-client",
    installation: { ...f.session.installation, id: "other-desktop", appPath: "/tmp/other-desktop.app" } };
  f.native.sessions = () => [f.session, other];
  await f.runtime.start();
  const reverify = f.native.reverify;
  f.native.reverify = async session => { if (session.installation.id === "desktop") throw Error("temporary observation failure"); };
  f.scheduled.at(-1)!.callback(); await Bun.sleep(0);
  f.native.sessions = () => { throw Error("private native registry failure"); };
  await f.runtime.tick();
  f.native.sessions = () => [f.session, other];
  await f.runtime.tick();
  expect(f.runtime.status("desktop")).toMatchObject({ actions: [], error: { code: "coordination_failed" } });
  expect(f.runtime.status("other-desktop")).toMatchObject({ phase: "idle", error: null });
  f.native.reverify = reverify;
  await f.runtime.tick();
  expect(f.runtime.status("desktop")).toMatchObject({ phase: "idle", error: null });
  expect(JSON.stringify(f.runtime.status("desktop"))).not.toContain("private native registry failure");
});

test("failed startup stays unavailable and never arms automatic work",async()=>{
  const f=fixture();f.native.reverify=async()=>{throw Error("private identity failure");};
  await f.runtime.start();await f.runtime.tick();
  await expect(f.runtime.check({installationId:"desktop",requestId:"check",expectRevision:0})).rejects.toMatchObject({code:"not_allowed"});
  expect(f.commands).toEqual([]);expect(f.runtime.status("desktop").actions).toEqual([]);expect(JSON.stringify(f.runtime.status("desktop"))).not.toContain("private identity failure");
});

test("attached installation recovery never reserves or releases the external service",async()=>{
  const f=fixture({ownership:"attached"});f.seedPending("installing");
  await f.runtime.start();await f.runtime.settled();
  expect(f.calls).toEqual([]);expect(readUpdate(f.ctx,"desktop").phase).toBe("complete");
});

test("late native registration recovers the recorded transaction without replaying restart",async()=>{
  const f=fixture({late:true});const tx=f.seedPending("installing");await f.runtime.start();
  f.register();await f.runtime.tick();await f.runtime.settled();
  expect(f.commands.map(c=>c.command)).toEqual(["recover"]);expect(f.commands[0].transactionId).toBe(tx);
  expect(readUpdate(f.ctx,"desktop").phase).toBe("complete");expect(f.calls).toEqual(["release"]);
});

test("a waiting restart left by the old service is reset to idle at start, before any desktop connects",async()=>{
  const f=fixture({late:true});f.seedPending("waiting");await f.runtime.start();
  expect(readUpdate(f.ctx,"desktop")).toMatchObject({phase:"idle",transactionId:null,candidate:null,requestId:null});
  // No reservation was held for it, so none is released, and nothing is installed.
  expect(f.calls).toEqual([]);
  f.register();await f.runtime.tick();await f.runtime.settled();
  expect(f.commands).toEqual([]);expect(f.runtime.status("desktop")).toMatchObject({phase:"idle",actions:[]});
});

test("outcome proof cannot change any immutable installation identity",async()=>{
  for(const changed of [{port:7434},{ownership:"attached" as const},{ownerUid:999},{arch:"x86_64" as const},{serviceLabel:"forged"},{bundleId:"forged"}]){
    const f=fixture();f.native.verifyOutcome=async()=>({installation:{...f.session.installation,version:candidate.version,...changed},attempted:true});
    const tx=f.seedPending("installing");await f.runtime.start();await f.runtime.settled();
    expect(readUpdate(f.ctx,"desktop")).toMatchObject({phase:"recovery-failed",error:{code:"handoff_uncertain"}});expect(f.calls).toEqual([]);expect(f.held).toBe(tx);
  }
});

test("v3 snapshot and events expose safe state; v2 remains frozen",async()=>{
  const f=fixture();const value=readUpdate(f.ctx,"desktop");
  writeUpdate(f.ctx,{...value,phase:"ready",candidate,downloadedBytes:10,totalBytes:10,checkedAt:100},value.revision);
  await f.runtime.start();const status=f.runtime.status("desktop");
  expect(status).toMatchObject({phase:"idle",target:null,actions:[]});
  const model=await liveSnapshot(f.ctx);expect(model.snapshot.desktopUpdates).toEqual([status]);expect(toV2Snapshot(model.snapshot)).not.toHaveProperty("desktopUpdates");
  await publish(f.ctx,[{type:"entity",data:{kind:"desktop.update",id:"desktop",value:status}}]);
  const v3=eventsSince(f.ctx,0,3),v2=eventsSince(f.ctx,0,2);
  expect(v3.events.find(e=>e.type==="desktop.update")?.data).toEqual(status);expect(v2.events.some(e=>e.type==="desktop.update")).toBe(false);
  const wire=JSON.stringify({desktopUpdates:model.snapshot.desktopUpdates,events:v3.events});
  for(const secret of [candidate.url,candidate.signature,candidate.sha256,candidate.notes,f.session.installation.appPath,f.session.installation.pacerHome])expect(wire).not.toContain(secret);
});

test("HTTP v3 transport reaches the service engine; v2 and forged authority remain refused",async()=>{
  const f=fixture();f.unbind();const server=startServer(()=>f.ctx,{port:0,pumpMs:0,opDeps:{desktopUpdates:f.runtime}});cleanups.push(server.stop);await f.runtime.start();
  const v3=new HttpClient(`http://127.0.0.1:${server.port}`,server.token,{protocol:3}),v2=new HttpClient(`http://127.0.0.1:${server.port}`,server.token);cleanups.push(()=>{v3.close();v2.close();});
  expect((await v3.hello()).ops).toContain("desktop.update.status");expect((await v2.hello()).ops).not.toContain("desktop.update.status");
  expect(await v3.call("desktop.update.status",{installationId:"desktop"})).toMatchObject({phase:"idle",actions:[]});
  await expect(v2.call("desktop.update.status",{installationId:"desktop"})).rejects.toMatchObject({code:"unknown_op"});
  await expect(v3.call("desktop.update.check",{...f.request("forged"),appPath:"/tmp/forged.app"})).rejects.toMatchObject({code:"invalid_input"});
  await expect(v3.call("desktop.update.check",f.request("check"))).rejects.toMatchObject(REFUSED);
  expect(f.commands).toEqual([]);
  expect((await v3.snapshot()).snapshot).toHaveProperty("desktopUpdates");expect((await v2.snapshot()).snapshot).not.toHaveProperty("desktopUpdates");
});

test("recovery acquisition failure retains an already-authorized reservation while retries remain",async()=>{
  const f=fixture({late:true});const tx=f.seedPending("installing");f.factory.open=async()=>{throw Error("helper unavailable");};
  await f.runtime.start();f.register();await f.runtime.tick();await f.runtime.settled();
  expect(readUpdate(f.ctx,"desktop")).toMatchObject({phase:"recovery-failed",error:{code:"handoff_uncertain"}});
  expect(f.calls).toEqual([]);expect(f.held).toBe(tx);
});

test("transient recovery connection failure is retried with fresh proof and backoff", async () => {
  const f = fixture({ late: true, outcome: "restored" });
  f.seedPending("installing");
  const open = f.factory.open;
  let attempts = 0;
  f.factory.open = async (...args) => {
    if (++attempts === 1) throw Error("native recovery still settling");
    return open(...args);
  };
  await f.runtime.start(); f.register();
  await f.runtime.tick(); await f.runtime.settled();
  expect(f.runtime.status("desktop").phase).toBe("recovery-failed");
  expect(f.calls).toEqual([]);
  await f.runtime.tick(); await f.runtime.settled();
  expect(attempts).toBe(1);
  f.setNow(102);
  await f.runtime.tick(); await f.runtime.settled();
  expect(attempts).toBe(2);
  expect(readUpdate(f.ctx, "desktop").phase).toBe("restored");
  expect(f.runtime.status("desktop").phase).toBe("idle");
  expect(f.commands.map(command => command.command)).toEqual(["recover"]);
  expect(f.calls).toEqual(["release"]);
});

test("persistent recovery connection failures spend a bounded budget, then release and reset", async () => {
  const f = fixture({ late: true }); f.seedPending("installing");
  let attempts = 0;
  f.factory.open = async () => { attempts++; throw Error("unavailable"); };
  await f.runtime.start(); f.register();
  for (let i = 0; i < 10; i++) {
    f.setNow(100 + i * 60);
    await f.runtime.tick(); await f.runtime.settled();
  }
  expect(attempts).toBe(5);
  expect(f.calls).toEqual(["release"]); expect(f.held).toBeNull();
  expect(readUpdate(f.ctx, "desktop")).toMatchObject({ phase: "idle", transactionId: null, error: null });
  expect(f.runtime.status("desktop")).toMatchObject({ phase: "idle", actions: [] });
});

test("a confirmed native recovery failure is released and reset, never retried", async () => {
  const f = fixture({ late: true, outcome: "recovery-failed" }); f.seedPending("installing");
  await f.runtime.start(); f.register();
  await f.runtime.tick(); await f.runtime.settled();
  // The helper's own verdict is final: the next pass releases the reservation and resets the record.
  await f.runtime.tick(); await f.runtime.settled();
  f.setNow(1000);
  await f.runtime.tick(); await f.runtime.settled();
  expect(f.commands.map(command => command.command)).toEqual(["recover"]);
  expect(f.calls).toEqual(["release"]); expect(f.held).toBeNull();
  expect(readUpdate(f.ctx, "desktop")).toMatchObject({ phase: "idle", transactionId: null, error: null });
  expect(f.handovers).toEqual([]);
});

test("grantless preparation abort does not quarantine an unattempted candidate",async()=>{
 for(const attempted of [false,true]){
  const f=fixture({outcome:"restored",attempted});f.seedPending("installing");await f.runtime.start();await f.runtime.settled();
  expect(readUpdate(f.ctx,"desktop").phase).toBe("restored");
  expect(readUpdate(f.ctx,"desktop").failedVersion).toBe(attempted?candidate.version:null);
 }
});

test("adoption projects inspected ownership change and cancels with its separate revision",async()=>{
 const f=fixture({ownership:"attached"});
 f.native.inspectAdoption=()=>({target:f.session.installation,nativeSessionId:f.session.sessionId,desktopClientId:f.session.desktopClientId,bootId:f.session.bootId,desktop:f.session.desktop,service:f.session.service,serviceVersion:"1.0.0",oldServiceExecutable:"/opt/pacer",newServiceExecutable:f.session.installation.appPath+"/Contents/Resources/pacer"});
 f.native.authorizeAdoption=async()=>true;f.native.verifyAdoptionOutcome=async()=>({installation:f.session.installation,attempted:false});
 (f.factory.capabilities as Set<string>).add("adopt");(f.factory.capabilities as Set<string>).add("recover-adoption");
 await f.runtime.start();expect(f.runtime.status("desktop").actions).toEqual(["adopt"]);
 expect(f.runtime.status("desktop").adoption).toMatchObject({phase:"available",currentServiceExecutable:"/opt/pacer",replacementServiceExecutable:"/tmp/private-desktop.app/Contents/Resources/pacer"});
 const status=await callOp(f.ctx,"desktop.update.adopt",f.request("adoption")) as ReturnType<typeof f.runtime.status>;
 expect(status.actions).toEqual(["adoptCancel"]);expect(status.adoption?.phase).toBe("waiting");
 await expect(f.runtime.check(f.request("blocked"))).rejects.toMatchObject(REFUSED);
 const cancelled=await callOp(f.ctx,"desktop.update.adoptCancel",{installationId:"desktop",requestId:"cancel-adoption",expectRevision:status.adoption!.revision}) as ReturnType<typeof f.runtime.status>;
 expect(cancelled.adoption?.phase).toBe("cancelled");expect(v2Hello().ops).not.toContain("desktop.update.adopt");
 expect(JSON.stringify(cancelled)).not.toContain("native-session");expect(JSON.stringify(cancelled)).not.toContain("desktop-birth");
});

test("old installation request replays its committed adoption after service restart without old native authority",async()=>{
 const f=fixture({ownership:"attached"});const {beginAdoption,transitionAdoption}=await import("../src/update/desktop/adoption-store");
 const request={installationId:"desktop",requestId:"original-adopt",expectRevision:readUpdate(f.ctx,"desktop").revision};
 const source={target:f.session.installation,nativeSessionId:f.session.sessionId,desktopClientId:f.session.desktopClientId,bootId:f.session.bootId,desktop:f.session.desktop,service:f.session.service,serviceVersion:"1.0.0",oldServiceExecutable:"/opt/pacer",newServiceExecutable:f.session.installation.appPath+"/Contents/Resources/pacer"};
 let value=beginAdoption(f.ctx,request,source);value=transitionAdoption(f.ctx,"desktop",value.revision,"reserved");value=transitionAdoption(f.ctx,"desktop",value.revision,"verifying");transitionAdoption(f.ctx,"desktop",value.revision,"committed",{resultingInstallationId:"managed-installation"});f.unbind();
 const runtime=createDesktopUpdateRuntime(()=>f.ctx,{native:{sessions:()=>[],subscribe:()=>()=>{},reverify:async()=>{throw Error("no old native authority");},broadcastEvent:async()=>{}},schedule:()=>()=>{},publish:async()=>{}});const unbind=bindDesktopUpdateRuntime(f.ctx,runtime);cleanups.push(unbind,runtime.stop);await runtime.start();
 const result=await callOp(f.ctx,"desktop.update.adopt",request) as ReturnType<typeof runtime.status>;expect(result.adoption).toMatchObject({phase:"committed",previousInstallationId:"desktop",resultingInstallationId:"managed-installation"});expect(runtime.listStatuses()).toHaveLength(1);
 await expect(callOp(f.ctx,"desktop.update.adopt",{...request,requestId:"new-permission"})).rejects.toMatchObject({code:"not_allowed"});
});

test("terminal adoption history cannot authorize retry without a fresh native inspection", async () => {
 const f=fixture({ownership:"attached"});
 const source={target:f.session.installation,nativeSessionId:f.session.sessionId,desktopClientId:f.session.desktopClientId,bootId:f.session.bootId,desktop:f.session.desktop,service:f.session.service,serviceVersion:"1.0.0",oldServiceExecutable:"/opt/pacer",newServiceExecutable:f.session.installation.appPath+"/Contents/Resources/pacer"};
 f.native.inspectAdoption=()=>source;
 f.native.authorizeAdoption=async()=>true;f.native.verifyAdoptionOutcome=async()=>({installation:f.session.installation,attempted:false});
 (f.factory.capabilities as Set<string>).add("adopt");(f.factory.capabilities as Set<string>).add("recover-adoption");
 await f.runtime.start();
 const waiting=await f.runtime.adopt(f.request("adopt-once"));
 await f.runtime.adoptCancel({installationId:"desktop",requestId:"cancel-once",expectRevision:waiting.adoption!.revision});
 let inspections=0;
 f.native.inspectAdoption=()=>{inspections++;return {...source,oldServiceExecutable:"/opt/verified-current-pacer"};};
 const retry=f.runtime.status("desktop");
 expect(inspections).toBe(1);expect(retry.actions).toContain("adopt");
 expect(retry.adoption?.currentServiceExecutable).toBe("/opt/verified-current-pacer");
 f.native.inspectAdoption=()=>{throw Error("native registration changed");};
 const unavailable=f.runtime.status("desktop");
 expect(unavailable.actions).not.toContain("adopt");
 expect(unavailable.adoption).toMatchObject({phase:"cancelled",currentServiceExecutable:"/opt/pacer"});
 expect(JSON.stringify(unavailable)).not.toContain("native registration changed");
});

test("recovery owns a reserved transaction even if its discovered desktop exits", async () => {
  const hold = deferred<void>(), f = fixture({ hold: hold.promise });
  f.seedPending("reserved");
  await f.runtime.start();
  for (let i = 0; i < 100 && f.commands.length === 0; i++) await Bun.sleep(1);
  expect(f.commands[0].command).toBe("recover");
  f.stopDesktop();
  await Bun.sleep(10);
  const aborted = f.calls.includes("abort");
  hold.resolve(); await f.runtime.settled();
  expect(aborted).toBe(false);
  expect(readUpdate(f.ctx, "desktop").phase).toBe("complete");
});

test("a restored or recovering update signals no handover",async()=>{
  const f=fixture({outcome:"restored"});f.seedPending("installing");await f.runtime.start();await f.runtime.settled();await Bun.sleep(0);
  expect(readUpdate(f.ctx,"desktop").phase).toBe("restored");expect(f.handovers).toEqual([]);
  const g=fixture();g.seedPending("installing");await g.runtime.start();await g.runtime.settled();await Bun.sleep(0);
  // Recovery that ends committed is the new service's native commit signal: exactly one handover.
  expect(readUpdate(g.ctx,"desktop").phase).toBe("complete");expect(g.handovers).toEqual(["complete"]);
});

test("an unproven commit outcome hands nothing over",async()=>{
  const f=fixture();f.seedPending("installing");
  f.native.verifyOutcome=async()=>{throw Error("outcome could not be verified");};
  await f.runtime.start();await f.runtime.settled();await Bun.sleep(0);
  expect(readUpdate(f.ctx,"desktop").phase).not.toBe("complete");
  expect(f.handovers).toEqual([]);
});

test("a committed update whose reservation release fails signals no handover",async()=>{
  const f=fixture({release:async()=>{throw Error("release failed");}});f.seedPending("installing");
  await f.runtime.start();await f.runtime.settled();await Bun.sleep(0);
  expect(readUpdate(f.ctx,"desktop").phase).toBe("complete");expect(f.handovers).toEqual([]);
});

test("a hand-installed target clears the stale failed update and persists it", async () => {
  const f=fixture();
  const initial=readUpdate(f.ctx,"desktop");
  writeUpdate(f.ctx,{...initial,phase:"error",candidate,checkedAt:100,downloadedBytes:10,totalBytes:10,
    error:{code:"update_failed",message:"The update couldn't be installed"}},initial.revision);
  const before=readUpdate(f.ctx,"desktop");
  // The desktop and service were installed by hand, so the next registration reports the target version.
  f.session.installation.version=candidate.version;
  await f.runtime.start();
  expect(f.runtime.status("desktop")).toMatchObject({phase:"idle",target:null,error:null,current:candidate.version});
  expect(readUpdate(f.ctx,"desktop")).toMatchObject({phase:"idle",candidate:null,error:null,revision:before.revision+1});
  await f.runtime.tick();await f.runtime.settled();
  expect(f.commands).toEqual([]);
});

test("a failed handoff for a version installed by hand clears on reconnect instead of showing an error", async () => {
  const f = fixture({ late: true });
  f.seedPending("waiting");
  const seeded = readUpdate(f.ctx, "desktop");
  writeUpdate(f.ctx, { ...seeded, phase: "error", requestId: null, requestedBy: null, requesterBootId: null, error: { code: "pre_handoff", message: "Desktop update adapter could not complete the operation" } }, seeded.revision);
  f.session.installation.version = "1.1.0"; // the user installed the target by hand
  await f.runtime.start(); f.register(); await f.runtime.tick(); await f.runtime.settled();
  expect(f.calls).toContain("release");
  expect(readUpdate(f.ctx, "desktop")).toMatchObject({ phase: "idle", candidate: null, transactionId: null, error: null });
  expect(f.runtime.status("desktop").phase).toBe("idle");
});

test("a failed handoff for a newer version keeps its record but shows idle", async () => {
  const f = fixture({ late: true });
  f.seedPending("waiting");
  const seeded = readUpdate(f.ctx, "desktop");
  writeUpdate(f.ctx, { ...seeded, phase: "error", requestId: null, requestedBy: null, requesterBootId: null, error: { code: "pre_handoff", message: "Desktop update adapter could not complete the operation" } }, seeded.revision);
  await f.runtime.start(); f.register(); await f.runtime.tick(); await f.runtime.settled();
  expect(readUpdate(f.ctx, "desktop")).toMatchObject({ phase: "error", candidate: { version: "1.1.0" }, transactionId: expect.any(String) });
  expect(f.runtime.status("desktop")).toMatchObject({ phase: "idle", target: null, error: null, actions: [] });
});

test("a ready record whose version was installed by hand clears on reconnect", async () => {
  const f = fixture({ late: true });
  f.seedPending("waiting");
  const seeded = readUpdate(f.ctx, "desktop");
  writeUpdate(f.ctx, { ...seeded, phase: "ready", requestId: null, requestedBy: null, requesterBootId: null }, seeded.revision);
  f.session.installation.version = "1.1.0";
  await f.runtime.start(); f.register(); await f.runtime.tick(); await f.runtime.settled();
  expect(readUpdate(f.ctx, "desktop")).toMatchObject({ phase: "idle", candidate: null, transactionId: null });
});

test("a deleted record or journal folder is never an error state", async () => {
  const f = fixture(); f.seedPending("installing");
  const hold = deferred<void>(); f.factory.open = async () => { await hold.promise; throw Error("unreachable"); };
  // The app removes the old updater's leftovers on launch: here, while this service is running.
  rmSync(join(f.ctx.pacerHome, "desktop-updates", "desktop.json"));
  rmSync(join(f.ctx.pacerHome, "desktop-updates", "native"), { recursive: true });
  await f.runtime.start(); await f.runtime.tick(); await f.runtime.settled();
  expect(f.runtime.status("desktop")).toMatchObject({ phase: "idle", error: null, actions: [] });
  expect(f.commands).toEqual([]);
  hold.resolve();
});

/*
 * B2: an app released before the app updated itself drives its update only from this status. When
 * its version is older than this service's, it is told how to get the latest app, never a bare idle.
 */
const GUIDANCE = { code: "not_allowed", message: APP_OLDER_THAN_SERVICE_MESSAGE, hint: `Get the latest pacer app at ${LATEST_RELEASE_URL}` };
const FIVE = (base: { installationId: string; requestId: string; expectRevision: number }) => [["desktop.update.check", base], ["desktop.update.download", base],
  ["desktop.update.restart", { ...base, version: "1.1.0" }], ["desktop.update.cancel", base], ["desktop.update.configure", { ...base, autoDownload: false }]] as const;

test("an app older than this service gets download guidance in status and in each of the five refusals", async () => {
  for (const [app, service] of [["0.22.0", "0.23.0"], ["1.0.0-nightly.202612010000", "1.0.0"], ["1.0.0", "1.0.1-nightly.202612010000"]]) {
    const f = fixture({ version: app, serviceVersion: service }); await f.runtime.start(); await f.runtime.settled();
    const status = f.runtime.status("desktop");
    expect(status).toMatchObject({ phase: "error", actions: [], target: null, transactionId: null, current: app,
      error: { code: APP_OLDER_THAN_SERVICE, message: APP_OLDER_THAN_SERVICE_MESSAGE, hint: expect.stringContaining(LATEST_RELEASE_URL) } });
    expect(LATEST_RELEASE_URL).toBe("https://github.com/lamtuanvu/pacer/releases/latest");
    for (const [op, params] of FIVE(f.request("old-app"))) await expect(callOp(f.ctx, op, params)).rejects.toMatchObject(GUIDANCE);
    expect(() => f.runtime.configure({ ...f.request("old-app"), autoDownload: true })).toThrow(APP_OLDER_THAN_SERVICE_MESSAGE);
    // The guidance is only presentation: nothing is persisted or started.
    await f.runtime.settled();
    expect(f.commands).toEqual([]); expect(f.calls).toEqual([]);
    expect(readUpdate(f.ctx, "desktop")).toMatchObject({ phase: "idle", revision: 0, error: null });
  }
});

test("a stale old-updater record for an older app also shows the guidance, not update available", async () => {
  const f = fixture({ late: true, version: "0.22.0", serviceVersion: "0.23.0" }); const value = readUpdate(f.ctx, "desktop");
  writeUpdate(f.ctx, { ...value, phase: "ready", candidate, downloadedBytes: 10, totalBytes: 10, checkedAt: 100 }, value.revision);
  await f.runtime.start(); f.register(); await f.runtime.tick(); await f.runtime.settled();
  expect(f.runtime.status("desktop")).toMatchObject({ phase: "error", target: null, releaseNotes: null, actions: [], error: { code: APP_OLDER_THAN_SERVICE } });
});

test("an app at this service's version or newer, or of unknown version, keeps idle and the Settings refusal", async () => {
  for (const [app, service] of [["0.23.0", "0.23.0"], ["0.23.1", "0.23.0"], ["0.23.0", "0.23.0-nightly.202612010000"], ["not-a-version", "0.23.0"], ["0.22.0", "0.0.0-dev"], ["0.22.0", "garbage"]]) {
    const f = fixture({ version: app, serviceVersion: service }); await f.runtime.start(); await f.runtime.settled();
    expect(f.runtime.status("desktop")).toMatchObject({ phase: "idle", actions: [], error: null });
    for (const [op, params] of FIVE(f.request("current-app"))) await expect(callOp(f.ctx, op, params)).rejects.toMatchObject(REFUSED);
  }
  // No registered installation: the version is unknown, so the Settings refusal applies.
  const f = fixture({ late: true, version: "0.22.0", serviceVersion: "0.23.0" }); await f.runtime.start();
  await expect(f.runtime.check({ installationId: "unregistered", requestId: "r", expectRevision: 0 })).rejects.toMatchObject(REFUSED);
  expect(appOlderThan(undefined, "0.23.0")).toBe(false); expect(appOlderThan(null, "0.23.0")).toBe(false);
});

test("an inbound transaction for an older app still reports its real phase, then the installed version decides", async () => {
  const hold = deferred<void>(), f = fixture({ hold: hold.promise, version: "0.22.0", serviceVersion: "1.1.0" }); const tx = f.seedPending("reserved");
  await f.runtime.start();
  for (let i = 0; i < 100 && f.commands.length === 0; i++) await Bun.sleep(1);
  expect(f.runtime.status("desktop")).toMatchObject({ phase: "reserved", transactionId: tx, target: "1.1.0", actions: [], error: null });
  hold.resolve(); await f.runtime.settled();
  expect(readUpdate(f.ctx, "desktop").phase).toBe("complete");
  // The helper installed the service's version: the app is current, so it is idle.
  expect(f.runtime.status("desktop")).toMatchObject({ phase: "idle", current: "1.1.0", error: null });
});

test("the 0.22.0 client renders the guidance as a visible problem with its hint and no update button", async () => {
  const f = fixture({ version: "0.22.0", serviceVersion: "0.23.0" }); await f.runtime.start(); await f.runtime.settled();
  const status = f.runtime.status("desktop");
  const view = oldClient.desktopUpdateView(status);
  expect(view).toMatchObject({ label: "Update needs attention", tone: "bad", glyph: "!", detail: APP_OLDER_THAN_SERVICE_MESSAGE, action: null, primary: null, cancellable: false });
  // Its Settings page prints `error.hint` under the view and offers buttons only for `actions`.
  expect(status.error?.hint).toContain(LATEST_RELEASE_URL); expect(status.actions).toEqual([]);
  // Settings attention and the tray rank it (not hidden as a self-retrying check).
  expect(oldClient.desktopUpdateIndicator([status])).toMatchObject({ label: "Update needs attention", tone: "bad", detail: APP_OLDER_THAN_SERVICE_MESSAGE, action: null, route: "/settings/updates" });
  // The update notice never offers "Restart to update".
  expect(oldClient.updateNotice([status], new Set(), "0.23.0")).toBeNull();
  // A current app keeps idle, which the old client shows without attention.
  const current = fixture({ version: "0.23.0", serviceVersion: "0.23.0" }); await current.runtime.start(); await current.runtime.settled();
  expect(oldClient.desktopUpdateIndicator([current.runtime.status("desktop")])).toBeNull();
});
