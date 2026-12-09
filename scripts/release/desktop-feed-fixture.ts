#!/usr/bin/env bun
/** Local release-pipeline exercise only. These data-only packages are never native OTA candidates. */
import { mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { gunzipSync } from "node:zlib";
import { buildDesktopFeed, DESKTOP_ARCHES, DESKTOP_FEED_FILE, FROZEN_DESKTOP_FEED_FILE, desktopAssetName, desktopDiskImageName, digest, publishDesktopRelease, type DesktopChannel, type DesktopReleaseOptions } from "./desktop-feed";
import { localFixturePublisher } from "./desktop-publisher";
import { localFeedFilePublisher } from "./cli-feed";
import { FIXTURE_IDENTIFIERS } from "../../src/install/bundle-identity";

export async function fixtureFeedDryRun(root: string) {
  root = resolve(root);
  mkdirSync(dirname(root), { recursive: true, mode: 0o700 });
  // Still require a new output directory; never reuse an existing fixture.
  mkdirSync(root, { mode: 0o700 });
  const privateDir = join(root, "private"), release = join(root, "release"), version = "0.0.1", key = join(privateDir, "fixture.key");
  const nightlyRelease = join(root, "release-nightly"), nightlyVersion = "0.1.0-nightly.202611170000";
  mkdirSync(privateDir, { mode: 0o700 }); mkdirSync(release, { mode: 0o700 }); mkdirSync(nightlyRelease, { mode: 0o700 });
  const cli = resolve(import.meta.dir, "../../desktop/node_modules/@tauri-apps/cli/tauri.js");
  async function signer(args: string[]) {
    const p = Bun.spawn([process.execPath, cli, ...args], { stdin: "ignore", stdout: "pipe", stderr: "pipe", env: { PATH: process.env.PATH, HOME: privateDir, CI: "true" } });
    const [code, stdout] = await Promise.all([p.exited, new Response(p.stdout).text(), new Response(p.stderr).text()]);
    if (code) throw Error("Fixture signer failed");
    return stdout.trim();
  }
  let signatures = 0;
  try {
    if (await signer(["--version"]) !== "tauri-cli 2.12.3") throw Error("Fixture requires pinned Tauri CLI 2.12.3");
    await signer(["signer", "generate", "--ci", "--password", "disposable-fixture", "--write-keys", key]);
    const publicKey = readFileSync(key + ".pub", "utf8").trim();
    async function prepare(dir: string, version: string, channel: DesktopChannel) {
      writeFileSync(join(dir, `desktop-release-${version}.json`), JSON.stringify({ schema: 1, version, notes: "Explicit local release fixture; not an installable app", pub_date: "2026-10-19T00:00:00Z" }));
      for (const arch of DESKTOP_ARCHES) {
        const metadata = { schema: 1, version, arch, bundleId: FIXTURE_IDENTIFIERS.desktop, protocolMajors: [3], admissionProtocol: 1, rollbackCompatible: true, fixture: true };
        const artifact = join(dir, desktopAssetName(version, arch, channel));
        // Build an explicit data fixture archive. No native manager or executable is represented as exercised.
        const archive = new Bun.Archive({ "pacer.app/Contents/Resources/pacer-release.json": JSON.stringify(metadata), "FIXTURE-ONLY.txt": "Data-only release fixture; never install" }, { compress: "gzip" });
        await Bun.write(artifact, await archive.blob());
        // The data-only disk image fixture carries the same entries; it is never mounted.
        await Bun.write(join(dir, desktopDiskImageName(version, arch, channel)), await archive.blob());
        await signer(["signer", "sign", "--private-key-path", key, "--password", "disposable-fixture", "--app-version", version, artifact]);
        signatures++;
      }
    }
    await prepare(release, version, "stable");
    const verify = async (bytes: Uint8Array) => {
      const file = (await new Bun.Archive(gunzipSync(bytes)).files()).get("pacer.app/Contents/Resources/pacer-release.json");
      if (!file) throw Error("Missing fixture metadata");
      const text = await file.text();
      return { ...JSON.parse(text), appTree: digest(Buffer.from(text)) };
    };
    const options: DesktopReleaseOptions = { mode: "fixture", publicKey, pins: { appleTeamId: "FIXTURE123" }, verifyArchive: verify, verifyDiskImage: verify };
    const publisher = await localFixturePublisher(join(root, "local"), version);
    await publishDesktopRelease(release, version, publisher, options);
    const first = await publisher.readFeed();
    await publishDesktopRelease(release, version, publisher, options);
    if ((await publisher.readFeed()).head !== first.head) throw Error("Fixture retry changed feed");
    const feed = await buildDesktopFeed(release, version, options);
    writeFileSync(join(root, DESKTOP_FEED_FILE.stable), feed);
    // Nightly pass: the same local feed repository gains nightly-2.json and keeps stable-2.json byte for byte.
    await prepare(nightlyRelease, nightlyVersion, "nightly");
    const nightlyPublisher = await localFixturePublisher(join(root, "local"), nightlyVersion, "nightly");
    await publishDesktopRelease(nightlyRelease, nightlyVersion, nightlyPublisher, options, "nightly");
    const nightlyFirst = await nightlyPublisher.readFeed();
    await publishDesktopRelease(nightlyRelease, nightlyVersion, nightlyPublisher, options, "nightly");
    if ((await nightlyPublisher.readFeed()).head !== nightlyFirst.head) throw Error("Fixture nightly retry changed feed");
    if ((await publisher.readFeed()).feed !== feed) throw Error("Fixture nightly promotion changed stable-2.json");
    const nightlyFeed = await buildDesktopFeed(nightlyRelease, nightlyVersion, options, "nightly");
    if (nightlyFirst.feed !== nightlyFeed) throw Error("Fixture nightly feed mismatch");
    writeFileSync(join(root, DESKTOP_FEED_FILE.nightly), nightlyFeed);
    // The release writes only the app updater's feeds (ADR 0034); the first-generation ones stay frozen.
    const repository = localFeedFilePublisher(join(root, "local", "feed.git"));
    for (const channel of ["stable", "nightly"] as const) {
      const written = (await repository.readFile(DESKTOP_FEED_FILE[channel])).text;
      if (written !== (channel === "stable" ? feed : nightlyFeed)) throw Error(`Fixture ${DESKTOP_FEED_FILE[channel]} differs from the published feed`);
      if ((await repository.readFile(FROZEN_DESKTOP_FEED_FILE[channel])).text !== null) throw Error(`Fixture wrote the frozen ${FROZEN_DESKTOP_FEED_FILE[channel]}`);
    }
    const report = { mode: "fixture", signatures, immutableRetry: "PASS", cas: "PASS", nightly: "PASS", frozenFirstGeneration: "PASS", feedSha256: digest(Buffer.from(feed)), feeds: Object.fromEntries(Object.values(DESKTOP_FEED_FILE).map(name => [name, digest(readFileSync(join(root, name)))])), production: "UNVERIFIED", native: "UNVERIFIED", detail: "Real Tauri signatures and local Git CAS; data-only archives and disk images, no Apple signing/notarization/native installation or remote publication" };
    writeFileSync(join(root, "report.json"), JSON.stringify(report, null, 2) + "\n");
    return report;
  } finally { rmSync(privateDir, { recursive: true, force: true }); }
}
if (import.meta.main) {
  try {
    const [flag, out] = process.argv.slice(2);
    if (flag !== "--fixture" || !out || process.argv.length !== 4) throw Error("usage: desktop-feed-fixture.ts --fixture <new-local-output-directory>");
    console.log(JSON.stringify(await fixtureFeedDryRun(out), null, 2));
  } catch (error) { console.error((error as Error).message); process.exit(1); }
}
