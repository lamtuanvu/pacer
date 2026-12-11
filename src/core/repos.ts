import { CoreError } from "./errors";
import { withLock } from "./lock";
import { listActiveAndRecentTasks } from "../tasks/store";
import { createHash } from "node:crypto";
import { statSync } from "node:fs";
import { basename, dirname, isAbsolute, join, resolve, sep } from "node:path";
import { readJson, writeJsonAtomic } from "../fsutil";
import { repoKey } from "../config/hosts";
import { boundedGitRead } from "./git";
import { repoFs, cachedPath, markPathUnreachable, rememberPath, schedulePathRefresh, withTimeout } from "./path-probe";
import type { RepoRef } from "../api/read-model/types";
import type { Ctx } from "../types";

interface Entry { key: string; path: string; lastUsed: number }
interface Registry { [path: string]: Entry }
const file = (ctx: Ctx) => join(ctx.pacerHome,"state","repos.json");
const aliasesFile = (ctx: Ctx) => join(ctx.pacerHome,"state","repo-paths.json");
// repoFor/registered re-read these two small files on every call, and apiTasks (every pump
// tick) calls them once per task whose record has no cached `repo` -- on a large task
// history that is hundreds of synchronous file opens per tick for files that are usually
// unchanged. Cache each by an inode+mtimeNs+ctimeNs+size stamp (same idiom as
// config/strategy.ts and tasks/store.ts) so an actual edit (add/remove/prune a repo) is
// still a guaranteed cache miss on the very next read.
function stampedRead<T>(path: string, cache: Map<string, { stamp: string; value: T }>, fallback: T): T {
  let stamp: string | null;
  try { const s = statSync(path, { bigint: true }); stamp = `${s.ino}:${s.mtimeNs}:${s.ctimeNs}:${s.size}`; }
  catch { stamp = null; }
  const cached = cache.get(path);
  if (stamp !== null && cached && cached.stamp === stamp) return cached.value;
  const value = stamp === null ? fallback : readJson<T>(path) ?? fallback;
  if (stamp !== null) cache.set(path, { stamp, value }); else cache.delete(path);
  return value;
}
const registryCache = new Map<string, { stamp: string; value: Registry }>();
const aliasesCache = new Map<string, { stamp: string; value: Record<string, string> }>();
// Callers (addRepo, removeRepo) edit the result before writing it, so hand out a copy:
// a failed write must never leave unsaved edits in the cache.
const registry = (ctx: Ctx): Registry => ({ ...stampedRead(file(ctx), registryCache, {}) });
const aliases = (ctx: Ctx): Record<string, string> => ({ ...stampedRead(aliasesFile(ctx), aliasesCache, {}) });
const cachedCanonical = (path: string): string => {
 const result=cachedPath(path).real;
 schedulePathRefresh(path);
 return result;
};
const fallback = (path: string): RepoRef => ({key:`local:${createHash("sha256").update(path).digest("hex").slice(0,12)}`,label:basename(path),path});
export function labelsFor(entries: {key: string; path: string}[]): Map<string,string> {
 const short=(e:{key:string;path:string})=>e.key.startsWith("local:")?basename(e.path):e.key.split("/").slice(1).join("/");
 // Collision check used to be entries.some(other => other.key !== e.key && short(other) === short(e)),
 // which is O(n^2) string work (two `short()` calls per pair). Callers pass one entry per task
 // (apiTasks/snapshotTasks do this on every pump tick), so this ran on thousands of entries every
 // 15s. Group by short label once instead: a collision exists exactly when a short label is shared
 // by more than one distinct key, which is the same condition the nested loop checked.
 const keysByShort=new Map<string,Set<string>>();
 const shortOf=new Map<{key:string;path:string},string>();
 for(const e of entries){const s=short(e);shortOf.set(e,s);let keys=keysByShort.get(s);if(!keys)keysByShort.set(s,keys=new Set());keys.add(e.key);}
 return new Map(entries.map(e=>{const s=shortOf.get(e)!;const collides=(keysByShort.get(s)?.size??0)>1;return [e.key,collides?(e.key.startsWith("local:")?`${s} (${e.key})`:e.key):s];}));
}
// Cleanup is throttled per registry; filtering still applies to every read.
const lastPruned = new Map<string,number>();
function taskRepos(ctx: Ctx): RepoRef[] {
 return listActiveAndRecentTasks(ctx).filter(t=>{
  if (t.kind === "orchestrate" || t.kind === "workflow-root") return false;
  const last=t.attempts.at(-1),updatedAt=Math.max(t.createdAt,last?.startedAt??0,last?.endedAt??0,t.attemptStartedAt??0);
  return ["queued","running"].includes(t.state)||(!t.dismissed&&updatedAt>=ctx.now-86400);
 }).map(t=>t.repo??repoFor(ctx,t.brief.repo));
}
export function listRepos(ctx: Ctx, snapshotRepos?: RepoRef[]): RepoRef[] {
 const reg=registry(ctx),recent=snapshotRepos??taskRepos(ctx),keys=new Set(recent.map(r=>r.key));
 const stale=Object.keys(reg).filter(path=>cachedPath(reg[path].path).exists===false&&!cachedPath(reg[path].path).unreachable&&!keys.has(reg[path].key));
 for(const entry of Object.values(reg))schedulePathRefresh(entry.path);
 const previous=lastPruned.get(file(ctx));
 if(!ctx.readOnly&&(previous===undefined||ctx.now-previous>=60)){
  lastPruned.set(file(ctx),ctx.now);
  if(stale.length){for(const path of stale)delete reg[path];writeJsonAtomic(file(ctx),reg);}
 }
 const excluded=new Set(stale),entries=Object.entries(reg).filter(([path])=>!excluded.has(path)).map(([,entry])=>entry).sort((a,b)=>b.lastUsed-a.lastUsed),labels=labelsFor(entries);
 const seen=new Set<string>();
 return entries.filter(e=>!seen.has(e.key)&&!!seen.add(e.key)).map(e=>({key:e.key,path:e.path,label:labels.get(e.key)!,...(cachedPath(e.path).unreachable?{unreachable:true as const}:{})}));
}
function registered(ctx: Ctx,path: string): Entry | undefined {
 const reg=registry(ctx), p=cachedCanonical(path),repoAliases=aliases(ctx);
 const roots=[...Object.keys(reg),...Object.keys(repoAliases)].sort((a,b)=>b.length-a.length);
 const root=roots.find(root=>p===root || p.startsWith(root+sep));
 return root ? reg[repoAliases[root]??root] : undefined;
}
export function registeredRepo(ctx: Ctx, path: string): RepoRef | undefined {
 return registered(ctx,path) ? repoFor(ctx,path) : undefined;
}
export function repoFor(ctx: Ctx,path: string): RepoRef {
 const e=registered(ctx,path);
 return e ? {key:e.key,path:e.path,label:labelsFor(Object.values(registry(ctx))).get(e.key)!} : fallback(cachedCanonical(path));
}
export async function resolveRepo(ctx: Ctx,path: string, strict = false): Promise<RepoRef> {
 return registerRepo(ctx,path,strict);
}
export async function requireRepoDirectory(path: string): Promise<void> {
 try {
  if (!(await withTimeout(() => repoFs.stat(path))).isDirectory()) throw new CoreError("invalid_input", `repo is not a directory: ${path}`);
 } catch (error) {
  if (error instanceof CoreError) throw error;
  if (["ENOENT", "ENOTDIR"].includes((error as NodeJS.ErrnoException).code ?? "")) throw new CoreError("invalid_input", `repo does not exist: ${path}`);
  markPathUnreachable(path);
  throw new CoreError("invalid_input", `repo folder is not responding: ${path}`);
 }
}
async function canonicalAsync(path: string): Promise<string> {
 const p=resolve(path);
 let result: string;
 try { result=await withTimeout(()=>repoFs.realpath(p)); } catch(error) {
  if(!["ENOENT","ENOTDIR"].includes((error as NodeJS.ErrnoException).code??"")) { markPathUnreachable(p); throw new CoreError("invalid_input", `repo folder is not responding: ${p}`); }
  result=dirname(p)===p?p:join(await canonicalAsync(dirname(p)),basename(p));
 }
 rememberPath(p,result);return result;
}
async function registerRepo(ctx: Ctx,path: string, strict = false, persist = true): Promise<RepoRef> {
 const unresolved = () => {
  if (strict) throw new CoreError("invalid_input", "Cannot establish repository identity for project routing", "Restore Git access and retry; project policy cannot safely fall back to global routing.");
  return { ...repoFor(ctx,path), identityUnverified: true as const };
 };
 const canon=canonicalAsync;
 const run=(args:string[],ms:number)=>boundedGitRead(ctx.run,args,Math.min(ms,2000));
 // Missing linked checkouts retain their saved aliases; unavailable folders fail fast.
 try { if (!(await withTimeout(()=>repoFs.stat(path))).isDirectory()) return unresolved(); }
 catch(error) {
  if (["ENOENT","ENOTDIR"].includes((error as NodeJS.ErrnoException).code??"")) return unresolved();
  markPathUnreachable(path);
  throw new CoreError("invalid_input", `repo folder is not responding: ${path}`);
 }
 let main=await canon(path),top=main,key:string|null=null;
 try {
  // Identity does not depend on HEAD or status succeeding (e.g. an unborn branch).
  const info=await run(["git","-C",path,"rev-parse","--path-format=absolute","--show-toplevel","--git-common-dir"],2000);
  const [root,common]=info.stdout.trim().split("\n");
  if(info.code!==0||!root||!common)return unresolved();
  top=await canon(root);main=await canon(dirname(resolve(path,common)));
  const origin=await run(["git","-C",main,"remote","get-url","origin"],2000);
  if(origin.code===0)key=repoKey(origin.stdout.trim());
  else {
   const remotes = await run(["git","-C",main,"remote"],2000);
   if (remotes.code !== 0 || remotes.stdout.trim().split("\n").includes("origin")) return unresolved();
  }
 } catch(error) {
  if (/timed out/.test(String(error))) { markPathUnreachable(path); throw new CoreError("invalid_input", `repo folder is not responding: ${path}`); }
  return unresolved();
 }
 const reg=registry(ctx);
 const entry={key:key??reg[main]?.key??fallback(main).key,path:main,lastUsed:ctx.now};
 // A read-only caller gets the identity without recording the repository or its aliases.
 if(!persist)return {key:entry.key,path:main,label:labelsFor([...Object.values(reg).filter(e=>e.key!==entry.key),entry]).get(entry.key)!};
 reg[main]=entry;
 // Persist linked checkout aliases so arbitrary worktree locations need no git on reads.
 if(top!==main){
  writeJsonAtomic(aliasesFile(ctx),{...readJson<Record<string,string>>(aliasesFile(ctx)),[top]:main});
  delete reg[top];
 }
 writeJsonAtomic(file(ctx),reg);
 return repoFor(ctx,main);
}
export async function backfillRepos(ctx: Ctx,paths: string[]): Promise<void> {
 await Promise.all([...new Set(paths)].filter(path=>!registered(ctx,path)).map(path=>
  registerRepo(ctx,path).catch(()=>{})
 ));
}

