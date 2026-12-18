/**
 * S4: plant what a stuck old updater leaves behind in a sandbox PACER_HOME: a `recovery-failed`
 * update record (the 0.23.x file shape), its held admission reservation (the real admission code)
 * and a RecoveryFailed journal. The service releases the reservation when it starts. `bun app-update-plant.ts plant|inspect <pacer home>`.
 */
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { homedir } from "node:os";
import { makeCtx } from "../../src/ctx";
import { insideSandbox, liveRoot } from "./core";
import { admissionReserved, beginWorkSync, currentReservation, finishWorkSync, reserveIdle } from "../../src/tasks/admission";

const [action, given] = process.argv.slice(2);
if (!given || !["plant", "inspect"].includes(action!)) throw Error("usage: app-update-plant plant|inspect <pacer home>");
const home = insideSandbox(given, liveRoot, "the planted pacer home");
if (home === join(homedir(), ".pacer")) throw Error("Refusing a home outside a live sandbox");
const ctx = makeCtx({ pacerHome: home, home, env: { ...process.env, HOME: home, PACER_HOME: home } });
const id = "c0ffee".padEnd(64, "0"), recordPath = join(home, "desktop-updates", `${id}.json`);

if (action === "plant") {
  const tx = "old-restart-tx";
  const reserved = await reserveIdle(ctx, tx);
  if (!reserved.reserved) throw Error(`Could not reserve admission: ${JSON.stringify(reserved)}`);
  const candidate = { version: "9.9.9", arch: "aarch64", sha256: "a".repeat(64), signature: "s", url: "https://example.invalid/a", protocolMajors: [3], rollbackCompatible: true, notes: "" };
  writeFileSync(recordPath, JSON.stringify({ schema: 1, installationId: id, revision: 3, phase: "recovery-failed", candidate, transactionId: tx,
    requestId: "old-restart", requestedBy: "native-desktop", requesterBootId: "boot", autoDownload: false, checkedAt: 1, blockers: [],
    downloadedBytes: 10, totalBytes: 10, failedVersion: null, error: { code: "recovery_failed", message: "Desktop recovery requires repair" }, requestHistory: [] }), { mode: 0o600 });
  const journal = join(home, "desktop-updates", "native", id, tx);
  mkdirSync(journal, { recursive: true, mode: 0o700 });
  writeFileSync(join(journal, "journal.json"), JSON.stringify({ schema: 1, transactionId: tx, state: "RecoveryFailed" }), { mode: 0o600 });
}
let workStarts: string;
try { finishWorkSync(ctx, beginWorkSync(ctx, { kind: "launch", id: "probe", label: "probe" })); workStarts = "yes"; } catch (error) { workStarts = `no: ${(error as Error).message}`; }
console.log(JSON.stringify({
  record: existsSync(recordPath) ? JSON.parse(readFileSync(recordPath, "utf8")).phase : null,
  journalFolder: existsSync(join(home, "desktop-updates", "native", id)),
  reservation: currentReservation(ctx), reserved: admissionReserved(ctx), workStarts,
}, null, 2));
