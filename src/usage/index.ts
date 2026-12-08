import { readPluginUsage } from "../plugins/usage-broker";
import { accountEvidenceScope } from "../evidence/scope";
import { statusTimer } from "./trace";
import type { AccountCfg, RunnerCfg } from "../config/accounts";
import type { ProviderCfg } from "../config/strategy";
import type { Ctx, UsageReading } from "../types";
import { usageAdapter } from "./adapter";
export type { RefreshCapability } from "./adapter";
import { recordAuthReading } from "./auth";
import { cachedRemoteUsage } from "../remote/usage";
import { raisedByPacer } from "../core/errors";
import { USAGE_MEMO_S, markFreshness } from "./freshness";
import { loadStrategy } from "../config/strategy";
import { writeLedger } from "./ledger";
import { accountOwners, readAccountLedger } from "./owner";

async function base(ctx: Ctx, cfg: ProviderCfg, account?: AccountCfg, refresh = false): Promise<UsageReading> {
  return readPluginUsage(ctx, cfg, account, refresh);
}

function withoutErrorCode({ errorCode: _code, ...reading }: UsageReading): UsageReading {
  return reading;
}

const sources = new Map<string, {at:number; value?:UsageReading; pending?:Promise<UsageReading>; refreshing?:boolean}>();

/** Test hook: drop the in-process memo so a second caller behaves like a cold process reading the persisted store. */
export function clearUsageMemo(): void {
  sources.clear();
}
async function cachedBase(ctx:Ctx,cfg:ProviderCfg,account?:AccountCfg, refresh = false, cacheOnly = false, hosts?: Record<string, import("../config/hosts").HostCfg>):Promise<UsageReading> {
  const source=cfg.usage === "quota" ? cfg.quotaSource === "arkcli" ? "arkcli" : cfg.id : JSON.stringify(cfg);
  const key=`${ctx.pacerHome}:${source}:${JSON.stringify(account ?? null)}:${JSON.stringify(hosts ?? {})}`;
  const hit=sources.get(key);
  if(cacheOnly){
    return hit?.value ? markFreshness(hit.value, ctx.now) : {windows: [], capturedAt: null, stale: true};
  }
  if(hit?.pending) {
    if (!refresh || hit.refreshing) return hit.pending;
    await hit.pending;
    return cachedBase(ctx, cfg, account, true, false, hosts);
  }
  if(!refresh && hit?.value && ctx.now-hit.at>=0 && ctx.now-hit.at<USAGE_MEMO_S)return hit.value;
  const entry:{at:number;value?:UsageReading;pending?:Promise<UsageReading>;refreshing?:boolean}={at:ctx.now,refreshing:refresh};
  sources.set(key,entry);
  entry.pending=(async()=>{
    const trace = statusTimer(ctx);
    let timer:ReturnType<typeof setTimeout>|undefined;
    // Last good reading of this process for a failed or regressed collection; the ledger holds the durable one.
    const lastGood = hit?.value?.windows.length ? hit.value : null;
    try {
      // A code in the plugin's reading is the plugin's claim, so it is dropped; only errors pacer raised keep one (below).
      const value=withoutErrorCode(await Promise.race([base(ctx,cfg,account,refresh),new Promise<never>((_,reject)=>{timer=setTimeout(()=>reject(Error(`usage source ${source} timed out`)),10000);})]));
      if (account) recordAuthReading(ctx, account.name, value, accountEvidenceScope(account, hosts));
      const replacesHistory = value.availability?.reason === "authentication_failed" || value.availability?.reason === "subscription_missing";
      entry.value = replacesHistory ? value : value.error && lastGood?.windows.length
        ? { ...withoutErrorCode(lastGood), stale: true, error: value.error, ...(value.availability ? { availability: value.availability } : {}) }
        : hit?.value?.capturedAt != null && (value.capturedAt == null || value.capturedAt < hit.value.capturedAt)
          ? hit.value : value;
      // Remember when the source was asked: a failure is an observation of that moment, however often it is read back.
      return entry.value = { ...entry.value, collectedAt: entry.at };
    } catch (e) {
      // A plugin's error reply is the plugin's failure, whatever code it chose.
      const code = raisedByPacer(e) ? { errorCode: e.code } : {};
      const value = {windows: [], capturedAt: null, stale: false, error: String(e), ...code};
      if (account) recordAuthReading(ctx, account.name, value, accountEvidenceScope(account, hosts));
      entry.value = lastGood?.windows.length
        ? { ...withoutErrorCode(lastGood), stale: true, error: value.error, ...code }
        : value;
      // Remember when the source was asked: a failure is an observation of that moment, however often it is read back.
      return entry.value = { ...entry.value, collectedAt: entry.at };
    }
    finally{
      trace(`usage.${cfg.quotaSource === "arkcli" ? "arkcli" : cfg.id}`);clearTimeout(timer);entry.pending=undefined;
    }
  })();
  return entry.pending;
}

