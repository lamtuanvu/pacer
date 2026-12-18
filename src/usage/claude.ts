import type { AccountCfg } from "../config/accounts";
import type { Ctx, UsageWindow } from "../types";
import { isObj, parseTs } from "../util";
import { writeLedger } from "./ledger";
import { claudeAccountOwner } from "./owner";

/** Claude Code's rate-limit object in pacer's window names. A window that was not reported is left out. */
export function claudeWindows(limits: Record<string, unknown>): UsageWindow[] {
  const windows: UsageWindow[] = [];
  const add = (key: string, name: string, lengthS: number, paced: boolean) => {
    const value = limits[key];
    if (!isObj(value)) return;
    const used = typeof value.used_percentage === "number" && Number.isFinite(value.used_percentage) && value.used_percentage >= 0 ? value.used_percentage : null;
    windows.push({ name, usedPct: used, resetsAt: parseTs(value.resets_at), lengthS, paced });
  };
  add("seven_day", "weekly", 7 * 86400, true);
  add("five_hour", "5h", 5 * 3600, false);
  return windows;
}

/** Capture public quota telemetry emitted by Claude itself, never its credentials. */
export function captureClaudeStreamUsage(ctx: Ctx, account: AccountCfg, stdout: string): boolean {
  if (account.kind !== "claude") return false;
  const windows: Record<string, {used_percentage: number; resets_at: number | null}> = {};
  // unifiedWindows is the server's full window list; a bare rateLimitType event names only one window.
  let unifiedList = false;
  for (const line of stdout.split("\n")) {
    let event: unknown;
    try { event = JSON.parse(line); } catch { continue; }
    if (!isObj(event) || event.type !== "rate_limit_event" || !isObj(event.rate_limit_info)) continue;
    const info = event.rate_limit_info;
    if (isObj(info.unifiedWindows) && isObj(info.unifiedWindows.seven_day)) unifiedList = true;
    const unified = isObj(info.unifiedWindows) ? info.unifiedWindows : {};
    for (const name of ["seven_day", "five_hour"]) {
      const window = unified[name] ?? (info.rateLimitType === name ? info : undefined);
      if (!isObj(window)) continue;
      const used = window.utilization;
      if (typeof used !== "number" || !Number.isFinite(used) || used < 0 || used > 1) continue;
      windows[name] = {used_percentage: Math.round(used * 10000) / 100, resets_at: parseTs(window.resetsAt)};
    }
  }
  // Do not replace a complete account snapshot with incomplete telemetry or
  // make an older, missing window look fresh by borrowing this timestamp.
  // Since Claude Code 2.1.332 the unified list carries no five_hour window, so a
  // unified list with seven_day is complete; a lone single-window event is not.
  if (!windows.seven_day || (!unifiedList && !windows.five_hour)) return false;
  // Filed under whoever is signed in to the account's folder; an account with no owner has nowhere to file it.
  const owner = claudeAccountOwner(ctx, account);
  if (!owner) return false;
  const filed = writeLedger(ctx, "claude", owner, { capturedAt: ctx.now, source: "session-log", windows: claudeWindows(windows) });
  return filed !== "skipped" && filed !== "rejected";
}

/** Scan a completed stream without retaining the agent transcript in memory. */
export async function captureClaudeStreamUsageFile(ctx: Ctx, account: AccountCfg, path: string): Promise<boolean> {
  const decoder = new TextDecoder();
  let pending = "", oversized = false;
  let lastEvent = "";
  for await (const chunk of Bun.file(path).stream()) {
    pending += decoder.decode(chunk, {stream: true});
    let newline: number;
    while ((newline = pending.indexOf("\n")) !== -1) {
      const line = pending.slice(0, newline);
      pending = pending.slice(newline + 1);
      if (!oversized && line.includes('"rate_limit_event"')) lastEvent = line;
      oversized = false;
    }
    if (pending.length > 1024 * 1024) { pending = ""; oversized = true; }
  }
  pending += decoder.decode();
  if (!oversized && pending.includes('"rate_limit_event"')) lastEvent = pending;
  return lastEvent ? captureClaudeStreamUsage(ctx, account, lastEvent) : false;
}

/** Claude's final result is the user-facing text in a structured run. */
export function claudeResultFromStream(stdout: string): string | null {
  for (const line of stdout.trimEnd().split("\n").reverse()) {
    let event: unknown;
    try { event = JSON.parse(line); } catch { continue; }
    if (isObj(event) && event.type === "result" && typeof event.result === "string") return event.result;
  }
  return null;
}
