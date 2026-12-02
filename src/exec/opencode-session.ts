import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { opencodeSessionsForTask } from "../session/takeover";
import { readTask, updateTask } from "../tasks/store";
import type { RunRef } from "../tasks/types";
import type { Ctx } from "../types";
import { execProcess } from "./process";

/** Ids listed before this attempt. A later list adopts only an id that was not here. */
export const OPENCODE_SESSIONS_BEFORE = "opencode-sessions-before.json";

const SESSION_ID = /^[A-Za-z0-9_-]{1,128}$/;
/** OpenCode's `-n` cap. A full page is not a complete observation of older ids. */
export const OPENCODE_LIST_LIMIT = 20;
const LIST_ARGV = ["opencode", "session", "list", "--standalone", "--format", "json", "-n", String(OPENCODE_LIST_LIMIT)];
/** Session-store coordinates. Credentials and tokens are not in this list and are never written. */
const STORE_ENV = ["HOME", "PATH", "TMPDIR", "XDG_DATA_HOME", "XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_CACHE_HOME", "XDG_DATA_DIRS"] as const;

export type OpencodeListObservation = { ok: true; ids: string[]; complete: boolean } | { ok: false };

function listedRows(value: unknown): unknown[] | null {
  if (Array.isArray(value)) return value;
  if (!value || typeof value !== "object") return null;
  const row = value as Record<string, unknown>;
  for (const key of ["sessions", "data", "items", "result"]) {
    if (Array.isArray(row[key])) return row[key];
  }
  return null;
}

/**
 * A parsed session list. Unparseable or unsupported output is unknown, not an empty
 * store: an empty list would let a later page adopt a session this attempt did not create.
 * A page that filled `-n` is incomplete, so an id missing from it is not proof of creation.
 */
export function observeOpencodeSessionList(text: string, taskId: string): OpencodeListObservation {
  let parsed: unknown;
  try { parsed = JSON.parse(text); } catch { return { ok: false }; }
  const rows = listedRows(parsed);
  if (!rows) return { ok: false };
  const ids = opencodeSessionsForTask(text, taskId).map(row => row.id).filter(id => SESSION_ID.test(id));
  return { ok: true, ids, complete: rows.length < OPENCODE_LIST_LIMIT };
}

function sessionStoreEnv(env: Record<string, string | undefined>): Record<string, string> {
  const out: Record<string, string> = {};
  for (const key of STORE_ENV) {
    const value = env[key];
    if (typeof value === "string" && value.length > 0 && value.length < 4096) out[key] = value;
  }
  return out;
}

/**
 * The session this attempt created. A title match that already existed is not
 * this attempt's id, even when it is the newest row.
 */
export function createdOpencodeSession(text: string, taskId: string, priorIds: ReadonlySet<string>): string | undefined {
  const created = opencodeSessionsForTask(text, taskId)
    .filter(row => SESSION_ID.test(row.id) && !priorIds.has(row.id));
  created.sort((a, b) => b.at - a.at || a.id.localeCompare(b.id));
  return created[0]?.id;
}

/** Record title matches before launch. `ok: false` means a later list must not guess. */
export async function snapshotOpencodeSessions(
  dir: string,
  taskId: string,
  workdir: string,
  env: Record<string, string | undefined>,
): Promise<void> {
  mkdirSync(dir, { recursive: true, mode: 0o700 });
  const list = await execProcess({ argv: LIST_ARGV, cwd: workdir, env, timeoutMs: 5000 });
  const observed = list.code === 0 ? observeOpencodeSessionList(list.stdout, taskId) : { ok: false as const };
  const store = sessionStoreEnv(env);
  writeFileSync(join(dir, OPENCODE_SESSIONS_BEFORE), JSON.stringify({
    ok: observed.ok,
    ids: observed.ok ? observed.ids : [],
    complete: observed.ok ? observed.complete : false,
    env: store,
    path: store.PATH ?? "",
  }), { mode: 0o600 });
}

/** Store the id this attempt added. No snapshot, or no new id, leaves the run without a session. */
export async function adoptCreatedOpencodeSession(ctx: Ctx, taskId: string, run: RunRef): Promise<void> {
  if (run.host || run.agentSession) return;
  let prior: { ok?: boolean; ids?: unknown; path?: unknown; complete?: boolean; env?: unknown };
  try {
    prior = JSON.parse(readFileSync(join(run.dir, OPENCODE_SESSIONS_BEFORE), "utf8")) as typeof prior;
  } catch {
    return;
  }
  if (!prior.ok || !Array.isArray(prior.ids) || prior.complete === false) return;
  // The same non-secret store the pre-list used. ctx.env can point at a different
  // XDG home than the launch, and must not choose a session from that other store.
  const stored = prior.env && typeof prior.env === "object" ? prior.env as Record<string, unknown> : {};
  const env: Record<string, string | undefined> = {};
  for (const key of STORE_ENV) {
    const value = stored[key];
    if (typeof value === "string" && value.length > 0) env[key] = value;
  }
  if (!env.PATH && typeof prior.path === "string" && prior.path) env.PATH = prior.path;
  if (!env.PATH && ctx.env.PATH) env.PATH = ctx.env.PATH;
  const list = await execProcess({ argv: LIST_ARGV, cwd: run.workdir, env, timeoutMs: 5000 });
  if (list.code !== 0) return;
  const after = observeOpencodeSessionList(list.stdout, taskId);
  if (!after.ok) return;
  const known = new Set(prior.ids.filter((id): id is string => typeof id === "string"));
  const id = createdOpencodeSession(list.stdout, taskId, known);
  if (!id) return;
  run.agentSession = { id, source: "lookup" };
  try {
    updateTask(ctx, taskId, current => {
      if (current.run?.dir === run.dir) current.run.agentSession = run.agentSession;
    });
  } catch { /* discovery must not fail the attempt */ }
}

export async function adoptCreatedOpencodeSessionForDir(ctx: Ctx, taskId: string, dir: string): Promise<void> {
  const task = readTask(ctx, taskId);
  const run = task?.run;
  if (!task || !run || run.dir !== dir) return;
  await adoptCreatedOpencodeSession(ctx, taskId, run);
}
