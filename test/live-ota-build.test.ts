import { expect, test } from "bun:test";
import { mkdirSync, readFileSync, realpathSync, writeFileSync, existsSync } from "node:fs";
import { dirname, join } from "node:path";
import { tmpDir } from "./helpers";
import { fixtureCompileCommand, fixtureBuildEnvironment, copyFixtureSource } from "../scripts/live/ota-build";

const policy = { schema: 1 as const, root: "/fixture/.work/live/test/ota", nonce: "a".repeat(32), home: "/fixture/.work/live/test/home", port: 49991, currentApp: "/fixture/.work/live/test/ota/current.app", serviceLabel: `com.pacer.live.${"a".repeat(32)}.service`, recoveryLabel: `com.pacer.live.${"a".repeat(32)}.recovery`, uid: process.getuid!() };
test.skipIf(process.platform !== "darwin")("fixture CLI command embeds exact policy with no production trust define", () => {
  const args = fixtureCompileCommand("/source", "/output/pacer", "0.2.4", policy);
  expect(args).toContain(`PACER_BUILD_OTA_FIXTURE=${JSON.stringify(JSON.stringify(policy))}`);
  expect(args.join(" ")).not.toContain("PACER_BUILD_APPLE_TEAM_ID");
  expect(args).toContain('PACER_BUILD_VERSION="0.2.4"');
  expect(() => fixtureCompileCommand("/source", "/output", "9.9.9", policy)).toThrow();
});
test("fixture build environment ignores production signing and runtime overrides", () => {
  const env = fixtureBuildEnvironment("/private", "public", policy, { PATH: "/bin", HOME: "/user", PACER_APPLE_TEAM_ID: "REALTEAM01", APPLE_SIGNING_IDENTITY: "real", TAURI_SIGNING_PRIVATE_KEY: "secret", PACER_BIN: "/foreign" });
  expect(env.PACER_OTA_PUBLIC_KEY).toBe("public");
  expect(env.PACER_OTA_FIXTURE_POLICY).toBe(JSON.stringify(policy));
  expect(env.HOME).toBe("/private");
  expect(env.RUSTC_WRAPPER).toBe("");
  expect(env.CARGO_BUILD_RUSTC_WRAPPER).toBe("");
  expect(env.PACER_UPDATE_FIXTURE_FEED).toBe("http://127.0.0.1:9/");
  for (const key of ["PACER_APPLE_TEAM_ID", "APPLE_SIGNING_IDENTITY", "TAURI_SIGNING_PRIVATE_KEY", "PACER_BIN"]) expect(env[key]).toBeUndefined();
});
test("source snapshot changes only isolated version inputs and excludes live data", () => {
  const source = realpathSync(tmpDir()), destination = join(source, ".work/live/test/ota/build/candidate/source");
  mkdirSync(join(source, "desktop/src-tauri"), { recursive: true });
  mkdirSync(join(source, "src")); mkdirSync(join(source, ".work"));
  // Bundled plugins and workspace packages are compiled into the CLI.
  mkdirSync(join(source, "plugins")); mkdirSync(join(source, "packages/plugin-sdk"), { recursive: true });
  writeFileSync(join(source, "plugins/bundled.ts"), "export const BUNDLED = [];");
  writeFileSync(join(source, "packages/plugin-sdk/package.json"), "{}");
  writeFileSync(join(source, "bunfig.toml"), "[install]\n");
  writeFileSync(join(source, ".work/private"), "private");
  writeFileSync(join(source, ".env"), "never copy environment files");
  writeFileSync(join(source, "package.json"), JSON.stringify({ version: "0.2.3" }));
  writeFileSync(join(source, "desktop/src-tauri/tauri.conf.json"), JSON.stringify({ version: "0.2.3", plugins: { "deep-link": { desktop: { schemes: ["pacer"] } } } }));
  writeFileSync(join(source, "desktop/src-tauri/Cargo.toml"), '[package]\nname = "pacer-desktop"\nversion = "0.2.3"\n');
  writeFileSync(join(source, "desktop/src-tauri/Cargo.lock"), '[[package]]\nname = "pacer-desktop"\nversion = "0.2.3"\n');
  copyFixtureSource(source, destination, "0.2.4");
  expect(JSON.parse(readFileSync(join(source, "package.json"), "utf8")).version).toBe("0.2.3");
  expect(JSON.parse(readFileSync(join(destination, "package.json"), "utf8")).version).toBe("0.2.4");
  expect(JSON.parse(readFileSync(join(destination, "desktop/src-tauri/tauri.conf.json"), "utf8")).plugins["deep-link"]).toBeUndefined();
  expect(JSON.parse(readFileSync(join(source, "desktop/src-tauri/tauri.conf.json"), "utf8")).plugins["deep-link"].desktop.schemes).toEqual(["pacer"]);
  expect(JSON.parse(readFileSync(join(destination, "desktop/src-tauri/tauri.conf.json"), "utf8")).identifier).toBe("dev.pacer.desktop.fixture");
  expect(JSON.parse(readFileSync(join(source, "desktop/src-tauri/tauri.conf.json"), "utf8")).identifier).toBeUndefined();
  expect(readFileSync(join(destination, "desktop/src-tauri/Cargo.lock"), "utf8")).toContain('version = "0.2.4"');
  for (const path of ["plugins/bundled.ts", "packages/plugin-sdk/package.json", "bunfig.toml"]) expect(existsSync(join(destination, path))).toBe(true);
  expect(existsSync(join(destination, ".work"))).toBe(false);
  expect(existsSync(join(destination, ".env"))).toBe(false);
  expect(() => copyFixtureSource(source, source, "0.2.4")).toThrow();
  const third = join(source, ".work/live/test/ota/build/third/source");
  copyFixtureSource(source, third, "0.2.5");
  expect(JSON.parse(readFileSync(join(third, "package.json"), "utf8")).version).toBe("0.2.5");
  expect(() => copyFixtureSource(source, join(source, ".work/live/test/ota/build/arbitrary/source"), "0.2.3")).toThrow();
  expect(() => copyFixtureSource(source, join(source, ".work/live/test/ota/build/diagnostics/source"), "0.2.3")).toThrow();
});
test("fixture sources at any one stable release version become the synthetic baseline", () => {
  const make = (cargo: string) => {
    const source = realpathSync(tmpDir()), destination = join(source, ".work/live/test/ota/build/baseline/source");
    mkdirSync(join(source, "desktop/src-tauri"), { recursive: true }); mkdirSync(join(source, "src"));
    writeFileSync(join(source, "package.json"), JSON.stringify({ version: "0.5.0" }));
    writeFileSync(join(source, "desktop/src-tauri/tauri.conf.json"), JSON.stringify({ version: "0.5.0" }));
    writeFileSync(join(source, "desktop/src-tauri/Cargo.toml"), `[package]\nname = "pacer-desktop"\nversion = "${cargo}"\n`);
    writeFileSync(join(source, "desktop/src-tauri/Cargo.lock"), '[[package]]\nname = "pacer-desktop"\nversion = "0.5.0"\n');
    return { source, destination };
  };
  const ok = make("0.5.0");
  copyFixtureSource(ok.source, ok.destination, "0.2.3");
  expect(JSON.parse(readFileSync(join(ok.destination, "package.json"), "utf8")).version).toBe("0.2.3");
  expect(readFileSync(join(ok.destination, "desktop/src-tauri/Cargo.lock"), "utf8")).toContain('version = "0.2.3"');
  const mixed = make("0.4.0");
  expect(() => copyFixtureSource(mixed.source, mixed.destination, "0.2.3")).toThrow("Fixture native baseline changed");
});
test.skipIf(!Bun.which("cargo"))("copied native fixture stays independent of the enclosing Cargo workspace", () => {
  const source = realpathSync(tmpDir());
  const destination = join(source, ".work/live/test/ota/build/baseline/source");
  mkdirSync(join(source, "desktop/src-tauri/src"), { recursive: true });
  writeFileSync(join(source, "Cargo.toml"), '[workspace]\nmembers = []\nexclude = ["desktop/src-tauri"]\n');
  writeFileSync(join(source, "package.json"), JSON.stringify({ version: "0.2.3" }));
  writeFileSync(join(source, "desktop/src-tauri/tauri.conf.json"), JSON.stringify({ version: "0.2.3" }));
  const manifest = '[package]\nname = "pacer-desktop"\nversion = "0.2.3"\nedition = "2021"\n';
  writeFileSync(join(source, "desktop/src-tauri/Cargo.toml"), manifest);
  writeFileSync(join(source, "desktop/src-tauri/Cargo.lock"), '[[package]]\nname = "pacer-desktop"\nversion = "0.2.3"\n');
  writeFileSync(join(source, "desktop/src-tauri/src/lib.rs"), "pub fn fixture() {}\n");
  copyFixtureSource(source, destination, "0.2.4");
  const nativeRoot = join(destination, "desktop/src-tauri");
  const result = Bun.spawnSync(["cargo", "metadata", "--offline", "--no-deps", "--format-version", "1"], {
    cwd: nativeRoot, stdout: "pipe", stderr: "pipe",
  });
  expect({ code: result.exitCode, error: result.stderr.toString() }).toEqual({ code: 0, error: "" });
  const metadata = JSON.parse(result.stdout.toString());
  expect(metadata.workspace_root).toBe(nativeRoot);
  expect(metadata.packages[0].version).toBe("0.2.4");
  expect(readFileSync(join(source, "desktop/src-tauri/Cargo.toml"), "utf8")).toBe(manifest);
});
test("fixture signing seals the CLI before the app envelope, with no update helper", async () => {
  const module = await import("../scripts/live/ota-build");
  expect(typeof (module as any).signFixtureBundle).toBe("function");
  const calls: string[][] = [];
  await (module as any).signFixtureBundle("/fixture/pacer.app", "/fixture/entitlements.plist", async (argv: string[]) => { calls.push(argv); return ""; });
  expect(calls.filter(argv => argv.includes("--sign")).map(argv => [argv[argv.indexOf("--identifier") + 1], argv.at(-1)])).toEqual([
    ["dev.pacer.desktop.fixture.cli", "/fixture/pacer.app/Contents/Resources/pacer"],
    ["dev.pacer.desktop.fixture", "/fixture/pacer.app"],
  ]);
  expect(calls.at(-1)).toEqual(["/usr/bin/codesign", "--verify", "--deep", "--strict", "/fixture/pacer.app"]);
  const refused: string[][] = [];
  await expect((module as any).signFixtureBundle("/fixture/pacer.app", "/fixture/entitlements.plist", async (argv: string[]) => { refused.push(argv); throw Error("signer refused"); })).rejects.toThrow("signer refused");
  expect(refused).toHaveLength(1);
});