/** Like resolveRepoInput, but writes nothing: no repository registration, aliases or task-store access. */
export async function resolveRepoInputReadOnly(ctx: Ctx, value: string, strict = false): Promise<RepoRef> {
 if(isAbsolute(value))return { ...await registerRepo({...ctx,readOnly:true},value,strict,false), path: await canonicalAsync(value) };
 const known=listRepos({...ctx,readOnly:true},[]).find(r=>r.key===value);
 if(known)return known;
 throw new CoreError("invalid_input","repo must be an absolute path or a registered repo key");
}

/** Resolve a picker key without treating it as a relative filesystem path. */
export async function resolveRepoInput(ctx: Ctx, value: string, strict = false): Promise<RepoRef> {
 if(isAbsolute(value))return { ...await resolveRepo(ctx,value,strict), path: await canonicalAsync(value) };
 const known=listRepos(ctx).find(r=>r.key===value);
 if(known)return known;
 throw new CoreError("invalid_input","repo must be an absolute path or a registered repo key");
}

async function repoGit(ctx: Ctx, path: string, args: string[]) {
 try { return await boundedGitRead(ctx.run,["git","-C",path,...args],2000); }
 catch { markPathUnreachable(path); throw new CoreError("invalid_input",`repo folder is not responding: ${path}`); }
}

