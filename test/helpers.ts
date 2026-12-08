import { spawn, type SpawnOptions } from "node:child_process";
import { chmodSync, mkdtempSync, readFileSync, rmSync, mkdirSync, writeFileSync } from "node:fs";
import { createTestRoot } from "./temp-roots";
import { join } from "node:path";
import { execProcess } from "../src/exec/process";
import type { Ctx, RunFn } from "../src/types";
import { manifestSchema } from "../src/plugins/protocol";
import type { RegistryDeps } from "../src/plugins/registry";
import { DEFAULT_PORT } from "../src/serve/constants";

// One parent folder per test run, removed after the run (see test/setup.ts), so test homes don't pile up in TMPDIR.
// Set PACER_KEEP_TEST_TMP=1 to keep it for debugging.
let runRoot: string | null = null;
function testRunRoot(): string {
  if (runRoot) return runRoot;
  const root = createTestRoot("pacer-test-");
  runRoot = root;
  return root;
}

/** Called once after all test files (test/setup.ts, preloaded via bunfig.toml). */
export function cleanupTestTmp(): void {
  if (runRoot && !process.env.PACER_KEEP_TEST_TMP) rmSync(runRoot, { recursive: true, force: true });
  runRoot = null;
}

export function tmpDir(): string {
  return mkdtempSync(join(testRunRoot(), "t-"));
}

/** Unix seconds for a local wall-clock time (tests run with TZ=Asia/Ho_Chi_Minh). Month is 1-based. */
export function localTs(y: number, mo: number, d: number, h = 0, mi = 0): number {
  return new Date(y, mo - 1, d, h, mi, 0).getTime() / 1000;
}

export function fakeCtx(o: Partial<Ctx> = {}): Ctx {
  const home = o.home ?? tmpDir();
  const ctx: Ctx = {
    home,
    pacerHome: o.pacerHome ?? join(home, ".pacer"),
    now: o.now ?? localTs(2026, 10, 10, 19, 0),
    ...(o.readOnly !== undefined ? { readOnly: o.readOnly } : {}),
    env: { PACER_PORT: process.env.PACER_PORT ?? String(closedPort()), OLLAMA_HOST: process.env.OLLAMA_HOST ?? `http://127.0.0.1:${closedPort()}`, LMS_API_SERVER_INFO_PATH: process.env.LMS_API_SERVER_INFO_PATH, ...o.env },
    run: o.run ?? (async () => ({ code: 127, stdout: "", stderr: "not available in tests" })),
    which: o.which ?? (bin => bin === "cursor-agent" ? join(import.meta.dir, "fixtures/agent-bin/cursor-agent") : "/usr/bin/fake"),
  };
  // Deterministic leases: bind clock to mutable ctx.now unless the caller injects one.
  ctx.clock = o.clock ?? (() => ctx.now);
  if (o.entryLeaseS !== undefined) ctx.entryLeaseS = o.entryLeaseS;
  if (o.startRunDelayMs !== undefined) ctx.startRunDelayMs = o.startRunDelayMs;
  if (o.setInterval) ctx.setInterval = o.setInterval;
  if (o.clearInterval) ctx.clearInterval = o.clearInterval;
  return ctx;
}

/** A RunFn that really runs commands (git in temp repos). */
export const realRun: RunFn = (argv, timeoutMs, o) => execProcess({
  argv,
  cwd: o?.cwd ?? process.cwd(),
  env: { ...process.env, ...(o?.env ?? {}) },
  timeoutMs,
  stdin: o?.stdin,
});

/** A temp git repo with one commit on branch main. */
export function gitRepo(): string {
  const repo = tmpDir();
  Bun.spawnSync(["sh", "-c", "git init -q -b main && git -c user.email=t@t -c user.name=t commit -q --allow-empty -m init"], { cwd: repo });
  return repo;
}

/** The pid a fixture wrote to `file`, or undefined while the file is missing or not yet written.
 * Never 0: `process.kill(0, …)` signals the test runner's whole process group. */
export function readPid(file: string): number | undefined {
  let text: string;
  try { text = readFileSync(file, "utf8").trim(); } catch { return undefined; }
  return /^[1-9]\d*$/.test(text) ? Number(text) : undefined;
}

/** Wait until `file` holds a pid; fails naming the file when none appears within `ms`. */
export async function waitPid(file: string, ms = 10000): Promise<number> {
  for (const until = Date.now() + ms; ; await Bun.sleep(10)) {
    const pid = readPid(file);
    if (pid !== undefined) return pid;
    if (Date.now() > until) throw Error(`no pid in ${file} after ${ms} ms`);
  }
}

/** A loopback port that was free a moment ago and has nothing listening on it now. */
export function closedPort(): number {
  const reservation = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch: () => new Response() });
  const port = reservation.port!;
  reservation.stop(true);
  return port;
}

