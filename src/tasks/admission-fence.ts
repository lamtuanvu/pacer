import { z } from "zod";
import { CoreError } from "../core/errors";
import type { Database } from "bun:sqlite";

// Read side of the reconciliation fence an older service could create in admission.sqlite. A held
// fence refuses new work like a reservation. Nothing creates or reserves the fence any more.
const rowSchema = z.object({ epoch: z.number().int().nonnegative().safe(), transaction_id: z.string().min(1).nullable(), pid: z.number().int().positive().nullable(), boot_id: z.string().min(1).nullable(), birth: z.string().min(1).nullable() }).refine(row => row.transaction_id === null ? row.pid === null && row.boot_id === null && row.birth === null : row.pid !== null && row.boot_id !== null && row.birth !== null);
export type FenceSnapshot = { epoch: number; transaction: string | null; owner: { pid: number; bootId: string; birth: string } | null };
function conflict(): never { throw new CoreError("conflict", "Reconciliation fence conflict or unavailable identity"); }
/** Null when the database never had a fence; an unversioned or invalid fence is a conflict. */
export function optionalFence(db: Database): FenceSnapshot | null {
  const version = db.query<{ user_version: number }, []>("PRAGMA user_version").get()?.user_version;
  const table = db.query("SELECT name FROM sqlite_master WHERE type='table' AND name='reconciliation_fence'").get();
  if (version === 0) {
    if (table) return conflict();
    return null;
  } else if (version !== 1 || !table) return conflict();
  const parsed = rowSchema.safeParse(db.query("SELECT epoch, transaction_id, pid, boot_id, birth FROM reconciliation_fence WHERE id = 1").get());
  if (!parsed.success) return conflict();
  const r = parsed.data;
  return { epoch: r.epoch, transaction: r.transaction_id, owner: r.pid !== null && r.boot_id !== null && r.birth !== null ? { pid: r.pid, bootId: r.boot_id, birth: r.birth } : null };
}
