/**
 * Fixtures for the desktop app's own updater (ADR 0034). Both versions are built from this
 * checkout: A (0.2.3) is installed, B (0.2.4) is offered over a loopback feed in the Tauri
 * static format. The compile lease (scripts/live/ota.ts) makes the apps run
 * only against this sandbox's home, port and launchd label.
 */
import { statSync, symlinkSync, chmodSync, closeSync, constants, copyFileSync, cpSync, existsSync, lstatSync, mkdirSync, mkdtempSync, openSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { homedir } from "node:os";
import { checkout, freePort, insideSandbox, loadSession, record, type Session } from "./core";
import { finishOtaBuild, otaFixturePolicy, readOtaRecord, reserveOtaBuild } from "./ota";
import { copyFixtureSource, fixtureBuildEnvironment, fixtureCompileCommand, signFixtureBundle } from "./ota-build";
import { rustTarget, writeRelease } from "../release/build";
import { stageDesktopPackage } from "../release/desktop";
import { desktopAssetName, digest, verifyUpdateSignature } from "../release/desktop-feed";
import { assetFile, hostTarget } from "../../src/update/manifest";
import { seedFixtureConsent } from "./ota-native";
import { assertNotRealInstall } from "../lib/real-install-guard";

const VERSIONS = ["0.2.3", "0.2.4"] as const;
/** C: a newer release for scenarios that need a second update (nightly, failure-page install). Outside the lease. */
const THIRD = "0.2.5";
const ARCH = "aarch64" as const;
export type AppUpdateLedger = { schema: 1; feedPort: number; publicKey: string; archive: string; signature: string; feedDir: string; built: string[] };

export const ledgerPath = (session: Pick<Session, "root">) => join(session.root, "app-update", "ledger.json");
export function readLedger(session: Pick<Session, "root">): AppUpdateLedger {
  return JSON.parse(readFileSync(ledgerPath(session), "utf8"));
}

/** The Tauri static feed for one version on loopback. */
export function staticFeed(version: string, port: number, signature: string, file = desktopAssetName(version, ARCH)): string {
  return JSON.stringify({ version, notes: "Live fixture", pub_date: new Date().toISOString(),
    platforms: { [`darwin-${ARCH}`]: { url: `http://127.0.0.1:${port}/${file}`, signature } } }, null, 2) + "\n";
}

export async function buildAppUpdateFixtures(id: string, cargoTarget?: string): Promise<void> {
  if (process.platform !== "darwin") throw Error("App update fixtures require macOS");
  const target = hostTarget(); if (!target || target.os !== "darwin") throw Error("Unsupported host");
  const session = loadSession(id);
  if (existsSync(join(session.root, "ota")) || session.seed || !session.innerPort) throw Error("App update fixtures require a fresh unseeded sandbox");
  const ledgerDir = join(session.root, "app-update");
  mkdirSync(ledgerDir, { mode: 0o700 });
  const temporary = mkdtempSync(join(session.root, ".app-update-key-")); chmodSync(temporary, 0o700);
  // Keep every temporary file inside the sandbox.
  const tmp = join(ledgerDir, "tmp"); mkdirSync(tmp, { mode: 0o700 });
  const cli = join(checkout, "desktop/node_modules/@tauri-apps/cli/tauri.js"), key = join(temporary, "fixture.key");
  let environment: Record<string, string | undefined> = { PATH: process.env.PATH, HOME: temporary, TMPDIR: tmp, CI: "true", COPYFILE_DISABLE: "1" };
  async function run(argv: string[], cwd = checkout, quiet = false): Promise<string> {
    const child = Bun.spawn(argv, { cwd, stdin: "ignore", stdout: "pipe", stderr: "pipe", env: environment });
    const [code, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
    if (!quiet) process.stderr.write(stderr);
    if (code !== 0) throw Error(`Fixture command failed: ${argv.slice(0, 3).join(" ")} (exit ${code})\n${stderr.slice(-4000)}`);
    return stdout;
  }
  try {
    await run([process.execPath, cli, "signer", "generate", "--ci", "--password", "disposable-fixture", "--write-keys", key], checkout, true);
    const publicKey = readFileSync(key + ".pub", "utf8").trim();
    const state = reserveOtaBuild(id, ARCH, digest(Buffer.from(publicKey)));
    const policy = otaFixturePolicy(state), build = state.nativeFixture!.buildRoot, home = join(build, "home");
    mkdirSync(home, { mode: 0o700 });
    const feedPort = await freePort();
    const feedBase = `http://127.0.0.1:${feedPort}/`;
    environment = { ...fixtureBuildEnvironment(home, publicKey, policy), PACER_UPDATE_FIXTURE_FEED: feedBase, TMPDIR: tmp, CARGO_TARGET_DIR: cargoTarget ?? join(build, "target") };
    const targetDir = environment.CARGO_TARGET_DIR!;
    for (const [index, version] of [...VERSIONS, THIRD].entries()) {
      const directory = join(build, ["baseline", "candidate", "third"][index]!), source = join(directory, "source"), release = join(directory, "release", version);
      copyFixtureSource(checkout, source, version);
      mkdirSync(release, { recursive: true, mode: 0o700 });
      process.stderr.write(`app-update: building ${version}\n`);
      await run([process.execPath, "run", "app:build"], source);
      await run(fixtureCompileCommand(source, join(release, assetFile(target)), version, policy), source);
      writeRelease(join(directory, "release"), version, [target], { paired: false });
      const binaries = join(source, "desktop/src-tauri/binaries"); mkdirSync(binaries, { recursive: true, mode: 0o700 });
      const sidecar = join(binaries, `pacer-${rustTarget(target)}`);
      copyFileSync(join(release, assetFile(target)), sidecar, constants.COPYFILE_EXCL); chmodSync(sidecar, 0o755);
      await run([process.execPath, cli, "build", "--bundles", "app", "--no-sign", "--features", "ota-fixture", "--", "--offline", "--locked"], join(source, "desktop"));
      cpSync(join(targetDir, "release/bundle/macos/pacer.app"), join(release, "pacer.app"), { recursive: true });
      const stage = await stageDesktopPackage(source, release, ARCH, { run: argv => run(argv), bundleId: "dev.pacer.desktop.fixture" }), app = join(stage, "pacer.app");
      const metadataPath = join(app, "Contents/Resources/pacer-release.json"), metadata = JSON.parse(readFileSync(metadataPath, "utf8")); metadata.fixture = true; writeFileSync(metadataPath, JSON.stringify(metadata) + "\n");
      const entitlement = join(directory, "cli-entitlements.plist"); writeFileSync(entitlement, '<plist version="1.0"><dict><key>com.apple.security.cs.allow-jit</key><true/></dict></plist>', { mode: 0o600 });
      await signFixtureBundle(app, entitlement, argv => run(argv));
      const shellVersion = (await run([join(app, "Contents/MacOS/pacer"), "--version"])).trim();
      if (shellVersion !== version) throw Error(`Built shell reports ${shellVersion}, expected ${version}`);
      if (index < VERSIONS.length) renameSync(app, state.sources[index].path);
      else { mkdirSync(join(ledgerDir, "third"), { mode: 0o700 }); renameSync(app, join(ledgerDir, "third", "pacer.app")); }
      // A rebuilt crate must not inherit the previous version's bundle.
      rmSync(join(targetDir, "release/bundle/macos/pacer.app"), { recursive: true, force: true });
    }
    const feedDir = join(ledgerDir, "feed"); mkdirSync(feedDir, { mode: 0o700 });
    const archivePath = join(feedDir, desktopAssetName("0.2.4", ARCH));
    await run(["/usr/bin/tar", "--format", "ustar", "-czf", archivePath, "-C", dirname(state.sources[1].path), "pacer.app"]);
    await run([process.execPath, cli, "signer", "sign", "--private-key-path", key, "--password", "disposable-fixture", "--app-version", "0.2.4", archivePath], checkout, true);
    const archive = readFileSync(archivePath), signature = readFileSync(archivePath + ".sig", "utf8").trim();
    verifyUpdateSignature(archive, signature, publicKey, "0.2.4");
    writeFileSync(join(feedDir, "stable-2.json"), staticFeed("0.2.4", feedPort, signature));
    // C and the disposable key stay in the sandbox so scenarios can publish C or re-sign files.
    const third = join(ledgerDir, "third"), thirdArchive = join(third, desktopAssetName(THIRD, ARCH));
    await run(["/usr/bin/tar", "--format", "ustar", "-czf", thirdArchive, "-C", third, "pacer.app"]);
    await run([process.execPath, cli, "signer", "sign", "--private-key-path", key, "--password", "disposable-fixture", "--app-version", THIRD, thirdArchive], checkout, true);
    verifyUpdateSignature(readFileSync(thirdArchive), readFileSync(thirdArchive + ".sig", "utf8").trim(), publicKey, THIRD);
    writeFileSync(join(third, "feed.json"), staticFeed(THIRD, feedPort, readFileSync(thirdArchive + ".sig", "utf8").trim()));
    const keep = join(ledgerDir, "key"); mkdirSync(keep, { mode: 0o700 });
    copyFileSync(key, join(keep, "fixture.key")); copyFileSync(key + ".pub", join(keep, "fixture.key.pub")); chmodSync(join(keep, "fixture.key"), 0o600);
    finishAppUpdateBuild(id, publicKey);
    record(session, { kind: "note", behavior: "App update fixture build", surface: "harness", text: `Built A=0.2.3 and B=0.2.4 from this checkout with feed ${feedBase}` });
  } finally {
    rmSync(temporary, { recursive: true, force: true });
  }
}

/**
 * Finalizes the lease once both apps, the signed archive and `stable-2.json` exist. Safe to run
 * again after a failed finalization: copies it made while the lease was still building are
 * removed first (they are recreated from the immutable builds).
 */
export function finishAppUpdateBuild(id: string, publicKey: string): void {
  const session = loadSession(id), state = readOtaRecord(id);
  if (state.phase !== "building") throw Error("The app update lease is already finalized");
  const feedDir = join(session.root, "app-update", "feed"), archivePath = join(feedDir, desktopAssetName("0.2.4", ARCH));
  const feed = JSON.parse(readFileSync(join(feedDir, "stable-2.json"), "utf8"));
  const url = new URL(feed.platforms[`darwin-${ARCH}`].url), signature: string = feed.platforms[`darwin-${ARCH}`].signature;
  const archive = readFileSync(archivePath);
  verifyUpdateSignature(archive, signature, publicKey, "0.2.4");
  rmSync(state.currentApp, { recursive: true, force: true });
  finishOtaBuild(id);
  const ledger: AppUpdateLedger = { schema: 1, feedPort: Number(url.port), publicKey, archive: archivePath, signature, feedDir, built: [...VERSIONS] };
  writeFileSync(ledgerPath(session), JSON.stringify(ledger, null, 2) + "\n", { mode: 0o600 });
}

/**
 * The lease coordinates, read straight from the record: the bundled CLI registers the service
 * itself, so the lease never records it.
 */
export function lease(id: string): { root: string; nonce: string; pacerHome: string; innerPort: number; currentApp: string; serviceLabel: string; phase: string } {
  const session = loadSession(id), record = JSON.parse(readFileSync(join(session.root, "ota", "record.json"), "utf8"));
  if (record.phase !== "prepared") throw Error("The app update lease is not prepared");
  return { root: record.root, nonce: record.nonce, pacerHome: record.pacerHome, innerPort: record.innerPort, currentApp: record.currentApp, serviceLabel: record.serviceLabel, phase: record.phase };
}

/** The fixture app's environment: the lease's home and port, plus an optional extra PATH entry first. */
export function appEnvironment(id: string, extraPath?: string): Record<string, string> {
  // A bin folder with only the sandbox keychain stub (and fake agents), first on the service PATH.
  extraPath = [extraPath, join(dirname(lease(id).root), "app-update", "bin")].filter(Boolean).join(":");
  const state = lease(id), env: Record<string, string> = { HOME: state.pacerHome, PACER_HOME: state.pacerHome, PACER_PORT: String(state.innerPort), PATH: "/usr/bin:/bin:/usr/sbin:/sbin" };
  const tmp = join(dirname(state.root), "app-update", "tmp"); mkdirSync(tmp, { recursive: true, mode: 0o700 });
  env.TMPDIR = tmp;
  // The release's Rust front door sets PACER_BIN to itself before running the core; these
  // fixtures bundle the TypeScript CLI alone, so the harness sets what the front door would.
  env.PACER_BIN = join(state.currentApp, "Contents/Resources/pacer");
  if (extraPath) env.PATH = `${extraPath}:${env.PATH}`;
  return env;
}

/** First-run consent and the desktop owner record naming the installed app's CLI. */
export function seedOwnedInstall(id: string): void {
  const state = lease(id);
  seedFixtureConsent(state);
  seedSandboxEnvironment(id);
  const owner = join(state.pacerHome, "owner.json");
  if (!existsSync(owner)) writeOwner(state.pacerHome, "desktop", join(state.currentApp, "Contents/Resources/pacer"));
}

function writeOwner(pacerHome: string, owner: "desktop" | "cli", executable: string): void {
  const fd = openSync(join(pacerHome, "owner.json"), "wx", 0o600);
  try { writeFileSync(fd, JSON.stringify({ schema: 1, owner, executable, at: Math.floor(Date.now() / 1000) }) + "\n"); } finally { closeSync(fd); }
}

/** The keychain stub, the boot-volume logs target and the fixture-first login PATH, without consent or an owner. */
export function seedSandboxEnvironment(id: string): void {
  const state = lease(id);
  // The service must find the sandbox keychain stub, never /usr/bin/security.
  const bin = join(dirname(state.root), "app-update", "bin"), stub = join(bin, "security");
  mkdirSync(bin, { recursive: true, mode: 0o700 });
  if (!existsSync(stub)) { copyFileSync(join(dirname(state.root), "bin", "security"), stub); chmodSync(stub, 0o755); }
  // launchd cannot open a job's StandardOutPath on an external volume (the job exits 78,
  // EX_CONFIG, with no log), and `service install` always logs to PACER_HOME/logs. The release
  // home is on the boot volume, so a sandbox on another volume gets a boot-volume logs target.
  // Prefer PACER_LIVE_ROOT on the boot volume (docs/testing/live-validation.md).
  const logs = join(state.pacerHome, "logs");
  if (!lstatExists(logs) && statSync(state.pacerHome).dev !== statSync(homedir()).dev) {
    const target = `/private/tmp/pacer-live-${state.nonce}-logs`;
    mkdirSync(target, { recursive: true, mode: 0o700 });
    symlinkSync(target, logs);
  }
  // The desktop registers the service with its login shell's PATH (`zsh -l`, HOME = the
  // sandbox), which would put the user's own agents (Homebrew codex) ahead of the fixture bin:
  // a resumed agent would then be the real one. The sandbox profile puts the fixture bin first.
  const profile = join(state.pacerHome, ".zprofile");
  if (!existsSync(profile)) writeFileSync(profile, `export PATH='${bin}':"$PATH"\n`, { mode: 0o600 });
}

/**
 * Takeover setup (ADR 0036): a service registered to another executable under the lease's
 * label. The "other CLI" is a copy of A's bundled CLI outside the bundle, at
 * `ota/foreign/pacer` (it carries the same compiled lease, so it can only serve this
 * sandbox). The lease home's terminal command `~/.local/bin/pacer` becomes a second plain
 * copy, so a takeover has a command to back up. `owner` is the recorded owner: `cli` names
 * the foreign copy, `none` writes no owner.json. `keep` records the consent's "Keep mine".
 */
export async function plantForeignService(id: string, owner: "cli" | "none", keep = false): Promise<string> {
  const session = loadSession(id), state = lease(id);
  if (ownPid(session, "desktop")) throw Error("Stop the fixture desktop first");
  if (existsSync(join(state.pacerHome, "owner.json"))) throw Error("owner.json already exists; plant on a fresh lease home");
  const bundled = join(state.currentApp, "Contents/Resources/pacer");
  const foreign = insideSandbox(join(state.root, "foreign", "pacer"), session.root, "the foreign CLI");
  mkdirSync(dirname(foreign), { recursive: true, mode: 0o700 });
  if (!existsSync(foreign)) { copyFileSync(bundled, foreign); chmodSync(foreign, 0o755); }
  const bin = join(state.pacerHome, ".local/bin"), command = join(bin, "pacer");
  // The lease home's own terminal command, never the user's.
  assertNotRealInstall(command, "plant a foreign terminal command");
  assertNotRealInstall(state.pacerHome, "plant a foreign service");
  mkdirSync(bin, { recursive: true, mode: 0o700 });
  if (!lstatExists(command)) { copyFileSync(bundled, command); chmodSync(command, 0o755); }
  // Consent exists (a CLI user who later installed the app); "Keep mine" when asked.
  const dir = join(state.pacerHome, "Library/Application Support/dev.pacer.desktop.fixture"), consent = join(dir, "consent.json");
  mkdirSync(dir, { recursive: true, mode: 0o700 });
  if (!existsSync(consent)) writeFileSync(consent, JSON.stringify({ at: new Date().toISOString().replace(/\.\d{3}Z$/, "Z"), path: false, keep }), { mode: 0o600, flag: "wx" });
  seedSandboxEnvironment(id);
  if (owner === "cli") writeOwner(state.pacerHome, "cli", foreign);
  const env = { ...appEnvironment(id), PACER_BIN: foreign };
  const run = Bun.spawnSync([foreign, "service", "install"], { env, stdout: "pipe", stderr: "pipe", cwd: state.pacerHome });
  const out = run.stdout.toString() + run.stderr.toString();
  if (run.exitCode !== 0) throw Error(`foreign service install failed (${run.exitCode}): ${out.slice(-2000)}`);
  record(session, { kind: "note", surface: "harness", text: `Planted a service registered to ${foreign} (owner ${owner}, keep ${keep})` });
  return out;
}

const pidFile = (session: Pick<Session, "root">, name: string) => join(session.root, "app-update", `${name}.pid`);
function alive(pid: number): boolean { try { process.kill(pid, 0); return true; } catch { return false; } }
function ownPid(session: Pick<Session, "root">, name: string): number | null {
  try { const pid = Number(readFileSync(pidFile(session, name), "utf8")); return pid > 0 && alive(pid) ? pid : null; } catch { return null; }
}

/** Starts the loopback feed server for the compiled feed port. */
export function serveFeed(id: string): number {
  const session = loadSession(id), ledger = readLedger(session);
  const running = ownPid(session, "feed"); if (running) return running;
  const log = join(session.root, "app-update", "feed.log");
  const child = Bun.spawn([process.execPath, join(checkout, "scripts/live/app-update-feed.ts"), ledger.feedDir, String(ledger.feedPort), log], { stdin: "ignore", stdout: "ignore", stderr: "ignore", detached: true } as never);
  child.unref(); writeFileSync(pidFile(session, "feed"), String(child.pid));
  return child.pid;
}

/** Launches the installed fixture app with the lease environment. */
export function launchApp(id: string, extraPath?: string, options: { pacerBin?: boolean } = {}): number {
  const session = loadSession(id), state = lease(id);
  const running = ownPid(session, "desktop"); if (running) throw Error(`Fixture desktop ${running} is still running`);
  const logPath = join(session.root, "app-update", `desktop-stdout-${Date.now()}.log`), log = openSync(logPath, "a", 0o600);
  try {
    // Without PACER_BIN, as a Finder launch: the takeover offer is only made then.
    const env = appEnvironment(id, extraPath); if (options.pacerBin === false) delete env.PACER_BIN;
    const child = Bun.spawn([join(state.currentApp, "Contents/MacOS/pacer")], { env, stdin: "ignore", stdout: log, stderr: log, detached: true } as never);
    child.unref(); writeFileSync(pidFile(session, "desktop"), String(child.pid));
    record(session, { kind: "note", surface: "native Desktop", text: `Launched fixture desktop pid ${child.pid}` });
    return child.pid;
  } finally { closeSync(log); }
}

/** Stops only the processes this module started (feed server, desktop recorded by pid). */
export function stopOwned(id: string): string[] {
  const session = loadSession(id), stopped: string[] = [];
  for (const name of ["feed", "desktop"]) {
    const pid = ownPid(session, name);
    if (pid) { try { process.kill(pid, "SIGTERM"); stopped.push(`${name}:${pid}`); } catch { /* gone */ } }
  }
  // A relaunched desktop has a new pid; it is still this lease's executable.
  const shell = join(lease(id).currentApp, "Contents/MacOS/pacer");
  const found = Bun.spawnSync(["/usr/bin/pgrep", "-f", shell], { stdout: "pipe" }).stdout.toString().trim().split("\n").filter(Boolean);
  for (const pid of found) { try { process.kill(Number(pid), "SIGTERM"); stopped.push(`desktop:${pid}`); } catch { /* gone */ } }
  return stopped;
}

/** Puts A back as the installed app (between scenarios); the desktop must not be running. */
export function resetInstalledApp(id: string): void {
  // The raw lease record, as `lease` reads it.
  const session = loadSession(id), state = JSON.parse(readFileSync(join(session.root, "ota", "record.json"), "utf8")) as { currentApp: string; sources: { path: string }[] };
  const currentApp = insideSandbox(state.currentApp, session.root, "the installed fixture app");
  if (currentApp !== join(session.root, "ota", "current.app")) throw Error("The lease's installed app is not ota/current.app");
  // A relaunched desktop has a new pid, so look for this lease's executable too, as stopOwned does.
  const running = Bun.spawnSync(["/usr/bin/pgrep", "-f", join(currentApp, "Contents/MacOS/pacer")], { stdout: "pipe" }).stdout.toString().trim();
  if (ownPid(session, "desktop") || running) throw Error("Stop the fixture desktop first");
  rmSync(currentApp, { recursive: true, force: true });
  cpSync(state.sources[0].path, currentApp, { recursive: true, verbatimSymlinks: true, errorOnExist: true });
  record(session, { kind: "note", surface: "harness", text: "Reset current.app to A (0.2.3)" });
}

export function lstatExists(path: string): boolean { try { lstatSync(path); return true; } catch { return false; } }

/** One evidence snapshot: app version, service registration and health, recent log lines. */
export async function observe(id: string, label: string): Promise<string> {
  const session = loadSession(id), state = lease(id);
  const sh = (argv: string[]) => { const r = Bun.spawnSync(argv, { stdout: "pipe", stderr: "pipe" }); return (r.stdout.toString() + r.stderr.toString()).trim(); };
  const uid = process.getuid!();
  let health = "unreachable";
  try { const r = await fetch(`http://127.0.0.1:${state.innerPort}/health`, { signal: AbortSignal.timeout(3000) }); health = `${r.status} ${(await r.text()).slice(0, 400)}`; } catch (error) { health = `unreachable: ${(error as Error).message}`; }
  const tail = (path: string, n: number) => existsSync(path) ? readFileSync(path, "utf8").split("\n").slice(-n).join("\n") : "(missing)";
  const desktopLog = join(state.pacerHome, "Library/Logs/pacer/desktop.log");
  const text = [
    `# ${label} at ${new Date().toISOString()}`,
    `app version: ${sh([join(state.currentApp, "Contents/MacOS/pacer"), "--version"])}`,
    `cli version: ${sh([join(state.currentApp, "Contents/Resources/pacer"), "--version"])}`,
    `desktop processes:\n${sh(["/bin/sh", "-c", `ps -axo pid,ppid,lstart,command | grep -F '${state.root}' | grep -v grep || true`])}`,
    `health ${state.innerPort}: ${health}`,
    `launchctl print gui/${uid}/${state.serviceLabel}:\n${sh(["/bin/launchctl", "print", `gui/${uid}/${state.serviceLabel}`]).split("\n").filter(line => /state =|pid =|program =|last exit|runs =|path =/.test(line)).join("\n")}`,
    `old updater state: ${sh(["/bin/sh", "-c", `ls -la '${join(state.pacerHome, "desktop-updates")}' '${join(state.pacerHome, "desktop-updates/native")}' 2>&1 || true`])}`,
    `feed log:\n${tail(join(session.root, "app-update/feed.log"), 15)}`,
    `desktop.log (update/lifecycle lines):\n${existsSync(desktopLog) ? readFileSync(desktopLog, "utf8").split("\n").filter(line => /pacer update|desktop starting|service|removed old|paused|resumed|relaunch|refus/i.test(line)).slice(-40).join("\n") : "(missing)"}`,
    `serve.log (tail):\n${tail(join(state.pacerHome, "logs/serve.log"), 25)}`,
  ].join("\n\n") + "\n";
  const out = join(session.root, "app-update", "observations.md");
  writeFileSync(out, (existsSync(out) ? readFileSync(out, "utf8") : "") + text + "\n");
  return text;
}
