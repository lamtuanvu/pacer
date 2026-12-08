import { request as httpRequest } from "node:http";
import { expect, test } from "bun:test";
import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { closedPort, pinnedEnv as pinnedPort, spawnPinned } from "./pinned-port";

import golden from "./fixtures/config-writes-goldens.json";
import { pinnedEnv } from "./pinned-port";
import { createTask, readTask, updateTask } from "../src/tasks/store";
import { addDefinition, insertRun, setRunConflict, workflowDatabase } from "../src/workflow/store";
import { fakeCtx } from "./helpers";

const front = process.env.PACER_TEST_NATIVE_FRONT_DOOR;
const productionFront = process.env.PACER_TEST_FRONT_DOOR;
const core = JSON.stringify([process.execPath, join(import.meta.dir, "../src/cli.ts")]);
function setup() {
  // host.sock must fit SUN_LEN (~104); bun test's TMPDIR is too deep for native serve.
  const home = mkdtempSync("/tmp/pnd-");
  mkdirSync(join(home, ".pacer"), { mode: 0o700 });
  const env = pinnedPort({ HOME: home, PACER_HOME: join(home, ".pacer"), PATH: process.env.PATH ?? "/usr/bin:/bin", PACER_CORE_ARGV: core,
    PACER_NO_UPDATE_CHECK: "1", PACER_NO_SELF_REPAIR: "1", PACER_DISCOVERY: "off", PACER_DEBUG_NATIVE: "1" });
  return { home, env, cleanup: () => rmSync(home, { recursive: true, force: true }) };
}
const rpc = (id: number, method: string, params: unknown = {}) => JSON.stringify({ jsonrpc: "2.0", id, method, params });

