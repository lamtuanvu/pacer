import { accountUsageCapability } from "./account-usage-check";
import { accountEvidenceScope, retireEvidence } from "./evidence";
import { ledgerOwnersInHome, unlinkedLedgerOwners } from "../usage/ledger-lifecycle";
import { accountOwners, type AccountOwner } from "../usage/owner";
import { chmodSync, existsSync, lstatSync, mkdirSync, readFileSync, realpathSync, rmSync } from "node:fs";
import { join, resolve, sep, parse } from "node:path";
import { parseSize, type AccountCfg } from "../config/accounts";
import { editStrategy } from "../config/edit";
import { loadStrategy, strategyPath, type Strategy } from "../config/strategy";
import { migrateStrategy, type MigrationResult } from "../config/migrate";
import { accountFolder } from "../install/role";
import { ensureManagedClaudeStatusLine } from "../install/claude-managed-telemetry";
import { shq } from "../install/fsx";
import { readOrcaAccounts } from "../orca/accounts";
import { accountAuthFailure } from "../usage/auth";
import { accountSignIn } from "../usage/signin";
import { openInTerminal, type TerminalDeps, type TerminalOptions } from "../terminal/open";
import { readAccountUsage } from "../usage";
import { markFreshness } from "../usage/freshness";
import { computeStatus, type EndpointCell, type Status } from "../engine/status";
import { isExecutorSession } from "../install/role";
import { CoreError, toCoreError } from "./errors";
import { writeEndpointConfig } from "../plugins/endpoint-adapter";
import { appendActivity } from "../activity/log";
import { endpointRow } from "../endpoints/row";
import type { Ctx, UsageReading } from "../types";

/** Load and upgrade settings before editing, retaining an optimistic concurrency snapshot. */
export function ensureAccounts(ctx: Ctx) {
  const path = strategyPath(ctx);
  const before = readFileSync(path, "utf8");
  let strategy: Strategy;
  try { strategy = loadStrategy(ctx); }
  catch (error) {
    if (!sameSettings(path, before)) throw settingsConflict();
    throw error;
  }
  let migrated: MigrationResult | undefined;
  if (strategyPath(ctx) !== path || !sameSettings(path, before)) throw settingsConflict();
  if (strategy.legacy) {
    try {
      migrated = migrateStrategy(path, before);
    } catch (error) {
      if (!sameSettings(path, before) || (error instanceof Error && error.message.includes("changed during migration"))) throw settingsConflict();
      throw new CoreError("invalid_input", "Your settings file could not be updated to the current format. Check the settings and backup file, then try again.");
    }
  }
  const current = readFileSync(path, "utf8");
  const updated = migrated ? loadStrategy(ctx) : strategy;
  if (strategyPath(ctx) !== path || !sameSettings(path, current)) throw settingsConflict();
  return {
    strategy: updated,
    ...(migrated?.changed ? {migrated} : {}),
    edit(change: Parameters<typeof editStrategy>[1]) {
      if (strategyPath(ctx) !== path || !sameSettings(path, current)) throw settingsConflict();
      return applyEdit(ctx, change);
    },
  };
}
function sameSettings(path: string, expected: string): boolean {
  try { return readFileSync(path, "utf8") === expected; }
  catch { return false; }
}
function settingsConflict() {
  return new CoreError("conflict", "Your settings changed while they were being updated. Try again.");
}
export async function applyEdit(ctx: Ctx, change: Parameters<typeof editStrategy>[1]): Promise<string> {
  const result = editStrategy(strategyPath(ctx), change);
  if (!result.ok) {
    if (result.error.includes("changed during edit")) throw settingsConflict();
    throw new CoreError("invalid_input", result.error, "Check the strategy values and retry.");
  }
  await syncEndpointConfig(ctx);
  return result.diff;
}
/** Private post-edit hook for native strategy document operations. */
export async function finishNativeConfigEdit(ctx: Ctx, op: unknown): Promise<void> {
  if (
    ![
      "account.add",
      "account.edit",
      "account.adopt",
      "account.remove",
      "host.add",
      "host.set",
      "host.remove",
      "host.repo.map",
      "runner.add",
      "runner.set",
      "runner.reorder",
      "runner.remove",
      "routing.set",
      "runner.models.set",
      "runner.models.set_many",
      "dispatch.tierTargets.set",
    ].includes(op as string)
  )
    throw new CoreError("unknown_op", "unknown operation");
  await syncEndpointConfig(ctx);
}
async function syncEndpointConfig(ctx: Ctx): Promise<void> {
  const accounts = loadStrategy(ctx).accounts;
  try { await writeEndpointConfig(ctx, accounts); }
  catch (error) {
    // The edit is already saved; an unavailable endpoint plugin must not report it as failed.
    if (!(error instanceof CoreError && error.code === "plugin_unavailable")) throw error;
    if (Object.values(accounts).some(account => account.connection))
      appendActivity(ctx, {kind: "config", level: "warn", text: `Settings saved, but the OpenCode endpoint configuration was not updated: ${error.message}`});
  }
}
/** A delete-home operation must never remove a shared, default, or symlinked folder. */
export function deletionHome(ctx: Ctx, s: Strategy, name: string): string {
  const account = s.accounts[name];
  if (account.source !== "pacer") throw Error("--delete-home is only available for pacer-managed accounts");
  const folder = accountFolder(ctx, account)!;
  if (existsSync(folder) && lstatSync(folder).isSymbolicLink()) throw Error("refusing to delete a symlinked account home");
  const canonical = (p: string) => existsSync(p) ? realpathSync(p) : resolve(p);
  const target = canonical(folder);
  if (target === parse(target).root) throw Error("refusing to delete a protected account home");
  const protectedPaths = [ctx.home, ctx.pacerHome, join(ctx.home,'.claude'), join(ctx.home,'.codex'), ...Object.values(s.accounts).filter(a => a.name !== name).map(a => accountFolder(ctx,a)).filter((p):p is string=>!!p)];
  if (protectedPaths.some(p => {const c=canonical(p); return c===target || c.startsWith(target+sep);})) throw Error("refusing to delete a protected or shared account home");
  return folder;
}

