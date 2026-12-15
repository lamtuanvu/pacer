import { seedDiscoveryOff } from "./discovery-off";
import { readFixtureBundleMetadata } from "./ota-bundle-metadata";
/** Fixed native fixture diagnostics. No caller-provided executable or manager argument. */
import { createHash } from "node:crypto";
import { constants, copyFileSync, existsSync, lstatSync, mkdirSync, readFileSync, readlinkSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { z } from "zod";
import { DarwinAuthority, type NativeProcess } from "../lib/native-os";
import { parseNativeFixture } from "../lib/native-fixture";
import { sameProcess } from "../lib/process-identity";
import { validatePairedFixtureCore } from "./ota-paired-proof";
import { appDigest, initialFixtureVersion, otaFixturePolicy, recordOtaDiagnosticProcess, type OtaRecord } from "./ota";
import { fixtureProcessSchema } from "./ota-exercise-record";
import { installationFingerprint } from "../lib/installation";
import { processIdentity } from "../lib/process-identity";
import type { Installation } from "@pacer/view-model/wire/update-status";
import { ensureNotifierStubs } from "./core";
import { FIXTURE_IDENTIFIERS } from "../lib/desktop-identifiers";
import { parsePlistDictionary } from "../lib/plist";
const digest = (text: string) => createHash("sha256").update(text).digest("hex");
const jobSchema = z.object({ label: z.string(), state: z.enum(["reserved", "intent", "loaded", "retired"]), loaded: z.boolean(), process: fixtureProcessSchema.nullable(), executable: z.string().nullable(), registrationSha256: z.string().regex(/^[a-f0-9]{64}$/).nullable(), registrationText: z.string().max(131072).nullable() }).strict();
export const jobsSchema = z.object({ schema: z.literal(1), jobs: z.array(jobSchema).max(2), desktops: z.array(fixtureProcessSchema).max(128) }).strict();
export type FixtureJobs = z.infer<typeof jobsSchema>;
export function verifyFixtureBaselineRegistration(state: Pick<OtaRecord, "root" | "serviceLabel" | "baselineProcessType">, observed: unknown): void {
  const report = jobsSchema.parse(observed), service = report.jobs.find(job => job.label === state.serviceLabel);
  if (!service || report.jobs.filter(job => job.label === state.serviceLabel).length !== 1 || !service.loaded || !service.process || service.executable !== fixtureExternalCli(state) || !service.registrationText || digest(service.registrationText) !== service.registrationSha256 || parsePlistDictionary(service.registrationText).ProcessType !== state.baselineProcessType) throw Error("Exact attached fixture launch priority is not proven");
}
export function validateFixtureIdentity(state: OtaRecord, value: unknown, role: "cli" | "helper" | "desktop", version: string): void {
  const identity = z.object({ schema: z.literal(1), role: z.literal(role === "helper" ? "update-helper" : role), bundleId: z.literal(role === "cli" ? FIXTURE_IDENTIFIERS.cli : FIXTURE_IDENTIFIERS.desktop), version: z.literal(version), arch: z.literal(state.nativeFixture!.arch), fixture: z.literal(true), otaMode: z.literal("fixture"), fixturePolicySha256: z.literal(digest(JSON.stringify(otaFixturePolicy(state)))), updaterKeySha256: z.string().optional(), fixtureIsolationProtocol: z.number().optional() }).parse(value);
  if (role === "desktop" && identity.fixtureIsolationProtocol !== 1) throw Error("Fixture shell lacks compiled isolation proof");
  if (role !== "cli" && identity.updaterKeySha256 !== state.nativeFixture!.updaterKeySha256) throw Error("Fixture updater key differs from its lease");
}
/** The lease's only external service program; Desktop sees it as attached. */
export const fixtureExternalCli = (state: Pick<OtaRecord, "root">) => join(state.root, "external/pacer");
export const fixtureTakeoverCli = (state: Pick<OtaRecord, "pacerHome">) => join(state.pacerHome, ".local/bin/pacer");
/** Ownership follows the exact registered program: the bundled CLI is managed, the lease's external CLI is attached. */
export function fixtureInstallation(state: OtaRecord, observed: unknown, version: string, ownership?: Installation["ownership"]): Installation {
  const report = jobsSchema.parse(observed), service = report.jobs.find(job => job.label === state.serviceLabel);
  const bundled = join(state.currentApp, "Contents/Resources/pacer"), external = fixtureExternalCli(state);
  if (!service || report.jobs.filter(job => job.label === state.serviceLabel).length !== 1 || !service.loaded || service.state !== "loaded" || !service.process || (service.executable !== bundled && service.executable !== external && service.executable !== fixtureTakeoverCli(state)) || !service.registrationText || digest(service.registrationText) !== service.registrationSha256) throw Error("Exact fixture service is not proven");
  const actual = service.executable === bundled ? "managed" as const : "attached" as const;
  if (ownership && ownership !== actual) throw Error(`Fixture service is ${actual}, not ${ownership}`);
  const identity: Omit<Installation, "id" | "version"> = { appPath: state.currentApp, bundleId: FIXTURE_IDENTIFIERS.desktop, ownerUid: state.ownerUid, arch: state.nativeFixture!.arch, pacerHome: state.pacerHome, port: state.innerPort, serviceLabel: state.serviceLabel, ownership: actual };
  return { ...identity, id: installationFingerprint(identity, service.executable, service.registrationText), version };
}
/**
 * A fixture models an installed user who already finished first-run setup: the desktop
 * only installs or restarts a service after recorded consent (desktop/src-tauri/src/client.rs).
 */
export function seedFixtureConsent(state: Pick<OtaRecord, "pacerHome" | "currentApp">): void {
  const dir = join(state.pacerHome, "Library/Application Support", FIXTURE_IDENTIFIERS.desktop), file = join(dir, "consent.json");
  mkdirSync(dir, { recursive: true, mode: 0o700 });
  seedDiscoveryOff(state.pacerHome);
  if (!existsSync(file)) writeFileSync(file, JSON.stringify({ at: new Date().toISOString().replace(/\.\d{3}Z$/, "Z"), path: false, keep: false }), { mode: 0o600, flag: "wx" });
  // Consent also linked the bundled CLI into ~/.local/bin; without it the desktop asks to relink.
  const bin = join(state.pacerHome, ".local/bin"), link = join(bin, "pacer");
  mkdirSync(bin, { recursive: true, mode: 0o700 });
  if (!lstatExists(link)) symlinkSync(join(state.currentApp, "Contents/Resources/pacer"), link);
}
function lstatExists(path: string): boolean {
  try { lstatSync(path); return true; } catch { return false; }
}
/** Every pacer run and desktop launch of the fixture goes through this env, so the recording notifier stubs (state.root/notifier) are installed here, before any child starts, and lead PATH. */
export function fixtureEnvironment(state: OtaRecord): Record<string, string> {
  const stubBin = ensureNotifierStubs(join(state.root, "notifier"));
  return { HOME: state.pacerHome, PACER_HOME: state.pacerHome, PACER_PORT: String(state.innerPort), PACER_DISCOVERY: "off", PATH: `${stubBin}:/usr/bin:/bin:/usr/sbin:/sbin` };
}
async function run(state: OtaRecord, argv: string[]): Promise<string> {
  const child = Bun.spawn(argv, { env: fixtureEnvironment(state), stdin: "ignore", stdout: "pipe", stderr: "pipe", timeout: 30000 });
  let identityError: unknown;
  if (argv[0].startsWith(join(state.root, "diagnostics") + "/") && argv[1] === "--ota-fixture-retire") {
    const observed = processIdentity(child.pid);
    if (observed) try { await recordOtaDiagnosticProcess(state.sessionId, observed); } catch (error) { identityError = error; }
  }
  const [code, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
  if (identityError) throw identityError;
  if (Buffer.byteLength(stdout) > 524288 || Buffer.byteLength(stderr) > 524288) throw Error("Native fixture diagnostic exceeded its bounded output");
  if (code !== 0) throw Error(`Native fixture diagnostic refused (exit ${code}): ${stderr.trim().slice(0, 2048)}`);
  return stdout;
}
function knownFixtureBytes(state: OtaRecord, version?: string): void {
  if (state.phase !== "prepared" || !state.nativeFixture) throw Error("Prepared native fixture required");
  const hashes = version === undefined ? state.sources.map(source => source.sha256) : version === state.nativeFixture.baselineVersion ? [state.sources[0].sha256] : version === state.nativeFixture.candidateVersion ? [state.sources[1].sha256] : [];
  if (!hashes.includes(appDigest(state.currentApp))) throw Error("Fixture bundle bytes differ from both immutable source builds");
}
export async function verifyFixtureBundle(state: OtaRecord, version: string): Promise<void> {
  if (process.platform !== "darwin" || state.phase !== "prepared" || !state.nativeFixture) throw Error("Prepared native macOS fixture required");
  knownFixtureBytes(state, version);
  await run(state, ["/usr/bin/codesign", "--verify", "--deep", "--strict", state.currentApp]);
  for (const [role, binary] of [["cli", "Contents/Resources/pacer"], ["helper", "Contents/Resources/pacer-update-helper"], ["desktop", "Contents/MacOS/pacer"]] as const) validateFixtureIdentity(state, JSON.parse(await run(state, [join(state.currentApp, binary), "--pacer-identity"])), role, version);
  if (version === state.nativeFixture.candidateVersion) {
    const metadata = JSON.parse(readFixtureBundleMetadata(state.currentApp));
    const core = join(state.currentApp, "Contents/Resources/pacer-core"), sourceCore = join(state.sources[1].path, "Contents/Resources/pacer-core");
    const info = lstatSync(core);
    if (!info.isFile() || info.isSymbolicLink() || info.uid !== state.ownerUid || info.nlink !== 1 || (info.mode & 0o111) === 0) throw Error("Candidate core is not an owned executable");
    const bytes = readFileSync(core);
    validatePairedFixtureCore(metadata, state.nativeFixture.arch, bytes, readFileSync(sourceCore));
    await run(state, ["/usr/bin/codesign", "--verify", "--strict", core]);
    validateFixtureIdentity(state, JSON.parse(await run(state, [core, "--pacer-identity"])), "cli", version);
  }

}
export async function inspectFixtureJobs(state: OtaRecord, retire = false): Promise<FixtureJobs> {
  knownFixtureBytes(state);
  // Static verification precedes execution; the compiled helper separately proves
  // its role, live lease, both exact job definitions and loaded process identity.
  await run(state, ["/usr/bin/codesign", "--verify", "--deep", "--strict", state.currentApp]);
  const helper = join(state.currentApp, "Contents/Resources/pacer-update-helper");
  const identity = JSON.parse(await run(state, [helper, "--pacer-identity"]));
  if (![state.nativeFixture?.baselineVersion, state.nativeFixture?.candidateVersion].includes(identity.version)) throw Error("Unknown fixture helper version");
  validateFixtureIdentity(state, identity, "helper", identity.version);
  const report = jobsSchema.parse(JSON.parse(await run(state, [helper, retire ? "--ota-fixture-retire" : "--ota-fixture-inspect"])));
  if (report.jobs.length !== 2 || report.jobs[0].label !== state.serviceLabel || report.jobs[1].label !== state.recoveryLabel) throw Error("Fixture inspector returned foreign jobs");
  return report;
}

/** Install the lease's fixed external service registration through the compiled helper. */
export async function attachFixtureService(state: OtaRecord): Promise<FixtureJobs> {
  seedDiscoveryOff(state.pacerHome);
  knownFixtureBytes(state);
  await run(state, ["/usr/bin/codesign", "--verify", "--deep", "--strict", state.currentApp]);
  await run(state, ["/usr/bin/codesign", "--verify", "--strict", fixtureExternalCli(state)]);
  const helper = join(state.currentApp, "Contents/Resources/pacer-update-helper");
  validateFixtureIdentity(state, JSON.parse(await run(state, [helper, "--pacer-identity"])), "helper", initialFixtureVersion(state));
  const report = jobsSchema.parse(JSON.parse(await run(state, [helper, state.baselineProcessType === "Standard" ? "--ota-fixture-attach-standard" : "--ota-fixture-attach"])));
  if (report.jobs.length !== 2 || report.jobs[0].label !== state.serviceLabel || report.jobs[1].label !== state.recoveryLabel) throw Error("Fixture attach returned foreign jobs");
  verifyFixtureBaselineRegistration(state, report);
  return report;
}

export async function attachFixtureTakeover(state: OtaRecord): Promise<FixtureJobs> {
  seedDiscoveryOff(state.pacerHome);
  if (!state.nativeFixture?.signingCertSha1) throw Error("Takeover requires a certificate-pinned fixture lease");
  knownFixtureBytes(state, state.nativeFixture.candidateVersion);
  await run(state, ["/usr/bin/codesign", "--verify", "--deep", "--strict", state.currentApp]);
  const link = fixtureTakeoverCli(state), bin = join(state.pacerHome, ".local/bin");
  mkdirSync(bin, { recursive: true, mode: 0o700 });
  if (lstatExists(link)) throw Error("Takeover command path already exists");
  // The external command is ad hoc signed, while the candidate desktop and
  // helper are certificate signed and pinned to this lease.
  const staged = join(state.root, "external/takeover-pacer");
  const entry = state.external.find(file => file.path === staged);
  if (!entry || createHash("sha256").update(readFileSync(staged)).digest("hex") !== entry.sha256) throw Error("Takeover CLI differs from immutable lease");
  copyFileSync(staged, link, constants.COPYFILE_EXCL);
  await run(state, ["/usr/bin/codesign", "--verify", "--strict", link]);
  const helper = join(state.currentApp, "Contents/Resources/pacer-update-helper");
  validateFixtureIdentity(state, JSON.parse(await run(state, [helper, "--pacer-identity"])), "helper", state.nativeFixture.candidateVersion);
  const report = jobsSchema.parse(JSON.parse(await run(state, [helper, "--ota-fixture-attach-takeover"])));
  if (report.jobs.length !== 2 || report.jobs[0].label !== state.serviceLabel) throw Error("Takeover attach returned foreign jobs");
  return report;
}

/** Seed owner=desktop + app-owned terminal link + registration naming that link. */
export async function attachFixtureOwnLink(state: OtaRecord): Promise<FixtureJobs> {
  seedDiscoveryOff(state.pacerHome);
  if (!state.nativeFixture?.signingCertSha1) throw Error("Own-link repair requires a certificate-pinned fixture lease");
  knownFixtureBytes(state, state.nativeFixture.candidateVersion);
  await run(state, ["/usr/bin/codesign", "--verify", "--deep", "--strict", state.currentApp]);
  const link = fixtureTakeoverCli(state), bin = join(state.pacerHome, ".local/bin");
  mkdirSync(bin, { recursive: true, mode: 0o700 });
  if (lstatExists(link)) throw Error("Own-link command path already exists");
  const helper = join(state.currentApp, "Contents/Resources/pacer-update-helper");
  validateFixtureIdentity(state, JSON.parse(await run(state, [helper, "--pacer-identity"])), "helper", state.nativeFixture.candidateVersion);
  const report = jobsSchema.parse(JSON.parse(await run(state, [helper, "--ota-fixture-attach-own-link"])));
  if (report.jobs.length !== 2 || report.jobs[0].label !== state.serviceLabel) throw Error("Own-link attach returned foreign jobs");
  const bundled = join(state.currentApp, "Contents/Resources/pacer");
  if (!lstatSync(link).isSymbolicLink() || readlinkSync(link) !== bundled) throw Error("Own-link attach did not create the app-owned symlink");
  if (!report.jobs[0].loaded || !report.jobs[0].process) throw Error("Own-link service was not loaded");
  return report;
}

/** Retire a never-ready baseline through either its signed attached service or fixed diagnostic lease. */
export async function retireFixtureStartupJobs(state: OtaRecord): Promise<FixtureJobs> {
  const { signedAttachedStartup, validateDiagnosticFiles } = await import("./ota-diagnostics");
  if (signedAttachedStartup(state)) {
    const before = await inspectFixtureJobs(state);
    fixtureInstallation(state, before, state.nativeFixture!.baselineVersion, "attached");
    const source = before.jobs[0].process;
    if (!source || state.registrations[0].processes.length !== 1 || !sameProcess(source, state.registrations[0].processes[0])) throw Error("Exact attached startup service is unproven");
    return inspectFixtureJobs(state, true);
  }
  if (!state.diagnostics || !state.nativeFixture || state.exercise || state.runtime?.state !== "starting" || state.runtime.request !== null) throw Error("No fixed startup cleanup diagnostic is recorded");
  const directory = join(state.root, "diagnostics");
  validateDiagnosticFiles(directory, state.diagnostics, digest(JSON.stringify(otaFixturePolicy(state))));
  for (const name of ["pacer-startup-cleanup", "pacer-update-helper", ...(state.diagnostics.nativeShimSha256 ? ["libpacer-native.dylib"] : [])]) await run(state, ["/usr/bin/codesign", "--verify", "--strict", join(directory, name)]);
  const helper = join(directory, "pacer-update-helper");
  validateFixtureIdentity(state, JSON.parse(await run(state, [helper, "--pacer-identity"])), "helper", state.nativeFixture.baselineVersion);
  validateDiagnosticFiles(directory, state.diagnostics, digest(JSON.stringify(otaFixturePolicy(state))));
  return jobsSchema.parse(JSON.parse(await run(state, [helper, "--ota-fixture-retire"])));
}

/** Read-only fixture certificate validation; never enables production authority. */
export function verifyPairedFixtureCode(state: OtaRecord, participants: { root: NativeProcess; core: NativeProcess }): void {
  const policy = parseNativeFixture(JSON.stringify(otaFixturePolicy(state)));
  if (!policy.signingCertSha1 || !/^[0-9A-F]{40}$/.test(policy.signingCertSha1)) throw Error("Paired live proof requires the fixture certificate pin");
  const authority = new DarwinAuthority({}, policy); // Fresh per observation; no reused process verdicts.
  for (const [value, name] of [[participants.root, "pacer"], [participants.core, "pacer-core"]] as const) {
    const path = join(state.currentApp, "Contents/Resources", name);
    if (value.executable !== path || value.uid !== state.ownerUid) throw Error("Paired code proof path or owner changed");
    authority.verifyStatic(path, "cli");
    const verified = authority.verifyProcess(value.process, "cli");
    if (!sameProcess(verified.process, value.process) || verified.executable !== path || verified.parentPid !== value.parentPid || verified.uid !== value.uid) throw Error("Paired code proof incarnation changed");
  }
}
