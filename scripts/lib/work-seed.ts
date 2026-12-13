/**
 * Work-tree and token-usage seeding on the same `state/tasks.db` that `./task-seed.ts` writes, without the
 * TypeScript service. The schema is read from `crates/lifecycle/src/work.sql`, the file the Rust service
 * itself executes, so there is one definition. Only the writes that `registerWork` and `recordAttemptUsage`
 * of the former TypeScript dispatcher made are reproduced; its policy checks are not (a fixture is trusted).
 */
import type { Database } from "bun:sqlite";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { workOptionsSchema } from "@pacer/protocol-schema/client/params/dispatch-work";
import { openSeedDb, readTask, type SeedCtx, type SeedTask } from "./task-seed";

const WORK_SQL = join(import.meta.dir, "../../crates/lifecycle/src/work.sql");

/** The measured-token record stored on an attempt and in `attempt_usage`. */
export interface SeedAttemptTokens {
  coverage: "measured" | "partial" | "unknown"; input: number | null; cacheRead: number | null; cacheWrite: number | null;
  output: number | null; reasoning: number | null; total: number | null; turns: number | null; source: string;
  selfReported: boolean; extractor: string; capturedAt: number; note?: string;
}

/** Open the task database with the dispatch schema applied. The caller closes the handle. */
export function openWorkSeedDb(ctx: SeedCtx): Database {
  const db = openSeedDb(ctx);
  try { db.transaction(() => db.exec(readFileSync(WORK_SQL, "utf8"))).immediate(); }
  catch (error) { db.close(); throw error; }
  return db;
}

type Options = ReturnType<typeof workOptionsSchema.parse>;
interface NodeRow { task_id: string; root_id: string; depth: number; options: string }

/** Register a task as a work node: a root (strict, no parent) or a child of `parentId`, with inherited limits. */
export function registerWork(ctx: SeedCtx, id: string, input: Record<string, unknown> = {}, parentId?: string): void {
  const db = openWorkSeedDb(ctx);
  try {
    db.transaction(() => {
      if (db.query("SELECT 1 FROM work_nodes WHERE task_id=?").get(id)) return;
      // Same connection: a second one (readTask) would wait on this transaction's write lock and fail with SQLITE_BUSY.
      if (!db.query("SELECT 1 FROM tasks WHERE id=?").get(id)) throw new Error("Unknown work task");
      const options: Options = workOptionsSchema.parse(input);
      let rootId = id, depth = 0;
      if (parentId) {
        const parent = db.query<NodeRow, [string]>("SELECT * FROM work_nodes WHERE task_id=?").get(parentId);
        if (!parent) throw new Error("Parent has no work policy");
        const p = JSON.parse(parent.options) as Options;
        const inherited = p.requirements;
        const minTier = options.requirements.minTier ?? inherited.minTier;
        options.requirements = { ...options.requirements, ...inherited, minTier, context: Math.max(inherited.context ?? 0, options.requirements.context ?? 0) || undefined };
        options.allowDelegation = p.allowDelegation && ((input.allowDelegation as boolean | undefined) ?? p.allowDelegation);
        options.maxDepth = Math.min(p.maxDepth, (input.maxDepth as number | undefined) ?? p.maxDepth);
        options.maxDescendants = Math.min(p.maxDescendants, (input.maxDescendants as number | undefined) ?? p.maxDescendants);
        options.maxConcurrent = Math.min(p.maxConcurrent, (input.maxConcurrent as number | undefined) ?? p.maxConcurrent);
        options.maxAttempts = Math.min(p.maxAttempts, (input.maxAttempts as number | undefined) ?? p.maxAttempts);
        options.expiresAt = Math.min(options.expiresAt ?? Infinity, p.expiresAt ?? Infinity);
        if (!Number.isFinite(options.expiresAt)) delete options.expiresAt;
        rootId = parent.root_id; depth = parent.depth + 1;
      }
      db.query("INSERT INTO work_nodes(task_id,parent_id,root_id,depth,options,dependencies) VALUES(?,?,?,?,?,?)")
        .run(id, parentId ?? null, rootId, depth, JSON.stringify(options), "[]");
      db.query("INSERT INTO work_events(root_id,task_id,at,kind,data) VALUES(?,?,?,?,?)")
        .run(rootId, id, ctx.now, "work.created", JSON.stringify({ parentId: parentId ?? null, depth }));
    }).immediate();
  } finally { db.close(); }
}

const outcomeOf = (task: SeedTask): string => task.review ? ((task.review as { accepted?: boolean }).accepted ? "accepted" : "rejected") : task.state;

/** Upsert the `attempt_usage` row for attempt `index` (1-based) of `task`; the task record must hold that attempt. */
export function recordAttemptUsage(ctx: SeedCtx, task: SeedTask, index: number, tokens: SeedAttemptTokens, account?: string | null): void {
  const attempt = task.attempts[index - 1] as Record<string, any> | undefined; // eslint-disable-line @typescript-eslint/no-explicit-any
  if (!attempt) return;
  const db = openWorkSeedDb(ctx);
  try {
    const root = db.query<{ root_id: string }, [string]>("SELECT root_id FROM work_nodes WHERE task_id=?").get(task.id)?.root_id ?? task.id;
    db.transaction(() => db.query(`INSERT INTO attempt_usage(task_id,attempt,root_id,executor,account,model,extractor,ended_at,kind,repo_key,outcome,ladder_rule,
        coverage,input,cache_read,cache_write,output,reasoning,total,turns,source,self_reported,captured_at,note)
      VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)
      ON CONFLICT(task_id,attempt) DO UPDATE SET root_id=excluded.root_id,executor=excluded.executor,account=COALESCE(excluded.account,attempt_usage.account),
        model=excluded.model,ended_at=excluded.ended_at,kind=excluded.kind,repo_key=excluded.repo_key,outcome=excluded.outcome,ladder_rule=excluded.ladder_rule,
        extractor=excluded.extractor,coverage=excluded.coverage,input=excluded.input,cache_read=excluded.cache_read,cache_write=excluded.cache_write,
        output=excluded.output,reasoning=excluded.reasoning,total=excluded.total,turns=excluded.turns,source=excluded.source,
        self_reported=excluded.self_reported,captured_at=excluded.captured_at,note=excluded.note
      WHERE CASE attempt_usage.coverage WHEN 'measured' THEN 2 WHEN 'partial' THEN 1 ELSE 0 END <= CASE excluded.coverage WHEN 'measured' THEN 2 WHEN 'partial' THEN 1 ELSE 0 END`)
      .run(task.id, index, root, attempt.executor, account ?? attempt.usageAtStart?.account ?? null, attempt.actualModel ?? attempt.model ?? null, tokens.extractor,
        attempt.endedAt, attempt.routing?.kind ?? task.kind ?? null, (task.repo as { key?: string } | undefined)?.key ?? null, outcomeOf(task), attempt.routing?.rule ?? null,
        tokens.coverage, tokens.input, tokens.cacheRead, tokens.cacheWrite, tokens.output, tokens.reasoning, tokens.total, tokens.turns,
        tokens.source, tokens.selfReported ? 1 : 0, tokens.capturedAt, tokens.note ?? null)).immediate();
  } finally { db.close(); }
}
