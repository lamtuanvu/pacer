import { expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { childEnv } from "./child-env";
import { fakeCtx } from "./helpers";
import { recoverJobs } from "../src/jobs/registry";
import { currentVersion } from "../src/update/version";
import type { Ctx } from "../src/types";

const front = process.env.PACER_TEST_FRONT_DOOR;

type Job = Record<string, unknown>;

const jobsDir = (ctx: Ctx) => join(ctx.pacerHome, "state", "jobs");
const writeJobs = (ctx: Ctx, jobs: Record<string, Job>) => {
  mkdirSync(jobsDir(ctx), { recursive: true });
  for (const [id, job] of Object.entries(jobs)) {
    writeFileSync(join(jobsDir(ctx), `${id}.json`), JSON.stringify(job), { mode: 0o600 });
  }
};
const readJobs = (ctx: Ctx): Record<string, Job> => {
  const dir = jobsDir(ctx);
  const out: Record<string, Job> = {};
  for (const name of readdirSync(dir).filter(n => n.endsWith(".json")).sort()) {
    out[name] = JSON.parse(readFileSync(join(dir, name), "utf8"));
  }
  return out;
};
/** `endedAt` is a wall-clock read: compare the settled shape, not the timestamp. */
const withoutEndedAt = (jobs: Record<string, Job>) =>
  Object.fromEntries(Object.entries(jobs).map(([id, job]) => {
    const { endedAt: _endedAt, ...rest } = job;
    return [id, rest];
  }));

function dead(kind: string, id: string): Job {
  return {
    id, kind, target: kind === "update.apply" ? "self" : "box", state: "running",
    steps: [{ name: "Check", state: "running" }, { name: "Report", state: "pending" }],
    startedAt: 10, pid: 99999999, cancellable: false,
  };
}

async function tick(ctx: Ctx, home: string) {
  const child = Bun.spawn([front!, "_service-tick", "jobs"], {
    env: {
      ...childEnv(home), HOME: home, PACER_HOME: ctx.pacerHome,
      PACER_CORE_ARGV: JSON.stringify([process.execPath, join(import.meta.dir, "../src/cli.ts")]),
      PACER_NO_UPDATE_CHECK: "1", PACER_NO_SELF_REPAIR: "1", PACER_DISCOVERY: "off",
      PACER_DEBUG_NATIVE: "1", PACER_TEST_NOW: String(ctx.now),
    },
    stdout: "pipe", stderr: "pipe",
  });
  const [stdout, stderr] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text()]);
  expect(await child.exited, `${stdout}\n${stderr}`).toBe(0);
}

async function fixture(jobs: Record<string, Job>) {
  const base = fakeCtx();
  for (const job of Object.values(jobs)) {
    job.startedAt = base.now - 10;
    if (job.endedAt !== undefined) job.endedAt = base.now - 5;
  }
  const root = mkdtempSync(join(tmpdir(), "pacer-job-recovery-parity-"));
  const tsHome = join(root, "ts"), rsHome = join(root, "rs");
  const tsCtx: Ctx = { ...base, home: tsHome, pacerHome: join(tsHome, ".pacer") };
  const rsCtx: Ctx = { ...base, home: rsHome, pacerHome: join(rsHome, ".pacer") };
  for (const ctx of [tsCtx, rsCtx]) {
    mkdirSync(ctx.pacerHome, { recursive: true });
    writeJobs(ctx, jobs);
  }
  return { root, tsCtx, rsCtx };
}

test.skipIf(!front)("a dead pid is failed and its steps settled exactly as in TypeScript", async () => {
  const { root, tsCtx, rsCtx } = await fixture({ "dead-check": dead("host.check", "dead-check") });
  try {
    recoverJobs(tsCtx);
    await tick(rsCtx, rsCtx.home);
    expect(withoutEndedAt(readJobs(rsCtx))).toEqual(withoutEndedAt(readJobs(tsCtx)));
  } finally { rmSync(root, { recursive: true, force: true }); }
});

test.skipIf(!front)("a live pid and a passed job are unchanged", async () => {
  const jobs: Record<string, Job> = {
    "live-check": { ...dead("host.check", "live-check"), pid: process.pid },
    "passed-check": { ...dead("host.check", "passed-check"), state: "passed", endedAt: 20,
      steps: [{ name: "Check", state: "passed" }, { name: "Report", state: "skipped" }] },
  };
  const { root, tsCtx, rsCtx } = await fixture(jobs);
  try {
    recoverJobs(tsCtx);
    await tick(rsCtx, rsCtx.home);
    expect(withoutEndedAt(readJobs(rsCtx))).toEqual(withoutEndedAt(readJobs(tsCtx)));
  } finally { rmSync(root, { recursive: true, force: true }); }
});

test.skipIf(!front)("an update.apply restart for this version is left to Core", async () => {
  const { root, rsCtx } = await fixture({
    upgrade: { ...dead("update.apply", "upgrade"), steps: [{ name: "Restart", state: "running", detail: currentVersion() }] },
  });
  try {
    await tick(rsCtx, rsCtx.home);
    const stored = readJobs(rsCtx)["upgrade.json"];
    expect(stored.state).toBe("running");
    expect((stored.steps as Record<string, unknown>[])[0]).toEqual({ name: "Restart", state: "running", detail: currentVersion() });
  } finally { rmSync(root, { recursive: true, force: true }); }
});
