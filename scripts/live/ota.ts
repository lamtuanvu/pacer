/**
 * The fixture lease: compile coordinates for desktop fixture builds (`live app-update`) that run
 * only against this sandbox's home, inner port and launchd labels. Its policy is compiled into the
 * fixture CLI as `PACER_OTA_FIXTURE_POLICY` (src/service/native-fixture.ts parses it). The lease
 * lives in `<sandbox>/ota/record.json`; `live down` removes its disposable copies.
 */
import { createHash, randomBytes } from "node:crypto";
import { closeSync, constants, cpSync, existsSync, fsyncSync, lstatSync, mkdirSync, openSync, readFileSync, readdirSync, readlinkSync, realpathSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { isAbsolute, join, relative, resolve } from "node:path";
import { z } from "zod";
import { liveRoot, loadSession, record, type Session } from "./core";
import { withOtaLedgerLock } from "./ota-lock";

/** Scripts-only coordinates; none are production runtime/env options. */
export interface OtaOptions { base?: string; realHome?: string; platform?: "darwin" | "linux" }
const hash = z.string().regex(/^[a-f0-9]{64}$/);
const source = z.object({ path: z.string(), sha256: hash.nullable() }).strict();
const buildIntent = z.object({ schema: z.literal(1), kind: z.literal("native-build"), buildRoot: z.string(), baselineVersion: z.literal("0.2.3"), candidateVersion: z.literal("0.2.4"), arch: z.enum(["aarch64", "x86_64"]), updaterKeySha256: hash, signingCertSha1: z.string().regex(/^[0-9A-F]{40}$/).optional() }).strict();
// Not strict: records written by the old desktop updater's harness carry more fields; they still clean up.
const schema = z.object({
  schema: z.literal(1), sessionId: z.string(), root: z.string(), ownerUid: z.number().int(), nonce: z.string().regex(/^[a-f0-9]{32}$/),
  phase: z.enum(["building", "preparing", "prepared", "cleaned"]), pacerHome: z.string(), port: z.number().int(), innerPort: z.number().int(),
  currentApp: z.string(), candidateApp: z.string(), serviceLabel: z.string(), recoveryLabel: z.string(),
  sources: z.tuple([source, source]), registrationBefore: hash.nullable(), nativeFixture: buildIntent.nullable(),
}).refine(state => state.phase === "building" ? state.nativeFixture !== null && state.sources.every(source => source.sha256 === null) : state.sources.every(source => source.sha256 !== null), "Source fingerprints are required outside building");
export type OtaRecord = z.infer<typeof schema>;

/** The compiled fixture policy (`PACER_OTA_FIXTURE_POLICY`). Its JSON shape is fixed by src/service/native-fixture.ts. */
export function otaFixturePolicy(state: OtaRecord) {
  const cert = state.nativeFixture?.signingCertSha1;
  return { schema: 1 as const, root: state.root, nonce: state.nonce, home: state.pacerHome, port: state.innerPort, currentApp: state.currentApp, serviceLabel: state.serviceLabel, recoveryLabel: state.recoveryLabel, uid: state.ownerUid, ...(cert ? { signingCertSha1: cert } : {}) };
}
/** Reserve compile coordinates only. A building lease grants no runtime capability. */
export function reserveOtaBuild(id: string, arch: "aarch64" | "x86_64", updaterKeySha256: string, options: OtaOptions = {}, signingCertSha1?: string): OtaRecord {
  const session = sessionFor(id, options), root = join(session.root, "ota"), nonce = randomBytes(16).toString("hex");
  const nativeFixture = buildIntent.parse({ schema: 1, kind: "native-build", buildRoot: join(root, "build"), baselineVersion: "0.2.3", candidateVersion: "0.2.4", arch, updaterKeySha256, ...(signingCertSha1 ? { signingCertSha1 } : {}) });
  const state: OtaRecord = { schema: 1, sessionId: id, root, nonce, ownerUid: uid(), phase: "building", pacerHome: join(session.root, "home"), port: session.port, innerPort: session.innerPort!,
    currentApp: join(root, "current.app"), candidateApp: join(root, "candidate.app"), serviceLabel: `com.pacer.live.${nonce}.service`, recoveryLabel: `com.pacer.live.${nonce}.recovery`,
    sources: [{ path: join(root, "build/baseline/pacer.app"), sha256: null }, { path: join(root, "build/candidate/pacer.app"), sha256: null }], registrationBefore: registrationDigest(options), nativeFixture };
  mkdirSync(root, { mode: 0o700 });
  persist(session, state);
  mkdirSync(nativeFixture.buildRoot, { mode: 0o700 });
  return readOtaRecord(id, options);
}
/** Fingerprint both built apps and install A (the baseline) as the lease's current app. */
export function finishOtaBuild(id: string, options: OtaOptions = {}): void {
  const session = sessionFor(id, options), state = readOtaRecord(id, options);
  if (state.phase !== "building" || !state.nativeFixture) throw Error("Fixture build is not available for finalization");
  unchanged(state, options);
  for (const source of state.sources) source.sha256 = appDigest(source.path);
  cpSync(state.sources[0].path, state.currentApp, { recursive: true, dereference: false, verbatimSymlinks: true, errorOnExist: true, force: false });
  if (appDigest(state.currentApp) !== state.sources[0].sha256) throw Error("Fixture copy changed");
  unchanged(state, options); state.phase = "prepared"; persist(session, state);
  readOtaRecord(id, options);
  record(session, { kind: "note", behavior: "Desktop fixture build", surface: "harness", verdict: "PASS", text: "Exact compile lease finalized with immutable bundle fingerprints." });
}

const present = (path: string) => lstatSync(path, { throwIfNoEntry: false }) !== undefined;
const uid = () => process.getuid?.() ?? -1;
function inside(parent: string, path: string): boolean { const part = relative(parent, path); return part !== "" && part !== ".." && !part.startsWith("../") && !isAbsolute(part); }
function owned(path: string, kind: "directory" | "file", privateMode = false): void {
  const stat = lstatSync(path);
  if (stat.isSymbolicLink() || stat.uid !== uid() || !(kind === "directory" ? stat.isDirectory() : stat.isFile() && stat.nlink === 1) ||
      (privateMode && (stat.mode & 0o077) !== 0)) throw Error("The fixture lease requires an owned, canonical private sandbox resource");
}
function canonical(path: string): string {
  const absolute = resolve(path);
  if (realpathSync(absolute) !== absolute) throw Error("The fixture lease refuses symlinked sandbox paths");
  return absolute;
}
function sessionFor(id: string, options: OtaOptions, allowStopped = false): Session {
  const base = canonical(options.base ?? liveRoot), session = loadSession(id, base);
  canonical(session.root); owned(session.root, "directory", true); owned(join(session.root, "session.json"), "file", true);
  for (const dir of ["home", "evidence"]) { canonical(join(session.root, dir)); owned(join(session.root, dir), "directory", true); }
  if (!session.innerPort || session.seed || (session.stopped && !allowStopped)) throw Error("The fixture lease requires an unseeded sandbox with separate guarded ports");
  return session;
}
function registrationPath(options: OtaOptions): string {
  const home = options.realHome ?? homedir();
  return (options.platform ?? process.platform) === "darwin" ? join(home, "Library/LaunchAgents/com.pacer.serve.plist") : join(home, ".config/systemd/user/pacer-serve.service");
}
/** The real service registration's bytes; the lease refuses to act once they change. */
function registrationDigest(options: OtaOptions): string | null {
  const path = registrationPath(options);
  if (!present(path)) return null;
  owned(path, "file");
  if (lstatSync(path).size > 256 * 1024) throw Error("Real registration exceeds inspection limit");
  return createHash("sha256").update(readFileSync(path)).digest("hex");
}
/** Preserve relative framework symlinks only when they resolve inside this bundle. */
export function appDigest(app: string): string {
  canonical(app); owned(app, "directory");
  const sum = createHash("sha256");
  function walk(path: string): void {
    const stat = lstatSync(path), name = relative(app, path);
    if (stat.uid !== uid()) throw Error("Fixture app contains unowned resources");
    sum.update(JSON.stringify([name, stat.mode & 0o777, stat.isFile() ? stat.size : null]));
    if (stat.isSymbolicLink()) {
      const target = readlinkSync(path);
      if (isAbsolute(target) || !inside(app, realpathSync(path))) throw Error("Fixture symlink escapes app");
      sum.update("link:" + JSON.stringify(target));
    } else if (stat.isDirectory()) {
      sum.update("dir"); for (const entry of readdirSync(path).sort()) walk(join(path, entry));
    } else if (stat.isFile()) { sum.update("file:"); sum.update(readFileSync(path)); }
    else throw Error("Fixture app contains unsupported resources");
  }
  walk(app); return sum.digest("hex");
}
const statePath = (session: Session) => join(session.root, "ota/record.json");
function persist(session: Session, state: OtaRecord): void {
  const path = statePath(session), temporary = `${path}.${randomBytes(16).toString("hex")}.tmp`;
  const fd = openSync(temporary, constants.O_WRONLY | constants.O_CREAT | constants.O_EXCL | constants.O_NOFOLLOW, 0o600);
  try { writeFileSync(fd, JSON.stringify(schema.parse(state), null, 2) + "\n"); fsyncSync(fd); } finally { closeSync(fd); }
  renameSync(temporary, path);
  const directory = openSync(state.root, constants.O_RDONLY | constants.O_DIRECTORY | constants.O_NOFOLLOW);
  try { fsyncSync(directory); } finally { closeSync(directory); }
}
function unchanged(state: OtaRecord, options: OtaOptions): void {
  for (const source of state.sources) if (source.sha256 !== null && appDigest(source.path) !== source.sha256) throw Error("Fixture source app changed; preserving evidence for diagnosis");
  if (registrationDigest(options) !== state.registrationBefore) throw Error("Real service registration changed; refusing cleanup");
}
export function readOtaRecord(id: string, options: OtaOptions = {}): OtaRecord {
  const session = sessionFor(id, options, true), root = join(session.root, "ota");
  canonical(root); owned(root, "directory", true); owned(statePath(session), "file", true);
  if (lstatSync(statePath(session)).size > 262_144) throw Error("Fixture lease record exceeds inspection limit");
  const state = schema.parse(JSON.parse(readFileSync(statePath(session), "utf8")));
  const prefix = `com.pacer.live.${state.nonce}`;
  if (state.sessionId !== id || state.root !== root || state.ownerUid !== uid() || state.pacerHome !== join(session.root, "home") ||
      state.port !== session.port || state.innerPort !== session.innerPort ||
      state.currentApp !== join(root, "current.app") || state.candidateApp !== join(root, "candidate.app") ||
      state.serviceLabel !== `${prefix}.service` || state.recoveryLabel !== `${prefix}.recovery`) throw Error("Fixture lease targets an unowned identity");
  if (state.nativeFixture) {
    if (state.nativeFixture.buildRoot !== join(root, "build")) throw Error("Invalid fixture build root");
    canonical(state.nativeFixture.buildRoot); owned(state.nativeFixture.buildRoot, "directory", true);
    for (const [index, source] of state.sources.entries()) {
      if (source.path !== join(root, "build", index === 0 ? "baseline" : "candidate", "pacer.app")) throw Error("Invalid reserved build source");
      if (source.sha256 !== null && appDigest(source.path) !== source.sha256) throw Error("Fixture source changed");
    }
  }
  return state;
}
/** Removes the lease's disposable app copies and leftovers of the old updater's harness. Builds and the record stay. */
export async function cleanupOta(id: string, options: OtaOptions = {}): Promise<void> {
  const session = sessionFor(id, options, true);
  withOtaLedgerLock(join(session.root, "ota"), () => {
    const state = readOtaRecord(id, options);
    unchanged(state, options);
    if (state.phase === "building") throw Error("Incomplete fixture build retained for diagnosis");
    for (const path of [state.currentApp, state.candidateApp, ...["registrations", "feed", "artifacts", "external"].map(name => join(state.root, name))]) if (present(path)) rmSync(path, { recursive: true });
    unchanged(state, options); state.phase = "cleaned"; persist(session, state);
  });
  record(session, { kind: "note", behavior: "Desktop fixture cleanup", surface: "harness", verdict: "PASS", text: "Only recorded disposable copies removed; source fingerprints and real registration bytes unchanged." });
}
