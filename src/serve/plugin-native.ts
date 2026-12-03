import { basename } from "node:path";
import { z } from "zod";
import { parseOpParams } from "../api/ops";
import { toApiError } from "../api/errors";
import { CoreError } from "../core/errors";
import { publishConfigChange } from "../core/events";
import { pluginRegistry } from "../plugins";
import { loadStrategy } from "../config/strategy";
import { hostFingerprint } from "../plugins/host-drift";
import { issueConfiguredHostClone } from "../plugins/host-clone-issuer";
import { issueConfiguredHostIdentity } from "../plugins/host-identity-issuer";
import { probeCodexUsage } from "../remote/usage";
import { appendPluginLog } from "../plugins/host";
import { POLICY_EVENT_TYPES } from "../plugins/policy-protocol";
import type { Ctx } from "../types";

const operation = z.enum([
  "plugin.list", "plugin.enable", "plugin.disable", "plugin.remove", "plugin.doctor",
  "plugin.ui.list", "plugin.ui.render", "plugin.ui.action", "plugin.ui.visibility",
  "plugin.settings.get", "plugin.settings.set",
]);

/**
 * Private `/_internal/plugins` kinds.
 *
 * Flag-on (`PACER_HOST_SOCKET` set): prepare, spawn_spec, call_authority, ready,
 * stop, changed, publish, log, crashed. ProcessOwner owns plugin RPC, so `call`
 * is refused (P4d-5), and reports each child exit it did not ask for as
 * `crashed`, which the registry records as its own `onExit` would. Flag-off:
 * the same surface plus `call` for diagnostic/UI plugin methods; `crashed` is
 * refused.
 *
 * `observation_events`, `observation_read` and `observation_retired` feed an
 * owner lane's observation generation (flag-on only): the events after its
 * cursor, a task read, and a retirement the registry records as a local
 * subscription's would. Each re-checks that the plugin is enabled, granted and
 * keeps the fingerprint the generation was sealed with.
 *
 * `relay` is a door's `call` flag-on (ADR 0027): the registry seals the call to
 * the owner over `PACER_HOST_SOCKET`, with the method's flag-off deadline, and
 * answers the plugin's Core-run capability requests itself. Serve's door and a
 * stdio connection's door, attached or owning, send it; Core refuses it without
 * an owner socket.
 */
const pluginMethod = z.enum(["diagnostic.ping", "ui.render", "ui.action", "ui.settings.validate"]);
/** The exit reasons the native owner reports, as the registry's own `onExit` words them. */
const CRASH_REASON = /^(?:exited(?: with code -?\d{1,10}| on SIG[A-Z0-9]{1,12}| on signal \d{1,3})?|plugin\.hello passed its \d+ ms deadline)$/;
const observationGeneration = z.string().regex(/^[0-9a-f]{64}$/);
const callResources = z.object({
  reads: z.array(z.object({ path: z.string(), kind: z.enum(["file", "codex-logs"]) }).strict()).default([]),
  commands: z.array(z.object({
    argv: z.array(z.string()).min(1),
    timeoutMs: z.number().positive(),
    cwd: z.string().optional(),
    env: z.record(z.string(), z.string()).optional(),
    stdin: z.string().optional(),
    suppressOutput: z.boolean().optional(),
  }).passthrough()).default([]),
  stores: z.array(z.unknown()).default([]),
  http: z.object({
    hosts: z.array(z.string()),
    origins: z.array(z.string()).optional(),
  }).strict().optional(),
}).passthrough();

/**
 * Extension-point calls the host itself originates, addressed to one plugin. The
 * shared interface for B4/B6/B12: consumers register the `method` names they
 * call here (G2). A method outside the table is refused as an unknown private
 * request; none are registered in this slice.
 */
const fields = (params: unknown): Record<string, unknown> =>
  params && typeof params === "object" ? params as Record<string, unknown> : {};
const text = (value: unknown): string => typeof value === "string" ? value : "";

/**
 * B8-2: the host.check / host.repo.setup legs. Rust composes the reply and the
 * job; only the registered host-runner and remote-caller methods run here,
 * where their one-use grants are issued (SEC-6, ARCH-7).
 */