/** Env for a spawned pacer process and every descendant that inherits it. Core falls back to the
 * real service on DEFAULT_PORT when PACER_PORT is unset, empty or 0, and a disposable home does not stop that. */
export function pinnedPort<T extends Record<string, string | undefined>>(env: T, port = closedPort()): T & { PACER_PORT: string } {
  if (!Number.isInteger(port) || port <= 0 || port > 65535 || port === DEFAULT_PORT) throw Error(`spawned test processes need a sandbox port, not ${port}`);
  return { ...env, PACER_PORT: String(port) };
}

/** Environment that puts the fake `ssh` (test/fixtures/bin/ssh) first on PATH, with a temp dir as the host's HOME. */
export const fakeSshEnv = (hostHome: string, log: string, down = "") => {
  const bin = join(import.meta.dir, "fixtures", "bin");
  chmodSync(join(bin, "ssh"), 0o755);
  return { PACER_PORT: process.env.PACER_PORT ?? String(closedPort()), OLLAMA_HOST: process.env.OLLAMA_HOST, LMS_API_SERVER_INFO_PATH: process.env.LMS_API_SERVER_INFO_PATH, PATH: `${bin}:${process.env.PATH}`, PACER_FAKE_HOST_HOME: hostHome, PACER_FAKE_SSH_LOG: log, PACER_FAKE_SSH_DOWN: down };
};

/** Fake login indicators for tests that route to installed native executors. */
export function withLoginIndicators(ctx: Ctx): Ctx {
  mkdirSync(join(ctx.home, ".codex"), { recursive: true });
  writeFileSync(join(ctx.home, ".codex/auth.json"), "{}");
  mkdirSync(join(ctx.home, ".cursor"), { recursive: true });
  writeFileSync(join(ctx.home, ".cursor/cli-config.json"), '{"authInfo":{}}');
  writeFileSync(join(ctx.home, ".claude.json"), '{"oauthAccount":{}}');
  return ctx;
}
/** Recreates what `pacer plugin install` left behind before the Orca plugin was removed. */
export async function installLegacyPlugin(ctx: Ctx): Promise<string> {
  const { runInstall } = await import("../src/install/txn");
  const root = join(ctx.pacerHome, "orca-plugin");
  await runInstall({ ctx, pacerArgv: [ctx.env.PACER_BIN ?? "pacer"] }, "orca-plugin", tx => {
    tx.edit(join(root, "orca-plugin.json"), () => '{"publisher":"lamtuanvu","id":"pacer"}\n', []);
    tx.edit(join(root, "worker.mjs"), () => "export default () => {};\n", []);
    tx.edit(join(root, ".pacer-managed"), () => '{"version":"0.1.0"}\n', []);
  });
  mkdirSync(join(root, "panel"), { recursive: true });
  writeFileSync(join(root, "panel", "live.html"), "<p>panel</p>");
  return root;
}

/** A stand-in login shell: a profile that prints noise, exports, then runs pacer's fixed command. */
export function fakeLoginShell(dir: string, profile: string): string {
  const shell = join(dir, "login-shell");
  writeFileSync(shell, `#!/bin/sh\necho "profile says hello"\n${profile}\n[ "$1 $2 $3" = "-l -i -c" ] || exit 64\neval "$4"\n`);
  chmodSync(shell, 0o755);
  return shell;
}

/**
 * Registry dependencies that serve plugin folders as bundled plugins. Only bundled plugins may
 * contribute hostRunner or remoteCaller, so tests run their copies of pacer-ssh and fixtures this way.
 */
export function folderPlugins(folders: string[], base: Pick<RegistryDeps, "bundled" | "spawnBundled"> =
  { bundled: [], spawnBundled: (_ctx, id) => { throw Error(`no bundled plugin ${id}`); } }): RegistryDeps {
  const served = new Map(folders.map(folder => {
    const manifest = manifestSchema.parse(JSON.parse(readFileSync(join(folder, "pacer-plugin.json"), "utf8")));
    return [manifest.id, { manifest, folder }] as const;
  }));
  return {
    bundled: [...base.bundled, ...[...served.values()].map(({ manifest }) => ({ manifest, main: async () => ({ handlers: {} }) }))],
    spawnBundled: (ctx, id) => {
      const plugin = served.get(id);
      return plugin ? { argv: [join(plugin.folder, plugin.manifest.entry!)], cwd: plugin.folder, env: {} } : base.spawnBundled(ctx, id);
    },
    spawn: ((file: string, args: string[], options: SpawnOptions) => spawn(file, args, { ...options, env: { ...options.env, PACER_PORT: process.env.PACER_PORT } })) as unknown as typeof spawn,
    eventPumpMs: 0,
  };
}