/**
 * File a successful provider reading in the usage ledger under the account's local owner.
 * Claude readings are written where they are captured (status line, stream), not here.
 */
function recordInLedger(ctx: Ctx, account: AccountCfg, reading: UsageReading, asked = false): boolean {
  if (account.kind === "claude" || reading.error || reading.stale || reading.capturedAt === null || reading.remoteHost) return false;
  if (reading.source === "reactive" || reading.source === "unmetered") return false;
  const own = accountOwners(ctx, account).find(candidate => candidate.host === null);
  if (!own) return false;
  // The ledger is a record of what the provider said; failing to save it never fails the read.
  try {
    // Earlier samples the source also returned go in first, oldest first, so a window only they
    // carry is kept by the ledger's own rule for omitted windows.
    for (const earlier of [...(reading.alternatives ?? [])].filter(r => !r.remoteHost && !r.error && r.capturedAt !== null && r.capturedAt < reading.capturedAt!)
      .sort((a, b) => a.capturedAt! - b.capturedAt!)) {
      writeLedger(ctx, own.agent, own.owner, { capturedAt: earlier.capturedAt!, source: earlier.source ?? reading.source ?? "provider-cli",
        windows: earlier.windows.filter(w => w.name !== "limit") });
    }
    return writeLedger(ctx, own.agent, own.owner, { capturedAt: reading.capturedAt, source: reading.source ?? "provider-cli",
      windows: reading.windows.filter(w => w.name !== "limit"), spendUsd: reading.spendUsd ?? null }, asked) !== "skipped";
  } catch { return false; }
}

function configuredHosts(ctx: Ctx): Record<string, import("../config/hosts").HostCfg> | undefined {
  try { return loadStrategy(ctx).hosts; } catch { return undefined; }
}

const NO_CLAUDE_READING = "no Claude rate-limit data yet (the Claude Code status line writes it)";

/**
 * An account's usage, straight from the ledger (ADR 0035). Collecting from a provider and
 * showing a reading are separate: this first lets the account's source file what it has
 * (Codex logs, a plan command, measured spend; nothing for Claude, whose sessions file their
 * own), then returns the ledger's reading. A source that fails adds `error` and changes
 * nothing else: the last good reading keeps its capture time, and freshness follows from that.
 */
export async function readAccountUsage(ctx: Ctx, account: AccountCfg, runners: RunnerCfg[], refresh = false, cacheOnly = false, knownHosts?: Record<string, import("../config/hosts").HostCfg>): Promise<UsageReading> {
  // A Codex account also reads the folders it has on hosts; a caller that does not pass them gets the configured ones.
  const hosts = knownHosts ?? (account.kind === "codex" ? configuredHosts(ctx) : undefined);
  if (account.usage === "reactive" || account.usage === "unmetered" || cacheOnly) return readAccountLedger(ctx, account, hosts);
  if (account.kind === "claude") {
    const filed = readAccountLedger(ctx, account, hosts);
    return filed.capturedAt === null ? { ...filed, error: NO_CLAUDE_READING } : filed;
  }
  const collected = await readAccountUsageUnrecorded(ctx, account, runners, refresh, false, hosts);
  if (collected.source === "reactive" || collected.source === "unmetered") { const { collectedAt: _asked, ...contract } = collected; return contract; }
  const local = collected.remoteHost ? (collected.alternatives ?? []).find(r => !r.remoteHost) ?? collected : collected;
  const recorded = recordInLedger(ctx, account, local, refresh);
  const filed = readAccountLedger(ctx, account, hosts);
  // A read-only context (a strategy preview) files nothing; it shows what the source just said when that is newer.
  if (!recorded && ctx.readOnly && !local.error && !local.stale && local.capturedAt !== null && local.capturedAt <= ctx.now
    && local.capturedAt > (filed.capturedAt ?? -Infinity)) {
    const { alternatives: _alternatives, collectedAt: _asked, ...unfiled } = local;
    return unfiled;
  }
  // A source that reports windows without saying when (a log line with no timestamp) cannot be
  // filed. It is shown as a reading of unknown age, unless the ledger already has a dated one. A
  // later collection that fails keeps it, with the failure beside it, like any other reading.
  if (filed.capturedAt === null && collected.capturedAt === null && collected.windows.length) return undatedReading(collected, ctx.now);
  // What the source said about the account itself (signed out, no subscription, credits) was
  // observed when it was collected. When that is the reading just filed, it belongs to it. When
  // the collection failed or filed nothing, it travels as a reading of its own time, so an account
  // that just lost its subscription is excluded at once and never borrows an older reading's time.
  const said = { ...(collected.availability ? { availability: collected.availability } : {}), ...(collected.spending ? { spending: collected.spending } : {}) };
  const failure = { ...(collected.error ? { error: collected.error } : {}), ...(collected.error && collected.errorCode ? { errorCode: collected.errorCode } : {}) };
  if (!collected.availability && !collected.spending) return { ...filed, ...failure };
  if (!collected.error && filed.capturedAt !== null && filed.capturedAt === collected.capturedAt) return { ...filed, ...said };
  // Stamped with the moment the source was asked (at most once a minute), not with each read of that answer.
  const asked = collected.collectedAt ?? ctx.now;
  const observed: UsageReading = { windows: [], capturedAt: collected.error ? asked : collected.capturedAt ?? asked, stale: false,
    ...(collected.source ? { source: collected.source } : {}), ...said };
  return { ...filed, alternatives: [observed, ...(filed.alternatives ?? [])], ...failure };
}