const EXTENSION_CALLS: Record<string, (ctx: Ctx, id: string, params: unknown) => Promise<unknown>> = {
  "host.checkConfigured": (ctx, _id, params) => {
    const p = fields(params), registry = pluginRegistry(ctx);
    return registry.checkConfiguredHost(ctx, text(p.alias),
      p.repo === undefined ? undefined : text(p.repo));
  },
  "host.checkAccountHome": (ctx, _id, params) => {
    const p = fields(params);
    return pluginRegistry(ctx).checkConfiguredAccountHome(ctx, text(p.alias), text(p.account));
  },
  "host.clone": async (ctx, _id, params) => {
    const p = fields(params), alias = text(p.alias), repo = text(p.repo), path = text(p.path);
    const host = loadStrategy(ctx).hosts[alias];
    if (!host) throw new CoreError("invalid_input", `unknown host ${alias}`);
    const grant = await issueConfiguredHostClone(ctx, alias, repo, true, {
      alias, key: text(p.key), path, origin: text(p.origin),
      hostFingerprint: hostFingerprint(host, [path], true),
    });
    return pluginRegistry(ctx).cloneConfiguredHost(ctx, grant);
  },
  "remoteCaller.identity": async (ctx, _id, params) => {
    const p = fields(params), alias = text(p.alias), repo = text(p.repo);
    const grant = await issueConfiguredHostIdentity(ctx, alias, repo);
    const registry = pluginRegistry(ctx), caller = registry.find(ctx, "remoteCaller", () => true);
    if (caller !== "pacer-remote-caller") {
      throw new CoreError("plugin_unavailable", "bundled remote caller plugin is unavailable");
    }
    return registry.callWithIssuedHostIdentity<{
      code: number; stdout: string; stderr: string; timedOut: boolean;
    }>(ctx, caller, "remoteCaller.identity", {
      alias, path: text(p.path), name: text(p.name), email: text(p.email),
    }, grant);
  },
  "host.probeCodexUsage": async (ctx, _id, params) => {
    const p = fields(params), strategy = loadStrategy(ctx);
    const host = strategy.hosts[text(p.alias)], account = strategy.accounts[text(p.account)];
    return host && account ? await probeCodexUsage(ctx, host, account) : null;
  },
};

const request = z.discriminatedUnion("kind", [
  z.object({ kind: z.literal("prepare"), op: operation, params: z.unknown() }).strict(),
  z.object({ kind: z.literal("call"), id: z.string(), method: pluginMethod, params: z.unknown() }).strict(),
  z.object({ kind: z.literal("relay"), id: z.string(), method: pluginMethod, params: z.unknown() }).strict(),
  z.object({ kind: z.literal("spawn_spec"), id: z.string() }).strict(),
  z.object({
    kind: z.literal("call_authority"),
    id: z.string(),
    method: z.string().min(1),
    resources: callResources.optional(),
    ttlMs: z.number().positive().max(600_000).optional(),
  }).strict(),
  z.object({ kind: z.literal("ready"), id: z.string(), protocol: z.string(), served: z.array(z.string()) }).strict(),
  z.object({ kind: z.literal("stop"), id: z.string() }).strict(),
  z.object({ kind: z.literal("changed"), id: z.string(), reset: z.boolean(), invalidate: z.boolean() }).strict(),
  z.object({ kind: z.literal("publish"), op: operation }).strict(),
  z.object({
    kind: z.literal("log"),
    id: z.string(),
    // A call-scoped `capability.log` line keeps its level; without one it is child stderr.
    level: z.enum(["debug", "info", "warn", "error"]).optional(),
    // `appendPluginLog` keeps 4,096 UTF-16 code units of a line.
    message: z.string().max(4096),
  }).strict(),
  z.object({ kind: z.literal("crashed"), id: z.string(), reason: z.string().regex(CRASH_REASON) }).strict(),
  z.object({
    kind: z.literal("observation_events"),
    id: z.string(),
    generation: observationGeneration,
    // `null` asks for the cursor a new subscription starts at: it sees only later events.
    since: z.number().int().nonnegative().nullable(),
    types: z.array(z.enum(POLICY_EVENT_TYPES)).min(1).max(32),
  }).strict(),
  z.object({
    kind: z.literal("observation_read"),
    id: z.string(),
    generation: observationGeneration,
    method: z.enum(["capability.tasks.read", "capability.tasks.list"]),
    params: z.unknown(),
  }).strict(),
  z.object({
    kind: z.literal("observation_retired"),
    id: z.string(),
    generation: observationGeneration,
    reason: z.enum(["event generation or projection unavailable", "event notification delivery failed"]),
  }).strict(),
  z.object({
    kind: z.literal("orca_bridge"),
    token: z.string().min(1).max(128),
    pluginId: z.string().min(1),
    method: z.string().min(1),
    params: z.record(z.string(), z.unknown()).default({}),
  }).strict(),
  z.object({ kind: z.literal("snapshot") }).strict(),
  z.object({
    kind: z.literal("extension"),
    id: z.string().min(1),
    method: z.string().min(1),
    params: z.unknown(),
  }).strict(),
]);

