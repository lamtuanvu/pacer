import { createHash, createPublicKey, verify } from "node:crypto";
import { lstatSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { z } from "zod";
import { compareVersions } from "../../src/update/version";
import { verifyProductionArchive, verifyProductionDiskImage } from "./desktop-verify";
import { validSignerPins, type SignerPins } from "../../src/update/desktop/signer-requirement";
import { FIXTURE_IDENTIFIERS } from "../../src/update/desktop/bundle-identity";
import { isNightlyVersion } from "./nightly";

/** The desktop update channels. Each has one feed file on the `desktop-updates` branch and one compiled feed URL. */
export type DesktopChannel = "stable" | "nightly";
export const DESKTOP_FEED_FILE: Record<DesktopChannel, string> = { stable: "stable.json", nightly: "nightly.json" };
export const DESKTOP_FEED_URLS: Record<DesktopChannel, string> = {
  stable: "https://raw.githubusercontent.com/lamtuanvu/pacer/desktop-updates/stable.json",
  nightly: "https://raw.githubusercontent.com/lamtuanvu/pacer/desktop-updates/nightly.json",
};
export const DESKTOP_FEED_URL = DESKTOP_FEED_URLS.stable;
/**
 * The feed the app's own updater reads (ADR 0034). It carries the same document as the
 * first-generation feed, which is the Tauri static format with extra fields. The two are
 * separate files so the first-generation feed can stop advancing when the old updater's
 * machinery is deleted, without stranding versions that still read it.
 */
export const DESKTOP_FEED_FILE_2: Record<DesktopChannel, string> = { stable: "stable-2.json", nightly: "nightly-2.json" };
export const DESKTOP_ARCHES = ["aarch64", "x86_64"] as const;
export type DesktopArch = typeof DESKTOP_ARCHES[number];
export type BundleMetadata = { schema: number; version: string; arch: string; bundleId: string; protocolMajors: number[]; admissionProtocol: number; nativeTransportAbi: number; rollbackCompatible: boolean; fixture: boolean };
/** Verified app metadata plus the content digest that binds the disk image to the update archive. */
export type VerifiedDesktopApp = BundleMetadata & { appTree: string };
export interface DesktopReleaseOptions {
  mode: "production" | "fixture";
  publicKey: string;
  /** Compiled signer pins the archives must satisfy (Team ID, interim certificate, or both). */
  pins: SignerPins;
  /** Only explicit fixture mode may replace macOS validation. Production always uses the actual OS verifier. */
  verifyArchive?: (bytes: Uint8Array, arch: DesktopArch) => Promise<VerifiedDesktopApp>;
  verifyDiskImage?: (bytes: Uint8Array, arch: DesktopArch) => Promise<VerifiedDesktopApp>;
}
export interface DesktopPublisher {
  readonly mode: "production" | "fixture";
  readAsset(name: string): Promise<Uint8Array | null>;
  createAsset(name: string, bytes: Uint8Array): Promise<void>;
  readFeed(): Promise<{ head: string | null; feed: string | null }>;
  compareAndSwap(expected: string | null, feed: string): Promise<void>;
  /** Make the second-generation feed file equal `feed`. Idempotent. */
  mirrorFeed(feed: string): Promise<void>;
}
export function desktopAssetName(version: string, arch: DesktopArch, channel: DesktopChannel = "stable"): string { channelVersion(channel, version); return `desktop-pacer-${version}-darwin-${arch}.app.tar.gz`; }
/** First-install download only; the updater feed never references it. */
export function desktopDiskImageName(version: string, arch: DesktopArch, channel: DesktopChannel = "stable"): string { channelVersion(channel, version); return `desktop-pacer-${version}-darwin-${arch}.dmg`; }
export function stableVersion(version: string): void {
  if (!/^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/.test(version)) throw Error("Desktop stable releases require a stable semantic version");
}
/** Each feed accepts only its own channel's versions: `X.Y.Z` for stable, `X.Y.Z-nightly.N` for nightly. */
export function channelVersion(channel: DesktopChannel, version: string): void {
  if (channel === "stable") stableVersion(version);
  else if (channel !== "nightly" || !isNightlyVersion(version)) throw Error("Desktop nightly releases require a nightly version (X.Y.Z-nightly.YYYYMMDDHHmm)");
}
export const digest = (bytes: Uint8Array) => createHash("sha256").update(bytes).digest("hex");
function base64(text: string): Buffer {
  if (!text || text.length > 16384 || !/^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?$/.test(text)) throw Error("Invalid updater signature encoding");
  return Buffer.from(text, "base64");
}
/** Minisign ED prehash + global trusted-comment signature, matching minisign-verify0.3.0. */
export function verifyUpdateSignature(bytes: Uint8Array, signature: string, publicKey: string, version: string, channel: DesktopChannel = "stable"): void {
  channelVersion(channel, version);
  const publicLines = base64(publicKey.trim()).toString("utf8").trimEnd().split("\n");
  const lines = base64(signature.trim()).toString("utf8").trimEnd().split("\n");
  if (publicLines.length !== 2 || lines.length !== 4 || !publicLines[0].startsWith("untrusted comment: ") || !lines[0].startsWith("untrusted comment: ") || !lines[2].startsWith("trusted comment: ")) throw Error("Invalid updater signature envelope");
  const key = base64(publicLines[1]), packet = base64(lines[1]), global = base64(lines[3]);
  if (key.length !== 42 || key.subarray(0, 2).toString() !== "Ed" || packet.length !== 74 || packet.subarray(0, 2).toString() !== "ED" || global.length !== 64 || !key.subarray(2, 10).equals(packet.subarray(2, 10))) throw Error("Invalid updater key/signature identity");
  const trusted = lines[2].slice(17), versions = trusted.split("\t").filter(field => field.startsWith("version:"));
  if (versions.length !== 1 || versions[0] !== `version:${version}` || /[\r\n]/.test(trusted)) throw Error("Updater signature does not bind the intended version");
  const publicObject = createPublicKey({ key: Buffer.concat([Buffer.from("302a300506032b6570032100", "hex"), key.subarray(10)]), format: "der", type: "spki" });
  const sig = packet.subarray(10);
  if (!verify(null, createHash("blake2b512").update(bytes).digest(), publicObject, sig) ||
      !verify(null, Buffer.concat([sig, Buffer.from(trusted)]), publicObject, global)) throw Error("Invalid updater artifact signature");
}
function input(path: string, max = 512 * 1024 * 1024): Buffer {
  const info = lstatSync(path);
  if (!info.isFile() || info.isSymbolicLink() || info.size <= 0 || info.size > max) throw Error("Invalid desktop release input");
  return readFileSync(path);
}
const releaseSchema = z.object({ schema: z.literal(1), version: z.string(), notes: z.string().refine(text => Buffer.byteLength(text, "utf8") <= 32768, "Desktop notes exceed native wire limit"), pub_date: z.iso.datetime() }).strict();
function productionOptions(): DesktopReleaseOptions {
  const publicKey = process.env.PACER_OTA_PUBLIC_KEY, pins = { appleTeamId: process.env.PACER_APPLE_TEAM_ID || null, signingCertSha1: process.env.PACER_SIGNING_CERT_SHA1 || null };
  if (!publicKey || !validSignerPins(pins)) throw Error("Production desktop trust inputs are not configured");
  return { mode: "production", publicKey, pins };
}
async function validate(releaseDir: string, version: string, options: DesktopReleaseOptions, channel: DesktopChannel) {
  channelVersion(channel, version);
  if (!options.publicKey || !validSignerPins(options.pins)) throw Error("Invalid desktop trust inputs");
  if (options.mode === "production" && (options.verifyArchive || options.verifyDiskImage)) throw Error("Production desktop validation cannot use a fixture verifier");
  const manifestName = `desktop-release-${version}.json`, manifestBytes = input(join(releaseDir, manifestName), 128 * 1024);
  const manifest = releaseSchema.parse(JSON.parse(manifestBytes.toString("utf8")));
  if (manifest.version !== version) throw Error("Desktop release manifest version mismatch");
  const assets = new Map<string, Uint8Array>([[manifestName, manifestBytes]]);
  const platforms: Record<string, unknown> = {};
  for (const arch of DESKTOP_ARCHES) {
    const name = desktopAssetName(version, arch, channel), bytes = input(join(releaseDir, name)), signatureBytes = input(join(releaseDir, name + ".sig"), 8193), signature = signatureBytes.toString("utf8").trim();
    if (signature.length > 8192) throw Error("Desktop signature exceeds native wire limit");
    verifyUpdateSignature(bytes, signature, options.publicKey, version, channel);
    const metadata = options.mode === "fixture" ? await options.verifyArchive?.(bytes, arch) : await verifyProductionArchive(bytes, arch, options.pins);
    if (!metadata || metadata.schema !== 1 || metadata.version !== version || metadata.arch !== arch || metadata.bundleId !== (options.mode === "fixture" ? FIXTURE_IDENTIFIERS.desktop : "dev.pacer.desktop") ||
        metadata.protocolMajors.length !== 1 || metadata.protocolMajors[0] !== 3 || metadata.admissionProtocol !== 1 || metadata.nativeTransportAbi !== 1 || !metadata.rollbackCompatible || metadata.fixture !== (options.mode === "fixture")) throw Error("Signed desktop metadata/identity mismatch");
    platforms[`darwin-${arch}`] = { url: `https://github.com/lamtuanvu/pacer/releases/download/v${version}/${name}`, signature, sha256: digest(bytes), bundleId: metadata.bundleId, protocolMajors: metadata.protocolMajors, admissionProtocol: 1, rollbackCompatible: true };
    const imageName = desktopDiskImageName(version, arch, channel), image = input(join(releaseDir, imageName));
    const mounted = options.mode === "fixture" ? await options.verifyDiskImage?.(image, arch) : await verifyProductionDiskImage(image, arch, options.pins);
    if (!mounted || !/^[a-f0-9]{64}$/.test(metadata.appTree) || mounted.appTree !== metadata.appTree) throw Error("Desktop disk image does not contain the signed update app");
    assets.set(name, bytes); assets.set(name + ".sig", signatureBytes); assets.set(imageName, image);
  }
  return { feed: JSON.stringify({ ...manifest, platforms }, null, 2) + "\n", assets };
}
export async function validateDesktopRelease(releaseDir: string, version: string, options = productionOptions(), channel: DesktopChannel = "stable"): Promise<void> { await validate(releaseDir, version, options, channel); }
export async function buildDesktopFeed(releaseDir: string, version: string, options = productionOptions(), channel: DesktopChannel = "stable"): Promise<string> { return (await validate(releaseDir, version, options, channel)).feed; }
export async function publishDesktopRelease(releaseDir: string, version: string, publisher: DesktopPublisher, options = productionOptions(), channel: DesktopChannel = "stable"): Promise<void> {
  if (publisher.mode !== options.mode) throw Error("A fixture cannot authorize production publication");
  const validated = await validate(releaseDir, version, options, channel);
  const previous = await publisher.readFeed();
  if (previous.feed) {
    const old = JSON.parse(previous.feed); channelVersion(channel, old.version);
    if (compareVersions(old.version, version) > 0) throw Error(`Desktop promotion cannot downgrade the ${channel} feed`);
  }
  for (const [name, bytes] of validated.assets) {
    let existing = await publisher.readAsset(name);
    if (!existing) {
      try { await publisher.createAsset(name, bytes); }
      catch (error) { if (!await publisher.readAsset(name)) throw error; }
      existing = await publisher.readAsset(name);
    }
    if (!existing || existing.byteLength !== bytes.byteLength || digest(existing) !== digest(bytes)) throw Error(`Desktop immutable asset conflict: ${name}`);
  }
  if (previous.feed !== validated.feed) {
    if (previous.feed && JSON.parse(previous.feed).version === version) throw Error("Desktop immutable version conflict");
    try { await publisher.compareAndSwap(previous.head, validated.feed); }
    catch (error) { if ((await publisher.readFeed()).feed !== validated.feed) throw error; }
  }
  // After the first-generation feed, so a rerun that finds it already promoted still completes the mirror.
  await publisher.mirrorFeed(validated.feed);
}
