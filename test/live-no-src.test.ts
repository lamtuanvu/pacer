// S8.6: the live validation harness runs against the Rust `pacer` alone. Nothing here starts a service.
import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { cpSync, writeFileSync, existsSync, mkdirSync, symlinkSync, mkdtempSync, readFileSync, readdirSync, realpathSync, rmSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, relative } from "node:path";
import { findViolations, liveRoots } from "../scripts/check-no-src-imports";

const root = join(import.meta.dir, "..");
const scratch: string[] = [];
afterAll(() => { for (const dir of scratch) rmSync(dir, { recursive: true, force: true }); });

describe("scripts/live reaches no src/ file", () => {
  test("zero allowed edges, including through conformance/ and scripts/lib", { timeout: 60000 }, () => {
    expect(liveRoots(root).length).toBeGreaterThan(30);
    expect(findViolations(root, liveRoots(root), new Set())).toEqual([]);
  });

  test("only recorded files name a src/ path as data", () => {
    // ota-build and the baseline stages read src/ files to build old-release OTA fixtures (S4 decides those scenarios).
    // seed.ts only prints sample diffstat labels ("src/example.ts | 4 ++--") in synthetic task records; it reads nothing.
    // ts-core.ts is the one named TypeScript core entry for live integrations, repair and undo-store.
    const recorded = new Set(["scripts/live/ota-build.ts", "scripts/live/ota-baseline-request-stages.ts", "scripts/lib/ts-core.ts", "scripts/live/seed.ts"]);
    const found: string[] = [];
    const walk = (dir: string) => {
      for (const name of readdirSync(dir)) {
        const path = join(dir, name);
        if (statSync(path).isDirectory()) walk(path);
        else if (/\.ts$/.test(name) && /["'`]src\/|join\([^)]*["'`]src["'`]/.test(readFileSync(path, "utf8"))) found.push(relative(root, path));
      }
    };
    walk(join(root, "scripts/live")); walk(join(root, "scripts/lib"));
    expect(found.filter(file => !recorded.has(file))).toEqual([]);
  });

  test("the sandbox start path names the TypeScript core only through scripts/lib/ts-core.ts", () => {
    for (const file of ["scripts/live/core.ts", "scripts/live/cli.ts", "scripts/live/guard.ts", "scripts/live/proxy.ts"]) {
      const text = readFileSync(join(root, file), "utf8");
      expect(text).not.toMatch(/src\/cli\.ts|pacer-core"\)/);
    }
  });
});

/** Copies the working tree (tracked and unignored files) without `src/` and without node_modules. */
function archiveWithoutSrc(): string {
  const out = realpathSync(mkdtempSync(join(tmpdir(), "pacer-live-nosrc-")));
  scratch.push(out);
  const listed = Bun.spawnSync(["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard"], { cwd: root, stdout: "pipe" }).stdout.toString().split("\0").filter(Boolean);
  for (const file of listed) {
    if (file === "src" || file.startsWith("src/") || file.startsWith(".work/")) continue;
    // Only what the harness can read: tooling, plugins, packages and the non-Rust data files it loads from crates/.
    if (!/^(scripts|conformance|packages|plugins|test\/fixtures|package\.json$|bun\.lock|tsconfig)/.test(file) && !(file.startsWith("crates/") && !file.endsWith(".rs"))) continue;
    const from = join(root, file);
    if (!existsSync(from) || statSync(from).isDirectory()) continue;
    mkdirSync(dirname(join(out, file)), { recursive: true });
    cpSync(from, join(out, file));
  }
  // Third-party packages come from this checkout's install; workspace links point inside the archive (this checkout still has src/).
  mkdirSync(join(out, "node_modules"), { recursive: true });
  for (const name of readdirSync(join(root, "node_modules"))) if (name !== "@pacer" && name !== ".cache") symlinkSync(join(root, "node_modules", name), join(out, "node_modules", name));
  mkdirSync(join(out, "node_modules/@pacer"), { recursive: true });
  for (const dir of readdirSync(join(out, "packages"))) {
    const manifest = join(out, "packages", dir, "package.json");
    if (existsSync(manifest)) symlinkSync(join(out, "packages", dir), join(out, "node_modules", JSON.parse(readFileSync(manifest, "utf8")).name));
  }
  return out;
}

describe("a checkout without src/", () => {
  let archive = "";
  beforeAll(() => { archive = archiveWithoutSrc(); }, 120000);
  const home = mkdtempSync(join(tmpdir(), "pacer-live-nosrc-home-"));
  scratch.push(home);
  // Recording stubs for everything that could start or change a service or sign; plan must call none of them.
  const stubDir = mkdtempSync(join(tmpdir(), "pacer-live-nosrc-stubs-"));
  scratch.push(stubDir);
  for (const name of ["launchctl", "systemctl", "security", "codesign", "claude", "codex", "cursor-agent", "opencode"]) {
    writeFileSync(join(stubDir, name), `#!/bin/sh\necho "${name} $*" >> "${join(stubDir, "calls.log")}"\nexit 97\n`, { mode: 0o755 });
  }
  const env = { PATH: process.env.PATH ?? "", HOME: home, PACER_HOME: join(home, ".pacer"), PACER_DISCOVERY: "off" };
  const live = (...args: string[]) => Bun.spawnSync([process.execPath, "scripts/live/cli.ts", ...args], { cwd: archive, env, stdout: "pipe", stderr: "pipe" });

  test("really has no src/", () => {
    expect(existsSync(join(archive, "src"))).toBe(false);
    expect(existsSync(join(archive, "scripts/live/cli.ts"))).toBe(true);
  });

  test("help runs and lists plan", () => {
    const result = live("help");
    expect(result.stderr.toString()).toBe("");
    expect(result.exitCode).toBe(0);
    expect(result.stdout.toString()).toContain("plan [up options]");
  });

  /** Every file (ignored ones too) under the archive, outside node_modules, with size and mtime. */
  const snapshot = () => Bun.spawnSync(["find", ".", "-path", "./node_modules", "-prune", "-o", "-type", "f", "-print", "-o", "-type", "d", "-print"], { cwd: archive, stdout: "pipe" }).stdout.toString().split("\n").sort().join("\n");

  test("plan --core off prints the Rust-only sandbox it would build and starts nothing", () => {
    const before = snapshot();
    const stubLog = join(stubDir, "calls.log");
    const result = Bun.spawnSync([process.execPath, "scripts/live/cli.ts", "plan", "--core", "off", "--id", "nosrc", "--seed", "ui"], { cwd: archive, env: { ...env, PATH: `${stubDir}:${env.PATH}` }, stdout: "pipe", stderr: "pipe" });
    expect(snapshot()).toBe(before);
    expect(existsSync(stubLog) ? readFileSync(stubLog, "utf8") : "").toBe("");
    expect(result.stderr.toString()).toBe("");
    expect(result.exitCode).toBe(0);
    const plan = JSON.parse(result.stdout.toString());
    expect(plan).toMatchObject({ plan: "up", dryRun: true, id: "nosrc", touchesRealInstall: false });
    expect(plan.mode).toBe("rust-only (--core off)");
    expect(plan.home).toBe(join(archive, ".work/live/nosrc/home"));
    expect(plan.agentCliStubs.names).toEqual(["claude", "codex", "cursor-agent", "opencode"]);
    expect(plan.core).toMatchObject({ mode: "off", env: { PACER_CORE: "off", PACER_NO_SELF_REPAIR: "1" } });
    expect(plan.binary).toMatch(/debug\/pacer$/);
    expect(JSON.stringify(plan)).not.toMatch(/src\/cli|pacer-core"/);
    expect(existsSync(join(archive, ".work/live/nosrc"))).toBe(false);
  });

  test("plan --core off refuses forwarding options", () => {
    const echo = live("plan", "--core", "off", "--native-test-ops", "--native-forward-echo");
    expect(echo.exitCode).not.toBe(0);
    expect(echo.stderr.toString()).toContain("cannot be combined with --core off");
    expect(live("plan", "--core", "off", "--seed", "nope").exitCode).not.toBe(0);
  });

  test("the default mode fails closed without src/", () => {
    const result = live("plan");
    expect(result.exitCode).not.toBe(0);
    expect(result.stderr.toString()).toContain("needs src/ until cutover");
  });

  test("the surfaces that still need the core fail closed", async () => {
    const { transitionalCoreArgv } = await import(join(archive, "scripts/lib/ts-core.ts"));
    expect(() => transitionalCoreArgv(archive, "live integrations")).toThrow("needs src/ until cutover");
  });

  test("the zero-edge import check passes inside the archive", { timeout: 60000 }, () => {
    const result = Bun.spawnSync([process.execPath, "scripts/check-no-src-imports.ts", "--live"], { cwd: archive, env, stdout: "pipe", stderr: "pipe" });
    expect(result.stdout.toString()).toContain("0 allowed edges");
    expect(result.exitCode).toBe(0);
  });
});

describe("rust-only sandbox isolation", () => {
  const session = { id: "x", root: join(tmpdir(), "pacer-live-x"), port: 49000, coreOff: true as const, frontDoor: "rust" as const };
  test("an unseeded --core off sandbox gets a sandbox HOME", async () => {
    const { sandboxEnv, environmentScript } = await import("../scripts/live/core");
    const env = sandboxEnv(session as never, { HOME: "/real-home", PATH: "/usr/bin" });
    expect(env.HOME).toBe(join(session.root, "home"));
    expect(env.CODEX_HOME?.startsWith(join(session.root, "home"))).toBe(true);
    expect(env.CLAUDE_CONFIG_DIR?.startsWith(join(session.root, "home"))).toBe(true);
    expect(env.PACER_CORE).toBe("off");
    expect(env.PATH?.startsWith(join(session.root, "bin"))).toBe(true);
    expect(environmentScript(session as never)).toContain("export HOME=");
  });
  test("recording agent stubs record and refuse", async () => {
    const { installAgentStubs, AGENT_CLI_STUBS } = await import("../scripts/live/core");
    const dir = mkdtempSync(join(tmpdir(), "pacer-live-stubs-"));
    scratch.push(dir);
    mkdirSync(join(dir, "bin")); mkdirSync(join(dir, "logs"));
    installAgentStubs(dir);
    for (const name of AGENT_CLI_STUBS) {
      const result = Bun.spawnSync([join(dir, "bin", name), "--version"], { stdout: "pipe", stderr: "pipe" });
      expect(result.exitCode).toBe(97);
    }
    expect(readFileSync(join(dir, "logs/agent-stubs.log"), "utf8").trim().split("\n")).toEqual(AGENT_CLI_STUBS.map(name => `${name} --version`));
  });
  test("recording notifier stubs shadow the system notifiers and never reach them", async () => {
    const { installNotifierStubs, NOTIFIER_STUBS, sandboxEnv } = await import("../scripts/live/core");
    expect(NOTIFIER_STUBS).toEqual(["osascript", "notify-send", "terminal-notifier"]);
    const dir = mkdtempSync(join(tmpdir(), "pacer-live-notifier-"));
    scratch.push(dir);
    mkdirSync(join(dir, "bin")); mkdirSync(join(dir, "logs"));
    installNotifierStubs(dir);
    // A "system" directory holding real-looking notifiers that must stay unreached.
    const system = join(dir, "system"); mkdirSync(system);
    const reached = join(dir, "reached");
    for (const name of NOTIFIER_STUBS) writeFileSync(join(system, name), `#!/bin/sh\necho ${name} >> ${reached}\n`, { mode: 0o700 });
    const env = sandboxEnv({ id: "x", root: dir, port: 49000, coreOff: true as const, frontDoor: "rust" as const } as never, { HOME: "/real-home", PATH: `${system}:/usr/bin:/bin` });
    const dirs = env.PATH!.split(":");
    expect(dirs.indexOf(join(dir, "bin"))).toBeGreaterThanOrEqual(0);
    expect(dirs.indexOf(join(dir, "bin"))).toBeLessThan(dirs.indexOf(system));
    for (const name of NOTIFIER_STUBS) {
      const resolved = Bun.spawnSync(["/bin/sh", "-c", `command -v ${name}`], { env, stdout: "pipe" }).stdout.toString().trim();
      expect(resolved).toBe(join(dir, "bin", name));
      expect(statSync(resolved).mode & 0o777).toBe(0o700);
      const result = Bun.spawnSync([name, "-e", "display notification"], { env, stdout: "pipe", stderr: "pipe" });
      expect(result.exitCode).toBe(0);
    }
    expect(existsSync(reached)).toBe(false);
    const lines = readFileSync(join(dir, "logs/notifier-stubs.log"), "utf8").trim().split("\n");
    expect(lines).toHaveLength(NOTIFIER_STUBS.length);
    lines.forEach((line, index) => expect(line).toMatch(new RegExp(`^\\d{4}-\\d\\d-\\d\\dT[\\d:]+Z ${NOTIFIER_STUBS[index]} -e display notification$`)));
  });
  test("a notifier stub logs one literal line per call even when an argument holds backslash escapes", async () => {
    const { installNotifierStubs } = await import("../scripts/live/core");
    const dir = mkdtempSync(join(tmpdir(), "pacer-live-notifier-esc-"));
    scratch.push(dir);
    mkdirSync(join(dir, "bin")); mkdirSync(join(dir, "logs"));
    installNotifierStubs(dir);
    const result = Bun.spawnSync([join(dir, "bin/osascript"), "a\\nb", "c\\td"], { stdout: "pipe", stderr: "pipe" });
    expect(result.exitCode).toBe(0);
    const lines = readFileSync(join(dir, "logs/notifier-stubs.log"), "utf8").trimEnd().split("\n");
    expect(lines).toHaveLength(1);
    expect(lines[0]).toEndWith(" osascript a\\nb c\\td");
  });
  test("up() installs the notifier stubs before it launches the service", () => {
    const source = readFileSync(join(import.meta.dir, "../scripts/live/core.ts"), "utf8");
    const body = source.slice(source.indexOf("export async function up("));
    const install = body.indexOf("installNotifierStubs(root)");
    const launchAt = body.search(/\blaunch\(/);
    expect(install).toBeGreaterThan(0);
    expect(launchAt).toBeGreaterThan(install);
    expect(body.slice(Math.max(0, install - 80), install)).toContain("!realNotifier");
  });
  test("the integrations and OTA fixtures put the notifier stubs first on the PATH they run services and apps with", async () => {
    const integrations = readFileSync(join(import.meta.dir, "../scripts/live/integrations.ts"), "utf8");
    expect(integrations.indexOf("ensureNotifierStubs(root)")).toBeGreaterThan(0);
    expect(integrations).toContain("PATH: `${stubBin}:${process.env.PATH ?? \"\"}`");
    expect(integrations.indexOf("ensureNotifierStubs(root)")).toBeLessThan(integrations.indexOf("const cli = async"));
    const { fixtureEnvironment } = await import("../scripts/live/ota-native");
    const { NOTIFIER_STUBS } = await import("../scripts/live/core");
    const dir = mkdtempSync(join(tmpdir(), "pacer-live-ota-notifier-"));
    scratch.push(dir);
    const env = fixtureEnvironment({ root: join(dir, "ota"), pacerHome: join(dir, "home"), innerPort: 49100 } as never);
    const stubBin = join(dir, "ota/notifier/bin");
    expect(env.PATH!.split(":")[0]).toBe(stubBin);
    expect(env.PATH).toBe(`${stubBin}:/usr/bin:/bin:/usr/sbin:/sbin`);
    for (const name of NOTIFIER_STUBS) expect(statSync(join(stubBin, name)).mode & 0o777).toBe(0o700);
    expect(fixtureEnvironment({ root: join(dir, "ota"), pacerHome: join(dir, "home"), innerPort: 49100 } as never).PATH).toBe(env.PATH);
  });
  test("the repair-integrations and upgrade fixtures put the notifier stubs first on their PATH", () => {
    const read = (file: string) => readFileSync(join(import.meta.dir, "../scripts/live", file), "utf8");
    const repair = read("repair-integrations.ts");
    expect(repair).toContain("PATH: `${stubBin}:/usr/bin:/bin:/usr/sbin:/sbin`");
    expect(repair.indexOf("ensureNotifierStubs(join(root, \"notifier\"))")).toBeGreaterThan(0);
    expect(repair).not.toContain('PATH: "/usr/bin:/bin:/usr/sbin:/sbin"');
    const upgrade = read("upgrade.ts");
    expect(upgrade).toContain("PATH: `${ensureNotifierStubs(join(r.policy.root, \"notifier\"))}:");
    // The service started by launchd gets the harness-written plist, whose PATH leads with the same bin; installed before bootstrap.
    expect(upgrade.indexOf("ensureNotifierStubs(join(r.policy.root, \"notifier\"));\n  writeFileSync")).toBeGreaterThan(0);
    expect(upgrade).not.toContain("PATH: process.env.PATH, LANG");
  });
  test("no fixture's home/bin, which leads PATH ahead of the stubs, holds a notifier name", () => {
    const NOTIFIER_STUBS = ["osascript", "notify-send", "terminal-notifier"]; // mirrors core.ts; the shadowing test above pins the real list
    for (const file of ["seed.ts", "native-config.ts"]) {
      const text = readFileSync(join(import.meta.dir, "../scripts/live", file), "utf8");
      for (const name of NOTIFIER_STUBS) expect(text).not.toMatch(new RegExp(`\\b${name}\\b`));
    }
  });
  test("the default mode does not suggest --core off for options that mode refuses; a core fixture needs no src/", async () => {
    const { transitionalCoreArgv } = await import("../scripts/lib/ts-core");
    const message = (hint: boolean) => { try { transitionalCoreArgv("/nonexistent", "x", hint); } catch (error) { return String(error); } return ""; };
    expect(message(false)).toContain("needs src/ until cutover");
    expect(message(false)).not.toContain("--core off");
    expect(() => transitionalCoreArgv("/nonexistent", "x")).toThrow("--core off");
  });
});
