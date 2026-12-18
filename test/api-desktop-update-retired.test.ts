import { expect, test } from "bun:test";
import { callOp } from "../src/api/ops";
import { helloBody } from "../src/api/protocol";
import { handleV3 } from "../src/api/http";
import { currentVersion } from "../src/update/version";
import { fakeCtx } from "./helpers";

// ADR 0034 and ADR 0036: the desktop app updates itself and adoption is retired. The operations
// stay registered for older clients until the next protocol major.
const request = { installationId: "desktop", requestId: "r1", expectRevision: 0 };

test("all eight desktop.update operations stay registered", () => {
  for (const name of ["status", "check", "download", "restart", "cancel", "adopt", "adoptCancel", "configure"]) expect(helloBody().ops).toContain(`desktop.update.${name}`);
});

test("status is idle, app-managed and offers no action, for any installation", async () => {
  for (const installationId of ["desktop", "c0ffee"]) {
    expect(await callOp(fakeCtx(), "desktop.update.status", { installationId })).toEqual({
      installationId, revision: 0, phase: "idle", transactionId: null, autoDownload: false, checkedAt: null, blockers: [],
      downloadedBytes: 0, totalBytes: null, current: currentVersion(), target: null, releaseNotes: null, ownership: "managed", actions: [],
      error: { code: "app_managed", message: "The desktop app manages its own updates",
        hint: "Open pacer and use Settings > Updates. An app from 0.22.x or earlier can't update itself: get the latest pacer app at https://github.com/lamtuanvu/pacer/releases/latest" },
    });
  }
  await expect(callOp(fakeCtx(), "desktop.update.status", { installationId: "../x" })).rejects.toMatchObject({ code: "invalid_input" });
});

test("initiating operations refuse with the Settings hint", async () => {
  const params: Record<string, object> = { check: request, download: request, cancel: request, restart: { ...request, version: "1.2.3" }, configure: { ...request, autoDownload: true } };
  for (const [name, p] of Object.entries(params)) {
    await expect(callOp(fakeCtx(), `desktop.update.${name}`, p)).rejects.toMatchObject({
      code: "not_allowed", message: "The desktop app manages its own updates", hint: "Open pacer and use Settings > Updates." });
  }
  // Param schemas are unchanged: invalid input is still rejected before the refusal.
  await expect(callOp(fakeCtx(), "desktop.update.restart", request)).rejects.toMatchObject({ code: "invalid_input" });
});

test("adopt and adoptCancel refuse: adoption is retired", async () => {
  for (const name of ["adopt", "adoptCancel"]) {
    await expect(callOp(fakeCtx(), `desktop.update.${name}`, request)).rejects.toMatchObject({
      code: "not_allowed", message: "Service adoption is retired", hint: "Open pacer and choose Use the app's service in Settings > Updates." });
    await expect(callOp(fakeCtx(), `desktop.update.${name}`, { ...request, extra: true })).rejects.toMatchObject({ code: "invalid_input" });
  }
});

test("the snapshot keeps desktopUpdates for older clients, always empty", async () => {
  const ctx = fakeCtx();
  const status = { generatedAt: ctx.now, strategy: "default", planner: "claude-code", mode: "normal", disabled: false, calendarPace: false, providers: [], executors: { ranked: [], excluded: [] } } as never;
  const response = await (await handleV3(new Request("http://localhost/v3/snapshot"), { getCtx: () => ctx, status: async () => status })).json();
  expect(response.snapshot.desktopUpdates).toEqual([]);
});
