import { createHash, randomUUID } from "node:crypto";
import { mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import type { Ctx } from "../types";
import { isObj } from "../util";
import { loadStrategy } from "../config/strategy";
import type { AccountCfg } from "../config/accounts";
import { opencodeModelIds } from "../endpoints/detect";
import { readCachedCatalog, type CatalogModel } from "../endpoints/catalog";
import type { SetupDeps } from "../core/opencode-setup";
import { cliModels, codexModels } from "./agent-listings";

export interface AvailableModel { id: string; name?: string; context?: number; output?: number; tools?: boolean; costIn?: number | null; costOut?: number | null; release?: string }
/**
 * Where a listing came from. `codex` (Codex's saved model list), `cursor` (`cursor-agent models`) and `agy`
 * (`agy models`) feed only the Add-a-model pick list; clients treat a source they don't know as a plain listing.
 */
export type ModelSource = "opencode" | "connection" | "codex" | "cursor" | "grok" | "agy" | "discovery" | "none";
/** Listings that run a CLI, and so are cached. */
const CACHED: readonly unknown[] = ["opencode", "cursor", "grok", "agy"];
/** `provider` names a listing for display: the account's provider for OpenCode accounts, else the account name. */
export interface AvailableModels { runner: string; source: ModelSource; models: AvailableModel[] | null; fetchedAt: number; note?: string; provider?: string }

/** CLI listings (OpenCode, Cursor, Antigravity) are cached for ten minutes; connection lists and Codex's saved list are read fresh every call. */
const TTL_S = 600;
function cacheFile(ctx: Ctx, runnerId: string): string {
  const hash = createHash("sha256").update(runnerId).digest("hex");
  return join(ctx.pacerHome, "cache", "available-models", `${hash}.json`);
}

function readCache(ctx: Ctx, path: string, agents: boolean): AvailableModels | null {
  try {
    const v = JSON.parse(readFileSync(path, "utf8"));
    if (!isObj(v) || typeof v.runner !== "string" || typeof v.fetchedAt !== "number"
      || (v.models !== null && !Array.isArray(v.models))) return null;
    // Only CLI listings are cached; a stale connection listing must never be served. The model checks
    // (agents off) read only OpenCode listings, as before agent listings existed.
    if (v.source !== "opencode" && !(agents && CACHED.includes(v.source))) return null;
    if (ctx.now - v.fetchedAt >= TTL_S) return null;
    return v as unknown as AvailableModels;
  } catch { return null; }
}
function writeCache(ctx: Ctx, path: string, value: AvailableModels) {
  if (ctx.readOnly) return;
  try {
    mkdirSync(join(ctx.pacerHome, "cache", "available-models"), { recursive: true, mode: 0o700 });
    // unique temp name so concurrent calls for the same runner don't collide on the same file
    const temp = `${path}.${randomUUID()}.tmp`;
    writeFileSync(temp, JSON.stringify(value), { flag: "wx", mode: 0o600 });
    renameSync(temp, path);
  } catch {
    // best effort: a cache write failure must not fail the listing
  }
}

/** Attach catalog facts to a served model id; only the presence of an entry is required, so unknown ids stay listed. */
function opencodeModels(ctx: Ctx, account: AccountCfg, deps?: SetupDeps, out: AvailableModels = { runner: "", source: "opencode", models: null, fetchedAt: ctx.now }): Promise<AvailableModels> {
  return opencodeModelIds(ctx, account.provider!).then(ids => {
    if (ids === null) {
      out.note = `opencode could not list models for ${account.provider}`;
      return out;
    }
    const provider = account.provider!;
    // An empty listing means sign-in dropped or the provider was renamed: unknown, never "no models".
    if (!ids.length) {
      out.note = `opencode lists no models for ${provider}; check opencode auth list --standalone`;
      return out;
    }
    const catalog = deps && deps.catalog !== undefined ? deps.catalog : readCachedCatalog(ctx);
    const entry = catalog?.providers[provider];
    out.models = ids.map(id => fact(entry?.models.find(m => m.id === id), { id: `${provider}/${id}` }));
    return out;
  });
}
/** Map a catalog model's facts onto an entry; missing facts stay absent so callers can apply defaults. */
function fact(entry: CatalogModel | undefined, base: AvailableModel): AvailableModel {
  if (!entry) return base;
  return { ...base, name: entry.name, context: entry.context ?? undefined, output: entry.outputLimit ?? undefined, tools: entry.toolCall, costIn: entry.costIn, costOut: entry.costOut, release: entry.release ?? undefined };
}

/**
 * List the models a runner can start, resolving the adapter from the runner's account.
 * `agents` also lists local Codex, Cursor and Antigravity runners from the agent's own list, for the pick list
 * (`executor.models.available`). The model checks leave it off: those lists leave out ids the agent still accepts
 * (Codex hides some), so they must not refuse or flag a declared model.
 */
export async function availableModels(ctx: Ctx, runnerId: string, o: { refresh?: boolean; deps?: SetupDeps; agents?: boolean } = {}): Promise<AvailableModels> {
  const path = cacheFile(ctx, runnerId);
  const agents = o.agents === true;
  if (!o.refresh) {
    const cached = readCache(ctx, path, agents);
    if (cached) return cached;
  }
  const strategy = loadStrategy(ctx);
  const runner = strategy.runners[runnerId];
  const base: AvailableModels = { runner: runnerId, source: "none", models: null, fetchedAt: ctx.now };
  if (!runner) return base;
  const account = strategy.accounts[runner.account];
  if (!account) return base;
  // Display name for the listing: the account's provider for OpenCode accounts, else the account name.
  base.provider = account.source === "opencode" && account.provider ? account.provider : runner.account;
  // Adapter pick: opencode source lists through the OpenCode CLI + catalog facts; an endpoint connection lists its
  // configured models; with `agents`, a local Codex, Cursor or Antigravity runner lists the agent's own models;
  // anything else (Claude Code, plain opencode, remote runners, undiscovered base_urls) has no adapter here.
  let result: AvailableModels;
  if (account.source === "opencode" && account.provider) {
    result = await opencodeModels(ctx, account, o.deps, { ...base, source: "opencode" });
  } else if (account.connection) {
    const prefix = `pacer-${runner.account}/`;
    if (!account.connection.models.length) {
      // Validation keeps connection.models non-empty; an empty list is unknown either way.
      result = { ...base, source: "connection", note: `${account.name} declares no models` };
    } else {
      result = { ...base, source: "connection", models: account.connection.models.map(m => ({ id: prefix + m.id, ...(m.name ? { name: m.name } : {}), context: m.context, output: m.output, tools: m.tools })) };
    }
  } else if (agents && !runner.host && runner.agent === "codex" && account.kind === "codex") {
    result = { ...base, source: "codex", ...codexModels(ctx, account) };
  } else if (agents && !runner.host && (runner.agent === "cursor" || runner.agent === "grok" || runner.agent === "agy") && account.kind === runner.agent) {
    result = { ...base, source: runner.agent, ...await cliModels(ctx, runner.agent) };
  } else {
    return base;
  }
  // Connection lists come from the strategy itself and Codex's list is a file, so both are read fresh every
  // call; only CLI listings are cached. A failed or empty listing is never cached: an unknown result must be
  // re-probed on the next call.
  if (result.models && CACHED.includes(result.source)) writeCache(ctx, path, result);
  return result;
}

/** null means the runner's available models are unknown, not "model is absent". */
export function isOffered(list: AvailableModels, modelId: string): boolean | null {
  if (list.models === null) return null;
  return list.models.some(m => m.id === modelId);
}

function sharedPrefixLen(a: string, b: string): number {
  let i = 0;
  while (i < a.length && i < b.length && a[i] === b[i]) i++;
  return i;
}
function levenshtein(a: string, b: string): number {
  const m = a.length, n = b.length;
  if (m === 0) return n;
  if (n === 0) return m;
  let prev = Array.from({ length: n + 1 }, (_, i) => i);
  for (let i = 1; i <= m; i++) {
    const next = [i];
    for (let j = 1; j <= n; j++) {
      next[j] = Math.min(prev[j] + 1, next[j - 1] + 1, prev[j - 1] + (a[i - 1] === b[j - 1] ? 0 : 1));
    }
    prev = next;
  }
  return prev[n];
}

/** Nearest offered ids to modelId: shared-prefix length first, then Levenshtein distance; the queried id itself is not offered. */
export function closestModels(list: AvailableModels, modelId: string, n = 3): string[] {
  if (list.models === null) return [];
  return list.models
    .filter(m => m.id !== modelId)
    .sort((x, y) => sharedPrefixLen(y.id, modelId) - sharedPrefixLen(x.id, modelId)
      || levenshtein(x.id, modelId) - levenshtein(y.id, modelId))
    .slice(0, n)
    .map(m => m.id);
}
