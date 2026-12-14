// Regenerates the TypeScript-written admission fixtures read by `tests/writer_api.rs` (S4.10).
// Run from the repository root, with a temporary HOME and PACER_HOME:
//   bun crates/admission/tests/fixtures/generate-ts-admission.ts crates/admission/tests/fixtures
// The homes are temporary directories; the copied databases hold no paths (no runDir), and the
// host's process identity (pid, boot session, birth) and the random ids are replaced by fixed
// fakes after the TypeScript write, so no tracked file carries machine-specific data. A lease
// from another boot is dead, as the writing service would be here.
import { beginWorkSync, claimWorkSync, reserveIdle } from "../../../../src/update/desktop/admission";
import { Database } from "bun:sqlite";
import { copyFileSync, mkdirSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const out = process.argv[2];
if (!out) throw new Error("usage: generate-ts-admission.ts <out-dir>");
mkdirSync(out, { recursive: true });
// eslint-disable-next-line @typescript-eslint/no-explicit-any
const ctx = (home: string) => ({ home, pacerHome: home, now: Date.now() / 1000, env: {}, run: join(home, "run") }) as any;

/** Replaces the host identity in the copied TypeScript row with fixed fakes. */
function anonymise(db: string) {
  const sqlite = new Database(db);
  const row = sqlite.query("SELECT state FROM admission WHERE id = 1").get() as { state: string };
  const state = JSON.parse(row.state);
  state.leases = state.leases.map((lease: { process: unknown }, i: number) => ({
    ...lease,
    id: `00000000-0000-4000-8000-00000000000${i + 1}`,
    owner: "00000000-0000-4000-8000-0000000000aa",
    process: { pid: 99999, bootId: "00000000-0000-4000-8000-000000000b00", birth: "1700000000:0" },
  }));
  sqlite.run("UPDATE admission SET state = ? WHERE id = 1", [JSON.stringify(state)]);
  sqlite.run("VACUUM");
  sqlite.close();
}

const leases = mkdtempSync(join(tmpdir(), "pacer-ts-admission-"));
const claimed = beginWorkSync(ctx(leases), { kind: "task", id: "t-20261211-000000-0001", label: "Write the changelog" });
claimWorkSync(ctx(leases), claimed);
beginWorkSync(ctx(leases), { kind: "session", id: "terminal-1", label: "Terminal" });
copyFileSync(join(leases, "desktop-updates", "admission.sqlite"), join(out, "ts-leases.sqlite"));
anonymise(join(out, "ts-leases.sqlite"));

const reserved = mkdtempSync(join(tmpdir(), "pacer-ts-admission-"));
const reservation = await reserveIdle(ctx(reserved), "ts-transaction-1");
if (!reservation.reserved) throw new Error(`not reserved: ${JSON.stringify(reservation)}`);
copyFileSync(join(reserved, "desktop-updates", "admission.sqlite"), join(out, "ts-reserved.sqlite"));
anonymise(join(out, "ts-reserved.sqlite"));

for (const home of [leases, reserved]) rmSync(home, { recursive: true, force: true });
