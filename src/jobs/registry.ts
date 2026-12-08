import { beginWorkSync, finishWorkSync } from "../update/desktop/admission";
import { publish } from "../link/publish";
import { redactEndpointError } from "../endpoints/state";
import { currentVersion } from "../update/version";
import { randomUUID } from "node:crypto";
import { mkdirSync, readFileSync, readdirSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { CoreError } from "../core/errors";
import { withLock } from "../core/lock";
import type { Ctx } from "../types";

export interface Job {
  id: string;
  kind: "account.usage.check" | "host.check" | "runner.check" | "host.repo.setup" | "host.clean" | "update.apply" | "enforcement.probe";
  target: string;
  state: "running" | "passed" | "failed" | "cancelled";
  steps: { name: string; state: "pending" | "running" | "passed" | "failed" | "skipped"; detail?: string }[];
  startedAt: number;
  endedAt?: number;
  error?: { code: string; message: string; hint?: string };
  pid: number;
  cancellable: boolean;
}
export interface StepApi {
  start(name: string, detail?: string): void;
  pass(name: string, detail?: string): void;
  fail(name: string, detail: string): void;
  skip(name: string, detail?: string): void;
  signal: AbortSignal;
}
type OnChange = (job: Job) => void;
const daemons = new Map<string, number>();
const controllers = new Map<string, AbortController>();
const observers = new Map<string, OnChange>();
const directory = (ctx: Ctx) => join(ctx.pacerHome, "state", "jobs");
const key = (ctx: Ctx, id: string) => `${resolve(ctx.pacerHome)}:${id}`;
const alive = (pid: number) => {
  if (!Number.isInteger(pid) || pid <= 0) return false;
  try { process.kill(pid, 0); return true; } catch (e) { return (e as NodeJS.ErrnoException).code === "EPERM"; }
};
function path(ctx: Ctx, id: string): string {
  if (!/^[a-zA-Z0-9-]+$/.test(id)) throw new CoreError("invalid_input", "invalid job id");
  return join(directory(ctx), `${id}.json`);
}
const publications = new Map<string, Promise<unknown>>();
function jobChanged(ctx: Ctx, job: Job) {
  const secrets=Object.entries(ctx.env).filter(([key])=>/key|token|secret|password/i.test(key)).map(([,value])=>value??"").filter(Boolean);
  const safe=(text:string)=>redactEndpointError(text,secrets).replace(/[A-Z0-9._%+-]+@[A-Z0-9.-]+\.[A-Z]{2,}/gi,"[redacted]");
  const value={...job,steps:job.steps.map(s=>({...s,...(s.detail?{detail:safe(s.detail)}:{})})),...(job.error?{error:{...job.error,message:safe(job.error.message),...(job.error.hint?{hint:safe(job.error.hint)}:{})}}:{})};
  const home=resolve(ctx.pacerHome);
  const pending=(publications.get(home)??Promise.resolve()).then(()=>publish(ctx,[{type:"entity",data:{kind:"job",id:job.id,value}}])).catch(()=>{});
  publications.set(home,pending);
  void pending.finally(()=>{if(publications.get(home)===pending)publications.delete(home);});
}
function save(ctx: Ctx, job: Job, onChange?: OnChange) {
  mkdirSync(directory(ctx), { recursive: true });
  const file = path(ctx, job.id), temp = `${file}.${randomUUID()}.tmp`;
  writeFileSync(temp, JSON.stringify(job), { mode: 0o600 });
  renameSync(temp, file);
  // Observers must never interrupt the work they are observing.
  try { jobChanged(ctx, structuredClone(job)); onChange?.(structuredClone(job)); } catch { /* best-effort notification */ }
}
/** Marks calls in this serving process as background work; release on server stop. */
export function registerJobDaemon(ctx: Ctx): () => void {
  const home = resolve(ctx.pacerHome);
  daemons.set(home, (daemons.get(home) ?? 0) + 1);
  let released = false;
  return () => {
    if (released) return;
    released = true;
    const count = (daemons.get(home) ?? 1) - 1;
    if (count) daemons.set(home, count); else daemons.delete(home);
  };
}
export function getJob(ctx: Ctx, id: string): Job {
  const file = path(ctx, id);
  try { return JSON.parse(readFileSync(file, "utf8")); }
  catch (e) {
    if ((e as NodeJS.ErrnoException).code === "ENOENT") throw new CoreError("invalid_input", `unknown job ${id}`);
    throw e;
  }
}
export function listJobs(ctx: Ctx, o: { target?: string } = {}): Job[] {
  let files: string[];
  try { files = readdirSync(directory(ctx)); } catch (e) {
    if ((e as NodeJS.ErrnoException).code === "ENOENT") return [];
    throw e;
  }
  const jobs: Job[] = [];
  for (const file of files.filter(f => /^[a-zA-Z0-9-]+\.json$/.test(f))) {
    let job: Job;
    try { job = getJob(ctx, file.slice(0, -5)); } catch { continue; }
    if (job.state !== "running" && ctx.now - (job.endedAt ?? job.startedAt) > 86400) {
      rmSync(join(directory(ctx), file), { force: true }); continue;
    }
    if (o.target === undefined || job.target === o.target) jobs.push(job);
  }
  return jobs.sort((a, b) => b.startedAt - a.startedAt || a.id.localeCompare(b.id));
}
function settleSteps(job: Job) {
  for (const step of job.steps) {
    if (step.state === "running") step.state = job.state === "failed" ? "failed" : "skipped";
    if (step.state === "pending") step.state = "skipped";
  }
}
export function cancelJob(ctx: Ctx, id: string, onChange?: OnChange): Job {
  const job = getJob(ctx, id);
  if (!job.cancellable) throw new CoreError("not_allowed", "job is not cancellable");
  if (job.state !== "running") return job;
  job.state = "cancelled"; job.endedAt = ctx.now;
  settleSteps(job); save(ctx, job, onChange ?? observers.get(key(ctx, id)));
  controllers.get(key(ctx, id))?.abort();
  return job;
}
/**
 * A running update.apply whose Restart step names this version is the upgrade intent the old service left.
 * With `afterRestart`, the new service hands running work over first and completes the job with its report.
 */
export function recoverJobs(ctx: Ctx, onChange?: OnChange, afterRestart?: (job: Job) => Promise<string>, o: { only?: "update.apply-restart" } = {}): void {
  for (const job of listJobs(ctx)) {
    if(job.state !== "running") continue;
    // The Rust service settles jobs whose serving pid is dead before Core starts.
    // When narrowed, Core keeps only the update.apply restart handover.
    if (o.only === "update.apply-restart" && job.kind !== "update.apply") continue;
    const restart=job.kind==='update.apply' ? job.steps.find(s=>s.name==='Restart' && s.state==='running') : undefined;
    if(restart?.detail===currentVersion()) {
      if(afterRestart) {
        const finish=(detail:string,error?:unknown)=>{
          const latest=getJob(ctx,job.id);if(latest.state!=="running")return;
          const step=latest.steps.find(s=>s.name==='Restart');if(step){step.state=error?'failed':'passed';step.detail=detail;}
          latest.state=error?'failed':'passed';latest.endedAt=Date.now()/1000;
          if(error)latest.error={code:'interrupted',message:detail};
          save(ctx,latest,onChange);
        };
        void afterRestart(job).then(detail=>finish(detail),error=>finish(`${currentVersion()} · running work was not handed over: ${error instanceof Error?error.message:String(error)}`,error));
        continue;
      }
      restart.state='passed';job.state='passed';job.endedAt=ctx.now;save(ctx,job,onChange);continue;
    }
    if(alive(job.pid)) continue;
    job.state = "failed"; job.endedAt = ctx.now;
    job.error = { code: "interrupted", message: "pacer restarted while this was running" };
    settleSteps(job); save(ctx, job, onChange);
  }
}
export async function startJob(
  ctx: Ctx, kind: Job["kind"], target: string, steps: string[], run: (step: StepApi) => Promise<void>,
  o: { cancellable?: boolean; onChange?: OnChange; awaitRestart?: boolean } = {},
): Promise<Job> {
  const admission = beginWorkSync(ctx, { kind: "operation", id: randomUUID(), label: kind });
  // Only creation is locked: work must not block a second caller reading its id.
  const { job, created } = await withLock(ctx, "jobs", async () => {
    const existing = listJobs(ctx, { target }).find(j => j.kind === kind && j.state === "running");
    if (existing) return { job: existing, created: false };
    const job: Job = { id: randomUUID(), kind, target, state: "running", steps: steps.map(name => ({ name, state: "pending" })), startedAt: ctx.now, pid: process.pid, cancellable: o.cancellable ?? false };
    save(ctx, job, o.onChange);
    return { job, created: true };
  }).catch(error => { finishWorkSync(ctx, admission); throw error; });
  if (!created) { finishWorkSync(ctx, admission); return job; }
  if (o.onChange) observers.set(key(ctx, job.id), o.onChange);
  const controller = new AbortController(); controllers.set(key(ctx, job.id), controller);
  const started = Date.now(), now = () => ctx.now + (Date.now() - started) / 1000;
  const update = (name: string, state: Job["steps"][number]["state"], detail?: string) => {
    if (getJob(ctx, job.id).state !== "running") return;
    const step = job.steps.find(s => s.name === name);
    if (!step) throw new CoreError("invalid_input", `unknown job step ${name}`);
    step.state = state; if (detail !== undefined) step.detail = detail;
    save(ctx, job, o.onChange);
  };
  const execute = async () => {
    // A separate in-process client may cancel a job owned by the serving process.
    const timer = job.cancellable ? setInterval(() => {
      if (getJob(ctx, job.id).state === "cancelled") controller.abort();
    }, 100) : undefined;
    try {
      await run({ start: (name, detail) => update(name, "running", detail), pass: (name, detail) => update(name, "passed", detail), fail: (name, detail) => update(name, "failed", detail), skip: (name, detail) => update(name, "skipped", detail), signal: controller.signal });
      const failed = job.steps.find(s => s.state === "failed");
      if (failed) throw Error(failed.detail ?? `step failed: ${failed.name}`);
      job.state = o.awaitRestart && job.steps.some(s=>s.name==='Restart' && s.state==='running') ? "running" : "passed";
    } catch (e) {
      job.state = "failed";
      job.error = { code: e instanceof CoreError ? e.code : "failed", message: e instanceof Error ? e.message : String(e) };
    } finally {
      clearInterval(timer); controllers.delete(key(ctx, job.id)); observers.delete(key(ctx, job.id));
    }
    const stored = getJob(ctx, job.id);
    if (stored.state !== "running") return stored;
    if(job.state==='running') return job;
    job.endedAt = now(); settleSteps(job); save(ctx, job, o.onChange);
    await publications.get(resolve(ctx.pacerHome));
    return job;
  };
  const completion = execute().finally(() => finishWorkSync(ctx, admission));
  if (daemons.has(resolve(ctx.pacerHome))) {
    // Persisted failures are returned through job.get; prevent unhandled rejection on I/O failure.
    void completion.catch(() => {});
    return structuredClone(job);
  }
  return completion;
}
