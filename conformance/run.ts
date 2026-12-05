#!/usr/bin/env bun
import { mkdtempSync, mkdirSync, rmSync, symlinkSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { CASES, type ConformanceCase, prepareHome } from "./cases";
import { type HostClient, HostSession, publishTaskFixtureEvent } from "./host";
import { installFixture } from "./install";
import { installKeychainStub } from "../scripts/live/keychain";

export { CASES };

/**
 * A `security` stand-in that keeps generic passwords in the case's home. The machine identity
 * keeps its Keychain items in the user's login keychain, so a host under test must never reach the real Keychain.
 */
function sandboxKeychain(home: string): string {
  const bin = join(home, "bin");
  installKeychainStub(bin, join(home, "keychain"));
  return bin;
}

/**
 * How a case reaches the host: extra environment, a session other than `<host> api --stdio`,
 * and a home name short enough for owner sockets.
 */
export interface FrontDoor {
  env?: Record<string, string>;
  session?: (argv: string[], env: Record<string, string>) => HostClient;
  homePrefix?: string;
}

/** Run one case against a host argv with a fresh home under root. Throws on failure. */
export async function runCase(c: ConformanceCase, hostArgv: string[], root: string, door: FrontDoor = {}): Promise<void> {
  mkdirSync(root, { recursive: true });
  // A case-name slug makes `$PACER_HOME/run/s<12 hex>.sock` longer than 103 bytes, and
  // stdio then exits before hello (default-on owner). Callers pass a longer prefix only
  // when they have checked the socket budget.
  const home = mkdtempSync(join(root, door.homePrefix ?? "c-"));
  const pluginsDir = prepareHome(home);
  // Installed fixtures resolve the SDK even when root is outside the repository.
  const scope = join(home, "node_modules", "@pacer");
  mkdirSync(scope, { recursive: true });
  symlinkSync(resolve(import.meta.dir, "../packages/plugin-sdk"), join(scope, "plugin"), "dir");
  const bin = sandboxKeychain(home);
  const sessions: HostClient[] = [];
  const env = { PATH: `${bin}:${dirname(process.execPath)}:${process.env.PATH ?? ""}`, HOME: home, PACER_HOME: join(home, ".pacer"), PACER_NO_UPDATE_CHECK: "1", TZ: "Asia/Ho_Chi_Minh", ...(process.env.PACER_PORT ? { PACER_PORT: process.env.PACER_PORT } : {}), ...(process.env.PACER_CORE_ARGV ? { PACER_CORE_ARGV: process.env.PACER_CORE_ARGV } : {}), ...door.env };
  const open = door.session ?? ((argv, env) => new HostSession(argv, env));
  try {
    await c.run({
      home, pluginsDir,
      install: (name, overrides) => installFixture(name, pluginsDir, overrides),
      host: async options => { const s = open(hostArgv, env); sessions.push(s); return await s.start(options); },
      sleep: ms => Bun.sleep(ms),
      publishTaskEvent:id=>publishTaskFixtureEvent(home,id),
    });
  } finally {
    await Promise.all(sessions.map(s => s.close()));
    if (!process.env.PACER_KEEP_CONFORMANCE) rmSync(home, { recursive: true, force: true });
  }
}

if (import.meta.main) {
  const args = process.argv.slice(2);
  const opt = (name: string) => { const i = args.indexOf(name); return i >= 0 ? args[i + 1] : undefined; };
  const host = opt("--host");
  if (!host) { console.error('usage: bun conformance/run.ts --host "<argv>" [--root <dir>] [--only <name>]'); process.exit(2); }
  const root = resolve(opt("--root") ?? join(tmpdir(), "pacer-conformance", "run"));
  mkdirSync(root, { recursive: true });
  const only = opt("--only");
  let failed = 0;
  for (const c of CASES.filter(c => !only || c.name.includes(only))) {
    try { await runCase(c, host.split(" "), root); console.log(`ok    ${c.name}`); }
    catch (e) { failed++; console.log(`FAIL  ${c.name}\n      ${e instanceof Error ? e.message : String(e)}`); }
  }
  process.exit(failed ? 1 : 0);
}
