import { expect, test } from "bun:test";
import { existsSync, mkdirSync } from "node:fs";
import { join } from "node:path";
import { admissionReserved, beginWorkSync, currentReservation, finishWorkSync, releaseStaleReservation, reserveIdle } from "../src/tasks/admission";
import { fakeCtx } from "./helpers";

// ADR 0034: no desktop updater reserves maintenance any more, so the service releases a
// reservation an older updater left behind when it starts. Real admission database, temporary home.
const blocker = { kind: "launch" as const, id: "delegate", label: "Delegating task" };

test("without admission state there is nothing to release, and none is created", () => {
  const ctx = fakeCtx();
  expect(releaseStaleReservation(ctx)).toBeNull();
  expect(existsSync(join(ctx.pacerHome, "desktop-updates"))).toBe(false);
});

test("a held reservation refuses work until it is released", async () => {
  const ctx = fakeCtx(); mkdirSync(ctx.pacerHome, { mode: 0o700 });
  expect((await reserveIdle(ctx, "old-tx")).reserved).toBe(true);
  expect(() => beginWorkSync(ctx, blocker)).toThrow("Desktop update maintenance is reserved");
  expect(releaseStaleReservation(ctx)).toBe("old-tx");
  expect(currentReservation(ctx)).toBeNull();
  expect(admissionReserved(ctx)).toBe(false);
  finishWorkSync(ctx, beginWorkSync(ctx, blocker));
  expect(releaseStaleReservation(ctx)).toBeNull();
});

test("service start releases a reservation left by an older updater", async () => {
  const ctx = fakeCtx(); mkdirSync(ctx.pacerHome, { mode: 0o700 });
  expect((await reserveIdle(ctx, "old-restart")).reserved).toBe(true);
  const { startServer } = await import("../src/serve/http");
  const server = startServer(() => ctx, { port: 0, pumpMs: 0, listener: false });
  try {
    expect(currentReservation(ctx)).toBeNull();
    finishWorkSync(ctx, beginWorkSync(ctx, blocker));
  } finally { await server.stop(); }
});
