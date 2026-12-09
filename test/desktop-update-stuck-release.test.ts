import { afterEach, expect, test } from "bun:test";
import { mkdirSync, rmSync, utimesSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { callOp } from "../src/api/ops";
import { admissionReserved, beginWorkSync, currentReservation, finishWorkSync, reserveIdle } from "../src/update/desktop/admission";
import { discoverServiceLaunch } from "../src/update/desktop/native-record";
import { requestRestart } from "../src/update/desktop/policy";
import { createDesktopUpdateRuntime, ORPHAN_RESERVATION_MS, STUCK_JOURNAL_MS } from "../src/update/desktop/service";
import { desktopTransactionOpen, readUpdate, writeUpdate } from "../src/update/desktop/store";
import type { Candidate, UpdatePhase } from "../src/update/desktop/types";
import { fakeCtx } from "./helpers";

/*
 * The old updater could leave its admission reservation held forever (ADR 0034). These run the
 * real admission database in a temporary PACER_HOME with no desktop connected, which is the
 * state a stuck installation is found in.
 */
const candidate: Candidate = { version: "1.1.0", arch: "aarch64", sha256: "a".repeat(64), signature: "s", url: "https://example.invalid/a", protocolMajors: [3], rollbackCompatible: true, notes: "" };
const blocker = { kind: "launch" as const, id: "delegate", label: "Delegating task" };
const cleanups: (() => void)[] = [];
afterEach(() => { for (const fn of cleanups.splice(0)) fn(); });

function setup() {
  const ctx = fakeCtx(); mkdirSync(ctx.pacerHome, { mode: 0o700 });
  let nowMs = 1_000_000;
  const runtime = () => {
    const value = createDesktopUpdateRuntime(() => ctx, { clock: { nowS: () => nowMs / 1000, monotonicMs: () => nowMs, bootId: () => "boot" },
      schedule: () => () => {}, publish: async () => {} });
    cleanups.push(value.stop);
    return value;
  };
  const journal = (tx: string) => join(ctx.pacerHome, "desktop-updates", "native", "desktop", tx);
  /** A transaction the old updater left: record in `phase`, reservation held, journal folder unless told otherwise. */
  const seed = async (phase: UpdatePhase, options: { journal?: boolean; error?: { code: string; message: string } } = {}) => {
    const value = readUpdate(ctx, "desktop");
    const ready = writeUpdate(ctx, { ...value, phase: "ready", candidate, downloadedBytes: 10, totalBytes: 10, checkedAt: 1 }, value.revision);
    const waiting = requestRestart(ready, { installationId: "desktop", requestId: "old-restart", expectRevision: ready.revision, version: "1.1.0", clientId: "native-desktop" }, "boot");
    const tx = waiting.transactionId!;
    expect(await reserveIdle(ctx, tx)).toEqual({ reserved: true, blockers: [] });
    writeUpdate(ctx, { ...waiting, phase, ...(options.error ? { error: options.error } : {}) }, ready.revision);
    if (options.journal !== false) {
      mkdirSync(journal(tx), { recursive: true, mode: 0o700 });
      writeFileSync(join(journal(tx), "journal.json"), "{}", { mode: 0o600 });
    }
    return tx;
  };
  return { ctx, runtime, journal, seed, advance: (ms: number) => { nowMs += ms; } };
}
const workStarts = (ctx: ReturnType<typeof fakeCtx>) => { const lease = beginWorkSync(ctx, blocker); finishWorkSync(ctx, lease); };

test("a recovery-failed transaction's reservation blocked starting work; the service releases it at start", async () => {
  const f = setup();
  await f.seed("recovery-failed", { error: { code: "recovery_failed", message: "Desktop recovery requires repair" } });
  // Before this change the reservation refused every task start, delegate, retry and review.
  expect(() => beginWorkSync(f.ctx, blocker)).toThrow("Desktop update maintenance is reserved");
  expect(desktopTransactionOpen(f.ctx)).toBe(true); expect(admissionReserved(f.ctx)).toBe(true);
  await f.runtime().start();
  expect(currentReservation(f.ctx)).toBeNull();
  expect(readUpdate(f.ctx, "desktop")).toMatchObject({ phase: "idle", transactionId: null, candidate: null, error: null, requestId: null });
  workStarts(f.ctx);
  // Both `service.handover` gates are open again.
  expect(desktopTransactionOpen(f.ctx)).toBe(false); expect(admissionReserved(f.ctx)).toBe(false);
});

test("service.handover no longer defers after a stuck transaction is released", async () => {
  const f = setup();
  await f.seed("installing", { journal: false });
  expect(await callOp(f.ctx, "service.handover", { wait_s: 0 })).toMatchObject({ deferred: true });
  await f.runtime().start();
  expect(await callOp(f.ctx, "service.handover", { wait_s: 0 })).not.toHaveProperty("deferred");
});

test("a pending phase whose helper journal was deleted is released at start", async () => {
  for (const phase of ["reserved", "installing", "verifying", "rolling-back"] as const) {
    const f = setup(); await f.seed(phase, { journal: false });
    await f.runtime().start();
    expect(currentReservation(f.ctx)).toBeNull();
    expect(readUpdate(f.ctx, "desktop").phase).toBe("idle");
    workStarts(f.ctx);
  }
});

test("a reservation whose record the app deleted is released at start", async () => {
  const f = setup(); const tx = await f.seed("installing");
  rmSync(join(f.ctx.pacerHome, "desktop-updates", "desktop.json"));
  rmSync(join(f.ctx.pacerHome, "desktop-updates", "native"), { recursive: true });
  expect(currentReservation(f.ctx)).toBe(tx);
  await f.runtime().start();
  expect(currentReservation(f.ctx)).toBeNull();
  expect(readUpdate(f.ctx, "desktop").phase).toBe("idle");
  workStarts(f.ctx);
});

test("a reservation orphaned while the service runs is released after a grace period", async () => {
  const f = setup(); const runtime = f.runtime(); await runtime.start();
  const tx = await f.seed("installing");
  rmSync(join(f.ctx.pacerHome, "desktop-updates", "desktop.json"));
  rmSync(join(f.ctx.pacerHome, "desktop-updates", "native"), { recursive: true });
  await runtime.tick();
  expect(currentReservation(f.ctx)).toBe(tx);
  f.advance(ORPHAN_RESERVATION_MS - 1); await runtime.tick();
  expect(currentReservation(f.ctx)).toBe(tx);
  f.advance(1); await runtime.tick();
  expect(currentReservation(f.ctx)).toBeNull();
  workStarts(f.ctx);
});

test("an in-flight inbound transaction is kept while its journal moves, and released once it stalls", async () => {
  const f = setup(); const tx = await f.seed("installing"); const runtime = f.runtime();
  // No desktop is connected yet, so nothing can recover it here; the helper may still be working.
  await runtime.start();
  expect(currentReservation(f.ctx)).toBe(tx);
  expect(readUpdate(f.ctx, "desktop")).toMatchObject({ phase: "installing", transactionId: tx });
  f.advance(STUCK_JOURNAL_MS - 1); await runtime.tick();
  expect(currentReservation(f.ctx)).toBe(tx);
  // The helper writes its journal: the stall clock starts again.
  const later = new Date(Date.now() + 60_000);
  utimesSync(join(f.journal(tx), "journal.json"), later, later);
  f.advance(2); await runtime.tick();
  f.advance(STUCK_JOURNAL_MS - 1); await runtime.tick();
  expect(currentReservation(f.ctx)).toBe(tx);
  expect(() => beginWorkSync(f.ctx, blocker)).toThrow("maintenance");
  f.advance(1); await runtime.tick();
  expect(currentReservation(f.ctx)).toBeNull();
  expect(readUpdate(f.ctx, "desktop")).toMatchObject({ phase: "idle", transactionId: null });
  workStarts(f.ctx);
});

test("a handoff-uncertain transaction with a live journal is not released early", async () => {
  const f = setup();
  const tx = await f.seed("recovery-failed", { error: { code: "handoff_uncertain", message: "Desktop update requires transaction recovery" } });
  const runtime = f.runtime(); await runtime.start();
  f.advance(60_000); await runtime.tick();
  expect(currentReservation(f.ctx)).toBe(tx);
  expect(readUpdate(f.ctx, "desktop").phase).toBe("recovery-failed");
});

test("a reservation held by a pending adoption is never treated as orphaned", async () => {
  const f = setup();
  const { beginAdoption, transitionAdoption } = await import("../src/update/desktop/adoption-store");
  const installation = { id: "desktop", appPath: "/tmp/private.app", bundleId: "dev.pacer.desktop", ownerUid: process.getuid?.() ?? 0, arch: "aarch64" as const, pacerHome: f.ctx.pacerHome, port: 7433, serviceLabel: "com.pacer.serve", ownership: "attached" as const, version: "1.0.0" };
  const process_ = { pid: 1, bootId: "boot", birth: "b" };
  let adoption = beginAdoption(f.ctx, { installationId: "desktop", requestId: "adopt", expectRevision: 0 }, { target: installation, nativeSessionId: "s", desktopClientId: "c", bootId: "boot", desktop: process_, service: process_, serviceVersion: "1.0.0", oldServiceExecutable: "/opt/pacer", newServiceExecutable: "/tmp/private.app/Contents/Resources/pacer" });
  expect(await reserveIdle(f.ctx, adoption.transactionId)).toMatchObject({ reserved: true });
  adoption = transitionAdoption(f.ctx, "desktop", adoption.revision, "reserved");
  const runtime = f.runtime(); await runtime.start();
  f.advance(ORPHAN_RESERVATION_MS * 10); await runtime.tick(); await runtime.tick();
  expect(currentReservation(f.ctx)).toBe(adoption.transactionId);
});

test("service start does not fail on a pending record whose helper journal is gone", async () => {
  const f = setup(); await f.seed("installing", { journal: false });
  expect(discoverServiceLaunch(f.ctx, "/tmp/pacer", "1.1.0", { pid: 2, bootId: "boot", birth: "b" })).toBeNull();
});
