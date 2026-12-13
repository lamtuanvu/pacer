import { createTestRoot, sweepTestRoots } from "./temp-roots";
import { closedPort } from "./child-env";
import { afterAll, afterEach, beforeEach } from "bun:test";
import { rmSync, realpathSync, mkdirSync, existsSync, writeFileSync } from "node:fs";
import { tmpdir, userInfo } from "node:os";
import { join, resolve, dirname, basename, delimiter, parse, sep } from "node:path";
import { cleanupTestTmp } from "./helpers";
import { setMachineReaders } from "../src/engine/machine";
import { cleanupFixtureResources } from "./fixture-cleanup";

// Tests must never touch the real ~/.pacer or agent configs. HOME and PACER_HOME point
// at a throwaway folder for the whole run, so a test that forgets to isolate itself (or
// code that falls back to HOME) writes there instead of into the user's setup.
// userInfo ignores HOME overrides, unlike os.homedir(). Canonicalize existing
// ancestors too, so a symlink or a not-yet-created state directory cannot evade it.
function canonical(path: string): string {
  path = resolve(path);
  try { return realpathSync(path); }
  catch (error) {
    if ((error as NodeJS.ErrnoException).code !== "ENOENT") throw error;
    return join(canonical(dirname(path)), basename(path));
  }
}
const realPacerHome = canonical(join(userInfo().homedir, ".pacer"));
(globalThis as typeof globalThis & { pacerHomeGuard?: (path: string) => void }).pacerHomeGuard = path => {
  const refuses = (target: string) => target === realPacerHome || target.startsWith(realPacerHome + "/");
  // Resolve one component at a time so an alias is rejected before looking inside the real home.
  const absolute = resolve(path), root = parse(absolute).root;
  let prefix = root;
  for (const part of absolute.slice(root.length).split(sep).filter(Boolean)) {
    prefix = join(prefix, part);
    if (refuses(prefix) || refuses(canonical(prefix))) {
      throw new Error("bun test refuses real user PACER_HOME");
    }
  }
};
// Tests (and the scripts they spawn) must never reach /usr/bin/security or /usr/bin/codesign through the default signing runner.
process.env.PACER_REFUSE_REAL_SIGNING = "1";
// Compiled release tests must reuse the provisioned Rust toolchain and targets
// after HOME changes. Keep caller overrides; otherwise capture the original defaults.
const toolchainHome = process.env.HOME ?? userInfo().homedir;
process.env.CARGO_HOME ??= join(toolchainHome, ".cargo");
process.env.RUSTUP_HOME ??= join(toolchainHome, ".rustup");
// Both helper roots and the isolated HOME are created under the caller's TMPDIR.
// It may live inside a checkout (or point there through a symlink). Stop Git's
// upward discovery at that canonical boundary, while allowing real repositories
// and linked worktrees inside our fixtures to be discovered normally.
let gitCeiling = realpathSync(tmpdir());
// Git's ceiling list has no escaping for its path delimiter. A delimiter-free
// ancestor is equivalent for these allocations unless reaching it crosses a repo.
// Fail closed in that case; never silently let fixtures inherit that repository.
while (gitCeiling.includes(delimiter)) {
  const hasGitMarker = existsSync(join(gitCeiling, ".git"));
  const looksBare = existsSync(join(gitCeiling, "HEAD")) && existsSync(join(gitCeiling, "objects"));
  if (hasGitMarker || looksBare) {
    throw new Error("Cannot isolate Git discovery: temporary parent crosses a repository with a path-list delimiter");
  }
  gitCeiling = dirname(gitCeiling);
}
process.env.GIT_CEILING_DIRECTORIES = [
  process.env.GIT_CEILING_DIRECTORIES,
  gitCeiling,
].filter(Boolean).join(delimiter);
sweepTestRoots();
const isolatedHome = createTestRoot("pacer-test-home-");
// Contain raw os.tmpdir()/mkdtemp allocations as well as helper-managed fixtures.
const isolatedTmp = join(isolatedHome, "tmp");
mkdirSync(isolatedTmp, { mode: 0o700 });
for (const key of ["TMPDIR", "TMP", "TEMP"]) process.env[key] = isolatedTmp;
process.env.HOME = isolatedHome;
process.env.PACER_HOME = join(isolatedHome, ".pacer");
// Inherited children must never default to the maintainer’s running service.
process.env.PACER_PORT = String(closedPort());
process.env.OLLAMA_HOST = `http://127.0.0.1:${closedPort()}`;
const lmsInfo = join(isolatedHome, "lms-server.json");
writeFileSync(lmsInfo, JSON.stringify({ port: closedPort() }), { mode: 0o600 });
process.env.LMS_API_SERVER_INFO_PATH = lmsInfo;
delete process.env.PACER_ROLE;
delete process.env.PACER_TASK_ID;
// Bundled plugin children must run this source tree, never an installed pacer the shell points at.
delete process.env.PACER_BIN;
delete process.env.PACER_CORE_ARGV;
// Run PTY sessions through the native host binary when built and not overridden by the caller.
const builtPacer = resolve(import.meta.dir, "..", "target", "debug", "pacer");
if (!process.env.PACER_SESSION_HOST && existsSync(builtPacer)) {
  process.env.PACER_SESSION_HOST = builtPacer;
}
// A planner shell may point Claude at a real account folder; Claude trust grants follow it.
delete process.env.CLAUDE_CONFIG_DIR;
// Executor launches would otherwise run the developer's real login shell; tests opt in with fakes.
process.env.PACER_LOGIN_ENV = "off";
// Nothing a test runs or spawns may reach the login Keychain through PATH: `security` resolves to a file-backed stub.
const { installKeychainStub } = await import("../scripts/live/keychain");
installKeychainStub(join(isolatedHome, "bin"), join(isolatedHome, "keychain"));
process.env.PATH = `${join(isolatedHome, "bin")}:${process.env.PATH ?? "/usr/bin:/bin"}`;

// Preload hooks apply across files; hooks in cached imported helpers do not.
afterEach(cleanupFixtureResources);

// The whole run shares one process, so a bundled plugin child a test leaves running
// holds its memory until the run ends. Stop registries the test created; shared
// registries set up before the test (beforeAll or module scope) stay warm.
const { pluginRegistryHomes, shutdownPlugins } = await import("../src/plugins/index");
let registriesBeforeTest = new Set<string>();
beforeEach(() => { registriesBeforeTest = new Set(pluginRegistryHomes()); });
afterEach(async () => {
  await Promise.all(pluginRegistryHomes().filter(pacerHome => !registriesBeforeTest.has(pacerHome))
    .map(pacerHome => shutdownPlugins({ pacerHome })));
});

// Global teardown for the whole `bun test` run (preloaded via bunfig.toml).
// Removing a large run root (release fixtures) can outlast the default 5 s hook limit under disk load.
function cleanup() {
  cleanupTestTmp();
  if (!process.env.PACER_KEEP_TEST_TMP) rmSync(isolatedHome, { recursive: true, force: true });
}
afterAll(cleanup, { timeout: 60_000 });
for (const [signal, code] of [["SIGINT", 130], ["SIGTERM", 143]] as const) {
  process.once(signal, () => { cleanup(); process.exit(code); });
}

// Scheduling must not depend on the host's real memory pressure or load. Tests that
// exercise the machine guard inject their own readers.
setMachineReaders({pressure: () => 1, load: () => ({avg1: 0, cores: 1})});
