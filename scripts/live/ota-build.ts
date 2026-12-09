/** Explicit native fixture builder. No production credential or service-manager path. */
import { chmodSync, constants, copyFileSync, cpSync, existsSync, lstatSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, realpathSync, renameSync, rmSync, statSync, symlinkSync, writeFileSync } from "node:fs";
import { createHash, randomBytes } from "node:crypto";
import { dirname, join, relative, resolve } from "node:path";
import { homedir } from "node:os";
import { checkout, liveRoot } from "./core";
import { finishOtaBuild, otaFixturePolicy, readOtaRecord, reserveOtaBuild, initialLayoutSchema, baselineProcessTypeSchema, type InitialLayout, type BaselineProcessType } from "./ota";
import { compileCommand, frontDoorBuildCommand, frontDoorBuildEnvironment, rustTarget, writeRelease } from "../release/build";
import { stageDesktopPackage, verifyDesktopExecutable } from "../release/desktop";
import { desktopAssetName, digest, verifyUpdateSignature, type DesktopArch } from "../release/desktop-feed";
import { inspectDesktopArchive } from "../release/desktop-verify";
import { assetFile, companionFile, hostTarget } from "../../src/update/manifest";
import { parsePlistDictionary } from "../../src/service";
import { parseNativeFixture, type NativeFixture } from "../../src/update/desktop/native-fixture";
import { FIXTURE_IDENTIFIERS, RELEASE_IDENTIFIERS } from "../../src/update/desktop/bundle-identity";
import { overlayPublishedBaseline } from "./ota-baseline-request-stages";
import { assertExternalCargoTargetIdentity, validateExternalCargoTarget } from "./ota-external-cargo-target";

