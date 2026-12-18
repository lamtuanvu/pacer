import { expect, test } from "bun:test";
import { existsSync, mkdirSync, readFileSync, realpathSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { tmpDir } from "./helpers";
import { readEvidence, saveSession, type Session } from "../scripts/live/core";
import { cleanupOta, finishOtaBuild, otaFixturePolicy, readOtaRecord, reserveOtaBuild } from "../scripts/live/ota";
import { refusedOp } from "../scripts/live/proxy";
import { refusal } from "../scripts/live/guard";
import { parseNativeFixture } from "../src/service/native-fixture";

function fixture() {
  const sourceRoot = realpathSync(tmpDir()), base = join(sourceRoot, ".work/live"), root = join(base, "sandbox");
  mkdirSync(join(sourceRoot, ".work"), { mode: 0o700 });
  for (const dir of [base, root, ...["home", "evidence", "bin", "logs", "repo"].map(p => join(root, p))]) mkdirSync(dir, { mode: 0o700 });
  const session: Session = { id: "sandbox", root, port: 49190, innerPort: 49191, pid: 12345, proxyPid: 12346, createdAt: new Date().toISOString() };
  saveSession(session);
  const realHome = join(sourceRoot, "real-home"), registration = join(realHome, "Library/LaunchAgents/com.pacer.serve.plist");
  mkdirSync(join(realHome, "Library/LaunchAgents"), { recursive: true });
  writeFileSync(registration, "existing user registration");
  return { session, registration, options: { base, realHome, platform: "darwin" as const } };
}
function buildApps(state: ReturnType<typeof readOtaRecord>) {
  for (const [index, app] of state.sources.map(source => source.path).entries()) {
    mkdirSync(join(app, "Contents/MacOS"), { recursive: true, mode: 0o700 });
    writeFileSync(join(app, "Contents/Info.plist"), String(index));
  }
}

for (const op of ["check", "download", "restart", "cancel", "configure", "adopt", "future"]) {
  test(`desktop.update.${op} stays refused through the live proxy and guard`, () => {
    expect(refusedOp("POST", `/v3/ops/desktop.update.${op}`)).toBe(`desktop.update.${op}`);
    expect(refusal(["desktop-update", op])).toContain("D3");
  });
}
test("desktop.update.status remains readable through the live proxy", () => {
  expect(refusedOp("POST", "/v3/ops/desktop.update.status")).toBeUndefined();
  expect(refusal(["desktop-update", "status"])).toBeUndefined();
});

test("the fixture lease reserves sandbox-only coordinates, installs A and cleans up its copies", () => {
  const f = fixture();
  const state = reserveOtaBuild(f.session.id, "aarch64", "a".repeat(64), f.options);
  expect(state.phase).toBe("building");
  expect(state.serviceLabel).toBe(`com.pacer.live.${state.nonce}.service`);
  expect(state.pacerHome).toBe(join(f.session.root, "home"));
  // The compiled policy keeps the shape the fixture CLI parses.
  expect(parseNativeFixture(JSON.stringify(otaFixturePolicy(state)))).toMatchObject({ home: state.pacerHome, port: 49191, serviceLabel: state.serviceLabel });
  buildApps(state);
  finishOtaBuild(f.session.id, f.options);
  const prepared = readOtaRecord(f.session.id, f.options);
  expect(prepared.phase).toBe("prepared");
  expect(prepared.sources.every(source => /^[a-f0-9]{64}$/.test(source.sha256 ?? ""))).toBe(true);
  expect(readFileSync(join(prepared.currentApp, "Contents/Info.plist"), "utf8")).toBe("0");
  expect(() => finishOtaBuild(f.session.id, f.options)).toThrow("not available for finalization");
  return cleanupOta(f.session.id, f.options).then(() => {
    expect(existsSync(prepared.currentApp)).toBe(false);
    expect(existsSync(prepared.sources[0].path)).toBe(true);
    expect(readOtaRecord(f.session.id, f.options).phase).toBe("cleaned");
    expect(readFileSync(f.registration, "utf8")).toBe("existing user registration");
    expect(readEvidence(f.session).some(e => e.behavior === "Desktop fixture cleanup" && e.verdict === "PASS")).toBe(true);
  });
});

test("the lease refuses cleanup once the real service registration changed, and an unfinished build", async () => {
  const f = fixture();
  const state = reserveOtaBuild(f.session.id, "aarch64", "a".repeat(64), f.options);
  await expect(cleanupOta(f.session.id, f.options)).rejects.toThrow("Incomplete fixture build");
  buildApps(state);
  finishOtaBuild(f.session.id, f.options);
  writeFileSync(f.registration, "changed");
  await expect(cleanupOta(f.session.id, f.options)).rejects.toThrow("Real service registration changed");
  expect(existsSync(state.currentApp)).toBe(true);
});
