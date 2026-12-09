import type { AccountCfg } from "../config/accounts";
import type { HostCfg } from "../config/hosts";
import type { Ctx, UsageReading } from "../types";
import { rateLimitObservation, readingFromObservation } from "../usage/codex";
import { pluginRegistry } from "../plugins";
import { issueConfiguredRemoteUsage } from "../plugins/remote-usage-issuer";
import { HOST_RUNNER_METHODS } from "../plugins/host-runner-protocol";
import { writeLedger } from "../usage/ledger";
import { codexFolderOwner, remoteCodexFolder } from "../usage/owner";

/** Passive Codex usage only; SSH or parse failures must never fail a task or host check. */
export async function probeCodexUsage(ctx: Ctx, host: HostCfg, account: AccountCfg): Promise<UsageReading | null> {
  if (account.kind !== "codex") return null;
  try {
    const grant = issueConfiguredRemoteUsage(ctx, host, account);
    const registry = pluginRegistry(ctx), caller = registry.find(ctx, "remoteCaller", () => true);
    if (caller !== "pacer-remote-caller") return null;
    const result = await registry.callWithIssuedHostUsage<ReturnType<typeof HOST_RUNNER_METHODS["hostRunner.run"]["result"]["parse"]>>(
      ctx, caller, "remoteCaller.usageRead",
      { alias: host.alias, ...(grant.resource.args[0] ? { home: grant.resource.args[0] } : {}) }, grant);
    if (result.code !== 0) return null;
    const observations = result.stdout.split("\n").slice(0, -1).flatMap(line => {
      try { const value = rateLimitObservation(JSON.parse(line)); return value ? [value] : []; } catch { return []; }
    }).filter(value => value.observedAt !== null && value.observedAt <= ctx.now)
      .sort((a, b) => b.observedAt! - a.observedAt!);
    if (!observations.length) return null;
    const reading: UsageReading = { ...readingFromObservation(observations[0]), remoteHost: host.alias };
    // Filed in the usage ledger under this host's folder (ADR 0035); the reader finds it there.
    try {
      writeLedger(ctx, "codex", codexFolderOwner(host.alias, remoteCodexFolder(host, account)),
        { capturedAt: reading.capturedAt!, source: reading.source ?? "session-log", windows: reading.windows.filter(w => w.name !== "limit") });
    } catch { /* filing must not fail a probe that succeeded */ }
    return reading;
  } catch { return null; }
}