// Orca ids, labels and resolved folder paths may contain an account email.
function publicValue<T>(value: T): T {
  if (typeof value === "string") return (value.includes("@") ? "[redacted]" : value) as T;
  if (Array.isArray(value)) return value.map(publicValue) as T;
  if (value && typeof value === "object") return Object.fromEntries(Object.entries(value).map(([k, v]) => [k, publicValue(v)])) as T;
  return value;
}
/**
 * The `account.list` reads that need usage plugins, Orca or login probes; native `account.list` composes the rest.
 * `usage` comes from one `computeStatus` for the whole listing (passed in by the caller, or computed here), so the
 * record matches the snapshot and nothing is recomputed per account. Raw readings are diagnostics.
 */
/**
 * Where the account's reading lives in the usage ledger: the kind of owner, whether another
 * account reads the same owner (two accounts on one login), and for Claude accounts how many
 * owners report usage without belonging to any account. No owner id is exposed.
 */
function ledgerDiagnostics(ctx: Ctx, s: Strategy, a: AccountCfg): { owner: { kind: string; shared: boolean } | null; unlinkedOwners?: number } {
  try {
    const { owners, unlinked } = ledgerIndex(ctx, s);
    const own = owners.get(a.name);
    const shared = !!own && [...owners].some(([name, other]) => name !== a.name && other.agent === own.agent && other.owner.id === own.owner.id);
    return { owner: own ? { kind: own.owner.kind, shared } : null, ...(a.kind === "claude" ? { unlinkedOwners: unlinked } : {}) };
  } catch { return { owner: null }; }
}

/** Each account's local ledger owner and the count of unlinked Claude owners, resolved once per strategy and moment. */
const ledgerIndexes = new WeakMap<Strategy, { now: number; home: string; owners: Map<string, AccountOwner>; unlinked: number }>();
function ledgerIndex(ctx: Ctx, s: Strategy) {
  const cached = ledgerIndexes.get(s);
  if (cached && cached.now === ctx.now && cached.home === ctx.pacerHome) return cached;
  const owners = new Map<string, AccountOwner>();
  for (const account of Object.values(s.accounts)) {
    const own = accountOwners(ctx, account, s.hosts).find(candidate => candidate.host === null);
    if (own) owners.set(account.name, own);
  }
  const index = { now: ctx.now, home: ctx.pacerHome, owners, unlinked: unlinkedLedgerOwners(ctx, ledgerOwnersInHome(ctx)).filter(o => o.agent === "claude").length };
  ledgerIndexes.set(s, index);
  return index;
}

