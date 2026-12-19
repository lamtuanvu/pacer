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
import bundledIndex from "../crates/plugin-ops/bundled/index.json";
import usageManifest from "../crates/plugin-ops/bundled/pacer-usage.json";
import agentSessionManifest from "../crates/plugin-ops/bundled/pacer-agent-session.json";
import assistantExecutorManifest from "../crates/plugin-ops/bundled/assistant-executor.json";

/** Reference plugins compiled into the pacer binary; installed shadows never replace these IDs.
 * The manifests and the order are data in crates/plugin-ops/bundled (the Rust host embeds the same files). */
const MAIN: Record<string, () => Promise<{ handlers: Record<string, unknown> }>> = {
  "pacer-planners": () => import("./pacer-planners/index"),
  "pacer-endpoints": () => import("./pacer-endpoints/index"),
  "pacer-notify": () => import("./pacer-notify/index"),
  "pacer-classify": () => import("./pacer-classify/index"),
  "pacer-usage": () => import("./pacer-usage/index"),
  "pacer-agent-session": () => import("./agent-session/index"),
  "assistant-executor": () => import("./assistant-executor/index"),
  "pacer-ssh": () => import("./pacer-ssh/index"),
  "pacer-remote-caller": () => import("./pacer-remote-caller/index"),
  "pacer-exec-direct": () => import("./pacer-exec-direct/index"),
  "pacer-exec-orca": () => import("./pacer-exec-orca/index"),
  "pacer-dev": () => import("./pacer-dev/index"),
  "pacer-design": () => import("./pacer-design/index"),
};
const MANIFESTS: Record<string, PluginManifest> = {
  "pacer-planners": manifestSchema.parse(plannerManifest),
  "pacer-endpoints": endpointManifest,
  "pacer-notify": notifierManifest,
  "pacer-classify": classifierManifest,
  "pacer-usage": manifestSchema.parse(usageManifest),
  "pacer-agent-session": manifestSchema.parse(agentSessionManifest),
  // Pacer's own agent (ADR 0028): native sibling of pacer-core. Absent binary => refused / unavailable.
  "assistant-pacer": manifestSchema.parse(assistantPacerManifest),
  // The assistant's executor backend: runs the host-issued ask-mode opencode/claude/codex command only.
  "assistant-executor": manifestSchema.parse(assistantExecutorManifest),
  "pacer-ssh": sshManifest,
  "pacer-remote-caller": manifestSchema.parse(remoteCallerManifest),
  "pacer-exec-direct": directExecutorManifest,
  "pacer-exec-orca": orcaExecutorManifest,
  "pacer-dev": pacerDevManifest,
  "pacer-design": designManifest,
};
const FILES: Record<string, Readonly<Record<string, string>>> = { "pacer-design": designFiles };

export const BUNDLED: BundledPlugin[] = (bundledIndex as { id: string; offByDefault?: true; executable?: string }[]).map((row) => ({
  manifest: MANIFESTS[row.id]!,
  ...(row.offByDefault ? { offByDefault: true as const } : {}),
  ...(MAIN[row.id] ? { main: MAIN[row.id] } : {}),
  ...(row.executable ? { executable: row.executable } : {}),
  ...(FILES[row.id] ? { files: FILES[row.id] } : {}),
}));

/** Deep-freeze manifests so bun:test `toMatchObject` / asymmetric matchers cannot
 * mutate the shared copies (that left non-cloneable shells and broke plugin start). */
function freezeManifest(value: unknown): void {
  if (!value || typeof value !== "object" || Object.isFrozen(value)) return;
  Object.freeze(value);
  for (const child of Object.values(value as Record<string, unknown>)) freezeManifest(child);
}
for (const plugin of BUNDLED) freezeManifest(plugin.manifest);