test("certificate-signed fixtures use the disposable identity for every component", async () => {
  const { signFixtureBundle } = await import("../scripts/live/ota-build");
  const calls: string[][] = [], signer = { sha1: "2C5405FB6D2906AE2049D59B9DF5D42661997922", keychain: "/fixture/signer.keychain-db" };
  await signFixtureBundle("/fixture/pacer.app", "/fixture/entitlements.plist", async argv => { calls.push(argv); return ""; }, signer);
  const signs = calls.filter(argv => argv.includes("--sign"));
  expect(signs).toHaveLength(2);
  for (const argv of signs) {
    expect(argv[argv.indexOf("--sign") + 1]).toBe(signer.sha1);
    expect(argv[argv.indexOf("--keychain") + 1]).toBe(signer.keychain);
    expect(argv).toContain("--timestamp=none");
  }
});
test("fixture lease carries the disposable certificate pin only for certificate-signed builds", async () => {
  const { otaFixturePolicy } = await import("../scripts/live/ota");
  const base = { root: "/r/.work/live/x/ota", nonce: "a".repeat(32), pacerHome: "/r/.work/live/x/home", innerPort: 7000, currentApp: "/r/.work/live/x/ota/current.app", serviceLabel: "s", recoveryLabel: "r", ownerUid: 501 };
  expect(otaFixturePolicy({ ...base, nativeFixture: { updaterKeySha256: "a".repeat(64) } } as any)).not.toHaveProperty("signingCertSha1");
  expect(otaFixturePolicy({ ...base, nativeFixture: { updaterKeySha256: "a".repeat(64), signingCertSha1: "A".repeat(40) } } as any).signingCertSha1).toBe("A".repeat(40));
});
test("source snapshot refuses a desktop identifier it does not know", () => {
  const source = realpathSync(tmpDir()), destination = join(source, ".work/live/test/ota/build/candidate/source");
  mkdirSync(join(source, "desktop/src-tauri"), { recursive: true }); mkdirSync(join(source, "src"));
  writeFileSync(join(source, "package.json"), JSON.stringify({ version: "0.2.3" }));
  writeFileSync(join(source, "desktop/src-tauri/tauri.conf.json"), JSON.stringify({ version: "0.2.3", identifier: "dev.example.other" }));
  writeFileSync(join(source, "desktop/src-tauri/Cargo.toml"), '[package]\nname = "pacer-desktop"\nversion = "0.2.3"\n');
  writeFileSync(join(source, "desktop/src-tauri/Cargo.lock"), '[[package]]\nname = "pacer-desktop"\nversion = "0.2.3"\n');
  expect(() => copyFixtureSource(source, destination, "0.2.4")).toThrow("Fixture source desktop identifier changed");
});