export async function accountListPart(ctx: Ctx, s: Strategy, orca: Awaited<ReturnType<typeof readOrcaAccounts>>, a: AccountCfg, status?: Status,
  readings?: Map<string, UsageReading>, endpoints?: Map<string, EndpointCell>) {
  const st = status ?? await computeStatus({...ctx, readOnly: true}, s);
  const runners = Object.values(s.runners).filter(r=>r.account===a.name);
  const identity = a.orcaAccount && (a.kind === "claude" || a.kind === "codex") ? orca?.[a.kind].find(v=>v.id===a.orcaAccount) : undefined;
  // Reuse the reading the listing's computeStatus already made; read only when it
  // was not passed through (ADR 0030: the computation is the single owner).
  const usageReading = markFreshness(readings?.get(a.name) ?? await readAccountUsage({...ctx,readOnly:true},a,runners,false,false,s.hosts), ctx.now);
  const observedAvailability = usageReading.availability ?? usageReading.alternatives?.find(r => r.availability)?.availability;
  // The same per-runner sign-in derivation the snapshot's account rows use (ADR 0030 D6):
  // local non-planner runners are checked individually. Accounts with no checked local runner
  // (no runners, planner-only, or all remote) keep the account-scope check, which the snapshot
  // cannot afford on its 2 s rebuild.
  const scope = accountEvidenceScope(a, s.hosts);
  const checked = runners.filter(r => r.host === null && a.kind !== "endpoint"
    && !(r.agent === s.planner.agent && r.account === s.planner.account))
    .map(r => {
      const provider = st.providers.find(p => p.id === r.id);
      if (provider && "cliSignedIn" in provider) return { signedIn: provider.cliSignedIn };
      return accountSignIn(ctx, a, {...scope, runner: r.name, model: r.model ?? "default", host: "local"});
    });
  const signedIn = a.kind === "endpoint" ? null
    : runners.length && runners.every(r => r.host !== null) ? accountAuthFailure(ctx, scope) ? false : null
    : checked.some(v => v.signedIn === false) ? false
    : checked.some(v => v.signedIn == null) && (a.kind === "grok" || a.kind === "cursor") ? null
    : checked.length ? true
    : accountSignIn(ctx, a, scope).signedIn ?? (accountAuthFailure(ctx, scope) ? false : null);
  return {label: identity?.label, signedIn: signedIn ?? (identity ? true : null), usageReading, usageState: st.accounts?.find(row => row.name === a.name)?.usageState,
    // Diagnostics keep the first reading as the place clients look for the source's own word on the account.
    diagnostics: {readings: [{...usageReading, ...(observedAvailability ? {availability: observedAvailability} : {})}, ...(usageReading.alternatives ?? [])], ...ledgerDiagnostics(ctx, s, a)}, endpoint: endpoints?.get(a.name) ?? await endpointRow(ctx, a)};
}
export async function list(ctx: Ctx) {
  const s = loadStrategy(ctx);
  // One computation per listing: its readings and endpoint rows feed every account row.
  const readings = new Map<string, UsageReading>();
  const endpoints = new Map<string, EndpointCell>();
  const [orca, status] = await Promise.all([readOrcaAccounts(ctx), computeStatus({...ctx, readOnly: true}, s, {readings, endpoints})]);
  const rows = await Promise.all(Object.values(s.accounts).map(async a => {
    const runners = Object.values(s.runners).filter(r=>r.account===a.name);
    const folder = accountFolder(ctx,a);
    const {label, signedIn, usageReading, usageState, diagnostics, endpoint} = await accountListPart(ctx, s, orca, a, status, readings, endpoints);
    // Keep listing order stable when declarations precede inferred runners.
    return {...a, label: label ?? a.name, folder, runners:runners.map(r=>r.id).sort(), executors:runners.map(r=>r.id).sort(),
      ...(s.planner.account === a.name ? {locked: "Planner — can't remove"} : runners.length ? {locked: `In use by ${runners.length} executor(s)`} : {}),
      signedIn, usageCheck: accountUsageCapability(a, runners), runnable: a.source !== "orca" || folder !== null, usageReading, usageState, diagnostics, ...endpoint};
  }));
  return rows.map(row => {
    const native = row.kind === "claude" || row.kind === "codex";
    const folder = row.folder ?? (row.kind === "codex" ? join(ctx.home, ".codex") : join(ctx.home, ".claude"));
    const signin = native && row.signedIn === false
      ? `${row.kind === "codex" ? "CODEX_HOME" : "CLAUDE_CONFIG_DIR"}=${shq(folder)} ${row.kind === "codex" ? "codex login" : "claude\n# Then run /login to sign in."}` : undefined;
    // Runner ids are validated identifiers; their @host suffix is not an email.
    return {...publicValue({...row, ...(signin ? {signin_command: signin} : {})}), runners: row.runners, executors: row.executors};
  });
}

