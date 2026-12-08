#!/usr/bin/env bun
import { randomUUID } from "node:crypto";
import { validSignerPins, type SignerPins } from "../../src/update/desktop/signer-requirement";
import { copyFileSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import {
  type Manifest, type NativePlugin, type Platform, type ReleaseAsset, type Target, TARGETS, assetFile, companionFile, formatSha256Sums,
  hostPlatform, hostTarget, parseLatest, sha256Hex,
} from "../../src/update/manifest";
import { signLocal } from "../../src/update/signing";
import { compareVersions, isVersion } from "../../src/update/version";
import { ASSISTANT_PACER_EXECUTABLE } from "../../src/plugins/native-bundled";
import { assistantPacerFile, compileAssistantPacer, frontDoorCargoTargetDir } from "../lib/assistant-pacer-bin";

export const BUILD_USAGE = "usage: bun run release [--host | --targets <os-arch,...>] [--write-only] [--desktop-production] [--out <dir>] [--version <x.y.z>]";

export interface BuildArgs { host: boolean; out?: string; version?: string; targets?: Target[]; writeOnly?: boolean; desktopProduction?: boolean }

export interface BuildOptions {
  root: string;
  outRoot?: string;
  version?: string;
  targets?: Target[];
  bunExe?: string;
  desktopTrust?: SignerPins;
  log?: (line: string) => void;
}

export function parseBuildArgs(argv: string[]): BuildArgs | string {
  const a: BuildArgs = { host: false };
  for (let i = 0; i < argv.length; i++) {
    const x = argv[i];
    if (x === "--host") {
      a.host = true;
    } else if (x === "--desktop-production") {
      a.desktopProduction = true;
    } else if (x === "--write-only") {
      a.writeOnly = true;
    } else if (x === "--out" || x === "--version" || x === "--targets") {
      const v = argv[i + 1];
      if (v === undefined || v.startsWith("--")) return `release: ${x} needs a value\n${BUILD_USAGE}`;
      if (x === "--out") a.out = v;
      else if (x === "--version") a.version = v;
      else {
        const names = v.split(",");
        const targets = names.map(name => TARGETS.find(t => `${t.os}-${t.arch}` === name));
        if (targets.some(t => !t) || new Set(names).size !== names.length) return `release: invalid --targets "${v}"`;
        a.targets = targets as Target[];
      }
      i++;
    } else {
      return `release: unknown argument "${x}"\n${BUILD_USAGE}`;
    }
  }
  if (a.host && a.targets) return "release: --host and --targets cannot be combined";
  return a;
}

/** One `bun build --compile` for one target. The host target reuses the running bun, so it needs no download. */
type CompileOptions = { root: string; target: Target; version: string; outfile: string; bunExe?: string; desktopTrust?: SignerPins };
function validateDesktopTrust(trust?: SignerPins): void {
  if (trust && !validSignerPins(trust)) throw Error("Invalid desktop signer pins (Apple Team ID and/or signing certificate SHA-1)");
}
/** Files the service starts with `new Worker(new URL(..., import.meta.url))`.
 * The background worker was retired in B1.4; the health listener's worker uses
 * an inline blob URL and needs no compile entrypoint. */
export const COMPILED_WORKERS: string[] = [];

export function compileCommand(o: CompileOptions): string[] {
  validateDesktopTrust(o.desktopTrust);
  if (o.desktopTrust && o.target.os !== "darwin") throw Error("Desktop trust requires a macOS target");
  const bun = o.bunExe ?? process.execPath;
  const host = hostPlatform();
  const isHost = host !== null && host.os === o.target.os && host.arch === o.target.arch;
  return [
    bun, "build", "--compile",
    `--target=${o.target.bunTarget}`,
    "--define", `PACER_BUILD_VERSION=${JSON.stringify(o.version)}`,
    "--define", `PACER_COMPONENT_BUILD_ID=${JSON.stringify(randomUUID())}`,
    "--define", `PACER_COMPONENT_TARGET_OS=${JSON.stringify(o.target.os)}`,
    "--define", `PACER_COMPONENT_TARGET_ARCH=${JSON.stringify(o.target.arch)}`,
    ...(o.desktopTrust?.appleTeamId ? ["--define", `PACER_BUILD_APPLE_TEAM_ID=${JSON.stringify(o.desktopTrust.appleTeamId)}`] : []),
    ...(o.desktopTrust?.signingCertSha1 ? ["--define", `PACER_BUILD_SIGNING_CERT_SHA1=${JSON.stringify(o.desktopTrust.signingCertSha1)}`] : []),
    "--no-compile-autoload-dotenv",
    "--no-compile-autoload-bunfig",
    ...(isHost ? [`--compile-executable-path=${bun}`] : []),
    join(o.root, "src", "cli.ts"),
    // Worker scripts must be compile entrypoints, or `new Worker(url)` fails in the binary.
    // Minimal source roots (tests, archives) may not contain them; the repo is guarded by test.
    ...COMPILED_WORKERS.map(path => join(o.root, ...path.split("/"))).filter(path => existsSync(path)),
    "--outfile", o.outfile,
  ];
}
export async function compileTarget(o: CompileOptions): Promise<void> {
  const argv = compileCommand(o);
  const host = hostPlatform();
  const isHost = host !== null && host.os === o.target.os && host.arch === o.target.arch;
  const p = Bun.spawn(argv, { cwd: o.root, stdout: "pipe", stderr: "pipe" });
  const [out, err, code] = await Promise.all([new Response(p.stdout).text(), new Response(p.stderr).text(), p.exited]);
  if (code !== 0) throw new Error(`bun build failed for ${o.target.bunTarget} (exit ${code}):\n${(err || out).trim()}`);
  if (o.target.os === "darwin" && !o.desktopTrust) await signLocal(o.outfile, { smoke: isHost });
}

/** Core-only entry point retained for desktop fixtures and local builds. */
export const compileCore = compileTarget;

export function rustTarget(platform: Platform): string {
  const arch = platform.arch === "arm64" ? "aarch64" : "x86_64";
  return `${arch}-${platform.os === "darwin" ? "apple-darwin" : "unknown-linux-musl"}`;
}

export function frontDoorBuildCommand(platform: Platform): string[] {
  return ["cargo", platform.os === "linux" ? "zigbuild" : "build", "--release", "--locked", "-p", "pacer", "--target", rustTarget(platform)];
}

export function frontDoorBuildEnvironment(o: CompileOptions, inherited: NodeJS.ProcessEnv = Bun.env): NodeJS.ProcessEnv {
  validateDesktopTrust(o.desktopTrust);
  if (o.desktopTrust && o.target.os !== "darwin") throw Error("Desktop trust requires a macOS target");
  return { ...inherited, PACER_BUILD_VERSION: o.version, PACER_COMPONENT_BUILD_ID: randomUUID(), CARGO_TARGET_DIR: frontDoorCargoTargetDir(o.root),
    PACER_BUILD_APPLE_TEAM_ID: o.desktopTrust?.appleTeamId ?? "",
    PACER_BUILD_SIGNING_CERT_SHA1: o.desktopTrust?.signingCertSha1 ?? "",
    PACER_BUILD_DESKTOP_FIXTURE: "" };
}

export async function compileFrontDoor(o: CompileOptions): Promise<void> {
  const targetDir = frontDoorCargoTargetDir(o.root);
  const process = Bun.spawn(frontDoorBuildCommand(o.target), {
    cwd: o.root,
    env: frontDoorBuildEnvironment(o),
    stdout: "pipe", stderr: "pipe",
  });
  const [out, err, code] = await Promise.all([new Response(process.stdout).text(), new Response(process.stderr).text(), process.exited]);
  if (code !== 0) throw new Error(`Rust build failed for ${rustTarget(o.target)} (exit ${code}):\n${(err || out).trim()}`);
  copyFileSync(join(targetDir, rustTarget(o.target), "release", "pacer"), o.outfile);
  const host = hostPlatform();
  if (o.target.os === "darwin") await signLocal(o.outfile, { smoke: host?.os === o.target.os && host.arch === o.target.arch });
}

function readLatestVersion(path: string): string | null {
  try {
    return parseLatest(JSON.parse(readFileSync(path, "utf8")));
  } catch {
    return null;
  }
}

/** Hash the binaries already in <outRoot>/<version>/ and write SHA256SUMS, manifest.json and <outRoot>/latest.json. */
export function writeRelease(outRoot: string, version: string, platforms: Platform[], options: { paired?: boolean } = {}): Manifest {
  const dir = join(outRoot, version);
  const assets: ReleaseAsset[] = platforms.map((p) => {
    const file = assetFile(p);
    const bytes = readFileSync(join(dir, file));
    const asset: ReleaseAsset = { os: p.os, arch: p.arch, file, sha256: sha256Hex(bytes), size: bytes.length };
    if (options.paired) {
      const coreFile = companionFile(p);
      const core = readFileSync(join(dir, coreFile));
      asset.companions = [{ name: "pacer-core", file: coreFile, sha256: sha256Hex(core), size: core.length }];
    }
    return asset;
  });
  // Optional native assistant sibling: listed under nativePlugins (not companions) so older
  // updaters, which reject unknown companion names, ignore the field (ADR 0031 / review S4).
  for (const asset of assets) {
    const file = assistantPacerFile(asset);
    const path = join(dir, file);
    if (!existsSync(path)) continue;
    const bytes = readFileSync(path);
    const plugin: NativePlugin = {
      name: ASSISTANT_PACER_EXECUTABLE,
      file,
      sha256: sha256Hex(bytes),
      size: bytes.length,
    };
    asset.nativePlugins = [plugin];
  }
  const manifest: Manifest = { version, assets };
  writeFileSync(join(dir, "SHA256SUMS"), formatSha256Sums([
    ...assets.flatMap(asset => [asset, ...(asset.companions ?? []), ...(asset.nativePlugins ?? [])]),
  ]));
  writeFileSync(join(dir, "manifest.json"), `${JSON.stringify(manifest, null, 2)}\n`);
  const latestPath = join(outRoot, "latest.json");
  const prev = readLatestVersion(latestPath);
  if (prev === null || compareVersions(version, prev) >= 0) writeFileSync(latestPath, `${JSON.stringify({ version })}\n`);
  return manifest;
}

function readPackageVersion(root: string): string {
  const pkg = JSON.parse(readFileSync(join(root, "package.json"), "utf8")) as { version?: unknown };
  return typeof pkg.version === "string" ? pkg.version : "";
}

export async function buildRelease(o: BuildOptions): Promise<{ dir: string; manifest: Manifest }> {
  validateDesktopTrust(o.desktopTrust);
  if (o.desktopTrust && (o.targets ?? TARGETS).some(t => t.os !== "darwin")) throw Error("Desktop trust requires macOS targets");
  const version = o.version ?? readPackageVersion(o.root);
  if (!isVersion(version)) throw new Error(`invalid version "${version}" (expected MAJOR.MINOR.PATCH[-PRERELEASE])`);
  const appAssets = join(o.root, "src", "app", "assets.generated.ts");
  if (o.version === undefined && existsSync(appAssets) && !readFileSync(appAssets, "utf8").includes(`APP_VERSION = ${JSON.stringify(version)};`)) {
    throw new Error(`the bundled app assets are not built for ${version}; run bun run app:build first`);
  }
  const outRoot = o.outRoot ?? join(o.root, "dist", "release");
  const targets = o.targets ?? TARGETS;
  const log = o.log ?? (() => {});
  const dir = join(outRoot, version);
  rmSync(dir, { recursive: true, force: true });
  mkdirSync(dir, { recursive: true });
  for (const t of targets) {
    log(`building ${assetFile(t)} (${t.bunTarget})`);
    // bun compile and the Rust front door are independent; run them together so
    // host release stays under the compiled-host test budget after phase-7 crate growth.
    // Assistant shares CARGO_TARGET_DIR with the front door, so it waits.
    await Promise.all([
      compileCore({ root: o.root, target: t, version, outfile: join(dir, companionFile(t)), bunExe: o.bunExe, desktopTrust: o.desktopTrust }),
      compileFrontDoor({ root: o.root, target: t, version, outfile: join(dir, assetFile(t)), desktopTrust: o.desktopTrust }),
    ]);
    // Sibling of pacer-core when crates/assistant-pacer is present; signing matches compileCore (darwin).
    const host = hostPlatform();
    const smoke = host !== null && host.os === t.os && host.arch === t.arch;
    const built = await compileAssistantPacer({
      root: o.root, target: t, version, outfile: join(dir, assistantPacerFile(t)), smoke,
      cargoTargetDir: frontDoorCargoTargetDir(o.root),
    });
    if (built) log(`built ${assistantPacerFile(t)}`);
  }
  return { dir, manifest: writeRelease(outRoot, version, targets, { paired: true }) };
}

if (import.meta.main) {
  const a = parseBuildArgs(process.argv.slice(2));
  if (typeof a === "string") {
    console.error(a);
    process.exit(2);
  }
  const host = hostTarget();
  if (a.host && !host) {
    console.error(`release: no release target for this host (${process.platform}-${process.arch})`);
    process.exit(2);
  }
  try {
    const root = resolve(import.meta.dir, "..", "..");
    const outRoot = a.out ? resolve(a.out) : join(root, "dist", "release");
    const version = a.version ?? readPackageVersion(root);
    if (!isVersion(version)) throw new Error(`invalid version "${version}"`);
    const targets = a.targets ?? (a.host && host ? [host] : TARGETS);
    const { dir, manifest } = a.writeOnly
      ? { dir: join(outRoot, version), manifest: writeRelease(outRoot, version, targets, { paired: true }) }
      : await buildRelease({ root, outRoot, version: a.version, targets, desktopTrust: a.desktopProduction ? { appleTeamId: process.env.PACER_APPLE_TEAM_ID || null, signingCertSha1: process.env.PACER_SIGNING_CERT_SHA1 || null } : undefined, log: line => console.log(line) });
    console.log(`release ${manifest.version}: ${dir}`);
    for (const x of manifest.assets) console.log(`  ${x.file}  ${x.size} bytes  sha256 ${x.sha256}`);
  } catch (e) {
    console.error(`release: ${(e as Error).message}`);
    process.exit(1);
  }
}
