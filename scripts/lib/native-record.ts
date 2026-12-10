/**
 * Read-only readers of the desktop update records for live scripts (trimmed copies of the service's native-record,
 * update store and adapter command schemas; no src/ import). The on-disk files are written by the desktop helper
 * and the service; these readers accept the same format as before and never write.
 */
import {
  closeSync, constants, fstatSync, lstatSync, openSync, readFileSync, readSync, realpathSync,
} from "node:fs";
import { join } from "node:path";
import { createHash } from "node:crypto";
import { z } from "zod";
import { isVersion } from "./release-manifest";
import { FIXTURE_IDENTIFIERS } from "./desktop-identifiers";
import type { ScriptCtx } from "./script-ctx";

type Ctx = Pick<ScriptCtx, "home" | "pacerHome" | "env">;
const denied = () => new Error("Native transaction authority could not be verified");
const invalid = () => new Error("Desktop update adapter protocol was rejected");
function assertIdentifier(value: unknown): asserts value is string {
  if (!/^[A-Za-z0-9][A-Za-z0-9_-]{0,127}$/.test(String(value))) throw new Error("Invalid desktop update identifier");
}
function hasCode(error: unknown, code: string): boolean {
  return !!error && typeof error === "object" && "code" in error && error.code === code;
}

const identifier = z.string().regex(/^[A-Za-z0-9][A-Za-z0-9_-]{0,127}$/);
const integer = z.number().int().nonnegative().max(Number.MAX_SAFE_INTEGER);
const version = z.string().refine(isVersion);
const hash = z.string().regex(/^[a-f0-9]{64}$/);
const phase = z.enum(["idle", "checking", "downloading", "ready", "waiting", "reserved",
  "installing", "verifying", "complete", "rolling-back", "restored", "error", "recovery-failed"]);
const candidateSchema = z.object({
  version, arch: z.enum(["aarch64", "x86_64"]), sha256: hash,
  signature: z.string().min(1), url: z.string().url(),
  protocolMajors: z.array(integer).min(1), rollbackCompatible: z.boolean(), notes: z.string(),
});
const receiptSchema = z.object({
  requestId: identifier, action: z.enum(["check", "download", "restart", "cancel", "configure", "adopt"]),
  fingerprint: hash, transactionId: identifier.nullable(),
});
const recordSchema = z.object({
  schema: z.literal(1), installationId: identifier, revision: integer, phase,
  candidate: candidateSchema.nullable(), transactionId: identifier.nullable(),
  requestId: identifier.nullable(), requestedBy: identifier.nullable(), requesterBootId: identifier.nullable(),
  autoDownload: z.boolean(), checkedAt: z.number().finite().nonnegative().nullable(),
  blockers: z.array(z.object({ kind: z.enum(["task", "session", "launch", "operation"]), id: z.string().min(1), label: z.string() })),
  downloadedBytes: integer, totalBytes: integer.nullable(), failedVersion: version.nullable(),
  error: z.object({ code: z.string().min(1), message: z.string(), hint: z.string().optional() }).nullable(),
  requestHistory: z.array(receiptSchema),
}).superRefine((record, ctx) => {
  if (record.totalBytes !== null && record.downloadedBytes > record.totalBytes) {
    ctx.addIssue({ code: "custom", message: "download exceeds total" });
  }
  const requiresRestartAuthority = ["waiting", "reserved", "installing", "verifying", "rolling-back"].includes(record.phase);
  if ((record.phase === "ready" || requiresRestartAuthority) &&
      (!record.candidate || record.totalBytes === null || record.totalBytes <= 0 || record.downloadedBytes !== record.totalBytes)) {
    ctx.addIssue({ code: "custom", message: "candidate is not complete" });
  }
  // Retain the initiating intent through recovery; these fields do not assert
  // that the desktop is still alive or that this is still the initiating boot.
  if (requiresRestartAuthority) {
    const receipt = record.requestHistory.find(item => item.requestId === record.requestId);
    if (!record.transactionId || !record.requestId || !record.requestedBy || !record.requesterBootId ||
        !receipt || receipt.action !== "restart" || receipt.transactionId !== record.transactionId) {
      ctx.addIssue({ code: "custom", message: "missing restart authority" });
    } else if (record.candidate && receipt.fingerprint !== requestFingerprint({
      version: record.candidate.version, clientId: record.requestedBy,
    })) {
      ctx.addIssue({ code: "custom", message: "restart authority does not match candidate or requester" });
    }
  }
  const ids = new Set(record.requestHistory.map(receipt => receipt.requestId));
  if (ids.size !== record.requestHistory.length) ctx.addIssue({ code: "custom", message: "duplicate request receipt" });
});