test.skipIf(!productionFront)("release front door rejects test-only native operations", async () => {
  const fixture = setup();
  const child = spawnPinned([productionFront!, "api", "--stdio"], { env: fixture.env, stdin: "pipe", stdout: "pipe", stderr: "pipe" });
  try {
    await child.stdin.write([rpc(1, "hello", { protocol: 3 }), rpc(2, "test.echo", { ok: true }), rpc(3, "_debug.native")].join("\n") + "\n");
    await child.stdin.end();
    const [exit, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
    expect(exit, stderr).toBe(0);
    const replies = stdout.trim().split("\n").map(line => JSON.parse(line));
    expect(replies[0].result.protocol).toBe("3.0.0");
    expect(replies.slice(1).map(reply => reply.error.data.code)).toEqual(["unknown_op", "unknown_op"]);
    expect(stderr).not.toContain("native test.echo");
  } finally { if (child.exitCode === null) { child.kill("SIGTERM"); await child.exited; } fixture.cleanup(); }
}, 30000);

test.skipIf(!front)("test binary exposes only its feature-gated native operations", async () => {
  const fixture = setup();
  const child = spawnPinned([front!, "api", "--stdio"], { env: fixture.env, stdin: "pipe", stdout: "pipe", stderr: "pipe" });
  try {
    await child.stdin.write([rpc(1, "hello", { protocol: 3 }), rpc(2, "_debug.native")].join("\n") + "\n");
    await child.stdin.end();
    const [exit, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
    expect(exit, stderr).toBe(0);
    const replies = stdout.trim().split("\n").map(line => JSON.parse(line));
    expect(replies[1].result).toEqual(["_debug.native", "account.add", "account.adopt", "account.edit", "account.list", "account.models", "account.remove", "account.signin", "account.test", "account.usage.check", "activity.list", "agent.connect", "agent.detect", "agent.disconnect", "agent.preview", "agent.undo", "api.describe", "api.list", "assistant.ask", "assistant.cancel", "assistant.candidates", "assistant.card.record", "assistant.card.refresh", "assistant.conversation", "assistant.conversations", "assistant.delete", "assistant.fork", "assistant.settings.get", "assistant.settings.set", "assistant.status", "assistant.summarise", "assistant.turn", "attention.dismiss", "attention.snooze", "client.control.claim", "client.control.complete", "client.control.enroll", "client.control.request", "client.control.result", "client.control.targets", "client.heartbeat", "client.list", "client.register", "config.get", "config.set", "delegation.pause", "delegation.resume", "desktop.capture.claim", "desktop.capture.complete", "desktop.capture.register", "desktop.capture.request", "desktop.capture.result", "desktop.capture.targets", "desktop.reconcile.cancel", "desktop.reconcile.request", "desktop.reconcile.status", "desktop.update.adopt", "desktop.update.adoptCancel", "desktop.update.cancel", "desktop.update.check", "desktop.update.configure", "desktop.update.download", "desktop.update.restart", "desktop.update.status", "discovery.list", "discovery.network.get", "discovery.network.set", "discovery.respond", "discovery.set", "dispatch.analytics", "dispatch.answer", "dispatch.child", "dispatch.config.get", "dispatch.dependencies", "dispatch.dependencies.waive", "dispatch.enforcement", "dispatch.enforcement.consent", "dispatch.enforcement.denied", "dispatch.enforcement.probe", "dispatch.events", "dispatch.explain", "dispatch.learning.reset", "dispatch.list", "dispatch.models", "dispatch.preview", "dispatch.refresh", "dispatch.retry", "dispatch.review", "dispatch.stop", "dispatch.submit", "dispatch.tierTargets.get", "dispatch.tierTargets.set", "dispatch.tree", "dispatch.wait", "doctor.fix.delegate", "doctor.run", "executor.models.available", "executor.setup.candidates", "executor.setup.connect", "executor.setup.models", "files.search", "host.account.add", "host.add", "host.check", "host.clean", "host.get", "host.list", "host.remove", "host.repo.map", "host.repo.setup", "host.set", "host.suggest", "host.terminal", "insights.summary", "issue.import", "issue.search", "job.cancel", "job.get", "job.list", "limits.check", "limits.refresh", "limits.report", "machine.get", "machine.rotate", "machine.set", "mode.hold", "mode.release", "msg.close", "msg.confirm", "msg.inbox", "msg.log", "msg.policy", "msg.read", "msg.send", "msg.wait", "notifications.get", "notifications.set", "onboarding.skip", "onboarding.try", "project.messaging.get", "project.messaging.remove", "project.messaging.set", "project.strategy.get", "project.strategy.list", "project.strategy.remove", "project.strategy.set", "repo.add", "repo.list", "repo.remove", "routing.get", "routing.route", "routing.set", "routing.status", "runner.add", "runner.block", "runner.check", "runner.list", "runner.models.get", "runner.models.set", "runner.models.set_many", "runner.remove", "runner.reorder", "runner.set", "runner.settings.get", "runner.settings.save", "runner.unblock", "service.handover", "service.install", "service.status", "service.work", "session.agent.create", "session.agent.end", "session.agent.get", "session.agent.list", "session.agent.resume", "session.agent.retry", "session.attachment.prepare", "session.context", "session.create", "session.draft.create", "session.end", "session.file.read", "session.prepare", "session.resume", "setup.check", "setup.health", "setup.init", "snapshot.get", "strategy.build", "strategy.list", "strategy.preview", "strategy.remove", "strategy.save", "strategy.show", "strategy.use", "task.answer", "task.ask", "task.attach", "task.delegate", "task.diff", "task.dismiss", "task.get", "task.hand_back", "task.list", "task.log", "task.prune", "task.request_review", "task.restore", "task.retry", "task.retry_all", "task.retry_options", "task.review", "task.send", "task.session", "task.stop", "task.takeover", "task.wait", "terminal.close", "terminal.create", "terminal.list", "terminal.rename", "test.echo", "tree.status", "update.apply", "update.check", "version.get"]);
    expect(stderr).toContain("native _debug.native");
  } finally { if (child.exitCode === null) { child.kill("SIGTERM"); await child.exited; } fixture.cleanup(); }
}, 30000);

test.skipIf(!front)("stdio accepts hello before native dispatch and flips back to v2", async () => {
  const fixture = setup();
  const child = spawnPinned([front!, "api", "--stdio"], { env: fixture.env, stdin: "pipe", stdout: "pipe", stderr: "pipe" });
  try {
    const lines = [rpc(1, "test.echo", { n: 1 }), rpc(2, "hello", { protocol: 3 }), rpc(3, "test.echo", { n: 3 }),
      rpc(4, "hello", { protocol: 9 }), rpc(5, "test.echo", { n: 5 }), rpc(6, "hello", { protocol: 2 }), rpc(7, "test.echo", { n: 7 }),
      "{", rpc(8, "hello", { protocol: 3 }), rpc(9, "test.echo", { n: 9 })];
    await child.stdin.write(lines.join("\n") + "\n"); await child.stdin.end();
    const [exit, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
    expect(exit, stderr).toBe(0);
    const replies = stdout.trim().split("\n").map(line => JSON.parse(line));
    const byId = (id: number) => replies.find(reply => reply.id === id);
    expect(byId(1).error.data.code).toBe("unknown_op");
    expect(byId(2).result.protocol).toBe("3.0.0");
    expect(byId(3).result).toEqual({ n: 3 });
    expect(byId(4).error.data.code).toBe("invalid_input");
    expect(byId(5).result).toEqual({ n: 5 });
    expect(byId(6).result.protocol).toBe("2.8.0");
    expect(byId(7).error.data.code).toBe("unknown_op");
    expect(byId(8).result.protocol).toBe("3.0.0");
    expect(byId(9).result).toEqual({ n: 9 });
    expect(replies.some(reply => reply.error?.code === -32700)).toBe(true);
    expect(stderr.split("\n").filter(line => line.startsWith("native test.echo"))).toEqual([
      "native test.echo 3", "native test.echo 5", "native test.echo 9",
    ]);
  } finally { if (child.exitCode === null) { child.kill("SIGTERM"); await child.exited; } fixture.cleanup(); }
}, 30000);

test.skipIf(!front)("stdio hello notifications negotiate only with accepted parameters", async () => {
  const fixture = setup();
  const child = spawnPinned([front!, "api", "--stdio"], { env: fixture.env, stdin: "pipe", stdout: "pipe", stderr: "pipe" });
  const notification = (params: unknown) => JSON.stringify({ jsonrpc: "2.0", method: "hello", params });
  try {
    const lines = [
      notification({ protocol: 3 }), rpc(1, "test.echo", { n: 1 }),
      notification({ protocol: 9 }), rpc(2, "test.echo", { n: 2 }),
      notification([]), rpc(3, "test.echo", { n: 3 }),
      notification({ protocol: 2 }), rpc(4, "test.echo", { n: 4 }),
      notification({ protocol: 3 }), rpc(5, "test.echo", { n: 5 }),
    ];
    await child.stdin.write(lines.join("\n") + "\n"); await child.stdin.end();
    const [exit, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
    expect(exit, stderr).toBe(0);
    const replies = stdout.trim().split("\n").map(line => JSON.parse(line));
    expect(replies.map(reply => reply.id).sort()).toEqual([1, 2, 3, 4, 5]);
    for (const id of [1, 2, 3, 5]) expect(replies.find(reply => reply.id === id).result).toEqual({ n: id });
    expect(replies.find(reply => reply.id === 4).error.data.code).toBe("unknown_op");
    expect(stderr.split("\n").filter(line => line.startsWith("native test.echo"))).toEqual([
      "native test.echo 1", "native test.echo 2", "native test.echo 3", "native test.echo 5",
    ]);
  } finally { if (child.exitCode === null) { child.kill("SIGTERM"); await child.exited; } fixture.cleanup(); }
}, 30000);

test.skipIf(!front)("HTTP native route enforces auth, version, body limit and forward override", async () => {
  const fixture = setup();
  const port = closedPort();
  const child = spawnPinned([front!, "serve", "--port", String(port)], { env: pinnedPort(fixture.env, port), stdin: "ignore", stdout: "ignore", stderr: "pipe" });
  const stderrText = new Response(child.stderr).text();
  const base = `http://127.0.0.1:${port}`;
  try {
    let token = "";
    for (let n = 0; n < 500; n++) {
      try { token = readFileSync(join(fixture.env.PACER_HOME, "token"), "utf8").trim();
        const response = await fetch(base + "/v2/hello", { headers: { Authorization: `Bearer ${token}` }, signal: AbortSignal.timeout(500) });
        if (response.ok) break;
      } catch {}
      await Bun.sleep(20);
    }
    expect(token).not.toBe("");
    const post = async (path: string, body: string, authorization = `Bearer ${token}`) => {
      const response = await fetch(base + path, { method: "POST", headers: { Authorization: authorization }, body, signal: AbortSignal.timeout(5000) });
      const text = await response.text(); return { status: response.status, type: response.headers.get("content-type"), body: text.startsWith("{") ? JSON.parse(text) : text };
    };
    expect((await post("/v3/ops/test.echo", "{}", "Bearer wrong")).status).toBe(401);
    expect((await post("/v3/ops/test.echo", "{}", `Bearer pwg_${"a".repeat(64)}`)).status).toBe(403);
    const result = await post("/v3/ops/test.echo", '{"ok":true}');
    expect(result).toEqual({ status: 200, type: "application/json;charset=utf-8", body: { result: { ok: true } } });
    expect((await post("/v2/ops/test.echo", "{}")).body.error.code).toBe("unknown_op");
    expect((await post("/v3/ops/test.echo", "{")).body.error.code).toBe("invalid_input");
    const large = await post("/v3/ops/test.echo", "x".repeat(256 * 1024 + 1));
    expect(large.status).toBe(413); expect(large.body.error.code).toBe("too_large");
    const aborted = httpRequest(base + "/v3/ops/test.echo", { method: "POST", headers: { Authorization: `Bearer ${token}`, "Content-Length": "100" } });
    aborted.on("error", () => {});
    aborted.write('{"unfinished":');
    aborted.destroy();
    await Bun.sleep(50);
  } finally {
    if (child.exitCode === null) { child.kill("SIGTERM"); await Promise.race([child.exited, Bun.sleep(5000)]); if (child.exitCode === null) { child.kill("SIGKILL"); await child.exited; } }
    fixture.cleanup();
  }
  expect((await stderrText).match(/^native test\.echo$/gm)).toHaveLength(1);
}, 30000);

test.skipIf(!front)("PACER_FORWARD_OPS forces stdio echo back to TypeScript", async () => {
  const fixture = setup();
  const child = spawnPinned([front!, "api", "--stdio"], { env: { ...fixture.env, PACER_FORWARD_OPS: "test.echo" }, stdin: "pipe", stdout: "pipe", stderr: "pipe" });
  try {
    await child.stdin.write([rpc(1, "hello", { protocol: 3 }), rpc(2, "test.echo", { ok: true })].join("\n") + "\n");
    await child.stdin.end();
    const [exit, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
    expect(exit).toBe(0);
    const replies = stdout.trim().split("\n").map(line => JSON.parse(line));
    expect(replies.find(reply => reply.id === 2).error.data.code).toBe("unknown_op");
    expect(stderr).toContain("PACER_FORWARD_OPS=test.echo");
    expect(stderr).not.toContain("native test.echo");
  } finally { if (child.exitCode === null) { child.kill("SIGTERM"); await child.exited; } fixture.cleanup(); }
}, 30000);

test.skipIf(!front)("PACER_FORWARD_OPS forces HTTP echo back to TypeScript", async () => {
  const fixture = setup();
  const port = closedPort();
  const child = spawnPinned([front!, "serve", "--port", String(port)], { env: pinnedPort({ ...fixture.env, PACER_FORWARD_OPS: "test.echo" }, port), stdin: "ignore", stdout: "ignore", stderr: "pipe" });
  const base = `http://127.0.0.1:${port}`;
  try {
    let token = "";
    let ready = false;
    for (let n = 0; n < 500; n++) {
      try { token = readFileSync(join(fixture.env.PACER_HOME, "token"), "utf8").trim();
        const response = await fetch(base + "/v2/hello", { headers: { Authorization: `Bearer ${token}` }, signal: AbortSignal.timeout(500) });
        if (response.ok) { ready = true; break; }
      } catch {}
      await Bun.sleep(20);
    }
    expect(ready).toBe(true);
    const response = await fetch(base + "/v3/ops/test.echo", { method: "POST", headers: { Authorization: `Bearer ${token}` }, body: "{}" });
    expect(response.status).toBe(404);
    expect((await response.json() as any).error.code).toBe("unknown_op");
  } finally {
    if (child.exitCode === null) { child.kill("SIGTERM"); await Promise.race([child.exited, Bun.sleep(5000)]); if (child.exitCode === null) { child.kill("SIGKILL"); await child.exited; } }
    fixture.cleanup();
  }
}, 30000);


test.skipIf(!productionFront)("HTTP config environment matches the forwarded core for legacy settings and save author", async () => {
  for (const override of ["override", "", undefined]) {
    const outputs = [];
    for (const forwarded of [false, true]) {
      const fixture = setup();
      const xdg = join(fixture.home, "xdg");
      const legacy = override ? join(fixture.home, override) : process.platform === "darwin"
        ? join(fixture.home, "Library/Application Support/orca") : join(xdg, "orca");
      mkdirSync(join(legacy, "plugins-data/lamtuanvu.pacer"), {recursive:true, mode:0o700});
      writeFileSync(join(legacy, "plugins-data/lamtuanvu.pacer/settings.json"), '{"notifications":"off"}', {mode:0o600});
      writeFileSync(join(fixture.env.PACER_HOME, "strategy.yaml"), golden.initial, {mode:0o600});
      const port = closedPort();
      const env = pinnedPort({...fixture.env, XDG_CONFIG_HOME:xdg, PACER_AGENT:"alice", PACER_FORWARD_OPS:forwarded ? "*" : "",
        ...(override === undefined ? {} : {PACER_ORCA_USER_DATA:override ? legacy : ""})}, port);
      const child = spawnPinned([productionFront!, "serve", "--port", String(port)], {env, stdin:"ignore", stdout:"ignore", stderr:"pipe"});
      const errors = new Response(child.stderr).text();
      const base = `http://127.0.0.1:${port}`;
      try {
        let token = "", ready = false;
        for (let attempt=0; attempt<500; attempt++) {
          try {
            token = readFileSync(join(fixture.env.PACER_HOME, "token"), "utf8").trim();
            if ((await fetch(base+"/v2/hello", {headers:{Authorization:`Bearer ${token}`}, signal:AbortSignal.timeout(500)})).ok) {ready=true; break;}
          } catch {}
          await Bun.sleep(20);
        }
        expect(ready).toBe(true);
        const call = async (op: string, params: unknown) => {
          const response = await fetch(base+`/v3/ops/${op}`, {method:"POST", headers:{Authorization:`Bearer ${token}`, "Content-Type":"application/json"}, body:JSON.stringify(params), signal:AbortSignal.timeout(10000)});
          const body = await response.json(); expect(response.status, JSON.stringify(body)).toBe(200); return body;
        };
        expect(await call("notifications.get", {})).toEqual({result:{level:"off", sound:"pacer"}});
        const settings = readFileSync(join(fixture.env.PACER_HOME, "settings.json"), "utf8");
        const saved = await call("strategy.save", {name:"review", draft:{from:"default"}, reason:"environment parity"});
        const yaml = readFileSync(join(fixture.env.PACER_HOME, "strategies/review.yaml"), "utf8");
        expect(yaml).toContain("# created by alice on ");
        outputs.push({settings, saved:JSON.stringify(saved).replaceAll(fixture.env.PACER_HOME,"$HOME"), yaml:yaml.replace(/on [^ ]+: environment parity/, "on $DATE: environment parity")});
      } finally {
        if (child.exitCode === null) {child.kill("SIGTERM"); await child.exited;}
        const stderr = await errors;
        expect(stderr.includes("native notifications.get")).toBe(!forwarded);
        expect(stderr.includes("native strategy.save")).toBe(!forwarded);
        fixture.cleanup();
      }
    }
    expect(outputs[0]).toEqual(outputs[1]);
  }
}, 120_000);

/** A live run whose conflict holds one task, dismissed by an earlier version and settled long ago, on a remote host. */
function heldFixture() {
  const fixture = setup();
  const ctx = fakeCtx({ home: fixture.home, pacerHome: fixture.env.PACER_HOME!, now: Math.floor(Date.now() / 1000) });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), "planner: claude-code\nproviders: {claude-code: {}}\nhosts:\n  box:\n    ssh: ssh-fixture\n    repos: {example.invalid/acme/repo: /remote/repo}\n", { mode: 0o600 });
  const long = { ...ctx, now: ctx.now - 400 * 86_400 };
  const make = () => createTask(long, { brief: { goal: "step", repo: fixture.home }, kind: null, requestedExecutor: null, timeoutS: 60 });
  const held = make(), free = make();
  updateTask(ctx, held.id, t => {
    t.state = "done"; t.dismissed = true; t.settledAt = ctx.now - 400 * 86_400;
    t.run = { mode: "new", host: "box", attempt: 1, executor: "claude-code", workdir: join(fixture.home, "gone"), dir: join(fixture.home, "run"), logFile: join(fixture.home, "log"), startedAt: ctx.now, remoteDir: "/r/.pacer-remote/runs/x/1", remoteWorktree: "/r/.pacer-remote/worktrees/x-1" };
  });
  workflowDatabase(ctx);
  const def = { id: "t/one", version: 1, entry: "done", steps: { done: { type: "end" as const } }, edges: [] };
  addDefinition(ctx, def, JSON.stringify(def), { prompts: {} });
  const run = insertRun(ctx, { workflow: def.id, version: 1, repo: fixture.home, brief: "b" });
  setRunConflict(ctx, run.id, { taskId: held.id, branch: `pacer/${held.id}`, resolutionTaskId: held.id } as never);
  return { fixture, ctx, held: held.id, free: free.id };
}

test.skipIf(!front)("stdio leaves dismiss, archive and remote cleanup of a held task to Core, which keeps it", async () => {
  const { fixture, ctx, held, free } = heldFixture();
  const child = spawnPinned([front!, "api", "--stdio"], { env: fixture.env, stdin: "pipe", stdout: "pipe", stderr: "pipe" });
  try {
    await child.stdin.write([rpc(1, "hello", { protocol: 3 }), rpc(2, "task.dismiss", { ids: [held] }), rpc(3, "task.dismiss", { ids: [free] }),
      rpc(4, "task.prune", { dry_run: true }), rpc(5, "task.prune", {}), rpc(6, "host.clean", { alias: "box", dry_run: true })].join("\n") + "\n");
    await child.stdin.end();
    const [exit, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
    expect(exit, stderr).toBe(0);
    const replies = new Map(stdout.trim().split("\n").map(line => JSON.parse(line)).map(reply => [reply.id, reply]));
    expect(replies.get(2).error.data.code).toBe("not_allowed");
    expect(replies.get(3).result.dismissed).toEqual([free]);
    for (const id of [4, 5]) expect(JSON.stringify(replies.get(id).result)).not.toContain(held);
    expect(replies.get(6).result.worktrees.map((row: { fate: string }) => row.fate)).toEqual(["kept"]);
    expect(stderr).toContain("native task.dismiss 3");
    for (const native of ["native task.dismiss 2", "native task.prune", "native host.clean"]) expect(stderr).not.toContain(native);
    expect(readTask(ctx, held)!.archived).toBeUndefined();
  } finally { if (child.exitCode === null) { child.kill("SIGTERM"); await child.exited; } fixture.cleanup(); }
}, 60000);

test.skipIf(!front)("HTTP leaves dismiss and archive of a held task to Core, which keeps it", async () => {
  const { fixture, ctx, held } = heldFixture();
  const port = closedPort();
  const child = spawnPinned([front!, "serve", "--port", String(port)], { env: pinnedPort(fixture.env, port), stdin: "ignore", stdout: "ignore", stderr: "pipe" });
  const stderrText = new Response(child.stderr).text();
  const base = `http://127.0.0.1:${port}`;
  try {
    let token = "", ready = false;
    for (let n = 0; n < 500 && !ready; n++) {
      try { token = readFileSync(join(fixture.env.PACER_HOME!, "token"), "utf8").trim();
        ready = (await fetch(base + "/v2/hello", { headers: { Authorization: `Bearer ${token}` }, signal: AbortSignal.timeout(500) })).ok;
      } catch {}
      if (!ready) await Bun.sleep(20);
    }
    expect(ready).toBe(true);
    // Core starts beside the server: wait until it takes a forwarded request.
    const post = async (op: string, params: unknown) => {
      for (let n = 0; ; n++) {
        const response = await fetch(`${base}/v3/ops/${op}`, { method: "POST", headers: { Authorization: `Bearer ${token}` }, body: JSON.stringify(params), signal: AbortSignal.timeout(10_000) });
        const body = await response.json() as any;
        if (body.error?.code !== "unavailable" || n > 300) return { status: response.status, body };
        await Bun.sleep(50);
      }
    };
    const dismissed = await post("task.dismiss", { ids: [held] });
    expect(dismissed.body.error?.code).toBe("not_allowed");
    expect(JSON.stringify((await post("task.prune", {})).body.result)).not.toContain(held);
    expect(readTask(ctx, held)!.archived).toBeUndefined();
  } finally {
    if (child.exitCode === null) { child.kill("SIGTERM"); await Promise.race([child.exited, Bun.sleep(5000)]); if (child.exitCode === null) { child.kill("SIGKILL"); await child.exited; } }
    fixture.cleanup();
  }
  expect(await stderrText).not.toMatch(/^native task\.(dismiss|prune)$/m);
}, 60000);
