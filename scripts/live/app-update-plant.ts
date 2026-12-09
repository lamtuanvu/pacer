/**
 * S4: plant what a stuck old updater leaves behind in a sandbox PACER_HOME, with the real
 * store and admission code: a `recovery-failed` record, its held admission reservation and a
 * RecoveryFailed journal. `bun app-update-plant.ts plant|inspect <pacer home>`.
 */
import { existsSync, mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { homedir } from "node:os";
import { makeCtx } from "../../src/ctx";
import { insideSandbox, liveRoot } from "./core";
import { admissionReserved, beginWorkSync, currentReservation, finishWorkSync, reserveIdle } from "../../src/update/desktop/admission";
import { requestRestart } from "../../src/update/desktop/policy";
import { readUpdate, writeUpdate } from "../../src/update/desktop/store";
import type { Candidate } from "../../src/update/desktop/types";

const [action, given] = process.argv.slice(2);
if (!given || !["plant", "inspect"].includes(action!)) throw Error("usage: app-update-plant plant|inspect <pacer home>");
const home = insideSandbox(given, liveRoot, "the planted pacer home");
if (home === join(homedir(), ".pacer")) throw Error("Refusing a home outside a live sandbox");
const ctx = makeCtx({ pacerHome: home, home, env: { ...process.env, HOME: home, PACER_HOME: home } });
const id = "c0ffee".padEnd(64, "0");

if (action === "plant") {
  const candidate: Candidate = { version: "9.9.9", arch: "aarch64", sha256: "a".repeat(64), signature: "s", url: "https://example.invalid/a", protocolMajors: [3], rollbackCompatible: true, notes: "" };
  const value = readUpdate(ctx, id);
  const ready = writeUpdate(ctx, { ...value, phase: "ready", candidate, downloadedBytes: 10, totalBytes: 10, checkedAt: 1 }, value.revision);
  const waiting = requestRestart(ready, { installationId: id, requestId: "old-restart", expectRevision: ready.revision, version: "9.9.9", clientId: "native-desktop" }, "boot");
  const tx = waiting.transactionId!;
  const reserved = await reserveIdle(ctx, tx);
  if (!reserved.reserved) throw Error(`Could not reserve admission: ${JSON.stringify(reserved)}`);
  writeUpdate(ctx, { ...waiting, phase: "recovery-failed", error: { code: "recovery_failed", message: "Desktop recovery requires repair" } }, ready.revision);
  const journal = join(home, "desktop-updates", "native", id, tx);
  mkdirSync(journal, { recursive: true, mode: 0o700 });
  writeFileSync(join(journal, "journal.json"), JSON.stringify({ schema: 1, transactionId: tx, state: "RecoveryFailed" }), { mode: 0o600 });
}
let workStarts: string;
try { finishWorkSync(ctx, beginWorkSync(ctx, { kind: "launch", id: "probe", label: "probe" })); workStarts = "yes"; } catch (error) { workStarts = `no: ${(error as Error).message}`; }
console.log(JSON.stringify({
  record: existsSync(join(home, "desktop-updates", `${id}.json`)) ? readUpdate(ctx, id).phase : null,
  journalFolder: existsSync(join(home, "desktop-updates", "native", id)),
  reservation: currentReservation(ctx), reserved: admissionReserved(ctx), workStarts,
}, null, 2));
