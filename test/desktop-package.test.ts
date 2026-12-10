import { expect, test } from "bun:test";
import { chmodSync, existsSync, mkdirSync, readFileSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { createHash } from "node:crypto";
import { DESKTOP_MARKER, stageDesktopPackage } from "../scripts/release/desktop";
import { tmpDir } from "./helpers";

function fixture() {
  const root = tmpDir(), dir = join(root, "release");
  const app = join(dir, "pacer.app"), macos = join(app, "Contents/MacOS");
  mkdirSync(macos, { recursive: true });
  mkdirSync(join(app, "Contents/Resources"));
  writeFileSync(join(root, "package.json"), JSON.stringify({ version: "1.2.3" }));
  const binary = Buffer.alloc(64);
  binary.writeUInt32LE(0xfeedfacf, 0); binary.writeUInt32LE(0x0100000c, 4); binary.writeUInt32LE(2, 12);
  for (const file of [join(dir, "pacer-darwin-arm64"), join(macos, "pacer")]) {
    writeFileSync(file, file.endsWith("MacOS/pacer") ? Buffer.concat([binary, DESKTOP_MARKER]) : binary); chmodSync(file, 0o755);
  }
  writeFileSync(join(app, "Contents/Info.plist"), '<plist version="1.0"><dict><key>CFBundleIdentifier</key><string>dev.pacer.desktop</string><key>CFBundleExecutable</key><string>pacer</string><key>CFBundleVersion</key><string>1.2.3</string><key>CFBundleShortVersionString</key><string>1.2.3</string></dict></plist>');
  const hash = createHash("sha256").update(binary).digest("hex");
  writeFileSync(join(dir, "manifest.json"), JSON.stringify({ version: "1.2.3", assets: [{ os: "darwin", arch: "arm64", file: "pacer-darwin-arm64", sha256: hash, size: binary.length }] }));
  writeFileSync(join(dir, "SHA256SUMS"), `${hash}  pacer-darwin-arm64\n`);
  const calls: string[][] = [];
  const run = async (argv: string[]) => { calls.push(argv); return argv[0].endsWith("pacer-darwin-arm64") ? "pacer 1.2.3\n" : "1.2.3\n"; };
  return { root, dir, app, run, calls };
}

test("staging requires the desktop marker in the shell and refuses it anywhere else", async () => {
  const unmarked = fixture(), shell = join(unmarked.app, "Contents/MacOS/pacer");
  writeFileSync(shell, readFileSync(shell).subarray(0, 64));
  await expect(stageDesktopPackage(unmarked.root, unmarked.dir, "aarch64", { run: unmarked.run })).rejects.toThrow("Desktop executable lacks the desktop marker");
  const marked = fixture(), cli = join(marked.dir, "pacer-darwin-arm64");
  const bytes = Buffer.concat([readFileSync(cli), DESKTOP_MARKER]), hash = createHash("sha256").update(bytes).digest("hex");
  writeFileSync(cli, bytes);
  writeFileSync(join(marked.dir, "manifest.json"), JSON.stringify({ version: "1.2.3", assets: [{ os: "darwin", arch: "arm64", file: "pacer-darwin-arm64", sha256: hash, size: bytes.length }] }));
  writeFileSync(join(marked.dir, "SHA256SUMS"), `${hash}  pacer-darwin-arm64\n`);
  await expect(stageDesktopPackage(marked.root, marked.dir, "aarch64", { run: marked.run })).rejects.toThrow("A CLI carries the desktop marker");
});

test("only a fixture baseline built before the marker may stage an unmarked shell", async () => {
  const release = fixture(), shell = join(release.app, "Contents/MacOS/pacer");
  writeFileSync(shell, readFileSync(shell).subarray(0, 64));
  await expect(stageDesktopPackage(release.root, release.dir, "aarch64", { run: release.run, shellPredatesMarker: true })).rejects.toThrow("Only a fixture baseline may predate the desktop marker");
  const baseline = fixture();
  writeFileSync(join(baseline.app, "Contents/MacOS/pacer"), readFileSync(join(baseline.app, "Contents/MacOS/pacer")).subarray(0, 64));
  const plist = join(baseline.app, "Contents/Info.plist");
  writeFileSync(plist, readFileSync(plist, "utf8").replace("<string>dev.pacer.desktop</string>", "<string>dev.pacer.desktop.fixture</string>"));
  await stageDesktopPackage(baseline.root, baseline.dir, "aarch64", { run: baseline.run, bundleId: "dev.pacer.desktop.fixture", shellPredatesMarker: true });
});

test("staging creates a separate complete app with matching release metadata and all executables", async () => {
  const f = fixture();
  const stage = await stageDesktopPackage(f.root, f.dir, "aarch64", { run: f.run });
  const app = join(stage, "pacer.app");
  expect(app).not.toBe(f.app);
  expect(readFileSync(join(app, "Contents/Resources/pacer"))).toEqual(readFileSync(join(f.dir, "pacer-darwin-arm64")));
  // No update helper and no native transport library: the app updates itself (ADR 0034).
  expect(existsSync(join(app, "Contents/Resources/pacer-update-helper"))).toBe(false);
  expect(existsSync(join(app, "Contents/Frameworks"))).toBe(false);
  expect(JSON.parse(readFileSync(join(app, "Contents/Resources/pacer-release.json"), "utf8"))).toEqual({ schema: 1, bundleId: "dev.pacer.desktop", version: "1.2.3", arch: "aarch64", protocolMajors: [3], admissionProtocol: 1, rollbackCompatible: true });
  expect(f.calls.filter(argv => argv[1] === "--version")).toHaveLength(2);
  expect(f.calls.some(argv => argv[0] === "/usr/bin/xcrun")).toBe(false);
  expect(existsSync(join(f.app, "Contents/Resources/pacer-release.json"))).toBe(false);
});

test("staging retains only the declared native permission helper and validates its architecture", async () => {
  for (const wrongArch of [false, true]) {
    const f = fixture(), helper = join(f.app, "Contents/MacOS/pacer-permission-setup");
    const bytes = readFileSync(join(f.dir, "pacer-darwin-arm64"));
    if (wrongArch) bytes.writeUInt32LE(0x01000007, 4);
    writeFileSync(helper, bytes, { mode: 0o755 });
    if (wrongArch) {
      await expect(stageDesktopPackage(f.root, f.dir, "aarch64", { run: f.run })).rejects.toThrow("architecture");
      expect(f.calls).toEqual([]);
    } else {
      const stage = await stageDesktopPackage(f.root, f.dir, "aarch64", { run: f.run });
      expect(readFileSync(join(stage, "pacer.app/Contents/MacOS/pacer-permission-setup"))).toEqual(bytes);
    }
  }
});

test("desktop staging verifies the assistant sibling against SHA256SUMS before copying", async () => {
  const f = fixture();
  const assistantFile = "pacer-assistant-pacer-darwin-arm64";
  const bytes = readFileSync(join(f.dir, "pacer-darwin-arm64"));
  writeFileSync(join(f.dir, assistantFile), bytes, { mode: 0o755 });
  const hash = createHash("sha256").update(bytes).digest("hex");
  writeFileSync(join(f.dir, "SHA256SUMS"), readFileSync(join(f.dir, "SHA256SUMS"), "utf8") + `${hash}  ${assistantFile}\n`);
  mkdirSync(join(f.root, "crates/assistant-pacer"), { recursive: true });
  writeFileSync(join(f.root, "crates/assistant-pacer/Cargo.toml"), "[package]\nname = \"pacer-assistant-pacer\"\n");
  const stage = await stageDesktopPackage(f.root, f.dir, "aarch64", { run: f.run });
  expect(readFileSync(join(stage, "pacer.app/Contents/Resources/pacer-assistant-pacer"))).toEqual(bytes);

  const missing = fixture();
  writeFileSync(join(missing.dir, assistantFile), bytes, { mode: 0o755 });
  mkdirSync(join(missing.root, "crates/assistant-pacer"), { recursive: true });
  writeFileSync(join(missing.root, "crates/assistant-pacer/Cargo.toml"), "[package]\nname = \"pacer-assistant-pacer\"\n");
  await expect(stageDesktopPackage(missing.root, missing.dir, "aarch64", { run: missing.run })).rejects.toThrow(/SHA256SUMS is missing pacer-assistant-pacer/);

  const tampered = fixture();
  writeFileSync(join(tampered.dir, assistantFile), bytes, { mode: 0o755 });
  writeFileSync(join(tampered.dir, "SHA256SUMS"), readFileSync(join(tampered.dir, "SHA256SUMS"), "utf8") + `${"0".repeat(64)}  ${assistantFile}\n`);
  await expect(stageDesktopPackage(tampered.root, tampered.dir, "aarch64", { run: tampered.run })).rejects.toThrow(/checksum mismatch for pacer-assistant-pacer/);
});

test("paired desktop staging verifies and installs the private core before running components", async () => {
  for (const corrupt of [false, true]) {
    const f = fixture();
    const bytes = readFileSync(join(f.dir, "pacer-darwin-arm64"));
    const file = "pacer-core-darwin-arm64";
    writeFileSync(join(f.dir, file), corrupt ? Buffer.alloc(bytes.length) : bytes, { mode: 0o755 });
    const hash = createHash("sha256").update(bytes).digest("hex");
    const manifest = JSON.parse(readFileSync(join(f.dir, "manifest.json"), "utf8"));
    manifest.assets[0].companions = [{ name: "pacer-core", file, sha256: hash, size: bytes.length }];
    writeFileSync(join(f.dir, "manifest.json"), JSON.stringify(manifest));
    writeFileSync(join(f.dir, "SHA256SUMS"), readFileSync(join(f.dir, "SHA256SUMS"), "utf8") + `${hash}  ${file}\n`);
    if (corrupt) {
      await expect(stageDesktopPackage(f.root, f.dir, "aarch64", { run: f.run })).rejects.toThrow("core");
      expect(f.calls).toEqual([]);
    } else {
      const run = async (argv: string[]) => argv[0].endsWith(file) ? "pacer 1.2.3\n" : f.run(argv);
      const stage = await stageDesktopPackage(f.root, f.dir, "aarch64", { run });
      const resources = join(stage, "pacer.app/Contents/Resources");
      expect(readFileSync(join(resources, "pacer-core"))).toEqual(bytes);
      expect(JSON.parse(readFileSync(join(resources, "pacer-release.json"), "utf8")).cliLayout).toBe("paired");
    }
  }
});

test("staging refuses mismatched architecture before running a binary", async () => {
  const f = fixture();
  const shell = join(f.app, "Contents/MacOS/pacer"), bad = readFileSync(shell); bad.writeUInt32LE(0x01000007, 4);
  writeFileSync(shell, bad);
  await expect(stageDesktopPackage(f.root, f.dir, "aarch64", { run: f.run })).rejects.toThrow("architecture");
  expect(f.calls).toEqual([]);
});

test("staging refuses mismatched component versions and altered release checksums", async () => {
  const f = fixture();
  await expect(stageDesktopPackage(f.root, f.dir, "aarch64", { run: async () => "1.2.2\n" })).rejects.toThrow("version");
  writeFileSync(join(f.dir, "pacer-darwin-arm64"), Buffer.alloc(64));
  await expect(stageDesktopPackage(f.root, f.dir, "aarch64", { run: f.run })).rejects.toThrow("checksum");
  expect(f.calls).toEqual([]);
});

test("staging refuses redirected bundle content and never writes through it", async () => {
  const f = fixture(), outside = tmpDir();
  symlinkSync(outside, join(f.app, "Contents/Resources/redirect"));
  await expect(stageDesktopPackage(f.root, f.dir, "aarch64", { run: f.run })).rejects.toThrow("symlink");
  expect(existsSync(join(outside, "pacer-release.json"))).toBe(false);
});


test("staging refuses an old update helper left in the bundle", async () => {
  const f = fixture();
  writeFileSync(join(f.app, "Contents/MacOS/pacer-update-helper"), "old Cargo output", { mode: 0o755 });
  await expect(stageDesktopPackage(f.root, f.dir, "aarch64", { run: f.run })).rejects.toThrow("MacOS");
});

test("staging rejects unknown MacOS payloads and helper directories", async () => {
  const f = fixture();
  writeFileSync(join(f.app, "Contents/MacOS/unexpected"), "unknown executable");
  await expect(stageDesktopPackage(f.root, f.dir, "aarch64", { run: f.run })).rejects.toThrow("MacOS");
  const g = fixture();
  mkdirSync(join(g.app, "Contents/MacOS/pacer-update-helper"));
  await expect(stageDesktopPackage(g.root, g.dir, "aarch64", { run: g.run })).rejects.toThrow();
});

test("only an explicit fixture option stages the fixture bundle identifier", async () => {
  const f = fixture(), plist = join(f.app, "Contents/Info.plist");
  writeFileSync(plist, readFileSync(plist, "utf8").replace("<string>dev.pacer.desktop</string>", "<string>dev.pacer.desktop.fixture</string>"));
  await expect(stageDesktopPackage(f.root, f.dir, "aarch64", { run: f.run })).rejects.toThrow("Desktop bundle identity/version mismatch");
  const stage = await stageDesktopPackage(f.root, f.dir, "aarch64", { run: f.run, bundleId: "dev.pacer.desktop.fixture" });
  expect(JSON.parse(readFileSync(join(stage, "pacer.app/Contents/Resources/pacer-release.json"), "utf8")).bundleId).toBe("dev.pacer.desktop.fixture");
  await expect(stageDesktopPackage(f.root, f.dir, "aarch64", { run: f.run, bundleId: "dev.pacer.other" as "dev.pacer.desktop" })).rejects.toThrow("Unsupported desktop bundle identifier");
});
