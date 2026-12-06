import { execFile } from "node:child_process";
import { createHash } from "node:crypto";
import { realpathSync, statSync } from "node:fs";
import { join } from "node:path";
import { promisify } from "node:util";
import { readJson, writeJsonAtomic } from "../fsutil";
import { onPath } from "./login-env";
import { grokAcpAuthenticated } from "./grok-auth";
import type { NativeAgentSession } from "../tasks/types";
import type { Ctx } from "../types";

const probe = promisify(execFile);
const cursorVersion = /^\d{4}\.\d{2}\.\d{2}-[0-9a-f]{7,40}$/i;
const grokVersion = /^grok ([12]\.\d{1,5}\.\d{1,5})(?: \([\w .,\-]{1,80}\))?(?: \[unified\])?$/i;
type Agent = "cursor" | "grok";
type Identity = {kind?: Agent; signedIn?: boolean; reason?: string; observedAt?: number};
type Cache = {at: number; identity: string; result: Identity};
const grokUnverified = "Grok Build CLI identity could not be verified.";
const unknown = "cursor-agent is not the Cursor CLI (found: unknown). Repoint it to Cursor.";
const unverified = "Could not verify the Cursor CLI with cursor-agent --version.";
const missing = "cursor-agent was not found. Install the Cursor CLI.";
const signedOut = "Grok Build is signed out. Run grok login for this account.";
const auth = "Grok Build authentication could not be verified. Run grok login for this account.";
export const isCursorCliRefusal = (reason: string) => reason.startsWith("cursor-agent is not the Cursor CLI") ||
  [unknown, unverified, missing, auth, signedOut].includes(reason) || reason.startsWith("Grok Build CLI");
export const isCursorFamily = (agent: string): agent is Agent => agent === "cursor" || agent === "grok";
export function compatibleBuildSession(session: NativeAgentSession | undefined, agent: string, product: Agent | undefined) {
  return !product || (session?.product ?? agent) === product;
}
export const incompatibleTakeover = "The current CLI is a different product from the one that created this session. Start a new task to use it.";

function buildCliPaths(ctx: Ctx, loginPath: string | undefined, agent: Agent): string[] {
  const names = agent === "grok" ? ["grok", "cursor-agent", "agent"] : ["cursor-agent", "agent"];
  const paths = new Map<string, string>();
  for (const name of names) {
    const path = loginPath === undefined ? ctx.which(name) : onPath({PATH: loginPath}, name);
    if (!path) continue;
    try {
      const canonical = realpathSync(path);
      if (!paths.has(canonical)) paths.set(canonical, path);
    } catch { /* A missing candidate cannot be selected. */ }
  }
  return [...paths.values()];
}

export async function resolveBuildVersion(ctx: Ctx, loginPath: string | undefined, agent: Agent) {
  let migrated: {path: string; kind: Agent; version: string} | undefined;
  for (const path of buildCliPaths(ctx, loginPath, agent)) {
    const version = await cursorCliVersion(ctx, path, loginPath ?? ctx.env.PATH);
    if (version?.kind === agent) return {path, ...version};
    if (agent === "cursor" && version?.kind === "grok") migrated ??= {path, ...version};
  }
  return migrated;
}

/** Prefer a native installation, then a migrated alias. Sign-in never changes which product is selected. */
export async function resolveBuildCli(ctx: Ctx, loginPath: string | undefined, env: NodeJS.ProcessEnv,
  agent: Agent, cacheOnly = false, fresh = false, pin?: (path: string) => string): Promise<Identity & {path: string | null}> {
  let migrated: (Identity & {path: string}) | undefined;
  let firstFailure: (Identity & {path: string}) | undefined;
  for (const candidate of buildCliPaths(ctx, loginPath, agent)) {
    let path: string;
    try { path = pin ? pin(candidate) : candidate; }
    catch { continue; }
    const identity = await cursorCliIdentity(ctx, path, env, agent, cacheOnly, fresh);
    if (identity.kind === agent) return {path, ...identity};
    if (agent === "cursor" && identity.kind === "grok") migrated ??= {path, ...identity};
    firstFailure ??= {path, ...identity};
  }
  return migrated ?? firstFailure ?? {path: null, ...await cursorCliIdentity(ctx, null, env, agent, cacheOnly, fresh)};
}

/** Never give an unidentified executable credentials, task text or grants. */
async function probeVersion(ctx: Ctx, path: string, pathEnv: string | undefined): Promise<{kind: Agent; version: string} | undefined> {
  const {stdout, stderr} = await probe(path, ["--version"], {
    cwd: ctx.home, env: {HOME: ctx.home, PATH: pathEnv ?? ""}, timeout: 3000,
    killSignal: "SIGKILL", maxBuffer: 4096, encoding: "utf8",
  });
  const banner = (stdout + "\n" + stderr).trim();
  if (cursorVersion.test(banner)) return {kind: "cursor", version: banner};
  const grok = grokVersion.exec(banner);
  if (grok) return {kind: "grok", version: grok[1]!};
}