/**
 * A reading with windows but no time, as it is shown. What a failing source said about the account
 * (signed out, out of credits) was observed when it was asked: an undated reading has no time to
 * lend it, and a fact without a time excludes nothing, so it travels as a reading of its own time.
 */
export function undatedReading(collected: UsageReading, now: number): UsageReading {
  const { alternatives: _alternatives, collectedAt: asked, ...undated } = collected;
  if (!collected.error || (!collected.availability && !collected.spending)) return undated;
  const { availability, spending, ...windowsOnly } = undated;
  return { ...windowsOnly, alternatives: [{ windows: [], capturedAt: asked ?? now, stale: false,
    ...(collected.source ? { source: collected.source } : {}), ...(availability ? { availability } : {}), ...(spending ? { spending } : {}) }] };
}

async function readAccountUsageUnrecorded(ctx: Ctx, account: AccountCfg, runners: RunnerCfg[], refresh = false, cacheOnly = false, hosts?: Record<string, import("../config/hosts").HostCfg>): Promise<UsageReading> {
  const model = runners[0]?.model ?? account.model;
  const cfg: ProviderCfg = {
    id: account.kind === "claude" ? "claude-code" : account.kind === "endpoint" ? account.name : account.kind,
    via: account.kind === "endpoint" ? "opencode" : null, model,
    usage: account.usage, allowPaid: account.allowPaid, cooldownS: account.cooldownS,
    quotaSource: account.quotaSource === "arkcli" || account.usageSource === "arkcli" ? "arkcli" : null,
    weeklyTokens: account.weeklyTokens, weeklyUsd: account.weeklyUsd,
  };
  // Orca is never a usage source; a legacy usage_source: orca reads natively (claude/codex) or reactively.
  if (account.usageSource === "orca" && account.kind !== "claude" && account.kind !== "codex") cfg.usage = "reactive";
  if (account.usage !== "metered") {
    const local = await cachedBase(ctx, cfg, account, refresh, cacheOnly, hosts);
    const remote = account.kind === "codex" && account.usage === "quota" ? cachedRemoteUsage(ctx, account, hosts) : null;
    if (!remote) return local;
    const remoteNewer = remote.capturedAt != null && (local.capturedAt === null || remote.capturedAt > local.capturedAt);
    return remoteNewer ? { ...remote, alternatives: [...(remote.alternatives ?? []), local] } : { ...local, alternatives: [...(local.alternatives ?? []), remote] };
  }
  const models = [...new Set(runners.map(r => r.model))];
  const readings = await Promise.all(models.map(model => cachedBase(ctx, { ...cfg, model }, account, refresh, cacheOnly, hosts)));
  if (!readings.length) return cachedBase(ctx, cfg, account, refresh, cacheOnly, hosts);
  const first = readings[0];
  return {
    ...first,
    spendUsd: readings.every(r => r.spendUsd != null) ? readings.reduce((sum, r) => sum + r.spendUsd!, 0) : undefined,
    windows: first.windows.map(w => ({ ...w, usedPct: readings.some(r => !!r.error || r.windows.find(v => v.name === w.name)?.usedPct == null) ? null : readings.reduce((sum, r) => sum + (r.windows.find(v => v.name === w.name)?.usedPct ?? 0), 0) })),
    capturedAt: readings.every(r => r.capturedAt !== null) ? Math.min(...readings.map(r => r.capturedAt!)) : null,
    stale: readings.some(r => r.stale || !!r.error),
    ...(readings.some(r => r.error) ? { error: readings.filter(r => r.error).map(r => r.error).join("; ") } : {}),
    ...(readings.find(r => r.error && r.errorCode) ? { errorCode: readings.find(r => r.error && r.errorCode)!.errorCode } : {}),
  };
}

/** Refresh is a source capability, not a request to read native credentials. */
export function usageRefreshCapability(account: AccountCfg): "provider-command" | "passive-log" | "unavailable" {
  const cfg = { id: account.kind === "claude" ? "claude-code" : account.kind === "endpoint" ? account.name : account.kind,
    usage: account.usage, quotaSource: account.quotaSource === "arkcli" || account.usageSource === "arkcli" ? "arkcli" : null } as ProviderCfg;
  return usageAdapter(cfg).capability;
}
