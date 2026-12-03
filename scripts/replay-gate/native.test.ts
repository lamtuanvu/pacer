import { expect, test } from "bun:test";
import { runGate, spawnDriver, type Check } from "./gate";

/**
 * The native engine against the committed oracle on the fixed corpus (no fuzz, no browser). `PACER_SCREEN_DRIVER` is the
 * `replay_candidate` example of `pacer-screen`; CI builds it. The decision report adds 2,000 fuzz streams and Chromium.
 */
const driver = process.env.PACER_SCREEN_DRIVER;
const checks: Check[] = ["H1", "H2", "H4", "H5", "H6", "H7", "H8", "H9", "H11"];

test.skipIf(!driver)("pacer-screen passes every state check of the replay gate on the fixed corpus", async () => {
  const report = await runGate({ driver: spawnDriver([driver!]), browserDir: null });
  for (const check of checks) expect({ check, ...report.hard[check] }).toEqual({ check, pass: true, failures: [] });
  expect(report.engine.name).toBe("pacer-screen");
}, 300_000);