// Extended options preserve the existing CLI's endpoint and Orca-link workflows.
export interface AddOptions {
  kind: string; name: string; home?: string; orca?: string; usage?: string;
  quotaSource?: string; weeklyTokens?: string; noLogin?: boolean;
}
export async function add(ctx: Ctx, options: AddOptions) {
  try {
    const {strategy: s, migrated, edit} = ensureAccounts(ctx);
    const {kind, name} = options;
    const flags: Record<string, string | true> = {};
    for (const [key, value] of Object.entries({home: options.home, orca: options.orca, usage: options.usage, "quota-source": options.quotaSource, "weekly-tokens": options.weeklyTokens, "no-login": options.noLogin || undefined})) if (value !== undefined) flags[key] = value;
    if (!/^[a-z0-9][a-z0-9-]*$/.test(name)) throw Error("account name must contain lowercase letters, digits and hyphens");
    if (s.accounts[name]) throw Error(`account ${name} already exists`);
    if (!['claude','codex','endpoint'].includes(kind)) throw Error("only claude, codex and endpoint accounts can be added");
    const value: Record<string,unknown> = {kind}; let folder: string | null = null;
    if (flags.orca) {
      if (kind !== 'claude' && kind !== 'codex') throw Error("Orca links require claude or codex");
      if (Object.keys(flags).some(k=>k!=='orca')) throw Error("--orca cannot be combined with home, login or endpoint options");
      const data = await readOrcaAccounts(ctx);
      if (!data?.[kind].some(a=>a.id===flags.orca)) throw Error("Orca account id not found for that kind");
      value.orca_account=flags.orca;
    } else if (kind === 'endpoint') {
      if (flags.home || flags['no-login']) throw Error("endpoint accounts do not have a home or login");
      if (!['quota','metered','unmetered'].includes(String(flags.usage))) throw Error("endpoint requires --usage quota, metered or unmetered");
      value.usage = flags.usage;
      if (flags['quota-source']) {
        if (flags['quota-source'] !== 'arkcli' || flags.usage !== 'quota') throw Error("--quota-source arkcli requires quota usage");
        value.quota_source=flags['quota-source'];
      }
      if (flags['weekly-tokens']) {
        const n=parseSize(flags['weekly-tokens']); if (n===null || !Number.isFinite(n) || n<=0 || flags.usage !== 'metered') throw Error("--weekly-tokens requires a positive metered budget");
        value.budget={weekly_tokens:n};
      }
    } else {
      if (flags.usage || flags['quota-source'] || flags['weekly-tokens']) throw Error("usage options are only supported for endpoints");
      folder=resolve(typeof flags.home==='string' ? flags.home.replace(/^~(?=\/|$)/,ctx.home) : join(ctx.home,`.${kind}-${name}`));
      if (existsSync(folder)) throw Error("account home already exists; choose a new folder");
      value.home=folder;
    }
    // Validate before creating a folder; the edit writes no bytes on refusal.
    const diff=await edit(doc=>doc.addMappingEntry('accounts',name,value));
    if (folder) {
      try { mkdirSync(folder,{recursive:true,mode:0o700}); chmodSync(folder,0o700); }
      catch(e) {await applyEdit(ctx,doc=>doc.removeMappingEntry('accounts',name)); throw e;}
    }
    const account = loadStrategy(ctx).accounts[name];
    if (folder && account.kind === "claude") {
      try { ensureManagedClaudeStatusLine(ctx, account); }
      catch { /* Account creation still succeeds when passive telemetry cannot be configured. */ }
    }
    return {account, folder, diff, ...(migrated ? {migrated} : {})};
  } catch (e) {
    const error = toCoreError(e);
    throw new CoreError(error.code, error.message, error.hint ?? "Check the account name, options and configured accounts.");
  }
}