/**
 * Called only after internal-generation authentication (HTTP) or the stdio sync
 * key, never on the public API. `stdio` is set only by the stdio channel.
 */
export async function pluginNativeRequest(ctx: Ctx, raw: unknown, o: { stdio?: boolean } = {}) {
  try {
    const parsed = request.safeParse(raw);
    if (!parsed.success) throw new CoreError("invalid_input", "invalid private plugin request");
    const p = parsed.data, reg = pluginRegistry(ctx);
    const nativeOwnsChildren = Boolean(ctx.env.PACER_HOST_SOCKET);
    let value: unknown = null;
    switch (p.kind) {
      case "prepare": value = parseOpParams(ctx, p.op, p.params); break;
      case "spawn_spec":
        // Flag-on ProcessOwner builds the OS child; Core only seals argv/hello.
        value = reg.nativeSpawnSpec(ctx, p.id);
        break;
      case "call_authority":
        // P4d-7: Core seals call-scoped CallResources for ProcessOwner natives.
        value = reg.nativeIssueCallAuthority(ctx, p.id, {
          method: p.method,
          resources: p.resources as import("../plugins/authority").CallResources | undefined,
          ttlMs: p.ttlMs,
        });
        break;
      case "ready":
        reg.nativeMarkReady(ctx, p.id, p.protocol, p.served);
        break;
      case "call":
      case "relay": {
        if (p.kind === "call" && nativeOwnsChildren) {
          // P4d-5: private call is retired on the native-owner path; Rust must
          // not send this kind when PACER_HOST_SOCKET is set.
          throw new CoreError(
            "plugin_unavailable",
            "private call is retired when the native process owner is active",
          );
        }
        if (p.kind === "relay" && !nativeOwnsChildren) {
          // Without the owner socket the registry would spawn the child itself.
          throw new CoreError("plugin_unavailable", "owner relay requires the native process owner");
        }
        // Doctor ignores successful ping payloads. Do not send arbitrary plugin
        // output through the native read bridge or execute a diagnostic twice.
        if (p.method === "diagnostic.ping") {
          await reg.call(ctx, p.id, p.method, p.params);
          break;
        }
        const dropCache = p.method === "ui.action"
          ? reg.nativeCacheInvalidator(ctx, p.id, (p.params as { id: string }).id) : undefined;
        value = await reg.call(ctx, p.id, p.method, p.params);
        if (p.method === "ui.action" && (value as { result?: string })?.result === "refresh") {
          dropCache?.();
        }
        break;
      }
      case "stop":
        // When Rust owns the OS child, stop still clears registry bookkeeping.
        await reg.nativeStop(ctx, p.id);
        break;
      case "changed":
        // Parity with TypeScript registry.enable / disable / remove: native mutations
        // edit config then notify Core via changed. Enable always sets reset; sync
        // plugin-contributed workflows. When the plugin no longer authorizes
        // workflows (disable/remove/refusal/grant gap), disable its origin
        // definitions. A crash only refuses starts; it keeps definitions listed.
        if (p.reset) {
          reg.nativeReset(ctx, p.id);
          const manifest = reg.manifestOf(ctx, p.id);
          if (manifest && Object.hasOwn(manifest.contributes, "workflow")) {
            const { syncPluginWorkflows } = await import("../workflow/plugin-sync");
            void syncPluginWorkflows(ctx, p.id).catch(error => {
              appendPluginLog(ctx, p.id, "workflow", error instanceof Error ? error.message : String(error));
            });
          }
        }
        if (p.invalidate) reg.invalidatePlugin(ctx, p.id);
        if (!p.reset) {
          const info = reg.list(ctx).find(entry => entry.id === p.id);
          const { disablePluginWorkflows, pluginWorkflowsShouldBeDisabled } = await import("../workflow/plugin-sync");
          if (pluginWorkflowsShouldBeDisabled(info, reg.manifestOf(ctx, p.id))) {
            try {
              disablePluginWorkflows(ctx, p.id);
            } catch (error) {
              // The config change already landed: a failed flag write must not
              // fail the op that triggered it. Log it like the sync path does.
              const message = error instanceof Error ? error.message : String(error);
              appendPluginLog(ctx, p.id, "workflow", `workflow disable failed: ${message}`);
            }
          }
        }
        break;
      case "publish":
        if (["plugin.enable", "plugin.disable", "plugin.remove", "plugin.ui.visibility", "plugin.settings.set"].includes(p.op)) await publishConfigChange(ctx, "plugins");
        break;
      case "log": appendPluginLog(ctx, p.id, p.level ?? "stderr", p.message); break;
      case "crashed":
        // Only the owner this Core's door runs supervises children it could see die.
        if (!nativeOwnsChildren) throw new CoreError("plugin_unavailable", "crash reports require the native process owner");
        // A stdio Core on the home's `host.sock` is attached: the service's owner reports to the service's Core.
        if (o.stdio && basename(ctx.env.PACER_HOST_SOCKET!) === "host.sock") {
          throw new CoreError("plugin_unavailable", "crash reports go to the Core of the door that owns the plugin");
        }
        reg.nativeCrash(ctx, p.id, p.reason);
        break;
      case "observation_events":
      case "observation_read":
      case "observation_retired":
        // An owner lane's generation is the owning door's Core's to feed, as with crashes.
        if (!nativeOwnsChildren || (o.stdio && basename(ctx.env.PACER_HOST_SOCKET!) === "host.sock")) {
          throw new CoreError("plugin_unavailable", "observations are served to the native owner of the door that owns the plugin");
        }
        if (p.kind === "observation_events") value = await reg.nativeObservationEvents(ctx, p.id, p.generation, p.since, p.types);
        else if (p.kind === "observation_read") value = await reg.nativeObservationRead(ctx, p.id, p.generation, p.method, p.params);
        else reg.nativeObservationRetired(ctx, p.id, p.generation, p.reason);
        // The owner's pump asks every 100 ms and never reads the process snapshot.
        return { value, entries: [] };
      case "orca_bridge":
        value = await reg.nativeAnswerOrcaBridge(p.token, p.pluginId, p.method, p.params);
        break;
      case "snapshot":
        // The registry snapshot, with no value: `null` as the plan seals.
        break;
      case "extension": {
        // Host-originated extension-point call. No methods are registered yet,
        // so any method is refused until a consumer adds it (G2).
        const call = EXTENSION_CALLS[p.method];
        if (!call) throw new CoreError("invalid_input", "invalid private plugin request");
        value = await call(ctx, p.id, p.params);
        break;
      }
    }
    return { value, entries: reg.nativeSnapshot(ctx) };
  } catch (error) {
    // Errors do not discard the latest process state (crashes/backoff/retirement).
    let entries: ReturnType<ReturnType<typeof pluginRegistry>["nativeSnapshot"]> = [];
    try { entries = pluginRegistry(ctx).nativeSnapshot(ctx); }
    catch { /* Preserve the operation error when the strategy itself cannot load. */ }
    return { error: toApiError(error), entries };
  }
}

export async function pluginNativeRoute(ctx: Ctx, req: Request): Promise<Response> {
  if (req.method !== "POST") return new Response("method not allowed\n", { status: 405 });
  const reader = req.body?.getReader();
  const chunks: Uint8Array[] = [];
  let size = 0;
  if (reader) {
    for (;;) {
      const part = await reader.read();
      if (part.done) break;
      size += part.value.length;
      // Public requests stay capped at 256 KiB. UTF8 replacement expands at
      // most 3x, and the trusted prepare wrapper adds a small fixed overhead.
      if (size > 1024 * 1024) { await reader.cancel(); return new Response("too large\n", { status: 413 }); }
      chunks.push(part.value);
    }
  }
  let raw: unknown;
  try { raw = JSON.parse(Buffer.concat(chunks).toString("utf8")); }
  catch { return new Response("invalid JSON\n", { status: 400 }); }
  return Response.json(await pluginNativeRequest({ ...ctx, operation: { signal: req.signal } }, raw));
}
