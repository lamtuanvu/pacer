import { fileURLToPath } from "node:url";
import { SQLiteError } from "bun:sqlite";
import { backfillFirstSettled } from "../insights/summary";
import { backfillAttemptUsage } from "../tokens/store";
import { pruneTaskChanges } from "./changes";
import { retentionScheduler } from "./retention";
import type { Ctx } from "../types";
import { CORE_SECRET_ENV } from "../core-secrets";

/** Only retry lock contention; malformed data and filesystem errors stay visible. */
export async function backfillTaskHistory(ctx: Ctx): Promise<void> {
  for (let attempt = 0; ; attempt++) {
    try {
      backfillFirstSettled(ctx);
      await backfillAttemptUsage(ctx);
      return;
    } catch (error) {
      if (!(error instanceof SQLiteError) || !error.code?.startsWith("SQLITE_BUSY") || attempt === 3) throw error;
      await Bun.sleep(100 * 2 ** attempt);
    }
  }
}

/** Retention also opens/mutates SQLite; keep its daily sweep in this worker. */
export async function maintainTaskHistory(ctx: Ctx): Promise<void> {
  let historyFailure: unknown;
  try { await backfillTaskHistory(ctx); }
  catch (error) { historyFailure = error; }
  // Pruning stays independent of retention, so a failing retention sweep cannot let the log grow.
  try { pruneTaskChanges(ctx); }
  catch (error) { console.error(`pacer: task change log prune failed: ${String(error)}`); }
  try {
    await retentionScheduler().tick(ctx);
  }
  catch (error) {
    if (historyFailure) {
      const message = (value: unknown) => value instanceof Error ? value.message : String(value);
      throw new AggregateError([historyFailure, error], `Historical indexing failed: ${message(historyFailure)}; retention failed: ${message(error)}`);
    }
    throw error;
  }
  if (historyFailure) throw historyFailure;
}