export const PUBLISHED_BRIDGE_SOURCE = "9205c94ce0b32efd797e4892e56cdc374de01212";
const sourceRoots = new Set(["src", "app", "desktop", "plugins", "packages", "scripts", "package.json", "bun.lock", "bunfig.toml", "tsconfig.json", "Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "crates", "xtask", ".cargo"]);
function selectedSource(path: string): boolean {
  const parts = path.split("/");
  return sourceRoots.has(parts[0]!) && !parts.some((name, index) =>
    name === ".." || name === "." || !name || name.startsWith(".") && !(index === 0 && name === ".cargo")
    || ["node_modules", "target", "dist"].includes(name))
    && !path.startsWith("desktop/src-tauri/binaries/") && path !== "desktop/src-tauri/binaries"
    && (parts[0] !== ".cargo" || path === ".cargo" || path === ".cargo/config.toml");
}
const versions = ["0.2.3", "0.2.4"] as const;
// 0.2.5 is the app-update harness's third release (C), built outside the lease; `live ota` builds `versions` only.
const allowedVersions: readonly string[] = [...versions, "0.2.5"];
function fixtureVersion(version: string): void { if (!allowedVersions.includes(version)) throw Error("Unsupported fixture version"); }
export function fixtureCompileCommand(root: string, outfile: string, version: string, policy: NativeFixture): string[] {
  fixtureVersion(version); parseNativeFixture(JSON.stringify(policy));
  const target = hostTarget();
  if (!target || target.os !== "darwin") throw Error("Native OTA fixtures require macOS");
  return [...compileCommand({ root, outfile, version, target }), "--define", `PACER_BUILD_OTA_FIXTURE=${JSON.stringify(JSON.stringify(policy))}`];
}
export function fixtureBuildEnvironment(home: string, publicKey: string, policy: NativeFixture, inherited: Record<string, string | undefined> = process.env): Record<string, string | undefined> {
  // The app's own updater (ADR 0034) must never read the production feed from a fixture: a dead
  // loopback feed by default; `live app-update` replaces it with its feed server.
  const feed = inherited.PACER_LIVE_OTA_UPDATE_FEED;
  if (feed !== undefined && !/^http:\/\/127\.0\.0\.1:\d{2,5}\/$/.test(feed)) throw Error("PACER_LIVE_OTA_UPDATE_FEED must be http://127.0.0.1:<port>/");
  return { PACER_UPDATE_FIXTURE_FEED: feed ?? "http://127.0.0.1:9/", PATH: inherited.PATH, HOME: home, CI: "true", COPYFILE_DISABLE: "1", CARGO_NET_OFFLINE: "true", RUSTC_WRAPPER: "", CARGO_BUILD_RUSTC_WRAPPER: "", CARGO_HOME: inherited.CARGO_HOME ?? join(inherited.HOME ?? homedir(), ".cargo"), RUSTUP_HOME: inherited.RUSTUP_HOME ?? join(inherited.HOME ?? homedir(), ".rustup"), PACER_OTA_PUBLIC_KEY: publicKey, PACER_OTA_FIXTURE_POLICY: JSON.stringify(policy) };
}
/** The sandbox root holding a reserved path: `<source>/.work/live` or the PACER_LIVE_ROOT override. */
function sandboxBase(source: string, destination: string, reserved: RegExp): string | null {
  for (const base of [join(source, ".work/live"), liveRoot]) if (reserved.test(relative(base, destination))) return base;
  return null;
}
/** Snapshot source only. Symlinks are limited to readonly dependency lookup roots after copying. */
export function copyFixtureSource(source: string, destination: string, version: string): void {
  fixtureVersion(version); source = realpathSync(source); destination = resolve(destination);
  const reserved = /^[a-zA-Z0-9_-]+\/ota\/build\/(?:(baseline|candidate|third)\/source|diagnostics\/source(?:-[234])?)$/;
  const base = sandboxBase(source, destination, reserved);
  if (!base || existsSync(destination)) throw Error("Fixture source destination is not a fresh reserved build path");
  for (let parent = dirname(destination); parent !== base; parent = dirname(parent)) if (existsSync(parent) && realpathSync(parent) !== parent) throw Error("Fixture refuses symlinked build parents");
  mkdirSync(dirname(destination), { recursive: true, mode: 0o700 });

  const filter = (path: string) => {
    if (!selectedSource(relative(source, path))) return false;
    if (lstatSync(path).isSymbolicLink()) throw Error("Fixture source snapshot refuses symlinks");
    return true;
  };
  mkdirSync(destination, { mode: 0o700 });
  for (const name of readdirSync(source)) if (filter(join(source, name))) cpSync(join(source, name), join(destination, name), { recursive: true, dereference: false, filter });
  rewriteFixtureVersion(destination, version);
  linkFixtureDependencies(source, destination);
}
function linkFixtureDependencies(source: string, destination: string): void {
  for (const path of ["node_modules", "desktop/node_modules"]) if (existsSync(join(source, path))) symlinkSync(realpathSync(join(source, path)), join(destination, path));
}
function rewriteFixtureVersion(destination: string, version: string): void {
  // Fixtures always run at the synthetic baseline/candidate versions; the checkout's own
  // version only has to be one stable version shared by every package identity.
  const current = JSON.parse(readFileSync(join(destination, "package.json"), "utf8")).version;
  if (typeof current !== "string" || !/^\d+\.\d+\.\d+$/.test(current)) throw Error("Fixture source version is not a stable release version");
  const escaped = current.replaceAll(".", "\\.");
  for (const path of ["package.json", "desktop/src-tauri/tauri.conf.json"]) {
    const file = join(destination, path), value = JSON.parse(readFileSync(file, "utf8"));
    if (value.version !== current) throw Error("Fixture source baseline version changed");
    value.version = version;
    if (path === "desktop/src-tauri/tauri.conf.json") {
      if (value.plugins) delete value.plugins["deep-link"];
      // Fixture apps run beside the user's app under their own identifier and config folder.
      if (value.identifier !== undefined && value.identifier !== RELEASE_IDENTIFIERS.desktop) throw Error("Fixture source desktop identifier changed");
      value.identifier = FIXTURE_IDENTIFIERS.desktop;
    }
    writeFileSync(file, JSON.stringify(value, null, 2) + "\n");
  }
  for (const name of ["Cargo.toml", "Cargo.lock"]) {
    const file = join(destination, "desktop/src-tauri", name), text = readFileSync(file, "utf8");
    const pattern = name === "Cargo.toml" ? /(^\[package\]\s*\n)([^]*?)(?=^\[|$(?![^]))/gm : /(^\[\[package\]\]\s*\n)([^]*?)(?=^\[\[|$(?![^]))/gm;
    let count = 0;
    let next = text.replace(pattern, (all, header: string, body: string) => {
      if (!/^name = "pacer-desktop"$/m.test(body)) return all;
      const pinned = new RegExp(`^version = "${escaped}"$`, "m");
      if (!pinned.test(body)) throw Error("Fixture native baseline changed");
      count++; return header + body.replace(pinned, `version = "${version}"`);
    });
    if (count !== 1) throw Error("Fixture native package identity missing");
    // The copied crate lives beneath the checkout's workspace, but its copied
    // path is not covered by that workspace's desktop exclusion. Stop Cargo's
    // ancestor search here without changing the production manifest/workspace.
    if (name === "Cargo.toml" && !/^\[workspace\]\s*(?:#.*)?$/m.test(next)) next += "\n[workspace]\n";
    writeFileSync(file, next);
  }
}
/**
 * The published bridge predates fixture identifiers and hard-codes the release ones. Its snapshot
 * uses the fixture set so both fixture versions trust each other and never the user's app.
 * Exact per-file counts fail closed if the fixed tree differs. Escaped and other literals stay.
 */
export const PUBLISHED_BRIDGE_IDENTIFIER_REWRITES: readonly (readonly [string, number])[] = [
  ["desktop/src-tauri/src/bin/pacer-update-helper.rs", 1],
  ["desktop/src-tauri/src/main.rs", 1],
  ["desktop/src-tauri/src/ota/platform.rs", 2],
  ["desktop/src-tauri/src/ota/platform_adoption.rs", 2],
  ["desktop/src-tauri/src/ota/trust.rs", 4],
  ["desktop/src-tauri/src/ota/updater.rs", 3],
  ["desktop/src-tauri/src/ota/wire.rs", 1],
  ["desktop/src-tauri/src/packaging.rs", 3],
  ["src/cli.ts", 1],
  ["src/commands/open.ts", 1],
  ["src/update/desktop/adapter.ts", 2],
  ["src/update/desktop/adoption-state.ts", 1],
  ["src/update/desktop/identity.ts", 1],
  ["src/update/desktop/native-os.ts", 4],
];
const RELEASE_IDENTIFIER_LITERAL = /"dev\.pacer\.(?:desktop(?:\.native-shim|\.update-helper)?|cli)"/g;
const FIXTURE_IDENTIFIER_LITERAL: Record<string, string> = {
  [`"${RELEASE_IDENTIFIERS.desktop}"`]: `"${FIXTURE_IDENTIFIERS.desktop}"`,
  [`"${RELEASE_IDENTIFIERS.cli}"`]: `"${FIXTURE_IDENTIFIERS.cli}"`,
  [`"${RELEASE_IDENTIFIERS.nativeShim}"`]: `"${FIXTURE_IDENTIFIERS.nativeShim}"`,
  [`"${RELEASE_IDENTIFIERS.helper}"`]: `"${FIXTURE_IDENTIFIERS.helper}"`,
};
export function rewritePublishedBridgeIdentifiers(destination: string): void {
  for (const [path, expected] of PUBLISHED_BRIDGE_IDENTIFIER_REWRITES) {
    const file = join(destination, path), text = readFileSync(file, "utf8");
    let count = 0;
    const next = text.replace(RELEASE_IDENTIFIER_LITERAL, literal => { count++; return FIXTURE_IDENTIFIER_LITERAL[literal]!; });
    if (count !== expected) throw Error(`Published bridge identifiers changed in ${path}`);
    writeFileSync(file, next);
  }
}
/** Fixed published Git tree, never an arbitrary caller-selected ref or worktree. */
export function assertPublishedBridgeTree(text: string): string[] {
  const paths: string[] = [];
  for (const entry of text.split("\0").filter(Boolean)) {
    const match = /^(\d{6}) (blob|commit) [a-f0-9]{40}\t([^]*)$/.exec(entry);
    if (!match) throw Error("Malformed published bridge tree");
    const path = match[3]!;
    if (path.startsWith("/") || path.split("/").some(name => name === ".." || name === "." || !name)) throw Error("Unsafe published bridge path");
    if (!selectedSource(path)) continue;
    if (!["100644", "100755"].includes(match[1]!) || match[2] !== "blob") throw Error("Published bridge source refuses symlinks and submodules");
    paths.push(path);
  }
  return paths;
}
/** Released tags a fixture may use as the old app instead of the published bridge (S8 of the ADR 0034 validation). */
export const RELEASED_BASELINE_TAGS = ["v0.22.0", "v0.22.1"] as const;
async function snapshotPublishedBridge(destination: string, run: (argv: string[], cwd?: string) => Promise<string>, releasedTag?: string): Promise<string> {
  if (releasedTag !== undefined && !(RELEASED_BASELINE_TAGS as readonly string[]).includes(releasedTag)) throw Error("Unsupported released baseline tag");
  const ref = releasedTag ? (await run(["git", "rev-parse", "--verify", `refs/tags/${releasedTag}^{commit}`], checkout)).trim() : PUBLISHED_BRIDGE_SOURCE;
  if (!/^[a-f0-9]{40}$/.test(ref)) throw Error("Released baseline tag did not resolve to a commit");
  const base = sandboxBase(checkout, destination, /^[a-zA-Z0-9_-]+\/ota\/build\/baseline\/source$/);
  if (!base || existsSync(destination)) throw Error("Published bridge needs a fresh reserved baseline path");
  for (let parent = dirname(destination); parent !== base; parent = dirname(parent)) {
    if (existsSync(parent) && realpathSync(parent) !== parent) throw Error("Published bridge refuses redirected parents");
  }
  const tree = await run(["git", "ls-tree", "-rz", "--full-tree", ref], checkout);
  const files = assertPublishedBridgeTree(tree);
  if (!["package.json", "src/cli.ts", "desktop/src-tauri/Cargo.toml"].every(path => files.includes(path))) throw Error("Published bridge source is incomplete");
  mkdirSync(dirname(destination), { recursive: true, mode: 0o700 });
  const archive = join(dirname(destination), "published-bridge-source.tar");
  if (existsSync(archive)) throw Error("Published bridge archive already exists");
  // Exact validated file paths avoid including unselected hidden data/sidecars.
  await run(["git", "archive", "--format=tar", `--output=${archive}`, ref, "--", ...files], checkout);
  mkdirSync(destination, { mode: 0o700 });
  await run(["/usr/bin/tar", "-xf", archive, "--no-same-owner", "--no-same-permissions", "-C", destination]);
  rmSync(archive);
  rewriteFixtureVersion(destination, "0.2.3");
  // A released tag already carries the current identifiers; rewriteFixtureVersion set the fixture one.
  if (!releasedTag) rewritePublishedBridgeIdentifiers(destination);
  linkFixtureDependencies(checkout, destination);
  return ref;
}
/** Explicit certificate lease pins only; ambient build or runtime options never supply trust. */
export function fixtureFrontDoorBuild(root: string, targetDir: string, version: string, policy: NativeFixture,
  inherited: Record<string, string | undefined> = process.env): { argv: string[]; env: NodeJS.ProcessEnv } {
  fixtureVersion(version); parseNativeFixture(JSON.stringify(policy));
  const target = hostTarget();
  if (!target || target.os !== "darwin" || version !== "0.2.4" || !policy.signingCertSha1) throw Error("Paired fixture requires the candidate certificate lease");
  const clean = fixtureBuildEnvironment(inherited.HOME ?? "", inherited.PACER_OTA_PUBLIC_KEY ?? "", policy, inherited);
  return { argv: frontDoorBuildCommand(target), env: { ...frontDoorBuildEnvironment({ root, target, version, outfile: "", desktopTrust: { signingCertSha1: policy.signingCertSha1 } }, clean), PACER_BUILD_DESKTOP_FIXTURE: "1", CARGO_TARGET_DIR: targetDir } };
}
export function fixturePairedFrontDoorTarget(directory: string, externalTarget?: string): string {
  return externalTarget ? join(externalTarget, "front-door") : join(directory, "rust-target");
}
function stageFixtureSidecars(source: string, release: string, paired: boolean): void {
  const target = hostTarget();
  if (!target || target.os !== "darwin") throw Error("Unsupported fixture sidecar target");
  const directory = join(source, "desktop/src-tauri/binaries");
  mkdirSync(directory, { recursive: true, mode: 0o700 });
  for (const [name, file] of [["pacer", assetFile(target)], ...(paired ? [["pacer-core", companionFile(target)]] : [])]) {
    const from = join(release, file!), to = join(directory, `${name}-${rustTarget(target)}`);
    if (existsSync(to) || lstatSync(from).isSymbolicLink()) throw Error("Fixture refuses stale or redirected sidecars");
    copyFileSync(from, to, constants.COPYFILE_EXCL); chmodSync(to, 0o755);
  }
}
export function fixtureFeed(arch: DesktopArch, archive: Buffer, signature: string): string {
  if (!["aarch64", "x86_64"].includes(arch) || signature.length > 8192) throw Error("Invalid host fixture feed");
  const version = "0.2.4", name = desktopAssetName(version, arch);
  return JSON.stringify({ schema: 1, version, notes: "Disposable native OTA validation fixture", pub_date: new Date().toISOString(), platforms: {
    [`darwin-${arch}`]: { url: `https://github.com/lamtuanvu/pacer/releases/download/v${version}/${name}`, signature, sha256: digest(archive), bundleId: FIXTURE_IDENTIFIERS.desktop, protocolMajors: [3], admissionProtocol: 1, rollbackCompatible: true },
  } }, null, 2) + "\n";
}

export function assertFixtureBundlePlist(text: string): void {
  const value = parsePlistDictionary(text);
  if (value.CFBundleIdentifier !== FIXTURE_IDENTIFIERS.desktop || Object.hasOwn(value, "CFBundleURLTypes")) throw Error("Fixture bundle must not register production URL handling");
}

/** Every compiled fixture component reports a fixture identifier; a release one means a release-identity build. */
export function assertFixtureCompiledBundleId(identity: { role?: unknown; bundleId?: unknown }): void {
  const expected = identity.role === "cli" ? FIXTURE_IDENTIFIERS.cli
    : identity.role === "desktop" || identity.role === "update-helper" ? FIXTURE_IDENTIFIERS.desktop : null;
  if (!expected || identity.bundleId !== expected) throw Error("Fixture compiled identity has a release bundle identifier");
}

export function assertFixtureTransport(value: unknown, version: string, arch: DesktopArch): void {
  const receipt = value as Record<string, unknown> | null;
  if (!receipt || receipt.schema !== 1 || receipt.role !== "cli" || receipt.version !== version || receipt.arch !== arch || receipt.nativeTransportAbi !== 1 || receipt.transport !== "unix-audit-token" || receipt.verified !== true) throw Error("Fixture signed native transport validation failed");
}

export type FixtureSigner = { sha1: string; keychain: string; password?: string };
/** Sign nested native code before sealing the app envelope. A refusal stops the sequence. */
export async function signFixtureBundle(app: string, entitlement: string, run: (argv: string[]) => Promise<string>, signer?: FixtureSigner): Promise<void> {
  const resources = join(app, "Contents/Resources"), core = join(resources, "pacer-core"), permission = join(app, "Contents/MacOS/pacer-permission-setup");
  const paired = existsSync(core);
  for (const file of [core, permission]) if (existsSync(file)) {
    const stat = lstatSync(file);
    if (!stat.isFile() || stat.isSymbolicLink() || !(stat.mode & 0o111)) throw Error("Fixture nested executable must be regular and executable");
  }
  const identity = signer ? ["--sign", signer.sha1, "--keychain", signer.keychain, "--timestamp=none"] : ["--sign", "-"];
  // Sleep or a long build can relock the keychain; codesign then reports an internal error.
  if (signer?.password) await run(["/usr/bin/security", "unlock-keychain", "-p", signer.password, signer.keychain]);
  for (const [file, identifier, extra] of [
    [join(app, "Contents/Frameworks/libpacer-native.dylib"), FIXTURE_IDENTIFIERS.nativeShim, []],
    ...(paired ? [[core, FIXTURE_IDENTIFIERS.cli, signer ? [] : ["--entitlements", entitlement]] as const] : []),
    [join(resources, "pacer"), FIXTURE_IDENTIFIERS.cli, signer || paired ? [] : ["--entitlements", entitlement]],
    [join(resources, "pacer-update-helper"), FIXTURE_IDENTIFIERS.helper, []],
    ...(existsSync(permission) ? [[permission, "dev.pacer.permission-setup", []] as const] : []),
    [app, FIXTURE_IDENTIFIERS.desktop, []],
  ] as const) await run(["/usr/bin/codesign", "--force", ...identity, "--identifier", identifier, ...extra, file]);
  await run(["/usr/bin/codesign", "--verify", "--deep", "--strict", app]);
}
/** Disposable code-signing identity in a private keychain; it mirrors an interim release certificate. */
async function createFixtureSigner(directory: string, run: (argv: string[], cwd?: string, quiet?: boolean) => Promise<string>): Promise<FixtureSigner> {
  const p = (name: string) => join(directory, name), keychain = p("fixture-signer.keychain-db"), password = randomBytes(16).toString("hex");
  writeFileSync(p("signer.cnf"), "[req]\ndistinguished_name=dn\nx509_extensions=ext\nprompt=no\n[dn]\nCN=pacer live fixture signing\n[ext]\nbasicConstraints=critical,CA:false\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=critical,codeSigning\n", { mode: 0o600 });
  await run(["/usr/bin/openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "7", "-keyout", p("signer.key"), "-out", p("signer.pem"), "-config", p("signer.cnf")], directory, true);
  await run(["/usr/bin/openssl", "pkcs12", "-export", "-inkey", p("signer.key"), "-in", p("signer.pem"), "-out", p("signer.p12"), "-passout", `pass:${password}`], directory, true);
  await run(["/usr/bin/security", "create-keychain", "-p", password, keychain], directory, true);
  // A new keychain locks after five idle minutes; a slow build reaches signing later than that.
  await run(["/usr/bin/security", "set-keychain-settings", "-t", "21600", keychain], directory, true);
  await run(["/usr/bin/security", "unlock-keychain", "-p", password, keychain], directory, true);
  await run(["/usr/bin/security", "import", p("signer.p12"), "-k", keychain, "-P", password, "-T", "/usr/bin/codesign"], directory, true);
  await run(["/usr/bin/security", "set-key-partition-list", "-S", "apple-tool:,apple:", "-s", "-k", password, keychain], directory, true);
  const sha1 = (await run(["/usr/bin/openssl", "x509", "-noout", "-fingerprint", "-sha1", "-in", p("signer.pem")], directory, true)).trim().split("=").at(-1)!.replaceAll(":", "").toUpperCase();
  if (!/^[0-9A-F]{40}$/.test(sha1)) throw Error("Fixture signer fingerprint unavailable");
  return { sha1, keychain, password };
}

/** This entry point accepts only a harness session ID. All commands, versions and outputs are fixed. */
export async function buildOtaFixtures(id: string, signerMode: "adhoc" | "cert" = "adhoc", initialLayout: InitialLayout = "bridge", oldServiceChoice = false, baselineProcessType: BaselineProcessType = "Background", baselineRequestStages = false, cargoTargetDir?: string, baselineTag?: string): Promise<void> {
  initialLayout = initialLayoutSchema.parse(initialLayout);
  baselineProcessType = baselineProcessTypeSchema.parse(baselineProcessType);
  if (oldServiceChoice && initialLayout !== "paired") throw Error("Fixture old-service choice requires paired layout");
  if (baselineProcessType === "Standard" && initialLayout !== "paired") throw Error("Standard baseline requires paired layout");
  if (oldServiceChoice && baselineProcessType === "Standard" && !baselineRequestStages) throw Error("Fixture Standard old-service choice requires paired Standard request stages");
  if (baselineRequestStages && (baselineProcessType !== "Standard" || initialLayout !== "paired")) throw Error("Baseline request stages require paired Standard layout");
  if (baselineTag !== undefined && (initialLayout !== "bridge" || !(RELEASED_BASELINE_TAGS as readonly string[]).includes(baselineTag))) throw Error("A released baseline tag requires the bridge layout and a supported tag");
  // The bridge layout may also build into an external target, so a sandbox on the boot volume
  // (PACER_LIVE_ROOT) keeps Cargo's output on another disk.
  if (cargoTargetDir && !baselineRequestStages && initialLayout !== "bridge") throw Error("External Cargo target requires baseline request stages");
  if (process.platform !== "darwin") throw Error("Native fixtures require macOS");
  if (signerMode !== "cert") throw Error("Old-bridge to paired native OTA requires --signer cert");
  const target = hostTarget(); if (!target || target.os !== "darwin") throw Error("Unsupported fixture host");
  // macOS Intel (x86_64) is temporarily not built for release (see DESKTOP_ARCHES); fixtures track aarch64.
  const arch: DesktopArch = "aarch64";
  // Guard the lease before even invoking the disposable signer. No fixture can replace an existing record.
  const { loadSession } = await import("./core");
  const session = loadSession(id), root = join(session.root, "ota");
  if (existsSync(root) || realpathSync(session.root) !== session.root || session.seed || session.stopped || !session.innerPort) throw Error("Fixture requires a fresh unseeded live sandbox");
  const externalTarget = cargoTargetDir ? validateExternalCargoTarget(cargoTargetDir, id, statSync(session.root).dev) : null;
  for (const path of [liveRoot, session.root, join(session.root, "home"), join(session.root, "evidence")]) {
    const stat = lstatSync(path); if (!stat.isDirectory() || stat.isSymbolicLink() || stat.uid !== process.getuid?.() || stat.mode & 0o077 || realpathSync(path) !== path) throw Error("Fixture requires private canonical ownership");
  }
  const temporary = mkdtempSync(join(session.root, ".ota-key-")); chmodSync(temporary, 0o700);
  const cli = join(checkout, "desktop/node_modules/@tauri-apps/cli/tauri.js"), key = join(temporary, "fixture.key");
  let environment: Record<string, string | undefined> = { PATH: process.env.PATH, HOME: temporary, CI: "true", COPYFILE_DISABLE: "1" };
  let signer: FixtureSigner | undefined;
  async function run(argv: string[], cwd = checkout, quiet = false, buildEnvironment = environment): Promise<string> {
    if (externalTarget) assertExternalCargoTargetIdentity(externalTarget);
    const child = Bun.spawn(argv, { cwd, stdin: "ignore", stdout: "pipe", stderr: "pipe", env: buildEnvironment });
    const [code, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
    if (externalTarget) assertExternalCargoTargetIdentity(externalTarget);
    if (!quiet) process.stderr.write(stderr);
    if (code !== 0) throw Error(`Fixture command failed: ${argv[0]} ${argv[1]} (exit ${code})`);
    return stdout;
  }
  try {
    if ((await run([process.execPath, cli, "--version"], checkout, true)).trim() !== "tauri-cli 2.12.3") throw Error("Pinned Tauri signer is unavailable");
    await run([process.execPath, cli, "signer", "generate", "--ci", "--password", "disposable-fixture", "--write-keys", key], checkout, true);
    chmodSync(key, 0o600);
    // The certificate pin is compiled into the lease, so its identity must exist before any build.
    signer = signerMode === "cert" ? await createFixtureSigner(temporary, run) : undefined;
    const publicKey = readFileSync(key + ".pub", "utf8").trim(), state = reserveOtaBuild(id, arch, digest(Buffer.from(publicKey)), {}, signer?.sha1, initialLayout, oldServiceChoice, baselineProcessType), policy = otaFixturePolicy(state);
    const build = state.nativeFixture!.buildRoot, home = join(build, "home"), targetDir = externalTarget?.path ?? join(build, "target"); mkdirSync(home, { mode: 0o700 });
    // An optional local Cargo seed avoids recompiling unchanged dependencies.
    // Each build receives an independent copy; Cargo rechecks source/env inputs,
    // and the normal signature + compiled-lease checks still gate every bundle.
    const cache = join(checkout, ".work/cache/desktop-ota-target");
    if (!externalTarget && existsSync(cache)) {
      for (const path of [join(checkout, ".work"), dirname(cache), cache]) {
        const stat = lstatSync(path);
        if (!stat.isDirectory() || stat.isSymbolicLink() || stat.uid !== process.getuid?.() || stat.mode & 0o077 || realpathSync(path) !== path) throw Error("Fixture Cargo cache must be private and canonical");
      }
      cpSync(cache, targetDir, { recursive: true, dereference: false, preserveTimestamps: true, mode: constants.COPYFILE_FICLONE });
    }
    environment = { ...fixtureBuildEnvironment(home, publicKey, policy), CARGO_TARGET_DIR: targetDir };
    const baselineRef = await snapshotPublishedBridge(join(build, "baseline/source"), run, baselineTag);
    const baselineDiagnostic = overlayPublishedBaseline(join(build, "baseline/source"), baselineRequestStages);
    copyFixtureSource(checkout, join(build, "candidate/source"), "0.2.4");
    const snapshotDigest = (root: string) => {
      const hash = createHash("sha256");
      const walk = (path: string): void => {
        const name = relative(root, path), stat = lstatSync(path);
        if (["node_modules", "desktop/node_modules"].includes(name)) return;
        hash.update(JSON.stringify([name, stat.mode & 0o777]));
        if (stat.isDirectory()) for (const child of readdirSync(path).sort()) walk(join(path, child));
        else if (stat.isFile()) hash.update(readFileSync(path));
        else throw Error("Unexpected source snapshot resource");
      };
      walk(root); return hash.digest("hex");
    };
    writeFileSync(join(session.root, "evidence/source-snapshot.json"), JSON.stringify({ schema: 1, scope: baselineTag ? `released-${baselineTag}-to-paired` : "published-bridge-to-paired", initialLayout, oldServiceChoice: oldServiceChoice ? "continue" : null, baselineProcessType, baselineSource: baselineRef, baselineDiagnostic: baselineDiagnostic ? { kind: "bounded-request-stages", moduleSha256: baselineDiagnostic.moduleSha256 } : null, cargoTarget: externalTarget ? { kind: "external-owned", ...externalTarget } : { kind: "lease-local" }, at: new Date().toISOString(), versions: versions.map((version, index) => ({ version, sha256: snapshotDigest(join(build, index === 0 ? "baseline" : "candidate", "source")) })) }, null, 2) + "\n", { mode: 0o600, flag: "wx" });
    const head = Bun.spawnSync(["git", "-C", checkout, "rev-parse", "HEAD"], { stdout: "pipe", stderr: "pipe" });
    if (head.exitCode !== 0) throw Error("Could not identify fixture source HEAD");
    writeFileSync(join(session.root, "evidence/source-head.txt"), head.stdout.toString().trim() + "\n", { mode: 0o600, flag: "wx" });
    process.stderr.write("OTA fixture source snapshots captured for both versions.\n");
    for (const [index, version] of versions.entries()) {
      readOtaRecord(id); // Refuse changed lease before every build stage.
      const directory = join(build, index === 0 ? "baseline" : "candidate"), source = join(directory, "source"), release = join(directory, "release", version);
      mkdirSync(release, { recursive: true, mode: 0o700 });
      await run([process.execPath, "run", "app:build"], source);
      const paired = index === 1;
      await run(fixtureCompileCommand(source, join(release, paired ? companionFile(target) : assetFile(target)), version, policy), source);
      if (paired) {
        const front = fixtureFrontDoorBuild(source, fixturePairedFrontDoorTarget(directory, externalTarget?.path), version, policy, environment);
        await run(front.argv, source, false, front.env);
        copyFileSync(join(front.env.CARGO_TARGET_DIR!, rustTarget(target), "release/pacer"), join(release, assetFile(target)));
        chmodSync(join(release, assetFile(target)), 0o755);
      }
      writeRelease(join(directory, "release"), version, [target], { paired });
      stageFixtureSidecars(source, release, paired);
      await run([process.execPath, cli, "build", "--bundles", "app", "--no-sign", "--features", "ota-fixture", "--", "--offline", "--locked"], join(source, "desktop"));
      await run(["cargo", "build", "--offline", "--locked", "--release", "--features", "ota-fixture", "--bin", "pacer-update-helper"], join(source, "desktop/src-tauri"));
      cpSync(join(targetDir, "release/bundle/macos/pacer.app"), join(release, "pacer.app"), { recursive: true });
      copyFileSync(join(targetDir, "release/pacer-update-helper"), join(release, "pacer-update-helper")); chmodSync(join(release, "pacer-update-helper"), 0o755);
      const stage = await stageDesktopPackage(source, release, arch, { run: argv => run(argv), bundleId: "dev.pacer.desktop.fixture", shellPredatesMarker: index === 0 && !readFileSync(join(source, "desktop/src-tauri/src/packaging.rs"), "utf8").includes("DESKTOP_EXECUTABLE_MARKER") }), app = join(stage, "pacer.app"), resources = join(app, "Contents/Resources");
      assertFixtureBundlePlist(readFileSync(join(app, "Contents/Info.plist"), "utf8"));
      const metadataPath = join(resources, "pacer-release.json"), metadata = JSON.parse(readFileSync(metadataPath, "utf8")); metadata.fixture = true; writeFileSync(metadataPath, JSON.stringify(metadata) + "\n");
      const entitlement = join(directory, "cli-entitlements.plist"); writeFileSync(entitlement, '<plist version="1.0"><dict><key>com.apple.security.cs.allow-jit</key><true/></dict></plist>', { mode: 0o600 });
      await signFixtureBundle(app, entitlement, argv => run(argv), signer);
      for (const binary of [join(resources, "pacer"), ...(paired ? [join(resources, "pacer-core")] : []), join(resources, "pacer-update-helper"), join(app, "Contents/MacOS/pacer")]) {
        verifyDesktopExecutable(readFileSync(binary), arch);
        const identity = JSON.parse(await run([binary, "--pacer-identity"]));
        if (binary === join(app, "Contents/MacOS/pacer") && identity.fixtureIsolationProtocol !== 1) throw Error("Fixture shell lacks compile-time isolation proof");
        assertFixtureCompiledBundleId(identity);
        if (identity.version !== version || identity.arch !== arch || identity.fixture !== true || identity.otaMode !== "fixture" || identity.fixturePolicySha256 !== digest(Buffer.from(JSON.stringify(policy))) || (![join(resources, "pacer"), join(resources, "pacer-core")].includes(binary) && identity.updaterKeySha256 !== state.nativeFixture!.updaterKeySha256)) throw Error("Fixture compiled identity differs from its lease");
      }
      renameSync(app, state.sources[index].path);
    }
    // The takeover models a local source install: these CLIs have neither OTA
    // authority nor the compiled fixture policy. Keep both immutable in the
    // build lease; the second supplies a distinct identity for dismissal.
    for (const [index, version] of versions.entries()) {
      const output = join(build, index === 0 ? "baseline" : "candidate", "takeover-pacer");
      await run(compileCommand({ root: join(build, index === 0 ? "baseline" : "candidate", "source"), outfile: output, version, target }), checkout);
      await run(["/usr/bin/codesign", "--force", "--sign", "-", "--identifier", "dev.pacer.cli", output]);
      await run(["/usr/bin/codesign", "--verify", "--strict", output]);
    }
    const archivePath = join(build, desktopAssetName("0.2.4", arch));
    await run(["/usr/bin/tar", "--format", "ustar", "-czf", archivePath, "-C", dirname(state.sources[1].path), "pacer.app"]);
    await run([process.execPath, cli, "signer", "sign", "--private-key-path", key, "--password", "disposable-fixture", "--app-version", "0.2.4", archivePath], checkout, true);
    const archive = readFileSync(archivePath), signature = readFileSync(archivePath + ".sig", "utf8").trim();
    verifyUpdateSignature(archive, signature, publicKey, "0.2.4");
    await inspectDesktopArchive(archive, async app => {
      const metadata = JSON.parse(readFileSync(join(app, "Contents/Resources/pacer-release.json"), "utf8"));
      if (metadata.version !== "0.2.4" || metadata.arch !== arch || metadata.fixture !== true) throw Error("Fixture archive metadata mismatch");
      await run(["/usr/bin/codesign", "--verify", "--deep", "--strict", app]);
    });
    finishOtaBuild(id, { archive, feed: Buffer.from(fixtureFeed(arch, archive, signature)) });
    // The disposable updater key stays in the sandbox so a scenario can sign a later release for
    // the candidate's own updater (ADR 0034); it trusts only this lease's fixture builds.
    const kept = join(session.root, "ota-update-key"); mkdirSync(kept, { mode: 0o700 });
    copyFileSync(key, join(kept, "fixture.key")); chmodSync(join(kept, "fixture.key"), 0o600); copyFileSync(key + ".pub", join(kept, "fixture.key.pub"));
    // Runtime authority requires a complete prepared lease, even for a self-test.
    for (const [index, version] of versions.entries()) {
      assertFixtureTransport(JSON.parse(await run([join(state.sources[index].path, "Contents/Resources/pacer"), "--pacer-native-transport-test"])), version, arch);
      const helper = JSON.parse(await run([join(state.sources[index].path, "Contents/Resources/pacer-update-helper"), "--pacer-helper-runtime-test"]));
      if (helper.schema !== 1 || helper.role !== "update-helper" || helper.version !== version || helper.arch !== arch || helper.runtime !== "tauri-updater" || helper.verified !== true) throw Error("Fixture native helper runtime validation failed");
    }
  } finally {
    if (signer) Bun.spawnSync(["/usr/bin/security", "delete-keychain", signer.keychain]);
    rmSync(temporary, { recursive: true, force: true });
  }
}
