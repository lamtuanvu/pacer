import { afterEach, expect, test } from "bun:test";
import { Database } from "bun:sqlite";
import { mkdirSync, mkdtempSync, rmSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { makeCtx } from "../src/ctx";
import { beginWorkSync, finishUnlaunchedWorkSync, finishWorkSync, reserveIdle } from "../src/update/desktop/admission";
import { withDesktopCoordinator } from "../src/update/desktop/coordinator";
import { storedBlockers } from "../src/update/desktop/blockers";

const roots: string[] = [];
afterEach(() => { for (const root of roots.splice(0)) rmSync(root, { recursive: true, force: true }); });
function context() {
  const root = mkdtempSync(join(tmpdir(), "pacer-stale-blockers-")); roots.push(root);
  return makeCtx({ home: root, pacerHome: join(root, "state"), env: {} });
}
const leases = (ctx: ReturnType<typeof context>) => {
  const db = new Database(join(ctx.pacerHome, "desktop-updates/admission.sqlite"), { readonly: true });
  try { return JSON.parse(db.query<{ state: string }, []>("SELECT state FROM admission WHERE id = 1").get()!.state).leases as unknown[]; }
  finally { db.close(); }
};
/** Fail every admission transaction made while `busy` runs, as a contended coordinator does. */
const whileBusy = (ctx: ReturnType<typeof context>, busy: () => void) => withDesktopCoordinator(ctx, () => { busy(); });

function unfinishedRun(ctx: ReturnType<typeof context>, task: string, writtenAt: number): string {
  const dir = join(ctx.pacerHome, "runs", task, "1");
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, "pid"), "1");
  writeFileSync(join(dir, "session.json"), "{}");
  for (const path of [join(dir, "pid"), join(dir, "session.json"), dir]) utimesSync(path, writtenAt, writtenAt);
  return dir;
}

test("an unfinished run written before this boot no longer blocks a desktop update", () => {
  const ctx = context(), boot = 2_000_000_000;
  unfinishedRun(ctx, "t-20261110-000000-aaaa", boot - 3600);
  unfinishedRun(ctx, "t-20261203-000000-bbbb", boot + 60);
  // Written just before boot: inside the clock-step margin, it blocks only while a recorded pid lives.
  const near = unfinishedRun(ctx, "t-20261202-000000-dddd", boot - 60);
  writeFileSync(join(near, "pid"), String(process.pid));
  utimesSync(join(near, "pid"), boot - 60, boot - 60);
  expect(storedBlockers(ctx, boot).map(b => b.id).sort()).toEqual(["t-20261202-000000-dddd/1", "t-20261203-000000-bbbb/1"]);
  const dead = unfinishedRun(ctx, "t-20261202-000000-eeee", boot - 60);
  writeFileSync(join(dead, "pid"), "2147483646");
  utimesSync(join(dead, "pid"), boot - 60, boot - 60);
  expect(storedBlockers(ctx, boot).map(b => b.id)).not.toContain("t-20261202-000000-eeee/1");
  // Unknown boot time stays conservative.
  expect(storedBlockers(ctx, null).map(b => b.id).sort()).toEqual(["t-20261110-000000-aaaa/1", "t-20261202-000000-dddd/1", "t-20261202-000000-eeee/1", "t-20261203-000000-bbbb/1"]);
});

test("a run with a file written after boot keeps blocking; a later directory change does not", () => {
  const ctx = context(), boot = 2_000_000_000;
  const dir = unfinishedRun(ctx, "t-20261110-000000-cccc", boot - 3600);
  writeFileSync(join(dir, "session.activity"), "");
  utimesSync(join(dir, "session.activity"), boot + 5, boot + 5);
  expect(storedBlockers(ctx, boot).map(b => b.id)).toEqual(["t-20261110-000000-cccc/1"]);
  rmSync(join(dir, "session.activity"));
  utimesSync(dir, boot + 10, boot + 10);
  expect(storedBlockers(ctx, boot)).toEqual([]);
});

test("a lease whose release failed is released by the next admission transaction", async () => {
  const ctx = context();
  const drain = beginWorkSync(ctx, { kind: "operation", id: "queue-drain", label: "Queue drain" });
  const launch = beginWorkSync(ctx, { kind: "task", id: "t-1", label: "Queued task t-1" });
  whileBusy(ctx, () => {
    expect(() => finishUnlaunchedWorkSync(ctx, launch)).toThrow();
    expect(() => finishWorkSync(ctx, drain)).toThrow();
  });
  expect(leases(ctx)).toHaveLength(2);
  // Any later transaction of this live owner settles the deferred releases.
  const result = await reserveIdle(ctx, "tx-stale");
  expect(result.blockers.map(b => b.label)).toEqual([]);
  expect(leases(ctx)).toHaveLength(0);
});