/** Picker metadata only: strict identity/dispatch checks never use this cache. */
export function createRepoBranchReader(now: () => number = () => performance.now()) {
 const entries = new Map<string, { expires: number; pending: boolean; promise: Promise<string[]> }>();
 return async (ctx: Ctx, path: string): Promise<string[]> => {
  const key = JSON.stringify([ctx.pacerHome, path]);
  let entry = entries.get(key);
  if (!entry || !entry.pending && now() >= entry.expires) {
   // Bound the lifetime from admission, including slow reads; failures are never retained.
   const expires = now() + 2000;
   let replacement: { expires: number; pending: boolean; promise: Promise<string[]> };
   const discard = () => { if (entries.get(key) === replacement) entries.delete(key); };
   const promise = (async () => {
    const current = await repoGit(ctx, path, ["symbolic-ref", "--quiet", "--short", "HEAD"]);
    const all = await repoGit(ctx, path, ["for-each-ref", "--format=%(refname:short)", "refs/heads/"]);
    if (all.code !== 0 || ![0, 1].includes(current.code)) discard();
    return [...new Set([...(current.code === 0 ? [current.stdout.trim()] : []), ...(all.code === 0 ? all.stdout.trim().split("\n") : [])].filter(Boolean))].slice(0, 50);
   })().catch(error => { discard(); throw error; }).finally(() => { replacement.pending = false; });
   entry = replacement = { expires, pending: true, promise };
   entries.set(key, entry);
   while (entries.size > 128) entries.delete(entries.keys().next().value!);
  }
  return [...await entry.promise];
 };
}
const readRepoBranches = createRepoBranchReader();
export async function listReposWithBranches(ctx: Ctx): Promise<(RepoRef & {branches:string[]})[]> {
 return Promise.all(listRepos(ctx).map(async ref => ({ ...ref, branches: await readRepoBranches(ctx, ref.path) })));
}

export async function addRepo(ctx: Ctx, path: string): Promise<RepoRef> {
 if(!isAbsolute(path))throw new CoreError("invalid_input","path must be absolute");
 await requireRepoDirectory(path);
 const result=await repoGit(ctx,path,["rev-parse","--show-toplevel"]);
 if(result.code!==0)throw new CoreError("invalid_input",`path is not a git repository: ${path}`,"Choose the repository's folder, or run git init there first.");
 return withLock(ctx,"repos",async()=>resolveRepo(ctx,path));
}

export async function removeRepo(ctx: Ctx, key: string): Promise<{removed:true}> {
 return withLock(ctx,"repos",async()=>{
  const reg=registry(ctx),removed=new Set(Object.keys(reg).filter(path=>reg[path].key===key));
  for(const path of removed)delete reg[path];
  const aliases=readJson<Record<string,string>>(aliasesFile(ctx))??{};
  for(const [path,main] of Object.entries(aliases))if(removed.has(main))delete aliases[path];
  writeJsonAtomic(file(ctx),reg);writeJsonAtomic(aliasesFile(ctx),aliases);
  return {removed:true};
 });
}
