// The live harness keeps every path it writes or deletes inside its sandbox and away from the real install.
import { expect, test } from "bun:test";
import { homedir } from "node:os";
import { join } from "node:path";
import { insideSandbox, liveRootFrom } from "../scripts/live/core";
import { buildOtaFixtures, fixtureBuildEnvironment } from "../scripts/live/ota-build";

const policy = {} as Parameters<typeof fixtureBuildEnvironment>[2];

test("PACER_LIVE_ROOT must be a normalized .work/live path outside the real install", () => {
  expect(liveRootFrom(undefined, "/r")).toBe("/r/.work/live");
  expect(liveRootFrom("/private/tmp/pl/.work/live", "/r")).toBe("/private/tmp/pl/.work/live");
  expect(() => liveRootFrom("/private/tmp/x/../pl/.work/live", "/r")).toThrow();
  expect(() => liveRootFrom("tmp/.work/live", "/r")).toThrow();
  expect(() => liveRootFrom(join(homedir(), ".pacer/.work/live"), "/r")).toThrow(/real pacer install/);
  expect(() => liveRootFrom("/Applications/pacer.app/.work/live", "/r")).toThrow(/real pacer install/);
});

test("a sandbox path cannot leave the sandbox through .. or reach the real install", () => {
  const root = "/private/tmp/pl/.work/live/s1";
  expect(insideSandbox(`${root}/hold`, root, "hold")).toBe(`${root}/hold`);
  expect(insideSandbox(`${root}/a/../hold`, root, "hold")).toBe(`${root}/hold`);
  expect(() => insideSandbox(`${root}/../../etc/hold`, root, "hold")).toThrow(/inside the sandbox/);
  expect(() => insideSandbox(root, root, "hold")).toThrow(/inside the sandbox/);
  expect(() => insideSandbox("hold", root, "hold")).toThrow(/inside the sandbox/);
  expect(() => insideSandbox(`${root}/x/../../s1x/hold`, root, "hold")).toThrow(/inside the sandbox/);
  const live = "/private/tmp/pl/.work/live";
  expect(() => insideSandbox(`${live}/x/../../../../../${homedir()}/.pacer`, live, "home")).toThrow();
});

test("the fixture's update feed is a dead loopback address unless overridden with another loopback feed", () => {
  expect(fixtureBuildEnvironment("/h", "k", policy, { PATH: "/bin", HOME: "/u" }).PACER_UPDATE_FIXTURE_FEED).toBe("http://127.0.0.1:9/");
  expect(fixtureBuildEnvironment("/h", "k", policy, { PATH: "/bin", HOME: "/u", PACER_LIVE_OTA_UPDATE_FEED: "http://127.0.0.1:4321/" }).PACER_UPDATE_FIXTURE_FEED).toBe("http://127.0.0.1:4321/");
  for (const feed of ["https://example.com/", "http://localhost:4321/", "http://127.0.0.1:4321/x", "http://127.0.0.1/"]) {
    expect(() => fixtureBuildEnvironment("/h", "k", policy, { PATH: "/bin", HOME: "/u", PACER_LIVE_OTA_UPDATE_FEED: feed })).toThrow(/PACER_LIVE_OTA_UPDATE_FEED/);
  }
});

test("a released baseline tag is limited to the known tags and the bridge layout, before anything is built", async () => {
  await expect(buildOtaFixtures("no-such-session", "cert", "bridge", false, "Background", false, undefined, "v0.21.0")).rejects.toThrow(/released baseline tag/);
  await expect(buildOtaFixtures("no-such-session", "cert", "paired", false, "Background", false, undefined, "v0.22.1")).rejects.toThrow(/released baseline tag/);
});
