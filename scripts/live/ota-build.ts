/** Desktop fixture build steps for `live app-update`. No production credential or service-manager path. */
import { cpSync, existsSync, lstatSync, mkdirSync, readFileSync, readdirSync, realpathSync, symlinkSync, writeFileSync } from "node:fs";
import { dirname, join, relative, resolve } from "node:path";
import { homedir } from "node:os";
import { liveRoot } from "./core";
import { compileCommand } from "../release/build";
import { hostTarget } from "../../src/update/manifest";
import { parseNativeFixture, type NativeFixture } from "../../src/service/native-fixture";
import { FIXTURE_IDENTIFIERS, RELEASE_IDENTIFIERS } from "../../src/install/bundle-identity";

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
// 0.2.5 is the app-update harness's third release (C), built outside the lease.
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
  const reserved = /^[a-zA-Z0-9_-]+\/ota\/build\/(?:baseline|candidate|third)\/source$/;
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
    ...(existsSync(join(app, "Contents/Frameworks/libpacer-native.dylib")) ? [[join(app, "Contents/Frameworks/libpacer-native.dylib"), FIXTURE_IDENTIFIERS.nativeShim, []] as const] : []),
    ...(paired ? [[core, FIXTURE_IDENTIFIERS.cli, signer ? [] : ["--entitlements", entitlement]] as const] : []),
    [join(resources, "pacer"), FIXTURE_IDENTIFIERS.cli, signer || paired ? [] : ["--entitlements", entitlement]],
    ...(existsSync(permission) ? [[permission, "dev.pacer.permission-setup", []] as const] : []),
    [app, FIXTURE_IDENTIFIERS.desktop, []],
  ] as const) await run(["/usr/bin/codesign", "--force", ...identity, "--identifier", identifier, ...extra, file]);
  await run(["/usr/bin/codesign", "--verify", "--deep", "--strict", app]);
}
