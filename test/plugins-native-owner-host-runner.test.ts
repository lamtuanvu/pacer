import { afterEach, expect, test } from "bun:test";
import { chmodSync, readFileSync, writeFileSync, mkdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { manifest as sshManifest } from "../plugins/pacer-ssh/manifest";
import { holdOwnerKey } from "../src/plugins/host-bridge";
import { pluginRegistry, shutdownPlugins } from "../src/plugins";
import { issueConfiguredHostPrepare } from "../src/plugins/host-prepare-issuer";
import { issueConfiguredHostReport } from "../src/plugins/host-report-issuer";
import { issueConfiguredHostStop } from "../src/plugins/host-stop-issuer";
import { stopOwnedRemoteExecutorAttempt } from "../src/plugins/executor-stop";
import { admitOwnedRemotePrepare } from "../src/plugins/executor-remote-prepare";
import { answerOwnedRemotePrepare } from "../src/plugins/executor-remote-prepare-host";
import { answerOwnedRemoteClaim } from "../src/plugins/executor-remote-claim";
import { answerOwnedRemoteStart } from "../src/plugins/executor-remote-run";
import { createCallAuthority } from "../src/plugins/authority";
import { manifestSchema } from "../src/plugins/protocol";
import { PluginRegistry } from "../src/plugins/registry";
import { createTask, readTask, updateTask } from "../src/tasks/store";
import { taskStop, superviseTask } from "../src/tasks/api";
import { fakeCtx, gitRepo, realRun } from "./helpers";
import { remoteDirectFixture } from "./fixtures/remote-direct";
import { front, makeHome, ownerOn, serve } from "./native-plugin-door";

const cli = join(import.meta.dir, "..", "src", "cli.ts");
const cleanups: (() => Promise<unknown> | void)[] = [];
afterEach(async () => { for (const cleanup of cleanups.splice(0).reverse()) await cleanup(); });

// STOP gets its completion receipt; every other script gets a REPORT-shaped payload.
const SSH = (log: string) => `#!/bin/sh\nprintf '%s\\n' "$*" >> '${log}'\nnonce=$(printf '%s' "$*" | sed -n 's/.*__PACER_DONE__=\\([a-f0-9-]*\\).*/\\1/p')\nif [ -n "$nonce" ]; then printf '__PACER_BEGIN__\\ncode=137\\nkilled=1\\n\\n__PACER_DONE__=%s\\n' "$nonce"; else printf '__PACER_BEGIN__\\nalive=0\\nexit=137\\npid=4242\\n'; fi\n`;

/** One short home with a running remote task, a fake `ssh`, and the bundled pacer-ssh, flag-off or on. */
async function legs(flag: boolean) {
  const h = makeHome(), bin = join(h.home, "bin"), ssh = join(bin, "ssh"), log = join(h.home, "ssh.log");
  mkdirSync(bin, { recursive: true });
  writeFileSync(ssh, SSH(log)); chmodSync(ssh, 0o755);
  writeFileSync(join(h.state, "strategy.yaml"),
    "planner: claude-code\nproviders: {claude-code: {}}\nhosts:\n  box:\n    ssh: ssh-fixture\n");
  const ctx = fakeCtx({ home: h.home, pacerHome: h.state, run: realRun,
    env: { PACER_PORT: process.env.PACER_PORT!, PATH: `${bin}:${dirname(process.execPath)}:/usr/bin:/bin` },
    which: name => name === "ssh" ? ssh : null });
  const id = createTask(ctx, { brief: { goal: "run", repo: h.home }, kind: null, requestedExecutor: null, timeoutS: 60 }).id;
  const remote = `/remote/.pacer-remote/runs/${id}/1`, local = join(h.state, "runs", id, "1");
  updateTask(ctx, id, record => { record.state = "running";
    record.run = { host: "box", mode: "new", remoteDir: remote, remoteWorktree: "/remote/worktree",
      workdir: "/remote/worktree", dir: local, attempt: 1, executor: "codex@box", startedAt: 1, logFile: "unused" }; });
  const registry = new PluginRegistry({
    bundled: [{ manifest: manifestSchema.parse(sshManifest), main: () => import("../plugins/pacer-ssh/index") }],
    spawnBundled: () => ({ argv: [process.execPath, cli, "plugin", "run", "pacer-ssh"], cwd: h.home, env: {} }),
  });
  cleanups.push(() => registry.shutdown());
  if (flag) {
    const service = await serve(h, "", { ...ownerOn, env: { PATH: `${bin}:${dirname(process.execPath)}:/usr/bin:/bin` } });
    cleanups.push(() => service.stop());
    holdOwnerKey(readFileSync(join(h.state, "run", "host.key"), "utf8").trim());
    ctx.env.PACER_HOST_SOCKET = join(h.state, "run", "host.sock");
  }
  await registry.enable(ctx, "pacer-ssh", true);
  return { h, ctx, registry, log, remote, local };
}

test.skipIf(!front)("flag-on configured STOP runs through the owner as flag-off", async () => {
  for (const flag of [false, true]) {
    const f = await legs(flag); cleanups.push(() => f.h.done());
    const grant = issueConfiguredHostStop(f.ctx, "box", f.remote, f.local, 5);
    const result = await f.registry.stopConfiguredHost(f.ctx, grant);
    expect(result).toEqual({ code: 0, stdout: "code=137\nkilled=1\n", stderr: "", timedOut: false });
    expect(readFileSync(f.log, "utf8")).toContain("BatchMode=yes");
    await expect(f.registry.stopConfiguredHost(f.ctx, grant)).rejects.toMatchObject({ code: "capability_denied" });
  }
}, 90000);

test.skipIf(!front)("flag-on configured REPORT runs through the owner as flag-off", async () => {
  for (const flag of [false, true]) {
    const f = await legs(flag); cleanups.push(() => f.h.done());
    const grant = issueConfiguredHostReport(f.ctx, "box", f.remote, f.local);
    const result = await f.registry.reportConfiguredHost(f.ctx, grant);
    expect(result).toEqual({ code: 0, stdout: "alive=0\nexit=137\npid=4242\n", stderr: "", timedOut: false });
  }
}, 90000);

test.skipIf(!front)("flag-on host check runs through the owner as flag-off", async () => {
  const outcomes: Record<string, unknown> = {};
  for (const flag of [false, true]) {
    const f = await legs(flag); cleanups.push(() => f.h.done());
    try {
      outcomes[String(flag)] = { ok: true, value: await f.registry.checkConfiguredHost(f.ctx, "box") };
    } catch (error) {
      outcomes[String(flag)] = { ok: false, code: (error as { code?: string }).code, message: (error as Error).message };
    }
  }
  expect(outcomes["true"]).toEqual(outcomes["false"]);
}, 90000);

test.skipIf(!front)("flag-on remote stop settles the task as flag-off", async () => {
  const settle = async (flag: boolean) => {
    const short = makeHome();
    cleanups.push(() => short.done());
    const f = await remoteDirectFixture(short.home);
    writeFileSync(join(f.bin, "codex"), "#!/bin/sh\ncat >/dev/null\nwhile :; do sleep 0.2; done\n", { mode: 0o755 });
    if (!Bun.which("setsid")) writeFileSync(join(f.bin, "setsid"),
      `#!${Bun.which("python3")}\nimport os,sys\nos.setsid()\nos.execvp(sys.argv[1],sys.argv[1:])\n`, { mode: 0o755 });
    updateTask(f.ctx, f.task.id, current => { delete current.remotePrepareIntent; });
    const admitted = await admitOwnedRemotePrepare(f.ctx, f.task.id, "pacer-exec-direct",
      "codex@box", "box", "main", f.baseSha);
    const initial = createCallAuthority(f.ctx, { reads: [], commands: [], stores: [],
      remotePrepare: { grant: admitted.grant } }, { deadlineMs: Date.now() + 120_000, grants: ["hosts"] });
    try {
      await answerOwnedRemotePrepare(initial, { taskId: f.task.id, attempt: 1 }, pluginRegistry(f.ctx));
      answerOwnedRemoteClaim(initial, { taskId: f.task.id, attempt: 1 });
      await answerOwnedRemoteStart(initial, { taskId: f.task.id, attempt: 1 });
    } finally { await initial.revoke(); }
    await shutdownPlugins(f.ctx);
    const pending = taskStop(f.ctx, f.task.id)!;
    expect(pending.state).toBe("running");
    expect(pending.stopPending).toBeDefined();
    if (flag) {
      const h = { home: f.ctx.home, state: f.ctx.pacerHome, plugin: "", done() {} };
      const service = await serve(h, "", { ...ownerOn, env: { PATH: f.ctx.env.PATH! } });
      cleanups.push(() => service.stop());
      holdOwnerKey(readFileSync(join(f.ctx.pacerHome, "run", "host.key"), "utf8").trim());
      f.ctx.env.PACER_HOST_SOCKET = join(f.ctx.pacerHome, "run", "host.sock");
    }
    const stopped = await stopOwnedRemoteExecutorAttempt(f.ctx, pluginRegistry(f.ctx),
      f.task.id, 1, pending.stopPending!.graceMs);
    expect(stopped.code).toBeNumber();
    expect(readTask(f.ctx, f.task.id)?.executorExitReceipt?.exitCode).toBe(stopped.code);
    const settled = await superviseTask(f.ctx, f.task.id);
    expect(settled?.state).toBe("stopped");
    return { code: stopped.code, killed: stopped.killed };
  };
  const off = await settle(false);
  const on = await settle(true);
  expect(on).toEqual(off);
}, 90000);

test.skipIf(!front)("staged-input legs stay refused flag-on", async () => {
  const repo = gitRepo();
  const git = async (...args: string[]) => {
    const result = await realRun(["git", "-C", repo, ...args], 10_000);
    if (result.code) throw new Error(result.stderr);
    return result.stdout.trim();
  };
  await git("config", "user.email", "t@t"); await git("config", "user.name", "t");
  await git("commit", "-q", "--allow-empty", "-m", "base");
  await git("remote", "add", "origin", "https://example.invalid/o/r");
  const baseSha = await git("rev-parse", "HEAD");
  const h = makeHome(), bin = join(h.home, "bin"), ssh = join(bin, "ssh"), log = join(h.home, "ssh.log");
  mkdirSync(bin, { recursive: true });
  writeFileSync(ssh, SSH(log)); chmodSync(ssh, 0o755);
  writeFileSync(join(h.state, "strategy.yaml"), JSON.stringify({
    planner: "claude-code", providers: { "claude-code": {} },
    execution: { launch_mode: "headless" },
    hosts: { box: { ssh: "ssh-fixture", repos: { "example.invalid/o/r": "~/src/r" } } },
  }));
  const ctx = fakeCtx({ home: h.home, pacerHome: h.state, run: realRun,
    env: { PACER_PORT: process.env.PACER_PORT!, PATH: `${bin}:${dirname(process.execPath)}:/usr/bin:/bin`, HOME: h.home },
    which: name => name === "ssh" ? ssh : Bun.which(name) });
  const id = createTask(ctx, { brief: { goal: "run", repo, base: "main" }, kind: "feature",
    requestedExecutor: null, timeoutS: 60 }).id;
  updateTask(ctx, id, record => { record.state = "running"; record.placement = { requested: "new" }; });
  const registry = new PluginRegistry({
    bundled: [{ manifest: manifestSchema.parse(sshManifest), main: () => import("../plugins/pacer-ssh/index") }],
    spawnBundled: () => ({ argv: [process.execPath, cli, "plugin", "run", "pacer-ssh"], cwd: h.home, env: {} }),
  });
  cleanups.push(() => registry.shutdown());
  const service = await serve(h, "", { ...ownerOn, env: { PATH: `${bin}:${dirname(process.execPath)}:/usr/bin:/bin`, HOME: h.home } });
  cleanups.push(() => service.stop());
  cleanups.push(() => h.done());
  holdOwnerKey(readFileSync(join(h.state, "run", "host.key"), "utf8").trim());
  ctx.env.PACER_HOST_SOCKET = join(h.state, "run", "host.sock");
  await registry.enable(ctx, "pacer-ssh", true);
  const grant = await issueConfiguredHostPrepare(ctx, "box", id, baseSha, "main", new Uint8Array([1, 2, 3]));
  await expect(registry.prepareConfiguredHost(ctx, grant)).rejects.toMatchObject({
    code: "plugin_unavailable",
    message: "hostRunner.run needs a staged command input, which the native process owner bridge does not carry",
  });
}, 90000);
