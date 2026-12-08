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
import { readUsageEntry, writeUsageEntry } from "./store";
import { writeLedger } from "./ledger";
import { accountOwners } from "./owner";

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
  // The persisted store is the service's shared cache: a one-shot CLI process reads the same
  // last good reading the service saved, marked stale by the freshness rules. Read lazily so
  // the hot memo path stays disk-free.
  const storedFor = () => account ? readUsageEntry(ctx, accountEvidenceScope(account, hosts).identity, source) : null;
  if(cacheOnly){
    const reading = hit?.value ?? storedFor();
    return reading ? markFreshness(reading, ctx.now) : {windows: [], capturedAt: null, stale: true};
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
    // Last good reading for a failed or regressed refresh: the live memo, else the persisted store.
    const lastGood = hit?.value?.windows.length ? hit.value : storedFor();
    try {
      // A code in the plugin's reading is the plugin's claim, so it is dropped; only errors pacer raised keep one (below).
      const value=withoutErrorCode(await Promise.race([base(ctx,cfg,account,refresh),new Promise<never>((_,reject)=>{timer=setTimeout(()=>reject(Error(`usage source ${source} timed out`)),10000);})]));
      if (account) recordAuthReading(ctx, account.name, value, accountEvidenceScope(account, hosts));
      const replacesHistory = value.availability?.reason === "authentication_failed" || value.availability?.reason === "subscription_missing";
      entry.value = replacesHistory ? value : value.error && lastGood?.windows.length
        ? { ...withoutErrorCode(lastGood), stale: true, error: value.error, ...(value.availability ? { availability: value.availability } : {}) }
        : hit?.value?.capturedAt != null && (value.capturedAt == null || value.capturedAt < hit.value.capturedAt)
          ? hit.value : value;
      return entry.value;
    } catch (e) {
      // A plugin's error reply is the plugin's failure, whatever code it chose.
      const code = raisedByPacer(e) ? { errorCode: e.code } : {};
      const value = {windows: [], capturedAt: null, stale: false, error: String(e), ...code};
      if (account) recordAuthReading(ctx, account.name, value, accountEvidenceScope(account, hosts));
      entry.value = lastGood?.windows.length
        ? { ...withoutErrorCode(lastGood), stale: true, error: value.error, ...code }
        : value;
      return entry.value;
    }
    finally{
      trace(`usage.${cfg.quotaSource === "arkcli" ? "arkcli" : cfg.id}`);clearTimeout(timer);entry.pending=undefined;
      // The store is a cache: failing to persist must never fail a reading that succeeded.
      if (account && entry.value) try { writeUsageEntry(ctx, accountEvidenceScope(account, hosts).identity, source, entry.value); } catch { /* next read retries */ }
    }
  })();
  return entry.pending;
}

/**
 * File a successful provider reading in the usage ledger under the account's local owner.
 * Claude readings are written where they are captured (status line, stream), not here.
 */
function recordInLedger(ctx: Ctx, account: AccountCfg, reading: UsageReading): void {
  if (account.kind === "claude" || reading.error || reading.stale || reading.capturedAt === null || reading.remoteHost) return;
  if (reading.source === "reactive" || reading.source === "unmetered") return;
  const own = accountOwners(ctx, account).find(candidate => candidate.host === null);
  if (!own) return;
  // The ledger is a record of what the provider said; failing to save it never fails the read.
  try {
    writeLedger(ctx, own.agent, own.owner, { capturedAt: reading.capturedAt, source: reading.source ?? "provider-cli",
      windows: reading.windows.filter(w => w.name !== "limit"), spendUsd: reading.spendUsd ?? null });
  } catch { /* next read retries */ }
}

/** Read one budget per account, aggregating metered model usage exactly once. */
export async function readAccountUsage(ctx: Ctx, account: AccountCfg, runners: RunnerCfg[], refresh = false, cacheOnly = false, hosts?: Record<string, import("../config/hosts").HostCfg>): Promise<UsageReading> {
  const reading = await readAccountUsageUnrecorded(ctx, account, runners, refresh, cacheOnly, hosts);
  if (!cacheOnly) recordInLedger(ctx, account, reading.remoteHost ? (reading.alternatives ?? []).find(r => !r.remoteHost) ?? reading : reading);
  return reading;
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