/** Shared by request creation, replay and persisted intent validation. */
export function requestFingerprint(parameters: Record<string, string | boolean>): string {
  const canonical = Object.keys(parameters).sort().map(key => [key, parameters[key]]);
  return createHash("sha256").update(JSON.stringify(canonical)).digest("hex");
}


/** Ignore additive fields, but fail closed on invalid known fields or unsupported schema. */
export function parseUpdateRecord(value: unknown) {
  const parsed = recordSchema.safeParse(value);
  if (!parsed.success) throw new Error("Invalid desktop update state");
  return parsed.data;
}

export type UpdateRecord = z.infer<typeof recordSchema>;
function initialRecord(installationId: string): UpdateRecord {
  return {
    schema: 1, installationId, revision: 0, phase: "idle", candidate: null,
    transactionId: null, requestId: null, requestedBy: null, requesterBootId: null,
    autoDownload: true, checkedAt: null, blockers: [], downloadedBytes: 0,
    totalBytes: null, failedVersion: null, error: null, requestHistory: [],
  };
}
/** The update record of one installation (`desktop-updates/<id>.json`); an absent file is the initial record. */
export function readUpdate(ctx: Ctx, installationId: string): UpdateRecord {
  assertIdentifier(installationId);
  let fd: number | undefined;
  try {
    const dir = join(ctx.pacerHome, "desktop-updates");
    try {
      const stat = lstatSync(dir);
      if (!stat.isDirectory() || stat.isSymbolicLink() || (stat.mode & 0o077) !== 0 || (process.getuid && stat.uid !== process.getuid())) {
        throw new Error("Desktop update directory must be private and owned by the service user");
      }
    } catch (error) { if (hasCode(error, "ENOENT")) return initialRecord(installationId); throw error; }
    try { fd = openSync(join(dir, `${installationId}.json`), constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK); }
    catch (error) {
      if (hasCode(error, "ENOENT")) return initialRecord(installationId);
      throw error;
    }
    const stat = fstatSync(fd);
    if (!stat.isFile() || (stat.mode & 0o077) !== 0 || (process.getuid && stat.uid !== process.getuid())) {
      throw new Error("Desktop update state must be a private regular file");
    }
    const record = parseUpdateRecord(JSON.parse(readFileSync(fd, "utf8")));
    if (record.installationId !== installationId) throw new Error("Desktop update installation identity mismatch");
    return record;
  } finally { if (fd !== undefined) closeSync(fd); }
}

