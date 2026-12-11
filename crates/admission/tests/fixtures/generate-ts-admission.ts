// Regenerates the TypeScript-written admission fixtures read by `tests/writer_api.rs` (S4.10).
// Run from the repository root, with a temporary HOME and PACER_HOME:
//   bun crates/admission/tests/fixtures/generate-ts-admission.ts crates/admission/tests/fixtures
// The homes are temporary directories; the copied databases hold no paths (no runDir).
import { beginWorkSync, claimWorkSync, reserveIdle } from "../../../../src/update/desktop/admission";
import { copyFileSync, mkdirSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const out = process.argv[2];
if (!out) throw new Error("usage: generate-ts-admission.ts <out-dir>");
mkdirSync(out, { recursive: true });
// eslint-disable-next-line @typescript-eslint/no-explicit-any
const ctx = (home: string) => ({ home, pacerHome: home, now: Date.now() / 1000, env: {}, run: join(home, "run") }) as any;

const leases = mkdtempSync(join(tmpdir(), "pacer-ts-admission-"));
const claimed = beginWorkSync(ctx(leases), { kind: "task", id: "t-20261211-000000-0001", label: "Write the changelog" });
claimWorkSync(ctx(leases), claimed);
beginWorkSync(ctx(leases), { kind: "session", id: "terminal-1", label: "Terminal" });
copyFileSync(join(leases, "desktop-updates", "admission.sqlite"), join(out, "ts-leases.sqlite"));

const reserved = mkdtempSync(join(tmpdir(), "pacer-ts-admission-"));
const reservation = await reserveIdle(ctx(reserved), "ts-transaction-1");
if (!reservation.reserved) throw new Error(`not reserved: ${JSON.stringify(reservation)}`);
copyFileSync(join(reserved, "desktop-updates", "admission.sqlite"), join(out, "ts-reserved.sqlite"));

for (const home of [leases, reserved]) rmSync(home, { recursive: true, force: true });
