/**
 * Read-only readers of the desktop coordination database (`desktop-updates/admission.sqlite`) for live scripts:
 * the adoption record of an installation and whether a transaction holds the admission reservation.
 * Trimmed from the service's adoption store and admission modules (no src/ import). Both open the file read-only
 * and never create or change it. The adoption reader checks only the fields a script consumes; the full
 * record schema belongs to its writer.
 */
import { Database } from "bun:sqlite";
import { closeSync, constants, fstatSync, lstatSync, openSync, realpathSync } from "node:fs";
import { join } from "node:path";
import { z } from "zod";
import type { ScriptCtx } from "./script-ctx";

type Ctx = Pick<ScriptCtx, "pacerHome">;
const id = z.string().regex(/^[A-Za-z0-9][A-Za-z0-9_-]{0,127}$/);
const adoptionSchema = z.object({
  schema: z.literal(1),
  installationId: id,
  revision: z.number().int().nonnegative(),
  transactionId: id,
  phase: z.enum(["waiting", "reserved", "installing", "verifying", "committed", "restored", "recovery-failed", "cancelled"]),
  resultingInstallationId: id.nullable(),
}).passthrough();
export type AdoptionRecord = z.infer<typeof adoptionSchema>;
const admissionSchema = z.object({ schema: z.literal(1), reservation: z.string().nullable() }).passthrough();
const conflict = () => new Error("Desktop service adoption changed");

/** Opens the coordination database read-only (SQLITE_OPEN_READONLY | SQLITE_OPEN_NOFOLLOW) after checking it is private; null when absent. */
function withSnapshot<T>(ctx: Ctx, action: (db: Database) => T): T | null {
  let dir: string, path: string, directoryFd: number | undefined, fileFd: number | undefined;
  try {
    dir = join(realpathSync(ctx.pacerHome), "desktop-updates");
    path = join(dir, "admission.sqlite");
    if (realpathSync(dir) !== dir) throw conflict();
    directoryFd = openSync(dir, constants.O_RDONLY | constants.O_NOFOLLOW);
    fileFd = openSync(path, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
    const directory = fstatSync(directoryFd), file = fstatSync(fileFd);
    if (!directory.isDirectory() || directory.uid !== process.getuid?.() || directory.mode & 0o077 ||
        !file.isFile() || file.nlink !== 1 || file.uid !== process.getuid?.() || file.mode & 0o077) throw conflict();
    for (const suffix of ["-journal", "-wal", "-shm"]) {
      try {
        const value = lstatSync(path + suffix);
        if (value.isSymbolicLink() || !value.isFile() || value.nlink !== 1 || value.uid !== file.uid || value.mode & 0o077) throw conflict();
      } catch (error) { if ((error as NodeJS.ErrnoException).code !== "ENOENT") throw error; }
    }
    const db = new Database(path, 0x01000001);
    try {
      db.exec("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON; PRAGMA busy_timeout=5000; BEGIN");
      const value = action(db);
      db.exec("COMMIT");
      return value;
    } finally { db.close(); }
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === "ENOENT" && fileFd === undefined) return null;
    throw error;
  } finally {
    if (fileFd !== undefined) closeSync(fileFd);
    if (directoryFd !== undefined) closeSync(directoryFd);
  }
}

/** The adoption record of one installation, or null. */
export function readAdoption(ctx: Ctx, installationId: string): AdoptionRecord | null {
  if (!id.safeParse(installationId).success) throw new Error("Invalid desktop update identifier");
  const rows = withSnapshot(ctx, db => {
    if (!db.query("SELECT name FROM sqlite_master WHERE type='table' AND name='desktop_adoptions'").get()) return [];
    const found = db.query<{ body: string }, []>("SELECT body FROM desktop_adoptions LIMIT 1025").all();
    if (found.length > 1024) throw conflict();
    return found.map(row => {
      if (row.body.length > 1048576) throw conflict();
      return adoptionSchema.parse(JSON.parse(row.body));
    });
  }) ?? [];
  return rows.find(row => row.installationId === installationId) ?? null;
}

/** Read-only check that a transaction holds the admission reservation. Never acquires a lease or reservation. */
export function hasReservation(ctx: Ctx, transactionId: string): boolean {
  if (!id.safeParse(transactionId).success) throw new Error("Invalid desktop update identifier");
  return withSnapshot(ctx, db => {
    if (!db.query("SELECT name FROM sqlite_master WHERE type='table' AND name='admission'").get()) return false;
    const row = db.query<{ state: string }, []>("SELECT state FROM admission WHERE id = 1").get();
    if (!row) return false;
    try { return admissionSchema.parse(JSON.parse(row.state)).reservation === transactionId; }
    catch { throw new Error("Desktop admission authority could not be verified"); }
  }) ?? false;
}
