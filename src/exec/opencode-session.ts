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
const LIST_ARGV = ["opencode", "session", "list", "--standalone", "--format", "json", "-n", "20"];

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
  const ids = list.code === 0 ? opencodeSessionsForTask(list.stdout, taskId).map(row => row.id) : [];
  writeFileSync(join(dir, OPENCODE_SESSIONS_BEFORE), JSON.stringify({
    ok: list.code === 0,
    ids,
    path: env.PATH ?? "",
  }), { mode: 0o600 });
}

/** Store the id this attempt added. No snapshot, or no new id, leaves the run without a session. */
export async function adoptCreatedOpencodeSession(ctx: Ctx, taskId: string, run: RunRef): Promise<void> {
  if (run.host || run.agentSession) return;
  let prior: { ok?: boolean; ids?: unknown; path?: unknown };
  try {
    prior = JSON.parse(readFileSync(join(run.dir, OPENCODE_SESSIONS_BEFORE), "utf8")) as typeof prior;
  } catch {
    return;
  }
  if (!prior.ok || !Array.isArray(prior.ids)) return;
  const env = { ...ctx.env, ...(typeof prior.path === "string" && prior.path ? { PATH: prior.path } : {}) };
  const list = await execProcess({ argv: LIST_ARGV, cwd: run.workdir, env, timeoutMs: 5000 });
  if (list.code !== 0) return;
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
