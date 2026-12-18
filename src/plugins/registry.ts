import { cachedStrategy, hostFingerprint as driftFingerprint, matchesHostFingerprint } from "./host-drift";
import {ReadOwner} from "./read-owner";
import {EventSubscription} from "./event-subscription";
import {answerTaskCapability} from "./task-capability";
import {POLICY_CAPABILITY_METHODS, POLICY_OBSERVATIONS_FEATURE, POLICY_REDACTION_METADATA_FEATURE, pluginMetadata, type PolicyBeforeParams} from "./policy-protocol";
import { plannerBorrow, type PlannerResources } from "./planner-resources";
import { endpointHttpScopes } from "./endpoint-authority";
import { prepareCredentialBindings, type CredentialBinding } from "./credential-bindings";
import { BUNDLED } from "../../plugins/bundled";
import { EMPTY_PLUGINS, loadStrategy, MissingStrategyError } from "../config/strategy";
import { validateClassifier, type ClassifierConfig } from "../config/classifier";
import { classifierCredentialBindings, classifierPluginConfig, classifierSnapshot } from "./classifier-config";
import type { AdapterId } from "../classify/types";
import { prepareHttpAuthority } from "./http-authority";
import { spawn as nodeSpawn } from "node:child_process";
import type { ChildProcess } from "node:child_process";
import { createHash, randomUUID } from "node:crypto";
import { existsSync, lstatSync, mkdirSync, readdirSync, readFileSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs";
import { basename, isAbsolute, join, normalize } from "node:path";
import { appendActivity } from "../activity/log";
import { CoreError } from "../core/errors";
import { publish } from "../link/publish";
import type { Ctx } from "../types";
import { forgetSettings, readPluginSettings } from "./settings";
import { GRANT_NAME_LISTS } from "../config/strategy";
import { type PluginGrant, pluginsConfig, setPluginDisabled, setPluginGrant } from "./config";
import { answerCapability, appendPluginLog } from "./host";
import { setPlannerTools } from "./tool-consent";
import { TOOL_METHODS } from "./tools-protocol";
import type { AgentSkillContribution } from "./agent-skill-protocol";
import { forwardAssistantDelta } from "../assistant/delta";
import { answersTurn, openAssistantTurn, type AssistantToolTurn } from "../assistant/turn-tools";
import { hostRangeAccepts, readManifestFile } from "./manifest";
import { prepareStateAuthority } from "./usage-state";
import { prepareWriteAuthority } from "./capability-write";
import { prepareFilesystemAuthority } from "./capability-fs";
import { prepareTreeAuthority } from "./capability-tree";
import { TREE_METHODS } from "./tree-protocol";
import { CANVAS_METHODS } from "./canvas-protocol";
import { minimalEnvironment, prepareSpawnAuthority } from "./capability-spawn";
import { CallAdmission, SESSION_STREAM_SLOTS, SerialCalls } from "./admission";
import { CallAuthority, createCallAuthority, type CallResources, type HostOperationResource } from "./authority";
import { observationGeneration, sealCallAuthority, type CallAuthorityOptions, type HostSnapshotSeal } from "./native-call-authority";
import { callNativeOwner, nativeOwnerCallFits, nativeOwnerHello, type NativeOwnerCall, type NativeOwnerReply } from "./host-bridge";
import { HostLeaseBroker, type HostFetchBinding, type HostFetchResult, type HostLeaseSnapshot } from "./host-lease";
import { callMetadata } from "./protocol";
import { PluginProcess, type CapabilityTransport, type SpawnSpec } from "./process";
import { ResultStaging } from "./result-staging";
import { MAX_LINE_BYTES } from "./lines";
import { PLANNER_INSTALL_FEATURE } from "./planner-protocol";
import { EXTENSION_METHODS, methodPoint, HELLO_METHOD, NOTIFICATIONS, uiOf, parseViewDocument, parseStatusItemDocument, type ViewDocument, PLUGIN_ID, PLUGIN_PROTOCOL_MAJOR, PLUGIN_PROTOCOL_VERSION, type PluginManifest, type PluginState, helloResult, RESULT_CHUNK_METHOD, resultChunkParams, chunkedResult } from "./protocol";
import { workflowDefinitionsReplyFits } from "./workflow-protocol";
import type { BundledPlugin } from "./types";
import { inspectBundledNativeExecutable, nativeSiblingRefusal } from "./native-bundled";
import { currentVersion } from "../update/version";
import { controlDir, sshArgv } from "../remote/ssh";
import { SCRIPTS } from "../remote/scripts";
import { HOST_RUNNER_METHODS } from "./host-runner-protocol";
import { ORCA_CAPABILITY_METHODS } from "./executor-orca-protocol";
import { discardTransferredBundle, prepareBundleStageAuthority, resolveStagedBundle,
  transferStagedBundleOwnership, type ClaimedBundleTicket } from "./bundle-stage";
import { finalizeClaimedPublication, rollbackClaimedPublication } from "./claimed-bundle";
import { consumePersistedFetch, validatePersistedFetch, type PersistedFetchGrant } from "./fetch-issuer";
import { validateRemotePreflight } from "./remote-preflight";
import { consumeConfiguredHostIdentity, validateConfiguredHostIdentity,
  type ConfiguredHostIdentityGrant } from "./host-identity-issuer";
import { consumePersistedQuestion, validatePersistedQuestion, type PersistedQuestionGrant } from "./question-issuer";
import { consumeConfiguredRemoteUsage, validateConfiguredRemoteUsage, type ConfiguredRemoteUsageGrant } from "./remote-usage-issuer";
import { consumeConfiguredHostClone, validateConfiguredHostClone, type ConfiguredHostCloneGrant } from "./host-clone-issuer";
import { consumeConfiguredHostClean, validateConfiguredHostClean, type ConfiguredHostCleanGrant } from "./host-clean-issuer";
import { consumeConfiguredHostStop, validateConfiguredHostStop, type ConfiguredHostStopGrant } from "./host-stop-issuer";
import { consumeConfiguredHostPrepare, validateConfiguredHostPrepare, type ConfiguredHostPrepareGrant } from "./host-prepare-issuer";
import { consumeConfiguredHostPrepareRecover, validateConfiguredHostPrepareRecover, type ConfiguredHostPrepareRecoverGrant } from "./host-prepare-recover-issuer";
import { answerOwnedRemotePrepare } from "./executor-remote-prepare-host";
import { answerOwnedRemoteClaim } from "./executor-remote-claim";
import { answerOwnedRemoteStart, answerOwnedRemotePoll, answerOwnedRemoteOutput,
  answerOwnedRemoteStop, answerOwnedRemoteTransfer } from "./executor-remote-run";
import { consumeConfiguredHostReport, validateConfiguredHostReport, type ConfiguredHostReportGrant } from "./host-report-issuer";
import { consumeConfiguredHostSessionFiles, validateConfiguredHostSessionFiles, type ConfiguredHostSessionFilesGrant } from "./host-session-files-issuer";
import { consumeConfiguredHostAttemptPreflight, validateConfiguredHostAttemptPreflight, type ConfiguredHostAttemptPreflightGrant } from "./host-attempt-preflight-issuer";
import { consumeConfiguredHostReadFrom, validateConfiguredHostReadFrom, type ConfiguredHostReadFromGrant } from "./host-read-from-issuer";
import { consumeConfiguredHostSessionStream, validateConfiguredHostSessionStream, type ConfiguredHostSessionStreamGrant } from "./host-session-stream-issuer";
import { consumeConfiguredHostBinaryCheck, validateConfiguredHostBinaryCheck, type ConfiguredHostBinaryCheckGrant } from "./host-binary-check-issuer";
import { consumeConfiguredHostRuntimeProbe, validateConfiguredHostRuntimeProbe, type ConfiguredHostRuntimeProbeGrant } from "./host-runtime-probe-issuer";
import { consumeConfiguredHostBinaryUpload, validateConfiguredHostBinaryUpload, validateConfiguredHostBinaryUploadState, type ConfiguredHostBinaryUploadGrant } from "./host-binary-upload-issuer";
import { consumeConfiguredHostStart, validateConfiguredHostStart, validateConfiguredHostStartState, type ConfiguredHostStartGrant } from "./host-start-issuer";
import { beginWorkSync, finishWorkSync } from "../tasks/admission";
import { z } from "zod";

const HOST_CHECK_ISSUER = Symbol("host-check-issuer");
type ConfiguredHostCheck = { ok: boolean; checks: { name: string; ok: boolean; detail: string }[]; facts?: Record<string, string> };
const HOST_FETCH_ISSUER = Symbol("host-fetch-issuer");
const HOST_CALL_FETCH_ISSUER = Symbol("host-call-fetch-issuer");
const HOST_CALL_IDENTITY_ISSUER = Symbol("host-call-identity-issuer");
const HOST_CALL_QUESTION_ISSUER = Symbol("host-call-question-issuer");
const HOST_CALL_USAGE_ISSUER = Symbol("host-call-usage-issuer");
const HOST_PROVIDER_MUTATION_ISSUER = Symbol("host-provider-mutation-issuer");
const HOST_REPORT_ISSUER = Symbol("host-report-issuer");
const HOST_PREPARE_RECOVER_ISSUER = Symbol("host-prepare-recover-issuer");
const HOST_SESSION_FILES_ISSUER = Symbol("host-session-files-issuer");
const HOST_ATTEMPT_PREFLIGHT_ISSUER = Symbol("host-attempt-preflight-issuer");
const HOST_CALL_PREFLIGHT_ISSUER = Symbol("host-call-preflight-issuer");
const HOST_READ_FROM_ISSUER = Symbol("host-read-from-issuer");
const HOST_SESSION_STREAM_ISSUER = Symbol("host-session-stream-issuer");
const HOST_BINARY_CHECK_ISSUER = Symbol("host-binary-check-issuer");
const HOST_RUNTIME_PROBE_ISSUER = Symbol("host-runtime-probe-issuer");
const HOST_CALL_PROBE_ISSUER = Symbol("host-call-probe-issuer");
const HOST_BINARY_UPLOAD_ISSUER = Symbol("host-binary-upload-issuer");
/** Issuers of the host-issued SSH legs that a native-owner `hostRunner` call may pin to its serving lane. */
const HOST_PROVIDER_ISSUERS: ReadonlySet<symbol> = new Set([HOST_CHECK_ISSUER, HOST_PROVIDER_MUTATION_ISSUER, HOST_REPORT_ISSUER,
  HOST_PREPARE_RECOVER_ISSUER, HOST_SESSION_FILES_ISSUER, HOST_ATTEMPT_PREFLIGHT_ISSUER, HOST_READ_FROM_ISSUER,
  HOST_BINARY_CHECK_ISSUER, HOST_RUNTIME_PROBE_ISSUER, HOST_BINARY_UPLOAD_ISSUER]);
const stagedFetchResult = z.object({ handle: z.string().regex(/^[a-f0-9-]{36}$/),
  bytes: z.number().int().nonnegative().max(50 * 1024 * 1024), sha256: z.string().regex(/^[a-f0-9]{64}$/) }).strict();
type StagedFetchResult = z.infer<typeof stagedFetchResult>;
/** Under the native owner Core answers these itself; `crates/plugin-runtime` `core_capability` admits the same set. */
const NATIVE_USAGE_STATE_METHODS = ["capability.usage.state.begin", "capability.usage.state.readChunk",
  "capability.usage.state.stageChunk", "capability.usage.state.commit", "capability.usage.state.release"];
/** File reads under a planner borrow or a Codex log directory, which the native read broker does not serve. */
const NATIVE_CORE_READ_METHODS = ["capability.fs.read", "capability.fs.list", "capability.fs.stat", "capability.fs.readRange"];
/** Planner methods a read-only (`preview`) borrow serves without file settlement or commands. */
const NATIVE_READ_ONLY_PLANNER = ["planner.plan", "planner.preview", "planner.detect", "planner.check"];
/** Planner effects stay a Core transaction: Core pins and runs their commands and keeps the undo work. */
const NATIVE_PLANNER_EFFECTS = ["planner.install", "planner.uninstall"];
const NATIVE_PLANNER_COMMAND_METHODS = ["capability.planner.run", "capability.process.outputChunk"];
const NATIVE_PLANNER_PRIOR_METHOD = "capability.planner.readPriorRange";
/** Issued file writes stay with Core's write broker; oversized chunked writes are not carried. */
const NATIVE_WRITE_METHODS = ["capability.fs.write", "capability.fs.mkdir", "capability.fs.remove"];
/** A call's directory trees stay pinned in Core, which answers every request for them. */
const NATIVE_TREE_METHODS = Object.keys(TREE_METHODS);
/** The call's canvas project and what is asked about it stay in Core too (`capability.canvas.*`). */
const NATIVE_CANVAS_METHODS = Object.keys(CANVAS_METHODS);
/** Core holds the Orca attempt session, so every Orca effect of an attempt call is answered by Core. */
const NATIVE_ORCA_METHODS = Object.keys(ORCA_CAPABILITY_METHODS);
/** A detached stop, inspection or remote stop grant stays in Core, which consumes it once as flag-off does. */
const NATIVE_DETACHED_STOP_METHOD = "capability.process.stopRun";
const NATIVE_DETACHED_INSPECT_METHOD = "capability.process.inspectRun";
const NATIVE_REMOTE_STOP_METHOD = "capability.hosts.stopOwned";
interface HostFetchAdmission { grant: PersistedFetchGrant; process: PluginProcess; generation: string;
  claim: (authority: CallAuthority, staged: StagedFetchResult) => void | Promise<void> }
/** The provider child one host-issued SSH sequence must stay on: the local process flag-off, the owner lane's pid flag-on. */
interface HostRunnerPin { readonly alive: () => boolean; readonly options: Pick<PluginCallOptions, "expectedProcess" | "expectPid"> }
interface HostCallerFetchAdmission { grant: PersistedFetchGrant;
  claim: (caller: CallAuthority, ticket: ClaimedBundleTicket) => void | Promise<void> }
export interface PluginCallOptions { /** The turn whose tools `capability.assistant.tool` may run, bound to this `assistant.reply` call's authority and revoked with it. */ assistantTurn?: AssistantToolTurn; plannerResources?: PlannerResources; credentialBindings?: readonly CredentialBinding[]; classifierConfig?: ClassifierConfig; resources?: CallResources; accountHome?: string | null; deadlineMs?: number; signal?: AbortSignal; onProgress?: (event: unknown) => void; onStreamProgress?: (bytes: Buffer) => Promise<void>; onStreamReady?: () => void; spawnAdmission?: (spawn: () => ChildProcess) => ChildProcess; /** Internal host-lease binding: never restart or substitute this provider. */ expectedProcess?: PluginProcess; /** Internal: the owner lane a host-issued SSH sequence is pinned to (flag-on twin of expectedProcess). */ expectPid?: number; [HOST_CHECK_ISSUER]?: true; [HOST_FETCH_ISSUER]?: HostFetchAdmission; [HOST_CALL_FETCH_ISSUER]?: HostCallerFetchAdmission; [HOST_CALL_IDENTITY_ISSUER]?: ConfiguredHostIdentityGrant; [HOST_CALL_QUESTION_ISSUER]?: PersistedQuestionGrant; [HOST_CALL_USAGE_ISSUER]?: ConfiguredRemoteUsageGrant; [HOST_CALL_PROBE_ISSUER]?: true; [HOST_PROVIDER_MUTATION_ISSUER]?: true; [HOST_REPORT_ISSUER]?: true; [HOST_PREPARE_RECOVER_ISSUER]?: true; [HOST_SESSION_FILES_ISSUER]?: true; [HOST_ATTEMPT_PREFLIGHT_ISSUER]?: true; [HOST_CALL_PREFLIGHT_ISSUER]?: true; [HOST_READ_FROM_ISSUER]?: true; [HOST_SESSION_STREAM_ISSUER]?: true; [HOST_BINARY_CHECK_ISSUER]?: true; [HOST_RUNTIME_PROBE_ISSUER]?: true; [HOST_BINARY_UPLOAD_ISSUER]?: true }
export type { DoctorReport, PluginInfo, SurfaceInfo, SurfaceKind } from "@pacer/view-model/wire/plugins";
import type { DoctorReport, PluginInfo, SurfaceInfo, SurfaceKind } from "@pacer/view-model/wire/plugins";
const KINDS: SurfaceKind[] = ["activity", "panelTabs", "settings", "status"];
/** Surface kinds a manifest contributes. A grant covers a kind, so a version that adds one asks again. */
export function surfaceKinds(m: PluginManifest | null): SurfaceKind[] {
  const ui = m ? uiOf(m) : null;
  return ui ? KINDS.filter(k => ui[k].length > 0) : [];
}
/** Contribution points whose value is an object; `mcpTools` and `commands` are lists and need their own selection. */
type ObjectContributionPoint = Exclude<keyof PluginManifest["contributes"], "mcpTools" | "commands">;

/** Workflow names a manifest contributes (consent covers each name; adding one asks again). */
export function workflowNames(m: PluginManifest | null): string[] {
  const raw = m?.contributes.workflow;
  return raw ? Object.keys(raw).sort() : [];
}
/**
 * Names a manifest contributes that the grant lists one by one. Only a new name asks again: a changed description or
 * schema gives a plugin no more say than the results its tools already return, and asking at every edit teaches people
 * to agree unread.
 */
export function consentNames(m: PluginManifest | null): Record<typeof GRANT_NAME_LISTS[number], string[]> {
  const names = (list: readonly { name: string }[] | undefined) => (list ?? []).map(item => item.name).sort();
  const kind = m?.contributes.canvasCheck?.kind.id;
  return { workflows: workflowNames(m), mcpTools: names(m?.contributes.mcpTools), commands: names(m?.contributes.commands), agentSkills: names(m?.contributes.agentSkill?.skills), canvasChecks: kind ? [kind] : [] };
}
/** The lists that name something. */
const namedLists = (names: ReturnType<typeof consentNames>) =>
  Object.fromEntries(GRANT_NAME_LISTS.filter(field => names[field].length).map(field => [field, names[field]])) as Partial<typeof names>;
const CONSENT_WORDS = { workflows: "workflow", mcpTools: "tool", commands: "command", agentSkills: "skill", canvasChecks: "design checks of canvas kind" };
const grantCovers = (m: PluginManifest, g: PluginGrant | null | undefined) =>
  g != null
  && m.capabilities.every(c => g.capabilities.includes(c.name))
  && surfaceKinds(m).every(k => (g.surfaces ?? []).includes(k))
  && GRANT_NAME_LISTS.every(field => consentNames(m)[field].every(name => (g[field] ?? []).includes(name)));
/**
 * The native owner pins commands by absolute argv[0] and matches plugin spawns by
 * its file name, so a bare name must resolve to a path ending in that name. A
 * command that does not resolve is not issued and its spawn is denied.
 */
function pinnedExecutables(ctx: Ctx, resources: CallResources): CallResources {
  if (!resources.commands?.length) return resources;
  const commands = resources.commands.flatMap(command => {
    const exe = command.argv[0];
    if (exe === undefined || isAbsolute(exe)) return [command];
    const selected = ctx.which(exe);
    return selected && isAbsolute(selected) && basename(selected) === exe ? [{ ...command, argv: [selected, ...command.argv.slice(1)] }] : [];
  });
  return { ...resources, commands };
}

export interface RegistryDeps { bundled: BundledPlugin[]; spawnBundled: (ctx: Ctx, id: string) => SpawnSpec; spawn?: typeof nodeSpawn; sleep?: (ms: number) => Promise<void>; eventPumpMs?:number; /** Whether this registry is the long-lived serve process's registry. Only it publishes runtime plugin state transitions and UI invalidations. Defaults to false; the serve startup path opts in explicitly (never through inherited env or argv). */ publishRuntimeState?: boolean }

interface ClassifierGeneration { fingerprint: string; manifest: PluginManifest; config: Record<string, unknown> }

interface Entry {
  nativeIdentity: string; nativeUiRevision: number; nativeSurfaceRevisions: Map<string, number>;
  id: string; manifest: PluginManifest | null; bundled: boolean; dir: string | null;
  state: PluginState; error: string | null; served: string[]; pluginProtocol: string | null;
  process?: PluginProcess; starting?: Promise<PluginProcess>; queue: SerialCalls;
  /** The pid of the owner lane that served this entry's requests, set from the owner's `pid` reply. */
  nativePid?: number;
  authorities: Map<string, CallAuthority>;
  readOwner?:ReadOwner;subscription?:EventSubscription;observationFingerprint?:string;processObservationFingerprint?:string;
  crashes: number[]; nextStartAt: number; stopping: boolean;
  /** The reset marker (see `resetMarker`) when this entry went `failing`: another process's later `enable` changes it. */
  failedAtReset?: string | null | undefined;
  invalidatedAt: number; invalidatePending: string | null | undefined; invalidateTimer?: ReturnType<typeof setTimeout>; lastInvalidLog: Map<string, number>; renders: Map<string, number[]>; actions: number[]; inflight: Set<string>; cache: Map<string, { document: ViewDocument; at: number; ttlS: number }>;
  plannerFingerprint?:string;plannerRetirement?:Promise<void>;plannerGenerationFailure?:unknown;
  generation?: ClassifierGeneration; processGeneration?: ClassifierGeneration;
  generationTail?: Promise<void>; generationFailure?: unknown; retiringGeneration?: boolean;
}
/** A tool or command result within the protocol's shape and serialized-size limits, on either host. */
function checkedToolResult<T>(ctx: Ctx, id: string, method: string, result: unknown): T {
  const checked = TOOL_METHODS[method]!.result.safeParse(result);
  if (checked.success) return checked.data as T;
  const issue = checked.error.issues[0];
  const reason = `${issue?.path.join(".") || "result"}: ${issue?.message ?? "invalid"}`;
  appendPluginLog(ctx, id, "stderr", `invalid ${method} result: ${reason}`);
  throw new CoreError("plugin_refused", `plugin ${id} returned an invalid ${method} result (${reason})`);
}
/** A plugin process serves every later caller, so it never keeps the work grant of the call that started it. */
function withoutCallerGrant(ctx: Ctx): Ctx {
  if (!ctx.env.PACER_WORK_GRANT) return ctx;
  const { PACER_WORK_GRANT: _grant, PACER_ROLE: _role, PACER_TASK_ID: _task, ...env } = ctx.env;
  return { ...ctx, env };
}
function freezeSnapshot<T>(value: T): T {
  if (value !== null && typeof value === "object") {
    for (const child of Object.values(value)) freezeSnapshot(child);
    Object.freeze(value);
  }
  return value;
}
const ENABLED: ReadonlySet<PluginState> = new Set(["idle", "starting", "ready"]);
const MAX_CACHE_ENTRIES = 64;
const CRASH_WINDOW_S = 60, CRASH_LIMIT = 3, MAX_BACKOFF_MS = 30_000, HELLO_DEADLINE_MS = 10_000;

/**
 * `enable` is the person's reset of a failing plugin, and the CLI runs it in its own process, whose registry is not the
 * service's. A successful enable writes a new marker here; the registry that holds the plugin `failing` sees the marker
 * change at its next refresh and resets it. A marker that did not change resets nothing, so refreshes and polls never do.
 */
const resetMarkerPath = (ctx: Ctx, id: string) => join(ctx.pacerHome, "plugin-resets", id);
/** The marker's value; `null` when there is none (a missing file); `undefined` when it cannot be read, which resets nothing. */
function resetMarker(ctx: Ctx, id: string): string | null | undefined {
  const path = resetMarkerPath(ctx, id);
  try {
    if (!lstatSync(path).isFile()) return undefined; // a link or anything else at the path is not a marker
    return readFileSync(path, "utf8");
  } catch (error) { return (error as NodeJS.ErrnoException).code === "ENOENT" ? null : undefined; }
}
/** A temporary file and a rename, so a link at the path is replaced, never followed (SEC-7). Throws when the marker cannot be written. */
function writeResetMarker(ctx: Ctx, id: string): void {
  const path = resetMarkerPath(ctx, id), tmp = `${path}.${process.pid}.${randomUUID()}.tmp`;
  try {
    mkdirSync(join(ctx.pacerHome, "plugin-resets"), { recursive: true, mode: 0o700 });
    writeFileSync(tmp, randomUUID(), { flag: "wx", mode: 0o600 });
    renameSync(tmp, path);
  } catch (error) {
    try { rmSync(tmp, { force: true }); } catch { /* nothing to remove */ }
    throw new CoreError("unavailable", `plugin ${id} was enabled here, but the service could not be told to reset it: ${error instanceof Error ? error.message : String(error)}`, "Enable it again, or enable it in the app.");
  }
}

export class PluginRegistry {
  /** Plugins whose workflow definitions are being synced by this registry: one sync at a time each. */
  private readonly workflowSyncs = new Set<string>();
  private readonly hostLeases = new HostLeaseBroker({ validate: (lease, authority) => this.validateHostLease(lease, authority) });
  private readonly hostCallGenerations = new WeakMap<CallAuthority, string>();
  private readonly hostCallerFetch = new WeakMap<CallAuthority, HostCallerFetchAdmission>();
  private readonly hostCallerIdentity = new WeakMap<CallAuthority, ConfiguredHostIdentityGrant>();
  private readonly hostCallerQuestion = new WeakMap<CallAuthority, PersistedQuestionGrant>();
  private readonly hostCallerUsage = new WeakMap<CallAuthority, ConfiguredRemoteUsageGrant>();
  private readonly retiredProcesses=new Set<Promise<void>>();
  private readonly observationAdmissions=new WeakSet<CallAuthority>();
  private readonly nativeOrcaBridges = new Map<string, { pluginId: string; authority: CallAuthority }>();
  private readonly nativeOrcaBridgeByPlugin = new Map<string, { token: string; authority: CallAuthority }>();
  private eventTimer:ReturnType<typeof setInterval>|undefined;
  private published: Promise<unknown> = Promise.resolve();
  /** Nested depth: host bookkeeping (startup workflow sync) mutates state without outbox noise. */
  private statePublishMute = 0;
  private readonly entries = new Map<string, Entry>();
  private readonly admission = new CallAdmission();
  // Full-session viewer streams have no deadline; they run in their own pool so they can never hold the shared call slots.
  private readonly streamAdmission = new CallAdmission(SESSION_STREAM_SLOTS, 0, "session viewer stream");
  private pendingViewerAdmissions = 0;
  reserveSessionViewer(): (() => void) | null {
    if (this.streamAdmission.activeCount + this.pendingViewerAdmissions >= SESSION_STREAM_SLOTS) return null;
    this.pendingViewerAdmissions++;
    let released = false;
    return () => { if (!released) { released = true; this.pendingViewerAdmissions--; } };
  }
  private readonly refusedShadows = new Set<string>();
  private readonly sleep: (ms: number) => Promise<void>;
  constructor(private readonly deps: RegistryDeps) { this.sleep = deps.sleep ?? (ms => Bun.sleep(ms)); }

  private hostGeneration(ctx: Ctx, e: Entry): string {
    let cfg = EMPTY_PLUGINS;
    try { cfg = cachedStrategy(ctx).plugins ?? EMPTY_PLUGINS; }
    catch (error) { if (!(error instanceof MissingStrategyError)) throw error; }
    return JSON.stringify({ manifest: e.manifest, config: cfg.config[e.id] ?? {}, grant: e.bundled ? null : cfg.installed[e.id] ?? null });
  }

  /** Host state is the sole issuer for this read-only diagnostic check. */
  async checkConfiguredHost(ctx: Ctx, alias: string, repo?: string, signal?: AbortSignal): Promise<ConfiguredHostCheck> {
    return this.issuedHostCheck(ctx, alias, repo === undefined ? {} : { repo }, signal);
  }

  /** Host-only issuer for a declared account folder; the provider can only test directory presence. */
  async checkConfiguredAccountHome(ctx: Ctx, alias: string, account: string, signal?: AbortSignal): Promise<ConfiguredHostCheck> {
    return this.issuedHostCheck(ctx, alias, { account }, signal);
  }

  private async issuedHostCheck(ctx: Ctx, alias: string, target: { repo?: string; account?: string }, signal?: AbortSignal): Promise<ConfiguredHostCheck> {
    const host = loadStrategy(ctx).hosts[alias];
    // A paused host still needs diagnostics; the issued script is read-only.
    if (!host || (target.repo !== undefined && !Object.values(host.repos).includes(target.repo)) ||
      (target.account !== undefined && !Object.hasOwn(host.accounts, target.account)))
      throw new CoreError("capability_denied", "host check target is not configured");
    const home = target.account === undefined ? undefined : host.accounts[target.account]!.home;
    const fingerprint = driftFingerprint(host, [target.repo, home].filter((value): value is string => value !== undefined));
    const providers = this.findAll(ctx, "hostRunner", contribution =>
      Array.isArray(contribution.kinds) && contribution.kinds.length === 1 && contribution.kinds[0] === "ssh");
    if (providers.length !== 1 || providers[0] !== "pacer-ssh")
      throw new CoreError("plugin_unavailable", "bundled SSH host runner provider is required");
    const provider = this.entries.get(providers[0]!)!;
    await this.call(ctx, provider.id, "diagnostic.ping", {}, { deadlineMs: 5000, signal });
    const pin = this.hostRunnerPin(ctx, provider), generation = this.hostGeneration(ctx, provider);
    if (!pin || !provider.served.includes("hostRunner"))
      throw new CoreError("plugin_unavailable", "SSH host runner provider is not ready");
    const directory = controlDir(ctx), original = lstatSync(directory);
    if (!original.isDirectory() || (original.mode & 0o077) !== 0 ||
      (globalThis.process.getuid && original.uid !== globalThis.process.getuid()))
      throw new CoreError("capability_denied", "SSH control directory is not private");
    const controlPath = join(directory, "cm-%C"), timeoutMs = 50_000;
    const argv = sshArgv(ctx, host, target.repo === undefined && home === undefined ? SCRIPTS.PROBE : SCRIPTS.CHECK_REPO,
      home !== undefined ? [home, "home"] : target.repo === undefined ? [] : [target.repo, "check"]);
    const active = () => {
      const current = cachedStrategy(ctx).hosts[alias], now = lstatSync(directory);
      return current && matchesHostFingerprint(current, fingerprint) &&
        pin.alive() && this.hostGeneration(ctx, provider) === generation &&
        now.isDirectory() && now.dev === original.dev && now.ino === original.ino &&
        now.uid === original.uid && (now.mode & 0o7777) === (original.mode & 0o7777) &&
        argv.includes(`ControlPath=${controlPath}`);
    };
    if (!active()) throw new CoreError("capability_denied", "host check snapshot changed before issuance");
    const controller = new AbortController();
    const cancel = () => controller.abort(new CoreError("capability_denied", "host check retired"));
    signal?.addEventListener("abort", cancel, { once: true });
    const watch = setInterval(() => { try { if (!active()) cancel(); } catch { cancel(); } }, 100);
    watch.unref();
    try {
      if (signal?.aborted || !active()) throw new CoreError("capability_denied", "host check retired");
      const result = await this.call<ConfiguredHostCheck>(
        ctx, provider.id, "hostRunner.check", { alias, ...(target.repo === undefined ? {} : { repo: target.repo }),
          ...(home === undefined ? {} : { home }), sshTarget: host.ssh, controlPath },
        { deadlineMs: 60_000, signal: controller.signal, ...pin.options,
          resources: { reads: [], commands: [{ argv, timeoutMs }], stores: [] }, [HOST_CHECK_ISSUER]: true });
      if (home !== undefined && (result.checks.length !== 1 || result.checks[0]?.name !== "account home" ||
        result.checks[0].ok !== result.ok || result.facts !== undefined))
        throw new CoreError("plugin_refused", "SSH provider did not confirm the account-home check");
      if (!active()) throw new CoreError("capability_denied", "host check snapshot changed");
      return result;
    } finally { clearInterval(watch); signal?.removeEventListener("abort", cancel); }
  }

  /** Host-only one-use clone. A matching remote completion receipt is required to settle the mutation lease. */
  async cloneConfiguredHost(ctx: Ctx, grant: ConfiguredHostCloneGrant, signal?: AbortSignal): Promise<{ code: number; stdout: string; stderr: string; timedOut: boolean }> {
    await consumeConfiguredHostClone(ctx, grant);
    const { alias, args, hostFingerprint } = grant.resource;
    const host = loadStrategy(ctx).hosts[alias];
    if (!host || host.paused || matchesHostFingerprint(host, hostFingerprint) === false)
      throw new CoreError("capability_denied", "configured clone host changed");
    const providers = this.findAll(ctx, "hostRunner", contribution =>
      Array.isArray(contribution.kinds) && contribution.kinds.length === 1 && contribution.kinds[0] === "ssh");
    if (providers.length !== 1 || providers[0] !== "pacer-ssh")
      throw new CoreError("plugin_unavailable", "bundled SSH host runner provider is required");
    const provider = this.entries.get(providers[0]!)!;
    await this.call(ctx, provider.id, "diagnostic.ping", {}, { deadlineMs: 5000, signal });
    const pin = this.hostRunnerPin(ctx, provider), generation = this.hostGeneration(ctx, provider);
    if (!pin || !provider.served.includes("hostRunner"))
      throw new CoreError("plugin_unavailable", "SSH host runner provider is not ready");
    const directory = controlDir(ctx), original = lstatSync(directory);
    if (!original.isDirectory() || (original.mode & 0o077) !== 0 ||
      (globalThis.process.getuid && original.uid !== globalThis.process.getuid()))
      throw new CoreError("capability_denied", "SSH control directory is not private");
    const controlPath = join(directory, "cm-%C"), timeoutMs = grant.resource.timeoutMs;
    const active = () => {
      const current = cachedStrategy(ctx).hosts[alias], now = lstatSync(directory);
      return current && !current.paused && matchesHostFingerprint(current, hostFingerprint) &&
        pin.alive() && this.hostGeneration(ctx, provider) === generation &&
        now.isDirectory() && now.dev === original.dev && now.ino === original.ino &&
        now.uid === original.uid && (now.mode & 0o7777) === (original.mode & 0o7777);
    };
    if (!active()) throw new CoreError("capability_denied", "configured clone snapshot changed");
    const controller = new AbortController();
    const cancel = () => controller.abort(new CoreError("capability_denied", "configured clone retired"));
    signal?.addEventListener("abort", cancel, { once: true });
    const watch = setInterval(() => { try { if (!active()) cancel(); } catch { cancel(); } }, 100);
    watch.unref();
    let session: string | undefined;
    try {
      const opened = await this.call<{ session: string }>(ctx, provider.id, "hostRunner.open",
        { alias, sshTarget: host.ssh, controlPath },
        { deadlineMs: 10_000, signal: controller.signal, ...pin.options });
      session = opened.session;
      await validateConfiguredHostClone(ctx, grant);
      if (controller.signal.aborted || !active()) throw new CoreError("capability_denied", "configured clone retired");
      const nonce = beginWorkSync(ctx, { kind: "operation", id: randomUUID(), label: `Remote clone operation on ${alias}` });
      let issued = false;
      try {
        const argv = sshArgv(ctx, host, SCRIPTS.CHECK_REPO, [...args], nonce);
        if (!argv.includes(`ControlPath=${controlPath}`) || !active())
          throw new CoreError("capability_denied", "configured clone SSH path changed");
        issued = true;
        const result = await this.call<{ code: number; stdout: string; stderr: string; timedOut: boolean }>(
          ctx, provider.id, "hostRunner.run",
          { session, script: "CHECK_REPO", args: [...args], timeoutMs, maxBytes: grant.resource.maxBytes, completionNonce: nonce },
          { deadlineMs: 60_000, signal: controller.signal, ...pin.options,
            resources: { reads: [], commands: [{ argv, timeoutMs }], stores: [] }, [HOST_PROVIDER_MUTATION_ISSUER]: true });
        const receipt = `\n__PACER_DONE__=${nonce}\n`;
        if (result.timedOut || result.code === 255 || !result.stdout.endsWith(receipt))
          throw new CoreError("plugin_refused", "remote clone completion is unverified");
        finishWorkSync(ctx, nonce);
        await validateConfiguredHostClone(ctx, grant);
        if (!active()) throw new CoreError("capability_denied", "configured clone host changed after completion");
        return { ...result, stdout: result.stdout.slice(0, -receipt.length) };
      } catch (error) {
        if (!issued) finishWorkSync(ctx, nonce);
        throw error;
      }
    } finally {
      clearInterval(watch); signal?.removeEventListener("abort", cancel);
      if (session) await this.call(ctx, provider.id, "hostRunner.close", { session },
        { deadlineMs: 5000, ...pin.options }).catch(() => {});
    }
  }

  /** Host-only one-use cleanup; uncertain completion retains the durable mutation lease. */
  async cleanConfiguredHost(ctx: Ctx, grant: ConfiguredHostCleanGrant, signal?: AbortSignal): Promise<{ code: number; stdout: string; stderr: string; timedOut: boolean }> {
    await consumeConfiguredHostClean(ctx, grant);
    const { alias, args, hostFingerprint } = grant.resource;
    const host = loadStrategy(ctx).hosts[alias];
    if (!host || matchesHostFingerprint(host, hostFingerprint) === false)
      throw new CoreError("capability_denied", "configured cleanup host changed");
    const providers = this.findAll(ctx, "hostRunner", contribution =>
      Array.isArray(contribution.kinds) && contribution.kinds.length === 1 && contribution.kinds[0] === "ssh");
    if (providers.length !== 1 || providers[0] !== "pacer-ssh")
      throw new CoreError("plugin_unavailable", "bundled SSH host runner provider is required");
    const provider = this.entries.get(providers[0]!)!;
    await this.call(ctx, provider.id, "diagnostic.ping", {}, { deadlineMs: 5000, signal });
    const pin = this.hostRunnerPin(ctx, provider), generation = this.hostGeneration(ctx, provider);
    if (!pin || !provider.served.includes("hostRunner"))
      throw new CoreError("plugin_unavailable", "SSH host runner provider is not ready");
    const directory = controlDir(ctx), original = lstatSync(directory);
    if (!original.isDirectory() || (original.mode & 0o077) !== 0 ||
      (globalThis.process.getuid && original.uid !== globalThis.process.getuid()))
      throw new CoreError("capability_denied", "SSH control directory is not private");
    const controlPath = join(directory, "cm-%C"), timeoutMs = grant.resource.timeoutMs;
    const active = () => {
      const current = cachedStrategy(ctx).hosts[alias], now = lstatSync(directory);
      return current && matchesHostFingerprint(current, hostFingerprint) &&
        pin.alive() && this.hostGeneration(ctx, provider) === generation &&
        now.isDirectory() && now.dev === original.dev && now.ino === original.ino &&
        now.uid === original.uid && (now.mode & 0o7777) === (original.mode & 0o7777);
    };
    if (!active()) throw new CoreError("capability_denied", "configured cleanup snapshot changed");
    const controller = new AbortController();
    const cancel = () => controller.abort(new CoreError("capability_denied", "configured cleanup retired"));
    signal?.addEventListener("abort", cancel, { once: true });
    const watch = setInterval(() => { try { if (!active()) cancel(); } catch { cancel(); } }, 100);
    watch.unref();
    let session: string | undefined;
    try {
      const opened = await this.call<{ session: string }>(ctx, provider.id, "hostRunner.open",
        { alias, sshTarget: host.ssh, controlPath },
        { deadlineMs: 10_000, signal: controller.signal, ...pin.options });
      session = opened.session;
      await validateConfiguredHostClean(ctx, grant);
      if (controller.signal.aborted || !active()) throw new CoreError("capability_denied", "configured cleanup retired");
      const nonce = beginWorkSync(ctx, { kind: "operation", id: randomUUID(), label: `Remote cleanup operation on ${alias}` });
      let issued = false;
      try {
        const argv = sshArgv(ctx, host, SCRIPTS.CLEAN, [...args], nonce);
        if (!argv.includes(`ControlPath=${controlPath}`) || !active())
          throw new CoreError("capability_denied", "configured cleanup SSH path changed");
        issued = true;
        const result = await this.call<{ code: number; stdout: string; stderr: string; timedOut: boolean }>(
          ctx, provider.id, "hostRunner.run",
          { session, script: "CLEAN", args: [...args], timeoutMs, maxBytes: grant.resource.maxBytes, completionNonce: nonce },
          { deadlineMs: 60_000, signal: controller.signal, ...pin.options,
            resources: { reads: [], commands: [{ argv, timeoutMs }], stores: [] }, [HOST_PROVIDER_MUTATION_ISSUER]: true });
        const receipt = `\n__PACER_DONE__=${nonce}\n`;
        if (result.timedOut || result.code === 255 || !result.stdout.endsWith(receipt))
          throw new CoreError("plugin_refused", "remote cleanup completion is unverified");
        finishWorkSync(ctx, nonce);
        await validateConfiguredHostClean(ctx, grant);
        if (!active()) throw new CoreError("capability_denied", "configured cleanup host changed after completion");
        return { ...result, stdout: result.stdout.slice(0, -receipt.length) };
      } catch (error) {
        if (!issued) finishWorkSync(ctx, nonce);
        throw error;
      }
    } finally {
      clearInterval(watch); signal?.removeEventListener("abort", cancel);
      if (session) await this.call(ctx, provider.id, "hostRunner.close", { session },
        { deadlineMs: 5000, ...pin.options }).catch(() => {});
    }
  }

  /** Host-only one-use remote stop. Missing completion leaves the durable mutation lease unsettled. */
  async stopConfiguredHost(ctx: Ctx, grant: ConfiguredHostStopGrant, signal?: AbortSignal): Promise<{ code: number; stdout: string; stderr: string; timedOut: boolean }> {
    consumeConfiguredHostStop(ctx, grant);
    const { alias, args, hostFingerprint } = grant.resource;
    const host = loadStrategy(ctx).hosts[alias];
    if (!host || matchesHostFingerprint(host, hostFingerprint) === false)
      throw new CoreError("capability_denied", "configured stop host changed");
    const providers = this.findAll(ctx, "hostRunner", contribution =>
      Array.isArray(contribution.kinds) && contribution.kinds.length === 1 && contribution.kinds[0] === "ssh");
    if (providers.length !== 1 || providers[0] !== "pacer-ssh")
      throw new CoreError("plugin_unavailable", "bundled SSH host runner provider is required");
    const provider = this.entries.get(providers[0]!)!;
    await this.call(ctx, provider.id, "diagnostic.ping", {}, { deadlineMs: 5000, signal });
    const pin = this.hostRunnerPin(ctx, provider), generation = this.hostGeneration(ctx, provider);
    if (!pin || !provider.served.includes("hostRunner"))
      throw new CoreError("plugin_unavailable", "SSH host runner provider is not ready");
    const directory = controlDir(ctx), original = lstatSync(directory);
    if (!original.isDirectory() || (original.mode & 0o077) !== 0 ||
      (globalThis.process.getuid && original.uid !== globalThis.process.getuid()))
      throw new CoreError("capability_denied", "SSH control directory is not private");
    const controlPath = join(directory, "cm-%C"), timeoutMs = grant.resource.timeoutMs;
    const active = () => {
      const current = cachedStrategy(ctx).hosts[alias], now = lstatSync(directory);
      return current && matchesHostFingerprint(current, hostFingerprint) &&
        pin.alive() && this.hostGeneration(ctx, provider) === generation &&
        now.isDirectory() && now.dev === original.dev && now.ino === original.ino &&
        now.uid === original.uid && (now.mode & 0o7777) === (original.mode & 0o7777);
    };
    if (!active()) throw new CoreError("capability_denied", "configured stop snapshot changed");
    const controller = new AbortController();
    const cancel = () => controller.abort(new CoreError("capability_denied", "configured stop retired"));
    signal?.addEventListener("abort", cancel, { once: true });
    const watch = setInterval(() => { try { if (!active()) cancel(); } catch { cancel(); } }, 100);
    watch.unref();
    let session: string | undefined;
    try {
      const opened = await this.call<{ session: string }>(ctx, provider.id, "hostRunner.open",
        { alias, sshTarget: host.ssh, controlPath },
        { deadlineMs: 10_000, signal: controller.signal, ...pin.options });
      session = opened.session;
      validateConfiguredHostStop(ctx, grant);
      if (controller.signal.aborted || !active()) throw new CoreError("capability_denied", "configured stop retired");
      const nonce = beginWorkSync(ctx, { kind: "operation", id: randomUUID(), label: `Remote stop operation on ${alias}` });
      let issued = false;
      try {
        const argv = sshArgv(ctx, host, SCRIPTS.STOP, [...args], nonce);
        if (!argv.includes(`ControlPath=${controlPath}`) || !active())
          throw new CoreError("capability_denied", "configured stop SSH path changed");
        issued = true;
        const result = await this.call<{ code: number; stdout: string; stderr: string; timedOut: boolean }>(
          ctx, provider.id, "hostRunner.run",
          { session, script: "STOP", args: [...args], timeoutMs, maxBytes: grant.resource.maxBytes, completionNonce: nonce },
          { deadlineMs: timeoutMs + 10_000, signal: controller.signal, ...pin.options,
            resources: { reads: [], commands: [{ argv, timeoutMs }], stores: [] }, [HOST_PROVIDER_MUTATION_ISSUER]: true });
        const receipt = `\n__PACER_DONE__=${nonce}\n`;
        if (result.timedOut || result.code === 255 || !result.stdout.endsWith(receipt))
          throw new CoreError("plugin_refused", "remote stop completion is unverified");
        finishWorkSync(ctx, nonce);
        validateConfiguredHostStop(ctx, grant);
        if (!active()) throw new CoreError("capability_denied", "configured stop host changed after completion");
        return { ...result, stdout: result.stdout.slice(0, -receipt.length) };
      } catch (error) {
        if (!issued) finishWorkSync(ctx, nonce);
        throw error;
      }
    } finally {
      clearInterval(watch); signal?.removeEventListener("abort", cancel);
      if (session) await this.call(ctx, provider.id, "hostRunner.close", { session },
        { deadlineMs: 5000, ...pin.options }).catch(() => {});
    }
  }

  /** Host-only one-use PREPARE with an exact, bounded binary stdin snapshot. */
  async prepareConfiguredHost(ctx: Ctx, grant: ConfiguredHostPrepareGrant, signal?: AbortSignal): Promise<{ code: number; stdout: string; stderr: string; timedOut: boolean }> {
    const input = await consumeConfiguredHostPrepare(ctx, grant);
    const { alias, args, hostFingerprint } = grant.resource;
    const host = loadStrategy(ctx).hosts[alias];
    if (!host || matchesHostFingerprint(host, hostFingerprint) === false)
      throw new CoreError("capability_denied", "configured prepare host changed");
    const providers = this.findAll(ctx, "hostRunner", contribution =>
      Array.isArray(contribution.kinds) && contribution.kinds.length === 1 && contribution.kinds[0] === "ssh");
    if (providers.length !== 1 || providers[0] !== "pacer-ssh")
      throw new CoreError("plugin_unavailable", "bundled SSH host runner provider is required");
    const provider = this.entries.get(providers[0]!)!;
    await this.call(ctx, provider.id, "diagnostic.ping", {}, { deadlineMs: 5000, signal });
    const pin = this.hostRunnerPin(ctx, provider), generation = this.hostGeneration(ctx, provider);
    if (!pin || !provider.served.includes("hostRunner"))
      throw new CoreError("plugin_unavailable", "SSH host runner provider is not ready");
    const directory = controlDir(ctx), original = lstatSync(directory);
    if (!original.isDirectory() || (original.mode & 0o077) !== 0 ||
      (globalThis.process.getuid && original.uid !== globalThis.process.getuid()))
      throw new CoreError("capability_denied", "SSH control directory is not private");
    const controlPath = join(directory, "cm-%C"), timeoutMs = grant.resource.timeoutMs;
    const active = () => {
      const current = cachedStrategy(ctx).hosts[alias], now = lstatSync(directory);
      return current && !current.paused && matchesHostFingerprint(current, hostFingerprint) &&
        pin.alive() && this.hostGeneration(ctx, provider) === generation &&
        now.isDirectory() && now.dev === original.dev && now.ino === original.ino &&
        now.uid === original.uid && (now.mode & 0o7777) === (original.mode & 0o7777);
    };
    if (!active()) throw new CoreError("capability_denied", "configured prepare snapshot changed");
    const controller = new AbortController();
    const cancel = () => controller.abort(new CoreError("capability_denied", "configured prepare retired"));
    signal?.addEventListener("abort", cancel, { once: true });
    const watch = setInterval(() => { try { if (!active()) cancel(); } catch { cancel(); } }, 100);
    watch.unref();
    let session: string | undefined;
    try {
      const opened = await this.call<{ session: string }>(ctx, provider.id, "hostRunner.open",
        { alias, sshTarget: host.ssh, controlPath },
        { deadlineMs: 10_000, signal: controller.signal, ...pin.options });
      session = opened.session;
      await validateConfiguredHostPrepare(ctx, grant);
      if (controller.signal.aborted || !active()) throw new CoreError("capability_denied", "configured prepare retired");
      const nonce = beginWorkSync(ctx, { kind: "operation", id: randomUUID(), label: `Remote prepare operation on ${alias}` });
      let started = false;
      try {
        const argv = sshArgv(ctx, host, SCRIPTS.PREPARE, [...args], nonce);
        if (!argv.includes(`ControlPath=${controlPath}`) || !active())
          throw new CoreError("capability_denied", "configured prepare SSH path changed");
        started = true;
        const result = await this.call<{ code: number; stdout: string; stderr: string; timedOut: boolean }>(
          ctx, provider.id, "hostRunner.run",
          { session, script: "PREPARE", args: [...args], timeoutMs, maxBytes: grant.resource.maxBytes, completionNonce: nonce },
          { deadlineMs: timeoutMs + 10_000, signal: controller.signal, ...pin.options,
            resources: { reads: [], commands: [{ argv, timeoutMs, mode: "prepare-bundle", input,
              inputSha256: createHash("sha256").update(input).digest("hex") }], stores: [] },
            [HOST_PROVIDER_MUTATION_ISSUER]: true });
        const receipt = `\n__PACER_DONE__=${nonce}\n`;
        if (result.timedOut || result.code === 255 || !result.stdout.endsWith(receipt))
          throw new CoreError("plugin_refused", "remote prepare completion is unverified");
        finishWorkSync(ctx, nonce);
        await validateConfiguredHostPrepare(ctx, grant);
        if (!active()) throw new CoreError("capability_denied", "configured prepare host changed after completion");
        return { ...result, stdout: result.stdout.slice(0, -receipt.length) };
      } catch (error) {
        if (!started) finishWorkSync(ctx, nonce);
        throw error;
      }
    } finally {
      clearInterval(watch); signal?.removeEventListener("abort", cancel);
      if (session) await this.call(ctx, provider.id, "hostRunner.close", { session },
        { deadlineMs: 5000, ...pin.options }).catch(() => {});
    }
  }

  /** Host-only one-use START with an exact, bounded binary stdin snapshot. */
  async startConfiguredHost(ctx: Ctx, grant: ConfiguredHostStartGrant, signal?: AbortSignal): Promise<{ code: number; stdout: string; stderr: string; timedOut: boolean }> {
    const input = consumeConfiguredHostStart(ctx, grant);
    const { alias, args, hostFingerprint } = grant.resource;
    const host = loadStrategy(ctx).hosts[alias];
    if (!host || matchesHostFingerprint(host, hostFingerprint) === false)
      throw new CoreError("capability_denied", "configured start host changed");
    const providers = this.findAll(ctx, "hostRunner", contribution =>
      Array.isArray(contribution.kinds) && contribution.kinds.length === 1 && contribution.kinds[0] === "ssh");
    if (providers.length !== 1 || providers[0] !== "pacer-ssh")
      throw new CoreError("plugin_unavailable", "bundled SSH host runner provider is required");
    const provider = this.entries.get(providers[0]!)!;
    await this.call(ctx, provider.id, "diagnostic.ping", {}, { deadlineMs: 5000, signal });
    const pin = this.hostRunnerPin(ctx, provider), generation = this.hostGeneration(ctx, provider);
    if (!pin || !provider.served.includes("hostRunner"))
      throw new CoreError("plugin_unavailable", "SSH host runner provider is not ready");
    const directory = controlDir(ctx), original = lstatSync(directory);
    if (!original.isDirectory() || (original.mode & 0o077) !== 0 ||
      (globalThis.process.getuid && original.uid !== globalThis.process.getuid()))
      throw new CoreError("capability_denied", "SSH control directory is not private");
    const controlPath = join(directory, "cm-%C"), timeoutMs = grant.resource.timeoutMs;
    const active = () => {
      try { validateConfiguredHostStartState(ctx, grant); } catch { return false; }
      const current = cachedStrategy(ctx).hosts[alias], now = lstatSync(directory);
      return current && !current.paused && matchesHostFingerprint(current, hostFingerprint) &&
        pin.alive() && this.hostGeneration(ctx, provider) === generation &&
        now.isDirectory() && now.dev === original.dev && now.ino === original.ino &&
        now.uid === original.uid && (now.mode & 0o7777) === (original.mode & 0o7777);
    };
    if (!active()) throw new CoreError("capability_denied", "configured start snapshot changed");
    const controller = new AbortController();
    const cancel = () => controller.abort(new CoreError("capability_denied", "configured start retired"));
    signal?.addEventListener("abort", cancel, { once: true });
    const watch = setInterval(() => { try { if (!active()) cancel(); } catch { cancel(); } }, 100);
    watch.unref();
    let session: string | undefined;
    try {
      const opened = await this.call<{ session: string }>(ctx, provider.id, "hostRunner.open",
        { alias, sshTarget: host.ssh, controlPath },
        { deadlineMs: 10_000, signal: controller.signal, ...pin.options });
      session = opened.session;
      validateConfiguredHostStart(ctx, grant);
      if (controller.signal.aborted || !active()) throw new CoreError("capability_denied", "configured start retired");
      const nonce = beginWorkSync(ctx, { kind: "operation", id: randomUUID(), label: `Remote start operation on ${alias}` });
      let started = false;
      try {
        const argv = sshArgv(ctx, host, SCRIPTS.START, [...args], nonce);
        if (!argv.includes(`ControlPath=${controlPath}`) || !active())
          throw new CoreError("capability_denied", "configured start SSH path changed");
        started = true;
        const result = await this.call<{ code: number; stdout: string; stderr: string; timedOut: boolean }>(
          ctx, provider.id, "hostRunner.run",
          { session, script: "START", args: [...args], timeoutMs, maxBytes: grant.resource.maxBytes, completionNonce: nonce },
          { deadlineMs: timeoutMs + 10_000, signal: controller.signal, ...pin.options,
            resources: { reads: [], commands: [{ argv, timeoutMs, mode: "start-input", input,
              inputSha256: createHash("sha256").update(input).digest("hex") }], stores: [] },
            [HOST_PROVIDER_MUTATION_ISSUER]: true });
        const receipt = `\n__PACER_DONE__=${nonce}\n`;
        if (result.timedOut || result.code === 255 || !result.stdout.endsWith(receipt))
          throw new CoreError("plugin_refused", "remote start completion is unverified");
        finishWorkSync(ctx, nonce);
        validateConfiguredHostStart(ctx, grant);
        if (!active()) throw new CoreError("capability_denied", "configured start host changed after completion");
        return { ...result, stdout: result.stdout.slice(0, -receipt.length) };
      } catch (error) {
        if (!started) finishWorkSync(ctx, nonce);
        throw error;
      }
    } finally {
      clearInterval(watch); signal?.removeEventListener("abort", cancel);
      if (session) await this.call(ctx, provider.id, "hostRunner.close", { session },
        { deadlineMs: 5000, ...pin.options }).catch(() => {});
    }
  }

  /** Host-only one-use binary upload with an exact, bounded stdin snapshot. */
  async uploadConfiguredHostBinary(ctx: Ctx, grant: ConfiguredHostBinaryUploadGrant, signal?: AbortSignal): Promise<{ code: number; stdout: string; stderr: string; timedOut: boolean }> {
    const input = consumeConfiguredHostBinaryUpload(ctx, grant);
    const { alias, args, hostFingerprint } = grant.resource;
    const host = loadStrategy(ctx).hosts[alias];
    if (!host || matchesHostFingerprint(host, hostFingerprint) === false)
      throw new CoreError("capability_denied", "configured binary upload host changed");
    const providers = this.findAll(ctx, "hostRunner", contribution =>
      Array.isArray(contribution.kinds) && contribution.kinds.length === 1 && contribution.kinds[0] === "ssh");
    if (providers.length !== 1 || providers[0] !== "pacer-ssh")
      throw new CoreError("plugin_unavailable", "bundled SSH host runner provider is required");
    const provider = this.entries.get(providers[0]!)!;
    await this.call(ctx, provider.id, "diagnostic.ping", {}, { deadlineMs: 5000, signal });
    const pin = this.hostRunnerPin(ctx, provider), generation = this.hostGeneration(ctx, provider);
    if (!pin || !provider.served.includes("hostRunner"))
      throw new CoreError("plugin_unavailable", "SSH host runner provider is not ready");
    const directory = controlDir(ctx), original = lstatSync(directory);
    if (!original.isDirectory() || (original.mode & 0o077) !== 0 ||
      (globalThis.process.getuid && original.uid !== globalThis.process.getuid()))
      throw new CoreError("capability_denied", "SSH control directory is not private");
    const controlPath = join(directory, "cm-%C"), timeoutMs = grant.resource.timeoutMs;
    const active = () => {
      try { validateConfiguredHostBinaryUploadState(ctx, grant); } catch { return false; }
      const current = cachedStrategy(ctx).hosts[alias], now = lstatSync(directory);
      return current && !current.paused && matchesHostFingerprint(current, hostFingerprint) &&
        pin.alive() && this.hostGeneration(ctx, provider) === generation &&
        now.isDirectory() && now.dev === original.dev && now.ino === original.ino &&
        now.uid === original.uid && (now.mode & 0o7777) === (original.mode & 0o7777);
    };
    if (!active()) throw new CoreError("capability_denied", "configured binary upload snapshot changed");
    const controller = new AbortController();
    const cancel = () => controller.abort(new CoreError("capability_denied", "configured binary upload retired"));
    signal?.addEventListener("abort", cancel, { once: true });
    const watch = setInterval(() => { try { if (!active()) cancel(); } catch { cancel(); } }, 100);
    watch.unref();
    let session: string | undefined;
    try {
      const opened = await this.call<{ session: string }>(ctx, provider.id, "hostRunner.open",
        { alias, sshTarget: host.ssh, controlPath },
        { deadlineMs: 10_000, signal: controller.signal, ...pin.options });
      session = opened.session;
      validateConfiguredHostBinaryUpload(ctx, grant);
      if (controller.signal.aborted || !active()) throw new CoreError("capability_denied", "configured binary upload retired");
      const nonce = beginWorkSync(ctx, { kind: "operation", id: randomUUID(), label: `Remote binary upload operation on ${alias}` });
      let started = false;
      try {
        const argv = sshArgv(ctx, host, SCRIPTS.BINARY, [...args], nonce);
        if (!argv.includes(`ControlPath=${controlPath}`) || !active())
          throw new CoreError("capability_denied", "configured binary upload SSH path changed");
        started = true;
        const result = await this.call<{ code: number; stdout: string; stderr: string; timedOut: boolean }>(
          ctx, provider.id, "hostRunner.upload",
          { session, script: "BINARY", args: [...args], timeoutMs, maxBytes: grant.resource.maxBytes, completionNonce: nonce },
          { deadlineMs: timeoutMs + 10_000, signal: controller.signal, ...pin.options,
            resources: { reads: [], commands: [{ argv, timeoutMs, mode: "binary-upload", input,
              inputSha256: createHash("sha256").update(input).digest("hex") }], stores: [] },
            [HOST_BINARY_UPLOAD_ISSUER]: true });
        const receipt = `\n__PACER_DONE__=${nonce}\n`;
        if (result.timedOut || result.code === 255 || !result.stdout.endsWith(receipt))
          throw new CoreError("plugin_refused", "remote binary upload completion is unverified");
        finishWorkSync(ctx, nonce);
        validateConfiguredHostBinaryUpload(ctx, grant);
        if (!active()) throw new CoreError("capability_denied", "configured binary upload host changed after completion");
        return { ...result, stdout: result.stdout.slice(0, -receipt.length) };
      } catch (error) {
        if (!started) finishWorkSync(ctx, nonce);
        throw error;
      }
    } finally {
      clearInterval(watch); signal?.removeEventListener("abort", cancel);
      if (session) await this.call(ctx, provider.id, "hostRunner.close", { session },
        { deadlineMs: 5000, ...pin.options }).catch(() => {});
    }
  }

  /** Check committed work after one persisted remote attempt through the bundled provider. */
  async preflightConfiguredHostAttempt(ctx: Ctx, grant: ConfiguredHostAttemptPreflightGrant, signal?: AbortSignal): Promise<{ code: number; stdout: string; stderr: string; timedOut: boolean }> {
    consumeConfiguredHostAttemptPreflight(ctx, grant);
    const { alias, args, hostFingerprint, timeoutMs, maxBytes } = grant.resource;
    const host = loadStrategy(ctx).hosts[alias];
    if (!host || matchesHostFingerprint(host, hostFingerprint) === false)
      throw new CoreError("capability_denied", "configured attempt preflight host changed");
    const providers = this.findAll(ctx, "hostRunner", contribution =>
      Array.isArray(contribution.kinds) && contribution.kinds.length === 1 && contribution.kinds[0] === "ssh");
    if (providers.length !== 1 || providers[0] !== "pacer-ssh")
      throw new CoreError("plugin_unavailable", "bundled SSH host runner provider is required");
    const provider = this.entries.get(providers[0]!)!;
    await this.call(ctx, provider.id, "diagnostic.ping", {}, { deadlineMs: 5000, signal });
    const pin = this.hostRunnerPin(ctx, provider), generation = this.hostGeneration(ctx, provider);
    if (!pin || !provider.served.includes("hostRunner"))
      throw new CoreError("plugin_unavailable", "SSH host runner provider is not ready");
    const directory = controlDir(ctx), original = lstatSync(directory);
    if (!original.isDirectory() || (original.mode & 0o077) !== 0 ||
      (globalThis.process.getuid && original.uid !== globalThis.process.getuid()))
      throw new CoreError("capability_denied", "SSH control directory is not private");
    const controlPath = join(directory, "cm-%C");
    const active = () => {
      try { validateConfiguredHostAttemptPreflight(ctx, grant); } catch { return false; }
      const current = cachedStrategy(ctx).hosts[alias], now = lstatSync(directory);
      return current && matchesHostFingerprint(current, hostFingerprint) &&
        pin.alive() && this.hostGeneration(ctx, provider) === generation &&
        now.isDirectory() && now.dev === original.dev && now.ino === original.ino &&
        now.uid === original.uid && (now.mode & 0o7777) === (original.mode & 0o7777);
    };
    if (!active()) throw new CoreError("capability_denied", "configured attempt preflight snapshot changed");
    const controller = new AbortController();
    const cancel = () => controller.abort(new CoreError("capability_denied", "configured attempt preflight retired"));
    signal?.addEventListener("abort", cancel, { once: true });
    const watch = setInterval(() => { try { if (!active()) cancel(); } catch { cancel(); } }, 100);
    watch.unref();
    let session: string | undefined;
    try {
      const opened = await this.call<{ session: string }>(ctx, provider.id, "hostRunner.open",
        { alias, sshTarget: host.ssh, controlPath },
        { deadlineMs: 10_000, signal: controller.signal, ...pin.options });
      session = opened.session;
      validateConfiguredHostAttemptPreflight(ctx, grant);
      if (controller.signal.aborted || !active()) throw new CoreError("capability_denied", "configured attempt preflight retired");
      const argv = sshArgv(ctx, host, SCRIPTS.PREFLIGHT, [...args]);
      if (!argv.includes(`ControlPath=${controlPath}`) || !active())
        throw new CoreError("capability_denied", "configured attempt preflight SSH path changed");
      const result = await this.call<{ code: number; stdout: string; stderr: string; timedOut: boolean }>(
        ctx, provider.id, "hostRunner.run",
        { session, script: "PREFLIGHT", args: [...args], timeoutMs, maxBytes },
        { deadlineMs: timeoutMs + 10_000, signal: controller.signal, ...pin.options,
          resources: { reads: [], commands: [{ argv, timeoutMs }], stores: [] }, [HOST_ATTEMPT_PREFLIGHT_ISSUER]: true });
      validateConfiguredHostAttemptPreflight(ctx, grant);
      if (!active()) throw new CoreError("capability_denied", "configured attempt preflight host changed after observation");
      return result;
    } finally {
      clearInterval(watch); signal?.removeEventListener("abort", cancel);
      if (session) await this.call(ctx, provider.id, "hostRunner.close", { session },
        { deadlineMs: 5000, ...pin.options }).catch(() => {});
    }
  }

  /** Reconcile an unreceipted PREPARE with one read-only fixed SSH script. */
  async recoverConfiguredHostPrepare(ctx: Ctx, grant: ConfiguredHostPrepareRecoverGrant,
    signal?: AbortSignal): Promise<{ code: number; stdout: string; stderr: string; timedOut: boolean }> {
    await consumeConfiguredHostPrepareRecover(ctx, grant);
    const { alias, args, hostFingerprint, timeoutMs, maxBytes } = grant.resource;
    const host = loadStrategy(ctx).hosts[alias];
    if (!host || host.paused || JSON.stringify(host) !== hostFingerprint)
      throw new CoreError("capability_denied", "configured prepare recovery host changed");
    const providers = this.findAll(ctx, "hostRunner", contribution =>
      Array.isArray(contribution.kinds) && contribution.kinds.length === 1 && contribution.kinds[0] === "ssh");
    if (providers.length !== 1 || providers[0] !== "pacer-ssh")
      throw new CoreError("plugin_unavailable", "bundled SSH host runner provider is required");
    const provider = this.entries.get(providers[0]!)!;
    await this.call(ctx, provider.id, "diagnostic.ping", {}, { deadlineMs: 5000, signal });
    const pin = this.hostRunnerPin(ctx, provider), generation = this.hostGeneration(ctx, provider);
    if (!pin || !provider.served.includes("hostRunner"))
      throw new CoreError("plugin_unavailable", "SSH host runner provider is not ready");
    const directory = controlDir(ctx), original = lstatSync(directory);
    if (!original.isDirectory() || (original.mode & 0o077) !== 0 ||
      (globalThis.process.getuid && original.uid !== globalThis.process.getuid()))
      throw new CoreError("capability_denied", "SSH control directory is not private");
    const controlPath = join(directory, "cm-%C");
    const active = () => {
      const current = loadStrategy(ctx).hosts[alias], now = lstatSync(directory);
      return current && !current.paused && JSON.stringify(current) === hostFingerprint &&
        pin.alive() && this.hostGeneration(ctx, provider) === generation &&
        now.isDirectory() && now.dev === original.dev && now.ino === original.ino &&
        now.uid === original.uid && (now.mode & 0o7777) === (original.mode & 0o7777);
    };
    if (!active()) throw new CoreError("capability_denied", "configured prepare recovery retired");
    const controller = new AbortController();
    const cancel = () => controller.abort(new CoreError("capability_denied", "configured prepare recovery retired"));
    signal?.addEventListener("abort", cancel, { once: true });
    const watch = setInterval(() => { try { if (!active()) cancel(); } catch { cancel(); } }, 100);
    watch.unref();
    let session: string | undefined;
    try {
      const opened = await this.call<{ session: string }>(ctx, provider.id, "hostRunner.open",
        { alias, sshTarget: host.ssh, controlPath },
        { deadlineMs: 10_000, signal: controller.signal, ...pin.options });
      session = opened.session;
      await validateConfiguredHostPrepareRecover(ctx, grant);
      if (controller.signal.aborted || !active())
        throw new CoreError("capability_denied", "configured prepare recovery retired");
      const argv = sshArgv(ctx, host, SCRIPTS.PREPARE_RECOVER, [...args]);
      if (!argv.includes(`ControlPath=${controlPath}`) || !active())
        throw new CoreError("capability_denied", "configured prepare recovery SSH path changed");
      const result = await this.call<{ code: number; stdout: string; stderr: string; timedOut: boolean }>(
        ctx, provider.id, "hostRunner.run",
        { session, script: "PREPARE_RECOVER", args: [...args], timeoutMs, maxBytes },
        { deadlineMs: timeoutMs + 10_000, signal: controller.signal, ...pin.options,
          resources: { reads: [], commands: [{ argv, timeoutMs, mode: "prepare-recover" }], stores: [] },
          [HOST_PREPARE_RECOVER_ISSUER]: true });
      await validateConfiguredHostPrepareRecover(ctx, grant);
      if (!active()) throw new CoreError("capability_denied", "configured prepare recovery host changed after observation");
      return result;
    } finally {
      clearInterval(watch); signal?.removeEventListener("abort", cancel);
      if (session) await this.call(ctx, provider.id, "hostRunner.close", { session },
        { deadlineMs: 5000, ...pin.options }).catch(() => {});
    }
  }

  /** Read one exact persisted remote run through the bundled SSH provider. */
  async reportConfiguredHost(ctx: Ctx, grant: ConfiguredHostReportGrant, signal?: AbortSignal): Promise<{ code: number; stdout: string; stderr: string; timedOut: boolean }> {
    consumeConfiguredHostReport(ctx, grant);
    const { alias, args, hostFingerprint, timeoutMs, maxBytes } = grant.resource;
    const host = loadStrategy(ctx).hosts[alias];
    if (!host || matchesHostFingerprint(host, hostFingerprint) === false)
      throw new CoreError("capability_denied", "configured report host changed");
    const providers = this.findAll(ctx, "hostRunner", contribution =>
      Array.isArray(contribution.kinds) && contribution.kinds.length === 1 && contribution.kinds[0] === "ssh");
    if (providers.length !== 1 || providers[0] !== "pacer-ssh")
      throw new CoreError("plugin_unavailable", "bundled SSH host runner provider is required");
    const provider = this.entries.get(providers[0]!)!;
    await this.call(ctx, provider.id, "diagnostic.ping", {}, { deadlineMs: 5000, signal });
    const pin = this.hostRunnerPin(ctx, provider), generation = this.hostGeneration(ctx, provider);
    if (!pin || !provider.served.includes("hostRunner"))
      throw new CoreError("plugin_unavailable", "SSH host runner provider is not ready");
    const directory = controlDir(ctx), original = lstatSync(directory);
    if (!original.isDirectory() || (original.mode & 0o077) !== 0 ||
      (globalThis.process.getuid && original.uid !== globalThis.process.getuid()))
      throw new CoreError("capability_denied", "SSH control directory is not private");
    const controlPath = join(directory, "cm-%C");
    const active = () => {
      const current = cachedStrategy(ctx).hosts[alias], now = lstatSync(directory);
      return current && matchesHostFingerprint(current, hostFingerprint) &&
        pin.alive() && this.hostGeneration(ctx, provider) === generation &&
        now.isDirectory() && now.dev === original.dev && now.ino === original.ino &&
        now.uid === original.uid && (now.mode & 0o7777) === (original.mode & 0o7777);
    };
    if (!active()) throw new CoreError("capability_denied", "configured report snapshot changed");
    const controller = new AbortController();
    const cancel = () => controller.abort(new CoreError("capability_denied", "configured report retired"));
    signal?.addEventListener("abort", cancel, { once: true });
    const watch = setInterval(() => { try { if (!active()) cancel(); } catch { cancel(); } }, 100);
    watch.unref();
    let session: string | undefined;
    try {
      const opened = await this.call<{ session: string }>(ctx, provider.id, "hostRunner.open",
        { alias, sshTarget: host.ssh, controlPath },
        { deadlineMs: 10_000, signal: controller.signal, ...pin.options });
      session = opened.session;
      validateConfiguredHostReport(ctx, grant);
      if (controller.signal.aborted || !active()) throw new CoreError("capability_denied", "configured report retired");
      const argv = sshArgv(ctx, host, SCRIPTS.REPORT, [...args]);
      if (!argv.includes(`ControlPath=${controlPath}`) || !active())
        throw new CoreError("capability_denied", "configured report SSH path changed");
      const result = await this.call<{ code: number; stdout: string; stderr: string; timedOut: boolean }>(
        ctx, provider.id, "hostRunner.run",
        { session, script: "REPORT", args: [...args], timeoutMs, maxBytes },
        { deadlineMs: timeoutMs + 10_000, signal: controller.signal, ...pin.options,
          resources: { reads: [], commands: [{ argv, timeoutMs }], stores: [] }, [HOST_REPORT_ISSUER]: true });
      validateConfiguredHostReport(ctx, grant);
      if (!active()) throw new CoreError("capability_denied", "configured report host changed after observation");
      return result;
    } finally {
      clearInterval(watch); signal?.removeEventListener("abort", cancel);
      if (session) await this.call(ctx, provider.id, "hostRunner.close", { session },
        { deadlineMs: 5000, ...pin.options }).catch(() => {});
    }
  }

  /** Read bounded metadata for one persisted full-session remote run through the bundled SSH provider. */
  async sessionFilesConfiguredHost(ctx: Ctx, grant: ConfiguredHostSessionFilesGrant, signal?: AbortSignal): Promise<{ code: number; stdout: string; stderr: string; timedOut: boolean }> {
    consumeConfiguredHostSessionFiles(ctx, grant);
    const { alias, args, hostFingerprint, timeoutMs, maxBytes } = grant.resource;
    const host = loadStrategy(ctx).hosts[alias];
    if (!host || matchesHostFingerprint(host, hostFingerprint) === false)
      throw new CoreError("capability_denied", "configured session files host changed");
    const providers = this.findAll(ctx, "hostRunner", contribution =>
      Array.isArray(contribution.kinds) && contribution.kinds.length === 1 && contribution.kinds[0] === "ssh");
    if (providers.length !== 1 || providers[0] !== "pacer-ssh")
      throw new CoreError("plugin_unavailable", "bundled SSH host runner provider is required");
    const provider = this.entries.get(providers[0]!)!;
    await this.call(ctx, provider.id, "diagnostic.ping", {}, { deadlineMs: 5000, signal });
    const pin = this.hostRunnerPin(ctx, provider), generation = this.hostGeneration(ctx, provider);
    if (!pin || !provider.served.includes("hostRunner"))
      throw new CoreError("plugin_unavailable", "SSH host runner provider is not ready");
    const directory = controlDir(ctx), original = lstatSync(directory);
    if (!original.isDirectory() || (original.mode & 0o077) !== 0 ||
      (globalThis.process.getuid && original.uid !== globalThis.process.getuid()))
      throw new CoreError("capability_denied", "SSH control directory is not private");
    const controlPath = join(directory, "cm-%C");
    const active = () => {
      const current = cachedStrategy(ctx).hosts[alias], now = lstatSync(directory);
      return current && matchesHostFingerprint(current, hostFingerprint) &&
        pin.alive() && this.hostGeneration(ctx, provider) === generation &&
        now.isDirectory() && now.dev === original.dev && now.ino === original.ino &&
        now.uid === original.uid && (now.mode & 0o7777) === (original.mode & 0o7777);
    };
    if (!active()) throw new CoreError("capability_denied", "configured session files snapshot changed");
    const controller = new AbortController();
    const cancel = () => controller.abort(new CoreError("capability_denied", "configured session files retired"));
    signal?.addEventListener("abort", cancel, { once: true });
    const watch = setInterval(() => { try { if (!active()) cancel(); else validateConfiguredHostSessionFiles(ctx, grant); } catch { cancel(); } }, 100);
    watch.unref();
    let session: string | undefined;
    try {
      const opened = await this.call<{ session: string }>(ctx, provider.id, "hostRunner.open",
        { alias, sshTarget: host.ssh, controlPath },
        { deadlineMs: 10_000, signal: controller.signal, ...pin.options });
      session = opened.session;
      validateConfiguredHostSessionFiles(ctx, grant);
      if (controller.signal.aborted || !active()) throw new CoreError("capability_denied", "configured session files retired");
      const argv = sshArgv(ctx, host, SCRIPTS.SESSION_FILES, [...args]);
      if (!argv.includes(`ControlPath=${controlPath}`) || !active())
        throw new CoreError("capability_denied", "configured session files SSH path changed");
      const result = await this.call<{ code: number; stdout: string; stderr: string; timedOut: boolean }>(
        ctx, provider.id, "hostRunner.run",
        { session, script: "SESSION_FILES", args: [...args], timeoutMs, maxBytes },
        { deadlineMs: timeoutMs + 10_000, signal: controller.signal, ...pin.options,
          resources: { reads: [], commands: [{ argv, timeoutMs }], stores: [] }, [HOST_SESSION_FILES_ISSUER]: true });
      validateConfiguredHostSessionFiles(ctx, grant);
      if (!active()) throw new CoreError("capability_denied", "configured session files host changed after observation");
      return result;
    } finally {
      clearInterval(watch); signal?.removeEventListener("abort", cancel);
      if (session) await this.call(ctx, provider.id, "hostRunner.close", { session },
        { deadlineMs: 5000, ...pin.options }).catch(() => {});
    }
  }

  /** Read one exact bounded output range of a persisted remote run. */
  async readFromConfiguredHost(ctx: Ctx, grant: ConfiguredHostReadFromGrant, signal?: AbortSignal): Promise<{ code: number; stdout: string; stderr: string; timedOut: boolean }> {
    consumeConfiguredHostReadFrom(ctx, grant);
    const { alias, args, hostFingerprint, timeoutMs, maxBytes } = grant.resource;
    const host = loadStrategy(ctx).hosts[alias];
    if (!host || matchesHostFingerprint(host, hostFingerprint) === false)
      throw new CoreError("capability_denied", "configured read host changed");
    const providers = this.findAll(ctx, "hostRunner", contribution =>
      Array.isArray(contribution.kinds) && contribution.kinds.length === 1 && contribution.kinds[0] === "ssh");
    if (providers.length !== 1 || providers[0] !== "pacer-ssh")
      throw new CoreError("plugin_unavailable", "bundled SSH host runner provider is required");
    const provider = this.entries.get(providers[0]!)!;
    await this.call(ctx, provider.id, "diagnostic.ping", {}, { deadlineMs: 5000, signal });
    const pin = this.hostRunnerPin(ctx, provider), generation = this.hostGeneration(ctx, provider);
    if (!pin || !provider.served.includes("hostRunner"))
      throw new CoreError("plugin_unavailable", "SSH host runner provider is not ready");
    const directory = controlDir(ctx), original = lstatSync(directory);
    if (!original.isDirectory() || (original.mode & 0o077) !== 0 ||
      (globalThis.process.getuid && original.uid !== globalThis.process.getuid()))
      throw new CoreError("capability_denied", "SSH control directory is not private");
    const controlPath = join(directory, "cm-%C");
    const active = () => {
      const current = cachedStrategy(ctx).hosts[alias], now = lstatSync(directory);
      return current && matchesHostFingerprint(current, hostFingerprint) &&
        pin.alive() && this.hostGeneration(ctx, provider) === generation &&
        now.isDirectory() && now.dev === original.dev && now.ino === original.ino &&
        now.uid === original.uid && (now.mode & 0o7777) === (original.mode & 0o7777);
    };
    if (!active()) throw new CoreError("capability_denied", "configured read snapshot changed");
    const controller = new AbortController();
    const cancel = () => controller.abort(new CoreError("capability_denied", "configured read retired"));
    signal?.addEventListener("abort", cancel, { once: true });
    const watch = setInterval(() => { try { if (!active()) cancel(); } catch { cancel(); } }, 100);
    watch.unref();
    let session: string | undefined;
    try {
      const opened = await this.call<{ session: string }>(ctx, provider.id, "hostRunner.open",
        { alias, sshTarget: host.ssh, controlPath },
        { deadlineMs: 10_000, signal: controller.signal, ...pin.options });
      session = opened.session;
      validateConfiguredHostReadFrom(ctx, grant);
      if (controller.signal.aborted || !active()) throw new CoreError("capability_denied", "configured read retired");
      const argv = sshArgv(ctx, host, SCRIPTS.READ_FROM, [...args]);
      if (!argv.includes(`ControlPath=${controlPath}`) || !active())
        throw new CoreError("capability_denied", "configured read SSH path changed");
      const result = await this.call<{ code: number; stdout: string; stderr: string; timedOut: boolean }>(
        ctx, provider.id, "hostRunner.run",
        { session, script: "READ_FROM", args: [...args], timeoutMs, maxBytes },
        { deadlineMs: timeoutMs + 10_000, signal: controller.signal, ...pin.options,
          resources: { reads: [], commands: [{ argv, timeoutMs }], stores: [] }, [HOST_READ_FROM_ISSUER]: true });
      validateConfiguredHostReadFrom(ctx, grant);
      if (!active()) throw new CoreError("capability_denied", "configured read host changed after observation");
      if (result.code === 0 && (!/^(?:[0-9a-f]{2})*$/.test(result.stdout) ||
        result.stdout.length > Number(args[3]) * 2))
        throw new CoreError("plugin_refused", "remote read returned an invalid hex range");
      return result;
    } finally {
      clearInterval(watch); signal?.removeEventListener("abort", cancel);
      if (session) await this.call(ctx, provider.id, "hostRunner.close", { session },
        { deadlineMs: 5000, ...pin.options }).catch(() => {});
    }
  }

  /** Bind one full-session viewer to one persisted run and one bundled SSH child. */
  async streamConfiguredHost(ctx: Ctx, grant: ConfiguredHostSessionStreamGrant,
    onBytes: (bytes: Buffer) => Promise<void>, signal: AbortSignal): Promise<{
      sendInput: (bytes: Buffer) => Promise<void>;
      done: Promise<{ code: number; bytes: number }>;
    }> {
    consumeConfiguredHostSessionStream(ctx, grant);
    const { alias, args, hostFingerprint, timeoutMs, maxBytes } = grant.resource;
    const host = loadStrategy(ctx).hosts[alias];
    if (!host || matchesHostFingerprint(host, hostFingerprint) === false)
      throw new CoreError("capability_denied", "configured session host changed");
    const providers = this.findAll(ctx, "hostRunner", contribution =>
      Array.isArray(contribution.kinds) && contribution.kinds.length === 1 && contribution.kinds[0] === "ssh");
    if (providers.length !== 1 || providers[0] !== "pacer-ssh")
      throw new CoreError("plugin_unavailable", "bundled SSH host runner provider is required");
    const provider = this.entries.get(providers[0]!)!;
    await this.call(ctx, provider.id, "diagnostic.ping", {}, { deadlineMs: 5000, signal });
    const pin = this.hostRunnerPin(ctx, provider), generation = this.hostGeneration(ctx, provider);
    if (!pin || !provider.served.includes("hostRunner"))
      throw new CoreError("plugin_unavailable", "SSH host runner provider is not ready");
    const directory = controlDir(ctx), original = lstatSync(directory);
    if (!original.isDirectory() || (original.mode & 0o077) !== 0 ||
      (globalThis.process.getuid && original.uid !== globalThis.process.getuid()))
      throw new CoreError("capability_denied", "SSH control directory is not private");
    const controlPath = join(directory, "cm-%C"), streamId = randomUUID();
    const active = () => {
      validateConfiguredHostSessionStream(ctx, grant);
      const current = cachedStrategy(ctx).hosts[alias], now = lstatSync(directory);
      return current && matchesHostFingerprint(current, hostFingerprint) &&
        pin.alive() && this.hostGeneration(ctx, provider) === generation &&
        now.isDirectory() && now.dev === original.dev && now.ino === original.ino &&
        now.uid === original.uid && (now.mode & 0o7777) === (original.mode & 0o7777);
    };
    if (!active()) throw new CoreError("capability_denied", "configured session snapshot changed");
    const controller = new AbortController();
    const cancel = () => controller.abort(new CoreError("capability_denied", "configured session viewer retired"));
    signal.addEventListener("abort", cancel, { once: true });
    if (signal.aborted) cancel();
    const watch = setInterval(() => { try { if (!active()) cancel(); } catch { cancel(); } }, 100);
    watch.unref();
    let readyResolve!: () => void, readyReject!: (reason: unknown) => void;
    const ready = new Promise<void>((resolve, reject) => { readyResolve = resolve; readyReject = reject; });
    const done = (async () => {
      let session: string | undefined;
      try {
        if (controller.signal.aborted || !active()) throw new CoreError("capability_denied", "configured session retired");
        const opened = await this.call<{ session: string }>(ctx, provider.id, "hostRunner.open",
          { alias, sshTarget: host.ssh, controlPath },
          { deadlineMs: 10_000, signal: controller.signal, ...pin.options });
        session = opened.session;
        if (controller.signal.aborted || !active()) throw new CoreError("capability_denied", "configured session retired");
        const argv = sshArgv(ctx, host, SCRIPTS.SESSION_PIPE, [...args]);
        if (!argv.includes(`ControlPath=${controlPath}`) || !active())
          throw new CoreError("capability_denied", "configured session SSH path changed");
        const result = await this.call<{ code: number; bytes: number }>(ctx, provider.id, "hostRunner.stream",
          { session, script: "SESSION_PIPE", args: [...args], timeoutMs, maxBytes, streamId },
          { deadlineMs: 0, signal: controller.signal, ...pin.options,
            onStreamProgress: async bytes => {
              if (controller.signal.aborted || !active()) throw new CoreError("capability_denied", "session viewer retired");
              await onBytes(bytes);
              if (controller.signal.aborted || !active()) throw new CoreError("capability_denied", "session viewer retired during output");
            },
            onStreamReady: readyResolve,
            resources: { reads: [], commands: [{ argv, timeoutMs, mode: "session-duplex" }], stores: [] },
            [HOST_SESSION_STREAM_ISSUER]: true });
        if (!active()) throw new CoreError("capability_denied", "configured session changed after stream");
        return result;
      } catch (error) { readyReject(error); throw error; }
      finally {
        clearInterval(watch); signal.removeEventListener("abort", cancel);
        if (session) await this.call(ctx, provider.id, "hostRunner.close", { session },
          { deadlineMs: 5000, ...pin.options }).catch(() => {});
      }
    })();
    void done.catch(() => {});
    await ready;
    return { sendInput: bytes => {
      if (controller.signal.aborted || !active()) return Promise.reject(new CoreError("capability_denied", "session viewer retired"));
      const child = pin.options.expectedProcess;
      if (!child?.alive) return Promise.reject(new CoreError("capability_denied", "session viewer retired"));
      return child.sendStreamInput(streamId, bytes);
    }, done };
  }

  /** Probe the platform of one persisted remote run through the bundled provider. */
  async probeConfiguredHostRuntime(ctx: Ctx, grant: ConfiguredHostRuntimeProbeGrant, signal?: AbortSignal): Promise<{ code: number; stdout: string; stderr: string; timedOut: boolean }> {
    consumeConfiguredHostRuntimeProbe(ctx, grant);
    const { alias, args, hostFingerprint, timeoutMs, maxBytes } = grant.resource;
    const host = loadStrategy(ctx).hosts[alias];
    if (!host || matchesHostFingerprint(host, hostFingerprint) === false)
      throw new CoreError("capability_denied", "configured runtime probe host changed");
    const providers = this.findAll(ctx, "hostRunner", contribution =>
      Array.isArray(contribution.kinds) && contribution.kinds.length === 1 && contribution.kinds[0] === "ssh");
    if (providers.length !== 1 || providers[0] !== "pacer-ssh")
      throw new CoreError("plugin_unavailable", "bundled SSH host runner provider is required");
    const provider = this.entries.get(providers[0]!)!;
    await this.call(ctx, provider.id, "diagnostic.ping", {}, { deadlineMs: 5000, signal });
    const pin = this.hostRunnerPin(ctx, provider), generation = this.hostGeneration(ctx, provider);
    if (!pin || !provider.served.includes("hostRunner"))
      throw new CoreError("plugin_unavailable", "SSH host runner provider is not ready");
    const directory = controlDir(ctx), original = lstatSync(directory);
    if (!original.isDirectory() || (original.mode & 0o077) !== 0 ||
      (globalThis.process.getuid && original.uid !== globalThis.process.getuid()))
      throw new CoreError("capability_denied", "SSH control directory is not private");
    const controlPath = join(directory, "cm-%C");
    const active = () => {
      try { validateConfiguredHostRuntimeProbe(ctx, grant); } catch { return false; }
      const current = cachedStrategy(ctx).hosts[alias], now = lstatSync(directory);
      return current && matchesHostFingerprint(current, hostFingerprint) &&
        pin.alive() && this.hostGeneration(ctx, provider) === generation &&
        now.isDirectory() && now.dev === original.dev && now.ino === original.ino &&
        now.uid === original.uid && (now.mode & 0o7777) === (original.mode & 0o7777);
    };
    if (!active()) throw new CoreError("capability_denied", "configured runtime probe snapshot changed");
    const controller = new AbortController();
    const cancel = () => controller.abort(new CoreError("capability_denied", "configured runtime probe retired"));
    signal?.addEventListener("abort", cancel, { once: true });
    const watch = setInterval(() => { try { if (!active()) cancel(); } catch { cancel(); } }, 100);
    watch.unref();
    let session: string | undefined;
    try {
      const opened = await this.call<{ session: string }>(ctx, provider.id, "hostRunner.open",
        { alias, sshTarget: host.ssh, controlPath },
        { deadlineMs: 10_000, signal: controller.signal, ...pin.options });
      session = opened.session;
      validateConfiguredHostRuntimeProbe(ctx, grant);
      if (controller.signal.aborted || !active()) throw new CoreError("capability_denied", "configured runtime probe retired");
      const argv = sshArgv(ctx, host, SCRIPTS.PROBE, []);
      if (!argv.includes(`ControlPath=${controlPath}`) || !active())
        throw new CoreError("capability_denied", "configured runtime probe SSH path changed");
      const result = await this.call<{ code: number; stdout: string; stderr: string; timedOut: boolean }>(
        ctx, provider.id, "hostRunner.run",
        { session, script: "PROBE", args: [], timeoutMs, maxBytes },
        { deadlineMs: timeoutMs + 10_000, signal: controller.signal, ...pin.options,
          resources: { reads: [], commands: [{ argv, timeoutMs }], stores: [] }, [HOST_RUNTIME_PROBE_ISSUER]: true });
      validateConfiguredHostRuntimeProbe(ctx, grant);
      if (!active()) throw new CoreError("capability_denied", "configured runtime probe host changed after observation");
      return result;
    } finally {
      clearInterval(watch); signal?.removeEventListener("abort", cancel);
      if (session) await this.call(ctx, provider.id, "hostRunner.close", { session },
        { deadlineMs: 5000, ...pin.options }).catch(() => {});
    }
  }

  /** Check one content-addressed binary for one persisted remote run through the bundled provider. */
  async checkConfiguredHostBinary(ctx: Ctx, grant: ConfiguredHostBinaryCheckGrant, signal?: AbortSignal): Promise<{ code: number; stdout: string; stderr: string; timedOut: boolean }> {
    consumeConfiguredHostBinaryCheck(ctx, grant);
    const { alias, args, hostFingerprint, timeoutMs, maxBytes } = grant.resource;
    const host = loadStrategy(ctx).hosts[alias];
    if (!host || matchesHostFingerprint(host, hostFingerprint) === false)
      throw new CoreError("capability_denied", "configured binary host changed");
    const providers = this.findAll(ctx, "hostRunner", contribution =>
      Array.isArray(contribution.kinds) && contribution.kinds.length === 1 && contribution.kinds[0] === "ssh");
    if (providers.length !== 1 || providers[0] !== "pacer-ssh")
      throw new CoreError("plugin_unavailable", "bundled SSH host runner provider is required");
    const provider = this.entries.get(providers[0]!)!;
    await this.call(ctx, provider.id, "diagnostic.ping", {}, { deadlineMs: 5000, signal });
    const pin = this.hostRunnerPin(ctx, provider), generation = this.hostGeneration(ctx, provider);
    if (!pin || !provider.served.includes("hostRunner"))
      throw new CoreError("plugin_unavailable", "SSH host runner provider is not ready");
    const directory = controlDir(ctx), original = lstatSync(directory);
    if (!original.isDirectory() || (original.mode & 0o077) !== 0 ||
      (globalThis.process.getuid && original.uid !== globalThis.process.getuid()))
      throw new CoreError("capability_denied", "SSH control directory is not private");
    const controlPath = join(directory, "cm-%C");
    const active = () => {
      const current = cachedStrategy(ctx).hosts[alias], now = lstatSync(directory);
      return current && matchesHostFingerprint(current, hostFingerprint) &&
        pin.alive() && this.hostGeneration(ctx, provider) === generation &&
        now.isDirectory() && now.dev === original.dev && now.ino === original.ino &&
        now.uid === original.uid && (now.mode & 0o7777) === (original.mode & 0o7777);
    };
    if (!active()) throw new CoreError("capability_denied", "configured binary snapshot changed");
    const controller = new AbortController();
    const cancel = () => controller.abort(new CoreError("capability_denied", "configured binary check retired"));
    signal?.addEventListener("abort", cancel, { once: true });
    const watch = setInterval(() => { try { if (!active()) cancel(); } catch { cancel(); } }, 100);
    watch.unref();
    let session: string | undefined;
    try {
      const opened = await this.call<{ session: string }>(ctx, provider.id, "hostRunner.open",
        { alias, sshTarget: host.ssh, controlPath },
        { deadlineMs: 10_000, signal: controller.signal, ...pin.options });
      session = opened.session;
      validateConfiguredHostBinaryCheck(ctx, grant);
      if (controller.signal.aborted || !active()) throw new CoreError("capability_denied", "configured binary check retired");
      const argv = sshArgv(ctx, host, SCRIPTS.BINARY, [...args]);
      if (!argv.includes(`ControlPath=${controlPath}`) || !active())
        throw new CoreError("capability_denied", "configured binary SSH path changed");
      const result = await this.call<{ code: number; stdout: string; stderr: string; timedOut: boolean }>(
        ctx, provider.id, "hostRunner.run",
        { session, script: "BINARY", args: [...args], timeoutMs, maxBytes },
        { deadlineMs: timeoutMs + 10_000, signal: controller.signal, ...pin.options,
          resources: { reads: [], commands: [{ argv, timeoutMs }], stores: [] }, [HOST_BINARY_CHECK_ISSUER]: true });
      validateConfiguredHostBinaryCheck(ctx, grant);
      if (!active()) throw new CoreError("capability_denied", "configured binary host changed after observation");
      return result;
    } finally {
      clearInterval(watch); signal?.removeEventListener("abort", cancel);
      if (session) await this.call(ctx, provider.id, "hostRunner.close", { session },
        { deadlineMs: 5000, ...pin.options }).catch(() => {});
    }
  }

  /** Host-only preparation seam. It returns no artifact until a later verified claimant is wired. */
  async callIssuedHostFetch(ctx: Ctx, id: string, grant: PersistedFetchGrant, params: unknown,
    claim: HostFetchAdmission["claim"], signal?: AbortSignal): Promise<void> {
    const resource = consumePersistedFetch(ctx, grant);
    const parsed = HOST_RUNNER_METHODS["hostRunner.fetch"].params.safeParse(params);
    if (!parsed.success || parsed.data.script !== "BUNDLE_OUT" ||
      JSON.stringify(parsed.data.args) !== JSON.stringify(resource.args) ||
      parsed.data.timeoutMs > resource.timeoutMs || parsed.data.maxBytes > resource.maxBytes)
      throw new CoreError("capability_denied", "host fetch does not match the persisted run");
    const provider = this.findEntry(ctx, id);
    await this.call(ctx, id, "diagnostic.ping", {}, { deadlineMs: 5000, signal });
    const process = provider.process, generation = this.hostGeneration(ctx, provider);
    if (!process?.alive || !provider.served.includes("hostRunner"))
      throw new CoreError("plugin_unavailable", "host fetch provider is unavailable");
    validatePersistedFetch(ctx, grant);
    await this.call<void>(ctx, id, "hostRunner.fetch", parsed.data,
      { deadlineMs: Math.min(120_000, parsed.data.timeoutMs + 10_000), signal, expectedProcess: process,
        resources: { reads: [], commands: [], stores: [], bundleStages: [{ ...resource,
          args: [...resource.args] as [string, string, string], argv: [...resource.argv] }] },
        [HOST_FETCH_ISSUER]: { grant, process, generation, claim } });
  }

  /** Host-only: attach one persisted fetch grant to the exact caller call authority. */
  async callWithIssuedHostFetch<T>(ctx: Ctx, id: string, method: string, params: unknown,
    grant: PersistedFetchGrant, claim: HostCallerFetchAdmission["claim"], signal?: AbortSignal): Promise<T> {
    validatePersistedFetch(ctx, grant);
    const caller = this.findEntry(ctx, id);
    if (method.startsWith("hostRunner.") || !caller.manifest?.capabilities.some(cap => cap.name === "hosts") ||
      caller.manifest.contributes.hostRunner)
      throw new CoreError("capability_denied", "persisted fetch requires a distinct hosts caller");
    return this.call<T>(ctx, id, method, params, { signal,
      deadlineMs: Math.min(120_000, grant.resource.timeoutMs + 30_000),
      [HOST_CALL_FETCH_ISSUER]: { grant, claim } });
  }

  /** Host-only: attach one configured identity operation to a distinct hosts caller. */
  async callWithIssuedHostIdentity<T>(ctx: Ctx, id: string, method: string, params: unknown,
    grant: ConfiguredHostIdentityGrant, signal?: AbortSignal): Promise<T> {
    await validateConfiguredHostIdentity(ctx, grant);
    const caller = this.findEntry(ctx, id);
    if (method.startsWith("hostRunner.") || !caller.manifest?.capabilities.some(cap => cap.name === "hosts") ||
      caller.manifest.contributes.hostRunner)
      throw new CoreError("capability_denied", "configured identity requires a distinct hosts caller");
    await consumeConfiguredHostIdentity(ctx, grant);
    return this.call<T>(ctx, id, method, params, { signal, deadlineMs: 60_000,
      resources: { reads: [], commands: [], stores: [], hosts: [{ ...grant.resource,
        args: [...grant.resource.args] }] }, [HOST_CALL_IDENTITY_ISSUER]: grant });
  }

  /** Host-only: bind one persisted task question operation to a distinct hosts caller. */
  async callWithIssuedHostQuestion<T>(ctx: Ctx, id: string, method: string, params: unknown,
    grant: PersistedQuestionGrant, signal?: AbortSignal): Promise<T> {
    validatePersistedQuestion(ctx, grant);
    const caller = this.findEntry(ctx, id);
    if (method !== "remoteCaller.questionRead" || grant.resource.script !== "QUESTION" ||
      !caller.manifest?.capabilities.some(cap => cap.name === "hosts") || caller.manifest.contributes.hostRunner)
      throw new CoreError("capability_denied", "persisted question requires a distinct hosts caller");
    consumePersistedQuestion(ctx, grant);
    return this.call<T>(ctx, id, method, params, { signal, deadlineMs: 40_000,
      resources: { reads: [], commands: [], stores: [], hosts: [{ ...grant.resource,
        args: [...grant.resource.args] }] }, [HOST_CALL_QUESTION_ISSUER]: grant });
  }

  /** Host-only: bind one configured passive usage read to a distinct hosts caller. */
  async callWithIssuedHostUsage<T>(ctx: Ctx, id: string, method: string, params: unknown,
    grant: ConfiguredRemoteUsageGrant, signal?: AbortSignal): Promise<T> {
    validateConfiguredRemoteUsage(ctx, grant);
    const caller = this.findEntry(ctx, id);
    if (method !== "remoteCaller.usageRead" || grant.resource.script !== "CODEX_USAGE" ||
      !caller.manifest?.capabilities.some(cap => cap.name === "hosts") || caller.manifest.contributes.hostRunner)
      throw new CoreError("capability_denied", "remote usage requires a distinct hosts caller");
    consumeConfiguredRemoteUsage(ctx, grant);
    return this.call<T>(ctx, id, method, params, { signal, deadlineMs: 90_000,
      resources: { reads: [], commands: [], stores: [], hosts: [{ ...grant.resource,
        args: [...grant.resource.args] }] }, [HOST_CALL_USAGE_ISSUER]: grant });
  }

  private async callBrokerHostFetch(ctx: Ctx, caller: CallAuthority, binding: HostFetchBinding,
    grant: PersistedFetchGrant, timeoutMs: number, maxBytes: number, deadlineAt: number,
    signal: AbortSignal): Promise<{ result: HostFetchResult; ticket: ClaimedBundleTicket }> {
    validatePersistedFetch(ctx, grant);
    const provider = this.entries.get(binding.provider.id);
    const process = binding.provider.process as PluginProcess;
    if (!provider || provider.process !== process || !process.alive ||
      this.hostGeneration(ctx, provider) !== binding.provider.generation)
      throw new CoreError("capability_denied", "bound host fetch provider retired");
    const remaining = deadlineAt - Date.now();
    if (remaining <= 0) throw new CoreError("plugin_timeout", "host fetch deadline expired");
    const params = { session: binding.providerSession, script: "BUNDLE_OUT", args: [...binding.resource.args],
      timeoutMs: Math.min(timeoutMs, binding.resource.timeoutMs, Math.max(1, Math.floor(remaining))), maxBytes };
    let ticket: ClaimedBundleTicket | undefined, stagedResult: StagedFetchResult | undefined;
    try {
      await this.call<void>(ctx, provider.id, "hostRunner.fetch", params,
        { deadlineMs: remaining, signal, expectedProcess: process,
          resources: { reads: [], commands: [], stores: [], bundleStages: [{ ...binding.resource,
            args: [...binding.resource.args] as [string, string, string], argv: [...binding.resource.argv] }] },
          [HOST_FETCH_ISSUER]: { grant, process, generation: binding.provider.generation,
            claim: (providerAuthority, staged) => {
              const source = resolveStagedBundle(providerAuthority, staged.handle);
              if (source.bytes !== staged.bytes || source.sha256 !== staged.sha256)
                throw new CoreError("plugin_refused", "host fetch stage metadata changed");
              ticket = transferStagedBundleOwnership(providerAuthority, staged.handle, caller, grant);
              stagedResult = staged;
            } } });
      if (!ticket || !stagedResult) throw new CoreError("plugin_refused", "host fetch completed without a private claim");
      caller.assertGranted("hosts");
      return { ticket, result: { handle: ticket.id, bytes: stagedResult.bytes, sha256: stagedResult.sha256 } };
    } catch (error) {
      if (ticket) discardTransferredBundle(caller, ticket);
      throw error;
    }
  }

  private validateHostLease(lease: HostLeaseSnapshot, authority: CallAuthority): void {
    authority.assertGranted("hosts");
    this.refresh(authority.ctx);
    const caller = [...this.entries.values()].find(entry => entry.process === lease.callerProcess);
    if (!caller || !ENABLED.has(caller.state) || !caller.process?.alive ||
      !caller.manifest?.capabilities.some(capability => capability.name === "hosts") ||
      this.hostGeneration(authority.ctx, caller) !== lease.callerGeneration)
      throw new CoreError("capability_denied", "host caller generation retired");
    const host = cachedStrategy(authority.ctx).hosts[lease.alias];
    const scoped = this.hostCallerIdentity.get(authority)?.resource;
    const matches = host && (scoped ? matchesHostFingerprint(host, lease.hostFingerprint) : JSON.stringify(host) === lease.hostFingerprint);
    if (!host || host.paused || host.ssh !== lease.sshTarget || !matches)
      throw new CoreError("capability_denied", "host alias changed or is unavailable");
    const provider = this.entries.get(lease.provider.id);
    if (!provider || !ENABLED.has(provider.state) || provider.process !== lease.provider.process ||
      !provider.process?.alive || !provider.served.includes("hostRunner") ||
      this.hostGeneration(authority.ctx, provider) !== lease.provider.generation)
      throw new CoreError("capability_denied", "host provider generation retired");
  }

  private async answerHosts(ctx: Ctx, caller: Entry, callerProcess: PluginProcess,
    authority: CallAuthority, method: string, params: unknown): Promise<unknown> {
    authority.assertGranted("hosts");
    if (caller.manifest?.contributes.hostRunner) throw new CoreError("capability_denied", "host runner providers cannot forward hosts calls");
    if (caller.id === "pacer-exec-direct") {
      if (!callerProcess.alive)
        throw new CoreError("capability_denied", "direct executor has no general SSH broker authority");
      if (method === "capability.hosts.prepareOwned")
        return answerOwnedRemotePrepare(authority, params as { taskId: string; attempt: number }, this);
      if (method === "capability.hosts.claimOwned")
        return answerOwnedRemoteClaim(authority, params as { taskId: string; attempt: number });
      if (method === "capability.hosts.startOwned")
        return answerOwnedRemoteStart(authority, params as { taskId: string; attempt: number });
      if (method === "capability.hosts.pollOwned")
        return answerOwnedRemotePoll(authority, params as { taskId: string; attempt: number });
      if (method === "capability.hosts.readOwnedOutput")
        return answerOwnedRemoteOutput(authority, params as { taskId: string; attempt: number });
      if (method === "capability.hosts.stopOwned")
        return answerOwnedRemoteStop(authority,
          params as { taskId: string; attempt: number; graceMs: number });
      if (method === "capability.hosts.transferOwned")
        return answerOwnedRemoteTransfer(authority, params as { taskId: string; attempt: number });
      throw new CoreError("capability_denied", "direct executor has no general SSH broker authority");
    }
    if (method === "capability.hosts.fetch") {
      const admission = this.hostCallerFetch.get(authority);
      if (!admission) throw new CoreError("capability_denied", "host fetch has no persisted caller grant");
      const request = params as { session: string; timeoutMs: number; maxBytes: number };
      if (request.timeoutMs > admission.grant.resource.timeoutMs ||
        request.maxBytes > admission.grant.resource.maxBytes)
        throw new CoreError("capability_denied", "host fetch exceeds the issued bounds");
      let ticket: ClaimedBundleTicket | undefined, leaseBinding: HostFetchBinding | undefined;
      try {
        const preflight = await this.hostLeases.preflight(authority, request.session, admission.grant);
        await this.hostLeases.fetch(authority, request.session, admission.grant,
          async (binding, signal, deadlineAt) => {
            leaseBinding = binding;
            const claimed = await this.callBrokerHostFetch(ctx, authority, binding, admission.grant,
              request.timeoutMs, request.maxBytes, deadlineAt, signal);
            ticket = claimed.ticket;
            return claimed.result;
          }, () => { if (ticket) discardTransferredBundle(authority, ticket); });
        if (!ticket) throw new CoreError("plugin_refused", "host fetch did not claim a private stage");
        authority.assertGranted("hosts");
        await admission.claim(authority, ticket);
        authority.assertGranted("hosts");
        validatePersistedFetch(ctx, admission.grant);
        if (!leaseBinding) throw new CoreError("capability_denied", "host fetch lease binding is unavailable");
        this.validateHostLease(leaseBinding, authority);
        validateRemotePreflight(ctx, preflight, admission.grant, leaseBinding);
        finalizeClaimedPublication(authority, ticket, preflight);
        return { ok: true };
      } catch (error) {
        if (ticket) rollbackClaimedPublication(authority, ticket);
        if (ticket) discardTransferredBundle(authority, ticket);
        throw error;
      }
    }
    if (method === "capability.hosts.run") {
      const request = params as Parameters<HostLeaseBroker["run"]>[1];
      if (request.script === "QUESTION") {
        const grant = this.hostCallerQuestion.get(authority);
        if (!grant || grant.resource.script !== request.script)
          throw new CoreError("capability_denied", "host question has no persisted grant");
        validatePersistedQuestion(ctx, grant);
        const result = await this.hostLeases.run(authority, request);
        validatePersistedQuestion(ctx, grant);
        return result;
      }
      if (request.script === "SET_IDENTITY") {
        const grant = this.hostCallerIdentity.get(authority);
        if (!grant) throw new CoreError("capability_denied", "host identity has no configured grant");
        await validateConfiguredHostIdentity(ctx, grant);
        const result = await this.hostLeases.run(authority, request);
        await validateConfiguredHostIdentity(ctx, grant);
        return result;
      }
      if (request.script === "CODEX_USAGE") {
        const grant = this.hostCallerUsage.get(authority);
        if (!grant) throw new CoreError("capability_denied", "remote usage has no configured grant");
        validateConfiguredRemoteUsage(ctx, grant);
        const result = await this.hostLeases.run(authority, request);
        validateConfiguredRemoteUsage(ctx, grant);
        return result;
      }
      return this.hostLeases.run(authority, request);
    }
    if (method === "capability.hosts.close") return this.hostLeases.close(authority, params as { session: string });
    if (method !== "capability.hosts.open") throw new CoreError("unknown_op", "unknown hosts method");
    const callerGeneration = this.hostCallGenerations.get(authority);
    if (!callerGeneration) throw new CoreError("capability_denied", "host call has no captured generation");
    this.refresh(ctx);
    if (caller.process !== callerProcess || !callerProcess.alive || !ENABLED.has(caller.state) ||
      this.hostGeneration(ctx, caller) !== callerGeneration)
      throw new CoreError("capability_denied", "host caller process retired");
    const alias = (params as { alias: string }).alias;
    const host = loadStrategy(ctx).hosts[alias];
    if (!host || host.paused) throw new CoreError("not_found", "configured host alias is unavailable");
    const providers = this.findAll(ctx, "hostRunner", contribution =>
      Array.isArray(contribution.kinds) && contribution.kinds.length === 1 && contribution.kinds[0] === "ssh");
    if (providers.length !== 1 || providers[0] === caller.id)
      throw new CoreError("plugin_unavailable", "one distinct SSH host runner provider is required");
    const provider = this.entries.get(providers[0]!)!;
    const remaining = authority.deadlineMs - Date.now();
    if (remaining <= 0) throw new CoreError("plugin_timeout", "host call expired before provider startup");
    await this.call(ctx, provider.id, "diagnostic.ping", {}, { deadlineMs: Math.min(5000, remaining), signal: authority.signal });
    const process = provider.process;
    if (!process?.alive || !provider.served.includes("hostRunner"))
      throw new CoreError("plugin_unavailable", "SSH host runner provider is not ready");
    const providerGeneration = this.hostGeneration(ctx, provider);
    const controlDirectory = controlDir(ctx);
    const controlDirectoryEntry = lstatSync(controlDirectory);
    if (!controlDirectoryEntry.isDirectory() || (controlDirectoryEntry.mode & 0o077) !== 0 ||
      (globalThis.process.getuid && controlDirectoryEntry.uid !== globalThis.process.getuid()))
      throw new CoreError("capability_denied", "SSH control directory is not private");
    const controlPath = join(controlDirectory, "cm-%C");
    const scoped = this.hostCallerIdentity.get(authority)?.resource;
    return this.hostLeases.open(authority, {
      alias, sshTarget: host.ssh, controlPath, hostFingerprint: scoped?.hostFingerprint ?? JSON.stringify(host),
      callerProcess, callerGeneration,
      provider: { id: provider.id, generation: providerGeneration, process,
        invoke: async (providerMethod, input, deadlineAt, signal) => {
          if (provider.process !== process || !process.alive ||
            this.hostGeneration(ctx, provider) !== providerGeneration)
            throw new CoreError("capability_denied", "host provider process changed");
          const deadlineMs = deadlineAt - Date.now();
          if (deadlineMs <= 0) throw new CoreError("plugin_timeout", "host provider deadline expired");
          let resources: CallResources | undefined;
          if (providerMethod === "hostRunner.run") {
            const parsed = HOST_RUNNER_METHODS["hostRunner.run"].params.safeParse(input);
            if (!parsed.success) throw new CoreError("capability_denied", "host operation is not issued for this caller");
            const probe = parsed.data.script === "PROBE" && parsed.data.args.length === 0;
            const repoCheck = parsed.data.script === "CHECK_REPO" && parsed.data.args.length === 2 &&
              parsed.data.args[0]!.length > 0 && parsed.data.args[1] === "check";
            const preflight = parsed.data.script === "PREFLIGHT" && [3, 5].includes(parsed.data.args.length) &&
              parsed.data.args[0]!.startsWith("/") && /^[a-f0-9]{40,64}$/.test(parsed.data.args[1]!) &&
              /^pacer\/[A-Za-z0-9._/-]+$/.test(parsed.data.args[2]!) &&
              !parsed.data.args[2]!.includes("..") && !parsed.data.args[2]!.includes("//") &&
              (parsed.data.args.length === 3 || (/^[a-f0-9]{40}$/.test(parsed.data.args[3]!) &&
                /^[a-f0-9]{64}$/.test(parsed.data.args[4]!)));
            const identity = parsed.data.script === "SET_IDENTITY" && parsed.data.args.length === 3 &&
              parsed.data.args.every(arg => arg.length > 0) && !!parsed.data.completionNonce;
            const question = parsed.data.script === "QUESTION" && parsed.data.args.length === 1;
            const usage = parsed.data.script === "CODEX_USAGE" && parsed.data.args.length <= 1;
            if ((!probe && !repoCheck && !preflight && !identity && !question && !usage) || parsed.data.stdin !== undefined ||
              (!identity && parsed.data.completionNonce !== undefined) || parsed.data.maxBytes > 65_536)
              throw new CoreError("capability_denied", "host operation is not issued for this caller");
            const timeoutMs = Math.min(parsed.data.timeoutMs, Math.max(1, Math.floor(deadlineMs)));
            const currentDirectoryEntry = lstatSync(controlDirectory);
            if (!currentDirectoryEntry.isDirectory() || currentDirectoryEntry.dev !== controlDirectoryEntry.dev ||
              currentDirectoryEntry.ino !== controlDirectoryEntry.ino ||
              currentDirectoryEntry.uid !== controlDirectoryEntry.uid ||
              (currentDirectoryEntry.mode & 0o7777) !== (controlDirectoryEntry.mode & 0o7777))
              throw new CoreError("capability_denied", "SSH control directory changed during provider session");
            const argv = sshArgv(ctx, host, probe ? SCRIPTS.PROBE : preflight ? SCRIPTS.PREFLIGHT :
              identity ? SCRIPTS.SET_IDENTITY : question ? SCRIPTS.QUESTION : usage ? SCRIPTS.CODEX_USAGE : SCRIPTS.CHECK_REPO, parsed.data.args,
              identity ? parsed.data.completionNonce : undefined);
            const issuedDirectoryEntry = lstatSync(controlDirectory);
            if (!argv.includes(`ControlPath=${controlPath}`) ||
              issuedDirectoryEntry.dev !== controlDirectoryEntry.dev ||
              issuedDirectoryEntry.ino !== controlDirectoryEntry.ino ||
              issuedDirectoryEntry.uid !== controlDirectoryEntry.uid ||
              (issuedDirectoryEntry.mode & 0o7777) !== (controlDirectoryEntry.mode & 0o7777))
              throw new CoreError("capability_denied", "SSH control path changed during provider call");
            input = { ...parsed.data, timeoutMs };
            resources = { reads: [], commands: [{ argv, timeoutMs }], stores: [] };
          }
          const output = await this.call(ctx, provider.id, providerMethod, input,
            { deadlineMs, signal, expectedProcess: process, resources,
              ...(providerMethod === "hostRunner.run" && (input as { script?: string }).script === "PROBE" ?
                { [HOST_CALL_PROBE_ISSUER]: true } : {}),
              ...(providerMethod === "hostRunner.run" && (input as { script?: string }).script === "PREFLIGHT" ?
                { [HOST_CALL_PREFLIGHT_ISSUER]: true } : {}),
              ...(providerMethod === "hostRunner.run" && (input as { script?: string }).script === "SET_IDENTITY" ?
                { [HOST_PROVIDER_MUTATION_ISSUER]: true } : {}) });
          if (provider.process !== process || !process.alive ||
            this.hostGeneration(ctx, provider) !== providerGeneration)
            throw new CoreError("capability_denied", "host provider process changed");
          return output;
        } },
    });
  }

  private entry(id: string, manifest: PluginManifest | null, bundled: boolean, dir: string | null): Entry {
    let e = this.entries.get(id);
    if (!e) { e = { nativeIdentity: randomUUID(), nativeUiRevision: 0, nativeSurfaceRevisions: new Map(), id, manifest, bundled, dir, state: "idle", error: null, served: [], pluginProtocol: null, queue: new SerialCalls(), authorities: new Map(), crashes: [], nextStartAt: 0, stopping: false, invalidatedAt: 0, invalidatePending: undefined, lastInvalidLog: new Map(), renders: new Map(), actions: [], inflight: new Set(), cache: new Map() }; this.entries.set(id, e); }
    e.manifest = manifest; e.bundled = bundled; e.dir = dir;
    return e;
  }

  /** Fresh metadata only: failing enabled policies must remain visible to closed mode. */
  policySnapshot(ctx:Ctx):readonly {id:string;manifest:PluginManifest;bundled:boolean;grant:PluginGrant|null;config:Record<string,unknown>}[] {
    this.refresh(ctx);const cfg=pluginsConfig(ctx);
    return [...this.entries.values()].filter(e=>e.manifest&&Object.hasOwn(e.manifest.contributes,"policy")&&["idle","starting","ready","failing"].includes(e.state))
      .sort((a,b)=>a.id.localeCompare(b.id)).map(e=>structuredClone({id:e.id,manifest:e.manifest!,bundled:e.bundled,grant:e.bundled?null:cfg.installed[e.id]??null,config:cfg.config[e.id]??{}}));
  }
  /**
   * Granted, non-disabled policy plugins that cannot take part in decisions: an
   * updated manifest needs a new grant, the manifest is unreadable or incompatible,
   * or the folder is gone. Closed mode refuses while any is listed.
   */
  policyUnavailable(ctx:Ctx):readonly {id:string;reason:string}[] {
    this.refresh(ctx);const cfg=pluginsConfig(ctx);const out=new Map<string,string>();
    const healthy=(e:Entry|undefined)=>!!e?.manifest&&Object.hasOwn(e.manifest.contributes,"policy")&&["idle","starting","ready","failing"].includes(e.state);
    for(const e of this.entries.values()) {
      if(e.bundled||cfg.disabled.includes(e.id)||!cfg.installed[e.id]||healthy(e)) continue;
      // An unreadable old manifest may have been a policy plugin before grants
      // carried the policy marker. Closed mode cannot prove otherwise.
      if(cfg.installed[e.id]!.policy===true||(cfg.installed[e.id]!.policy===undefined&&!e.manifest)||Object.hasOwn(e.manifest?.contributes??{},"policy")) out.set(e.id,`${e.state}${e.error?`: ${e.error}`:""}`);
    }
    for(const [id,grant] of Object.entries(cfg.installed)) if(grant.policy!==false&&!cfg.disabled.includes(id)&&!out.has(id)&&!healthy(this.entries.get(id))&&!this.entries.get(id)?.manifest) out.set(id,this.entries.has(id)?"manifest is unreadable":"plugin folder is missing");
    return [...out].sort(([a],[b])=>a.localeCompare(b)).map(([id,reason])=>({id,reason}));
  }
  private eventTimerState():void {
    const active=[...this.entries.values()].some(e=>e.subscription?.active);
    if(!active&&this.eventTimer){clearInterval(this.eventTimer);this.eventTimer=undefined;}
    if(active&&!this.eventTimer&&this.deps.eventPumpMs!==0){this.eventTimer=setInterval(()=>{void this.pumpEvents();},this.deps.eventPumpMs??100);this.eventTimer.unref();}
  }
  /** Host-owned deterministic pump; independent from public API subscriptions. */
  async pumpEvents():Promise<void> {
    await Promise.all([...this.entries.values()].map(e=>e.subscription?.pump()));this.eventTimerState();
  }
  private retireObservations(e:Entry):void {
    e.subscription?.retire();e.readOwner?.revoke();e.subscription=undefined;e.readOwner=undefined;this.eventTimerState();
  }
  private readOwner(e:Entry,proc:PluginProcess,token:string,method:string):ReadOwner {
    const owner=e.readOwner;
    if(e.process!==proc||!owner||owner.token!==token)throw new CoreError("capability_denied","unknown or foreign read owner");
    const capability=method==="capability.events.subscribe"?"events.subscribe":["capability.tasks.read","capability.tasks.list"].includes(method)?"tasks.read":null;
    if(!capability)throw new CoreError("capability_denied","read owners cannot authorize effects");
    owner.assertGranted(capability);return owner;
  }
  private createReadOwner(ctx:Ctx,e:Entry,proc:PluginProcess,manifest:PluginManifest,grants:readonly string[]):ReadOwner {
    const fingerprint=e.observationFingerprint;
    const owner=new ReadOwner(ctx,manifest,grants,()=>{
      this.refresh(ctx);
      return this.entries.get(e.id)===e&&e.process===proc&&proc.alive&&ENABLED.has(e.state)&&e.observationFingerprint===fingerprint;
    });
    e.readOwner=owner;return owner;
  }
  private canonicalClassifier(e: Entry): boolean {
    const reference = BUNDLED.find(plugin => plugin.manifest.id === "pacer-classify");
    return e.bundled && e.id === "pacer-classify" && reference !== undefined && this.deps.bundled.includes(reference);
  }

  private canonicalEndpoint(e: Entry): boolean {
    const reference = BUNDLED.find(plugin => plugin.manifest.id === "pacer-endpoints");
    return e.bundled && e.id === "pacer-endpoints" && reference !== undefined && this.deps.bundled.includes(reference);
  }

  private classifierConfig(ctx: Ctx): ClassifierConfig {
    try {
      const strategy = loadStrategy(ctx);
      return validateClassifier(strategy.classifier, strategy.providers);
    } catch (error) {
      if (error instanceof MissingStrategyError) return validateClassifier(undefined, {});
      throw error;
    }
  }

  private classifierGeneration(cfg: ClassifierConfig): ClassifierGeneration {
    const reference = BUNDLED.find(plugin => plugin.manifest.id === "pacer-classify")!;
    const config = structuredClone(classifierPluginConfig(cfg));
    const scopes = [...new Set(["ollama", "jev"].flatMap(adapter => [...classifierSnapshot(cfg, adapter as AdapterId).hosts]))];
    const manifest = structuredClone(reference.manifest) as PluginManifest;
    manifest.capabilities = manifest.capabilities.map(capability => capability.name === "net.http"
      ? { ...capability, scopes } : capability);
    return freezeSnapshot({ fingerprint: JSON.stringify({ config, scopes }), manifest, config });
  }

  private generationTask<T>(e: Entry, action: () => Promise<T>): Promise<T> {
    const operation = (e.generationTail ?? Promise.resolve()).then(action);
    e.generationTail = operation.then(() => undefined, () => undefined);
    return operation;
  }

  private updateGeneration(ctx: Ctx, e: Entry, generation: ClassifierGeneration): void {
    e.manifest = generation.manifest;
    if (e.generation?.fingerprint === generation.fingerprint) return;
    e.generation = generation;
    // Serialize retirement behind an in-flight hello; no replacement may start
    // until all old authorities have completed their mandatory revoke cleanup.
    void this.generationTask(e, async () => {
      if (e.processGeneration && e.processGeneration.fingerprint !== e.generation?.fingerprint) {
        try { await this.stopProcess(e); }
        catch (error) { e.generationFailure = error; this.setState(ctx, e, "failing", "classifier generation cleanup failed"); }
      }
    });
  }

  private startGeneration(ctx: Ctx, e: Entry, generation: ClassifierGeneration, deadline: number, signal: AbortSignal): Promise<PluginProcess> {
    return this.generationTask(e, async () => {
      if (e.generationFailure) throw e.generationFailure;
      if (!ENABLED.has(e.state)) throw new CoreError("plugin_unavailable", "classifier is not enabled");
      if (e.generation?.fingerprint !== generation.fingerprint) throw new CoreError("plugin_unavailable", "classifier configuration generation changed before admission");
      if (e.processGeneration && e.processGeneration.fingerprint !== generation.fingerprint) await this.stopProcess(e);
      return this.start(ctx, e, deadline, signal, generation);
    });
  }

  /** Whether this registry was explicitly marked as the serve process's registry. */
  private publishesRuntimeState(): boolean {
    return this.deps.publishRuntimeState === true;
  }
  /** Explicit opt-in used by the serve startup path; never inferred from env or argv. */
  setPublishRuntimeState(value: boolean): void {
    this.deps.publishRuntimeState = value;
  }
  private setState(ctx: Ctx, e: Entry, state: PluginState, error: string | null = null): void {
    if (e.state === state && e.error === error) return;
    e.state = state; e.error = error;
    if (state === "failing") e.failedAtReset = resetMarker(ctx, e.id);
    if (state === "disabled" || state === "needs_grant" || state === "refused" || state === "failing") { e.cache.clear(); e.nativeUiRevision++; }
    if (ctx.readOnly) return; // Passive usage must not create durable plugin event storage.
    // A transient `starting` is never published: it is immediately followed by `ready`,
    // and clients cannot act on it. Keep `ready` (and other visible changes) published.
    if (state === "starting") return;
    // Only the serve process's registry publishes plugin runtime state transitions
    // (starting/ready/idle). Short-lived processes that start plugins to read usage
    // must not flood the shared outbox with lifecycle events.
    const runtimeState = state === "ready" || state === "idle";
    if (runtimeState && !this.publishesRuntimeState()) return;
    // Startup workflow sync starts plugins only to page definitions; keep the outbox quiet
    // so SSE/config tests (and clients) do not see bookkeeping as user-visible changes.
    if (this.statePublishMute > 0) return;
    this.published = this.published.then(() => publish(ctx, [{ type: "entity", data: { kind: "plugin", id: e.id, value: { id: e.id, state, error } } }])).catch(() => {});
    if (state === "failing") appendActivity(ctx, { kind: "plugin_state", level: "warn", text: `Plugin ${e.id} is failing · ${error ?? "unknown error"}` });
  }

  /** Run `fn` without publishing plugin state transitions (host bookkeeping paths). */
  async withoutStatePublish<T>(fn: () => Promise<T>): Promise<T> {
    this.statePublishMute++;
    try {
      return await fn();
    } finally {
      this.statePublishMute--;
    }
  }

  /** Re-read manifests and config; runtime states survive unless config now disables or refuses the plugin. */
  refresh(ctx: Ctx): void {
    const cfg = pluginsConfig(ctx);
    const seen = new Set<string>();
    const apply = (e: Entry, refusal: string | null, grant: PluginGrant | null) => {
      seen.add(e.id);
      // Another process enabled it since it began failing: that is the person's reset.
      // With the native plugin host the Rust owner keeps its own failing mark, which only an enable through the service clears: a
      // marker written by another process must not make Core think the plugin can answer while the owner refuses it.
      const marker = e.state === "failing" && !ctx.env.PACER_HOST_SOCKET ? resetMarker(ctx, e.id) : undefined;
      if (marker !== undefined && e.failedAtReset !== undefined && marker !== e.failedAtReset) { e.crashes = []; e.nextStartAt = 0; e.state = "idle"; }
      if (refusal) { this.retireObservations(e);void this.stop(e); this.setState(ctx, e, "refused", refusal); return; }
      const m = e.manifest!;
      if(Object.hasOwn(m.contributes,"policy")||m.capabilities.some(c=>c.name==="tasks.read"||c.name==="events.subscribe")) {
        const fingerprint=JSON.stringify({manifest:m,config:cfg.config[e.id]??{},grant});
        if(e.observationFingerprint!==undefined&&e.observationFingerprint!==fingerprint) {
          this.retireObservations(e);
          for(const authority of e.authorities.values())void authority.revoke().catch(()=>{});
          void this.generationTask(e,()=>this.stopProcess(e)).catch(()=>this.setState(ctx,e,"failing","observation generation cleanup failed"));
        }
        e.observationFingerprint=fingerprint;
      }

      if(Object.hasOwn(m.contributes,"planner")) {
        const fingerprint=JSON.stringify({manifest:m,config:cfg.config[e.id]??{},grant});
        if(e.plannerFingerprint!==undefined&&e.plannerFingerprint!==fingerprint) {
          for(const authority of e.authorities.values())void authority.revoke().catch(error=>{e.plannerGenerationFailure=error;});
          const retirement=e.plannerRetirement?e.plannerRetirement.then(()=>this.stopProcess(e)):this.stopProcess(e);
          e.plannerRetirement=retirement.catch(error=>{e.plannerGenerationFailure=error;throw error;});
          void e.plannerRetirement.catch(()=>{});
        }
        e.plannerFingerprint=fingerprint;
      }
      // A bundled plugin that is off by default is on only once the person granted it (`canvas.kind.enable`, `plugin enable`).
      const covered = (e.bundled && !this.offByDefault(e.id)) || grantCovers(m, grant);
      if (cfg.disabled.includes(e.id) || (this.offByDefault(e.id) && !grant)) { this.retireObservations(e);void this.stop(e); this.setState(ctx, e, "disabled"); return; }
      if (!covered) {
        const parts = [
          ...m.capabilities.map(c => c.name),
          ...surfaceKinds(m).map(k => `${k} surfaces`),
          ...GRANT_NAME_LISTS.flatMap(field => consentNames(m)[field].map(name => `${CONSENT_WORDS[field]} ${name}`)),
        ];
        this.retireObservations(e); void this.stop(e);
        this.setState(ctx, e, "needs_grant", `needs a grant for ${parts.join(", ") || "no capabilities"}`);
        return;
      }
      if (!ENABLED.has(e.state) && e.state !== "failing") {
        const was = e.state;
        this.setState(ctx, e, "idle");
        // Turned on here or in another process (a terminal's `pacer canvas enable`, whose own sync ends with it): this
        // registry syncs the plugin's workflows, so the service that starts runs has them.
        if ((was === "disabled" || was === "needs_grant") && Object.hasOwn(m.contributes, "workflow")) this.syncWorkflows(ctx, e.id);
      }
    };
    for (const b of this.deps.bundled) {
      const fresh = !this.entries.has(b.manifest.id);
      const e = this.entry(b.manifest.id, b.manifest, true, null);
      // A plugin that is off by default starts off: that is its starting state, not a change, so it publishes no plugin event.
      if (fresh && b.offByDefault === true && !cfg.installed[b.manifest.id]) e.state = "disabled";
      if (this.canonicalClassifier(e)) this.updateGeneration(ctx, e, this.classifierGeneration(this.classifierConfig(ctx)));
      let refusal: string | null = hostRangeAccepts(b.manifest.host, PLUGIN_PROTOCOL_VERSION) ? null : `needs host ${b.manifest.host}; this pacer serves ${PLUGIN_PROTOCOL_VERSION}`;
      // Native bundled plugins are unavailable until a version-matched sibling of pacer-core is present (ADR 0028/0031).
      if (!refusal && b.executable) {
        const siblingRefusal = nativeSiblingRefusal(b.executable, inspectBundledNativeExecutable(b.executable, ctx.env));
        if (siblingRefusal) {
          refusal = siblingRefusal;
          // A missing/outdated sibling at first registration is the plugin's starting state, not a change:
          // starting it refused publishes no plugin event, so startup snapshots keep their sequence.
          // A sibling that disappears or goes stale later still changes state and publishes.
          if (fresh) { e.state = "refused"; e.error = refusal; }
        }
      }
      apply(e, refusal, this.offByDefault(b.manifest.id) ? cfg.installed[b.manifest.id] ?? null : null);
    }
    const root = join(ctx.pacerHome, "plugins");
    // A dangling link (ENOENT) is skipped; any other entry that can't be stat'ed (EACCES, EIO, ELOOP) is listed as refused
    // with its code. Neither ends discovery for the other plugins.
    const folders: string[] = [], unreadable = new Map<string, string>();
    for (const f of existsSync(root) ? readdirSync(root) : []) {
      try { if (statSync(join(root, f)).isDirectory()) folders.push(f); }
      catch (e) {
        const code = (e as NodeJS.ErrnoException).code ?? "unknown";
        // A bundled plugin's id is never replaced: such an entry is refused as a shadow below, like a readable one.
        if (code === "ENOENT") continue;
        if (this.deps.bundled.some(b => b.manifest.id === f)) folders.push(f);
        else unreadable.set(f, code);
      }
    }
    for (const [folder, code] of unreadable) apply(this.entry(folder, null, false, join(root, folder)), `plugin folder cannot be read: ${code}`, null);
    for (const id of this.refusedShadows) if (!folders.includes(id)) this.refusedShadows.delete(id);
    for (const folder of folders) {
      const dir = join(root, folder);
      if (this.deps.bundled.some(b => b.manifest.id === folder)) {
        // One canonical public id belongs to the bundle. Refuse the installed
        // folder without mutating or terminating that bundle's live entry.
        if (!this.refusedShadows.has(folder)) {
          appendPluginLog(ctx, folder, "refused", `installed folder shadows the bundled plugin ${folder}`);
          this.refusedShadows.add(folder);
        }
        continue;
      }
      // A manifest whose check throws (one nested past what the recursive check can walk, say) refuses that plugin
      // only: the rest of the folders are still discovered.
      let read: ReturnType<typeof readManifestFile>;
      try { read = readManifestFile(join(dir, "pacer-plugin.json")); }
      catch (e) { read = { ok: false, error: `manifest cannot be read: ${e instanceof Error ? e.message : String(e)}` }; }
      if (!read.ok) { apply(this.entry(folder, null, false, dir), read.error, null); continue; }
      const m = read.manifest;
      let refusal: string | null = null;
      if (m.id !== folder) refusal = `manifest id ${m.id} does not match folder ${folder}`;
      else if (!PLUGIN_ID.test(folder)) refusal = `invalid folder name ${folder}`;
      else if (!m.entry || isAbsolute(m.entry) || normalize(m.entry).startsWith("..")) refusal = "entry must be a relative path inside the plugin folder";
      else if (Object.hasOwn(m.contributes, "assistant")) refusal = "only bundled plugins may serve the assistant extension point until installed plugins are sandboxed";
      else if (Object.hasOwn(m.contributes, "hostRunner") || Object.hasOwn(m.contributes, "remoteCaller"))
        refusal = "only the bundled pacer-ssh and pacer-remote-caller plugins may serve the hostRunner and remoteCaller extension points";
      else if (!hostRangeAccepts(m.host, PLUGIN_PROTOCOL_VERSION)) refusal = `needs host ${m.host}; this pacer serves ${PLUGIN_PROTOCOL_VERSION}`;
      apply(this.entry(folder, refusal ? null : m, false, dir), refusal, cfg.installed[folder] ?? null);
    }
    for (const [id, e] of this.entries) if (!seen.has(id)) { this.retireObservations(e);void this.stop(e); this.entries.delete(id); }
  }

  /** Sync a plugin's workflow definitions in the background, unless this registry is syncing them already. */
  private syncWorkflows(ctx: Ctx, id: string): void {
    if (this.workflowSyncs.has(id)) return;
    this.workflowSyncs.add(id);
    void import("../workflow/plugin-sync").then(({ syncPluginWorkflows }) => syncPluginWorkflows(ctx, id))
      .catch(error => { appendPluginLog(ctx, id, "workflow", error instanceof Error ? error.message : String(error)); })
      .finally(() => { this.workflowSyncs.delete(id); });
  }

  /** Whether this bundled plugin is off until the person grants it. */
  offByDefault(id: string): boolean { return this.deps.bundled.some(b => b.manifest.id === id && b.offByDefault === true); }

  /** The plugin's current state with no refresh, no start and no event; null when the registry has not loaded it. */
  peek(id: string): PluginState | null { return this.entries.get(id)?.state ?? null; }

  /** Private Core bridge for native reads/mutations; flag-off this registry owns children. */
  nativeSnapshot(ctx: Ctx) {
    this.refresh(ctx);
    const cfg = pluginsConfig(ctx);
    return [...this.entries.values()].map(e => ({
      id: e.id, manifest: e.manifest, bundled: e.bundled, offByDefault: this.offByDefault(e.id), state: e.state, grant: cfg.installed[e.id] ?? null,
      error: e.error, pid: e.process?.pid ?? null, served: e.served,
      protocol: e.pluginProtocol, restarts: e.crashes.length,
      epoch: `${e.nativeIdentity}:${e.nativeUiRevision}`,
      surfaceEpochs: Object.fromEntries(e.nativeSurfaceRevisions),
    }));
  }

  /**
   * Seal spawn argv + hello params for the flag-on ProcessOwner without starting a
   * local child. Refused when the plugin is not enabled.
   */
  nativeSpawnSpec(ctx: Ctx, id: string) {
    const e = this.findEntry(ctx, id);
    if (!ENABLED.has(e.state)) throw new CoreError("plugin_unavailable", `plugin ${id} is ${e.state}${e.error ? `: ${e.error}` : ""}`);
    const manifest = structuredClone(e.manifest!);
    const notifierReference = BUNDLED.find(plugin => plugin.manifest.id === "pacer-notify");
    const canonicalNotifier = e.bundled && e.id === "pacer-notify" && notifierReference !== undefined && this.deps.bundled.includes(notifierReference);
    const config = canonicalNotifier ? Object.freeze({ platform: process.platform }) : pluginsConfig(ctx).config[e.id] ?? {};
    const grants = e.bundled ? manifest.capabilities.map(c => c.name) : (pluginsConfig(ctx).installed[e.id]?.capabilities ?? []);
    const spec = this.spec(ctx, e);
    const env: Record<string, string> = {};
    for (const [key, value] of Object.entries(spec.env)) {
      if (typeof value === "string") env[key] = value;
    }
    return {
      argv: spec.argv,
      cwd: spec.cwd,
      env,
      // The door reports `ready` for a child it finds ready only while Core still lists it otherwise.
      state: e.state,
      // The crash backoff `start()` would sleep through; the owner waits for it instead.
      nextStartAt: e.nextStartAt,
      hello: {
        protocol: PLUGIN_PROTOCOL_VERSION,
        features: ["chunkedResults", "httpBodyChunks", "fileWriteChunks", "plannerInstallTransactions", POLICY_OBSERVATIONS_FEATURE, POLICY_REDACTION_METADATA_FEATURE],
        pacer: currentVersion(),
        manifest,
        config,
        grants,
      },
    };
  }

  /**
   * Seal the flag-off call authority for flag-on ProcessOwner (P4d-7): only the
   * resources the host issued for this call, validated then echoed sealed, and
   * whether flag-off would make it an owning call at all.
   */
  nativeIssueCallAuthority(ctx: Ctx, id: string, options: Omit<CallAuthorityOptions, "bundled" | "observationFingerprint"> = {}) {
    const e = this.findEntry(ctx, id);
    if (!ENABLED.has(e.state)) throw new CoreError("plugin_unavailable", `plugin ${id} is ${e.state}${e.error ? `: ${e.error}` : ""}`);
    const manifest = e.manifest!;
    const grants = e.bundled ? manifest.capabilities.map(c => c.name) : (pluginsConfig(ctx).installed[e.id]?.capabilities ?? []);
    const sealed = sealCallAuthority(ctx, manifest, grants, {
      ...options,
      bundled: e.bundled,
      observationFingerprint: e.observationFingerprint,
    });
    let out = sealed;
    if (sealed.resources.hosts.length && grants.includes("hosts")) {
      out = { ...out, hostSnapshots: this.nativeHostSnapshots(ctx, e, sealed.resources.hosts) };
    }
    if ((sealed.resources.orcaAttempt || sealed.resources.orcaLive) && grants.includes("orca")) {
      const statusExecutable = ctx.which?.("orca") ?? undefined;
      out = {
        ...out,
        orcaContext: {
          home: ctx.home,
          ...(statusExecutable ? { statusExecutable, env: { PATH: ctx.env.PATH ?? "" } } : {}),
        },
      };
      const bridge = this.takeNativeOrcaBridge(id);
      if (bridge) out = { ...out, orcaBridgeToken: bridge.token };
    }
    if (sealed.resources.worktree && grants.includes("worktree")) {
      const git = ctx.which?.("git");
      if (!git) throw new CoreError("plugin_unavailable", "git is unavailable for worktree attach");
      const base = options.resources?.worktree?.base;
      if (typeof base !== "string" || !base || base.length > 256 || base.startsWith("-")) {
        throw new CoreError("invalid_input", "worktree base ref is required for native attach");
      }
      out = {
        ...out,
        worktreeContext: {
          home: ctx.pacerHome,
          providerId: id,
          git,
          base,
          env: {
            PATH: ctx.env.PATH ?? "",
            HOME: ctx.env.HOME ?? ctx.home,
            GIT_CONFIG_GLOBAL: ctx.env.GIT_CONFIG_GLOBAL ?? "/dev/null",
            GIT_CONFIG_SYSTEM: ctx.env.GIT_CONFIG_SYSTEM ?? "/dev/null",
          },
        },
      };
    }
    if (sealed.resources.executorClaim && grants.includes("process.spawn")) {
      out = {
        ...out,
        executorContext: { home: ctx.pacerHome },
      };
    }
    return out;
  }

  /** Stash a live Orca bridge for the next native `call_authority` on this plugin (flag-on path). */
  stashNativeOrcaBridge(pluginId: string, authority: CallAuthority): string {
    const token = randomUUID();
    this.nativeOrcaBridges.set(token, { pluginId, authority });
    this.nativeOrcaBridgeByPlugin.set(pluginId, { token, authority });
    return token;
  }

  nativeAnswerOrcaBridge(token: string, pluginId: string, method: string, params: Record<string, unknown>): Promise<unknown> {
    const row = this.nativeOrcaBridges.get(token);
    if (!row || row.pluginId !== pluginId) throw new CoreError("capability_denied", "Orca bridge token is not active");
    return import("./orca-broker").then(({ answerOrca }) => answerOrca(row.authority, pluginId, method, params));
  }

  private takeNativeOrcaBridge(pluginId: string): { token: string } | undefined {
    const row = this.nativeOrcaBridgeByPlugin.get(pluginId);
    return row ? { token: row.token } : undefined;
  }

  /** Seal SSH provider snapshots for Rust ProcessOwner host attach (P4d-9). */
  private nativeHostSnapshots(ctx: Ctx, caller: Entry, hosts: readonly HostOperationResource[]): HostSnapshotSeal[] {
    this.refresh(ctx);
    const callerGeneration = this.hostGeneration(ctx, caller);
    const providers = this.findAll(ctx, "hostRunner", contribution =>
      Array.isArray(contribution.kinds) && contribution.kinds.length === 1 && contribution.kinds[0] === "ssh");
    if (providers.length !== 1 || providers[0] === caller.id)
      throw new CoreError("plugin_unavailable", "one distinct SSH host runner provider is required");
    const provider = this.entries.get(providers[0]!)!;
    const providerGeneration = this.hostGeneration(ctx, provider);
    const providerProcess = provider.process?.pid ?? provider.nativePid ?? 0;
    const seen = new Set<string>();
    const out: HostSnapshotSeal[] = [];
    for (const op of hosts) {
      if (seen.has(op.alias)) continue;
      seen.add(op.alias);
      const host = loadStrategy(ctx).hosts[op.alias];
      if (!host || host.paused) throw new CoreError("not_found", "configured host alias is unavailable");
      const fingerprint = op.hostFingerprint;
      if (!fingerprint) throw new CoreError("invalid_input", "host fingerprint required");
      out.push({
        alias: op.alias,
        hostFingerprint: fingerprint,
        callerGeneration,
        providerGeneration,
        providerProcess,
        providerId: provider.id,
      });
    }
    return out;
  }

  /** Record a ProcessOwner hello without holding a local PluginProcess. */
  nativeMarkReady(ctx: Ctx, id: string, protocol: string, served: string[]): void {
    const e = this.findEntry(ctx, id);
    e.pluginProtocol = protocol;
    e.served = [...served];
    this.setState(ctx, e, "ready");
  }

  /** The provider child one host-issued SSH sequence must stay on: the local process flag-off, the owner lane's pid flag-on. */
  private hostRunnerPin(ctx: Ctx, provider: Entry): HostRunnerPin | undefined {
    if (ctx.env.PACER_HOST_SOCKET) {
      const pid = provider.nativePid;
      if (!pid || provider.state !== "ready") return undefined;
      return { alive: () => provider.nativePid === pid && provider.state === "ready", options: { expectPid: pid } };
    }
    const process = provider.process;
    if (!process?.alive) return undefined;
    return { alive: () => provider.process === process && process.alive, options: { expectedProcess: process } };
  }

  /** Flag-off host-runner result checks (schema, byte limits), shared with the flag-on owner path. */
  private checkHostRunnerResult<T>(method: string, input: unknown, result: unknown, ownerBoundStream: boolean): T {
    const output = (HOST_RUNNER_METHODS as Record<string, { result: z.ZodType<unknown> }>)[method]!.result.safeParse(result);
    if (!output.success) throw new CoreError("plugin_refused", "host runner returned an invalid result");
    if ((method === "hostRunner.fetch" || (method === "hostRunner.stream" && !ownerBoundStream)) &&
      (output.data as { bytes: number }).bytes > (input as { maxBytes: number }).maxBytes)
      throw new CoreError("plugin_refused", "host runner exceeded the requested byte limit");
    if ((method === "hostRunner.run" || method === "hostRunner.upload") &&
      Buffer.byteLength((output.data as { stdout: string; stderr: string }).stdout) +
        Buffer.byteLength((output.data as { stdout: string; stderr: string }).stderr) > (input as { maxBytes: number }).maxBytes)
      throw new CoreError("plugin_refused", "host runner exceeded the requested byte limit");
    return output.data as T;
  }

  async nativeStop(ctx: Ctx, id: string): Promise<void> {
    const e = this.findEntry(ctx, id);
    e.nativePid = undefined;
    await this.stop(e);
  }

  /** An owner-supervised child exited unasked: the bookkeeping `onExit` does for a local child. */
  nativeCrash(ctx: Ctx, id: string, reason: string): void {
    const e = this.findEntry(ctx, id);
    e.nativePid = undefined;
    if (ENABLED.has(e.state)) this.recordCrash(ctx, e, reason);
  }

  nativeReset(ctx: Ctx, id: string): void {
    const e = this.findEntry(ctx, id);
    e.nativePid = undefined;
    e.crashes = []; e.nextStartAt = 0;
    if (e.state === "failing") e.state = "idle";
    this.refresh(ctx);
    // The native door's enable reaches Core here; the service's registry (another process) resets at its next refresh.
    // Written last, so a failed write does not skip the refresh.
    writeResetMarker(ctx, id);
  }

  /**
   * Core's half of an owner lane's observation generation (ADR 0027): a read owner that stays
   * current while the plugin is enabled and keeps the fingerprint `generation` names, as the
   * generation a local child's subscription holds.
   */
  private nativeObservationOwner(ctx: Ctx, id: string, generation: string): ReadOwner {
    const current = () => {
      this.refresh(ctx);
      const e = this.entries.get(id);
      return !!e?.manifest && ENABLED.has(e.state) && e.observationFingerprint !== undefined
        && observationGeneration(e.observationFingerprint) === generation;
    };
    if (!current()) throw new CoreError("capability_denied", "read owner generation changed");
    const e = this.entries.get(id)!;
    const grants = e.bundled ? e.manifest!.capabilities.map(c => c.name) : pluginsConfig(ctx).installed[id]?.capabilities ?? [];
    return new ReadOwner(ctx, e.manifest!, grants, current);
  }

  /** The events after `since` of the subscribed types (and resets); `since: null` asks only for the cursor a subscription starts at. */
  async nativeObservationEvents(ctx: Ctx, id: string, generation: string, since: number | null, types: readonly string[]) {
    const owner = this.nativeObservationOwner(ctx, id, generation);
    owner.assertGranted("events.subscribe");
    const { eventsSince } = await import("../api/events");
    const { pluginEvent } = await import("./policy-protocol");
    const batch = eventsSince(owner.readContext(), since ?? 0);
    if (since === null) return { last: batch.last };
    const wanted = new Set(types);
    return { events: batch.events.filter(event => event.type === "reset" || wanted.has(event.type)).map(pluginEvent), last: batch.last, reset: batch.reset };
  }

  /** The owner frames the reply to the child and re-checks its size against the request it answers. */
  nativeObservationRead(ctx: Ctx, id: string, generation: string, method: string, params: unknown): Promise<unknown> {
    const transport = { resultFits: (result: unknown) => Buffer.byteLength(`${JSON.stringify({ jsonrpc: "2.0", id: 0, result })}\n`) <= MAX_LINE_BYTES };
    return answerTaskCapability(ctx, method, params, this.nativeObservationOwner(ctx, id, generation), transport);
  }

  /** The owner retired a current generation on a pump or delivery failure, as a subscription's `onRetire` does. */
  nativeObservationRetired(ctx: Ctx, id: string, generation: string, reason: string): void {
    try { this.nativeObservationOwner(ctx, id, generation); } catch { return; }
    appendPluginLog(ctx, id, "observation", reason);
    this.setState(ctx, this.findEntry(ctx, id), "failing", reason);
  }

  /** Bump the surface epoch and drop TS-side cache rows; returns a thunk for deferred bump after a successful ui.action refresh. */
  nativeCacheInvalidator(ctx: Ctx, id: string, surfaceId: string): () => void {
    return () => this.nativeDropCache(ctx, id, surfaceId);
  }

  nativeDropCache(ctx: Ctx, id: string, surfaceId: string): void {
    const e = this.findEntry(ctx, id);
    e.nativeSurfaceRevisions.set(surfaceId, (e.nativeSurfaceRevisions.get(surfaceId) ?? 0) + 1);
    for (const k of [...e.cache.keys()]) if (k.startsWith(`${surfaceId}\u0000`)) e.cache.delete(k);
  }

  /** Current validated manifest, or null when the plugin is unknown or refused. */
  manifestOf(ctx: Ctx, id: string): PluginManifest | null {
    this.refresh(ctx);
    return this.entries.get(id)?.manifest ?? null;
  }

  /** The manifests of the plugins that can be called now, by id. */
  enabledManifests(ctx: Ctx): PluginManifest[] {
    this.refresh(ctx);
    return [...this.entries.values()].filter(e => ENABLED.has(e.state) && e.manifest).map(e => e.manifest!).sort((a, b) => a.id.localeCompare(b.id));
  }

  /**
   * The plugins that check canvas boards, and whether each can be asked now. One that is `failing` (it kept exiting) or
   * needs a grant it was given before (an update added to it) is still a checker that cannot answer: content can bring
   * the first about, so it must not read as "no check plugin". A disabled, removed or refused one is a person's doing
   * (or a change to pacer's own folder) and is not listed.
   */
  canvasCheckers(ctx: Ctx): { manifest: PluginManifest; unable: PluginState | null }[] {
    this.refresh(ctx);
    const granted = pluginsConfig(ctx).installed;
    const out: { manifest: PluginManifest; unable: PluginState | null }[] = [];
    for (const e of [...this.entries.values()].sort((a, b) => a.id.localeCompare(b.id))) {
      if (!e.manifest?.contributes.canvasCheck) continue;
      if (ENABLED.has(e.state)) out.push({ manifest: e.manifest, unable: null });
      else if (e.state === "failing" || (e.state === "needs_grant" && granted[e.id])) out.push({ manifest: e.manifest, unable: e.state });
    }
    return out;
  }

  /**
   * Every canvas kind a plugin declares, enabled or not, with the plugin's state. The person turns a kind on (`canvas.kind.enable`)
   * before any plugin of it checks a board, so a plugin that is off is listed too.
   */
  canvasKindPlugins(ctx: Ctx): { manifest: PluginManifest; state: PluginState; bundled: boolean }[] {
    this.refresh(ctx);
    return [...this.entries.values()]
      .filter(e => e.manifest?.contributes.canvasCheck && e.state !== "refused")
      .sort((a, b) => a.id.localeCompare(b.id))
      .map(e => ({ manifest: e.manifest!, state: e.state, bundled: e.bundled }));
  }

  list(ctx: Ctx): PluginInfo[] {
    this.refresh(ctx);
    const cfg = pluginsConfig(ctx);
    return [...this.entries.values()].sort((a, b) => a.id.localeCompare(b.id)).map(e => ({
      ui: this.counts(e), surfaces: surfaceKinds(e.manifest),
      id: e.id, version: e.manifest?.version ?? "", publisher: e.manifest?.publisher ?? "", tier: e.manifest?.tier ?? "free", bundled: e.bundled,
      enabled: ENABLED.has(e.state) || e.state === "failing", state: e.state, contributes: Object.keys(e.manifest?.contributes ?? {}),
      capabilities: e.manifest?.capabilities ?? [], grant: cfg.installed[e.id] ?? null, error: e.error, pid: e.process?.pid ?? null,
    }));
  }

  /** The skills enabled plugins contribute, with where each body is read. Starts nothing. */
  agentSkillSources(ctx: Ctx): { id: string; version: string; bundled: boolean; skills: AgentSkillContribution["skills"]; dir: string | null; files?: Readonly<Record<string, string>> }[] {
    this.refresh(ctx);
    return [...this.entries.values()]
      .filter(e => e.manifest?.contributes.agentSkill && (ENABLED.has(e.state) || e.state === "failing"))
      .sort((a, b) => a.id.localeCompare(b.id))
      .map(e => ({ id: e.id, version: e.manifest!.version, bundled: e.bundled, skills: e.manifest!.contributes.agentSkill!.skills, dir: e.dir, files: e.bundled ? this.deps.bundled.find(b => b.manifest.id === e.id)?.files : undefined }));
  }

  private counts(e: Entry): Record<SurfaceKind, number> {
    const ui = e.manifest ? uiOf(e.manifest) : null;
    return { activity: ui?.activity.length ?? 0, panelTabs: ui?.panelTabs.length ?? 0, settings: ui?.settings.length ?? 0, status: ui?.status.length ?? 0 };
  }

  /** Surfaces of every enabled, granted plugin. Starts nothing. */
  uiList(ctx: Ctx): SurfaceInfo[] {
    this.refresh(ctx);
    const out: SurfaceInfo[] = [];
    for (const e of [...this.entries.values()].sort((a, b) => a.id.localeCompare(b.id))) {
      const ui = e.manifest ? uiOf(e.manifest) : null;
      if (!ui || !(ENABLED.has(e.state) || e.state === "failing")) continue;
      const hidden = readPluginSettings(ctx, e.id).hidden;
      for (const kind of KINDS) for (const s of ui[kind]) out.push({ plugin: e.id, surface: kind, id: s.id, title: s.title, icon: "icon" in s ? s.icon : null, context: "context" in s ? s.context : "global", visible: !hidden.includes(`${kind}:${s.id}`), state: e.state });
    }
    return out;
  }

  /** The manifest settings schema of a plugin that has a settings page. */
  settingsSchema(ctx: Ctx, id: string) {
    const e = this.findEntry(ctx, id);
    const page = e.manifest ? uiOf(e.manifest)?.settings[0] : undefined;
    if (!page) throw new CoreError("not_found", `plugin ${id} has no settings page`);
    if (!(ENABLED.has(e.state) || e.state === "failing")) throw new CoreError("plugin_unavailable", `plugin ${id} is ${e.state}`);
    return page;
  }

  /** Ask a running plugin to veto values; a plugin that is not running cannot object. */
  async validateWithPlugin(ctx: Ctx, id: string, pageId: string, values: Record<string, unknown>): Promise<{ path: string; message: string }[]> {
    const e = this.findEntry(ctx, id);
    if (e.state !== "ready") return [];
    const r = await this.call<{ ok: boolean; errors?: { path: string; message: string }[] }>(ctx, id, "ui.settings.validate", { id: pageId, values });
    return r.ok ? [] : (r.errors ?? []);
  }

  hasSurface(ctx: Ctx, id: string, kind: SurfaceKind, surfaceId: string): boolean {
    const e = this.findEntry(ctx, id);
    const ui = e.manifest ? uiOf(e.manifest) : null;
    return !!ui?.[kind].some(s => s.id === surfaceId);
  }

  /** Deterministic enabled contribution selection; canonical bundles precede installed providers. */
  find(ctx: Ctx, point: ObjectContributionPoint, predicate: (contribution: Record<string, unknown>) => boolean): string | null {
    this.refresh(ctx);
    const candidates = [...this.entries.values()].filter(entry => ENABLED.has(entry.state) && entry.manifest
      && Object.hasOwn(entry.manifest.contributes, point));
    candidates.sort((a, b) => Number(b.bundled) - Number(a.bundled) || a.id.localeCompare(b.id));
    return candidates.find(entry => predicate(entry.manifest!.contributes[point] ?? {}))?.id ?? null;
  }

  /** Fan-out providers use lexical id order, independent of bundle preference. */
  findAll(ctx: Ctx, point: ObjectContributionPoint, predicate: (contribution: Record<string, unknown>) => boolean = () => true): string[] {
    this.refresh(ctx);
    return [...this.entries.values()].filter(entry => ENABLED.has(entry.state) && entry.manifest
      && Object.hasOwn(entry.manifest.contributes, point) && predicate(entry.manifest.contributes[point] ?? {}))
      .map(entry => entry.id).sort();
  }

  private findEntry(ctx: Ctx, id: string): Entry {
    if (!this.entries.size) this.refresh(ctx);
    const e = this.entries.get(id);
    if (!e) { this.refresh(ctx); const again = this.entries.get(id); if (!again) throw new CoreError("unknown_plugin", `unknown plugin ${id}`); return again; }
    return e;
  }

  private spec(ctx: Ctx, e: Entry): SpawnSpec {
    const env = { PATH: ctx.env.PATH, HOME: ctx.home, PACER_HOME: ctx.pacerHome, PACER_PLUGIN_ID: e.id, PACER_PLUGIN_PROTOCOL: PLUGIN_PROTOCOL_VERSION, BUN_RUNTIME_TRANSPILER_CACHE_PATH: "" };
    if (e.bundled) {
      const spec = this.deps.spawnBundled(ctx, e.id);
      // Only the trusted launcher may issue a fixed development core selector.
      // Installed peers never inherit it, nor any other launcher environment.
      return { ...spec, env: { ...env, ...(typeof spec.env.PACER_CORE_ARGV === "string" ? {PACER_CORE_ARGV:spec.env.PACER_CORE_ARGV} : {}) } };
    }
    return { argv: [join(e.dir!, e.manifest!.entry!)], cwd: e.dir!, env };
  }

  private async start(ctx: Ctx, e: Entry, deadlineAt = Infinity, signal?: AbortSignal, generation?: ClassifierGeneration): Promise<PluginProcess> {
    // A process outlives its launching request; each pending call owns its signal separately.
    const {operation:_operation,...processCtx}=ctx;
    ctx=withoutCallerGrant(processCtx);
    // Flag-on serve: ProcessOwner supervises children. Refuse a second live owner.
    if (ctx.env.PACER_HOST_SOCKET) {
      throw new CoreError("plugin_unavailable", "native process owner supervises plugin children");
    }
    if (e.starting) return e.starting;
    if (e.process?.alive) return e.process;
    e.starting = (async () => {
      const wait = e.nextStartAt - Date.now();
      if (signal?.aborted || Date.now() >= deadlineAt || Date.now() + wait >= deadlineAt) throw new CoreError("plugin_timeout", "plugin call expired before startup");
      if (wait > 0) await this.sleep(wait);
      if (signal?.aborted || Date.now() >= deadlineAt) throw new CoreError("plugin_timeout", "plugin call expired before startup");
      this.setState(ctx, e, "starting");
      const manifest = generation?.manifest ?? structuredClone(e.manifest!);
      const notifierReference = BUNDLED.find(plugin => plugin.manifest.id === "pacer-notify");
      const canonicalNotifier = e.bundled && e.id === "pacer-notify" && notifierReference !== undefined && this.deps.bundled.includes(notifierReference);
      const config = canonicalNotifier ? Object.freeze({ platform: process.platform }) : generation?.config ?? pluginsConfig(ctx).config[e.id] ?? {};
      const proc = new PluginProcess(this.spec(ctx, e), {
        spawn: this.deps.spawn,
        onRequest: async (m, p, metadata, deliver, transport) => {
          const parsed = pluginMetadata.safeParse(metadata);
          if(!parsed.success)throw new CoreError("capability_denied","invalid plugin authority metadata");
          const token=parsed.data&&"capabilityCall" in parsed.data?parsed.data.capabilityCall:undefined;
          const readToken=parsed.data&&"readOwner" in parsed.data?parsed.data.readOwner:undefined;
          const authority = token && e.process === proc ? e.authorities.get(token as string) : undefined;
          if(m==="capability.events.subscribe"||m==="capability.tasks.read"||m==="capability.tasks.list") {
            if(!proc.supports(POLICY_OBSERVATIONS_FEATURE))throw new CoreError("capability_denied","observation transport not negotiated");
            const capability=m==="capability.events.subscribe"?"events.subscribe":"tasks.read";
            if(!manifest.capabilities.some(c=>c.name===capability))throw new CoreError("capability_denied",`plugin ${e.id} did not declare ${capability}`);
            const owner=readToken?this.readOwner(e,proc,readToken as string,m):authority;
            if(!owner)throw new CoreError("capability_denied","observations require an active pending call or read owner");
            owner.assertGranted(capability);
            if(m!=="capability.events.subscribe")return answerTaskCapability(owner.ctx,m,p,owner,transport);
            if(!transport)throw new CoreError("capability_denied","observations require a captured transport");
            const input=POLICY_CAPABILITY_METHODS[m]!.params.safeParse(p);
            if(!input.success)throw new CoreError("invalid_input","invalid subscription types");
            const types=(input.data as {types:string[]}).types;
            if(new Set(types).size!==types.length)throw new CoreError("invalid_input","subscription types must be unique");
            if(owner.ctx.env.PACER_WORK_GRANT)throw new CoreError("not_allowed","Work grants cannot subscribe to global events");
            if(!transport.resultFits({ok:true,readOwner:"pro_"+"0".repeat(64)}))throw new CoreError("too_large","subscription acknowledgement exceeds transport frame");
            if(owner instanceof CallAuthority&&!this.observationAdmissions.has(owner))throw new CoreError("capability_denied","subscription bootstrap requires doctor or policy admission");
            const {eventsSince}=await import("../api/events");
            owner.assertGranted("events.subscribe");
            const grants=e.bundled?manifest.capabilities.map(c=>c.name):pluginsConfig(ctx).installed[e.id]?.capabilities??[];
            const generationOwner=e.readOwner??this.createReadOwner(owner.readContext(),e,proc,manifest,grants);
            generationOwner.assertGranted("events.subscribe");
            e.subscription?.retire(undefined,false);
            const subscription=new EventSubscription(generationOwner,types,{
              read:cursor=>eventsSince(generationOwner.readContext(),cursor),
              deliver:(event,guard)=>proc.notifyBounded("$/event",event,()=>{guard();if(e.process!==proc)throw new CoreError("capability_denied","event process retired");}),
              onRetire:reason=>{if(e.subscription!==subscription)return;appendPluginLog(ctx,e.id,"observation",reason);this.setState(ctx,e,"failing",reason);void this.stop(e).catch(()=>{});},
            });
            e.subscription=subscription;
            const result={ok:true,readOwner:generationOwner.token};if(deliver)deliver(result);this.eventTimerState();return Promise.resolve(result);
          }
          if(readToken)throw new CoreError("capability_denied","read owner cannot authorize this method");
          return answerCapability(authority?.ctx ?? ctx, { id: e.id, manifest, ...(generation || canonicalNotifier ? { config } : {}) }, m, p, authority, deliver, transport,
            (hostMethod, hostParams, owner) => this.answerHosts(owner.ctx, e, proc, owner, hostMethod, hostParams));
        },
        onNotification: (m, p) => this.notified(ctx, e, m, p),
        validateReadOwner:(token,method)=>{this.readOwner(e,proc,token,method);},
        onStderr: line => appendPluginLog(ctx, e.id, "stderr", line),
        onDisconnect:()=>{
          this.retiredProcesses.add(proc.exited);void proc.exited.then(()=>this.retiredProcesses.delete(proc.exited));
          if(e.process!==proc)return;
          this.retireObservations(e);
          for(const authority of e.authorities.values())void authority.revoke().catch(()=>appendPluginLog(ctx,e.id,"cleanup","owned capability cleanup failed"));
        },
        onExit: info => this.onExit(ctx, e, proc, info),
      });
      e.process = proc; e.processGeneration = generation;e.processObservationFingerprint=e.observationFingerprint;
      const grants = e.bundled ? manifest.capabilities.map(c => c.name) : (pluginsConfig(ctx).installed[e.id]?.capabilities ?? []);
      try {
        const raw = await proc.request(HELLO_METHOD, { protocol: PLUGIN_PROTOCOL_VERSION, features: ["chunkedResults", "httpBodyChunks", "fileWriteChunks", "plannerInstallTransactions",POLICY_OBSERVATIONS_FEATURE,POLICY_REDACTION_METADATA_FEATURE], pacer: currentVersion(), manifest, config, grants }, Math.min(HELLO_DEADLINE_MS, Math.max(1, deadlineAt - Date.now())), { signal });
        const hello = helloResult.safeParse(raw);
        if (!hello.success) throw new CoreError("plugin_refused", `handshake reply is malformed: ${hello.error.issues[0]?.message ?? "unknown"}`);
        const major = Number(hello.data.protocol.split(".")[0]);
        if (major !== PLUGIN_PROTOCOL_MAJOR) throw new CoreError("plugin_refused", `plugin speaks protocol ${hello.data.protocol}; this pacer serves ${PLUGIN_PROTOCOL_VERSION}`);
        if (hello.data.id !== manifest.id || hello.data.version !== manifest.version) throw new CoreError("plugin_refused", `handshake identity ${hello.data.id}@${hello.data.version} does not match the manifest ${manifest.id}@${manifest.version}`);
        proc.setFeatures(major === 1 && Number(hello.data.protocol.split(".")[1]) >= 1 ? (hello.data.features ?? []).filter(feature => feature === "chunkedResults" || (feature === "httpBodyChunks" && Number(hello.data.protocol.split(".")[1]) >= 2) || (feature === "fileWriteChunks" && Number(hello.data.protocol.split(".")[1]) >= 4) || (feature === "plannerInstallTransactions" && Number(hello.data.protocol.split(".")[1]) >= 4) || (feature===POLICY_OBSERVATIONS_FEATURE&&Number(hello.data.protocol.split(".")[1])>=6) || (feature===POLICY_REDACTION_METADATA_FEATURE&&Number(hello.data.protocol.split(".")[1])>=8)) : []);
        e.pluginProtocol = hello.data.protocol;
        e.served = ["diagnostic", ...hello.data.contributes.filter(p => p !== "diagnostic" && Object.hasOwn(manifest.contributes, p))];
        this.setState(ctx, e, "ready");
        return proc;
      } catch (err) {
        e.stopping = true; await proc.terminate(); e.stopping = false;
        this.recordCrash(ctx, e, err instanceof Error ? err.message : String(err));
        throw err instanceof CoreError ? err : new CoreError("plugin_refused", String(err));
      }
    })();
    try { return await e.starting; } finally { e.starting = undefined; }
  }


  /** Plugin → host notifications. Only allowlisted names, only from plugins serving the owning extension point. */
  private notified(ctx: Ctx, e: Entry, method: string, params: unknown): void {
    const def = NOTIFICATIONS[method];
    if (!def || !e.served.includes(def.point)) return;
    const parsed = def.params.safeParse(params);
    if (!parsed.success) return;
    // The assistant's streaming notification has no UI surface of its own: it goes straight to the
    // turn's stream (the frames `subscribeTurn` delivers), ahead of the UI-surface check below and
    // never into the event outbox. Only the plugin answering that turn may stream into it: a delta
    // for another plugin's turn, or after this plugin's reply call ended, is dropped.
    if (method === "assistant.delta") {
      const { turnId, kind, text } = parsed.data as { turnId: string; kind: "text" | "activity"; text: string };
      if (answersTurn(e.authorities.values(), turnId)) forwardAssistantDelta(turnId, kind, text);
      return;
    }
    const id = (parsed.data as { id?: string }).id ?? null;
    const ui = e.manifest ? uiOf(e.manifest) : null;
    if (!ui) return;
    if (id !== null) {
      const kinds = KINDS.filter(k => ui[k].some(x => x.id === id));
      if (!kinds.length) return;
      const hidden = readPluginSettings(ctx, e.id).hidden;
      if (kinds.every(k => hidden.includes(`${k}:${id}`))) return; // hidden surfaces drop invalidations
    }
    this.invalidate(ctx, e, id);
  }

  /** Drop cached documents and tell clients to re-render. Coalesced to one event per second with a trailing event, so the last change is never lost. */
  invalidate(ctx: Ctx, e: Entry, id: string | null): void {
    if (id === null) e.nativeUiRevision++;
    else e.nativeSurfaceRevisions.set(id, (e.nativeSurfaceRevisions.get(id) ?? 0) + 1);
    for (const k of [...e.cache.keys()]) if (id === null || k.startsWith(`${id}\u0000`)) e.cache.delete(k);
    e.invalidatePending = e.invalidatePending === undefined ? id : (e.invalidatePending === id ? id : null);
    const fire = () => {
      const target = e.invalidatePending; e.invalidatePending = undefined; e.invalidatedAt = Date.now();
      // UI invalidations are published only by the serve registry; passive processes
      // must not write them into the shared outbox.
      if (!this.publishesRuntimeState()) return;
      if (ctx.readOnly) return;
      this.published = this.published.then(() => publish(ctx, [{ type: "entity", data: { kind: "plugin", id: e.id, value: { id: e.id, state: e.state, error: e.error, ui: target === null || target === undefined ? {} : { id: target } } } }])).catch(() => {});
    };
    const wait = 1000 - (Date.now() - e.invalidatedAt);
    if (wait <= 0) { fire(); return; }
    if (e.invalidateTimer) return;
    e.invalidateTimer = setTimeout(() => { e.invalidateTimer = undefined; if (e.invalidatePending !== undefined) fire(); }, wait);
    e.invalidateTimer.unref?.();
  }

  /** Called after a settings save: re-render every surface of the plugin. */
  invalidatePlugin(ctx: Ctx, id: string): void { this.invalidate(ctx, this.findEntry(ctx, id), null); }

  private surfaceDef(e: Entry, surface: "activity" | "panelTab" | "status", id: string): { title: string; view?: string } {
    const ui = e.manifest ? uiOf(e.manifest) : null;
    const list = !ui ? [] : surface === "activity" ? ui.activity : surface === "panelTab" ? ui.panelTabs : ui.status;
    const found = list.find(s => s.id === id);
    if (!found) throw new CoreError("not_found", `plugin ${e.id} has no ${surface} surface ${id}`);
    return found;
  }

  /** Render one surface: validated, cached for its ttl, served stale when the plugin fails. Status items never start a plugin. */
  async renderSurface(ctx: Ctx, id: string, surface: "activity" | "panelTab" | "status", surfaceId: string, context: { route: string; taskId?: string; theme: string }): Promise<{ document: ViewDocument; renderedAt: number; ttlS: number; stale: boolean }> {
    const e = this.findEntry(ctx, id);
    const def = this.surfaceDef(e, surface, surfaceId);
    const key = `${surfaceId}\u0000${context.route}\u0000${context.taskId ?? ""}\u0000${context.theme}`;
    if (!ENABLED.has(e.state)) throw new CoreError("plugin_unavailable", `plugin ${id} is ${e.state}${e.error ? `: ${e.error}` : ""}`);
    const hit = e.cache.get(key);
    const now = Date.now();
    if (hit && now - hit.at < hit.ttlS * 1000) return { document: hit.document, renderedAt: hit.at, ttlS: hit.ttlS, stale: false };
    if (surface === "status" && e.state !== "ready") throw new CoreError("plugin_unavailable", `plugin ${id} is not running`);
    const recent = (e.renders.get(surfaceId) ?? []).filter(t => now - t < 1000);
    if (recent.length >= 2) throw new CoreError("conflict", `surface ${surfaceId} is rendering too often`, "Retry in a second.");
    e.renders.set(surfaceId, [...recent, now]);
    if (e.renders.size > 16) e.renders.delete(e.renders.keys().next().value as string);
    try {
      const raw = await this.call<{ document: unknown; ttlS?: number }>(ctx, id, "ui.render", { surface, id: surfaceId, view: (def as { view: string }).view, context });
      const doc = (surface === "status" ? parseStatusItemDocument : parseViewDocument)(raw.document);
      if (!doc.ok) {
        if (now - (e.lastInvalidLog.get(surfaceId) ?? 0) >= 60_000) { e.lastInvalidLog.set(surfaceId, now); appendPluginLog(ctx, id, "stderr", `invalid ui.render document for ${surfaceId}: ${doc.error}`); } throw new CoreError("invalid_input", "This plugin's view couldn't be shown"); }
      const ttlS = Math.min(Math.max(raw.ttlS ?? 60, surface === "status" ? 30 : 0), 3600);
      for (const [k, v] of e.cache) if (now - v.at >= v.ttlS * 1000 * 10) e.cache.delete(k);
      while (e.cache.size >= MAX_CACHE_ENTRIES) e.cache.delete(e.cache.keys().next().value as string);
      e.cache.set(key, { document: doc.document, at: now, ttlS });
      return { document: doc.document, renderedAt: now, ttlS, stale: false };
    } catch (err) {
      if (hit && ENABLED.has(e.state) && err instanceof CoreError && err.code !== "invalid_input" && now - hit.at < Math.max(hit.ttlS, 30) * 1000 * 10) return { document: hit.document, renderedAt: hit.at, ttlS: hit.ttlS, stale: true };
      throw err;
    }
  }

  async actionSurface(ctx: Ctx, id: string, surface: "activity" | "panelTab" | "status", surfaceId: string, action: string, context: { route: string; taskId?: string; theme: string }, requestId: string, values?: Record<string, unknown>): Promise<{ result: "done" | "refresh"; message?: string }> {
    const e = this.findEntry(ctx, id);
    this.surfaceDef(e, surface, surfaceId);
    const now = Date.now();
    e.actions = e.actions.filter(t => now - t < 60_000);
    if (e.actions.length >= 10) throw new CoreError("conflict", `plugin ${id} has had too many actions`, "Retry in a minute.");
    if (e.inflight.has(surfaceId)) throw new CoreError("conflict", `surface ${surfaceId} already has an action in flight`, "Retry shortly.");
    e.actions.push(now); e.inflight.add(surfaceId);
    try {
      const out = await this.call<{ result: "done" | "refresh"; message?: string }>(ctx, id, "ui.action", { surface, id: surfaceId, action, context, requestId, ...(values ? { values } : {}) });
      if (out.result === "refresh") this.nativeDropCache(ctx, id, surfaceId);
      return out;
    } finally { e.inflight.delete(surfaceId); }
  }

  private onExit(ctx: Ctx, e: Entry, proc: PluginProcess, info: { code: number | null; signal: string | null }): void {
    this.retiredProcesses.add(proc.exited);void proc.exited.then(()=>this.retiredProcesses.delete(proc.exited));
    if(e.process!==proc)return;
    this.retireObservations(e);
    if (e.process === proc) for (const authority of e.authorities.values()) void authority.revoke().catch(() => appendPluginLog(ctx, e.id, "cleanup", "owned capability cleanup failed"));
    if (e.process === proc) e.process = undefined;
    if (e.stopping || e.state === "starting") return; // handled by start() or stop()
    this.recordCrash(ctx, e, `exited${info.code !== null ? ` with code ${info.code}` : info.signal ? ` on ${info.signal}` : ""}`);
  }

  private recordCrash(ctx: Ctx, e: Entry, reason: string): void {
    const now = Date.now();
    e.crashes = [...e.crashes.filter(t => now - t < CRASH_WINDOW_S * 1000), now];
    if (e.crashes.length >= CRASH_LIMIT) { this.setState(ctx, e, "failing", `${reason}; ${CRASH_LIMIT} failures within a minute`); return; }
    e.nextStartAt = now + Math.min(1000 * 2 ** (e.crashes.length - 1), MAX_BACKOFF_MS);
    this.setState(ctx, e, "idle", reason);
  }

  private async stop(e: Entry): Promise<void> {
    if (this.canonicalClassifier(e)||e.observationFingerprint!==undefined) return this.generationTask(e, () => this.stopProcess(e));
    return this.stopProcess(e);
  }

  private async stopProcess(e: Entry): Promise<void> {
    this.retireObservations(e);
    if (this.canonicalClassifier(e)) e.retiringGeneration = true;
    const cleanup = await Promise.allSettled([...e.authorities.values()].map(authority => authority.revoke()));
    const proc = e.process; e.starting = undefined;
    if (proc) {
      e.stopping = true;
      try { await proc.terminate(); } finally { e.stopping = false; e.process = undefined; }
    }
    const failed = cleanup.find(result => result.status === "rejected");
    if (failed?.status === "rejected") {
      if (this.canonicalClassifier(e)) e.generationFailure = failed.reason;
      throw failed.reason;
    }
    e.retiringGeneration = false;
  }

  async call<T>(ctx: Ctx, id: string, method: string, params: unknown, options: PluginCallOptions = {}): Promise<T> {
    if (method === "hostRunner.check" && options[HOST_CHECK_ISSUER] !== true)
      throw new CoreError("capability_denied", "host check requires host-owned issuance");
    if (method === "hostRunner.fetch" && !options[HOST_FETCH_ISSUER])
      throw new CoreError("capability_denied", "host fetch requires host-owned issuance");
    if (method === "hostRunner.run" && ((params as { script?: string } | null)?.script === "SET_IDENTITY" ||
      (params as { script?: string } | null)?.script === "START" ||
      (params as { script?: string } | null)?.script === "CLEAN" ||
      (params as { script?: string } | null)?.script === "STOP" ||
      (params as { script?: string } | null)?.script === "PREPARE" ||
      ((params as { script?: string; args?: string[] } | null)?.script === "CHECK_REPO" &&
        (params as { args?: string[] }).args?.[1] === "clone")) &&
      !options[HOST_PROVIDER_MUTATION_ISSUER])
      throw new CoreError("capability_denied", "host mutation requires host-owned issuance");
    if (method === "hostRunner.run" && (params as { script?: string } | null)?.script === "PREFLIGHT" &&
      !options[HOST_ATTEMPT_PREFLIGHT_ISSUER] && !options[HOST_CALL_PREFLIGHT_ISSUER])
      throw new CoreError("capability_denied", "remote attempt preflight requires host-owned issuance");
    if (method === "hostRunner.run" && (params as { script?: string } | null)?.script === "REPORT" &&
      !options[HOST_REPORT_ISSUER])
      throw new CoreError("capability_denied", "remote report requires host-owned issuance");
    if (method === "hostRunner.run" && (params as { script?: string } | null)?.script === "PREPARE_RECOVER" &&
      !options[HOST_PREPARE_RECOVER_ISSUER])
      throw new CoreError("capability_denied", "remote prepare recovery requires host-owned issuance");
    if (method === "hostRunner.run" && (params as { script?: string } | null)?.script === "SESSION_FILES" &&
      !options[HOST_SESSION_FILES_ISSUER])
      throw new CoreError("capability_denied", "remote session files require host-owned issuance");
    if (method === "hostRunner.run" && (params as { script?: string } | null)?.script === "READ_FROM" &&
      !options[HOST_READ_FROM_ISSUER])
      throw new CoreError("capability_denied", "remote read requires host-owned issuance");
    if (method === "hostRunner.run" && (params as { script?: string } | null)?.script === "PROBE" &&
      !options[HOST_RUNTIME_PROBE_ISSUER] && !options[HOST_CALL_PROBE_ISSUER])
      throw new CoreError("capability_denied", "remote runtime probe requires host-owned issuance");
    if (method === "hostRunner.run" && (params as { script?: string } | null)?.script === "BINARY" &&
      !options[HOST_BINARY_CHECK_ISSUER])
      throw new CoreError("capability_denied", "remote binary check requires host-owned issuance");
    if (method === "hostRunner.upload" && !options[HOST_BINARY_UPLOAD_ISSUER])
      throw new CoreError("capability_denied", "binary upload requires host-owned issuance");
    if (options.resources?.commands.some(command => command.mode === "binary-upload") &&
      (!options[HOST_BINARY_UPLOAD_ISSUER] || method !== "hostRunner.upload"))
      throw new CoreError("capability_denied", "binary upload input requires host-owned issuance");
    if (options.resources?.commands.some(command => command.mode === "prepare-bundle") &&
      (!options[HOST_PROVIDER_MUTATION_ISSUER] || method !== "hostRunner.run" ||
        (params as { script?: string } | null)?.script !== "PREPARE"))
      throw new CoreError("capability_denied", "remote prepare input requires host-owned issuance");
    if (options.resources?.commands.some(command => command.mode === "prepare-recover") &&
      (!options[HOST_PREPARE_RECOVER_ISSUER] || method !== "hostRunner.run" ||
        (params as { script?: string } | null)?.script !== "PREPARE_RECOVER"))
      throw new CoreError("capability_denied", "remote prepare recovery requires host-owned issuance");
    if (options.resources?.commands.some(command => command.mode === "start-input") &&
      (!options[HOST_PROVIDER_MUTATION_ISSUER] || method !== "hostRunner.run" ||
        (params as { script?: string } | null)?.script !== "START"))
      throw new CoreError("capability_denied", "remote start input requires host-owned issuance");
    if (options.resources?.commands.some(command => command.mode === "session-duplex") &&
      (method !== "hostRunner.stream" || !options[HOST_SESSION_STREAM_ISSUER]))
      throw new CoreError("capability_denied", "remote session duplex requires host-owned issuance");
    if (method === "hostRunner.stream" && (params as { script?: string } | null)?.script === "SESSION_PIPE" &&
      !options[HOST_SESSION_STREAM_ISSUER])
      throw new CoreError("capability_denied", "remote session stream requires host-owned issuance");
    if (options.resources?.hosts?.some(resource => resource.script === "SET_IDENTITY") && !options[HOST_CALL_IDENTITY_ISSUER])
      throw new CoreError("capability_denied", "host identity resource requires host-owned issuance");
    if (options.resources?.hosts?.some(resource => resource.script === "QUESTION") && !options[HOST_CALL_QUESTION_ISSUER])
      throw new CoreError("capability_denied", "host question resource requires host-owned issuance");
    if (options.resources?.hosts?.some(resource => resource.script === "CODEX_USAGE") && !options[HOST_CALL_USAGE_ISSUER])
      throw new CoreError("capability_denied", "remote usage resource requires host-owned issuance");
    const startedAt = Date.now();
    let credentialBindings = options.credentialBindings?.map(({ ref, resolve }) => ({ ref, resolve }));
    const e = this.findEntry(ctx, id);
    const plannerFingerprint=e.plannerFingerprint;
    const observationFingerprint=e.observationFingerprint;
    const classifier = this.canonicalClassifier(e) ? structuredClone(options.classifierConfig ?? this.classifierConfig(ctx)) : undefined;
    const generation = classifier ? this.classifierGeneration(classifier) : undefined;
    if (generation) this.updateGeneration(ctx, e, generation);
    if (!ENABLED.has(e.state)) throw new CoreError("plugin_unavailable", `plugin ${id} is ${e.state}${e.error ? `: ${e.error}` : ""}`);
    const def = EXTENSION_METHODS[method];
    if (!def) throw new CoreError("unknown_op", `unknown plugin method ${method}`);
    const requested = options.deadlineMs ?? def.deadlineMs;
    const ownerBoundStream = method === "hostRunner.stream" && options[HOST_SESSION_STREAM_ISSUER] === true &&
      requested === 0 && !!options.signal && !!options.expectedProcess && !!options.onStreamProgress &&
      !!options.resources?.commands.some(command => command.mode === "session-duplex") &&
      typeof (params as { streamId?: unknown } | null)?.streamId === "string";
    if (options.onStreamReady && !ownerBoundStream)
      throw new CoreError("capability_denied", "stream readiness requires host-owned issuance");
    if (!Number.isFinite(requested) || requested < 0) throw new CoreError("invalid_input", "plugin deadline must be non-negative");
    const boundedObservation=["diagnostic.ping","policy.before"].includes(method)&&e.manifest!.capabilities.some(c=>c.name==="tasks.read"||c.name==="events.subscribe");
    const hostRunner = method.startsWith("hostRunner.");
    const executorAvailable = method === "executor.available";
    const executorAttempt = method === "executor.run" || method === "executor.stop" || method === "executor.sessionState";
    const executorBounded = method === "executor.stop" || method === "executor.sessionState";
    if((hostRunner || executorAvailable || executorBounded) && requested === 0 && !ownerBoundStream) throw new CoreError("invalid_input", "staged plugin calls require a finite deadline");
    const capped = method === "usage.read" || boundedObservation || hostRunner || executorAvailable || executorBounded || method.startsWith("ui.") || method.startsWith("assistant.") || Object.hasOwn(TOOL_METHODS, method);
    const duration = ownerBoundStream ? 0 : capped ? requested === 0 ? def.deadlineMs : Math.min(requested, def.deadlineMs) : requested;
    if ((options.resources || credentialBindings !== undefined || (classifier && method === "classifier.ask")) && duration === 0 && !ownerBoundStream) throw new CoreError("invalid_input", "scoped capabilities require a finite deadline");
    const deadlineAt = duration === 0 ? Infinity : startedAt + duration;
    // An Orca attempt reports through its capability calls and has no progress owner: progress it sends fails the
    // attempt with the owner off, and the native owner drops it (child notifications are not relayed).
    if (method === "executor.run" && !options.onProgress && !options.resources?.orcaAttempt) throw new CoreError("invalid_input", "executor run requires a progress owner");
    const parsed = method === "usage.read" || hostRunner || executorAvailable || executorAttempt || method === "assistant.reply" || (classifier && method === "classifier.ask") ? def.params.safeParse(params) : null;
    if (parsed && !parsed.success) throw new CoreError("invalid_input", hostRunner ? "invalid host runner params" : executorAvailable || executorAttempt ? "invalid executor params" : method === "usage.read" ? "invalid usage reader params" : method === "assistant.reply" ? "invalid assistant reply params" : "invalid classifier params");
    let input = parsed?.success ? parsed.data : params;
    // The tool context is bound to this exact call, so `capability.assistant.tool` can never name another turn.
    const assistantTurn: AssistantToolTurn | undefined = method === "assistant.reply" ? options.assistantTurn : undefined;
    if (assistantTurn && (input as { turnId?: unknown }).turnId !== assistantTurn.turnId)
      throw new CoreError("invalid_input", "assistant reply params do not name their turn");
    let resources = options.resources;
    if (classifier && method === "classifier.ask") {
      const value = input as Record<string, unknown>;
      const selected = classifierSnapshot(classifier, value.adapter as AdapterId);
      input = { ...value, config: selected.config };
      const base = { ...(resources ?? { reads: [], commands: [], stores: [] }) };
      delete base.secretAliases;
      resources = { ...base, http: { hosts: [...selected.hosts], origins: [...selected.origins] } };
      // The canonical classifier may resolve only the key reference of its selected configuration.
      credentialBindings = classifierCredentialBindings(ctx, selected);
    }
    if (ctx.env.PACER_HOST_SOCKET) {
      // Only an endpoint launch crosses with its empty list: a credential reference would need its secret to cross
      // the socket, and keyless discovery and classifier calls lack the flag-off HTTP scope and generation checks here.
      if (credentialBindings !== undefined && (credentialBindings.length || method !== "endpoint.launchEnv")) throw new CoreError("plugin_unavailable", `${method} needs credential bindings, which the native process owner bridge does not carry`);
      return this.callNativeOwner<T>(ctx, e, method, input, { ...options, resources }, ctx.env.PACER_HOST_SOCKET, deadlineAt, plannerFingerprint, credentialBindings !== undefined);
    }
    return (ownerBoundStream ? this.streamAdmission : this.admission).run(deadlineAt, async signal => {
      const run = async () => {
        if(e.plannerRetirement)await e.plannerRetirement;
        if(e.plannerGenerationFailure)throw e.plannerGenerationFailure;
        if(plannerFingerprint!==e.plannerFingerprint)throw new CoreError("plugin_unavailable","planner configuration generation changed before admission");
        if (signal.aborted || Date.now() >= deadlineAt) throw new CoreError("plugin_timeout", "plugin call expired before execution");
        const proc = options.expectedProcess ? (() => {
          if (e.process !== options.expectedProcess || !options.expectedProcess.alive)
            throw new CoreError("capability_denied", "bound host provider process retired");
          return options.expectedProcess;
        })() : generation ? await this.startGeneration(ctx, e, generation, deadlineAt, signal) : observationFingerprint!==undefined?await this.generationTask(e,async()=>{
          if(e.observationFingerprint!==observationFingerprint)throw new CoreError("plugin_unavailable","observation generation changed before admission");
          if(e.process&&e.processObservationFingerprint!==observationFingerprint)await this.stopProcess(e);
          return this.start(ctx,e,deadlineAt,signal);
        }):await this.start(ctx, e, deadlineAt, signal);
        if(observationFingerprint!==e.observationFingerprint)throw new CoreError("plugin_unavailable","observation generation changed before request");
        if (generation && (e.retiringGeneration || e.generation?.fingerprint !== generation.fingerprint || e.process !== proc)) throw new CoreError("plugin_unavailable", "classifier configuration generation changed before request");
        const manifest = generation?.manifest ?? e.manifest!;
        const point = methodPoint(method);
        if (!e.served.includes(point)) throw new CoreError("plugin_unavailable", `plugin ${id} does not serve ${point}`);
        if (signal.aborted || Date.now() >= deadlineAt) throw new CoreError("plugin_timeout", "plugin call expired before request");
        if (options.expectedProcess && (e.process !== proc || !proc.alive))
          throw new CoreError("capability_denied", "bound host provider process retired before request");
        if(options.plannerResources&&(method==="planner.install"||method==="planner.uninstall")&&!proc.supports("plannerInstallTransactions"))throw new CoreError("capability_denied","planner effects require negotiated transactions");
        const observationAdmission=["diagnostic.ping","policy.before"].includes(method)&&manifest.capabilities.some(c=>c.name==="tasks.read"||c.name==="events.subscribe");
        const needsAuthority = observationAdmission || method === "usage.read" || method === "assistant.reply" || options.plannerResources !== undefined || resources !== undefined || credentialBindings !== undefined || manifest.capabilities.some(capability => capability.name === "hosts");
        const grants = e.bundled ? manifest.capabilities.map(capability => capability.name) : pluginsConfig(ctx).installed[id]?.capabilities ?? [];
        const authority = needsAuthority ? createCallAuthority(ctx, resources ?? { reads: [], commands: [], stores: [] },
          { deadlineMs: deadlineAt, signal, grants, accountHome: options.accountHome, ownerBoundStream,
            ...(method === "executor.run" && options.spawnAdmission ? { spawnAdmission: options.spawnAdmission } : {}) }) : undefined;
        if (authority) {
          e.authorities.set(authority.token, authority);
          if (observationAdmission) this.observationAdmissions.add(authority);
          if (manifest.capabilities.some(capability => capability.name === "hosts"))
            this.hostCallGenerations.set(authority, this.hostGeneration(ctx, e));
          const hostFetch = options[HOST_CALL_FETCH_ISSUER];
          if (hostFetch) this.hostCallerFetch.set(authority, hostFetch);
          const hostIdentity = options[HOST_CALL_IDENTITY_ISSUER];
          if (hostIdentity) this.hostCallerIdentity.set(authority, hostIdentity);
          const hostQuestion = options[HOST_CALL_QUESTION_ISSUER];
          if (hostQuestion) this.hostCallerQuestion.set(authority, hostQuestion);
          const hostUsage = options[HOST_CALL_USAGE_ISSUER];
          if (hostUsage) this.hostCallerUsage.set(authority, hostUsage);
        }
        let closeAssistantTurn: (() => void) | undefined;
        try {
          if (authority) {
            options.plannerResources?.bind(authority,method);
            if (credentialBindings !== undefined) prepareCredentialBindings(authority, credentialBindings);
            await prepareFilesystemAuthority(authority);
            if (authority.resources.writes?.length) await prepareWriteAuthority(authority);
            prepareTreeAuthority(authority);
            await prepareStateAuthority(authority);
            prepareSpawnAuthority(authority);
            prepareBundleStageAuthority(authority);
            prepareHttpAuthority(authority, {
              declaredScopes: endpointHttpScopes(this.canonicalEndpoint(e), method, manifest.capabilities.find(capability => capability.name === "net.http")?.scopes ?? [], authority.resources),
              explicitWildcardGrant: !e.bundled && grants.includes("net.http"),
            });
            // The reply call's tool context: `capability.assistant.tool` is answered only while this lives.
            if (assistantTurn) closeAssistantTurn = openAssistantTurn(authority, assistantTurn);
            authority.assertActive();
          }
          if(method==="policy.before"&&!proc.supports(POLICY_REDACTION_METADATA_FEATURE)) {
            const policy=input as PolicyBeforeParams;
            if(policy.decision==="delegate") {
              const {goalLength: _length,goalHash: _hash,repoKey: _repoKey,...oldInput}=policy.input;
              input={...policy,input:oldInput};
            } else if(policy.decision==="review") {
              const {noteLength: _length,noteHash: _hash,...oldInput}=policy.input;
              input={...policy,input:oldInput};
            }
          }
          const request = proc.request<T>(method, input, deadlineAt === Infinity ? 0 : Math.max(1, deadlineAt - Date.now()),
            { ...(options.plannerResources && (method==="planner.install"||method==="planner.uninstall"||method==="planner.plan") ? {prepareInput:(fits:(value:unknown)=>boolean)=>options.plannerResources!.prepareInput(input,fits)} : {}), signal: authority?.signal ?? signal, authority, metadata: authority ? { capabilityCall: authority.token } : undefined, onProgress: options.onProgress,
              stream: ownerBoundStream ? { streamId: (input as { streamId: string }).streamId, consume: options.onStreamProgress! } : undefined });
          if (ownerBoundStream) {
            if (!proc.hasPendingStream((input as { streamId: string }).streamId)) {
              void request.catch(() => {});
              throw new CoreError("plugin_unavailable", "session stream did not register with its provider");
            }
            options.onStreamReady?.();
          }
          const result = await request;
          if (method === "hostRunner.fetch") {
            const admission = options[HOST_FETCH_ISSUER]!;
            const staged = stagedFetchResult.safeParse(result);
            if (!staged.success || staged.data.bytes > (input as { maxBytes: number }).maxBytes)
              throw new CoreError("plugin_refused", "host provider returned an invalid staged bundle handle");
            if (!authority) throw new CoreError("capability_denied", "host fetch has no owning authority");
            authority.assertActive();
            validatePersistedFetch(ctx, admission.grant);
            if (e.process !== admission.process || !admission.process.alive ||
              this.hostGeneration(ctx, e) !== admission.generation)
              throw new CoreError("capability_denied", "host fetch provider generation retired");
            await admission.claim(authority, staged.data);
            authority.assertActive();
            validatePersistedFetch(ctx, admission.grant);
            if (e.process !== admission.process || !admission.process.alive ||
              this.hostGeneration(ctx, e) !== admission.generation)
              throw new CoreError("capability_denied", "host fetch provider generation retired during claim");
            return undefined as T;
          }
          if (hostRunner) return this.checkHostRunnerResult<T>(method, input, result, ownerBoundStream);
          if (method === "usage.read" || executorAvailable || executorAttempt) {
            const output = def.result.safeParse(result);
            if (!output.success) throw new CoreError("plugin_refused", executorAvailable ? "executor returned an invalid availability result" : "usage reader returned an invalid reading");
            return output.data as T;
          }
          if (method.startsWith("ui.")) {
            const checked = def.result.safeParse(result);
            if (!checked.success) { appendPluginLog(ctx, id, "stderr", `invalid ${method} result: ${checked.error.issues[0]?.path.join(".") || "result"}`); throw new CoreError("invalid_input", `plugin ${id} returned an invalid ${method} result`); }
            return checked.data as T;
          }
          if (Object.hasOwn(TOOL_METHODS, method)) return checkedToolResult<T>(ctx, id, method, result);
          return result;
        } finally {
          closeAssistantTurn?.();
          if (authority) { try { await authority.revoke(); } finally { e.authorities.delete(authority.token); } }
        }
      };
      if (e.manifest?.reentrant) return run();
      return e.queue.run(signal, run);
    }, options.signal);
  }

  /**
   * Flag-on serve: the Rust ProcessOwner starts, hellos and authorizes the child.
   * Core seals the same spawn spec and call authority it serves over
   * `/_internal/plugins` and never spawns a second owner for the plugin id.
   */
  private callNativeOwner<T>(ctx: Ctx, e: Entry, method: string, input: unknown, options: PluginCallOptions, socket: string, deadlineAt: number, plannerFingerprint?: string, credentialBound = false): Promise<T> {
    const lease = options.plannerResources;
    const assistantTurn = method === "assistant.reply" ? options.assistantTurn : undefined;
    const pinned = method.startsWith("hostRunner.") && options.expectPid !== undefined && e.id === "pacer-ssh";
    const hostOnly = options.onProgress ?? options.onStreamProgress ?? options.onStreamReady
      ?? options.expectedProcess ?? options.spawnAdmission
      ?? Object.getOwnPropertySymbols(options).find(key => !(pinned && HOST_PROVIDER_ISSUERS.has(key))
        && (options as Record<symbol, unknown>)[key] !== undefined);
    const effects = lease !== undefined && NATIVE_PLANNER_EFFECTS.includes(method);
    if (hostOnly !== undefined || (lease && !effects && !NATIVE_READ_ONLY_PLANNER.includes(method)))
      throw new CoreError("plugin_unavailable", `${method} needs host-side call options the native process owner bridge does not carry`);
    const issued = options.resources;
    if (issued?.hosts?.length)
      throw new CoreError("plugin_unavailable", `${method} needs hosts resources, which the native process owner bridge does not serve`);
    if (pinned && issued?.commands.some(command => command.mode !== undefined))
      throw new CoreError("plugin_unavailable", `${method} needs a staged command input, which the native process owner bridge does not carry`);
    const { orcaAttempt, orcaLive, detachedStop, detachedInspect, remoteStop } = issued ?? {};
    const writes = issued?.writes?.length ? issued.writes : undefined;
    const trees = issued?.trees?.length ? issued.trees : undefined;
    const canvas = issued?.canvas;
    const point = methodPoint(method);
    // Mirrors the flag-off admission checks (line ~2349): a grant revocation or planner config
    // change during this call must fail it before Core (in withPlannerInstall) commits writes.
    const checkPlannerGeneration = async (): Promise<void> => {
      if (e.plannerRetirement) await e.plannerRetirement;
      if (e.plannerGenerationFailure) throw e.plannerGenerationFailure;
      if (plannerFingerprint !== e.plannerFingerprint) throw new CoreError("plugin_unavailable", "planner configuration generation changed before admission");
    };
    return this.admission.run(deadlineAt, async signal => {
      const run = async () => {
        if (signal.aborted || Date.now() >= deadlineAt) throw new CoreError("plugin_timeout", "plugin call expired before execution");
        if (e.state === "ready" && !e.served.includes(point)) throw new CoreError("plugin_unavailable", `plugin ${e.id} does not serve ${point}`);
        await checkPlannerGeneration();
        const remaining = deadlineAt === Infinity ? undefined : Math.max(1, deadlineAt - Date.now());
        const spawn = this.nativeSpawnSpec(ctx, e.id);
        // Writes and the detached stop, inspection and remote stop grants are answered by Core (`coreMethods`),
        // so the owner is never issued them (`sealProvided` carries neither).
        const resources = issued && pinnedExecutables(ctx, writes ? { ...issued, writes: [] } : issued);
        const authority = this.nativeIssueCallAuthority(ctx, e.id, { method, resources, accountHome: options.accountHome,
          plannerResources: lease !== undefined, credentialBindings: credentialBound,
          ttlMs: remaining === undefined ? undefined : Math.min(remaining, 600_000) });
        // An attempt's Orca effects (the worker wait above all) run as long as the call itself.
        if (orcaAttempt && remaining !== undefined) authority.ttlMs = remaining;
        // Commands without an issued environment get the flag-off minimal environment of Core.
        const processEnv: Record<string, string> = Object.assign({}, ...authority.resources.commands
          .filter(command => !command.cwd && !command.env && !command.secretEnv)
          .map(command => minimalEnvironment(ctx.env, basename(command.argv[0]!))));
        // Usage state, planner borrows and Codex log reads stay with Core: the owner forwards coreMethods to this authority.
        // A planner transaction also keeps its pinned commands, prior record and compensation here.
        const manifest = e.manifest!;
        const logReads = issued?.reads.some(read => read.kind === "codex-logs") ?? false;
        // A usage read or planner effect can produce a result over 768 KiB, so the child
        // negotiates chunkedResults and sends `$/resultChunk`; Core stages those with the
        // same bounds and ordering as flag-off. Sealing it also gives the call a `local`.
        const chunked = method === "usage.read" || effects;
        const scopedCoreMethods = [...(issued?.stores.length ? NATIVE_USAGE_STATE_METHODS : []), ...(lease || logReads ? NATIVE_CORE_READ_METHODS : []),
          ...(effects ? NATIVE_PLANNER_COMMAND_METHODS : []), ...(chunked ? [RESULT_CHUNK_METHOD] : []),
          ...(writes ? NATIVE_WRITE_METHODS : []), ...(trees ? NATIVE_TREE_METHODS : []), ...(canvas ? NATIVE_CANVAS_METHODS : []), ...(orcaAttempt || orcaLive ? NATIVE_ORCA_METHODS : []),
          ...(detachedStop ? [NATIVE_DETACHED_STOP_METHOD] : []), ...(detachedInspect ? [NATIVE_DETACHED_INSPECT_METHOD] : []),
          ...(remoteStop ? [NATIVE_REMOTE_STOP_METHOD] : [])];
        // The assistant's endpoint key and machine signatures need no owning call (`answerCapability`), so Core answers
        // them without `local`, as flag-off does: the Keychain and the machine key never reach the owner. Core also
        // answers an undeclared signature request, so its identity audit records the refusal as flag-off does.
        const declares = (name: string) => manifest.capabilities.some(capability => capability.name === name);
        const coreMethods = [...scopedCoreMethods, ...(declares("secrets.resolve") ? ["capability.secrets.resolve"] : []),
          ...(assistantTurn && declares("assistant.tool") ? ["capability.assistant.tool"] : []),
          "capability.identity.sign"];
        const local = scopedCoreMethods.length || assistantTurn ? createCallAuthority(ctx, { reads: logReads ? issued!.reads : [], commands: [], stores: issued?.stores ?? [],
          ...(writes ? { writes } : {}), ...(trees ? { trees } : {}), ...(canvas ? { canvas } : {}), ...(orcaAttempt ? { orcaAttempt } : {}), ...(orcaLive ? { orcaLive } : {}),
          ...(detachedStop ? { detachedStop } : {}), ...(detachedInspect ? { detachedInspect } : {}),
          ...(remoteStop ? { remoteStop } : {}) }, {
          deadlineMs: deadlineAt, signal, accountHome: options.accountHome,
          grants: e.bundled ? manifest.capabilities.map(capability => capability.name) : pluginsConfig(ctx).installed[e.id]?.capabilities ?? [],
        }) : undefined;
        // Register `local` so a grant revocation or planner config change (refresh()'s
        // e.authorities revoke loop) reaches this in-flight call, same as flag-off's `authority`.
        if (local) e.authorities.set(local.token, local);
        // The reply call's tool context: `capability.assistant.tool` is answered only while this lives.
        const closeAssistantTurn = local && assistantTurn ? openAssistantTurn(local, assistantTurn) : undefined;
        // Tie the bridge exchange to `local`'s abort so revoking it closes the socket and the
        // owner compensates, instead of only taking effect after the call has already settled.
        const bridgeSignal = local ? AbortSignal.any([signal, local.signal]) : signal;
        // The owner refuses the call unless the child negotiated every requireFeatures entry, so the envelope may claim them.
        const fits = (message: unknown) => Buffer.byteLength(`${JSON.stringify(message)}\n`, "utf8") <= MAX_LINE_BYTES;
        // Plain writes only: Core does not know whether the child negotiated `fileWriteChunks`.
        let transport: CapabilityTransport | undefined = writes && Object.freeze({
          features: [],
          requestFits: (params: unknown) => fits({ jsonrpc: "2.0", id: Number.MAX_SAFE_INTEGER, method: "capability.fs.write", params }),
          resultFits: (result: unknown) => fits({ jsonrpc: "2.0", id: Number.MAX_SAFE_INTEGER, result }),
        });
        // Core stages a chunked result for this call with the flag-off bounds and
        // ordering (`ResultStaging`): contiguous offsets, a bounded chunk, a 16 MiB cap.
        let staging: ResultStaging | undefined;
        let transferStarted = false;
        // Of flag-off `answerHosts`, only the direct executor's issued remote stop is answered for an owner call.
        const hostBroker = remoteStop ? async (name: string, params: unknown, authority: CallAuthority) => {
          authority.assertGranted("hosts");
          if (e.id !== "pacer-exec-direct" || name !== NATIVE_REMOTE_STOP_METHOD)
            throw new CoreError("capability_denied", "direct executor has no general SSH broker authority");
          return answerOwnedRemoteStop(authority, params as { taskId: string; attempt: number; graceMs: number });
        } : undefined;
        const onRequest = coreMethods.length ? ((name: string, params: unknown, request: number) => {
          if (name === RESULT_CHUNK_METHOD) {
            if (params && typeof params === "object" && "request" in params && params.request !== request)
              return Promise.reject(new CoreError("capability_denied", "result chunk does not belong to an active negotiated request"));
            transferStarted = true;
            // Mirror flag-off: a call chunks only when Core sealed the transport
            // (`coreMethods`), otherwise the child must keep its result within the
            // plain single-frame limit (read-only planner calls, diagnostics, …).
            if (!coreMethods.includes(RESULT_CHUNK_METHOD))
              return Promise.reject(new CoreError("capability_denied", "result chunk does not belong to an active negotiated request"));
            if (!staging) staging = new ResultStaging(local!);
            const parsed = resultChunkParams.safeParse(params);
            if (!parsed.success) return Promise.reject(new CoreError("invalid_input", "malformed result chunk"));
            return staging.stage(parsed.data.offset, parsed.data.base64);
          }
          return coreMethods.includes(name)
            ? answerCapability(ctx, { id: e.id, manifest }, name, params, local, undefined, transport, hostBroker)
            : Promise.reject(new CoreError("capability_denied", `${name} is not served by Core for this call`));
        }) : undefined;
        // Written as soon as the owner answers, whether or not the call then fails, as flag-off writes each line on arrival.
        const writeLogs = (logs: NativeOwnerReply["logs"]) => {
          for (const line of logs) {
            if (typeof line === "string") appendPluginLog(ctx, e.id, "stderr", line);
            else appendPluginLog(ctx, e.id, line.level, line.message);
          }
        };
        const call: NativeOwnerCall = {
          id: e.id, method, params: input, ...(remaining === undefined ? {} : { deadlineMs: remaining }), spawn, authority,
          scopeRoots: { home: ctx.home, pacerHome: ctx.pacerHome, accountHome: options.accountHome ?? null },
          ...(Object.keys(processEnv).length ? { processEnv } : {}),
          ...(coreMethods.length ? { coreMethods } : {}),
          ...(options.expectPid !== undefined ? { expectPid: options.expectPid } : {}),
        };
        let reply: Awaited<ReturnType<typeof callNativeOwner>>;
        let value: unknown;
        // A child that answered its hello tells Core `{protocol, served}` even when the
        // call later fails (a deadline, a refused method, the owner stopping for a stop
        // or restart), so Core restores readiness instead of staying `idle` on a child
        // that is actually ready.
        // Only an enabled plugin becomes ready, as flag-off's start() runs only for one and
        // `nativeCrash` guards with the same set: a disabled, refused or needs_grant entry
        // stays as it is. An empty protocol never marks ready, as flag-off refuses it
        // (protocol major `Number("")` is not PLUGIN_PROTOCOL_MAJOR).
        const markReadyFrom = (hello: NativeOwnerReply["hello"] | undefined) => {
          if (hello?.protocol && ENABLED.has(e.state) && e.state !== "ready") {
            this.nativeMarkReady(ctx, e.id, hello.protocol,
              hello.served.filter(served => served === "diagnostic" || Object.hasOwn(manifest.contributes, served)));
          }
        };
        try {
          if (lease) {
            lease.bind(local!, method);
            if (plannerBorrow(local!) !== lease) throw new CoreError("plugin_unavailable", `${method} needs a planner borrow the native process owner bridge does not carry`);
            if (effects || method === "planner.plan") {
              call.params = lease.prepareInput(input, value => nativeOwnerCallFits({ ...call, params: value,
                coreMethods: [...coreMethods, NATIVE_PLANNER_PRIOR_METHOD], requireFeatures: [PLANNER_INSTALL_FEATURE] }));
              if (effects || Object.hasOwn(call.params as object, "priorRange")) {
                coreMethods.push(NATIVE_PLANNER_PRIOR_METHOD);
                call.requireFeatures = [PLANNER_INSTALL_FEATURE];
                transport = Object.freeze({
                  features: [PLANNER_INSTALL_FEATURE],
                  requestFits: (params: unknown) => fits({ jsonrpc: "2.0", id: Number.MAX_SAFE_INTEGER, method: NATIVE_PLANNER_PRIOR_METHOD, params }),
                  resultFits: (result: unknown) => fits({ jsonrpc: "2.0", id: Number.MAX_SAFE_INTEGER, result }),
                });
              }
            }
          }
          if (logReads) await prepareFilesystemAuthority(local!);
          if (writes) await prepareWriteAuthority(local!);
          if (trees) prepareTreeAuthority(local!);
          if (issued?.stores.length) await prepareStateAuthority(local!);
          try {
            reply = await callNativeOwner(socket, call, bridgeSignal, onRequest, local?.signal, writeLogs);
          } catch (error) {
            if (error instanceof CoreError) {
              // A failed call's reply still carried the `hello` when the child answered it.
              const hello = nativeOwnerHello.safeParse(error.data?.hello);
              if (hello.success) markReadyFrom(hello.data);
              // The hello rides the wire only to restore readiness; flag-off errors
              // never carry it, so it must not reach the caller. An error whose data
              // held nothing else loses `data` entirely, as flag-off has none.
              if (error.data && Object.hasOwn(error.data, "hello")) {
                delete error.data.hello;
                if (!Object.keys(error.data).length)
                  (error as unknown as { data?: Record<string, unknown> }).data = undefined;
              }
            }
            throw error;
          }
          writeLogs(reply.logs);
          if (reply.pid) e.nativePid = reply.pid;
          value = reply.value;
          // A child that sent its result in `$/resultChunk` pieces ends with a
          // `_chunkedResult` completion: assemble the staged bytes now, while the
          // call's Core authority is still active (ResultStaging needs it through
          // `finish`, so this must run before the `finally` revokes `local`).
          // Mirror flag-off: once a transfer has started a plain result (or a
          // bare completion) is refused.
          const chunkCompletion = value !== null && typeof value === "object" && !Array.isArray(value)
            && Object.hasOwn(value as object, "_chunkedResult");
          if (chunkCompletion) {
            const parsed = chunkedResult.safeParse(value);
            if (!parsed.success || !staging) throw new CoreError("plugin_refused", "incomplete or unnegotiated chunked result");
            value = await staging.finish(parsed.data._chunkedResult.bytes);
          } else if (transferStarted) {
            throw new CoreError("plugin_refused", "incomplete or unnegotiated chunked result");
          }
        } finally {
          closeAssistantTurn?.();
          if (local) { try { await local.revoke(); } finally { e.authorities.delete(local.token); } }
        }
        // Re-check after the reply: a revocation racing the final reply line must still fail
        // the call before the planner install/uninstall transaction commits any write.
        if (effects) await checkPlannerGeneration();
        markReadyFrom(reply.hello);
        const def = EXTENSION_METHODS[method]!;
        if (method === "usage.read" || method.startsWith("executor.")) {
          const output = def.result.safeParse(value);
          // Same refusal text as the flag-off path, an executor attempt's included.
          if (!output.success) throw new CoreError("plugin_refused", method === "executor.available" ? "executor returned an invalid availability result" : "usage reader returned an invalid reading");
          return output.data as T;
        }
        if (method.startsWith("hostRunner.")) return this.checkHostRunnerResult<T>(method, input, value, false);
        if (method.startsWith("ui.")) {
          const checked = def.result.safeParse(value);
          if (!checked.success) { appendPluginLog(ctx, e.id, "stderr", `invalid ${method} result: ${checked.error.issues[0]?.path.join(".") || "result"}`); throw new CoreError("invalid_input", `plugin ${e.id} returned an invalid ${method} result`); }
          return checked.data as T;
        }
        if (Object.hasOwn(TOOL_METHODS, method)) return checkedToolResult<T>(ctx, e.id, method, value);
        if (method === "workflow.definitions") {
          const checked = def.result.safeParse(value);
          if (!checked.success) {
            appendPluginLog(ctx, e.id, "workflow", `invalid workflow.definitions result: ${checked.error.issues[0]?.path.join(".") || "result"}`);
            throw new CoreError("plugin_refused", `plugin ${e.id} returned an invalid workflow.definitions result`);
          }
          if (!workflowDefinitionsReplyFits(checked.data)) {
            appendPluginLog(ctx, e.id, "workflow", "workflow.definitions reply exceeds 960 KiB");
            throw new CoreError("plugin_refused", `plugin ${e.id} returned a workflow.definitions reply over 960 KiB`);
          }
          return checked.data as T;
        }
        return value as T;
      };
      if (e.manifest?.reentrant) return run();
      return e.queue.run(signal, run);
    }, options.signal);
  }

  /**
   * Skills are text in the person's own harness folders; a failed refresh must not undo enabling, disabling or removing.
   * Returns what the person should be told: a harness that failed, and files kept or left as they are. `taking` is
   * true when the plugin was just enabled: that is when its skill text is taken.
   */
  private async syncSkills(ctx: Ctx, id: string, taking = false): Promise<string[]> {
    try {
      const { syncPluginSkills } = await import("../install/plugin-skills");
      return (await syncPluginSkills(ctx, id, { taking })).notes;
    } catch (error) {
      const line = `skills were not updated: ${error instanceof Error ? error.message : String(error)}`;
      appendPluginLog(ctx, id, "skills", line);
      return [line];
    }
  }

  async enable(ctx: Ctx, id: string, grant: boolean): Promise<{ id: string; state: PluginState; needs?: string[]; surfaces?: SurfaceKind[]; workflows?: string[]; mcpTools?: string[]; commands?: string[]; agentSkills?: string[]; canvasChecks?: string[]; skillNotes?: string[] }> {
    this.refresh(ctx);
    const e = this.findEntry(ctx, id);
    if (e.state === "refused") throw new CoreError("plugin_refused", `plugin ${id} cannot be enabled: ${e.error}`);
    const m = e.manifest!;
    const needs = m.capabilities.map(c => c.name);
    const current = pluginsConfig(ctx).installed[id];
    const surfaces = surfaceKinds(m);
    const names = consentNames(m);
    const covered = (e.bundled && !this.offByDefault(id)) || grantCovers(m, current);
    if (!covered && !grant) {
      return {
        id, state: "needs_grant", needs,
        ...(surfaces.length ? { surfaces } : {}),
        ...namedLists(names),
      };
    }
    const policy = Object.hasOwn(m.contributes, "policy");
    const renamed = GRANT_NAME_LISTS.some(field => [...(current?.[field] ?? [])].sort().join("\0") !== names[field].join("\0"));
    // Adding a name fails grantCovers (asks again). Removing a name keeps coverage
    // and re-records the shorter list without prompting (D12).
    if ((!e.bundled || this.offByDefault(id)) && (!covered || current?.version !== m.version || current?.policy !== policy || renamed)) {
      // A first grant is for a plugin the person has allowed nothing yet, whatever one of the same id left behind.
      if (!current) await setPlannerTools(ctx, id, false);
      await setPluginGrant(ctx, id, {
        version: m.version, capabilities: needs, surfaces, policy,
        ...namedLists(names),
      });
    }
    await setPluginDisabled(ctx, id, false);
    e.crashes = []; e.nextStartAt = 0;
    if (e.state === "failing") e.state = "idle";
    this.refresh(ctx);
    if (Object.hasOwn(m.contributes, "workflow")) this.syncWorkflows(ctx, id);
    const skillNotes = await this.syncSkills(ctx, id, true);
    // Last, so a service that sees the marker sees an enable that is done. With the native host the owner takes no marker
    // (`refresh` ignores it), so a marker that cannot be written is nothing to report.
    try { writeResetMarker(ctx, id); } catch (error) { if (!ctx.env.PACER_HOST_SOCKET) throw error; }
    return { id, state: e.state, ...(skillNotes.length ? { skillNotes } : {}) };
  }

  async disable(ctx: Ctx, id: string): Promise<{ id: string; state: PluginState; skillNotes?: string[] }> {
    const e = this.findEntry(ctx, id);
    if (e.state === "refused") throw new CoreError("plugin_refused", `plugin ${id} is refused: ${e.error}`);
    await setPluginDisabled(ctx, id, true);
    const { disablePluginWorkflows } = await import("../workflow/plugin-sync");
    disablePluginWorkflows(ctx, id);
    await this.stop(e);
    this.refresh(ctx);
    const skillNotes = await this.syncSkills(ctx, id);
    return { id, state: e.state, ...(skillNotes.length ? { skillNotes } : {}) };
  }

  async remove(ctx: Ctx, id: string): Promise<{ id: string; removed: true; skillNotes?: string[] }> {
    const e = this.findEntry(ctx, id);
    if (e.bundled) throw new CoreError("not_allowed", `plugin ${id} is bundled with pacer and cannot be removed`, "Use plugin.disable instead.");
    await this.stop(e);
    await setPlannerTools(ctx, id, false);
    const { disablePluginWorkflows } = await import("../workflow/plugin-sync");
    disablePluginWorkflows(ctx, id);
    rmSync(e.dir!, { recursive: true, force: true });
    await setPluginGrant(ctx, id, null);
    await setPluginDisabled(ctx, id, false);
    await forgetSettings(ctx, id);
    this.refresh(ctx);
    const skillNotes = await this.syncSkills(ctx, id);
    return { id, removed: true, ...(skillNotes.length ? { skillNotes } : {}) };
  }

  async doctor(ctx: Ctx, id?: string): Promise<DoctorReport[]> {
    this.refresh(ctx);
    const targets = id ? [this.findEntry(ctx, id)] : [...this.entries.values()].sort((a, b) => a.id.localeCompare(b.id));
    return Promise.all(targets.map(async (e): Promise<DoctorReport> => {
      const base = { id: e.id, served: e.served, protocol: { host: PLUGIN_PROTOCOL_VERSION, plugin: e.pluginProtocol }, needs: e.manifest?.host ?? null };
      if (!ENABLED.has(e.state)) return { ...base, ok: false, state: e.state, pid: null, restarts: e.crashes.length, error: e.error };
      try {
        await this.call(ctx, e.id, "diagnostic.ping", {});
        return { ...base, ok: true, state: e.state, served: e.served, protocol: { host: PLUGIN_PROTOCOL_VERSION, plugin: e.pluginProtocol }, pid: e.process?.pid ?? null, restarts: e.crashes.length, error: null };
      } catch (err) {
        const code = err instanceof CoreError ? err.code : "internal";
        return { ...base, ok: false, state: e.state, pid: e.process?.pid ?? null, restarts: e.crashes.length, error: `${code}: ${err instanceof Error ? err.message : String(err)}` };
      }
    }));
  }

  async shutdown(): Promise<void> {
    await Promise.all([...this.entries.values()].map(e => this.stop(e)));
    await Promise.all([...this.retiredProcesses]);
    await this.published;
  }
}