const arch = z.enum(["aarch64", "x86_64"]);
const candidate = z.object({
  version, arch, sha256: hash, signature: z.string().min(1).max(8192),
  url: z.string().url().max(2048).refine(value => /^https:\/\//.test(value)),
  protocolMajors: z.array(z.number().int().positive()).min(1).max(32),
  rollbackCompatible: z.boolean(), notes: z.string().max(32768),
}).strict();
const absolutePath = z.string().min(1).max(4096).refine(value => value.startsWith("/") && !value.includes("\0"));
const installation = z.object({
  id: identifier, appPath: absolutePath, bundleId: z.literal(FIXTURE_IDENTIFIERS.desktop), ownerUid: integer,
  arch, pacerHome: absolutePath, port: z.number().int().min(1).max(65535), serviceLabel: z.string().min(1).max(128),
  ownership: z.enum(["managed", "attached"]), version,
}).strict();
const binding = {
  schema: z.literal(1), commandId: identifier, installationId: identifier,
  transactionId: identifier.nullable(), revision: integer, nonce: hash,
};
const commandSchema = z.discriminatedUnion("command", [
  z.object({ ...binding, command: z.literal("check"), transactionId: z.null(), channel: z.enum(["stable", "nightly"] as const).optional() }).strict(),
  z.object({ ...binding, command: z.literal("download"), transactionId: z.null(), candidate }).strict(),
  z.object({ ...binding, command: z.literal("install"), transactionId: identifier, candidate, target: installation }).strict(),
  z.object({ ...binding, command: z.literal("recover"), transactionId: identifier }).strict(),
  z.object({ ...binding, command: z.literal("adopt"), transactionId: identifier, target: installation.extend({ownership:z.literal("attached")}) }).strict(),
  z.object({ ...binding, command: z.literal("recover-adoption"), transactionId: identifier }).strict(),
]);
const preparation = { reservationId: identifier, journalSha256: hash };
const authorizationSchema = z.object({ ...binding, transactionId: identifier, kind: z.literal("authorize-install"), ...preparation }).strict();
export type AdapterCommand = z.infer<typeof commandSchema>;
export type InstallAuthorization = z.infer<typeof authorizationSchema>;
export function parseAdapterCommand(value: unknown): AdapterCommand {
  const parsed = commandSchema.safeParse(value);
  if (!parsed.success) throw invalid();
  const command = parsed.data;
  if (command.command === "install" && (command.target.id !== command.installationId ||
      command.target.arch !== command.candidate.arch || !command.candidate.rollbackCompatible)) throw invalid();
  if (command.command === "adopt" && command.target.id !== command.installationId) throw invalid();
  return command;
}
export function parseInstallAuthorization(value: unknown): InstallAuthorization {
  const parsed = authorizationSchema.safeParse(value);
  if (!parsed.success || parsed.data.reservationId !== parsed.data.transactionId) throw invalid();
  return parsed.data;
}


export const nativeProcessSchema = z
  .object({
    pid: z.number().int().positive(),
    bootId: z.string().min(1),
    birth: z.string().min(1),
  })
  .strict();
const id = identifier;
export const launchTicketSchema = z
  .object({
    schema: z.literal(1),
    installationId: id,
    transactionId: id,
    launchId: hash,
    nativeSessionId: id,
    nonce: hash,
    service: nativeProcessSchema,
    serviceVersion: z.string(),
    desktopVersion: z.string(),
    protocol: z.literal(3),
  })
  .strict()
  .refine((t) => t.nonce === t.launchId);
export type LaunchTicket = z.infer<typeof launchTicketSchema>;
export const readinessProofSchema = z
  .object({
    installationId: id,
    transactionId: id,
    desktop: nativeProcessSchema,
    nativeSessionId: id,
    desktopVersion: z.string(),
    service: nativeProcessSchema,
    serviceVersion: z.string(),
    protocol: z.literal(3),
    desktopSignedIn: z.literal(true),
    validStateRead: z.literal(true),
  })
  .strict();
export type NativeReadinessProof = z.infer<typeof readinessProofSchema>;
const manifestSchema = z
  .object({
    schema: z.literal(1),
    binding: z.unknown(),
    target: z.unknown(),
    candidate: z.unknown(),
    nativeSessionId: id,
    requesterBootId: z.string().min(1),
    oldDesktop: nativeProcessSchema,
    oldService: nativeProcessSchema,
    oldServiceExecutable: z
      .string()
      .min(1)
      .refine(
        (p) =>
          p.startsWith("/") &&
          !p.includes("\0") &&
          !p.split("/").some((part) => part === "." || part === ".."),
      ),
    oldServiceVersion: z.string().min(1),
    oldServiceProtocol: z.literal(3),
    oldAdmissionProtocol: z.literal(1),
    oldStateCompatible: z.literal(true),
  })
  .passthrough();
const launchEvidence = z
  .object({
    kind: z.literal("launched"),
    launch: z
      .object({
        role: z.enum(["desktop", "service"]),
        release: z.enum(["old", "candidate"]),
        launchId: hash,
        process: nativeProcessSchema,
        nativeSessionId: id,
        version: z.string(),
      })
      .strict(),
  })
  .strict();
const stepSchema = z.object({
  action: z.record(z.string(), z.unknown()),
  intentRevision: z.number().int().nonnegative(),
  intentBootId: z.string(),
  evidence: z.unknown().nullable(),
});
const journalSchema = z.object({
  schema: z.literal(1),
  revision: z.number().int().nonnegative(),
  manifestSha256: hash,
  state: z.enum([
    "preparing",
    "prepared",
    "authorized",
    "installing",
    "verifying",
    "restoring",
    "committed",
    "restored",
    "recovery-failed",
  ]),
  authorization: z.unknown().nullable(),
  steps: z.array(stepSchema),
  verificationProof: readinessProofSchema.nullable(),
  restorationProof: readinessProofSchema.nullable(),
  unchangedOriginal: z.object({sha256: hash, observedAt:z.object({bootId:z.string().min(1),millis:z.number().int().nonnegative()}).strict()}).strict().nullable().optional(),
});
const grantSchema = z
  .object({
    schema: z.literal(1),
    authorization: z.unknown(),
    requestId: id,
    fingerprint: hash,
    nativeSessionId: id,
  })
  .strict();
export function nativeTransactionDirectory(
  ctx: Ctx,
  installationId: string,
  transactionId: string,
): string {
  assertIdentifier(installationId);
  assertIdentifier(transactionId);
  let path = realpathSync(ctx.pacerHome);
  for (const part of [
    "desktop-updates",
    "native",
    installationId,
    transactionId,
  ]) {
    path = join(path, part);
    const s = lstatSync(path);
    if (
      !s.isDirectory() ||
      s.isSymbolicLink() ||
      s.uid !== process.getuid?.() ||
      s.mode & 0o077
    )
      throw denied();
  }
  return path;
}
export function privateNativeBytes(path: string): Buffer {
  const fd = openSync(
    path,
    constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK,
  );
  try {
    const stat = fstatSync(fd);
    if (
      !stat.isFile() ||
      stat.nlink !== 1 ||
      stat.uid !== process.getuid?.() ||
      stat.mode & 0o077 ||
      stat.size > 262144
    )
      throw denied();
    const bytes = Buffer.alloc(262145);
    let size = 0;
    while (size < bytes.length) {
      const n = readSync(fd, bytes, size, bytes.length - size, null);
      if (!n) break;
      size += n;
    }
    if (size > 262144) throw denied();
    return bytes.subarray(0, size);
  } finally {
    closeSync(fd);
  }
}
export function sameNativeValue(a: unknown, b: unknown): boolean {
  const canonical = (value: any): any =>
    Array.isArray(value)
      ? value.map(canonical)
      : value && typeof value === "object"
        ? Object.fromEntries(
            Object.keys(value)
              .sort()
              .map((k) => [k, canonical(value[k])]),
          )
        : value;
  return JSON.stringify(canonical(a)) === JSON.stringify(canonical(b));
}
export function readNativeTransaction(ctx: Ctx, installationId: string, transactionId: string) {
  return readNativeRecord(ctx, installationId, transactionId, false);
}
function readNativeRecord(ctx: Ctx, installationId: string, transactionId: string, cleanup: boolean) {
  try {
    const dir = nativeTransactionDirectory(ctx, installationId, transactionId),
      bytes = privateNativeBytes(join(dir, "prepared.json"));
    const digest = createHash("sha256").update(bytes).digest("hex"),
      manifest = manifestSchema.parse(JSON.parse(bytes.toString()));
    const command = parseAdapterCommand({
      ...(manifest.binding as object),
      command: "install",
      target: manifest.target,
      candidate: manifest.candidate,
    });
    if (command.command !== "install") throw denied();
    if (
      command.installationId !== installationId ||
      command.transactionId !== transactionId ||
      command.target.id !== installationId ||
      realpathSync(command.target.pacerHome) !== realpathSync(ctx.pacerHome)
    )
      throw denied();
    const journal = journalSchema.parse(
      JSON.parse(privateNativeBytes(join(dir, "journal.json")).toString()),
    );
    if (
      journal.manifestSha256 !== digest ||
      (command.target.ownership === "managed" &&
        manifest.oldServiceExecutable !==
          join(command.target.appPath, "Contents/Resources/pacer"))
    )
      throw denied();
    const record = readUpdate(ctx, installationId),
      receipt = record.requestHistory.find(
        (r) =>
          r.action === "restart" &&
          r.transactionId === transactionId &&
          (cleanup || !record.requestedBy ||
            r.fingerprint ===
              requestFingerprint({
                version: command.candidate.version,
                clientId: record.requestedBy,
              })),
      );
    // Completed records clear ephemeral requester fields; their matching restart
    // receipt remains and the immutable prepared authority retains its binding.
    if (
      (!cleanup && (record.transactionId !== transactionId ||
      !sameNativeValue(record.candidate, command.candidate))) ||
      !receipt ||
      command.revision > record.revision ||
      (!cleanup && record.phase === "reserved" && command.revision !== record.revision)
    )
      throw denied();
    let authorization: null | ReturnType<typeof parseInstallAuthorization> =
      null;
    if (journal.authorization !== null) {
      authorization = parseInstallAuthorization(journal.authorization);
      const binding = Object.fromEntries(
        Object.entries(command).filter(
          ([k]) => !["command", "candidate", "target"].includes(k),
        ),
      );
      if (
        !sameNativeValue(
          Object.fromEntries(
            Object.entries(authorization).filter(
              ([k]) =>
                ![
                  "kind",
                  "sequence",
                  "reservationId",
                  "journalSha256",
                ].includes(k),
            ),
          ),
          binding,
        ) ||
        authorization.journalSha256 !== digest ||
        authorization.reservationId !== transactionId
      )
        throw denied();
      const grant = grantSchema.parse(
        JSON.parse(
          privateNativeBytes(join(dir, "service-grant.json")).toString(),
        ),
      );
      if (
        !sameNativeValue(grant.authorization, authorization) ||
        grant.requestId !== receipt!.requestId ||
        grant.fingerprint !== receipt!.fingerprint ||
        grant.nativeSessionId !== manifest.nativeSessionId
      )
        throw denied();
    }
    if (!["preparing", "prepared", ...(cleanup ? ["restored"] : [])].includes(journal.state) && !authorization)
      throw denied();
    for (const [index, step] of journal.steps.entries()) {
      if (step.action.kind !== "stop-unready-candidate-service") continue;
      const action = z.object({kind:z.literal("stop-unready-candidate-service"),launchId:hash}).strict().parse(step.action);
      if (!authorization || command.target.ownership !== "managed" || !["restoring","restored","recovery-failed"].includes(journal.state) || !step.intentBootId ||
          step.intentRevision > journal.revision ||
          (step.evidence !== null && !sameNativeValue(step.evidence,{kind:"complete"}))) throw denied();
      const launchIndex = journal.steps.findIndex(s => s.intentBootId === step.intentBootId &&
        sameNativeValue(s.action,{kind:"launch",role:"service",release:"candidate",launchId:action.launchId}));
      if (launchIndex < 0 || launchIndex >= index || journal.steps[launchIndex].evidence !== null ||
          journal.steps.some(s => s.action.kind === "launch" && s.action.role === "desktop" && s.action.release === "candidate")) throw denied();
      for (const prerequisite of [
        {kind:"suppress-lifecycle"},
        {kind:"stop",role:"desktop",process:manifest.oldDesktop},
        {kind:"stop",role:"service",process:manifest.oldService},
        {kind:"install-candidate"},{kind:"switch-registration"},
      ]) if (!journal.steps.slice(0,launchIndex).some(s => sameNativeValue(s.action,prerequisite) && sameNativeValue(s.evidence,{kind:"complete"}))) throw denied();
      if (journal.steps.slice(0,index).some(s => sameNativeValue(s.action,action))) throw denied();
    }
    return {
      dir,
      digest,
      manifest,
      command,
      journal,
      authorization,
      record,
      receipt: receipt!,
    };
  } catch {
    throw denied();
  }
}