export async function remove(ctx: Ctx, name: string, {deleteHome = false}: {deleteHome?: boolean} = {}) {
  try {
    const {strategy: s, migrated, edit} = ensureAccounts(ctx);
    const a = s.accounts[name]; if (!a) throw Error(`unknown account: ${name}`);
    if (s.planner.account === name || Object.values(s.runners).some(r => r.account === name)) throw new CoreError("conflict", `account ${name} is in use`, "Remove its runners and change the planner first.");
    const folder = deleteHome ? deletionHome(ctx, s, name) : null;
    const diff = await edit(doc => doc.removeMappingEntry('accounts', name));
    retireEvidence(ctx, accountEvidenceScope(a, s.hosts));
    // The account's reading stays in the usage ledger: it belongs to the login or folder that
    // reported it, which another account or strategy may share, and it ages out once nothing reads it.
    if (folder) rmSync(folder, {recursive: true, force: true});
    return {removed: true as const, diff, ...(migrated ? {migrated} : {})};
  } catch (e) {
    const error = toCoreError(e);
    throw new CoreError(error.code, error.message, error.hint ?? "Check the account name, options and configured accounts.");
  }
}

/** Paid overflow is an explicit per-account opt-in; it lets routing launch past an exhausted included quota. */
export async function setAllowPaid(ctx: Ctx, name: string, allowPaid: boolean) {
  try {
    // Opting into paid overflow can spend the user's money; a delegated task must not grant it to itself.
    if (allowPaid && isExecutorSession(ctx))
      throw new CoreError("not_allowed", "PACER_ROLE=executor: enabling allow_paid can spend paid credits; ask the user to run it outside a delegated task.");
    const {strategy: s, migrated, edit} = ensureAccounts(ctx);
    const a = s.accounts[name];
    if (!a) throw new CoreError("not_found", `unknown account: ${name}`, `configured: ${Object.keys(s.accounts).join(", ")}`);
    const diff = await edit(doc => { doc.setIn(["accounts", name, "allow_paid"], allowPaid); });
    return {previous: a.allowPaid, allowPaid, diff, ...(migrated ? {migrated} : {})};
  } catch (e) { throw toCoreError(e); }
}

const signinPolls = new Map<string, ReturnType<typeof setInterval>>();

/** Refresh for ten minutes while an interactive login completes. */
function watchSignin(ctx: Ctx, name: string): void {
  const key = join(ctx.pacerHome, name);
  clearInterval(signinPolls.get(key));
  let remaining = 40;
  let pending = false;
  const timer = setInterval(async () => {
    if (--remaining <= 0) { clearInterval(timer); signinPolls.delete(key); }
    if (pending) return;
    pending = true;
    try {
      const s = loadStrategy(ctx), account = s.accounts[name];
      if (account) await readAccountUsage({...ctx, now: Date.now() / 1000}, account, Object.values(s.runners).filter(r => r.account === name), true, false, s.hosts);
    } catch { /* A later poll can retry a temporary usage or configuration failure. */ }
    finally { pending = false; }
  }, 15000);
  timer.unref();
  signinPolls.set(key, timer);
}

export async function signin(ctx: Ctx, name: string, o: {target?: TerminalOptions["target"];requestId?:string} = {}, deps: Partial<TerminalDeps> = {}) {
  const account = loadStrategy(ctx).accounts[name];
  if (!account) throw new CoreError("invalid_input", `unknown account: ${name}`);
  if (account.kind !== "claude" && account.kind !== "codex") throw new CoreError("not_allowed", `account ${name} has no supported login`);
  const folder = accountFolder(ctx, account);
  if (account.source === "orca" && !folder) throw new CoreError("not_allowed", "Orca account folder not found");
  const result = await openInTerminal(ctx, {
    argv: account.kind === "codex" ? ["codex", "login"] : ["claude"],
    env: {[account.kind === "codex" ? "CODEX_HOME" : "CLAUDE_CONFIG_DIR"]: folder ?? join(ctx.home, account.kind === "codex" ? ".codex" : ".claude")},
    title: `Sign in to ${name}`, target: o.target, requestId:o.requestId,
  }, deps);
  watchSignin(ctx, name);
  return result;
}