export async function cursorCliVersion(ctx: Ctx, path: string | null, pathEnv: string | undefined) {
  return path ? probeVersion(ctx, path, pathEnv).catch(() => undefined) : undefined;
}

function cachedIdentity(result: Identity, agent: Agent, at: number): Identity | undefined {
  if (result.kind === "cursor" && agent === "cursor" && !result.reason) return {kind: "cursor"};
  if (result.kind === "grok") {
    if (result.signedIn === true && !result.reason) return {kind: "grok", signedIn: true, observedAt: at};
    if (result.signedIn === false) return {kind: "grok", signedIn: false, reason: signedOut, observedAt: at};
    return {kind: "grok", reason: auth};
  }
  if ([unknown, unverified, grokUnverified].includes(result.reason ?? "")) return {reason: result.reason};
}

async function grokIdentity(path: string, cwd: string, env: NodeJS.ProcessEnv): Promise<Identity> {
  const run = (args: string[]) => probe(path, args, {
    cwd, env, timeout: 3000, killSignal: "SIGKILL", maxBuffer: 65536, encoding: "utf8",
  });
  try {
    const help = (await run(["--help"])).stdout;
    // Unknown words start interactive prompts on older builds. Probe only advertised commands.
    if (/^\s+whoami(?:\s{2,}|$)/m.test(help)) {
      const status = JSON.parse((await run(["whoami", "--format", "json"])).stdout);
      if (status?.isAuthenticated === true && status.status === "authenticated") return {kind: "grok", signedIn: true};
      if (status?.isAuthenticated === false && status.status === "unauthenticated") return {kind: "grok", signedIn: false, reason: signedOut};
    } else if (/^\s+agent\s{2,}/m.test(help)) {
      if (/^\s+models\s{2,}/m.test(help) && /^You are not authenticated\.$/m.test((await run(["models"])).stdout))
        return {kind: "grok", signedIn: false, reason: signedOut};
      if (await grokAcpAuthenticated(path, cwd, env)) return {kind: "grok", signedIn: true};
    }
  } catch { /* Diagnostics and stdout may contain private account details. */ }
  return {kind: "grok", reason: auth};
}

/** A fresh launch rechecks credentials. Cache-only routing never starts a subprocess. */
export async function cursorCliIdentity(ctx: Ctx, path: string | null, env: NodeJS.ProcessEnv, agent: Agent = "cursor",
  cacheOnly = false, fresh = false): Promise<Identity> {
  const unavailable = {reason: agent === "cursor" ? missing : "Grok Build CLI was not found. Install grok."};
  if (!path) return unavailable;
  let identity: string;
  try {
    const stat = statSync(path, {bigint: true});
    identity = [stat.dev, stat.ino, stat.size, stat.ctimeNs, stat.mtimeNs].join(":");
  } catch { return unavailable; }
  const home = env.HOME ?? ctx.home;
  const probeEnv: NodeJS.ProcessEnv = {HOME: home, PATH: env.PATH ?? ""};
  for (const name of ["XAI_API_KEY", "GROK_HOME", "CURSOR_CONFIG_DIR", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_CACHE_HOME"]) {
    if (env[name]) probeEnv[name] = env[name];
  }
  const key = createHash("sha256").update(JSON.stringify([path, agent, probeEnv])).digest("hex");
  const file = join(ctx.pacerHome, "cache", `cursor-identity-${key}.json`);
  const cached = readJson<Cache>(file);
  if (!fresh && cached?.result && cached.identity === identity && typeof cached.at === "number"
    && cached.at <= ctx.now && ctx.now - cached.at < 60) {
    const result = cachedIdentity(cached.result, agent, cached.at);
    if (result) return result;
  }
  if (cacheOnly) return {reason: agent === "cursor" ? "Cursor CLI identity has not been verified." : "Grok Build CLI identity has not been verified."};
  let result: Identity;
  try {
    const version = await probeVersion(ctx, path, env.PATH);
    if (version?.kind === "grok") result = await grokIdentity(path, home, probeEnv);
    else if (version?.kind === "cursor" && agent === "cursor") result = {kind: "cursor"};
    else result = {reason: agent === "cursor" ? unknown : grokUnverified};
  } catch { result = {reason: agent === "cursor" ? unverified : grokUnverified}; }
  if (!ctx.readOnly) writeJsonAtomic(file, {at: ctx.now, identity, result});
  return result.signedIn === undefined ? result : {...result, observedAt: ctx.now};
}
export async function cursorCliReason(ctx:Ctx,path:string|null,pathEnv:string|undefined,cacheOnly = false) {
  return (await cursorCliIdentity(ctx,path,{...ctx.env,PATH:pathEnv}, "cursor",cacheOnly)).reason;
}
