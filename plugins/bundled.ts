import { manifest as plannerManifest } from "./pacer-planners/index";
import { manifestSchema } from "@pacer/protocol-schema/plugin/protocol";
import { manifest as endpointManifest } from "./pacer-endpoints/manifest";
import { manifest as notifierManifest } from "./pacer-notify/manifest";
import { manifest as classifierManifest } from "./pacer-classify/manifest";
import type { PluginManifest } from "@pacer/protocol-schema/plugin/protocol";

/** A plugin compiled into the binary (shape of the TypeScript host's registry entry). */
interface BundledPlugin {
  manifest: PluginManifest;
  /** Off in a fresh home: enabled only once the person grants it, so a fresh install behaves as before. */
  offByDefault?: true;
  main?: () => Promise<{ handlers: Record<string, unknown> }>;
  executable?: string;
  files?: Readonly<Record<string, string>>;
}
import { manifest as sshManifest } from "./pacer-ssh/manifest";
import { manifest as remoteCallerManifest } from "./pacer-remote-caller/index";
import { manifest as directExecutorManifest } from "./pacer-exec-direct/manifest";
import { manifest as orcaExecutorManifest } from "./pacer-exec-orca/manifest";
import { manifest as pacerDevManifest } from "./pacer-dev/manifest";
import { manifest as designManifest } from "./pacer-design/manifest";
import { files as designFiles } from "./pacer-design/files";

/** Single source of truth with the native crate. Imported (not read from disk) so the compiled
 * binary embeds it; a runtime read finds no `crates/` inside the bundle and every compiled pacer exits. */
import assistantPacerManifest from "../crates/assistant-pacer/manifest.json";

/** Reference plugins compiled into the pacer binary; installed shadows never replace these IDs. */
export const BUNDLED: BundledPlugin[] = [{manifest:manifestSchema.parse(plannerManifest),main:()=>import("./pacer-planners/index")}, { manifest: manifestSchema.parse(endpointManifest), main: () => import("./pacer-endpoints/index") }, { manifest: notifierManifest, main: () => import("./pacer-notify/index") }, { manifest: classifierManifest, main: () => import("./pacer-classify/index") }, {
  manifest: { id: "pacer-usage", version: "0.2.0", publisher: "pacer", host: "^1.6", contributes: { usage: { providers: ["claude-code", "codex", "arkcli", "metered"] } },
    capabilities: [{ name: "fs.read", scopes: ["${PACER_HOME}/cache/claude-rate-limits*.json", "${HOME}/.claude/state/budget/claude.json", "${ACCOUNT_HOME}/state/budget/claude.json", "${ACCOUNT_HOME}/sessions/**/rollout-*.jsonl"] },
      { name: "process.spawn", scopes: ["arkcli", "opencode", "codex"] }, { name: "usage.state" }], reentrant: true, tier: "free" },
  main: () => import("./pacer-usage/index"),
}, {
  manifest: {id: "pacer-agent-session", version: "1.0.0", publisher: "pacer", host: "^1", contributes: {agentSession: {}}, capabilities: [], reentrant: true, tier: "free"},
  main: () => import("./agent-session/index"),
}, {
  // Pacer's own agent (ADR 0028): native sibling of pacer-core. Absent binary ⇒ refused / unavailable.
  manifest: manifestSchema.parse(assistantPacerManifest),
  executable: "pacer-assistant-pacer",
}, {
  // The assistant's executor backend: runs the host-issued ask-mode opencode/claude/codex command only.
  manifest: {id: "assistant-executor", version: "1.0.0", publisher: "pacer", host: ">=1.11.0", contributes: {assistant: {backend: "executor", reply: true}}, capabilities: [{name: "process.spawn", scopes: ["opencode", "claude", "codex"]}, {name: "secrets.resolve", scopes: ["secrets"]}], reentrant: true, tier: "free"},
  main: () => import("./assistant-executor/index"),
}, { manifest: manifestSchema.parse(sshManifest), main: () => import("./pacer-ssh/index") },
  { manifest: manifestSchema.parse(remoteCallerManifest), main: () => import("./pacer-remote-caller/index") },
  { manifest: manifestSchema.parse(directExecutorManifest), main: () => import("./pacer-exec-direct/index") },
  { manifest: manifestSchema.parse(orcaExecutorManifest), main: () => import("./pacer-exec-orca/index") },
  { manifest: manifestSchema.parse(pacerDevManifest), main: () => import("./pacer-dev/index") },
  // Off until the person turns the canvas kind on (`pacer canvas enable design`): a fresh install behaves as before.
  { manifest: manifestSchema.parse(designManifest), offByDefault: true, main: () => import("./pacer-design/index"), files: designFiles }];

/** Deep-freeze manifests so bun:test `toMatchObject` / asymmetric matchers cannot
 * mutate the shared copies (that left non-cloneable shells and broke plugin start). */
function freezeManifest(value: unknown): void {
  if (!value || typeof value !== "object" || Object.isFrozen(value)) return;
  Object.freeze(value);
  for (const child of Object.values(value as Record<string, unknown>)) freezeManifest(child);
}
for (const plugin of BUNDLED) freezeManifest(plugin.manifest);
